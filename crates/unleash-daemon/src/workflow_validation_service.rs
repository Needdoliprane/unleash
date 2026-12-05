// SPDX-License-Identifier: Apache-2.0
//! Validation locale des brouillons (REQ-COMP-002, REQ-COMP-003, REQ-COMP-004, REQ-COMP-007).

use std::sync::Arc;

use serde_json::Value;
use unleash_domain::{ProjectId, Revision, Sha256Digest};
use unleash_harness::{
    ast::{Binding, DecodeError, Definition, ModelPolicy, NodeKind, decode},
    compiler::{
        CompilationBounds, CompilationDiagnostic, CompileWorkflowError, LocalReferenceDiagnostic,
        LocalReferenceProblem, compile_workflow,
    },
    engine::automation::AutomationError,
    intent_compiler::{
        CompiledLocalWorkflow, LocalWorkflowCompileError, compile_local_bindingless_workflow,
        format_local_compile_problem, format_visibility_problem,
    },
    profile::Profile,
};
use unleash_protocol::{
    CommandEnvelope, ErrorCode, IpcError, ReasonCode, ReceiptState, RetryClass,
    ValidateWorkflowDraftPayload, WorkflowValidationProjection, canonicalize_to_vec,
    workflow_validation::{
        WorkflowCatalogueSnapshotRef, WorkflowDiagnosticSeverity, WorkflowValidationBounds,
        WorkflowValidationDiagnostic, WorkflowValidationProfile, WorkflowValidationStatus,
    },
};
use unleash_store::{
    AggregateKind, CommandMutation, CommitCommandRequest, CommitOutcome, PrepareObjectRequest,
    PreparedObjectHandle, StoreError, UnleashStore, WorkflowValidationRegistryEntry,
};
use uuid::Uuid;

use crate::auth::AuthenticatedSession;
use crate::error::store_error_to_ipc_error;
use crate::workflow_validation_catalogue::{empty_failure_manifest, empty_manifest, resolve_local};

/// Engage le rapport ou rejoue son reçu dans la portée de la session autorisée.
pub(crate) async fn commit(
    store: Arc<UnleashStore>,
    session: AuthenticatedSession,
    envelope: CommandEnvelope,
) -> Result<CommitOutcome, IpcError> {
    let command_id = envelope.command_id;
    tokio::task::spawn_blocking(move || commit_blocking(&store, &session, envelope))
        .await
        .map_err(|_| {
            IpcError::new(
                ErrorCode::InternalFailure,
                None,
                "Engagement du rapport interrompu, inspecter le reçu de validation",
                RetryClass::AfterReconciliation,
            )
            .with_command_id(command_id)
        })?
        .map_err(|error| store_error_to_ipc_error(&error, Some(command_id)))
}

fn commit_blocking(
    store: &UnleashStore,
    session: &AuthenticatedSession,
    envelope: CommandEnvelope,
) -> Result<CommitOutcome, StoreError> {
    let replay = || {
        store.lookup_workflow_validation_command(
            &envelope,
            &session.actor_id,
            session.allowed_projects.as_ref(),
        )
    };
    if let Some(receipt) = replay()? {
        return Ok(CommitOutcome::IdempotentReplay(receipt));
    }
    let (mutation, normalized_object) = match prepare_report(store, session, &envelope) {
        Ok(prepared) => prepared,
        Err(error) => {
            return replay()?.map_or(Err(error), |receipt| {
                Ok(CommitOutcome::IdempotentReplay(receipt))
            });
        }
    };
    let result_ref = format!("workflow-validation:{}", envelope.aggregate_id);
    let request = CommitCommandRequest {
        actor_id: session.actor_id.clone(),
        envelope,
        target_aggregate: AggregateKind::WorkflowValidationReport,
        operation_id: None,
        receipt_state: ReceiptState::Completed,
        result_ref: Some(result_ref),
        retention_days_override: None,
        fence_assertion: None,
        mutation,
        events: Vec::new(),
        capacity_reservations: Vec::new(),
        budget_reservations: Vec::new(),
    };
    let Some(normalized_object) = normalized_object else {
        return store.commit_command(request);
    };
    // La poignée vient de notre préparation, jamais du payload ni d'une recherche par hash.
    let pin = normalized_object.pin_id.clone();
    let result =
        store.record_workflow_validation_with_normalized_object(request, normalized_object);
    if !matches!(result, Ok(CommitOutcome::Committed(_))) {
        release_normalization_pin(store, &pin);
    }
    result
}

fn prepare_report(
    store: &UnleashStore,
    session: &AuthenticatedSession,
    envelope: &CommandEnvelope,
) -> Result<(CommandMutation, Option<PreparedObjectHandle>), StoreError> {
    let project = envelope
        .project_id
        .ok_or_else(|| invalid("ValidateWorkflowDraft requiert project_id"))?;
    if envelope.expected_revision != Revision::INITIAL {
        return Err(StoreError::RevisionConflict {
            current_revision: Revision::INITIAL,
            expected_revision: envelope.expected_revision,
            command_id: Some(envelope.command_id),
        });
    }
    let payload: ValidateWorkflowDraftPayload =
        serde_json::from_value(Value::Object(envelope.payload.clone()))
            .map_err(|_| invalid("Payload ValidateWorkflowDraft invalide"))?;
    let draft = store
        .get_workflow_draft_snapshot(payload.draft_id, project, session.allowed_projects.as_ref())?
        .value;
    if draft.revision != payload.draft_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: draft.revision,
            expected_revision: payload.draft_revision,
            command_id: Some(envelope.command_id),
        });
    }
    let PreparedValidation {
        catalogue_manifest_jcs,
        outcome,
    } = prepare_validation(
        store,
        session,
        project,
        payload.catalogue_snapshot_ref,
        &draft.text,
    )?;

    let mut report = WorkflowValidationProjection {
        schema_version: 1,
        project_id: project,
        validation_report_id: envelope.aggregate_id,
        draft_id: draft.draft_id,
        draft_revision: draft.revision,
        draft_digest: draft.text_hash,
        catalogue_snapshot_ref: WorkflowCatalogueSnapshotRef {
            schema_version: 1,
            digest: Sha256Digest::from_bytes(&catalogue_manifest_jcs),
        },
        compiler_version: env!("CARGO_PKG_VERSION").to_owned(),
        workflow_profile: None,
        status: WorkflowValidationStatus::Invalid,
        diagnostics: Vec::new(),
        diagnostics_truncated: false,
        bounds: None,
        required_capabilities: None,
        normalized_digest: None,
    };
    let normalized_object = match outcome {
        ValidationOutcome::Invalid {
            profile,
            diagnostic,
        } => {
            report.workflow_profile = profile;
            report.diagnostics.push(diagnostic);
            None
        }
        ValidationOutcome::Valid(compiled) => {
            report.workflow_profile = Some(report_profile(compiled.profile));
            report.status = WorkflowValidationStatus::Valid;
            report.bounds = Some(report_bounds(&compiled.bounds)?);
            report.required_capabilities = Some(compiled.required_capabilities.clone());
            report.normalized_digest = Some(compiled.normalized_digest);
            Some(prepare_normalized_object(
                store,
                report.validation_report_id,
                &compiled,
            )?)
        }
    };
    Ok((
        CommandMutation::RecordWorkflowValidation {
            report: Box::new(report),
            catalogue_manifest_jcs,
        },
        normalized_object,
    ))
}

fn report_profile(profile: Profile) -> WorkflowValidationProfile {
    match profile {
        Profile::V1 => WorkflowValidationProfile::V1,
        Profile::V1_1 => WorkflowValidationProfile::V1_1,
        Profile::V1_2 => WorkflowValidationProfile::V1_2,
    }
}

fn report_bounds(bounds: &CompilationBounds) -> Result<WorkflowValidationBounds, StoreError> {
    let out_of_range = |_| {
        StoreError::InvariantViolation("Bornes du compilateur hors du format de rapport".to_owned())
    };
    Ok(WorkflowValidationBounds {
        activation_upper_bound: u32::try_from(bounds.activation_upper_bound)
            .map_err(out_of_range)?,
        max_step_activations: u32::try_from(bounds.max_step_activations).map_err(out_of_range)?,
        max_agent_executions: u8::try_from(bounds.max_agent_executions).map_err(out_of_range)?,
        max_concurrent_action_executions: u8::try_from(bounds.max_concurrent_action_executions)
            .map_err(out_of_range)?,
    })
}

fn prepare_normalized_object(
    store: &UnleashStore,
    report_id: Uuid,
    compiled: &ValidatedDefinition,
) -> Result<PreparedObjectHandle, StoreError> {
    let handle = store.prepare_object(PrepareObjectRequest {
        object_hash: compiled.normalized_digest,
        byte_length: u64::try_from(compiled.normalized_bytes.len()).map_err(|_| {
            StoreError::InvariantViolation("Taille des octets normalisés hors limites".to_owned())
        })?,
        media_type: "application/json".to_owned(),
        owner_kind: AggregateKind::WorkflowValidationReport.as_str().to_owned(),
        owner_id: report_id.to_string(),
    })?;
    if let Err(error) = store.write_prepared_object_bytes(&handle, &compiled.normalized_bytes) {
        release_normalization_pin(store, &handle.pin_id);
        return Err(error);
    }
    Ok(handle)
}

fn release_normalization_pin(store: &UnleashStore, pin: &str) {
    if let Err(error) = store.release_pin(pin) {
        tracing::warn!(%error, "Libération du pin de préparation du rapport en attente");
    }
}

struct PreparedValidation {
    catalogue_manifest_jcs: Vec<u8>,
    outcome: ValidationOutcome,
}

struct ValidatedDefinition {
    profile: Profile,
    normalized_bytes: Vec<u8>,
    normalized_digest: Sha256Digest,
    bounds: CompilationBounds,
    required_capabilities: Vec<String>,
}

impl From<unleash_harness::compiler::CompiledWorkflow> for ValidatedDefinition {
    fn from(value: unleash_harness::compiler::CompiledWorkflow) -> Self {
        Self {
            profile: value.profile,
            normalized_bytes: value.normalized_bytes,
            normalized_digest: value.normalized_digest,
            bounds: value.bounds,
            required_capabilities: Vec::new(),
        }
    }
}

impl From<CompiledLocalWorkflow> for ValidatedDefinition {
    fn from(value: CompiledLocalWorkflow) -> Self {
        Self {
            profile: value.profile,
            normalized_bytes: value.normalized_bytes,
            normalized_digest: value.normalized_digest,
            bounds: value.bounds,
            required_capabilities: value.required_capabilities,
        }
    }
}

enum ValidationOutcome {
    Invalid {
        profile: Option<WorkflowValidationProfile>,
        diagnostic: WorkflowValidationDiagnostic,
    },
    Valid(ValidatedDefinition),
}

fn prepare_validation(
    store: &UnleashStore,
    session: &AuthenticatedSession,
    project: ProjectId,
    reference: Option<WorkflowCatalogueSnapshotRef>,
    text: &str,
) -> Result<PreparedValidation, StoreError> {
    let (retained, entries) = if let Some(reference) = reference {
        let (manifest, entries) = store.resolve_workflow_validation_catalogue(
            project,
            reference,
            session.allowed_projects.as_ref(),
        )?;
        (Some(manifest), entries)
    } else {
        (
            None,
            store.read_workflow_validation_registry_entries(project)?,
        )
    };
    let bytes = text.as_bytes();
    let definition = match decode(bytes) {
        Ok(definition) => definition,
        Err(error) => {
            return Ok(validate_decoding_failure(
                text,
                error,
                retained.map_or_else(empty_manifest, Ok)?,
            ));
        }
    };
    if is_local_bindingless_candidate(&definition) {
        return validate_local_bindingless(bytes, &definition, retained.as_deref());
    }
    if entries.is_empty() && definition.profile() != Profile::V1_1 {
        return Err(capability_unavailable(
            "Les passes de validation du workflow après lecture JSON sont indisponibles",
        ));
    }
    validate_with_catalogue(store, &entries, bytes, &definition, retained)
}

fn is_local_bindingless_candidate(definition: &Definition) -> bool {
    let is_v1_1_root_fail = definition.profile() == Profile::V1_1
        && matches!(definition.body().kind(), NodeKind::Fail(_));
    matches!(definition.profile(), Profile::V1_1 | Profile::V1_2)
        && !is_v1_1_root_fail
        && definition.bindings().next().is_none()
        && definition.model_policy() == Some(ModelPolicy::Forbidden)
}

fn empty_local_profiles_manifest() -> Result<Vec<u8>, StoreError> {
    canonicalize_to_vec(&serde_json::json!({
        "schema_version": 1,
        "profiles": [
            WorkflowValidationProfile::V1,
            WorkflowValidationProfile::V1_1,
            WorkflowValidationProfile::V1_2
        ]
    }))
    .map_err(|error| StoreError::InvariantViolation(error.to_string()))
}

fn validate_local_bindingless(
    bytes: &[u8],
    definition: &Definition,
    retained_manifest: Option<&[u8]>,
) -> Result<PreparedValidation, StoreError> {
    let manifest = empty_local_profiles_manifest()?;
    if retained_manifest.is_some_and(|retained| retained != manifest.as_slice()) {
        return Err(StoreError::EvidenceUnavailable(
            "Le catalogue retenu ne correspond pas aux dépendances du workflow".to_owned(),
        ));
    }
    let profile = report_profile(definition.profile());
    match compile_local_bindingless_workflow(bytes) {
        Ok(compiled) => Ok(PreparedValidation {
            catalogue_manifest_jcs: manifest,
            outcome: ValidationOutcome::Valid(compiled.into()),
        }),
        Err(LocalWorkflowCompileError::LocalReference(diag)) => {
            let (code, node_id) = match &diag.problem {
                LocalReferenceProblem::DuplicateNode(id) => {
                    ("DuplicateNode", id.as_str().to_owned())
                }
                LocalReferenceProblem::UnknownBinding(id) => {
                    ("UnknownBinding", id.as_str().to_owned())
                }
                LocalReferenceProblem::UnknownNode { node_id, .. } => {
                    ("UnknownNode", node_id.clone())
                }
            };
            let related = (!node_id.is_empty()).then(|| vec![node_id]);
            Ok(PreparedValidation {
                catalogue_manifest_jcs: manifest,
                outcome: ValidationOutcome::Invalid {
                    profile: Some(profile),
                    diagnostic: error_diagnostic(
                        code,
                        diag.pointer,
                        format_local_compile_problem(&diag.problem).to_owned(),
                        related,
                    ),
                },
            })
        }
        Err(LocalWorkflowCompileError::ResultVisibility(diag)) => {
            let (code, message) = format_visibility_problem(&diag.problem);
            Ok(PreparedValidation {
                catalogue_manifest_jcs: manifest,
                outcome: ValidationOutcome::Invalid {
                    profile: Some(profile),
                    diagnostic: error_diagnostic(code, diag.pointer, message.to_owned(), None),
                },
            })
        }
        Err(LocalWorkflowCompileError::BoundLimitExceeded { detail }) => Ok(PreparedValidation {
            catalogue_manifest_jcs: manifest,
            outcome: ValidationOutcome::Invalid {
                profile: Some(profile),
                diagnostic: error_diagnostic("BoundOverflow", "/body".to_owned(), detail, None),
            },
        }),
        Err(LocalWorkflowCompileError::BoundOverflow { actual, limit }) => Ok(PreparedValidation {
            catalogue_manifest_jcs: manifest,
            outcome: ValidationOutcome::Invalid {
                profile: Some(profile),
                diagnostic: error_diagnostic(
                    "BoundOverflow",
                    "/budget/max_step_activations".to_owned(),
                    format!(
                        "La borne statique d'activations ({actual}) dépasse le plafond ({limit})."
                    ),
                    None,
                ),
            },
        }),
        Err(LocalWorkflowCompileError::Automation(AutomationError::ModelCallsForbidden {
            caller,
            ..
        })) => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::ModelCallsForbidden,
            message: format!("Appel modèle interdit dans `{caller}` sous model_policy=forbidden"),
        }),
        Err(LocalWorkflowCompileError::Automation(err)) => {
            Err(capability_unavailable(&err.to_string()))
        }
        Err(err) => Err(capability_unavailable(&err.to_string())),
    }
}

fn validate_decoding_failure(
    text: &str,
    error: DecodeError,
    catalogue_manifest_jcs: Vec<u8>,
) -> PreparedValidation {
    let profile = serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|value| value.get("schema_version").cloned())
        .and_then(|value| serde_json::from_value::<Profile>(value).ok())
        .map(report_profile);
    let (code, pointer, message) = match error {
        DecodeError::InvalidSyntax { line, column } => (
            "InvalidSyntax",
            String::new(),
            format!("Syntaxe JSON invalide à la ligne {line}, colonne {column}."),
        ),
        DecodeError::DuplicateKey {
            pointer,
            line,
            column,
        } => (
            "DuplicateKey",
            pointer,
            format!("Cette clé apparaît plusieurs fois à la ligne {line}, colonne {column}."),
        ),
        DecodeError::InvalidStructure { pointer, reason } => (
            "InvalidStructure",
            pointer,
            format!("Structure du workflow invalide. {reason}."),
        ),
        DecodeError::TooLarge { actual, limit } => (
            "BoundOverflow",
            String::new(),
            format!("Le document contient {actual} octets. La limite est de {limit} octets."),
        ),
        DecodeError::JsonDepth { line, column } => (
            "BoundOverflow",
            String::new(),
            format!("Imbrication JSON excessive à la ligne {line}, colonne {column}."),
        ),
    };
    PreparedValidation {
        catalogue_manifest_jcs,
        outcome: ValidationOutcome::Invalid {
            profile,
            diagnostic: error_diagnostic(code, pointer, message, None),
        },
    }
}

fn validate_with_catalogue(
    store: &UnleashStore,
    entries: &[WorkflowValidationRegistryEntry],
    bytes: &[u8],
    definition: &Definition,
    retained_manifest: Option<Vec<u8>>,
) -> Result<PreparedValidation, StoreError> {
    let profile = definition.profile();
    match profile {
        Profile::V1 => {}
        Profile::V1_1 if definition.bindings().next().is_none() => {}
        _ => {
            return Err(capability_unavailable(
                "La validation sur catalogue est indisponible pour cette définition",
            ));
        }
    }
    let manifest_override = if profile == Profile::V1_1 {
        let manifest = empty_failure_manifest()?;
        if retained_manifest
            .as_ref()
            .is_some_and(|retained| retained != &manifest)
        {
            return Err(StoreError::EvidenceUnavailable(
                "Le catalogue retenu ne correspond pas aux dépendances du workflow".to_owned(),
            ));
        }
        Some(manifest)
    } else {
        retained_manifest
    };
    let roles = definition
        .bindings()
        .map(|(_, binding)| match binding {
            Binding::Fixed { role } => Ok(role),
            Binding::Late { .. } => Err(capability_unavailable(
                "La résolution des liaisons tardives est indisponible",
            )),
        })
        .collect::<Result<Vec<_>, _>>()?;
    let catalogue = resolve_local(store, entries, roles)?;
    let (code, pointer, node_id, message) = match compile_workflow(bytes, &catalogue.documents) {
        Err(CompileWorkflowError::Diagnostic(CompilationDiagnostic::LocalReference(
            LocalReferenceDiagnostic {
                pointer,
                problem: LocalReferenceProblem::UnknownNode { node_id, .. },
            },
        ))) => (
            "UnknownNode",
            pointer,
            node_id,
            "Le nœud référencé est absent de la définition.",
        ),
        Err(CompileWorkflowError::Diagnostic(
            CompilationDiagnostic::IncompatibleResultStatus {
                pointer, producer, ..
            },
        )) => (
            "IncompatibleOutput",
            pointer,
            producer.as_str().to_owned(),
            "La comparaison de la garde est incompatible avec le statut textuel.",
        ),
        Err(CompileWorkflowError::Diagnostic(
            CompilationDiagnostic::IncompatibleResultOutput {
                pointer, producer, ..
            },
        )) => (
            "IncompatibleOutput",
            pointer,
            producer.as_str().to_owned(),
            "La comparaison de la garde est incompatible avec le type déclaré de la sortie.",
        ),
        Ok(compiled) => {
            let unavailable = || capability_unavailable("Besoins du workflow indéterminés");
            if compiled.diagnostics_truncated
                || !compiled.diagnostics.is_empty()
                || !catalogue.supports_local_workflow(definition)
            {
                return Err(unavailable());
            }
            let catalogue_manifest_jcs = catalogue
                .manifest_with_local_contracts(store, entries)?
                .ok_or_else(unavailable)?;
            return Ok(PreparedValidation {
                catalogue_manifest_jcs: manifest_override.unwrap_or(catalogue_manifest_jcs),
                outcome: ValidationOutcome::Valid(compiled.into()),
            });
        }
        Err(_) => {
            return Err(capability_unavailable(
                "La passe de validation requise pour ce workflow est indisponible",
            ));
        }
    };
    // Un segment de pointeur peut être vide, contrairement à un identifiant associé.
    let related_node_ids = (!node_id.is_empty()).then(|| vec![node_id]);
    Ok(PreparedValidation {
        catalogue_manifest_jcs: manifest_override.map_or_else(|| catalogue.manifest(), Ok)?,
        outcome: ValidationOutcome::Invalid {
            profile: Some(report_profile(profile)),
            diagnostic: error_diagnostic(code, pointer, message.to_owned(), related_node_ids),
        },
    })
}

fn error_diagnostic(
    code: &str,
    pointer: String,
    message: String,
    related_node_ids: Option<Vec<String>>,
) -> WorkflowValidationDiagnostic {
    WorkflowValidationDiagnostic {
        code: code.to_owned(),
        severity: WorkflowDiagnosticSeverity::Error,
        pointer,
        message,
        rule: None,
        source_span_ref: None,
        related_node_ids,
        suggestion: None,
    }
}

fn capability_unavailable(message: &str) -> StoreError {
    StoreError::CapabilityDenied {
        reason: ReasonCode::CapabilityUnavailable,
        message: message.to_owned(),
    }
}

fn invalid(message: &str) -> StoreError {
    StoreError::InvalidArgument {
        reason: None,
        message: message.to_owned(),
    }
}

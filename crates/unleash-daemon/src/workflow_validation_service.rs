// SPDX-License-Identifier: Apache-2.0
//! Validation locale des brouillons v1 (REQ-COMP-002, REQ-COMP-004 et REQ-COMP-007).

use std::sync::Arc;

use serde::de::IgnoredAny;
use serde_json::Value;
use unleash_domain::{ProjectId, Revision, Sha256Digest};
use unleash_harness::{
    ast::{Binding, decode},
    compiler::{
        CompilationBounds, CompilationDiagnostic, CompileWorkflowError, CompiledWorkflow,
        compile_workflow,
    },
    profile::Profile,
};
use unleash_protocol::{
    CommandEnvelope, ErrorCode, IpcError, ReasonCode, ReceiptState, RetryClass,
    ValidateWorkflowDraftPayload, WorkflowValidationProjection,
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
use crate::workflow_validation_catalogue::{empty_manifest, resolve_local};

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
            if compiled.profile != Profile::V1 {
                return Err(capability_unavailable(
                    "Le rapport valide exige le profil v1",
                ));
            }
            report.workflow_profile = Some(WorkflowValidationProfile::V1);
            report.status = WorkflowValidationStatus::Valid;
            report.bounds = Some(report_bounds(&compiled.bounds)?);
            report.required_capabilities = Some(Vec::new());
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
    compiled: &CompiledWorkflow,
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

enum ValidationOutcome {
    Invalid {
        profile: Option<WorkflowValidationProfile>,
        diagnostic: WorkflowValidationDiagnostic,
    },
    Valid(CompiledWorkflow),
}

fn prepare_validation(
    store: &UnleashStore,
    session: &AuthenticatedSession,
    project: ProjectId,
    reference: Option<WorkflowCatalogueSnapshotRef>,
    text: &str,
) -> Result<PreparedValidation, StoreError> {
    if let Some(reference) = reference {
        let retained = store.read_workflow_validation_catalogue_manifest(
            project,
            reference,
            session.allowed_projects.as_ref(),
        )?;
        if retained != empty_manifest()? {
            return Err(capability_unavailable(
                "Le manifeste retenu ne correspond pas au catalogue v1 vide pris en charge",
            ));
        }
        return validate_syntax(text, retained);
    }
    let entries = store.read_workflow_validation_registry_entries(project)?;
    if entries.is_empty() {
        return validate_syntax(text, empty_manifest()?);
    }
    validate_output_types(store, &entries, text)
}

fn validate_syntax(
    text: &str,
    catalogue_manifest_jcs: Vec<u8>,
) -> Result<PreparedValidation, StoreError> {
    // La passe syntaxique lit tout le JSON sans convertir ses valeurs ni valider le DSL.
    let Err(error) = serde_json::from_str::<IgnoredAny>(text) else {
        return Err(capability_unavailable(
            "Les passes de validation du workflow après lecture JSON sont indisponibles",
        ));
    };
    Ok(PreparedValidation {
        catalogue_manifest_jcs,
        outcome: ValidationOutcome::Invalid {
            profile: None,
            diagnostic: error_diagnostic(
                "InvalidSyntax",
                String::new(),
                format!(
                    "Syntaxe JSON invalide à la ligne {}, colonne {}.",
                    error.line(),
                    error.column()
                ),
                None,
            ),
        },
    })
}

fn validate_output_types(
    store: &UnleashStore,
    entries: &[WorkflowValidationRegistryEntry],
    text: &str,
) -> Result<PreparedValidation, StoreError> {
    let bytes = text.as_bytes();
    let definition = decode(bytes).map_err(|_| {
        capability_unavailable("La validation sur catalogue exige une définition v1 décodable")
    })?;
    if definition.profile() != Profile::V1 {
        return Err(capability_unavailable(
            "La validation sur catalogue est disponible pour le profil v1",
        ));
    }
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
    let (pointer, producer, message) = match compile_workflow(bytes, &catalogue.documents) {
        Err(CompileWorkflowError::Diagnostic(
            CompilationDiagnostic::IncompatibleResultStatus {
                pointer, producer, ..
            },
        )) => (
            pointer,
            producer,
            "La comparaison de la garde est incompatible avec le statut textuel.",
        ),
        Err(CompileWorkflowError::Diagnostic(
            CompilationDiagnostic::IncompatibleResultOutput {
                pointer, producer, ..
            },
        )) => (
            pointer,
            producer,
            "La comparaison de la garde est incompatible avec le type déclaré de la sortie.",
        ),
        Ok(compiled) => {
            let unavailable = || capability_unavailable("Besoins du workflow indéterminés");
            if compiled.diagnostics_truncated
                || !compiled.diagnostics.is_empty()
                || !catalogue.supports_local_workflow(&definition)
            {
                return Err(unavailable());
            }
            let catalogue_manifest_jcs = catalogue
                .manifest_with_local_contracts(store, entries)?
                .ok_or_else(unavailable)?;
            return Ok(PreparedValidation {
                catalogue_manifest_jcs,
                outcome: ValidationOutcome::Valid(compiled),
            });
        }
        Err(_) => {
            return Err(capability_unavailable(
                "La passe de validation requise pour ce workflow est indisponible",
            ));
        }
    };
    Ok(PreparedValidation {
        catalogue_manifest_jcs: catalogue.manifest()?,
        outcome: ValidationOutcome::Invalid {
            profile: Some(WorkflowValidationProfile::V1),
            diagnostic: error_diagnostic(
                "IncompatibleOutput",
                pointer,
                message.to_owned(),
                Some(vec![producer.as_str().to_owned()]),
            ),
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

// SPDX-License-Identifier: Apache-2.0
//! Validation syntaxique locale des brouillons avec le catalogue v1 vide (REQ-COMP-002).

use std::sync::Arc;

use serde::de::IgnoredAny;
use serde_json::{Value, json};
use unleash_domain::{ProjectId, Revision, Sha256Digest};
use unleash_protocol::{
    CommandEnvelope, ErrorCode, IpcError, ReasonCode, ReceiptState, RetryClass,
    ValidateWorkflowDraftPayload, WorkflowValidationProjection, canonicalize_to_vec,
    workflow_validation::{
        WorkflowCatalogueSnapshotRef, WorkflowDiagnosticSeverity, WorkflowValidationDiagnostic,
        WorkflowValidationProfile, WorkflowValidationStatus,
    },
};
use unleash_store::{
    AggregateKind, CommandMutation, CommitCommandRequest, CommitOutcome, StoreError, UnleashStore,
};

use crate::auth::AuthenticatedSession;
use crate::error::store_error_to_ipc_error;

/// Engage un rapport syntaxique ou rejoue le reçu dans la portée de la session autorisée.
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
    let mutation = match prepare_report(store, session, &envelope) {
        Ok(mutation) => mutation,
        Err(error) => {
            return replay()?.map_or(Err(error), |receipt| {
                Ok(CommitOutcome::IdempotentReplay(receipt))
            });
        }
    };
    let result_ref = format!("workflow-validation:{}", envelope.aggregate_id);
    store.commit_command(CommitCommandRequest {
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
    })
}

fn prepare_report(
    store: &UnleashStore,
    session: &AuthenticatedSession,
    envelope: &CommandEnvelope,
) -> Result<CommandMutation, StoreError> {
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
    let catalogue_manifest_jcs =
        resolve_catalogue(store, session, project, payload.catalogue_snapshot_ref)?;
    // La passe syntaxique lit tout le JSON sans convertir ses valeurs ni valider le DSL.
    let Err(error) = serde_json::from_str::<IgnoredAny>(&draft.text) else {
        return Err(capability_unavailable(
            "Les passes de validation du workflow après lecture JSON sont indisponibles",
        ));
    };

    let report = WorkflowValidationProjection {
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
        diagnostics: vec![WorkflowValidationDiagnostic {
            code: "InvalidSyntax".to_owned(),
            severity: WorkflowDiagnosticSeverity::Error,
            pointer: String::new(),
            message: format!(
                "Syntaxe JSON invalide à la ligne {}, colonne {}.",
                error.line(),
                error.column()
            ),
            rule: None,
            source_span_ref: None,
            related_node_ids: None,
            suggestion: None,
        }],
        diagnostics_truncated: false,
        bounds: None,
        required_capabilities: None,
        normalized_digest: None,
    };
    Ok(CommandMutation::RecordWorkflowValidation {
        report: Box::new(report),
        catalogue_manifest_jcs,
    })
}

fn resolve_catalogue(
    store: &UnleashStore,
    session: &AuthenticatedSession,
    project: ProjectId,
    reference: Option<WorkflowCatalogueSnapshotRef>,
) -> Result<Vec<u8>, StoreError> {
    // Ce manifeste v1 n'épingle aucune référence de registre ou d'opération.
    let supported = canonicalize_to_vec(&json!({
        "schema_version": 1,
        "profiles": [WorkflowValidationProfile::V1],
    }))?;
    if let Some(reference) = reference {
        let retained = store.read_workflow_validation_catalogue_manifest(
            project,
            reference,
            session.allowed_projects.as_ref(),
        )?;
        if retained != supported {
            return Err(capability_unavailable(
                "Le manifeste retenu ne correspond pas au catalogue v1 vide pris en charge",
            ));
        }
        return Ok(retained);
    }
    if !store
        .read_workflow_validation_registry_entries(project)?
        .is_empty()
    {
        return Err(capability_unavailable(
            "La résolution des entrées du registre de validation est indisponible",
        ));
    }
    Ok(supported)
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

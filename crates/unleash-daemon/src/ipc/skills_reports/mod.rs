// SPDX-License-Identifier: Apache-2.0
//! Handlers IPC pour les rôles, skills, évaluations, bindings, canal worker
//! (`RecordClaim`/`RecordObservation`/`RecordJudgment`), découverte/connaissance,
//! rapports/exports et publication d'intégration (6 existants + 39 ops Wave 3B-D).

use super::{
    DaemonRuntimeState, DispatchRequest, DispatchResponse, PreparedCommand, decode_command_payload,
    finish_direct_command, run_prepared_command, simple_prepared_command,
};
use crate::auth::AuthenticatedSession;
use crate::error::store_error_to_ipc_error;
use std::sync::Arc;
use unleash_protocol::CommandEnvelope;
use unleash_protocol::CommandReceipt;
use unleash_protocol::ErrorCode;
use unleash_protocol::IpcError;
use unleash_protocol::QueryEnvelope;
use unleash_protocol::QueryResponse;
use unleash_protocol::ReasonCode;
use unleash_protocol::ReceiptState;
use unleash_protocol::RetryClass;
use unleash_store::AggregateKind;
use unleash_store::CommandMutation;
use unleash_store::CommitOutcome;
use unleash_store::UnleashStore;
use unleash_store::registry_studio::StudioEntryKind;

mod bind_role;
mod commands_studio;
mod integration_publish;
mod primitives;
mod queries_knowledge;
mod queries_studio;
mod reports_exports;
mod studio_helpers;
#[cfg(test)]
mod tests;
mod worker_evidence;
mod worker_evidence_helpers;

use bind_role::cmd_bind_role;
use commands_studio::{
    cmd_change_studio_state, cmd_create_studio_draft, cmd_publish_studio_version,
    cmd_request_skill_evaluation, cmd_save_studio_draft, cmd_validate_studio_draft,
};
use integration_publish::{
    cmd_attach_discovery_receipt, cmd_publish_integration, cmd_rebuild_index,
};
use queries_knowledge::{
    dispatch_read_artifact, query_compare_reports, query_get_integration,
    query_get_report_snapshot, query_list_reports, query_read_evidence, query_search_knowledge,
};
use queries_studio::{
    query_get_binding, query_get_evaluation_report, query_get_studio_draft,
    query_get_studio_version, query_get_version_diff, query_list_version_usages,
    query_search_studio,
};
use reports_exports::{cmd_create_report_snapshot, cmd_export_bundle, cmd_export_report};
use worker_evidence::{cmd_record_claim, cmd_record_judgment, cmd_record_observation};

pub(super) use primitives::{
    DaemonGuardContext, DirectEventParams, DirectReplayOutcome, check_daemon_guard_conn,
    check_direct_replay_tx, compute_store_request_digest, compute_wire_digest, derive_uuid,
    ensure_active_user_principal_tx, ensure_query_project_scope, finalize_verified_replay_receipt,
    has_command_receipt_conn, insert_direct_event_and_outbox_tx, insert_direct_receipt_last_tx,
    invalid_cmd, lookup_verified_command_receipt_meta_conn, paginate_slice, parse_pagination,
    preflight_command_guard, read_committed_receipt_conn, read_snapshot_projection,
    read_verified_cas_bytes_conn,
};
pub(super) use studio_helpers::{deterministic_version_uuid, enforce_target_project_visibility};

const DEFAULT_PAGE_SIZE: u32 = 50;
const MAX_PAGE_SIZE: u32 = 100;
const DEFAULT_EVIDENCE_MAX_BYTES: u32 = 65_536;
const MAX_EVIDENCE_MAX_BYTES: u32 = 512 * 1024;
const DEFAULT_INDEX_REL_PATH: &str = "knowledge/index.sqlite";

pub(super) async fn try_dispatch(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    req: DispatchRequest<'_>,
) -> Option<Result<DispatchResponse, IpcError>> {
    match req {
        DispatchRequest::Query(query) => try_dispatch_query(state, session, query)
            .await
            .map(|res| res.map(DispatchResponse::Query)),
        DispatchRequest::Command { cmd, .. } => try_dispatch_command(state, session, cmd)
            .await
            .map(|res| res.map(DispatchResponse::Command)),
    }
}

async fn try_dispatch_query(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Option<Result<QueryResponse, IpcError>> {
    match query.query_type.as_str() {
        "GetDiscoveryReceipt" => Some(
            crate::discovery_receipt_service::get(Arc::clone(&state.store), session, query.clone())
                .await,
        ),
        "ReadArtifact" => Some(dispatch_read_artifact(state, session, query).await),
        "SearchRoles" => {
            Some(query_search_studio(state, session, query, StudioEntryKind::Role).await)
        }
        "SearchSkills" => {
            Some(query_search_studio(state, session, query, StudioEntryKind::Skill).await)
        }
        "GetRoleDraft" => {
            Some(query_get_studio_draft(state, session, query, StudioEntryKind::Role).await)
        }
        "GetSkillDraft" => {
            Some(query_get_studio_draft(state, session, query, StudioEntryKind::Skill).await)
        }
        "GetRoleVersion" => {
            Some(query_get_studio_version(state, session, query, StudioEntryKind::Role).await)
        }
        "GetSkillVersion" => {
            Some(query_get_studio_version(state, session, query, StudioEntryKind::Skill).await)
        }
        "GetEvaluationReport" => Some(query_get_evaluation_report(state, session, query).await),
        "GetBinding" => Some(query_get_binding(state, session, query).await),
        "GetVersionDiff" => Some(query_get_version_diff(state, session, query).await),
        "ListVersionUsages" => Some(query_list_version_usages(state, session, query).await),
        "ReadEvidence" => Some(query_read_evidence(state, session, query).await),
        "SearchKnowledge" => Some(query_search_knowledge(state, session, query).await),
        "GetIntegration" => Some(query_get_integration(state, session, query).await),
        "GetReportSnapshot" => Some(query_get_report_snapshot(state, session, query).await),
        "ListReports" => Some(query_list_reports(state, session, query).await),
        "CompareReports" => Some(query_compare_reports(state, session, query).await),
        _ => None,
    }
}

async fn try_dispatch_command(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Option<Result<CommandReceipt, IpcError>> {
    match cmd.command_type.as_str() {
        "RecordDiscoveryDecision" => Some(
            match commit_discovery_decision(Arc::clone(&state.store), session, cmd.clone()).await {
                Ok(outcome) => Ok(finish_direct_command(state, outcome, 1, false).await),
                Err(err) => Err(err),
            },
        ),
        "PrepareIntegration" => Some(
            match crate::prepare_integration_service::commit(state, session, cmd.clone()).await {
                Ok(outcome) => Ok(finish_direct_command(state, outcome, 1, false).await),
                Err(err) => Err(err),
            },
        ),
        "DeclareWorkIntent" => Some(match prepare_declare_work_intent(session, cmd.clone()) {
            Ok(prepared) => run_prepared_command(state, session, prepared).await,
            Err(err) => Err(err),
        }),
        "DiscoverResources" => Some(match prepare_discover_resources(session, cmd.clone()) {
            Ok(prepared) => run_prepared_command(state, session, prepared).await,
            Err(err) => Err(err),
        }),
        "CreateRoleDraft" => {
            Some(cmd_create_studio_draft(state, session, cmd, StudioEntryKind::Role).await)
        }
        "CreateSkillDraft" => {
            Some(cmd_create_studio_draft(state, session, cmd, StudioEntryKind::Skill).await)
        }
        "SaveRoleDraft" => {
            Some(cmd_save_studio_draft(state, session, cmd, StudioEntryKind::Role).await)
        }
        "SaveSkillDraft" => {
            Some(cmd_save_studio_draft(state, session, cmd, StudioEntryKind::Skill).await)
        }
        "ValidateRole" => {
            Some(cmd_validate_studio_draft(state, session, cmd, StudioEntryKind::Role).await)
        }
        "ValidateSkill" => {
            Some(cmd_validate_studio_draft(state, session, cmd, StudioEntryKind::Skill).await)
        }
        "RequestSkillEvaluation" => Some(cmd_request_skill_evaluation(state, session, cmd).await),
        "PublishRoleVersion" => {
            Some(cmd_publish_studio_version(state, session, cmd, StudioEntryKind::Role).await)
        }
        "PublishSkillVersion" => {
            Some(cmd_publish_studio_version(state, session, cmd, StudioEntryKind::Skill).await)
        }
        "DeprecateRoleVersion" => {
            Some(cmd_change_studio_state(state, session, cmd, StudioEntryKind::Role, true).await)
        }
        "DeprecateSkillVersion" => {
            Some(cmd_change_studio_state(state, session, cmd, StudioEntryKind::Skill, true).await)
        }
        "RevokeRoleVersion" => {
            Some(cmd_change_studio_state(state, session, cmd, StudioEntryKind::Role, false).await)
        }
        "RevokeSkillVersion" => {
            Some(cmd_change_studio_state(state, session, cmd, StudioEntryKind::Skill, false).await)
        }
        "BindRole" => Some(cmd_bind_role(state, session, cmd).await),
        "RecordClaim" => Some(cmd_record_claim(state, session, cmd).await),
        "RecordObservation" => Some(cmd_record_observation(state, session, cmd).await),
        "RecordJudgment" => Some(cmd_record_judgment(state, session, cmd).await),
        "AttachDiscoveryReceipt" => Some(cmd_attach_discovery_receipt(state, session, cmd).await),
        "RebuildIndex" => Some(cmd_rebuild_index(state, session, cmd).await),
        "PublishIntegration" => Some(cmd_publish_integration(state, session, cmd).await),
        "CreateReportSnapshot" => Some(cmd_create_report_snapshot(state, session, cmd).await),
        "ExportReport" => Some(cmd_export_report(state, session, cmd).await),
        "ExportBundle" => Some(cmd_export_bundle(state, session, cmd).await),
        _ => None,
    }
}

// ============================================================================
// Handlers existants (F009 / F010) préservés à l'identique
// ============================================================================

fn prepare_declare_work_intent(
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
) -> Result<PreparedCommand, IpcError> {
    let command_id = cmd.command_id;
    let invalid = || {
        IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "DeclareWorkIntent requiert un projet, un agrégat et une proposition valides",
            RetryClass::Never,
        )
        .with_command_id(command_id)
    };
    if cmd
        .project_id
        .is_none_or(|project| project.as_uuid().is_nil())
        || cmd.aggregate_id.is_nil()
    {
        return Err(invalid());
    }
    let payload: unleash_protocol::DeclareWorkIntentPayload = decode_command_payload(
        &cmd,
        "DeclareWorkIntent requiert un projet, un agrégat et une proposition valides",
    )?;
    Ok(simple_prepared_command(
        session,
        cmd,
        AggregateKind::DiscoveryIntent,
        ReceiptState::Completed,
        None,
        CommandMutation::DeclareWorkIntent(Box::new(payload)),
        Vec::new(),
    ))
}

async fn commit_discovery_decision(
    store: Arc<UnleashStore>,
    session: &AuthenticatedSession,
    command: CommandEnvelope,
) -> Result<CommitOutcome, IpcError> {
    let command_id = command.command_id;
    let actor = session.actor_id.clone();
    tokio::task::spawn_blocking(move || store.record_discovery_decision(command, actor))
        .await
        .map_err(|_| {
            IpcError::new(
                ErrorCode::InternalFailure,
                None,
                "Engagement interrompu, inspecter le reçu de décision de découverte",
                RetryClass::AfterReconciliation,
            )
            .with_command_id(command_id)
        })?
        .map_err(|error| store_error_to_ipc_error(&error, Some(command_id)))
}

fn prepare_discover_resources(
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
) -> Result<PreparedCommand, IpcError> {
    let command_id = cmd.command_id;
    let invalid = || {
        IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "DiscoverResources requiert un agrégat distinct et la portée du projet de la commande",
            RetryClass::Never,
        )
        .with_command_id(command_id)
    };
    let payload: unleash_protocol::DiscoverResourcesPayload = decode_command_payload(
        &cmd,
        "DiscoverResources requiert un agrégat distinct et la portée du projet de la commande",
    )?;
    if cmd.project_id != Some(payload.scope.project_id)
        || cmd.aggregate_id.is_nil()
        || cmd.aggregate_id == payload.intent_id
    {
        return Err(invalid());
    }
    if payload.opaque_cursor.is_some() {
        return Err(IpcError::from_reason(
            ReasonCode::DiscoveryCursorExpired,
            "La collecte du curseur de découverte n'est plus servie",
        )
        .with_command_id(command_id));
    }
    let result_ref = unleash_protocol::discovery_query_result_ref(cmd.aggregate_id);
    Ok(simple_prepared_command(
        session,
        cmd,
        AggregateKind::DiscoveryQuery,
        ReceiptState::Completed,
        Some(result_ref),
        CommandMutation::DiscoverResources(Box::new(payload)),
        Vec::new(),
    ))
}

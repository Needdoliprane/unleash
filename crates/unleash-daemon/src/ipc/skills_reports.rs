// SPDX-License-Identifier: Apache-2.0
//! Handlers IPC pour les rôles, skills, évaluations, bindings, canal worker
//! (`RecordClaim`/`RecordObservation`/`RecordJudgment`), découverte/connaissance,
//! rapports/exports et publication d'intégration (6 existants + 39 ops Wave 3B-D).

use std::collections::HashSet;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::time::timeout;
use unleash_domain::{
    ActionId, ActorId, CommandId, DiscoveryReceiptId, DraftId, EvidenceId, LeaseId, ProjectId,
    ReceiptId, RegistryVersionId, Revision, RunId, Sequence, Sha256Digest, StreamId, TimestampMs,
};
use unleash_protocol::dto::{
    AttachDiscoveryReceiptPayload, BindRolePayload, CompareReportsQuery, CompareReportsResponse,
    CreateReportSnapshotPayload, CreateRoleDraftPayload, CreateSkillDraftPayload,
    DeprecateRoleVersionPayload, DeprecateSkillVersionPayload, DiscoveryUseKind,
    EvaluationReportProjection, ExportBundlePayload, ExportReportPayload, GetBindingQuery,
    GetEvaluationReportQuery, GetIntegrationQuery, GetIntegrationResponse, GetReportSnapshotQuery,
    GetRoleDraftQuery, GetRoleVersionQuery, GetSkillDraftQuery, GetSkillVersionQuery,
    GetVersionDiffQuery, IntegrationPublicationProjection,
    IntegrationPublicationState as WirePubState,
    IntegrationReconciliationStatus as WireReconcileStatus, JudgmentVerdict, KnowledgeEntryItem,
    ListReportsQuery as WireListReportsQuery, ListReportsResponse, ListVersionUsagesQuery,
    ListVersionUsagesResponse, PublishIntegrationPayload, PublishRoleVersionPayload,
    PublishSkillVersionPayload, PublishedVersionState, ReadEvidenceQuery as WireReadEvidenceQuery,
    ReadEvidenceResponse, RebuildIndexPayload, RecordClaimPayload, RecordJudgmentPayload,
    RecordObservationPayload, RegistryDraftProjection, RegistrySearchItem, RegistrySearchResponse,
    RegistryVersionProjection, ReportDiffEntry, ReportFormat as WireReportFormat,
    ReportRowProjection, ReportSnapshotProjection, ReportSummaryItem,
    RequestSkillEvaluationPayload, RevokeRoleVersionPayload, RevokeSkillVersionPayload,
    RoleBindingProjection, SaveRoleDraftPayload, SaveSkillDraftPayload, ScopeKind,
    SearchKnowledgeQuery as WireSearchKnowledgeQuery, SearchKnowledgeResponse, SearchRolesQuery,
    SearchSkillsQuery, TypedRef, ValidateRolePayload, ValidateSkillPayload, VersionArtifactKind,
    VersionDiffEntry, VersionDiffResponse, VersionUsageItem,
};
use unleash_protocol::{
    ClientKind, CommandEnvelope, CommandReceipt, ErrorCode, EventCursor, GitObjectFormat,
    GitObjectId, InventoryCoverageStatus, IpcError, QueryEnvelope, QueryResponse, ReasonCode,
    ReceiptState, RetryClass, canonical_sha256, canonicalize_to_vec, is_worktree_branch_ref,
};
use unleash_store::integration_publication::{
    GitReconciliationStatus, IntegrationCommandContext, IntegrationPublicationState,
    PublishIntegrationRequest,
};
use unleash_store::knowledge_index::{
    AttachDiscoveryReceiptRequest, DiscoveryUseKind as StoreDiscoveryUseKind,
    KnowledgeCommandContext, KnowledgeEntityKind, KnowledgeFreshnessStatus, RebuildIndexRequest,
    RequiredFreshness, SearchKnowledgeQuery as StoreSearchKnowledgeQuery,
    SourceSnapshotConsistency, SourceSnapshotKind,
};
use unleash_store::registry_studio::{
    ChangeVersionStateRequest, CreateRegistryDraftRequest, PublicationState,
    PublishRegistryVersionRequest, RegistryBundleDocument, RegistryDraftDetail, RegistryScopeKind,
    RegistryVersionDetail, RegistryVersionRecord, RequestSkillEvaluationRequest,
    SaveRegistryDraftRequest, StudioEntryKind, ValidateRegistryDraftRequest,
};
use unleash_store::reports::{
    CreateReportSnapshotRequest, EXPORT_DESTINATION_CLIENT_STREAM, ExportBundleRequest,
    ExportBundleTarget, ExportReportRequest, ListReportsQuery as StoreListReportsQuery,
    REPORT_BOUNDARY_CURRENT_SNAPSHOT, ReadEvidenceQuery as StoreReadEvidenceQuery,
    ReportFormat as StoreReportFormat, ReportSnapshotRecord,
};
use unleash_store::{
    AcquireLeaseRequest, AggregateKind, CommandMutation, CommitOutcome, ContractualClosureRequest,
    DirectIntegrationTarget, INVENTORY_OBSERVER_PRINCIPAL, IntegrationCandidateId,
    IntegrationCandidateRecord, IntegrationTargetPrecondition, LateSlotBindingRequest,
    PrepareObjectRequest, PublishObjectReferenceRequest, StoreError, TrustedObservationRecord,
    UnleashStore, WorkerClaimRecord, WriteCriticality,
};
use uuid::Uuid;

use crate::auth::{AuthenticatedSession, Capability};
use crate::error::store_error_to_ipc_error;
use crate::git_inspector;

use super::{
    DaemonRuntimeState, DispatchRequest, DispatchResponse, PreparedCommand,
    access_denied_projection, decode_command_payload, decode_query_payload, finish_direct_command,
    internal_ipc_error, invalid_projection, publish_committed_events_ordered,
    query_projection_response, run_prepared_command, simple_prepared_command,
};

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
        "ReadArtifact" => Some(
            crate::discovery_receipt_service::read(
                Arc::clone(&state.store),
                session,
                query.clone(),
            )
            .await,
        ),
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

// ============================================================================
// Queries Rôles & Skills (Search*, Get*Draft, Get*Version, GetEvaluationReport, Diff, Usages)
// ============================================================================

async fn query_search_studio(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
    kind: StudioEntryKind,
) -> Result<QueryResponse, IpcError> {
    let (term, scope_kind, status_filter, page_size, opaque_cursor) =
        if kind == StudioEntryKind::Role {
            let q: SearchRolesQuery = decode_query_payload(query)?;
            (
                q.query,
                q.scope_kind,
                q.status,
                q.page_size,
                q.opaque_cursor,
            )
        } else {
            let q: SearchSkillsQuery = decode_query_payload(query)?;
            (
                q.query,
                q.scope_kind,
                q.status,
                q.page_size,
                q.opaque_cursor,
            )
        };
    ensure_query_project_scope(session, query.project_id)?;
    let (limit, offset) = parse_pagination(page_size, opaque_cursor.as_deref())?;
    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store = Arc::clone(&state.store);

    let snapshot = tokio::task::spawn_blocking(move || {
        read_snapshot_projection(&store, move |conn| {
            let mut items = collect_studio_search_items_sql(
                conn,
                kind,
                term.as_deref(),
                scope_kind,
                status_filter.as_deref(),
                explicit_project,
                allowed.as_ref(),
            )?;
            items.sort_by(|a, b| {
                a.id.cmp(&b.id)
                    .then_with(|| a.namespace.cmp(&b.namespace))
                    .then_with(|| b.version.cmp(&a.version))
            });
            let (page, next_cursor) = paginate_slice(items, limit, offset);
            Ok(RegistrySearchResponse {
                items: page,
                next_cursor,
            })
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Recherche de registre interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}

async fn query_get_studio_draft(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
    kind: StudioEntryKind,
) -> Result<QueryResponse, IpcError> {
    let draft_id_raw = if kind == StudioEntryKind::Role {
        let q: GetRoleDraftQuery = decode_query_payload(query)?;
        q.draft_id
    } else {
        let q: GetSkillDraftQuery = decode_query_payload(query)?;
        q.draft_id
    };
    let draft_id: DraftId = draft_id_raw.parse().map_err(|_| invalid_projection())?;
    ensure_query_project_scope(session, query.project_id)?;
    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store = Arc::clone(&state.store);

    let snapshot = tokio::task::spawn_blocking(move || {
        let detail = if kind == StudioEntryKind::Role {
            store.get_role_draft(draft_id)?
        } else {
            store.get_skill_draft(draft_id)?
        };
        enforce_registry_read_scope(
            detail.value.draft.scope_kind,
            &detail.value.draft.scope_owner_key,
            explicit_project,
            allowed.as_ref(),
        )?;
        Ok::<_, StoreError>(unleash_store::SnapshotProjection {
            value: map_draft_detail_to_wire(&detail.value),
            cursor: detail.cursor,
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture du brouillon interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}

async fn query_get_studio_version(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
    kind: StudioEntryKind,
) -> Result<QueryResponse, IpcError> {
    let (reg_ver_id, logical_id, ver_num) = if kind == StudioEntryKind::Role {
        let q: GetRoleVersionQuery = decode_query_payload(query)?;
        (q.registry_version_id, q.role_id, q.version)
    } else {
        let q: GetSkillVersionQuery = decode_query_payload(query)?;
        (q.registry_version_id, q.skill_id, q.version)
    };
    if reg_ver_id.is_none()
        && (logical_id.as_deref().is_none_or(str::is_empty) || ver_num.is_none())
    {
        return Err(invalid_projection());
    }
    ensure_query_project_scope(session, query.project_id)?;
    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store = Arc::clone(&state.store);

    let snapshot = tokio::task::spawn_blocking(move || {
        let resolved_id = store.read_snapshot(|conn, _| {
            resolve_registry_version_string_conn(
                conn,
                kind,
                reg_ver_id,
                logical_id.as_deref(),
                ver_num.map(u64::from),
                explicit_project,
            )
        })?;
        let store_q = unleash_store::registry_studio::GetRegistryVersionQuery {
            registry_version_id: resolved_id,
            reject_if_revoked: false,
            reject_if_deprecated: false,
        };
        let detail = if kind == StudioEntryKind::Role {
            store.get_role_version(store_q)?
        } else {
            store.get_skill_version(store_q)?
        };
        enforce_registry_read_scope(
            detail.value.version.scope_kind,
            &detail.value.version.scope_owner_key,
            explicit_project,
            allowed.as_ref(),
        )?;
        Ok::<_, StoreError>(unleash_store::SnapshotProjection {
            value: map_version_detail_to_wire(&detail.value),
            cursor: detail.cursor,
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture de version de registre interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}

async fn query_get_evaluation_report(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: GetEvaluationReportQuery = decode_query_payload(query)?;
    let eval_uuid =
        Uuid::parse_str(input.evaluation_report_id.trim()).map_err(|_| invalid_projection())?;
    ensure_query_project_scope(session, query.project_id)?;
    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store = Arc::clone(&state.store);

    let snapshot = tokio::task::spawn_blocking(move || {
        let detail = store.get_evaluation_report(eval_uuid)?;
        store.read_snapshot(|conn, _| {
            enforce_eval_subject_scope_conn(
                conn,
                &detail.value.subject_kind,
                &detail.value.subject_id,
                explicit_project,
                allowed.as_ref(),
            )
        })?;
        let proj = EvaluationReportProjection {
            evaluation_report_id: detail.value.evaluation_report_id.to_string(),
            subject_kind: detail.value.subject_kind,
            subject_id: detail.value.subject_id,
            required_checks: detail.value.required_checks.join(", "),
            judge_policy: detail.value.judge_policy,
            result: detail.value.result,
            content_hash: detail.value.content_hash,
            created_at_ms: detail.value.created_at_ms.as_i64(),
        };
        Ok::<_, StoreError>(unleash_store::SnapshotProjection {
            value: proj,
            cursor: detail.cursor,
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture du rapport d'évaluation interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}

async fn query_get_binding(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: GetBindingQuery = decode_query_payload(query)?;
    if input.slot_id.trim().is_empty() {
        return Err(invalid_projection());
    }
    ensure_query_project_scope(session, query.project_id)?;
    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store = Arc::clone(&state.store);

    let snapshot = tokio::task::spawn_blocking(move || {
        store.read_snapshot(|conn, _| {
            enforce_run_project_scope_sql(conn, input.run_id, explicit_project, allowed.as_ref())
        })?;
        let binding = store.get_binding(input.run_id, &input.slot_id)?;
        let proj = RoleBindingProjection {
            run_id: binding.value.run_id,
            slot_id: binding.value.slot_id,
            bound_versions_hash: binding.value.bound_versions_hash.as_prefixed_str(),
            bound_event_id: binding.value.bound_event_id.clone(),
            state: binding.value.state,
        };
        Ok::<_, StoreError>(unleash_store::SnapshotProjection {
            value: proj,
            cursor: binding.cursor,
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture du binding de rôle interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}

async fn query_get_version_diff(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: GetVersionDiffQuery = decode_query_payload(query)?;
    if input.left_ref.trim().is_empty()
        || input.right_ref.trim().is_empty()
        || input.left_ref.trim().ends_with("latest")
        || input.right_ref.trim().ends_with("latest")
    {
        return Err(invalid_projection());
    }
    ensure_query_project_scope(session, query.project_id)?;
    let (limit, offset) = parse_pagination(input.page_size, input.opaque_cursor.as_deref())?;
    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store = Arc::clone(&state.store);

    let snapshot = tokio::task::spawn_blocking(move || {
        let (all_entries, missing_sections) = match input.kind {
            VersionArtifactKind::Role | VersionArtifactKind::Skill => {
                let kind = if input.kind == VersionArtifactKind::Role {
                    StudioEntryKind::Role
                } else {
                    StudioEntryKind::Skill
                };
                (
                    compute_registry_version_diff(
                        &store,
                        kind,
                        &input.left_ref,
                        &input.right_ref,
                        explicit_project,
                        allowed.as_ref(),
                    )?,
                    Vec::new(),
                )
            }
            VersionArtifactKind::Workflow => store.read_snapshot(|conn, _| {
                compute_workflow_version_diff_conn(
                    conn,
                    &input.left_ref,
                    &input.right_ref,
                    explicit_project,
                    allowed.as_ref(),
                )
            })?,
            VersionArtifactKind::Automation => store.read_snapshot(|conn, _| {
                compute_automation_version_diff_conn(
                    conn,
                    &input.left_ref,
                    &input.right_ref,
                    explicit_project,
                    allowed.as_ref(),
                )
            })?,
            _ => {
                return Err(StoreError::InvalidArgument {
                    reason: None,
                    message: String::from("nature d'artefact inconnue"),
                });
            }
        };

        let (entries, next_cursor) = paginate_slice(all_entries, limit, offset);
        let lines = entries
            .iter()
            .map(|e| {
                format!(
                    "{} {}: {} -> {}",
                    e.change_kind,
                    e.path,
                    e.before.as_deref().unwrap_or("<none>"),
                    e.after.as_deref().unwrap_or("<none>")
                )
            })
            .collect();
        let truncated = next_cursor.is_some();
        let cursor = store.latest_event_cursor()?;
        Ok::<_, StoreError>(unleash_store::SnapshotProjection {
            value: VersionDiffResponse {
                kind: input.kind,
                left_ref: input.left_ref,
                right_ref: input.right_ref,
                entries,
                lines,
                missing_sections,
                truncated,
                next_cursor,
            },
            cursor,
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Comparaison de versions interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}

fn compute_registry_version_diff(
    store: &UnleashStore,
    kind: StudioEntryKind,
    left_ref: &str,
    right_ref: &str,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Vec<VersionDiffEntry>, StoreError> {
    let (left_id, right_id) = store.read_snapshot(|conn, _| {
        let l_rec = resolve_version_by_ref_conn(conn, Some(kind), left_ref)?;
        let r_rec = resolve_version_by_ref_conn(conn, Some(kind), right_ref)?;
        enforce_registry_read_scope(
            l_rec.scope_kind,
            &l_rec.scope_owner_key,
            explicit_project,
            allowed,
        )?;
        enforce_registry_read_scope(
            r_rec.scope_kind,
            &r_rec.scope_owner_key,
            explicit_project,
            allowed,
        )?;
        Ok((l_rec.registry_version_id, r_rec.registry_version_id))
    })?;
    let diff = store.get_version_diff(left_id, right_id)?;
    Ok(diff
        .value
        .component_diffs
        .into_iter()
        .filter(|c| !c.equal)
        .map(|c| VersionDiffEntry {
            path: c.component,
            change_kind: String::from("modified"),
            before: Some(c.left_digest.as_prefixed_str()),
            after: Some(c.right_digest.as_prefixed_str()),
        })
        .chain(
            diff.value
                .added_permissions
                .into_iter()
                .map(|p| VersionDiffEntry {
                    path: format!("permissions.{p}"),
                    change_kind: String::from("added"),
                    before: None,
                    after: Some(p),
                }),
        )
        .chain(
            diff.value
                .removed_permissions
                .into_iter()
                .map(|p| VersionDiffEntry {
                    path: format!("permissions.{p}"),
                    change_kind: String::from("removed"),
                    before: Some(p),
                    after: None,
                }),
        )
        .chain(
            diff.value
                .added_dependencies
                .into_iter()
                .map(|d| VersionDiffEntry {
                    path: format!("dependencies.{d}"),
                    change_kind: String::from("added"),
                    before: None,
                    after: Some(d),
                }),
        )
        .chain(
            diff.value
                .removed_dependencies
                .into_iter()
                .map(|d| VersionDiffEntry {
                    path: format!("dependencies.{d}"),
                    change_kind: String::from("removed"),
                    before: Some(d),
                    after: None,
                }),
        )
        .collect())
}

async fn query_list_version_usages(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: ListVersionUsagesQuery = decode_query_payload(query)?;
    if input.version_id.trim().is_empty() {
        return Err(invalid_projection());
    }
    ensure_query_project_scope(session, query.project_id)?;
    let (limit, offset) = parse_pagination(input.page_size, input.opaque_cursor.as_deref())?;
    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store = Arc::clone(&state.store);

    let snapshot = tokio::task::spawn_blocking(move || {
        read_snapshot_projection(&store, move |conn| {
            let mut raw_items = match input.kind {
                VersionArtifactKind::Role | VersionArtifactKind::Skill => {
                    let kind = if input.kind == VersionArtifactKind::Role {
                        StudioEntryKind::Role
                    } else {
                        StudioEntryKind::Skill
                    };
                    let rec = resolve_version_by_ref_conn(conn, Some(kind), &input.version_id)?;
                    enforce_registry_read_scope(
                        rec.scope_kind,
                        &rec.scope_owner_key,
                        explicit_project,
                        allowed.as_ref(),
                    )?;
                    list_registry_version_usages_sql(conn, &rec)?
                }
                VersionArtifactKind::Workflow => list_workflow_version_usages_sql(
                    conn,
                    &input.version_id,
                    explicit_project,
                    allowed.as_ref(),
                )?,
                VersionArtifactKind::Automation => list_automation_version_usages_sql(
                    conn,
                    &input.version_id,
                    explicit_project,
                    allowed.as_ref(),
                )?,
                _ => {
                    return Err(StoreError::InvalidArgument {
                        reason: None,
                        message: String::from("nature d'artefact inconnue"),
                    });
                }
            };
            raw_items.retain(|item| {
                let p_ok = item
                    .project_id
                    .is_none_or(|p| allowed.as_ref().is_none_or(|set| set.contains(&p)));
                let e_ok = explicit_project.is_none_or(|ep| item.project_id == Some(ep));
                p_ok && e_ok
            });
            let (items, next_cursor) = paginate_slice(raw_items, limit, offset);
            Ok(ListVersionUsagesResponse { items, next_cursor })
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture des usages de version interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}

// ============================================================================
// Queries Connaissance, Intégration, Rapports & Preuves
// ============================================================================

async fn query_read_evidence(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: WireReadEvidenceQuery = decode_query_payload(query)?;
    ensure_query_project_scope(session, query.project_id)?;
    let max_bytes = input
        .max_bytes
        .unwrap_or(DEFAULT_EVIDENCE_MAX_BYTES)
        .min(MAX_EVIDENCE_MAX_BYTES);
    if max_bytes == 0 {
        return Err(invalid_projection());
    }
    let offset = input.offset.unwrap_or(0);
    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store = Arc::clone(&state.store);

    let snapshot = tokio::task::spawn_blocking(move || {
        store.read_snapshot(|conn, _| {
            enforce_evidence_project_scope_sql(
                conn,
                input.evidence_id,
                explicit_project,
                allowed.as_ref(),
            )
        })?;
        let page = store.read_evidence(StoreReadEvidenceQuery {
            evidence_id: Some(input.evidence_id.as_uuid()),
            run_id: None,
            action_id: None,
            kind: None,
            availability: None,
            limit: Some(1),
            offset: Some(0),
        })?;
        let view = page
            .value
            .observations
            .into_iter()
            .chain(page.value.claims)
            .chain(page.value.judgments)
            .next()
            .ok_or_else(|| StoreError::ContractViolation {
                reason: Some(ReasonCode::EvidenceMissing),
                message: format!("preuve '{}' introuvable", input.evidence_id),
            })?;

        let media_fallback = view
            .media_type
            .unwrap_or_else(|| String::from("application/octet-stream"));
        let byte_fallback = view.byte_length.unwrap_or(0);
        let (total_bytes, media_type, content, has_more) = read_evidence_slice_content(
            &store,
            &view.availability,
            view.object_state.as_deref(),
            view.object_hash,
            &media_fallback,
            byte_fallback,
            offset,
            max_bytes,
        );

        let summary = format!(
            "{}:{} (producer={})",
            view.kind.as_str(),
            view.snapshot_ref.as_deref().unwrap_or("none"),
            view.producer_id
        );
        let resp = ReadEvidenceResponse {
            evidence_id: EvidenceId::from_uuid(view.evidence_id),
            kind: view.kind.as_str().to_owned(),
            action_id: view.action_id,
            run_id: view.run_id,
            snapshot_ref: view.snapshot_ref,
            object_hash: view.object_hash,
            producer_id: view.producer_id,
            observed_at_ms: view.observed_at_ms.as_i64(),
            availability: view.availability,
            summary,
            media_type,
            total_bytes,
            offset,
            content,
            has_more,
        };
        Ok::<_, StoreError>(unleash_store::SnapshotProjection {
            value: resp,
            cursor: page.cursor,
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture de preuve interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Extraction bornée d'un objet CAS de preuve"
)]
fn read_evidence_slice_content(
    store: &UnleashStore,
    availability: &str,
    object_state: Option<&str>,
    object_hash: Sha256Digest,
    media_fallback: &str,
    byte_fallback: u64,
    offset: u64,
    max_bytes: u32,
) -> (u64, String, Option<String>, bool) {
    if availability != "available" || object_state != Some("live") {
        return (byte_fallback, media_fallback.to_owned(), None, false);
    }
    match store.read_verified_object_bytes(object_hash) {
        Ok(bytes) => {
            let total = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
            let start = usize::try_from(offset)
                .unwrap_or(bytes.len())
                .min(bytes.len());
            let max_len = usize::try_from(max_bytes).unwrap_or(DEFAULT_EVIDENCE_MAX_BYTES as usize);
            let end = start.saturating_add(max_len).min(bytes.len());
            let slice = bytes.get(start..end).unwrap_or(&[]);
            let text = String::from_utf8_lossy(slice).into_owned();
            let more = end < bytes.len();
            (total, media_fallback.to_owned(), Some(text), more)
        }
        Err(_) => (byte_fallback, media_fallback.to_owned(), None, false),
    }
}

async fn query_search_knowledge(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: WireSearchKnowledgeQuery = decode_query_payload(query)?;
    ensure_query_project_scope(session, query.project_id)?;
    let Some(project_id) = query.project_id else {
        return Err(invalid_projection());
    };
    let (limit, _) = parse_pagination(input.page_size, input.opaque_cursor.as_deref())?;
    let entity_kinds = map_knowledge_entity_kinds(input.kinds.as_deref())?;
    let required_freshness = match input.freshness.as_deref() {
        Some("fresh") => RequiredFreshness::Current,
        Some("stale" | "any") | None => RequiredFreshness::CurrentOrExplicitlyPartial,
        Some(_) => return Err(invalid_projection()),
    };

    let limit_u32 = u32::try_from(limit).unwrap_or(DEFAULT_PAGE_SIZE);
    let store = Arc::clone(&state.store);
    let result = tokio::task::spawn_blocking(move || {
        store.search_knowledge(StoreSearchKnowledgeQuery {
            project_id,
            query: input.query.unwrap_or_default(),
            entity_kinds,
            required_freshness,
            limit: Some(limit_u32),
            opaque_cursor: input.opaque_cursor,
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Recherche de connaissances interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    let freshness_label = match result.freshness.status {
        KnowledgeFreshnessStatus::Current => "fresh",
        KnowledgeFreshnessStatus::Stale => "stale",
        KnowledgeFreshnessStatus::Unavailable => "unknown",
    };
    let confidence_label = match result.freshness.status {
        KnowledgeFreshnessStatus::Current => "verified",
        KnowledgeFreshnessStatus::Stale => "inferred",
        KnowledgeFreshnessStatus::Unavailable => "unverified",
    };
    let items = result
        .items
        .into_iter()
        .map(|it| KnowledgeEntryItem {
            entry_id: it.entity_id,
            kind: match it.entity_kind {
                KnowledgeEntityKind::SourceSnapshot => String::from("snapshot"),
                KnowledgeEntityKind::Workspace => String::from("artifact"),
                KnowledgeEntityKind::DiscoveryReceipt => String::from("document"),
                KnowledgeEntityKind::RegistryEntry => String::from("symbol"),
            },
            title: it.reference.clone(),
            freshness: String::from(freshness_label),
            confidence: String::from(confidence_label),
            provenance_ref: it.digest.unwrap_or(it.reference),
        })
        .collect();

    query_projection_response(
        query.request_id,
        unleash_store::SnapshotProjection {
            value: SearchKnowledgeResponse {
                items,
                index_generation_id: result.freshness.active_generation_id,
                next_cursor: result.opaque_next_cursor,
            },
            cursor: result.watermark,
        },
    )
}

async fn query_get_integration(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: GetIntegrationQuery = decode_query_payload(query)?;
    if input.integration_id.is_none() && input.candidate_id.is_none() {
        return Err(invalid_projection());
    }
    ensure_query_project_scope(session, query.project_id)?;
    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store = Arc::clone(&state.store);

    let snapshot = tokio::task::spawn_blocking(move || {
        read_snapshot_projection(&store, move |conn| {
            read_get_integration_conn(conn, &input, explicit_project, allowed.as_ref())
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture d'intégration interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}

async fn query_get_report_snapshot(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: GetReportSnapshotQuery = decode_query_payload(query)?;
    let report_id = Uuid::parse_str(input.report_id.trim()).map_err(|_| invalid_projection())?;
    ensure_query_project_scope(session, query.project_id)?;
    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store = Arc::clone(&state.store);

    let snapshot = tokio::task::spawn_blocking(move || {
        let detail = store.get_report_snapshot(report_id)?;
        enforce_report_record_scope(
            detail.value.report.project_id,
            explicit_project,
            allowed.as_ref(),
        )?;
        let content_value = detail
            .value
            .content_utf8
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok());
        let proj = map_report_record_to_wire(
            &detail.value.report,
            content_value.as_ref(),
            &detail.value.missing_sources,
            detail.value.content_available,
        );
        Ok::<_, StoreError>(unleash_store::SnapshotProjection {
            value: proj,
            cursor: detail.cursor,
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture du rapport scellé interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}

async fn query_list_reports(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: WireListReportsQuery = decode_query_payload(query)?;
    ensure_query_project_scope(session, query.project_id)?;
    let (limit, offset) = parse_pagination(input.page_size, input.opaque_cursor.as_deref())?;
    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store_format = input
        .format
        .map(wire_to_store_report_format)
        .transpose()
        .map_err(|e| store_error_to_ipc_error(&e, None))?;
    let store = Arc::clone(&state.store);

    let snapshot = tokio::task::spawn_blocking(move || {
        let raw = store.list_reports(StoreListReportsQuery {
            project_id: explicit_project,
            subject_kind: input.subject_kind,
            subject_id: input.subject_id,
            format: store_format,
            limit: Some(200),
            offset: Some(0),
        })?;
        let filtered = raw
            .value
            .items
            .into_iter()
            .filter(|r| {
                r.project_id
                    .is_none_or(|p| allowed.as_ref().is_none_or(|set| set.contains(&p)))
                    && (allowed.is_none() || r.project_id.is_some())
            })
            .map(|r| ReportSummaryItem {
                report_id: r.report_id.to_string(),
                title: format!("{} {}", r.subject_kind, r.subject_id),
                scope: r.subject_kind.clone(),
                status: if r.missing_sources.is_empty() {
                    String::from("complete")
                } else {
                    String::from("partial")
                },
                verdict: None,
                cost_summary: None,
                format: store_to_wire_report_format(r.format),
                revision: 1,
                created_at_ms: r.created_at_ms.as_i64(),
            })
            .collect::<Vec<_>>();
        let (items, next_cursor) = paginate_slice(filtered, limit, offset);
        Ok::<_, StoreError>(unleash_store::SnapshotProjection {
            value: ListReportsResponse { items, next_cursor },
            cursor: raw.cursor,
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Liste des rapports interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}

async fn query_compare_reports(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: CompareReportsQuery = decode_query_payload(query)?;
    let left_id = Uuid::parse_str(input.left_report_id.trim()).map_err(|_| invalid_projection())?;
    let right_id =
        Uuid::parse_str(input.right_report_id.trim()).map_err(|_| invalid_projection())?;
    ensure_query_project_scope(session, query.project_id)?;
    let (limit, offset) = parse_pagination(input.page_size, input.opaque_cursor.as_deref())?;
    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store = Arc::clone(&state.store);

    let snapshot = tokio::task::spawn_blocking(move || {
        let left = store.get_report_snapshot(left_id)?;
        enforce_report_record_scope(
            left.value.report.project_id,
            explicit_project,
            allowed.as_ref(),
        )?;
        let right = store.get_report_snapshot(right_id)?;
        enforce_report_record_scope(
            right.value.report.project_id,
            explicit_project,
            allowed.as_ref(),
        )?;
        let cmp = store.compare_reports(left_id, right_id)?;
        let entries_all = cmp
            .value
            .section_diffs
            .into_iter()
            .map(|sd| ReportDiffEntry {
                key: sd.section.clone(),
                left_verdict: sd.left_digest.map(|d| d.as_prefixed_str()),
                right_verdict: sd.right_digest.map(|d| d.as_prefixed_str()),
                summary: format!("{} ({})", sd.section, sd.status),
            })
            .collect::<Vec<_>>();
        let (entries, next_cursor) = paginate_slice(entries_all, limit, offset);
        let missing_sections = cmp
            .value
            .missing_sources
            .into_iter()
            .map(|m| format!("{}:{} ({})", m.kind, m.reference, m.reason))
            .collect();
        let truncated = next_cursor.is_some();
        Ok::<_, StoreError>(unleash_store::SnapshotProjection {
            value: CompareReportsResponse {
                left_report_id: input.left_report_id,
                right_report_id: input.right_report_id,
                entries,
                missing_sections,
                truncated,
                next_cursor,
            },
            cursor: cmp.cursor,
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Comparaison de rapports interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}

// ============================================================================
// Commandes Studio Rôles & Skills (Create*, Save*, Validate*, Publish*, Deprecate*, Revoke*, Eval)
// ============================================================================

async fn cmd_create_studio_draft(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    kind: StudioEntryKind,
) -> Result<CommandReceipt, IpcError> {
    if cmd.aggregate_id.is_nil() {
        return Err(invalid_cmd(
            cmd.command_id,
            "aggregate_id non nul requis pour la création d'un brouillon",
        ));
    }
    let (entry_id, wire_scope_kind, scope_owner_key, document) = if kind == StudioEntryKind::Role {
        let p: CreateRoleDraftPayload =
            decode_command_payload(cmd, "Payload CreateRoleDraft invalide ou champs inconnus")?;
        let doc = package_role_bundle_document(
            &p.role_id,
            p.content.as_deref(),
            &p.skills,
            p.provenance_ref.as_deref(),
            p.discovery_receipt_id,
        );
        (p.role_id, p.scope_kind, p.scope_owner_key, doc)
    } else {
        let p: CreateSkillDraftPayload =
            decode_command_payload(cmd, "Payload CreateSkillDraft invalide ou champs inconnus")?;
        let doc = package_skill_bundle_document(
            &p.skill_id,
            &p.content,
            p.contract_ref.as_deref(),
            p.provenance_ref.as_deref(),
            p.discovery_receipt_id,
        );
        (p.skill_id, p.scope_kind, p.scope_owner_key, doc)
    };
    let (scope_kind, scope_owner_key) = resolve_studio_scope(
        wire_scope_kind,
        scope_owner_key.as_deref(),
        cmd.project_id,
        session.allowed_projects.as_ref(),
    )
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let cmd_clone = cmd.clone();
    let sess_clone = session.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        if let Some(replayed) = check_ipc_wire_replay(&store, &actor_id, &cmd_clone, wire_digest)? {
            return Ok::<_, StoreError>((replayed, false));
        }
        ensure_active_user_principal_conn(&store, &sess_clone)?;
        let req = CreateRegistryDraftRequest {
            actor_id: actor_id.clone(),
            command_id: cmd_clone.command_id,
            request_id: cmd_clone.request_id,
            authority_generation: cmd_clone.authority_generation,
            draft_id: Some(DraftId::from_uuid(cmd_clone.aggregate_id)),
            project_id: cmd_clone.project_id,
            scope_kind,
            scope_owner_key,
            entry_id,
            document,
        };
        let res = if kind == StudioEntryKind::Role {
            store.create_role_draft(req)?
        } else {
            store.create_skill_draft(req)?
        };
        record_ipc_wire_digest(&store, &actor_id, &cmd_clone, wire_digest)?;
        Ok((res.receipt, !res.replayed))
    })
    .await
    .map_err(|_| internal_ipc_error("Création de brouillon interrompue", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            1,
            &[],
        )
        .await;
    }
    Ok(receipt)
}

async fn cmd_save_studio_draft(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    kind: StudioEntryKind,
) -> Result<CommandReceipt, IpcError> {
    if cmd.aggregate_id.is_nil() {
        return Err(invalid_cmd(cmd.command_id, "aggregate_id DraftId requis"));
    }
    let draft_id = DraftId::from_uuid(cmd.aggregate_id);
    let save_input = decode_save_studio_payload(cmd, kind)?;
    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        if let Some(replayed) = check_ipc_wire_replay(&store, &actor_id, &cmd_clone, wire_digest)? {
            return Ok::<_, StoreError>((replayed, false));
        }
        let existing = if kind == StudioEntryKind::Role {
            store.get_role_draft(draft_id)?.value
        } else {
            store.get_skill_draft(draft_id)?.value
        };
        enforce_registry_write_scope(
            existing.draft.scope_kind,
            &existing.draft.scope_owner_key,
            cmd_clone.project_id,
            allowed.as_ref(),
        )?;
        let updated_doc = apply_save_studio_merge(&existing.document, save_input);

        let req = SaveRegistryDraftRequest {
            actor_id: actor_id.clone(),
            command_id: cmd_clone.command_id,
            request_id: cmd_clone.request_id,
            authority_generation: cmd_clone.authority_generation,
            project_id: cmd_clone.project_id,
            draft_id,
            expected_revision: cmd_clone.expected_revision,
            document: updated_doc,
        };
        let res = if kind == StudioEntryKind::Role {
            store.save_role_draft(req)?
        } else {
            store.save_skill_draft(req)?
        };
        record_ipc_wire_digest(&store, &actor_id, &cmd_clone, wire_digest)?;
        Ok((res.receipt, !res.replayed))
    })
    .await
    .map_err(|_| internal_ipc_error("Sauvegarde du brouillon interrompue", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            1,
            &[],
        )
        .await;
    }
    Ok(receipt)
}

enum SaveStudioInput {
    Role(SaveRoleDraftPayload),
    Skill(SaveSkillDraftPayload),
}

fn decode_save_studio_payload(
    cmd: &CommandEnvelope,
    kind: StudioEntryKind,
) -> Result<SaveStudioInput, IpcError> {
    if kind == StudioEntryKind::Role {
        Ok(SaveStudioInput::Role(decode_command_payload(
            cmd,
            "Payload SaveRoleDraft invalide ou champs inconnus",
        )?))
    } else {
        Ok(SaveStudioInput::Skill(decode_command_payload(
            cmd,
            "Payload SaveSkillDraft invalide ou champs inconnus",
        )?))
    }
}

fn apply_save_studio_merge(
    existing: &RegistryBundleDocument,
    input: SaveStudioInput,
) -> RegistryBundleDocument {
    match input {
        SaveStudioInput::Role(rp) => merge_role_bundle_document(
            existing,
            rp.role_id.as_deref(),
            rp.content.as_deref(),
            rp.skills,
        ),
        SaveStudioInput::Skill(sp) => merge_skill_bundle_document(
            existing,
            sp.skill_id.as_deref(),
            sp.content.as_deref(),
            sp.contract_ref.as_deref(),
        ),
    }
}

async fn cmd_validate_studio_draft(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    kind: StudioEntryKind,
) -> Result<CommandReceipt, IpcError> {
    let (draft_opt, artifact_opt) = if kind == StudioEntryKind::Role {
        let p: ValidateRolePayload =
            decode_command_payload(cmd, "Payload ValidateRole invalide ou champs inconnus")?;
        (p.draft_id, p.artifact_id)
    } else {
        let p: ValidateSkillPayload =
            decode_command_payload(cmd, "Payload ValidateSkill invalide ou champs inconnus")?;
        (p.draft_id, p.artifact_id)
    };
    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        if let Some(replayed) = check_ipc_wire_replay(&store, &actor_id, &cmd_clone, wire_digest)? {
            return Ok::<_, StoreError>((replayed, false));
        }
        let draft_id = store.read_snapshot(|conn, _| {
            resolve_draft_id_conn(
                conn,
                kind,
                draft_opt.as_deref(),
                cmd_clone.aggregate_id,
                artifact_opt.as_deref(),
                cmd_clone.project_id,
            )
        })?;
        let draft_detail = if kind == StudioEntryKind::Role {
            store.get_role_draft(draft_id)?
        } else {
            store.get_skill_draft(draft_id)?
        };
        enforce_registry_write_scope(
            draft_detail.value.draft.scope_kind,
            &draft_detail.value.draft.scope_owner_key,
            cmd_clone.project_id,
            allowed.as_ref(),
        )?;
        let req = ValidateRegistryDraftRequest {
            actor_id: actor_id.clone(),
            command_id: cmd_clone.command_id,
            request_id: cmd_clone.request_id,
            authority_generation: cmd_clone.authority_generation,
            project_id: cmd_clone.project_id,
            draft_id,
            expected_revision: cmd_clone.expected_revision,
        };
        let res = if kind == StudioEntryKind::Role {
            store.validate_role(req)?
        } else {
            store.validate_skill(req)?
        };
        record_ipc_wire_digest(&store, &actor_id, &cmd_clone, wire_digest)?;
        Ok((res.receipt, !res.replayed))
    })
    .await
    .map_err(|_| internal_ipc_error("Validation de brouillon interrompue", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            1,
            &[],
        )
        .await;
    }
    Ok(receipt)
}

async fn cmd_request_skill_evaluation(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let payload: RequestSkillEvaluationPayload = decode_command_payload(
        cmd,
        "Payload RequestSkillEvaluation invalide ou champs inconnus",
    )?;
    if payload.corpus_ref.trim().is_empty()
        || !matches!(payload.mode.as_str(), "replay" | "supervised")
    {
        return Err(invalid_cmd(
            cmd.command_id,
            "RequestSkillEvaluation exige corpus_ref non vide et mode replay|supervised",
        ));
    }
    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        if let Some(replayed) = check_ipc_wire_replay(&store, &actor_id, &cmd_clone, wire_digest)? {
            return Ok::<_, StoreError>((replayed, false));
        }
        let (draft_id, reg_ver_id) = store.read_snapshot(|conn, _| {
            resolve_evaluation_target_conn(
                conn,
                &payload,
                cmd_clone.aggregate_id,
                cmd_clone.project_id,
                allowed.as_ref(),
            )
        })?;

        let req = RequestSkillEvaluationRequest {
            actor_id: actor_id.clone(),
            command_id: cmd_clone.command_id,
            request_id: cmd_clone.request_id,
            authority_generation: cmd_clone.authority_generation,
            project_id: cmd_clone.project_id,
            draft_id,
            registry_version_id: reg_ver_id,
            required_checks: vec![
                String::from("structural"),
                String::from("fixtures"),
                String::from("business_metrics"),
            ],
            judge_policy: format!("skill_evaluation_{}", payload.mode),
            fixtures: json!({
                "corpus_ref": payload.corpus_ref,
                "seed": payload.seed,
                "content_digest": payload.content_digest.as_prefixed_str(),
                "budget_micros": payload.budget_micros,
            }),
            business_metrics: json!({}),
            judgment: json!({
                "status": "requested",
                "mode": payload.mode,
            }),
            result: String::from("requested"),
        };
        let res = store.request_skill_evaluation(req)?;
        record_ipc_wire_digest(&store, &actor_id, &cmd_clone, wire_digest)?;
        Ok((res.receipt, !res.replayed))
    })
    .await
    .map_err(|_| {
        internal_ipc_error(
            "Demande d'évaluation de skill interrompue",
            Some(cmd.command_id),
        )
    })?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            1,
            &[],
        )
        .await;
    }
    Ok(receipt)
}

fn resolve_evaluation_target_conn(
    conn: &Connection,
    payload: &RequestSkillEvaluationPayload,
    aggregate_id: Uuid,
    project_id: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(Option<DraftId>, Option<String>), StoreError> {
    if let Some(ref d_raw) = payload.draft_id {
        let d: DraftId = d_raw.parse()?;
        let detail = read_draft_scope_conn(conn, StudioEntryKind::Skill, d)?;
        enforce_registry_write_scope(detail.0, &detail.1, project_id, allowed)?;
        return Ok((Some(d), None));
    }
    if let Some(vid) = payload.registry_version_id {
        let rec = resolve_version_by_uuid_conn(conn, StudioEntryKind::Skill, vid)?;
        enforce_registry_write_scope(rec.scope_kind, &rec.scope_owner_key, project_id, allowed)?;
        return Ok((None, Some(rec.registry_version_id)));
    }
    if !aggregate_id.is_nil() {
        let d = DraftId::from_uuid(aggregate_id);
        let detail = read_draft_scope_conn(conn, StudioEntryKind::Skill, d)?;
        enforce_registry_write_scope(detail.0, &detail.1, project_id, allowed)?;
        return Ok((Some(d), None));
    }
    Err(StoreError::InvalidArgument {
        reason: None,
        message: String::from("draft_id ou registry_version_id requis"),
    })
}
#[expect(
    clippy::too_many_lines,
    reason = "Publication atomique de version de rôle/skill avec gates de discovery, validation et permissions"
)]
async fn cmd_publish_studio_version(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    kind: StudioEntryKind,
) -> Result<CommandReceipt, IpcError> {
    let (draft_opt, artifact_opt, ver_opt, digest_opt, eval_opt, disc_opt, _reason) =
        if kind == StudioEntryKind::Role {
            let p: PublishRoleVersionPayload = decode_command_payload(
                cmd,
                "Payload PublishRoleVersion invalide ou champs inconnus",
            )?;
            (
                p.draft_id,
                p.artifact_id,
                p.version,
                p.content_digest,
                p.evaluation_report_id,
                p.discovery_receipt_id,
                p.reason,
            )
        } else {
            let p: PublishSkillVersionPayload = decode_command_payload(
                cmd,
                "Payload PublishSkillVersion invalide ou champs inconnus",
            )?;
            (
                p.draft_id,
                p.artifact_id,
                p.version,
                p.content_digest,
                p.evaluation_report_id,
                p.discovery_receipt_id,
                p.reason,
            )
        };

    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let actor_ref = session.actor_ref.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();
    let sess_clone = session.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        if let Some(replayed) = check_ipc_wire_replay(&store, &actor_id, &cmd_clone, wire_digest)? {
            return Ok::<_, StoreError>((replayed, false));
        }
        ensure_active_user_principal_conn(&store, &sess_clone)?;

        let draft_id = store.read_snapshot(|conn, _| {
            resolve_draft_id_conn(
                conn,
                kind,
                draft_opt.as_deref(),
                cmd_clone.aggregate_id,
                artifact_opt.as_deref(),
                cmd_clone.project_id,
            )
        })?;
        let draft_detail = if kind == StudioEntryKind::Role {
            store.get_role_draft(draft_id)?.value
        } else {
            store.get_skill_draft(draft_id)?.value
        };
        enforce_registry_write_scope(
            draft_detail.draft.scope_kind,
            &draft_detail.draft.scope_owner_key,
            cmd_clone.project_id,
            allowed.as_ref(),
        )?;

        let discovery_receipt_id = match disc_opt {
            Some(id) => id,
            None => draft_detail
                .document
                .metadata
                .get("discovery_receipt_id")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<DiscoveryReceiptId>().ok())
                .ok_or_else(|| StoreError::ContractViolation {
                    reason: Some(ReasonCode::DiscoveryRequired),
                    message: String::from("discovery_receipt_id requis pour publier une version"),
                })?,
        };
        let evaluation_report_id = match eval_opt {
            Some(raw) => {
                Uuid::parse_str(raw.trim()).map_err(|_| StoreError::ContractViolation {
                    reason: Some(ReasonCode::ValidationMissing),
                    message: String::from("evaluation_report_id invalide"),
                })?
            }
            None => draft_detail.draft.validation_report_id.ok_or_else(|| {
                StoreError::ContractViolation {
                    reason: Some(ReasonCode::ValidationMissing),
                    message: String::from(
                        "validation préalable du brouillon requise avant publication",
                    ),
                }
            })?,
        };
        let expected_content_hash = digest_opt.unwrap_or(draft_detail.draft.content_hash);
        let expected_previous_version = if let Some(ref v_raw) = ver_opt {
            let v = v_raw
                .trim()
                .trim_start_matches('v')
                .parse::<u64>()
                .map_err(|_| StoreError::InvalidArgument {
                    reason: None,
                    message: String::from("version de publication invalide"),
                })?;
            if v == 0 {
                return Err(StoreError::InvalidArgument {
                    reason: None,
                    message: String::from("version publiée doit valoir >= 1"),
                });
            }
            v.saturating_sub(1)
        } else {
            store.read_snapshot(|conn, _| {
                let max_v: i64 = conn.query_row(
                    "SELECT COALESCE(MAX(version), 0)
                       FROM registry_versions
                      WHERE entry_kind = ?1 AND scope_kind = ?2
                        AND scope_owner_key = ?3 AND entry_id = ?4",
                    params![
                        kind.as_str(),
                        draft_detail.draft.scope_kind.as_str(),
                        draft_detail.draft.scope_owner_key,
                        draft_detail.draft.entry_id,
                    ],
                    |r| r.get(0),
                )?;
                Ok(u64::try_from(max_v).unwrap_or(0))
            })?
        };

        let expected_draft_revision = if cmd_clone.expected_revision != Revision::INITIAL
            || draft_detail.draft.revision == Revision::INITIAL
        {
            cmd_clone.expected_revision
        } else {
            draft_detail.draft.revision
        };

        let req = PublishRegistryVersionRequest {
            actor_id: actor_id.clone(),
            command_id: cmd_clone.command_id,
            request_id: cmd_clone.request_id,
            authority_generation: cmd_clone.authority_generation,
            project_id: cmd_clone.project_id,
            draft_id,
            expected_draft_revision,
            expected_content_hash,
            expected_previous_version,
            author_principal_id: actor_ref,
            discovery_receipt_id,
            evaluation_report_id,
            allow_permission_expansion: false,
        };
        let res = if kind == StudioEntryKind::Role {
            store.publish_role_version(req)?
        } else {
            store.publish_skill_version(req)?
        };
        record_ipc_wire_digest(&store, &actor_id, &cmd_clone, wire_digest)?;
        Ok((res.receipt, !res.replayed))
    })
    .await
    .map_err(|_| internal_ipc_error("Publication de version interrompue", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            1,
            &[],
        )
        .await;
    }
    Ok(receipt)
}

async fn cmd_change_studio_state(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    kind: StudioEntryKind,
    deprecate: bool,
) -> Result<CommandReceipt, IpcError> {
    let (ver_uuid_opt, artifact_opt, ver_str_opt, reason_opt) =
        decode_state_change_payload(cmd, kind, deprecate)?;
    let reason = reason_opt.unwrap_or_default();
    if reason.trim().is_empty() {
        return Err(invalid_cmd(
            cmd.command_id,
            "reason non vide obligatoire pour déprécier ou révoquer une version",
        ));
    }

    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        if let Some(replayed) = check_ipc_wire_replay(&store, &actor_id, &cmd_clone, wire_digest)? {
            return Ok::<_, StoreError>((replayed, false));
        }
        let ver_uuid = ver_uuid_opt.or_else(|| {
            (!cmd_clone.aggregate_id.is_nil())
                .then(|| RegistryVersionId::from_uuid(cmd_clone.aggregate_id))
        });
        let ver_u64 = ver_str_opt
            .as_deref()
            .and_then(|s| s.trim().trim_start_matches('v').parse::<u64>().ok());

        let resolved_id = store.read_snapshot(|conn, _| {
            let id = resolve_registry_version_string_conn(
                conn,
                kind,
                ver_uuid,
                artifact_opt.as_deref(),
                ver_u64,
                cmd_clone.project_id,
            )?;
            let rec = resolve_version_by_ref_conn(conn, Some(kind), &id)?;
            enforce_registry_write_scope(
                rec.scope_kind,
                &rec.scope_owner_key,
                cmd_clone.project_id,
                allowed.as_ref(),
            )?;
            Ok(id)
        })?;
        let req = ChangeVersionStateRequest {
            actor_id: actor_id.clone(),
            command_id: cmd_clone.command_id,
            request_id: cmd_clone.request_id,
            authority_generation: cmd_clone.authority_generation,
            project_id: cmd_clone.project_id,
            registry_version_id: resolved_id,
            reason,
        };
        let res = match (kind, deprecate) {
            (StudioEntryKind::Role, true) => store.deprecate_role_version(req)?,
            (StudioEntryKind::Role, false) => store.revoke_role_version(req)?,
            (StudioEntryKind::Skill, true) => store.deprecate_skill_version(req)?,
            (StudioEntryKind::Skill, false) => store.revoke_skill_version(req)?,
        };
        record_ipc_wire_digest(&store, &actor_id, &cmd_clone, wire_digest)?;
        Ok((res.receipt, !res.replayed))
    })
    .await
    .map_err(|_| {
        internal_ipc_error(
            "Transition d'état de version interrompue",
            Some(cmd.command_id),
        )
    })?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            1,
            &[],
        )
        .await;
    }
    Ok(receipt)
}

type StateChangeTuple = (
    Option<RegistryVersionId>,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn decode_state_change_payload(
    cmd: &CommandEnvelope,
    kind: StudioEntryKind,
    deprecate: bool,
) -> Result<StateChangeTuple, IpcError> {
    match (kind, deprecate) {
        (StudioEntryKind::Role, true) => {
            let p: DeprecateRoleVersionPayload = decode_command_payload(
                cmd,
                "Payload DeprecateRoleVersion invalide ou champs inconnus",
            )?;
            Ok((p.registry_version_id, p.artifact_id, p.version, p.reason))
        }
        (StudioEntryKind::Role, false) => {
            let p: RevokeRoleVersionPayload = decode_command_payload(
                cmd,
                "Payload RevokeRoleVersion invalide ou champs inconnus",
            )?;
            Ok((p.registry_version_id, p.artifact_id, p.version, p.reason))
        }
        (StudioEntryKind::Skill, true) => {
            let p: DeprecateSkillVersionPayload = decode_command_payload(
                cmd,
                "Payload DeprecateSkillVersion invalide ou champs inconnus",
            )?;
            Ok((p.registry_version_id, p.artifact_id, p.version, p.reason))
        }
        (StudioEntryKind::Skill, false) => {
            let p: RevokeSkillVersionPayload = decode_command_payload(
                cmd,
                "Payload RevokeSkillVersion invalide ou champs inconnus",
            )?;
            Ok((p.registry_version_id, p.artifact_id, p.version, p.reason))
        }
    }
}

// ============================================================================
// BindRole (F005 / F007 / F019)
// ============================================================================

#[expect(
    clippy::too_many_lines,
    reason = "Orchestration atomique BindRole (replay check, validation scope/discovery/role, late binding + command_receipt)"
)]
async fn cmd_bind_role(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let payload: BindRolePayload =
        decode_command_payload(cmd, "Charge utile BindRole invalide ou champs inconnus")?;
    if payload.slot_id.trim().is_empty() {
        return Err(invalid_cmd(
            cmd.command_id,
            "BindRole exige slot_id non vide",
        ));
    }
    let run_id: RunId = match payload.run_id.as_deref() {
        Some(raw) => raw
            .parse()
            .map_err(|_| invalid_cmd(cmd.command_id, "run_id invalide dans BindRole"))?,
        None if !cmd.aggregate_id.is_nil() => RunId::from_uuid(cmd.aggregate_id),
        None => return Err(invalid_cmd(cmd.command_id, "BindRole exige run_id valide")),
    };

    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed, num_events) = tokio::task::spawn_blocking(move || {
        if let Some(replayed) = check_ipc_wire_replay(&store, &actor_id, &cmd_clone, wire_digest)? {
            return Ok::<_, StoreError>((replayed, false, 0));
        }

        let (project_id, role_id, role_version, role_scope_kind, role_scope_owner_id) = store
            .read_snapshot(|conn, _| {
                let run_project = enforce_run_project_scope_sql(
                    conn,
                    run_id,
                    cmd_clone.project_id,
                    allowed.as_ref(),
                )?;
                if let Some(ref disc_raw) = payload.discovery_receipt_id {
                    let daemon_auth: String = conn.query_row(
                        "SELECT authority_generation FROM daemon_state WHERE singleton = 1",
                        [],
                        |r| r.get(0),
                    )?;
                    let row: Option<String> = conn
                        .query_row(
                            "SELECT authority_generation FROM discovery_receipts WHERE discovery_receipt_id = ?1",
                            [disc_raw],
                            |r| r.get(0),
                        )
                        .optional()?;
                    match row {
                        Some(g) if g == daemon_auth => {}
                        Some(_) => {
                            return Err(StoreError::StaleAuthorityGeneration {
                                expected: daemon_auth.parse()?,
                                actual: daemon_auth.parse()?,
                                command_id: Some(cmd_clone.command_id),
                            });
                        }
                        None => {
                            return Err(StoreError::ContractViolation {
                                reason: Some(ReasonCode::DiscoveryRequired),
                                message: format!("discovery_receipt_id '{disc_raw}' absent"),
                            });
                        }
                    }
                }
                let by_uuid = match payload.role_version_id {
                    Some(vid) => Some(resolve_version_by_uuid_conn(conn, StudioEntryKind::Role, vid)?),
                    None => None,
                };
                match (payload.role_ref.as_ref(), by_uuid) {
                    (Some(rr), Some(rec)) => {
                        if rec.entry_id != rr.id || rec.version != u64::from(rr.version) {
                            return Err(StoreError::ContractViolation {
                                reason: Some(ReasonCode::ContractRejected),
                                message: String::from(
                                    "role_ref et role_version_id désignent des versions différentes",
                                ),
                            });
                        }
                        Ok((
                            run_project,
                            rr.id.clone(),
                            rr.version,
                            Some(scope_kind_str(rr.scope.kind).to_owned()),
                            Some(rr.scope.owner_id.clone()),
                        ))
                    }
                    (Some(rr), None) => Ok((
                        run_project,
                        rr.id.clone(),
                        rr.version,
                        Some(scope_kind_str(rr.scope.kind).to_owned()),
                        Some(rr.scope.owner_id.clone()),
                    )),
                    (None, Some(rec)) => {
                        let ver_u32 = u32::try_from(rec.version).map_err(|_| {
                            StoreError::StorageCorrupt(String::from("role version overflow"))
                        })?;
                        Ok((
                            run_project,
                            rec.entry_id,
                            ver_u32,
                            Some(rec.scope_kind.as_str().to_owned()),
                            Some(rec.scope_owner_key),
                        ))
                    }
                    (None, None) => Err(StoreError::InvalidArgument {
                        reason: None,
                        message: String::from("BindRole exige role_ref ou role_version_id"),
                    }),
                }
            })?;

        let commit = store.bind_late_workflow_slot(LateSlotBindingRequest {
            run_id,
            expected_revision: cmd_clone.expected_revision,
            slot_id: payload.slot_id.clone(),
            role_id,
            role_version,
            role_scope_kind,
            role_scope_owner_id,
            actor_id: actor_id.clone(),
        })?;
        if let Some(expected_hash) = payload.bound_versions_hash
            && expected_hash != commit.bound_versions_hash
        {
            tracing::warn!(
                run_id = %run_id,
                slot_id = %payload.slot_id,
                "bound_versions_hash fourni diffère du digest engagé côté serveur"
            );
        }

        let event_count = 1_usize.saturating_add(commit.skill_bound_event_ids.len());
        let first_event_id = commit.role_bound_event_id;
        let last_event_id = commit
            .skill_bound_event_ids
            .last()
            .copied()
            .unwrap_or(commit.role_bound_event_id);
        let result_ref = Some(format!("binding:{}:{}", run_id, commit.slot_id));

        let direct_receipt_id = ReceiptId::from_uuid(store.config().id_generator.new_uuid());
        let receipt = store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let _ = project_id;
            let first_seq: i64 = tx.query_row(
                "SELECT sequence FROM events WHERE event_id = ?1",
                [first_event_id.to_string()],
                |r| r.get(0),
            )?;
            let last_seq: i64 = tx.query_row(
                "SELECT sequence FROM events WHERE event_id = ?1",
                [last_event_id.to_string()],
                |r| r.get(0),
            )?;
            insert_direct_command_receipt_tx(
                tx,
                now,
                &actor_id,
                &cmd_clone,
                direct_receipt_id,
                wire_digest,
                run_id.as_uuid(),
                commit.run_revision,
                ReceiptState::Completed,
                first_seq,
                last_seq,
                result_ref,
            )
        })?;
        Ok((receipt, true, event_count))
    })
    .await
    .map_err(|_| internal_ipc_error("BindRole interrompu", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            num_events,
            &[],
        )
        .await;
    }
    Ok(receipt)
}

// ============================================================================
// Canal Worker uniquement : RecordClaim / RecordObservation / RecordJudgment
// ============================================================================

#[expect(
    clippy::too_many_lines,
    reason = "Validation worker-only stricte + concordance run/invocation/action + écriture CAS atomique RecordClaim"
)]
async fn cmd_record_claim(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    enforce_worker_channel_strict(session, cmd)?;
    let payload: RecordClaimPayload =
        decode_command_payload(cmd, "Charge utile RecordClaim invalide ou champs inconnus")?;
    if payload.schema_version != "unleash.contract-claim.v1"
        || payload.statement.trim().is_empty()
        || payload.subject.subject_id.trim().is_empty()
        || payload.subject.scope_id.trim().is_empty()
        || payload.subject.snapshot_ref.id.trim().is_empty()
        || !is_valid_sha256_hex(&payload.subject.snapshot_ref.sha256)
    {
        return Err(invalid_cmd(
            cmd.command_id,
            "RecordClaim exige schema_version unleash.contract-claim.v1, subject, snapshot sha256 et statement valides",
        ));
    }
    if payload.run_id.is_none() && payload.action_id.is_none() {
        return Err(IpcError::from_reason(
            ReasonCode::OperationNotAuthorized,
            "Un claim worker doit référencer un run_id ou un action_id actif vérifiable",
        )
        .with_command_id(cmd.command_id));
    }

    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let actor_ref = session.actor_ref.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        if let Some(replayed) = check_ipc_wire_replay(&store, &actor_id, &cmd_clone, wire_digest)? {
            return Ok::<_, StoreError>((replayed, false));
        }

        let (resolved_project, effective_run, now_ms) = store.read_snapshot(|conn, _| {
            verify_claim_worker_principal_conn(conn, &actor_ref)?;
            let (proj, run) = verify_claim_anchor_conn(
                conn,
                &actor_ref,
                payload.run_id,
                payload.action_id,
                cmd_clone.project_id,
                allowed.as_ref(),
            )?;
            let now = read_monotonic_event_now_conn(conn)?;
            Ok((proj, run, now))
        })?;

        // Auto-enregistrement en tant que principal 'agent' si absent (jamais 'service'/'system').
        store.execute_in_writer_tx(WriteCriticality::Normal, {
            let p_id = actor_ref.clone();
            let a_id = actor_id.as_str().to_owned();
            move |tx, now| {
                tx.execute(
                    "INSERT OR IGNORE INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
                     VALUES(?1, 'agent', ?2, 'active', ?3)",
                    params![p_id, a_id, now.as_i64()],
                )?;
                Ok(())
            }
        })?;

        let claim_uuid = derive_uuid(cmd_clone.command_id.as_uuid(), "claim-evidence");
        let claim_doc = json!({
            "claim_id": claim_uuid.to_string(),
            "author_ref": actor_ref,
            "schema_version": payload.schema_version,
            "subject": payload.subject,
            "statement": payload.statement,
            "proposition": payload.proposition,
            "observation_ids": payload.observation_ids,
            "run_id": effective_run,
            "action_id": payload.action_id,
        });
        let claim_bytes = canonicalize_to_vec(&claim_doc)?;
        let object_hash = stage_live_cas_object(
            &store,
            &claim_bytes,
            "application/json",
            "evidence",
            &claim_uuid.to_string(),
            "object_hash",
        )?;

        store.record_worker_claim(WorkerClaimRecord {
            evidence_id: claim_uuid,
            run_id: effective_run,
            action_id: payload.action_id,
            snapshot_ref: payload.subject.snapshot_ref.id.clone(),
            object_hash,
            producer_id: actor_ref.clone(),
            observed_at_ms: now_ms,
            schema_version: 1,
        })?;

        let receipt_id_typed = ReceiptId::from_uuid(store.config().id_generator.new_uuid());
        let event_id = store.config().id_generator.new_uuid();
        let receipt = store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let seq = insert_simple_command_event_tx(
                tx,
                now,
                event_id,
                &actor_ref,
                &actor_id,
                &cmd_clone,
                receipt_id_typed,
                "evidence",
                &claim_uuid.to_string(),
                Revision::new(1),
                "ClaimRecorded",
                resolved_project,
                &json!({
                    "evidence_id": claim_uuid,
                    "kind": "claim",
                    "producer_id": actor_ref,
                    "run_id": effective_run,
                    "action_id": payload.action_id,
                    "snapshot_ref": payload.subject.snapshot_ref.id,
                    "object_hash": object_hash.as_prefixed_str(),
                }),
            )?;
            insert_direct_command_receipt_tx(
                tx,
                now,
                &actor_id,
                &cmd_clone,
                receipt_id_typed,
                wire_digest,
                claim_uuid,
                Revision::new(1),
                ReceiptState::Completed,
                seq,
                seq,
                Some(format!("evidence:{claim_uuid}")),
            )
        })?;
        Ok((receipt, true))
    })
    .await
    .map_err(|_| internal_ipc_error("RecordClaim interrompu", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            1,
            &[],
        )
        .await;
    }
    Ok(receipt)
}

#[expect(
    clippy::too_many_lines,
    reason = "Validation stricte producteur service/system uniquement + CAS vérifié + commit atomique RecordObservation"
)]
async fn cmd_record_observation(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    enforce_worker_channel_strict(session, cmd)?;
    let payload: RecordObservationPayload = decode_command_payload(
        cmd,
        "Charge utile RecordObservation invalide ou champs inconnus",
    )?;
    if payload.adapter_id.trim().is_empty()
        || payload.adapter_provenance.trim().is_empty()
        || payload.schema_version == 0
        || payload.summary.trim().is_empty()
    {
        return Err(invalid_cmd(
            cmd.command_id,
            "RecordObservation exige adapter_id, adapter_provenance, summary et schema_version >= 1",
        ));
    }

    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let actor_ref = session.actor_ref.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        if let Some(replayed) = check_ipc_wire_replay(&store, &actor_id, &cmd_clone, wire_digest)? {
            return Ok::<_, StoreError>((replayed, false));
        }

        let (resolved_project, effective_run, is_cas_live) = store.read_snapshot(|conn, _| {
            require_trusted_service_or_system_principal_conn(conn, &actor_ref)?;
            let (proj, run) = verify_observation_or_judgment_anchor_conn(
                conn,
                payload.run_id,
                payload.action_id,
                cmd_clone.project_id,
                allowed.as_ref(),
            )?;
            let cas_live: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM object_records WHERE object_hash = ?1 AND state = 'live')",
                [payload.content_hash.as_prefixed_str()],
                |r| r.get(0),
            )?;
            Ok((proj, run, cas_live))
        })?;

        let obs_uuid = derive_uuid(cmd_clone.command_id.as_uuid(), "observation-evidence");
        if !is_cas_live {
            let Some(ref map) = payload.payload else {
                return Err(StoreError::EvidenceUnavailable(format!(
                    "objet d'observation {} absent du CAS",
                    payload.content_hash
                )));
            };
            let canonical_bytes = canonicalize_to_vec(&Value::Object(map.clone()))?;
            let compact_bytes = serde_json::to_vec(map)?;
            let matches_canonical = Sha256Digest::from_bytes(&canonical_bytes) == payload.content_hash;
            let matches_compact = Sha256Digest::from_bytes(&compact_bytes) == payload.content_hash;
            let bytes_to_stage = if matches_canonical {
                canonical_bytes
            } else if matches_compact {
                compact_bytes
            } else {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::EvidenceUnavailable),
                    message: String::from(
                        "content_hash d'observation ne correspond pas au payload fourni",
                    ),
                });
            };
            let _ = stage_live_cas_object(
                &store,
                &bytes_to_stage,
                "application/json",
                "evidence",
                &obs_uuid.to_string(),
                "object_hash",
            )?;
        }

        let snapshot_ref = payload
            .snapshot_ref
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("hash:{}", payload.content_hash));

        store.record_trusted_observation(TrustedObservationRecord {
            evidence_id: obs_uuid,
            run_id: effective_run,
            action_id: payload.action_id,
            snapshot_ref: snapshot_ref.clone(),
            object_hash: payload.content_hash,
            producer_id: actor_ref.clone(),
            observed_at_ms: TimestampMs::new(payload.observed_at_ms),
            schema_version: payload.schema_version,
        })?;

        let receipt_id_typed = ReceiptId::from_uuid(store.config().id_generator.new_uuid());
        let event_id = store.config().id_generator.new_uuid();
        let receipt = store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let seq = insert_simple_command_event_tx(
                tx,
                now,
                event_id,
                &actor_ref,
                &actor_id,
                &cmd_clone,
                receipt_id_typed,
                "evidence",
                &obs_uuid.to_string(),
                Revision::new(1),
                "ObservationRecorded",
                resolved_project,
                &json!({
                    "evidence_id": obs_uuid,
                    "kind": "observation",
                    "adapter_id": payload.adapter_id,
                    "adapter_provenance": payload.adapter_provenance,
                    "producer_id": actor_ref,
                    "run_id": effective_run,
                    "action_id": payload.action_id,
                    "snapshot_ref": snapshot_ref,
                    "object_hash": payload.content_hash.as_prefixed_str(),
                    "summary": payload.summary,
                }),
            )?;
            insert_direct_command_receipt_tx(
                tx,
                now,
                &actor_id,
                &cmd_clone,
                receipt_id_typed,
                wire_digest,
                obs_uuid,
                Revision::new(1),
                ReceiptState::Completed,
                seq,
                seq,
                Some(format!("evidence:{obs_uuid}")),
            )
        })?;
        Ok((receipt, true))
    })
    .await
    .map_err(|_| internal_ipc_error("RecordObservation interrompu", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            1,
            &[],
        )
        .await;
    }
    Ok(receipt)
}

#[expect(
    clippy::too_many_lines,
    reason = "Validation stricte juge service/system non auto-certifié, anti-promotion claim->observation et vérification snapshot sha256"
)]
async fn cmd_record_judgment(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    enforce_worker_channel_strict(session, cmd)?;
    let payload: RecordJudgmentPayload = decode_command_payload(
        cmd,
        "Charge utile RecordJudgment invalide ou champs inconnus",
    )?;
    if payload.contract_ref.id.trim().is_empty()
        || payload.reason.trim().is_empty()
        || payload.subject.subject_id.trim().is_empty()
        || payload.subject.scope_id.trim().is_empty()
        || payload.subject.snapshot_ref.id.trim().is_empty()
        || !is_valid_sha256_hex(&payload.subject.snapshot_ref.sha256)
    {
        return Err(invalid_cmd(
            cmd.command_id,
            "RecordJudgment exige contract_ref, subject, sha256 et reason valides",
        ));
    }
    if payload.authority_ref != session.actor_ref {
        return Err(IpcError::from_reason(
            ReasonCode::OperationNotAuthorized,
            "authority_ref du jugement doit correspondre au principal worker/harness authentifié",
        )
        .with_command_id(cmd.command_id));
    }

    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let actor_ref = session.actor_ref.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        if let Some(replayed) = check_ipc_wire_replay(&store, &actor_id, &cmd_clone, wire_digest)? {
            return Ok::<_, StoreError>((replayed, false));
        }

        let (resolved_project, effective_run, now_ms) = store.read_snapshot(|conn, _| {
            require_trusted_service_or_system_principal_conn(conn, &actor_ref)?;
            let (proj, run) = verify_observation_or_judgment_anchor_conn(
                conn,
                payload.run_id,
                payload.action_id,
                cmd_clone.project_id,
                allowed.as_ref(),
            )?;
            verify_judgment_evidence_inputs_conn(conn, &store, &actor_ref, &payload, run)?;
            let now = read_monotonic_event_now_conn(conn)?;
            Ok((proj, run, now))
        })?;

        let judgment_uuid = derive_uuid(cmd_clone.command_id.as_uuid(), "judgment-evidence");
        let judgment_doc = json!({
            "judgment_id": judgment_uuid.to_string(),
            "contract_ref": payload.contract_ref,
            "subject": payload.subject,
            "verdict": payload.verdict,
            "observation_ids": payload.observation_ids,
            "claim_ids": payload.claim_ids,
            "reason": payload.reason,
            "authority_ref": payload.authority_ref,
            "run_id": effective_run,
            "action_id": payload.action_id,
        });
        let judgment_bytes = canonicalize_to_vec(&judgment_doc)?;
        let object_hash = stage_live_cas_object(
            &store,
            &judgment_bytes,
            "application/json",
            "evidence",
            &judgment_uuid.to_string(),
            "object_hash",
        )?;

        if payload.verdict == JudgmentVerdict::Satisfied {
            let primary_claim =
                payload
                    .claim_ids
                    .first()
                    .ok_or_else(|| StoreError::ContractViolation {
                        reason: Some(ReasonCode::EvidenceUnavailable),
                        message: String::from(
                            "un jugement satisfied exige au moins un claim_id évalué",
                        ),
                    })?;
            let closure = store.record_contractual_closure_judgment(ContractualClosureRequest {
                judgment_evidence_id: judgment_uuid,
                run_id: effective_run,
                expected_snapshot_ref: payload.subject.snapshot_ref.id.clone(),
                claim_id: primary_claim.as_uuid(),
                observation_ids: payload
                    .observation_ids
                    .iter()
                    .map(unleash_domain::EvidenceId::as_uuid)
                    .collect(),
                require_observation: true,
                object_hash,
                judge_principal_id: actor_ref.clone(),
                judged_at_ms: now_ms,
                schema_version: 1,
            })?;
            let direct_receipt_id = ReceiptId::from_uuid(store.config().id_generator.new_uuid());
            let receipt =
                store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    let seq: i64 = tx.query_row(
                        "SELECT MAX(sequence) FROM events
                      WHERE aggregate_type = 'evidence'
                        AND aggregate_id = ?1
                        AND event_type = 'ContractualJudgmentRecorded'",
                        [closure.judgment_evidence_id.to_string()],
                        |r| r.get(0),
                    )?;
                    insert_direct_command_receipt_tx(
                        tx,
                        now,
                        &actor_id,
                        &cmd_clone,
                        direct_receipt_id,
                        wire_digest,
                        judgment_uuid,
                        Revision::new(1),
                        ReceiptState::Completed,
                        seq,
                        seq,
                        Some(format!("evidence:{judgment_uuid}")),
                    )
                })?;
            Ok((receipt, !closure.replayed))
        } else {
            let run_text = effective_run.map(|id| id.to_string());
            let action_text = payload.action_id.map(|id| id.to_string());
            let receipt_id_typed = ReceiptId::from_uuid(store.config().id_generator.new_uuid());
            let event_id = store.config().id_generator.new_uuid();
            let receipt =
                store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    tx.execute(
                        "INSERT INTO evidence(
                        evidence_id, kind, action_id, run_id, snapshot_ref, object_hash,
                        producer_id, observed_at_ms, schema_version, supersedes_id, availability
                     ) VALUES(?1, 'judgment', ?2, ?3, ?4, ?5, ?6, ?7, 1, NULL, 'available')",
                        params![
                            judgment_uuid.to_string(),
                            action_text,
                            run_text,
                            payload.subject.snapshot_ref.id,
                            object_hash.as_prefixed_str(),
                            actor_ref,
                            now_ms.as_i64(),
                        ],
                    )?;
                    let seq = insert_simple_command_event_tx(
                        tx,
                        now,
                        event_id,
                        &actor_ref,
                        &actor_id,
                        &cmd_clone,
                        receipt_id_typed,
                        "evidence",
                        &judgment_uuid.to_string(),
                        Revision::new(1),
                        "ContractualJudgmentRecorded",
                        resolved_project,
                        &json!({
                            "judgment_evidence_id": judgment_uuid,
                            "verdict": payload.verdict,
                            "snapshot_ref": payload.subject.snapshot_ref.id,
                            "claim_ids": payload.claim_ids,
                            "observation_ids": payload.observation_ids,
                            "reason": payload.reason,
                        }),
                    )?;
                    insert_direct_command_receipt_tx(
                        tx,
                        now,
                        &actor_id,
                        &cmd_clone,
                        receipt_id_typed,
                        wire_digest,
                        judgment_uuid,
                        Revision::new(1),
                        ReceiptState::Completed,
                        seq,
                        seq,
                        Some(format!("evidence:{judgment_uuid}")),
                    )
                })?;
            Ok((receipt, true))
        }
    })
    .await
    .map_err(|_| internal_ipc_error("RecordJudgment interrompu", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            1,
            &[],
        )
        .await;
    }
    Ok(receipt)
}

// ============================================================================
// Découverte, Index & Publication Git (AttachDiscoveryReceipt, RebuildIndex, PublishIntegration)
// ============================================================================

async fn cmd_attach_discovery_receipt(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let payload: AttachDiscoveryReceiptPayload = decode_command_payload(
        cmd,
        "Charge utile AttachDiscoveryReceipt invalide ou champs inconnus",
    )?;
    if cmd.aggregate_id.is_nil()
        || payload.target_kind.trim().is_empty()
        || payload.target_id.trim().is_empty()
    {
        return Err(invalid_cmd(
            cmd.command_id,
            "AttachDiscoveryReceipt exige aggregate_id, target_kind et target_id valides",
        ));
    }
    let Some(project_id) = cmd.project_id else {
        return Err(invalid_cmd(
            cmd.command_id,
            "AttachDiscoveryReceipt exige project_id",
        ));
    };
    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        if let Some(replayed) = check_ipc_wire_replay(&store, &actor_id, &cmd_clone, wire_digest)? {
            return Ok::<_, StoreError>((replayed, false));
        }
        let use_kind = match payload.use_kind {
            DiscoveryUseKind::Authorization => StoreDiscoveryUseKind::Authorization,
            DiscoveryUseKind::CreationObservation => StoreDiscoveryUseKind::CreationObservation,
            DiscoveryUseKind::CompletionRevalidation => {
                StoreDiscoveryUseKind::CompletionRevalidation
            }
            _ => {
                return Err(StoreError::InvalidArgument {
                    reason: None,
                    message: String::from("use_kind inconnu"),
                });
            }
        };
        let _res = store.attach_discovery_receipt(AttachDiscoveryReceiptRequest {
            command: knowledge_ctx(&actor_id, &cmd_clone),
            use_id: cmd_clone.aggregate_id.to_string(),
            discovery_receipt_id: payload.discovery_receipt_id.to_string(),
            project_id,
            use_kind,
            predecessor_use_id: payload.predecessor_use_id,
            action_id: payload.action_id,
            target_kind: payload.target_kind,
            target_id: payload.target_id,
            target_version: payload.target_version,
            target_digest: payload.target_digest.map(|d| d.as_prefixed_str()),
            before_cursor: payload.before_cursor,
            after_cursor: payload.after_cursor,
        })?;
        let receipt =
            record_and_read_committed_receipt(&store, &actor_id, &cmd_clone, wire_digest)?;
        Ok((receipt, true))
    })
    .await
    .map_err(|_| internal_ipc_error("AttachDiscoveryReceipt interrompu", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            1,
            &[],
        )
        .await;
    }
    Ok(receipt)
}

async fn cmd_rebuild_index(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let payload: RebuildIndexPayload =
        decode_command_payload(cmd, "Charge utile RebuildIndex invalide ou champs inconnus")?;
    if let Some(ref scope) = payload.scope
        && !matches!(scope.as_str(), "all" | "project" | "snapshot")
    {
        return Err(invalid_cmd(
            cmd.command_id,
            "scope RebuildIndex invalide (attendu all|project|snapshot)",
        ));
    }
    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        if let Some(replayed) = check_ipc_wire_replay(&store, &actor_id, &cmd_clone, wire_digest)? {
            return Ok::<_, StoreError>((replayed, false));
        }

        let (project_id, existing_snap, active_rev) = store.read_snapshot(|conn, _| {
            read_rebuild_index_context_conn(
                conn,
                cmd_clone.project_id,
                payload.snapshot_id.as_deref(),
                allowed.as_ref(),
            )
        })?;
        let req = build_rebuild_index_request(
            &actor_id,
            &cmd_clone,
            payload,
            project_id,
            existing_snap,
            active_rev,
        )?;
        let _res = store.rebuild_index(req)?;

        let receipt =
            record_and_read_committed_receipt(&store, &actor_id, &cmd_clone, wire_digest)?;
        Ok((receipt, true))
    })
    .await
    .map_err(|_| internal_ipc_error("RebuildIndex interrompu", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            1,
            &[],
        )
        .await;
    }
    Ok(receipt)
}

type RebuildIndexSnapshotRow = (String, String, String, i64, String);

fn build_rebuild_index_request(
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    payload: RebuildIndexPayload,
    project_id: ProjectId,
    existing_snap: Option<RebuildIndexSnapshotRow>,
    active_rev: Option<Revision>,
) -> Result<RebuildIndexRequest, StoreError> {
    let (source_kind, source_ref, content_digest, source_generation, consistency) =
        if let Some((sk, sr, cd, gen_i64, cons)) = existing_snap {
            (
                parse_source_snapshot_kind(&sk)?,
                sr,
                cd,
                u64::try_from(gen_i64).unwrap_or(1).saturating_add(1),
                parse_source_consistency(&cons)?,
            )
        } else {
            let ref_label = payload
                .snapshot_id
                .clone()
                .unwrap_or_else(|| format!("project:{project_id}"));
            let digest = canonical_sha256(&json!({
                "project_id": project_id,
                "source_ref": ref_label,
                "reason": payload.reason,
            }))?
            .as_prefixed_str();
            (
                SourceSnapshotKind::FileSnapshot,
                ref_label,
                digest,
                1,
                SourceSnapshotConsistency::Unverified,
            )
        };

    let snapshot_id = format!("snap-{}", cmd.command_id);
    let generation_id = if cmd.aggregate_id.is_nil() {
        format!("gen-{}", cmd.command_id)
    } else {
        cmd.aggregate_id.to_string()
    };
    let analyzer_profile = Value::Object(payload.analyzer_profile.unwrap_or_default());

    Ok(RebuildIndexRequest {
        command: knowledge_ctx(actor_id, cmd),
        project_id,
        snapshot_id,
        source_kind,
        source_ref,
        content_digest,
        source_generation,
        consistency,
        manifest_object_hash: None,
        policy_revision: Revision::INITIAL,
        retained_until_ms: None,
        generation_id,
        index_db_relpath: String::from(DEFAULT_INDEX_REL_PATH),
        analyzer_profile,
        workspace_id: None,
        expected_active_generation_revision: active_rev,
    })
}

fn read_rebuild_index_context_conn(
    conn: &Connection,
    cmd_project: Option<ProjectId>,
    snapshot_id: Option<&str>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(ProjectId, Option<RebuildIndexSnapshotRow>, Option<Revision>), StoreError> {
    let pid = if let Some(p) = cmd_project {
        if allowed.is_some_and(|set| !set.contains(&p)) {
            return Err(StoreError::ScopeDenied {
                reason: Some(ReasonCode::AccessDenied),
                message: String::from("Projet hors du périmètre autorisé"),
            });
        }
        p
    } else {
        let Some(sid) = snapshot_id else {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: String::from("project_id ou snapshot_id requis pour RebuildIndex"),
            });
        };
        let p_raw: Option<String> = conn
            .query_row(
                "SELECT project_id FROM source_snapshots WHERE snapshot_id = ?1",
                [sid],
                |r| r.get(0),
            )
            .optional()?;
        let parsed = p_raw
            .and_then(|s| s.parse::<ProjectId>().ok())
            .ok_or_else(|| StoreError::NotFound("snapshot source".to_owned()))?;
        if allowed.is_some_and(|set| !set.contains(&parsed)) {
            return Err(StoreError::ScopeDenied {
                reason: Some(ReasonCode::AccessDenied),
                message: String::from("Snapshot hors du périmètre autorisé"),
            });
        }
        parsed
    };
    let prev_snap = if let Some(sid) = snapshot_id {
        conn.query_row(
            "SELECT source_kind, source_ref, content_digest, generation, consistency
               FROM source_snapshots
              WHERE snapshot_id = ?1 AND project_id = ?2",
            params![sid, pid.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?
    } else {
        conn.query_row(
            "SELECT source_kind, source_ref, content_digest, generation, consistency
               FROM source_snapshots
              WHERE project_id = ?1 AND state = 'live'
              ORDER BY generation DESC, observed_at_ms DESC
              LIMIT 1",
            [pid.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?
    };
    let active_rev_i64: Option<i64> = conn
        .query_row(
            "SELECT revision FROM index_generations
              WHERE project_id = ?1 AND state = 'active'
              LIMIT 1",
            [pid.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    let expected_active_rev = active_rev_i64.map(|v| Revision::new(u64::try_from(v).unwrap_or(0)));
    Ok((pid, prev_snap, expected_active_rev))
}

#[expect(
    clippy::too_many_lines,
    reason = "Orchestration atomique PublishIntegration (lease/fence, CAS Git réel, action broker, outcome_unknown durable)"
)]
async fn cmd_publish_integration(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let payload: PublishIntegrationPayload = decode_command_payload(
        cmd,
        "Charge utile PublishIntegration invalide ou champs inconnus",
    )?;
    if !is_worktree_branch_ref(&payload.target_ref) {
        return Err(invalid_cmd(
            cmd.command_id,
            "PublishIntegration exige une référence Git complète (refs/heads/...)",
        ));
    }
    if payload.lease_id.is_some() != payload.lease_epoch.is_some() {
        return Err(invalid_cmd(
            cmd.command_id,
            "lease_id et lease_epoch doivent être fournis ensemble ou omis ensemble",
        ));
    }
    let cand_raw = payload
        .candidate_id
        .clone()
        .unwrap_or_else(|| cmd.aggregate_id.to_string());
    let cand_uuid = Uuid::parse_str(cand_raw.trim().trim_start_matches("cand-"))
        .map_err(|_| invalid_cmd(cmd.command_id, "candidate_id invalide"))?;
    let candidate_id = IntegrationCandidateId::from_uuid(cand_uuid);

    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let actor_ref = session.actor_ref.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    if let Some(replayed) = tokio::task::spawn_blocking({
        let s = Arc::clone(&store);
        let a = actor_id.clone();
        let c = cmd_clone.clone();
        move || check_ipc_wire_replay(&s, &a, &c, wire_digest)
    })
    .await
    .map_err(|_| internal_ipc_error("PublishIntegration interrompu", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?
    {
        return Ok(replayed);
    }

    // 1. Validation candidat, portée, préconditions et acquisition/validation du bail
    let prepared = tokio::task::spawn_blocking({
        let s = Arc::clone(&store);
        let p = payload.clone();
        let c = cmd_clone.clone();
        let a_ref = actor_ref.clone();
        move || prepare_integration_publish(&s, &c, &p, candidate_id, &a_ref, allowed.as_ref())
    })
    .await
    .map_err(|_| {
        internal_ipc_error(
            "Préparation PublishIntegration interrompue",
            Some(cmd.command_id),
        )
    })?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    // 2. Exécution CAS réelle sur le dépôt Git hors transaction writer SQLite
    let repo_path = Path::new(&prepared.candidate.repository_root_path);
    let git_outcome = match &prepared.candidate.target.precondition {
        IntegrationTargetPrecondition::ObservedOid(old_oid) => {
            apply_adoption_ref_cas(
                repo_path,
                &prepared.candidate.target.ref_name,
                old_oid,
                &prepared.candidate.new_oid,
            )
            .await
        }
        IntegrationTargetPrecondition::RefAbsent => {
            apply_ref_creation_cas(
                repo_path,
                &prepared.candidate.target.ref_name,
                &prepared.candidate.new_oid,
            )
            .await
        }
    };

    // 3. Finalisation atomique en base + non-promotion stricte d'outcome_unknown
    let state_arc = Arc::clone(&state.store);
    let cmd_for_db = cmd_clone.clone();
    let actor_for_db = actor_id.clone();
    let actor_ref_db = actor_ref.clone();
    let scope_id = payload
        .scope_id
        .unwrap_or_else(|| format!("repo:{}", prepared.candidate.repo_id));

    let finalize_res = tokio::task::spawn_blocking(move || {
        finalize_integration_publish(
            &state_arc,
            &cmd_for_db,
            &actor_for_db,
            &actor_ref_db,
            wire_digest,
            &prepared,
            &scope_id,
            git_outcome,
        )
    })
    .await
    .map_err(|_| {
        IpcError::from_reason(
            ReasonCode::GitOutcomeUnknown,
            "Issue inconnue de finalisation de publication d'intégration ; réconciliation requise",
        )
        .with_command_id(cmd.command_id)
    })?;

    match finalize_res {
        Ok((receipt, stream_id, seq, count)) => {
            publish_committed_events_ordered(state, stream_id, seq, count, &[]).await;
            Ok(receipt)
        }
        Err((err, maybe_cursor)) => {
            if let Some((stream_id, seq)) = maybe_cursor {
                publish_committed_events_ordered(state, stream_id, seq, 1, &[]).await;
            }
            Err(err.with_command_id(cmd.command_id))
        }
    }
}

// ============================================================================
// Rapports & Exports F016 (CreateReportSnapshot, ExportReport, ExportBundle)
// ============================================================================

async fn cmd_create_report_snapshot(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let payload: CreateReportSnapshotPayload = decode_command_payload(
        cmd,
        "Charge utile CreateReportSnapshot invalide ou champs inconnus",
    )?;
    let (subject_kind, subject_id, boundary, sections, format) =
        parse_report_snapshot_inputs(cmd, payload)?;

    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let actor_ref = session.actor_ref.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();
    let sess_clone = session.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        if let Some(replayed) = check_ipc_wire_replay(&store, &actor_id, &cmd_clone, wire_digest)? {
            return Ok::<_, StoreError>((replayed, false));
        }
        ensure_active_user_principal_conn(&store, &sess_clone)?;
        let resolved_project = store.read_snapshot(|conn, _| {
            resolve_and_enforce_report_subject_scope_conn(
                conn,
                &subject_kind,
                &subject_id,
                cmd_clone.project_id,
                allowed.as_ref(),
            )
        })?;
        let res = store.create_report_snapshot(CreateReportSnapshotRequest {
            actor_id: actor_id.clone(),
            command_id: cmd_clone.command_id,
            request_id: cmd_clone.request_id,
            authority_generation: cmd_clone.authority_generation,
            project_id: resolved_project,
            subject_kind,
            subject_id,
            boundary,
            sections,
            format,
            created_by_principal_id: actor_ref,
        })?;
        record_ipc_wire_digest(&store, &actor_id, &cmd_clone, wire_digest)?;
        Ok((res.receipt, !res.replayed))
    })
    .await
    .map_err(|_| internal_ipc_error("CreateReportSnapshot interrompu", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            1,
            &[],
        )
        .await;
    }
    Ok(receipt)
}

type ReportSnapshotInputs = (String, String, String, Vec<String>, StoreReportFormat);

fn parse_report_snapshot_inputs(
    cmd: &CommandEnvelope,
    payload: CreateReportSnapshotPayload,
) -> Result<ReportSnapshotInputs, IpcError> {
    if payload.include_model_summary == Some(true) {
        return Err(IpcError::from_reason(
            ReasonCode::OperationNotAuthorized,
            "Résumé par modèle non autorisé sur CreateReportSnapshot V1",
        )
        .with_command_id(cmd.command_id));
    }
    let (subject_kind, subject_id) = if let Some(ref sub) = payload.subject {
        (sub.kind.clone(), sub.id.clone())
    } else if let (Some(sk), Some(sid)) = (&payload.subject_kind, &payload.subject_id) {
        (sk.clone(), sid.clone())
    } else if let Some(pid) = cmd.project_id {
        (
            payload.scope.unwrap_or_else(|| String::from("project")),
            pid.to_string(),
        )
    } else {
        return Err(invalid_cmd(
            cmd.command_id,
            "CreateReportSnapshot exige subject ou project_id",
        ));
    };
    if subject_kind.trim().is_empty() || subject_id.trim().is_empty() {
        return Err(invalid_cmd(
            cmd.command_id,
            "subject_kind et subject_id non vides requis",
        ));
    }
    let boundary = payload
        .boundary
        .unwrap_or_else(|| String::from(REPORT_BOUNDARY_CURRENT_SNAPSHOT));
    let sections = if payload.sections.is_empty() {
        vec![
            String::from("outcome"),
            String::from("deliverables"),
            String::from("evidence"),
            String::from("uncertainties"),
        ]
    } else {
        payload.sections
    };
    let format = wire_to_store_report_format(payload.format.unwrap_or(WireReportFormat::Json))
        .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;
    Ok((subject_kind, subject_id, boundary, sections, format))
}

async fn cmd_export_report(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let payload: ExportReportPayload =
        decode_command_payload(cmd, "Charge utile ExportReport invalide ou champs inconnus")?;
    let report_id = match payload.report_id.as_deref() {
        Some(raw) => Uuid::parse_str(raw.trim())
            .map_err(|_| invalid_cmd(cmd.command_id, "report_id invalide"))?,
        None if !cmd.aggregate_id.is_nil() => cmd.aggregate_id,
        None => {
            return Err(invalid_cmd(
                cmd.command_id,
                "ExportReport exige report_id ou aggregate_id non nul",
            ));
        }
    };
    let format = wire_to_store_report_format(payload.format.unwrap_or(WireReportFormat::Json))
        .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;
    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        if let Some(replayed) = check_ipc_wire_replay(&store, &actor_id, &cmd_clone, wire_digest)? {
            return Ok::<_, StoreError>((replayed, false));
        }
        let report = store.get_report_snapshot(report_id)?;
        enforce_report_record_scope(
            report.value.report.project_id,
            cmd_clone.project_id,
            allowed.as_ref(),
        )?;
        let res = store.export_report(ExportReportRequest {
            actor_id: actor_id.clone(),
            command_id: cmd_clone.command_id,
            request_id: cmd_clone.request_id,
            authority_generation: cmd_clone.authority_generation,
            report_id,
            format,
            destination_kind: String::from(EXPORT_DESTINATION_CLIENT_STREAM),
        })?;
        record_ipc_wire_digest(&store, &actor_id, &cmd_clone, wire_digest)?;
        Ok((res.receipt, !res.replayed))
    })
    .await
    .map_err(|_| internal_ipc_error("ExportReport interrompu", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            1,
            &[],
        )
        .await;
    }
    Ok(receipt)
}

async fn cmd_export_bundle(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let payload: ExportBundlePayload =
        decode_command_payload(cmd, "Charge utile ExportBundle invalide ou champs inconnus")?;
    if payload.target_ref.id.trim().is_empty() {
        return Err(invalid_cmd(cmd.command_id, "target_ref.id vide"));
    }
    let _ = wire_to_store_report_format(payload.format)
        .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;
    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        if let Some(replayed) = check_ipc_wire_replay(&store, &actor_id, &cmd_clone, wire_digest)? {
            return Ok::<_, StoreError>((replayed, false));
        }
        let target = store.read_snapshot(|conn, _| {
            resolve_export_bundle_target_conn(
                conn,
                &payload.target_ref,
                cmd_clone.project_id,
                allowed.as_ref(),
            )
        })?;
        let res = store.export_bundle(ExportBundleRequest {
            actor_id: actor_id.clone(),
            command_id: cmd_clone.command_id,
            request_id: cmd_clone.request_id,
            authority_generation: cmd_clone.authority_generation,
            project_id: cmd_clone.project_id,
            target,
            destination_kind: String::from(EXPORT_DESTINATION_CLIENT_STREAM),
        })?;
        record_ipc_wire_digest(&store, &actor_id, &cmd_clone, wire_digest)?;
        Ok((res.receipt, !res.replayed))
    })
    .await
    .map_err(|_| internal_ipc_error("ExportBundle interrompu", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            1,
            &[],
        )
        .await;
    }
    Ok(receipt)
}

// ============================================================================
// Helpers Studio / Scope / Binding / Worker / Integration / Export
// ============================================================================

fn deterministic_version_uuid(registry_version_id: &str) -> Uuid {
    let digest = Sha256Digest::from_bytes(registry_version_id.as_bytes());
    let mut bytes = [0_u8; 16];
    for (dst, src) in bytes.iter_mut().zip(digest.as_raw_bytes().iter()) {
        *dst = *src;
    }
    Uuid::from_bytes(bytes)
}

fn store_scope_to_wire(scope: RegistryScopeKind) -> ScopeKind {
    match scope {
        RegistryScopeKind::Global => ScopeKind::Global,
        RegistryScopeKind::Project => ScopeKind::Project,
        RegistryScopeKind::Repository => ScopeKind::Repository,
    }
}

const fn scope_kind_str(scope: ScopeKind) -> &'static str {
    match scope {
        ScopeKind::Global => "global",
        ScopeKind::User => "user",
        ScopeKind::Repository => "repository",
        ScopeKind::Workspace => "workspace",
        _ => "project",
    }
}

fn map_draft_detail_to_wire(detail: &RegistryDraftDetail) -> RegistryDraftProjection {
    let raw_mode = detail
        .document
        .metadata
        .get("raw_content_mode")
        .and_then(Value::as_str)
        == Some("markdown");
    let content = if raw_mode {
        Some(detail.document.instructions_markdown.clone())
    } else {
        serde_json::to_string(&detail.document).ok()
    };
    RegistryDraftProjection {
        draft_id: detail.draft.draft_id.to_string(),
        entry_kind: detail.draft.entry_kind.as_str().to_owned(),
        scope_kind: store_scope_to_wire(detail.draft.scope_kind),
        namespace: detail.draft.scope_owner_key.clone(),
        entry_id: detail.draft.entry_id.clone(),
        content_hash: detail.draft.content_hash,
        content,
        validation_report_id: detail.draft.validation_report_id.map(|id| id.to_string()),
        revision: detail.draft.revision.as_u64(),
    }
}

fn map_version_detail_to_wire(detail: &RegistryVersionDetail) -> RegistryVersionProjection {
    let v = &detail.version;
    RegistryVersionProjection {
        version_id: RegistryVersionId::from_uuid(deterministic_version_uuid(
            &v.registry_version_id,
        )),
        entry_kind: v.entry_kind.as_str().to_owned(),
        scope_kind: store_scope_to_wire(v.scope_kind),
        namespace: v.scope_owner_key.clone(),
        id: v.entry_id.clone(),
        version: u32::try_from(v.version).unwrap_or(u32::MAX),
        schema_version: v.schema_version,
        content_hash: v.content_hash,
        status: match v.publication_state {
            PublicationState::Published => PublishedVersionState::Published,
            PublicationState::Deprecated => PublishedVersionState::Deprecated,
            PublicationState::Revoked => PublishedVersionState::Revoked,
        },
        author_principal_id: v.author_principal_id.clone(),
        discovery_receipt_id: v.discovery_receipt_id,
        evaluation_report_id: v.evaluation_report_id.to_string(),
        published_at_ms: v.published_at_ms.as_i64(),
    }
}

fn package_role_bundle_document(
    role_id: &str,
    content: Option<&str>,
    skills: &[String],
    provenance_ref: Option<&str>,
    discovery_receipt_id: Option<DiscoveryReceiptId>,
) -> RegistryBundleDocument {
    if let Some(raw) = content
        && let Ok(mut parsed) = serde_json::from_str::<RegistryBundleDocument>(raw)
    {
        attach_bundle_metadata(
            &mut parsed.metadata,
            provenance_ref,
            discovery_receipt_id,
            false,
        );
        if parsed.dependencies.is_empty() && !skills.is_empty() {
            parsed.dependencies = skills.to_vec();
        }
        return parsed;
    }
    let mut metadata = json!({});
    attach_bundle_metadata(&mut metadata, provenance_ref, discovery_receipt_id, true);
    RegistryBundleDocument {
        title: role_id.to_owned(),
        instructions_markdown: content.unwrap_or_default().to_owned(),
        contract: json!({}),
        permissions: Vec::new(),
        dependencies: skills.to_vec(),
        metadata,
    }
}

fn package_skill_bundle_document(
    skill_id: &str,
    content: &str,
    contract_ref: Option<&str>,
    provenance_ref: Option<&str>,
    discovery_receipt_id: Option<DiscoveryReceiptId>,
) -> RegistryBundleDocument {
    if let Ok(mut parsed) = serde_json::from_str::<RegistryBundleDocument>(content) {
        attach_bundle_metadata(
            &mut parsed.metadata,
            provenance_ref,
            discovery_receipt_id,
            false,
        );
        return parsed;
    }
    let mut metadata = json!({});
    attach_bundle_metadata(&mut metadata, provenance_ref, discovery_receipt_id, true);
    RegistryBundleDocument {
        title: skill_id.to_owned(),
        instructions_markdown: content.to_owned(),
        contract: match contract_ref {
            Some(c) => json!({ "contract_ref": c }),
            None => json!({}),
        },
        permissions: Vec::new(),
        dependencies: Vec::new(),
        metadata,
    }
}

fn attach_bundle_metadata(
    metadata: &mut Value,
    provenance_ref: Option<&str>,
    discovery_receipt_id: Option<DiscoveryReceiptId>,
    markdown_mode: bool,
) {
    if !metadata.is_object() {
        *metadata = json!({});
    }
    if let Some(obj) = metadata.as_object_mut() {
        if let Some(prov) = provenance_ref {
            obj.insert(String::from("provenance_ref"), json!(prov));
        }
        if let Some(disc) = discovery_receipt_id {
            obj.insert(
                String::from("discovery_receipt_id"),
                json!(disc.to_string()),
            );
        }
        if markdown_mode {
            obj.insert(String::from("raw_content_mode"), json!("markdown"));
        }
    }
}

fn merge_role_bundle_document(
    existing: &RegistryBundleDocument,
    role_id: Option<&str>,
    content: Option<&str>,
    skills: Option<Vec<String>>,
) -> RegistryBundleDocument {
    if let Some(raw) = content
        && let Ok(parsed) = serde_json::from_str::<RegistryBundleDocument>(raw)
    {
        return parsed;
    }
    let mut doc = existing.clone();
    if let Some(id) = role_id {
        id.clone_into(&mut doc.title);
    }
    if let Some(raw) = content {
        raw.clone_into(&mut doc.instructions_markdown);
    }
    if let Some(deps) = skills {
        doc.dependencies = deps;
    }
    doc
}

fn merge_skill_bundle_document(
    existing: &RegistryBundleDocument,
    skill_id: Option<&str>,
    content: Option<&str>,
    contract_ref: Option<&str>,
) -> RegistryBundleDocument {
    if let Some(raw) = content
        && let Ok(parsed) = serde_json::from_str::<RegistryBundleDocument>(raw)
    {
        return parsed;
    }
    let mut doc = existing.clone();
    if let Some(id) = skill_id {
        id.clone_into(&mut doc.title);
    }
    if let Some(raw) = content {
        raw.clone_into(&mut doc.instructions_markdown);
    }
    if let Some(c) = contract_ref {
        doc.contract = json!({ "contract_ref": c });
    }
    doc
}

fn resolve_studio_scope(
    wire_scope: Option<ScopeKind>,
    wire_owner_key: Option<&str>,
    envelope_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(RegistryScopeKind, String), StoreError> {
    if let Some(ep) = envelope_project
        && allowed.is_some_and(|set| !set.contains(&ep))
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }
    let scope_kind = match (wire_scope, envelope_project) {
        (Some(ScopeKind::Global), _) | (None, None) => RegistryScopeKind::Global,
        (Some(ScopeKind::Project), _) | (None, Some(_)) => RegistryScopeKind::Project,
        (Some(ScopeKind::Repository), _) => RegistryScopeKind::Repository,
        (Some(_), _) => {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: String::from("scope_kind doit être global, project ou repository"),
            });
        }
    };
    let owner_key = match scope_kind {
        RegistryScopeKind::Global => {
            if allowed.is_some() {
                return Err(StoreError::ScopeDenied {
                    reason: Some(ReasonCode::AccessDenied),
                    message: String::from(
                        "Session restreinte par projet interdite sur la portée globale",
                    ),
                });
            }
            String::from("global")
        }
        RegistryScopeKind::Project => {
            let pid = if let Some(raw) = wire_owner_key {
                let p: ProjectId = raw.parse().map_err(|_| StoreError::InvalidArgument {
                    reason: None,
                    message: String::from("scope_owner_key projet invalide"),
                })?;
                if envelope_project.is_some_and(|ep| ep != p) {
                    return Err(StoreError::ScopeDenied {
                        reason: Some(ReasonCode::AccessDenied),
                        message: String::from("scope_owner_key diffère du projet de commande"),
                    });
                }
                p
            } else {
                envelope_project.ok_or_else(|| StoreError::InvalidArgument {
                    reason: None,
                    message: String::from(
                        "project_id ou scope_owner_key requis pour portée projet",
                    ),
                })?
            };
            if allowed.is_some_and(|set| !set.contains(&pid)) {
                return Err(StoreError::ScopeDenied {
                    reason: Some(ReasonCode::AccessDenied),
                    message: String::from("Projet hors du périmètre autorisé"),
                });
            }
            pid.to_string()
        }
        RegistryScopeKind::Repository => {
            if allowed.is_some()
                && envelope_project.is_none_or(|p| allowed.is_some_and(|set| !set.contains(&p)))
            {
                return Err(StoreError::ScopeDenied {
                    reason: Some(ReasonCode::AccessDenied),
                    message: String::from("Dépôt hors du périmètre autorisé"),
                });
            }
            wire_owner_key
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| StoreError::InvalidArgument {
                    reason: None,
                    message: String::from("scope_owner_key requis pour portée repository"),
                })?
                .to_owned()
        }
    };
    Ok((scope_kind, owner_key))
}

fn enforce_registry_read_scope(
    scope_kind: RegistryScopeKind,
    scope_owner_key: &str,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(), StoreError> {
    if let Some(ep) = explicit_project
        && allowed.is_some_and(|set| !set.contains(&ep))
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }
    if scope_kind == RegistryScopeKind::Project
        && let Ok(pid) = scope_owner_key.parse::<ProjectId>()
    {
        if explicit_project.is_some_and(|ep| ep != pid) {
            return Err(StoreError::ScopeDenied {
                reason: Some(ReasonCode::AccessDenied),
                message: String::from("Entrée de registre hors du projet demandé"),
            });
        }
        if allowed.is_some_and(|set| !set.contains(&pid)) {
            return Err(StoreError::ScopeDenied {
                reason: Some(ReasonCode::AccessDenied),
                message: String::from("Entrée de registre hors du périmètre autorisé"),
            });
        }
    }
    Ok(())
}

fn enforce_registry_write_scope(
    scope_kind: RegistryScopeKind,
    scope_owner_key: &str,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(), StoreError> {
    enforce_registry_read_scope(scope_kind, scope_owner_key, explicit_project, allowed)?;
    if scope_kind != RegistryScopeKind::Project && allowed.is_some() {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from(
                "Modification globale/dépôt interdite sous portée projet restreinte",
            ),
        });
    }
    Ok(())
}

fn collect_studio_search_items_sql(
    conn: &Connection,
    kind: StudioEntryKind,
    term: Option<&str>,
    scope_kind: Option<ScopeKind>,
    status_filter: Option<&str>,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Vec<RegistrySearchItem>, StoreError> {
    let scope_str = scope_kind.map(scope_kind_str);
    let needle = term
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty());
    let mut items = Vec::new();

    if matches!(status_filter, None | Some("draft" | "validated")) {
        collect_studio_draft_items_sql(
            conn,
            kind,
            scope_str,
            needle.as_deref(),
            status_filter,
            explicit_project,
            allowed,
            &mut items,
        )?;
    }

    if matches!(
        status_filter,
        None | Some("published" | "deprecated" | "revoked")
    ) {
        collect_studio_version_items_sql(
            conn,
            kind,
            scope_str,
            needle.as_deref(),
            status_filter,
            explicit_project,
            allowed,
            &mut items,
        )?;
    }

    Ok(items)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Collecte SQL filtrée des brouillons studio"
)]
fn collect_studio_draft_items_sql(
    conn: &Connection,
    kind: StudioEntryKind,
    scope_str: Option<&str>,
    needle: Option<&str>,
    status_filter: Option<&str>,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    items: &mut Vec<RegistrySearchItem>,
) -> Result<(), StoreError> {
    let mut d_stmt = conn.prepare(
        "SELECT draft_id, scope_kind, scope_owner_key, entry_id, validation_report_id, revision
           FROM registry_drafts
          WHERE entry_kind = ?1
            AND (?2 IS NULL OR scope_kind = ?2)
          ORDER BY entry_id ASC",
    )?;
    let drafts = d_stmt
        .query_map(params![kind.as_str(), scope_str], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, i64>(5)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (draft_id, sk_str, owner, entry_id, val_id, rev) in drafts {
        let sk = parse_registry_scope(&sk_str)?;
        if enforce_registry_read_scope(sk, &owner, explicit_project, allowed).is_err() {
            continue;
        }
        if let Some(q) = needle
            && !entry_id.to_lowercase().contains(q)
            && !draft_id.to_lowercase().contains(q)
        {
            continue;
        }
        let st = if val_id.is_some() {
            "validated"
        } else {
            "draft"
        };
        if status_filter.is_some_and(|sf| sf != st) {
            continue;
        }
        items.push(RegistrySearchItem {
            id: entry_id,
            draft_id: Some(draft_id),
            version_id: None,
            version: 0,
            namespace: owner,
            status: String::from(st),
            revision: u64::try_from(rev).unwrap_or(0),
        });
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Collecte SQL des versions publiées studio"
)]
fn collect_studio_version_items_sql(
    conn: &Connection,
    kind: StudioEntryKind,
    scope_str: Option<&str>,
    needle: Option<&str>,
    status_filter: Option<&str>,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    items: &mut Vec<RegistrySearchItem>,
) -> Result<(), StoreError> {
    let mut v_stmt = conn.prepare(
        "SELECT registry_version_id, scope_kind, scope_owner_key, entry_id, version, publication_state
           FROM registry_versions
          WHERE entry_kind = ?1
            AND (?2 IS NULL OR scope_kind = ?2)
            AND (?3 IS NULL OR publication_state = ?3)
          ORDER BY entry_id ASC, version DESC",
    )?;
    let versions = v_stmt
        .query_map(params![kind.as_str(), scope_str, status_filter], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, String>(5)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (ver_id, sk_str, owner, entry_id, ver_i64, pub_state) in versions {
        let sk = parse_registry_scope(&sk_str)?;
        if enforce_registry_read_scope(sk, &owner, explicit_project, allowed).is_err() {
            continue;
        }
        if let Some(q) = needle
            && !entry_id.to_lowercase().contains(q)
            && !ver_id.to_lowercase().contains(q)
        {
            continue;
        }
        let ver_u32 = u32::try_from(ver_i64).unwrap_or(u32::MAX);
        items.push(RegistrySearchItem {
            id: entry_id,
            draft_id: None,
            version_id: Some(deterministic_version_uuid(&ver_id).to_string()),
            version: ver_u32,
            namespace: owner,
            status: pub_state,
            revision: u64::from(ver_u32),
        });
    }
    Ok(())
}

fn read_draft_scope_conn(
    conn: &Connection,
    kind: StudioEntryKind,
    draft_id: DraftId,
) -> Result<(RegistryScopeKind, String), StoreError> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT scope_kind, scope_owner_key
               FROM registry_drafts
              WHERE draft_id = ?1 AND entry_kind = ?2",
            params![draft_id.to_string(), kind.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((sk_raw, owner)) = row else {
        return Err(StoreError::NotFound(format!("brouillon {draft_id}")));
    };
    Ok((parse_registry_scope(&sk_raw)?, owner))
}

fn resolve_draft_id_conn(
    conn: &Connection,
    kind: StudioEntryKind,
    payload_draft_id: Option<&str>,
    aggregate_id: Uuid,
    artifact_id: Option<&str>,
    project_id: Option<ProjectId>,
) -> Result<DraftId, StoreError> {
    if let Some(raw) = payload_draft_id {
        return raw
            .parse::<DraftId>()
            .map_err(|_| StoreError::InvalidArgument {
                reason: None,
                message: String::from("draft_id UUID invalide"),
            });
    }
    if !aggregate_id.is_nil() {
        let d = DraftId::from_uuid(aggregate_id);
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM registry_drafts WHERE draft_id = ?1 AND entry_kind = ?2)",
            params![d.to_string(), kind.as_str()],
            |r| r.get(0),
        )?;
        if exists {
            return Ok(d);
        }
    }
    if let Some(entry_id) = artifact_id {
        let proj_str = project_id.map(|p| p.to_string());
        let found: Option<String> = conn
            .query_row(
                "SELECT draft_id FROM registry_drafts
                  WHERE entry_kind = ?1 AND entry_id = ?2
                    AND (?3 IS NULL OR scope_owner_key = ?3 OR scope_kind = 'global')
                  ORDER BY CASE scope_kind WHEN 'project' THEN 0 ELSE 1 END ASC
                  LIMIT 1",
                params![kind.as_str(), entry_id, proj_str],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = found {
            return id.parse::<DraftId>().map_err(StoreError::from);
        }
    }
    if !aggregate_id.is_nil() {
        return Ok(DraftId::from_uuid(aggregate_id));
    }
    Err(StoreError::NotFound(String::from("brouillon de registre")))
}

fn resolve_registry_version_string_conn(
    conn: &Connection,
    kind: StudioEntryKind,
    version_uuid: Option<RegistryVersionId>,
    logical_id: Option<&str>,
    version_num: Option<u64>,
    project_id: Option<ProjectId>,
) -> Result<String, StoreError> {
    if let Some(vid) = version_uuid {
        let rec = resolve_version_by_uuid_conn(conn, kind, vid)?;
        return Ok(rec.registry_version_id);
    }
    let Some(entry_id) = logical_id.filter(|s| !s.trim().is_empty()) else {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: String::from("registry_version_id ou identifiant + version requis"),
        });
    };
    let Some(ver) = version_num else {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: String::from("numéro de version exact requis"),
        });
    };
    let proj_str = project_id.map(|p| p.to_string());
    let ver_i64 = i64::try_from(ver).unwrap_or(i64::MAX);
    let found: Option<String> = conn
        .query_row(
            "SELECT registry_version_id FROM registry_versions
              WHERE entry_kind = ?1 AND entry_id = ?2 AND version = ?3
                AND (?4 IS NULL OR scope_owner_key = ?4 OR scope_kind = 'global')
              ORDER BY CASE scope_kind WHEN 'project' THEN 0 ELSE 1 END ASC
              LIMIT 1",
            params![kind.as_str(), entry_id, ver_i64, proj_str],
            |r| r.get(0),
        )
        .optional()?;
    found.ok_or_else(|| StoreError::NotFound(format!("version {entry_id}@{ver}")))
}

fn resolve_version_by_uuid_conn(
    conn: &Connection,
    kind: StudioEntryKind,
    vid: RegistryVersionId,
) -> Result<RegistryVersionRecord, StoreError> {
    let target = vid.as_uuid();
    let target_str = target.to_string();
    let mut stmt = conn.prepare(
        "SELECT registry_version_id, entry_kind, scope_kind, scope_owner_key, entry_id,
                version, schema_version, content_hash, publication_state, author_principal_id,
                discovery_receipt_id, evaluation_report_id, published_at_ms
           FROM registry_versions
          WHERE entry_kind = ?1",
    )?;
    let rows = stmt.query_map([kind.as_str()], map_registry_version_row_sql)?;
    for row in rows {
        let rec = row??;
        if rec.registry_version_id == target_str
            || deterministic_version_uuid(&rec.registry_version_id) == target
        {
            return Ok(rec);
        }
    }
    Err(StoreError::NotFound(format!("version {vid}")))
}

fn resolve_version_by_ref_conn(
    conn: &Connection,
    kind_filter: Option<StudioEntryKind>,
    reference: &str,
) -> Result<RegistryVersionRecord, StoreError> {
    let parsed_uuid = Uuid::parse_str(reference.trim()).ok();
    let kind_str = kind_filter.map(StudioEntryKind::as_str);
    let mut stmt = conn.prepare(
        "SELECT registry_version_id, entry_kind, scope_kind, scope_owner_key, entry_id,
                version, schema_version, content_hash, publication_state, author_principal_id,
                discovery_receipt_id, evaluation_report_id, published_at_ms
           FROM registry_versions
          WHERE (?1 IS NULL OR entry_kind = ?1)",
    )?;
    let rows = stmt.query_map([kind_str], map_registry_version_row_sql)?;
    for row in rows {
        let rec = row??;
        if rec.registry_version_id == reference
            || parsed_uuid
                .is_some_and(|u| deterministic_version_uuid(&rec.registry_version_id) == u)
        {
            return Ok(rec);
        }
    }
    Err(StoreError::NotFound(format!("version '{reference}'")))
}

fn map_registry_version_row_sql(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<RegistryVersionRecord, StoreError>> {
    let version_id: String = row.get(0)?;
    let entry_kind: String = row.get(1)?;
    let scope_kind: String = row.get(2)?;
    let scope_owner_key: String = row.get(3)?;
    let entry_id: String = row.get(4)?;
    let version: i64 = row.get(5)?;
    let schema_version: i64 = row.get(6)?;
    let content_hash: String = row.get(7)?;
    let pub_state: String = row.get(8)?;
    let author: String = row.get(9)?;
    let disc_id: String = row.get(10)?;
    let eval_id: String = row.get(11)?;
    let published_at_ms: i64 = row.get(12)?;
    Ok((|| {
        Ok(RegistryVersionRecord {
            registry_version_id: version_id,
            entry_kind: parse_studio_kind(&entry_kind)?,
            scope_kind: parse_registry_scope(&scope_kind)?,
            scope_owner_key,
            entry_id,
            version: u64::try_from(version).unwrap_or(1),
            schema_version: u32::try_from(schema_version).unwrap_or(1),
            content_hash: content_hash.parse()?,
            publication_state: match pub_state.as_str() {
                "published" => PublicationState::Published,
                "deprecated" => PublicationState::Deprecated,
                "revoked" => PublicationState::Revoked,
                other => {
                    return Err(StoreError::StorageCorrupt(format!(
                        "publication_state inconnu : {other}"
                    )));
                }
            },
            author_principal_id: author,
            discovery_receipt_id: disc_id.parse()?,
            evaluation_report_id: Uuid::parse_str(&eval_id)
                .map_err(|e| StoreError::StorageCorrupt(e.to_string()))?,
            published_at_ms: TimestampMs::new(published_at_ms),
        })
    })())
}

fn parse_studio_kind(raw: &str) -> Result<StudioEntryKind, StoreError> {
    match raw {
        "role" => Ok(StudioEntryKind::Role),
        "skill" => Ok(StudioEntryKind::Skill),
        other => Err(StoreError::StorageCorrupt(format!(
            "entry_kind studio inattendu : {other}"
        ))),
    }
}

fn parse_registry_scope(raw: &str) -> Result<RegistryScopeKind, StoreError> {
    match raw {
        "global" => Ok(RegistryScopeKind::Global),
        "project" => Ok(RegistryScopeKind::Project),
        "repository" => Ok(RegistryScopeKind::Repository),
        other => Err(StoreError::StorageCorrupt(format!(
            "scope_kind inconnu : {other}"
        ))),
    }
}

fn enforce_eval_subject_scope_conn(
    conn: &Connection,
    subject_kind: &str,
    subject_id: &str,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(), StoreError> {
    match subject_kind {
        "role_draft" | "skill_draft" => {
            if let Ok(did) = subject_id.parse::<DraftId>() {
                let kind = if subject_kind.starts_with("role") {
                    StudioEntryKind::Role
                } else {
                    StudioEntryKind::Skill
                };
                if let Ok((sk, owner)) = read_draft_scope_conn(conn, kind, did) {
                    enforce_registry_read_scope(sk, &owner, explicit_project, allowed)?;
                }
            }
        }
        "skill_evaluation" => {
            if let Ok(rec) =
                resolve_version_by_ref_conn(conn, Some(StudioEntryKind::Skill), subject_id)
            {
                enforce_registry_read_scope(
                    rec.scope_kind,
                    &rec.scope_owner_key,
                    explicit_project,
                    allowed,
                )?;
            } else if let Ok(did) = subject_id.parse::<DraftId>()
                && let Ok((sk, owner)) = read_draft_scope_conn(conn, StudioEntryKind::Skill, did)
            {
                enforce_registry_read_scope(sk, &owner, explicit_project, allowed)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn compute_workflow_version_diff_conn(
    conn: &Connection,
    left_ref: &str,
    right_ref: &str,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(Vec<VersionDiffEntry>, Vec<String>), StoreError> {
    let read_wf = |id: &str| -> Result<(String, Option<String>), StoreError> {
        conn.query_row(
            "SELECT content_hash, publication_project_id FROM workflow_versions WHERE workflow_version_id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| StoreError::NotFound(format!("workflow_version '{id}'")))
    };
    let (l_hash, l_proj) = read_wf(left_ref)?;
    let (r_hash, r_proj) = read_wf(right_ref)?;
    for p_opt in [l_proj, r_proj] {
        if let Some(pid) = p_opt.as_deref().and_then(|s| s.parse::<ProjectId>().ok()) {
            enforce_registry_read_scope(
                RegistryScopeKind::Project,
                &pid.to_string(),
                explicit_project,
                allowed,
            )?;
        }
    }
    let mut entries = Vec::new();
    if l_hash != r_hash {
        entries.push(VersionDiffEntry {
            path: String::from("workflow_definition.content_hash"),
            change_kind: String::from("modified"),
            before: Some(l_hash),
            after: Some(r_hash),
        });
    }
    Ok((entries, Vec::new()))
}

fn compute_automation_version_diff_conn(
    conn: &Connection,
    left_ref: &str,
    right_ref: &str,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(Vec<VersionDiffEntry>, Vec<String>), StoreError> {
    let read_auto = |id: &str| -> Result<(String, String, String, String), StoreError> {
        conn.query_row(
            "SELECT av.content_hash, av.parameter_schema_hash, rv.scope_kind, rv.scope_owner_key
               FROM automation_versions av
               JOIN registry_versions rv ON rv.registry_version_id = av.registry_version_id
              WHERE av.automation_version_id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?
        .ok_or_else(|| StoreError::NotFound(format!("automation_version '{id}'")))
    };
    let (l_hash, l_schema, l_sk, l_owner) = read_auto(left_ref)?;
    let (r_hash, r_schema, r_sk, r_owner) = read_auto(right_ref)?;
    enforce_registry_read_scope(
        parse_registry_scope(&l_sk)?,
        &l_owner,
        explicit_project,
        allowed,
    )?;
    enforce_registry_read_scope(
        parse_registry_scope(&r_sk)?,
        &r_owner,
        explicit_project,
        allowed,
    )?;

    let mut entries = Vec::new();
    if l_hash != r_hash {
        entries.push(VersionDiffEntry {
            path: String::from("automation.content_hash"),
            change_kind: String::from("modified"),
            before: Some(l_hash),
            after: Some(r_hash),
        });
    }
    if l_schema != r_schema {
        entries.push(VersionDiffEntry {
            path: String::from("automation.parameter_schema_hash"),
            change_kind: String::from("modified"),
            before: Some(l_schema),
            after: Some(r_schema),
        });
    }
    Ok((entries, Vec::new()))
}

fn list_registry_version_usages_sql(
    conn: &Connection,
    rec: &RegistryVersionRecord,
) -> Result<Vec<VersionUsageItem>, StoreError> {
    let mut items = Vec::new();
    let ver_uuid_str = deterministic_version_uuid(&rec.registry_version_id).to_string();

    // 1. Mission assignments
    let mut ma_stmt = conn.prepare(
        "SELECT ma.assignment_id, ma.state, m.project_id
           FROM mission_assignments ma
           JOIN missions m ON m.mission_id = ma.mission_id
          WHERE ma.role_version_id IN (?1, ?2)
          ORDER BY ma.assignment_id ASC",
    )?;
    for row in ma_stmt.query_map(params![rec.registry_version_id, ver_uuid_str], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })? {
        let (id, state, pid_str) = row?;
        items.push(VersionUsageItem {
            consumer_kind: String::from("mission"),
            consumer_id: id,
            consumer_state: state,
            project_id: pid_str.parse().ok(),
        });
    }

    // 2. Invocations & effective bundles
    let mut eb_stmt = conn.prepare(
        "SELECT i.invocation_id, i.state, m.project_id
           FROM effective_bundles eb
           JOIN invocations i ON i.effective_bundle_hash = eb.bundle_hash
           LEFT JOIN workflow_runs r ON r.run_id = i.run_id
           LEFT JOIN missions m ON m.mission_id = r.mission_id
          WHERE eb.role_version_id IN (?1, ?2)
          ORDER BY i.invocation_id ASC",
    )?;
    for row in eb_stmt.query_map(params![rec.registry_version_id, ver_uuid_str], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
        ))
    })? {
        let (id, state, pid_opt) = row?;
        items.push(VersionUsageItem {
            consumer_kind: String::from("run"),
            consumer_id: id,
            consumer_state: state,
            project_id: pid_opt.and_then(|s| s.parse().ok()),
        });
    }

    // 3. Registry bindings
    let mut b_stmt = conn.prepare(
        "SELECT rb.run_id, rb.slot_id, rb.state, m.project_id
           FROM registry_bindings rb
           JOIN workflow_runs wr ON wr.run_id = rb.run_id
           JOIN missions m ON m.mission_id = wr.mission_id
          WHERE rb.bound_versions_hash IN (?1, ?2, ?3)
          ORDER BY rb.run_id ASC, rb.slot_id ASC",
    )?;
    for row in b_stmt.query_map(
        params![
            rec.content_hash.as_prefixed_str(),
            rec.registry_version_id,
            ver_uuid_str
        ],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        },
    )? {
        let (run_id, slot_id, state, pid_str) = row?;
        items.push(VersionUsageItem {
            consumer_kind: String::from("run"),
            consumer_id: format!("{run_id}:{slot_id}"),
            consumer_state: state,
            project_id: pid_str.parse().ok(),
        });
    }

    Ok(items)
}

fn list_workflow_version_usages_sql(
    conn: &Connection,
    version_id: &str,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Vec<VersionUsageItem>, StoreError> {
    let wf_proj: Option<Option<String>> = conn
        .query_row(
            "SELECT publication_project_id FROM workflow_versions WHERE workflow_version_id = ?1",
            [version_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(p_opt) = wf_proj else {
        return Err(StoreError::NotFound(format!(
            "workflow_version '{version_id}'"
        )));
    };
    if let Some(pid) = p_opt.as_deref().and_then(|s| s.parse::<ProjectId>().ok()) {
        enforce_registry_read_scope(
            RegistryScopeKind::Project,
            &pid.to_string(),
            explicit_project,
            allowed,
        )?;
    }
    let mut stmt = conn.prepare(
        "SELECT wr.run_id, wr.state, m.project_id
           FROM workflow_runs wr
           JOIN missions m ON m.mission_id = wr.mission_id
          WHERE wr.workflow_version_id = ?1
          ORDER BY wr.run_id ASC",
    )?;
    let mut out = Vec::new();
    for row in stmt.query_map([version_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })? {
        let (run_id, state, pid_str) = row?;
        out.push(VersionUsageItem {
            consumer_kind: String::from("run"),
            consumer_id: run_id,
            consumer_state: state,
            project_id: pid_str.parse().ok(),
        });
    }
    Ok(out)
}

fn list_automation_version_usages_sql(
    conn: &Connection,
    version_id: &str,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Vec<VersionUsageItem>, StoreError> {
    let scope_row: Option<(String, String)> = conn
        .query_row(
            "SELECT rv.scope_kind, rv.scope_owner_key
               FROM automation_versions av
               JOIN registry_versions rv ON rv.registry_version_id = av.registry_version_id
              WHERE av.automation_version_id = ?1",
            [version_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((sk, owner)) = scope_row else {
        return Err(StoreError::NotFound(format!(
            "automation_version '{version_id}'"
        )));
    };
    enforce_registry_read_scope(
        parse_registry_scope(&sk)?,
        &owner,
        explicit_project,
        allowed,
    )?;

    let mut stmt = conn.prepare(
        "SELECT ar.run_id, wr.state, m.project_id
           FROM automation_runs ar
           JOIN workflow_runs wr ON wr.run_id = ar.run_id
           JOIN missions m ON m.mission_id = wr.mission_id
          WHERE ar.automation_version_id = ?1
          ORDER BY ar.run_id ASC",
    )?;
    let mut out = Vec::new();
    for row in stmt.query_map([version_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })? {
        let (run_id, state, pid_str) = row?;
        out.push(VersionUsageItem {
            consumer_kind: String::from("automation"),
            consumer_id: run_id,
            consumer_state: state,
            project_id: pid_str.parse().ok(),
        });
    }
    Ok(out)
}

// ============================================================================
// Worker / Anchor / Evidence Security Helpers
// ============================================================================

fn enforce_worker_channel_strict(
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<(), IpcError> {
    if session.client_kind != ClientKind::Worker
        || !session.capabilities.contains(&Capability::WorkerReport)
        || session.capabilities.contains(&Capability::Administer)
    {
        return Err(IpcError::from_reason(
            ReasonCode::OperationNotAuthorized,
            format!(
                "Opération '{}' strictement réservée au canal worker authentifié",
                cmd.command_type
            ),
        )
        .with_command_id(cmd.command_id));
    }
    Ok(())
}

fn verify_claim_worker_principal_conn(
    conn: &Connection,
    actor_ref: &str,
) -> Result<(), StoreError> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT principal_kind, state FROM principals WHERE principal_id = ?1",
            [actor_ref],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match row {
        Some((kind, state)) if kind == "agent" && state == "active" => Ok(()),
        Some((kind, state)) => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: format!(
                "principal '{actor_ref}' ({kind}/{state}) non autorisé à émettre un worker claim"
            ),
        }),
        None if actor_ref.starts_with("worker:") => Ok(()),
        None => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: format!("principal worker '{actor_ref}' non enregistré"),
        }),
    }
}

fn require_trusted_service_or_system_principal_conn(
    conn: &Connection,
    actor_ref: &str,
) -> Result<(), StoreError> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT principal_kind, state FROM principals WHERE principal_id = ?1",
            [actor_ref],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match row {
        Some((kind, state))
            if matches!(kind.as_str(), "service" | "system") && state == "active" =>
        {
            Ok(())
        }
        _ => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: format!(
                "principal '{actor_ref}' non habilité : observation et jugement réservés aux services/harness fiables"
            ),
        }),
    }
}

fn verify_claim_anchor_conn(
    conn: &Connection,
    actor_ref: &str,
    run_id: Option<RunId>,
    action_id: Option<ActionId>,
    cmd_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(Option<ProjectId>, Option<RunId>), StoreError> {
    let (action_project, action_run, action_inv, action_origin): (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    ) = if let Some(aid) = action_id {
        let row: Option<(Option<String>, Option<String>, Option<String>, String)> = conn
            .query_row(
                "SELECT project_id, run_id, invocation_id, origin_kind FROM actions WHERE action_id = ?1",
                [aid.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((ap, ar, ai, ao)) = row else {
            return Err(StoreError::CapabilityDenied {
                reason: ReasonCode::OperationNotAuthorized,
                message: format!("action '{aid}' introuvable pour le claim"),
            });
        };
        if ao == "control_plane" {
            return Err(StoreError::CapabilityDenied {
                reason: ReasonCode::OperationNotAuthorized,
                message: String::from("claim interdit sur une action control_plane"),
            });
        }
        (ap, ar, ai, Some(ao))
    } else {
        (None, None, None, None)
    };

    if let (Some(req_r), Some(act_r)) = (run_id, action_run.as_deref())
        && req_r.to_string() != act_r
    {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: String::from("divergence entre run_id et action_id du claim"),
        });
    }

    let effective_run = match (run_id, action_run.as_deref()) {
        (Some(r), _) => Some(r),
        (None, Some(ar)) => Some(ar.parse::<RunId>()?),
        (None, None) => None,
    };

    let (run_project, mission_id): (Option<ProjectId>, Option<String>) =
        if let Some(rid) = effective_run {
            let row: Option<(String, String)> = conn
                .query_row(
                    "SELECT m.project_id, r.mission_id
                       FROM workflow_runs r
                       JOIN missions m ON m.mission_id = r.mission_id
                      WHERE r.run_id = ?1",
                    [rid.to_string()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((p_str, m_str)) = row else {
                return Err(StoreError::CapabilityDenied {
                    reason: ReasonCode::OperationNotAuthorized,
                    message: format!("run '{rid}' introuvable pour le claim"),
                });
            };
            (Some(p_str.parse()?), Some(m_str))
        } else {
            (None, None)
        };

    // Vérification d'existence d'une invocation ou affectation active dans le store pour ce claim
    let claimed_agent_id = actor_ref.strip_prefix("worker:agent:");
    let has_execution_anchor = verify_claim_execution_anchor_conn(
        conn,
        claimed_agent_id,
        action_inv.as_deref(),
        action_origin.as_deref(),
        effective_run,
        mission_id.as_deref(),
    )?;

    if !has_execution_anchor {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: String::from(
                "aucune invocation ou affectation active correspondante trouvée dans le store pour ce claim",
            ),
        });
    }

    let resolved_project = run_project.or_else(|| {
        action_project
            .as_deref()
            .and_then(|s| s.parse::<ProjectId>().ok())
    });
    enforce_optional_project_scope(resolved_project, cmd_project, allowed)?;
    Ok((resolved_project, effective_run))
}

fn verify_claim_execution_anchor_conn(
    conn: &Connection,
    claimed_agent_id: Option<&str>,
    action_inv: Option<&str>,
    action_origin: Option<&str>,
    effective_run: Option<RunId>,
    mission_id: Option<&str>,
) -> Result<bool, StoreError> {
    if let Some(inv_id) = action_inv {
        return match claimed_agent_id {
            Some(agent_id) => {
                let inv_agent: Option<String> = conn
                    .query_row(
                        "SELECT agent_id FROM invocations WHERE invocation_id = ?1",
                        [inv_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                Ok(inv_agent.as_deref() == Some(agent_id))
            }
            None => Ok(action_origin == Some("invocation")),
        };
    }
    let Some(rid) = effective_run else {
        return Ok(false);
    };
    let inv_ok: bool = match claimed_agent_id {
        Some(agent_id) => conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM invocations WHERE run_id = ?1 AND agent_id = ?2)",
            params![rid.to_string(), agent_id],
            |r| r.get(0),
        )?,
        None => conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM invocations WHERE run_id = ?1)",
            [rid.to_string()],
            |r| r.get(0),
        )?,
    };
    let assign_ok: bool = match (mission_id, claimed_agent_id) {
        (Some(mid), Some(agent_id)) => conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM mission_assignments WHERE mission_id = ?1 AND agent_id = ?2 AND state = 'active')",
            params![mid, agent_id],
            |r| r.get(0),
        )?,
        (Some(mid), None) => conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM mission_assignments WHERE mission_id = ?1 AND state = 'active')",
            [mid],
            |r| r.get(0),
        )?,
        (None, _) => false,
    };
    Ok(inv_ok || assign_ok)
}

fn verify_observation_or_judgment_anchor_conn(
    conn: &Connection,
    run_id: Option<RunId>,
    action_id: Option<ActionId>,
    cmd_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(Option<ProjectId>, Option<RunId>), StoreError> {
    let (action_project, action_run): (Option<String>, Option<String>) =
        if let Some(aid) = action_id {
            let row: Option<(Option<String>, Option<String>)> = conn
                .query_row(
                    "SELECT project_id, run_id FROM actions WHERE action_id = ?1",
                    [aid.to_string()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            row.ok_or_else(|| StoreError::NotFound(format!("action '{aid}'")))?
        } else {
            (None, None)
        };
    if let (Some(r), Some(ar)) = (run_id, action_run.as_deref())
        && r.to_string() != ar
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceSnapshotMismatch),
            message: String::from("divergence entre run_id et action_id"),
        });
    }
    let effective_run = match (run_id, action_run.as_deref()) {
        (Some(r), _) => Some(r),
        (None, Some(ar)) => Some(ar.parse::<RunId>()?),
        (None, None) => None,
    };
    let run_project = if let Some(rid) = effective_run {
        let p_str: Option<String> = conn
            .query_row(
                "SELECT m.project_id
                   FROM workflow_runs r
                   JOIN missions m ON m.mission_id = r.mission_id
                  WHERE r.run_id = ?1",
                [rid.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        let p = p_str.ok_or_else(|| StoreError::NotFound(format!("run '{rid}'")))?;
        Some(p.parse::<ProjectId>()?)
    } else {
        None
    };
    let resolved_project = run_project.or_else(|| {
        action_project
            .as_deref()
            .and_then(|s| s.parse::<ProjectId>().ok())
    });
    enforce_optional_project_scope(resolved_project, cmd_project, allowed)?;
    Ok((resolved_project, effective_run))
}

fn verify_judgment_evidence_inputs_conn(
    conn: &Connection,
    store: &UnleashStore,
    judge_actor_ref: &str,
    payload: &RecordJudgmentPayload,
    effective_run: Option<RunId>,
) -> Result<(), StoreError> {
    for obs_id in &payload.observation_ids {
        let kind: Option<String> = conn
            .query_row(
                "SELECT kind FROM evidence WHERE evidence_id = ?1",
                [obs_id.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        match kind.as_deref() {
            Some("observation") => {}
            Some(other) => {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::ContractRejected),
                    message: format!(
                        "observation_id '{obs_id}' a kind='{other}' au lieu de 'observation'"
                    ),
                });
            }
            None => {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::EvidenceUnavailable),
                    message: format!("observation '{obs_id}' absente"),
                });
            }
        }
    }

    for claim_id in &payload.claim_ids {
        let row: Option<(String, Option<String>, Option<String>, String, String)> = conn
            .query_row(
                "SELECT kind, run_id, snapshot_ref, object_hash, producer_id
                   FROM evidence WHERE evidence_id = ?1",
                [claim_id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let Some((kind, claim_run, claim_snap, obj_hash_str, producer_id)) = row else {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::EvidenceUnavailable),
                message: format!("claim '{claim_id}' introuvable"),
            });
        };
        if kind != "claim" {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: format!("'{claim_id}' n'est pas un claim (kind='{kind}')"),
            });
        }
        if producer_id == judge_actor_ref {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: String::from("auto-certification interdite : juge == producteur du claim"),
            });
        }
        if let (Some(er), Some(cr)) = (effective_run, claim_run.as_deref())
            && er.to_string() != cr
        {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::EvidenceSnapshotMismatch),
                message: String::from("divergence de run_id entre claim et jugement"),
            });
        }
        if claim_snap.as_deref() != Some(payload.subject.snapshot_ref.id.as_str()) {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::EvidenceSnapshotMismatch),
                message: String::from("divergence de snapshot_ref entre claim et jugement"),
            });
        }
        if let Ok(digest) = obj_hash_str.parse::<Sha256Digest>()
            && let Ok(bytes) = store.read_verified_object_bytes(digest)
            && let Ok(doc) = serde_json::from_slice::<Value>(&bytes)
            && let Some(claim_sha) = doc
                .pointer("/subject/snapshot_ref/sha256")
                .and_then(Value::as_str)
            && claim_sha != payload.subject.snapshot_ref.sha256
        {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::EvidenceSnapshotMismatch),
                message: String::from("divergence de snapshot_ref.sha256 entre claim et jugement"),
            });
        }
    }
    Ok(())
}

fn is_valid_sha256_hex(raw: &str) -> bool {
    raw.len() == 64 && raw.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

// ============================================================================
// Helpers Publication Git (F010)
// ============================================================================

struct PreparedIntegrationPublish {
    candidate: IntegrationCandidateRecord,
    lease_id: LeaseId,
    lease_epoch: u64,
    auto_acquired_lease: bool,
    action_id: ActionId,
}

fn prepare_integration_publish(
    store: &UnleashStore,
    cmd: &CommandEnvelope,
    payload: &PublishIntegrationPayload,
    candidate_id: IntegrationCandidateId,
    actor_ref: &str,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<PreparedIntegrationPublish, StoreError> {
    let candidate = store.read_snapshot(|conn, _| {
        validate_integration_candidate_conn(conn, cmd, payload, candidate_id, allowed)
    })?;
    let expected_key = format!("{}:{}", candidate.repo_id, candidate.target.ref_name);
    let (lease_id, lease_epoch, auto_acquired_lease) =
        acquire_or_verify_integration_lease(store, cmd.command_id, payload, &expected_key)?;

    let action_id = ActionId::from_uuid(derive_uuid(cmd.command_id.as_uuid(), "pub-action"));
    let payload_hash = canonical_sha256(&json!({
        "candidate_id": candidate_id.to_string(),
        "repo_id": candidate.repo_id,
        "target_ref": candidate.target.ref_name,
        "new_oid": candidate.new_oid,
    }))?
    .as_prefixed_str();
    let scope_id = payload
        .scope_id
        .clone()
        .unwrap_or_else(|| format!("repo:{}", candidate.repo_id));
    record_dispatching_integration_action(
        store,
        &candidate,
        actor_ref,
        action_id,
        lease_id,
        lease_epoch,
        &payload_hash,
        &scope_id,
    )?;

    Ok(PreparedIntegrationPublish {
        candidate,
        lease_id,
        lease_epoch,
        auto_acquired_lease,
        action_id,
    })
}

fn validate_integration_candidate_conn(
    conn: &Connection,
    cmd: &CommandEnvelope,
    payload: &PublishIntegrationPayload,
    candidate_id: IntegrationCandidateId,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<IntegrationCandidateRecord, StoreError> {
    let rec = read_integration_candidate_sql(conn, candidate_id)?;
    enforce_optional_project_scope(Some(rec.project_id), cmd.project_id, allowed)?;
    if let Some(exp_rev) = payload.candidate_revision
        && Revision::new(exp_rev) != rec.revision
    {
        return Err(StoreError::RevisionConflict {
            current_revision: rec.revision,
            expected_revision: Revision::new(exp_rev),
            command_id: Some(cmd.command_id),
        });
    }
    if let Some(ref repo) = payload.repo_id
        && repo != &rec.repo_id
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: String::from("repo_id diverge du candidat préparé"),
        });
    }
    if payload.target_ref != rec.target.ref_name {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: String::from("target_ref diverge du candidat préparé"),
        });
    }
    if let Some(ref exp_oid) = payload.expected_target_oid {
        match &rec.target.precondition {
            IntegrationTargetPrecondition::ObservedOid(obs) if obs == exp_oid => {}
            _ => {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::PublicationConflict),
                    message: String::from(
                        "expected_target_oid diverge de la précondition du candidat",
                    ),
                });
            }
        }
    }
    let blocking: Option<String> = conn
        .query_row(
            "SELECT state FROM integration_publications
              WHERE candidate_id = ?1 AND state IN ('outcome_unknown', 'published')
              LIMIT 1",
            [candidate_id.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    match blocking.as_deref() {
        Some("outcome_unknown") => Err(StoreError::ActionOutcomeUnknown {
            action_id: ActionId::from_uuid(derive_uuid(cmd.command_id.as_uuid(), "pub-action")),
            detail: String::from(
                "publication outcome_unknown existante : réconciliation requise avant nouvelle tentative",
            ),
        }),
        Some("published") => Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            message: String::from("candidat déjà publié (état terminal immutable)"),
        }),
        _ => Ok(rec),
    }
}

fn acquire_or_verify_integration_lease(
    store: &UnleashStore,
    command_id: CommandId,
    payload: &PublishIntegrationPayload,
    expected_key: &str,
) -> Result<(LeaseId, u64, bool), StoreError> {
    match (&payload.lease_id, payload.lease_epoch) {
        (Some(lid_str), Some(epoch)) => {
            let lid: LeaseId = lid_str.parse().map_err(|_| StoreError::StaleFence {
                message: String::from("lease_id invalide"),
            })?;
            store.read_snapshot(|conn, _| {
                verify_existing_lease_sql(conn, lid, epoch, expected_key)
            })?;
            Ok((lid, epoch, false))
        }
        (None, None) => {
            let rec = store.acquire_lease(AcquireLeaseRequest {
                resource_kind: String::from("git_ref"),
                resource_key: expected_key.to_owned(),
                owner_type: String::from("control_plane"),
                owner_id: format!("publish-integration:{command_id}"),
                ttl_ms: 60_000,
            })?;
            Ok((rec.lease_id, rec.fence.as_u64(), true))
        }
        _ => Err(StoreError::InvalidArgument {
            reason: None,
            message: String::from("lease_id et lease_epoch doivent être appairés"),
        }),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Insertion atomique de l'action broker dispatching pour PublishIntegration"
)]
fn record_dispatching_integration_action(
    store: &UnleashStore,
    candidate: &IntegrationCandidateRecord,
    actor_ref: &str,
    action_id: ActionId,
    lease_id: LeaseId,
    lease_epoch: u64,
    payload_hash: &str,
    scope_id: &str,
) -> Result<(), StoreError> {
    let actor_owned = actor_ref.to_owned();
    let payload_hash_owned = payload_hash.to_owned();
    let proj_str = candidate.project_id.to_string();
    let cand_str = candidate.candidate_id.to_string();
    let scope_owned = scope_id.to_owned();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        let (auth_gen, daemon_epoch): (String, i64) = tx.query_row(
            "SELECT authority_generation, daemon_epoch FROM daemon_state WHERE singleton = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM actions WHERE action_id = ?1)",
            [action_id.to_string()],
            |r| r.get(0),
        )?;
        if !exists {
            tx.execute(
                "INSERT INTO actions(
                    action_id, origin_kind, control_principal_id, run_id, step_id,
                    invocation_id, attempt_id, replay_worker_id, action_type, payload_hash,
                    authorization_ref, policy_revision, resource_lease_id, authority_generation,
                    daemon_epoch, fence, state, reconcile_strategy, provider_idempotency_key,
                    revision, created_at_ms, project_id, scope_key, subject_kind, subject_id,
                    updated_at_ms
                 ) VALUES(
                    ?1, 'control_plane', ?2, NULL, NULL,
                    NULL, NULL, NULL, 'PublishIntegration', ?3,
                    NULL, 0, ?4, ?5,
                    ?6, ?7, 'dispatching', 'local_compare_and_set', NULL,
                    1, ?8, ?9, ?10, 'integration_candidate', ?11,
                    ?8
                 )",
                params![
                    action_id.to_string(),
                    actor_owned,
                    payload_hash_owned,
                    lease_id.to_string(),
                    auth_gen,
                    daemon_epoch,
                    i64::try_from(lease_epoch).unwrap_or(0),
                    now.as_i64(),
                    proj_str,
                    scope_owned,
                    cand_str,
                ],
            )?;
        }
        Ok(())
    })
}

type PublishFinalizeOutcome =
    Result<(CommandReceipt, StreamId, u64, usize), (IpcError, Option<(StreamId, u64)>)>;

#[expect(
    clippy::too_many_arguments,
    reason = "Finalisation transactionnelle PublishIntegration après effet Git réel"
)]
fn finalize_integration_publish(
    store: &UnleashStore,
    cmd: &CommandEnvelope,
    actor_id: &ActorId,
    _actor_ref: &str,
    wire_digest: Sha256Digest,
    prepared: &PreparedIntegrationPublish,
    scope_id: &str,
    git_outcome: Result<(), IpcError>,
) -> PublishFinalizeOutcome {
    let observed_old = match &prepared.candidate.target.precondition {
        IntegrationTargetPrecondition::ObservedOid(oid) => Some(oid.clone()),
        IntegrationTargetPrecondition::RefAbsent => None,
    };
    let pub_id = format!("pub-{}", prepared.candidate.candidate_id);

    match git_outcome {
        Ok(()) => finalize_integration_success(
            store,
            cmd,
            actor_id,
            wire_digest,
            prepared,
            scope_id,
            &pub_id,
            observed_old,
        ),
        Err(err) => finalize_integration_failure(
            store,
            cmd,
            actor_id,
            prepared,
            scope_id,
            &pub_id,
            observed_old,
            err,
        ),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Engagement atomique du succès PublishIntegration + preuve observation Git"
)]
fn finalize_integration_success(
    store: &UnleashStore,
    cmd: &CommandEnvelope,
    actor_id: &ActorId,
    wire_digest: Sha256Digest,
    prepared: &PreparedIntegrationPublish,
    scope_id: &str,
    pub_id: &str,
    observed_old: Option<GitObjectId>,
) -> PublishFinalizeOutcome {
    let ev_id = derive_uuid(cmd.command_id.as_uuid(), "pub-obs-evidence");
    let obs_bytes = canonicalize_to_vec(&json!({
        "kind": "git_publish_observation",
        "candidate_id": prepared.candidate.candidate_id.to_string(),
        "target_ref": prepared.candidate.target.ref_name,
        "observed_old_oid": observed_old,
        "observed_new_oid": prepared.candidate.new_oid,
        "action_id": prepared.action_id,
    }))
    .map_err(|e| {
        (
            store_error_to_ipc_error(&StoreError::from(e), Some(cmd.command_id)),
            None,
        )
    })?;
    let obj_hash = stage_live_cas_object(
        store,
        &obs_bytes,
        "application/json",
        "evidence",
        &ev_id.to_string(),
        "object_hash",
    )
    .map_err(|e| (store_error_to_ipc_error(&e, Some(cmd.command_id)), None))?;

    let action_id = prepared.action_id;
    let proj_id = prepared.candidate.project_id;
    let git_snap_ref = format!("git-ref:{}", prepared.candidate.target.ref_name);
    store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            tx.execute(
                "UPDATE actions SET state = 'observed_success', revision = revision + 1, updated_at_ms = ?1 WHERE action_id = ?2",
                params![now.as_i64(), action_id.to_string()],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO evidence(
                    evidence_id, kind, action_id, run_id, snapshot_ref, object_hash,
                    producer_id, observed_at_ms, schema_version, supersedes_id, availability
                 ) VALUES(?1, 'observation', ?2, NULL, ?3, ?4, ?5, ?6, 1, NULL, 'available')",
                params![
                    ev_id.to_string(),
                    action_id.to_string(),
                    git_snap_ref,
                    obj_hash.as_prefixed_str(),
                    INVENTORY_OBSERVER_PRINCIPAL,
                    now.as_i64(),
                ],
            )?;
            Ok(())
        })
        .map_err(|e| (store_error_to_ipc_error(&e, Some(cmd.command_id)), None))?;

    let _pub_res = store
        .publish_integration(PublishIntegrationRequest {
            command: IntegrationCommandContext {
                actor_id: actor_id.clone(),
                command_id: cmd.command_id,
                request_id: cmd.request_id,
                authority_generation: cmd.authority_generation,
            },
            publication_id: pub_id.to_owned(),
            project_id: proj_id,
            candidate_id: prepared.candidate.candidate_id,
            expected_candidate_revision: prepared.candidate.revision,
            repo_id: prepared.candidate.repo_id.clone(),
            target_ref: prepared.candidate.target.ref_name.clone(),
            action_id,
            lease_id: prepared.lease_id,
            lease_epoch: prepared.lease_epoch,
            scope_id: scope_id.to_owned(),
            state: IntegrationPublicationState::Published,
            reconciliation_status: Some(GitReconciliationStatus::EffectObserved),
            observed_old_oid: observed_old,
            observed_new_oid: Some(prepared.candidate.new_oid.clone()),
            evidence_id: Some(EvidenceId::from_uuid(ev_id)),
            expected_revision: Revision::INITIAL,
        })
        .map_err(|e| (store_error_to_ipc_error(&e, Some(cmd.command_id)), None))?;

    if prepared.auto_acquired_lease {
        let _ = store.release_lease(prepared.lease_id);
    }
    let receipt = record_and_read_committed_receipt(store, actor_id, cmd, wire_digest)
        .map_err(|e| (store_error_to_ipc_error(&e, Some(cmd.command_id)), None))?;
    Ok((
        receipt.clone(),
        receipt.event_cursor.stream_id,
        receipt.event_cursor.sequence.as_u64(),
        1,
    ))
}

#[expect(
    clippy::too_many_arguments,
    reason = "Journalisation durable failure ou outcome_unknown sans libération de bail sur outcome_unknown"
)]
fn finalize_integration_failure(
    store: &UnleashStore,
    cmd: &CommandEnvelope,
    actor_id: &ActorId,
    prepared: &PreparedIntegrationPublish,
    scope_id: &str,
    pub_id: &str,
    observed_old: Option<GitObjectId>,
    err: IpcError,
) -> PublishFinalizeOutcome {
    let is_unknown = err.code == ErrorCode::OutcomeUnknown
        || err.reason_code == Some(ReasonCode::GitOutcomeUnknown);
    let target_action_state = if is_unknown {
        "outcome_unknown"
    } else {
        "observed_failure"
    };
    let target_pub_state = if is_unknown {
        IntegrationPublicationState::OutcomeUnknown
    } else {
        IntegrationPublicationState::Failed
    };
    let target_rec_status = if is_unknown {
        Some(GitReconciliationStatus::OutcomeUnknown)
    } else {
        Some(GitReconciliationStatus::TargetDiverged)
    };

    let action_id = prepared.action_id;
    let _ = store.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
        tx.execute(
            "UPDATE actions SET state = ?1, revision = revision + 1, updated_at_ms = ?2 WHERE action_id = ?3",
            params![target_action_state, now.as_i64(), action_id.to_string()],
        )?;
        Ok(())
    });

    // Journaliser sous un identifiant technique dérivé pour ne jamais enregistrer de reçu Completed.
    let sub_cmd_id = CommandId::from_uuid(derive_uuid(
        cmd.command_id.as_uuid(),
        if is_unknown {
            "pub-outcome-unknown"
        } else {
            "pub-failed"
        },
    ));
    let maybe_cursor = store
        .publish_integration(PublishIntegrationRequest {
            command: IntegrationCommandContext {
                actor_id: actor_id.clone(),
                command_id: sub_cmd_id,
                request_id: cmd.request_id,
                authority_generation: cmd.authority_generation,
            },
            publication_id: pub_id.to_owned(),
            project_id: prepared.candidate.project_id,
            candidate_id: prepared.candidate.candidate_id,
            expected_candidate_revision: prepared.candidate.revision,
            repo_id: prepared.candidate.repo_id.clone(),
            target_ref: prepared.candidate.target.ref_name.clone(),
            action_id,
            lease_id: prepared.lease_id,
            lease_epoch: prepared.lease_epoch,
            scope_id: scope_id.to_owned(),
            state: target_pub_state,
            reconciliation_status: target_rec_status,
            observed_old_oid: observed_old,
            observed_new_oid: None,
            evidence_id: None,
            expected_revision: Revision::INITIAL,
        })
        .ok()
        .and_then(|_| store.latest_event_cursor().ok())
        .map(|c| (c.stream_id, c.sequence.as_u64()));

    // Règle F010 : ne jamais libérer le bail sur outcome_unknown !
    if !is_unknown && prepared.auto_acquired_lease {
        let _ = store.release_lease(prepared.lease_id);
    }
    Err((err, maybe_cursor))
}

async fn apply_adoption_ref_cas(
    repo: &Path,
    target_ref: &str,
    old_oid: &GitObjectId,
    new_oid: &GitObjectId,
) -> Result<(), IpcError> {
    if !is_worktree_branch_ref(target_ref) {
        return Err(IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "La cible doit être une branche Git complète",
            RetryClass::Never,
        ));
    }
    let inventory = git_inspector::collect(repo, None)
        .await
        .map_err(|error| match error {
            git_inspector::InventoryError::GitUnavailable { .. }
            | git_inspector::InventoryError::VersionUnsupported => {
                IpcError::from_reason(ReasonCode::GitVersionUnsupported, error.to_string())
            }
            _ => internal_ipc_error(&error.to_string(), None),
        })?;
    if inventory.items.iter().any(|item| {
        item.branch_ref.as_deref() == Some(target_ref)
            || item
                .operation_branches
                .iter()
                .any(|operation| operation.branch_ref == target_ref)
    }) {
        return Err(IpcError::from_reason(
            ReasonCode::TargetCheckedOut,
            "La branche cible est checkout ou réservée par une opération Git",
        ));
    }
    if inventory.coverage.status != InventoryCoverageStatus::Complete {
        return Err(IpcError::new(
            ErrorCode::ResourceBusy,
            None,
            "L'inventaire incomplet ne permet pas de déclarer la branche libre",
            RetryClass::AfterRefresh,
        ));
    }
    let format = inventory.object_format;
    for oid in [old_oid, new_oid] {
        if oid.format != format || oid.is_null() || GitObjectId::parse(format, &oid.hex).is_err() {
            return Err(IpcError::new(
                ErrorCode::InvalidArgument,
                None,
                "OID complet non nul au format du dépôt requis",
                RetryClass::Never,
            ));
        }
        let object = run_git_cas_command(repo, &["cat-file", "-t", &oid.hex]).await?;
        if !object.status.success() || object.stdout.as_slice() != b"commit\n" {
            return Err(IpcError::new(
                ErrorCode::InvalidArgument,
                None,
                "Un OID d'adoption ne désigne pas un commit",
                RetryClass::Never,
            ));
        }
    }
    let before = read_direct_ref_oid(repo, target_ref, format).await?;
    let Ok(outcome) = run_git_cas_command(
        repo,
        &[
            "update-ref",
            "--no-deref",
            target_ref,
            &new_oid.hex,
            &old_oid.hex,
        ],
    )
    .await
    else {
        return Err(IpcError::from_reason(
            ReasonCode::GitOutcomeUnknown,
            "Issue du CAS Git à réconcilier",
        ));
    };
    if outcome.status.success() {
        return Ok(());
    }
    if outcome.status.code().is_some()
        && &before != old_oid
        && read_direct_ref_oid(repo, target_ref, format)
            .await
            .is_ok_and(|after| after == before)
    {
        return Err(IpcError::from_reason(
            ReasonCode::TargetMoved,
            "L'OID courant de la branche diffère de l'ancien OID attendu",
        ));
    }
    Err(IpcError::from_reason(
        ReasonCode::GitOutcomeUnknown,
        "Issue du CAS Git à réconcilier",
    ))
}

async fn read_direct_ref_oid(
    repo: &Path,
    target_ref: &str,
    format: GitObjectFormat,
) -> Result<GitObjectId, IpcError> {
    let symbolic = run_git_cas_command(
        repo,
        &["symbolic-ref", "--quiet", "--no-recurse", target_ref],
    )
    .await?;
    match symbolic.status.code() {
        Some(0) => {
            return Err(IpcError::from_reason(
                ReasonCode::SymbolicTargetUnsupported,
                "La branche cible doit être une référence directe",
            ));
        }
        Some(1) => {}
        _ => {
            return Err(internal_ipc_error(
                "Type de la branche cible illisible",
                None,
            ));
        }
    }
    let reference =
        run_git_cas_command(repo, &["show-ref", "--verify", "--hash", target_ref]).await?;
    if !reference.status.success() {
        return Err(IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "La branche cible doit exister et être lisible",
            RetryClass::Never,
        ));
    }
    std::str::from_utf8(&reference.stdout)
        .ok()
        .and_then(|line| line.strip_suffix('\n'))
        .and_then(|hex| GitObjectId::parse(format, hex).ok())
        .filter(|oid| !oid.is_null())
        .ok_or_else(|| internal_ipc_error("OID de la branche cible illisible", None))
}

async fn run_git_cas_command(repo: &Path, args: &[&str]) -> Result<std::process::Output, IpcError> {
    let path =
        std::env::var_os("PATH").ok_or_else(|| internal_ipc_error("PATH de Git absent", None))?;
    let mut cmd = Command::new("git");
    cmd.current_dir(repo)
        .env_clear()
        .env("PATH", path)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .args([
            "--no-replace-objects",
            "-c",
            "protocol.allow=never",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args);
    let Ok(Ok(output)) = timeout(Duration::from_secs(15), cmd.output()).await else {
        return Err(internal_ipc_error("Git n'a pas rendu de résultat", None));
    };
    Ok(output)
}

async fn apply_ref_creation_cas(
    repo: &Path,
    target_ref: &str,
    new_oid: &GitObjectId,
) -> Result<(), IpcError> {
    let mut cmd = Command::new("git");
    let Some(path) = std::env::var_os("PATH") else {
        return Err(IpcError::from_reason(
            ReasonCode::GitOutcomeUnknown,
            "PATH Git absent pour création de référence",
        ));
    };
    let zero_oid = match new_oid.format {
        GitObjectFormat::Sha1 => "0000000000000000000000000000000000000000",
        GitObjectFormat::Sha256 => {
            "0000000000000000000000000000000000000000000000000000000000000000"
        }
    };
    cmd.current_dir(repo)
        .env_clear()
        .env("PATH", path)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .args([
            "--no-replace-objects",
            "-c",
            "protocol.allow=never",
            "-c",
            "core.hooksPath=/dev/null",
            "update-ref",
            "--no-deref",
            target_ref,
            &new_oid.hex,
            zero_oid,
        ]);
    let Ok(Ok(output)) = timeout(Duration::from_secs(15), cmd.output()).await else {
        return Err(IpcError::from_reason(
            ReasonCode::GitOutcomeUnknown,
            "Issue inconnue lors de la création CAS de la référence Git",
        ));
    };
    if output.status.success() {
        Ok(())
    } else {
        Err(IpcError::from_reason(
            ReasonCode::TargetMoved,
            "La référence cible existe déjà ou ne satisfait pas la précondition CAS",
        ))
    }
}

fn verify_existing_lease_sql(
    conn: &Connection,
    lease_id: LeaseId,
    expected_epoch: u64,
    expected_key: &str,
) -> Result<(), StoreError> {
    let daemon_row: (String, i64) = conn.query_row(
        "SELECT authority_generation, daemon_epoch FROM daemon_state WHERE singleton = 1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let row: Option<(String, String, i64, i64, String)> = conn
        .query_row(
            "SELECT authority_generation, resource_key, daemon_epoch, fence, state
               FROM resource_leases
              WHERE lease_id = ?1",
            [lease_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((auth, key, epoch, fence, state)) = row else {
        return Err(StoreError::StaleFence {
            message: format!("bail '{lease_id}' introuvable"),
        });
    };
    if auth != daemon_row.0
        || epoch != daemon_row.1
        || key != expected_key
        || state != "held"
        || u64::try_from(fence).unwrap_or(0) != expected_epoch
    {
        return Err(StoreError::StaleFence {
            message: format!("bail '{lease_id}' périmé ou incompatible"),
        });
    }
    Ok(())
}

type IntegrationCandidateRow = (
    String,
    i64,
    i64,
    String,
    String,
    String,
    String,
    Option<String>,
    String,
    String,
);

type IntegrationPublicationRow = (
    String,
    String,
    i64,
    String,
    String,
    String,
    String,
    String,
    i64,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    i64,
    i64,
    i64,
);

fn read_integration_candidate_sql(
    conn: &Connection,
    candidate_id: IntegrationCandidateId,
) -> Result<IntegrationCandidateRecord, StoreError> {
    let row: Option<IntegrationCandidateRow> = conn
        .query_row(
            "SELECT project_id, project_revision, revision, repo_id, repository_root_path,
                    target_ref, git_profile_digest, old_oid_json, source_oid_json, new_oid_json
               FROM integration_candidates
              WHERE candidate_id = ?1",
            [candidate_id.to_string()],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                ))
            },
        )
        .optional()?;
    let Some((
        proj_str,
        proj_rev,
        rev,
        repo_id,
        repo_root,
        target_ref,
        profile_digest,
        old_json,
        source_json,
        new_json,
    )) = row
    else {
        return Err(StoreError::NotFound(format!("candidat {candidate_id}")));
    };
    let old_oid: Option<GitObjectId> = old_json.as_deref().map(serde_json::from_str).transpose()?;
    let source_oid: GitObjectId = serde_json::from_str(&source_json)?;
    let new_oid: GitObjectId = serde_json::from_str(&new_json)?;
    Ok(IntegrationCandidateRecord {
        candidate_id,
        revision: Revision::new(u64::try_from(rev).unwrap_or(0)),
        project_id: proj_str.parse()?,
        project_revision: Revision::new(u64::try_from(proj_rev).unwrap_or(0)),
        repo_id,
        repository_root_path: repo_root,
        target: DirectIntegrationTarget {
            ref_name: target_ref,
            precondition: match old_oid {
                Some(oid) => IntegrationTargetPrecondition::ObservedOid(oid),
                None => IntegrationTargetPrecondition::RefAbsent,
            },
            git_profile_digest: profile_digest.parse()?,
        },
        source_oid,
        new_oid,
    })
}

fn read_get_integration_conn(
    conn: &Connection,
    input: &GetIntegrationQuery,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<GetIntegrationResponse, StoreError> {
    let cand_id_str: String = if let Some(ref pub_id) = input.integration_id {
        let found: Option<String> = conn
            .query_row(
                "SELECT candidate_id FROM integration_publications WHERE publication_id = ?1",
                [pub_id],
                |r| r.get(0),
            )
            .optional()?;
        found.unwrap_or_else(|| pub_id.trim_start_matches("cand-").to_owned())
    } else if let Some(ref cid) = input.candidate_id {
        cid.clone()
    } else {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: String::from("integration_id ou candidate_id requis"),
        });
    };

    let cand_uuid = Uuid::parse_str(cand_id_str.trim())
        .map_err(|_| StoreError::NotFound(format!("intégration '{cand_id_str}'")))?;
    let cand = read_integration_candidate_sql(conn, IntegrationCandidateId::from_uuid(cand_uuid))?;
    if let Some(ref expected_repo) = input.repo_id
        && expected_repo != &cand.repo_id
    {
        return Err(StoreError::NotFound(format!("intégration '{cand_id_str}'")));
    }
    enforce_optional_project_scope(Some(cand.project_id), explicit_project, allowed)?;

    let publications = read_integration_publications_sql(conn, cand.candidate_id)?;
    let latest = publications.first();
    let old_oid = match &cand.target.precondition {
        IntegrationTargetPrecondition::ObservedOid(oid) => Some(oid.clone()),
        IntegrationTargetPrecondition::RefAbsent => None,
    };
    let state_label = match latest.map(|p| p.state) {
        Some(WirePubState::Published) => String::from("published"),
        Some(WirePubState::OutcomeUnknown) => String::from("outcome_unknown"),
        Some(WirePubState::Reconciled) => String::from("reconciled"),
        Some(WirePubState::Failed) => String::from("failed"),
        Some(WirePubState::Intended) => String::from("intended"),
        Some(WirePubState::InFlight) => String::from("in_flight"),
        _ => String::from("prepared"),
    };
    Ok(GetIntegrationResponse {
        integration_id: latest.map_or_else(
            || cand.candidate_id.to_string(),
            |p| p.publication_id.clone(),
        ),
        candidate_id: cand.candidate_id.to_string(),
        project_id: cand.project_id,
        repo_id: cand.repo_id,
        target_ref: cand.target.ref_name,
        state: state_label,
        reconciliation_status: latest.and_then(|p| p.reconciliation_status),
        source_oid: Some(cand.source_oid),
        old_oid,
        new_oid: latest
            .and_then(|p| p.observed_new_oid.clone())
            .or(Some(cand.new_oid)),
        evidence_id: latest.and_then(|p| p.evidence_id.clone()),
        revision: latest.map_or_else(|| cand.revision.as_u64(), |p| p.revision),
        publications,
    })
}

fn read_integration_publications_sql(
    conn: &Connection,
    candidate_id: IntegrationCandidateId,
) -> Result<Vec<IntegrationPublicationProjection>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT publication_id, candidate_id, candidate_revision, project_id, repo_id,
                target_ref, action_id, lease_id, lease_epoch, scope_id, state,
                reconciliation_status, observed_old_oid_json, observed_new_oid_json,
                evidence_id, revision, created_at_ms, updated_at_ms
           FROM integration_publications
          WHERE candidate_id = ?1
          ORDER BY created_at_ms DESC, publication_id DESC",
    )?;
    let rows = stmt.query_map(
        [candidate_id.to_string()],
        |r| -> rusqlite::Result<IntegrationPublicationRow> {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
                r.get(10)?,
                r.get(11)?,
                r.get(12)?,
                r.get(13)?,
                r.get(14)?,
                r.get(15)?,
                r.get(16)?,
                r.get(17)?,
            ))
        },
    )?;
    let mut publications = Vec::new();
    for row in rows {
        let (
            pub_id,
            cid,
            cand_rev,
            pid_str,
            repo_id,
            target_ref,
            action_id,
            lease_id,
            lease_epoch,
            scope_id,
            state_str,
            rec_str,
            old_json,
            new_json,
            ev_id,
            rev,
            created_ms,
            updated_ms,
        ) = row?;
        publications.push(IntegrationPublicationProjection {
            publication_id: pub_id,
            candidate_id: cid,
            candidate_revision: u64::try_from(cand_rev).unwrap_or(0),
            project_id: pid_str.parse()?,
            repo_id,
            target_ref,
            action_id,
            lease_id,
            lease_epoch: u64::try_from(lease_epoch).unwrap_or(0),
            scope_id,
            state: parse_wire_pub_state(&state_str)?,
            reconciliation_status: rec_str
                .as_deref()
                .map(parse_wire_reconcile_status)
                .transpose()?,
            observed_old_oid: old_json.as_deref().map(serde_json::from_str).transpose()?,
            observed_new_oid: new_json.as_deref().map(serde_json::from_str).transpose()?,
            evidence_id: ev_id,
            revision: u64::try_from(rev).unwrap_or(0),
            created_at_ms: created_ms,
            updated_at_ms: updated_ms,
        });
    }
    Ok(publications)
}

fn parse_wire_pub_state(raw: &str) -> Result<WirePubState, StoreError> {
    match raw {
        "intended" => Ok(WirePubState::Intended),
        "in_flight" => Ok(WirePubState::InFlight),
        "published" => Ok(WirePubState::Published),
        "failed" => Ok(WirePubState::Failed),
        "outcome_unknown" => Ok(WirePubState::OutcomeUnknown),
        "reconciled" => Ok(WirePubState::Reconciled),
        other => Err(StoreError::StorageCorrupt(format!(
            "integration_publications.state inconnu : {other}"
        ))),
    }
}

fn parse_wire_reconcile_status(raw: &str) -> Result<WireReconcileStatus, StoreError> {
    match raw {
        "effect_observed" => Ok(WireReconcileStatus::EffectObserved),
        "desired_state_present" => Ok(WireReconcileStatus::DesiredStatePresent),
        "candidate_included" => Ok(WireReconcileStatus::CandidateIncluded),
        "target_diverged" => Ok(WireReconcileStatus::TargetDiverged),
        "observation_unavailable" => Ok(WireReconcileStatus::ObservationUnavailable),
        "outcome_unknown" => Ok(WireReconcileStatus::OutcomeUnknown),
        other => Err(StoreError::StorageCorrupt(format!(
            "integration_publications.reconciliation_status inconnu : {other}"
        ))),
    }
}

// ============================================================================
// Helpers Rapports / Exports / Scope / Pagination / Receipts directs
// ============================================================================

fn resolve_and_enforce_report_subject_scope_conn(
    conn: &Connection,
    subject_kind: &str,
    subject_id: &str,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Option<ProjectId>, StoreError> {
    let resolved = match subject_kind {
        "project" => Some(subject_id.parse::<ProjectId>()?),
        "mission" => conn
            .query_row(
                "SELECT project_id FROM missions WHERE mission_id = ?1",
                [subject_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .and_then(|s| s.parse().ok()),
        "run" | "automation" => conn
            .query_row(
                "SELECT m.project_id
                   FROM workflow_runs r
                   JOIN missions m ON m.mission_id = r.mission_id
                  WHERE r.run_id = ?1",
                [subject_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .and_then(|s| s.parse().ok()),
        "goal" => conn
            .query_row(
                "SELECT project_id FROM goals WHERE goal_id = ?1",
                [subject_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .and_then(|s| s.parse().ok()),
        _ => None,
    }
    .or(explicit_project);

    enforce_optional_project_scope(resolved, explicit_project, allowed)?;
    Ok(resolved)
}

fn enforce_report_record_scope(
    report_project: Option<ProjectId>,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(), StoreError> {
    enforce_optional_project_scope(report_project, explicit_project, allowed)
}

fn resolve_export_bundle_target_conn(
    conn: &Connection,
    target_ref: &TypedRef,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<ExportBundleTarget, StoreError> {
    match target_ref.kind.as_str() {
        "workflow" | "workflow_version" => {
            let proj: Option<Option<String>> = conn
                .query_row(
                    "SELECT publication_project_id FROM workflow_versions WHERE workflow_version_id = ?1",
                    [&target_ref.id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(p_opt) = proj else {
                return Err(StoreError::NotFound(format!(
                    "workflow_version '{}'",
                    target_ref.id
                )));
            };
            let pid = p_opt.as_deref().and_then(|s| s.parse::<ProjectId>().ok());
            enforce_optional_project_scope(pid, explicit_project, allowed)?;
            Ok(ExportBundleTarget::WorkflowVersion(target_ref.id.clone()))
        }
        "role" | "skill" | "role_version" | "skill_version" | "registry_version" => {
            let kind = match target_ref.kind.as_str() {
                "role" | "role_version" => Some(StudioEntryKind::Role),
                "skill" | "skill_version" => Some(StudioEntryKind::Skill),
                _ => None,
            };
            let rec = resolve_version_by_ref_conn(conn, kind, &target_ref.id)?;
            enforce_registry_read_scope(
                rec.scope_kind,
                &rec.scope_owner_key,
                explicit_project,
                allowed,
            )?;
            Ok(ExportBundleTarget::RegistryVersion(rec.registry_version_id))
        }
        _ => Err(StoreError::InvalidArgument {
            reason: None,
            message: format!("nature de bundle '{}' non supportée", target_ref.kind),
        }),
    }
}

fn map_report_record_to_wire(
    rec: &ReportSnapshotRecord,
    content_value: Option<&Value>,
    missing_sources: &[unleash_store::reports::MissingSourceEntry],
    content_available: bool,
) -> ReportSnapshotProjection {
    let missing = missing_sources
        .iter()
        .map(|m| format!("{}:{} ({})", m.kind, m.reference, m.reason))
        .collect::<Vec<_>>();
    let sections = content_value
        .and_then(|v| v.get("sections").cloned())
        .unwrap_or_else(|| json!({ "requested": rec.sections }));
    let rows = sections
        .get("deliverables")
        .and_then(|d| d.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let key = item.get("action_id").and_then(Value::as_str)?;
                    let verdict = item
                        .get("state")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown");
                    Some(ReportRowProjection {
                        key: key.to_owned(),
                        verdict: verdict.to_owned(),
                        evidence_ref: None,
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    ReportSnapshotProjection {
        report_id: rec.report_id.to_string(),
        project_id: rec.project_id,
        subject_kind: rec.subject_kind.clone(),
        subject_id: rec.subject_id.clone(),
        scope: rec.subject_kind.clone(),
        title: format!("{} {}", rec.subject_kind, rec.subject_id),
        status: if content_available && missing.is_empty() {
            String::from("complete")
        } else {
            String::from("partial")
        },
        schema_version: rec.schema_version,
        boundary: rec.boundary.clone(),
        as_of_stream_id: rec.as_of_stream_id,
        as_of_sequence: rec.as_of_sequence,
        access_policy_revision: rec.access_policy_revision.as_u64(),
        format: store_to_wire_report_format(rec.format),
        sections,
        rows,
        missing_sources: missing,
        content_hash: rec.content_hash,
        created_by_principal_id: rec.created_by_principal_id.clone(),
        command_receipt_id: rec.command_receipt_id,
        revision: 1,
        created_at_ms: rec.created_at_ms.as_i64(),
    }
}

fn wire_to_store_report_format(fmt: WireReportFormat) -> Result<StoreReportFormat, StoreError> {
    match fmt {
        WireReportFormat::Json => Ok(StoreReportFormat::Json),
        WireReportFormat::Markdown => Ok(StoreReportFormat::Markdown),
        WireReportFormat::Html => Ok(StoreReportFormat::Html),
        _ => Err(StoreError::InvalidArgument {
            reason: None,
            message: String::from("format de rapport inconnu"),
        }),
    }
}

const fn store_to_wire_report_format(fmt: StoreReportFormat) -> WireReportFormat {
    match fmt {
        StoreReportFormat::Json => WireReportFormat::Json,
        StoreReportFormat::Markdown => WireReportFormat::Markdown,
        StoreReportFormat::Html => WireReportFormat::Html,
    }
}

fn enforce_evidence_project_scope_sql(
    conn: &Connection,
    evidence_id: EvidenceId,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(), StoreError> {
    if explicit_project.is_none() && allowed.is_none() {
        return Ok(());
    }
    let row: Option<(Option<String>, Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT COALESCE(wm.project_id, a.project_id, awm.project_id), e.run_id, e.action_id
               FROM evidence e
               LEFT JOIN workflow_runs wr ON wr.run_id = e.run_id
               LEFT JOIN missions wm ON wm.mission_id = wr.mission_id
               LEFT JOIN actions a ON a.action_id = e.action_id
               LEFT JOIN workflow_runs awr ON awr.run_id = a.run_id
               LEFT JOIN missions awm ON awm.mission_id = awr.mission_id
              WHERE e.evidence_id = ?1",
            [evidence_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((proj_opt, _, _)) = row else {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceMissing),
            message: format!("preuve '{evidence_id}' introuvable"),
        });
    };
    let resolved = proj_opt
        .as_deref()
        .and_then(|s| s.parse::<ProjectId>().ok());
    enforce_optional_project_scope(resolved, explicit_project, allowed)
}

fn enforce_run_project_scope_sql(
    conn: &Connection,
    run_id: RunId,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<ProjectId, StoreError> {
    if let Some(ep) = explicit_project
        && allowed.is_some_and(|set| !set.contains(&ep))
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }
    let proj_raw: Option<String> = conn
        .query_row(
            "SELECT m.project_id
               FROM workflow_runs r
               JOIN missions m ON m.mission_id = r.mission_id
              WHERE r.run_id = ?1",
            [run_id.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    let proj_str = proj_raw.ok_or_else(|| StoreError::NotFound(format!("run '{run_id}'")))?;
    let pid: ProjectId = proj_str.parse()?;
    if explicit_project.is_some_and(|ep| ep != pid) {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Le run n'appartient pas au projet de l'enveloppe"),
        });
    }
    if allowed.is_some_and(|set| !set.contains(&pid)) {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Run hors du périmètre projet autorisé"),
        });
    }
    Ok(pid)
}

fn enforce_optional_project_scope(
    target_project: Option<ProjectId>,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(), StoreError> {
    if let Some(ep) = explicit_project
        && allowed.is_some_and(|set| !set.contains(&ep))
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }
    match (target_project, explicit_project, allowed) {
        (Some(tp), Some(ep), _) if tp != ep => Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Ressource hors du projet de l'enveloppe"),
        }),
        (Some(tp), _, Some(set)) if !set.contains(&tp) => Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Ressource hors du périmètre projet autorisé"),
        }),
        (None, Some(_), _) | (None, _, Some(_)) => Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Ressource globale hors périmètre projet restreint"),
        }),
        _ => Ok(()),
    }
}

fn map_knowledge_entity_kinds(
    kinds: Option<&[String]>,
) -> Result<Vec<KnowledgeEntityKind>, IpcError> {
    let Some(list) = kinds else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for raw in list {
        match raw.as_str() {
            "snapshot" | "source_snapshot" => out.push(KnowledgeEntityKind::SourceSnapshot),
            "workspace" | "artifact" => out.push(KnowledgeEntityKind::Workspace),
            "document" | "discovery_receipt" => out.push(KnowledgeEntityKind::DiscoveryReceipt),
            "symbol" | "relation" | "registry_entry" => {
                out.push(KnowledgeEntityKind::RegistryEntry);
            }
            _ => return Err(invalid_projection()),
        }
    }
    Ok(out)
}

fn parse_source_snapshot_kind(raw: &str) -> Result<SourceSnapshotKind, StoreError> {
    match raw {
        "git_snapshot" => Ok(SourceSnapshotKind::GitSnapshot),
        "resource_snapshot" => Ok(SourceSnapshotKind::ResourceSnapshot),
        "file_snapshot" => Ok(SourceSnapshotKind::FileSnapshot),
        "registry_version" => Ok(SourceSnapshotKind::RegistryVersion),
        other => Err(StoreError::StorageCorrupt(format!(
            "source_kind inconnu : {other}"
        ))),
    }
}

fn parse_source_consistency(raw: &str) -> Result<SourceSnapshotConsistency, StoreError> {
    match raw {
        "git_tree_coherent" => Ok(SourceSnapshotConsistency::GitTreeCoherent),
        "atomic_fs_coherent" => Ok(SourceSnapshotConsistency::AtomicFsCoherent),
        "immutable_version_coherent" => Ok(SourceSnapshotConsistency::ImmutableVersionCoherent),
        "unverified" => Ok(SourceSnapshotConsistency::Unverified),
        "inconsistent" => Ok(SourceSnapshotConsistency::Inconsistent),
        other => Err(StoreError::StorageCorrupt(format!(
            "consistency inconnu : {other}"
        ))),
    }
}

fn ensure_query_project_scope(
    session: &AuthenticatedSession,
    project_id: Option<ProjectId>,
) -> Result<(), IpcError> {
    if let Some(pid) = project_id
        && session
            .allowed_projects
            .as_ref()
            .is_some_and(|allowed| !allowed.contains(&pid))
    {
        return Err(access_denied_projection());
    }
    Ok(())
}

fn parse_pagination(
    page_size: Option<u32>,
    opaque_cursor: Option<&str>,
) -> Result<(usize, usize), IpcError> {
    let limit_u32 = page_size.unwrap_or(DEFAULT_PAGE_SIZE);
    if limit_u32 == 0 || limit_u32 > MAX_PAGE_SIZE {
        return Err(invalid_projection());
    }
    let offset = match opaque_cursor {
        None => 0_usize,
        Some(raw) => raw
            .strip_prefix("off:")
            .and_then(|num| num.parse::<usize>().ok())
            .ok_or_else(invalid_projection)?,
    };
    let limit = usize::try_from(limit_u32).unwrap_or(DEFAULT_PAGE_SIZE as usize);
    Ok((limit, offset))
}

fn paginate_slice<T>(mut items: Vec<T>, limit: usize, offset: usize) -> (Vec<T>, Option<String>) {
    let total = items.len();
    if offset >= total {
        return (Vec::new(), None);
    }
    let remaining = items.split_off(offset);
    let has_more = remaining.len() > limit;
    let page = remaining.into_iter().take(limit).collect();
    let next_cursor = has_more.then(|| format!("off:{}", offset.saturating_add(limit)));
    (page, next_cursor)
}

fn knowledge_ctx(actor_id: &ActorId, cmd: &CommandEnvelope) -> KnowledgeCommandContext {
    KnowledgeCommandContext {
        actor_id: actor_id.clone(),
        command_id: cmd.command_id,
        request_id: cmd.request_id,
        authority_generation: cmd.authority_generation,
    }
}

fn stage_live_cas_object(
    store: &UnleashStore,
    bytes: &[u8],
    media_type: &str,
    owner_kind: &str,
    owner_id: &str,
    source_field: &str,
) -> Result<Sha256Digest, StoreError> {
    let digest = Sha256Digest::from_bytes(bytes);
    let byte_length = u64::try_from(bytes.len()).map_err(|_| StoreError::InvalidArgument {
        reason: None,
        message: String::from("taille d'objet CAS hors bornes"),
    })?;
    let handle = store.prepare_object(PrepareObjectRequest {
        object_hash: digest,
        byte_length,
        media_type: media_type.to_owned(),
        owner_kind: owner_kind.to_owned(),
        owner_id: owner_id.to_owned(),
    })?;
    if !handle.already_live && handle.is_physical_writer {
        store.write_prepared_object_bytes(&handle, bytes)?;
    }
    store.publish_object_reference(PublishObjectReferenceRequest {
        pin_id: handle.pin_id,
        object_hash: digest,
        object_generation: handle.object_generation,
        owner_kind: owner_kind.to_owned(),
        owner_id: owner_id.to_owned(),
        source_field: source_field.to_owned(),
    })?;
    Ok(digest)
}

fn read_monotonic_event_now_conn(conn: &Connection) -> Result<TimestampMs, StoreError> {
    let max_ts: i64 = conn.query_row(
        "SELECT COALESCE(MAX(recorded_at_ms), 0) FROM events",
        [],
        |r| r.get(0),
    )?;
    Ok(TimestampMs::new(Utc::now().timestamp_millis().max(max_ts)))
}

fn ensure_active_user_principal_conn(
    store: &UnleashStore,
    session: &AuthenticatedSession,
) -> Result<(), StoreError> {
    if session.client_kind == ClientKind::Worker {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: String::from("Opération non autorisée pour un worker"),
        });
    }
    let actor_ref = session.actor_ref.clone();
    let actor_id_str = session.actor_id.as_str().to_owned();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        let existing: Option<String> = tx
            .query_row(
                "SELECT state FROM principals WHERE principal_id = ?1",
                [&actor_ref],
                |r| r.get(0),
            )
            .optional()?;
        match existing.as_deref() {
            Some("active") => Ok(()),
            Some(_) => Err(StoreError::CapabilityDenied {
                reason: ReasonCode::OperationNotAuthorized,
                message: format!("principal '{actor_ref}' inactif ou révoqué"),
            }),
            None => {
                tx.execute(
                    "INSERT INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
                     VALUES(?1, 'user', ?2, 'active', ?3)",
                    params![actor_ref, actor_id_str, now.as_i64()],
                )?;
                Ok(())
            }
        }
    })
}

fn invalid_cmd(command_id: CommandId, message: &str) -> IpcError {
    IpcError::new(ErrorCode::InvalidArgument, None, message, RetryClass::Never)
        .with_command_id(command_id)
}

fn compute_wire_digest(cmd: &CommandEnvelope) -> Result<Sha256Digest, IpcError> {
    canonical_sha256(&json!({
        "command_type": cmd.command_type,
        "project_id": cmd.project_id,
        "aggregate_id": cmd.aggregate_id,
        "expected_revision": cmd.expected_revision,
        "payload": cmd.payload,
    }))
    .map_err(|e| store_error_to_ipc_error(&StoreError::from(e), Some(cmd.command_id)))
}

fn derive_uuid(base: Uuid, tag: &str) -> Uuid {
    let mut input = Vec::with_capacity(16 + 1 + tag.len());
    input.extend_from_slice(base.as_bytes());
    input.push(b':');
    input.extend_from_slice(tag.as_bytes());
    let digest = Sha256Digest::from_bytes(&input);
    let mut raw = [0_u8; 16];
    for (dst, src) in raw.iter_mut().zip(digest.as_raw_bytes().iter()) {
        *dst = *src;
    }
    raw[6] = (raw[6] & 0x0f) | 0x50;
    raw[8] = (raw[8] & 0x3f) | 0x80;
    Uuid::from_bytes(raw)
}

fn read_snapshot_projection<T>(
    store: &UnleashStore,
    read: impl FnOnce(&Connection) -> Result<T, StoreError>,
) -> Result<unleash_store::SnapshotProjection<T>, StoreError> {
    store.read_snapshot(|conn, _| {
        let (stream_str, high): (String, i64) = conn.query_row(
            "SELECT d.stream_id, COALESCE((SELECT MAX(sequence) FROM events WHERE stream_id = d.stream_id), 0)
               FROM daemon_state d
              WHERE d.singleton = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let stream_id: StreamId = stream_str.parse()?;
        let seq = Sequence::new(u64::try_from(high).unwrap_or(0));
        let value = read(conn)?;
        Ok(unleash_store::SnapshotProjection {
            value,
            cursor: EventCursor::new(stream_id, seq),
        })
    })
}

const WIRE_REPLAY_OWNER_KIND: &str = "ipc_wire_replay";
const WIRE_REPLAY_SOURCE_FIELD: &str = "wire_digest";

fn wire_replay_owner_id(actor_id: &ActorId, command_id: CommandId) -> String {
    format!("{}:{}", actor_id.as_str(), command_id)
}

fn wire_replay_object_bytes(
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    wire_digest: Sha256Digest,
) -> Result<Vec<u8>, StoreError> {
    Ok(canonicalize_to_vec(&json!({
        "actor_id": actor_id.as_str(),
        "command_id": cmd.command_id,
        "authority_generation": cmd.authority_generation.to_string(),
        "command_type": cmd.command_type,
        "wire_digest": wire_digest.as_prefixed_str(),
    }))?)
}

fn record_ipc_wire_digest(
    store: &UnleashStore,
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    wire_digest: Sha256Digest,
) -> Result<(), StoreError> {
    let bytes = wire_replay_object_bytes(actor_id, cmd, wire_digest)?;
    let owner_id = wire_replay_owner_id(actor_id, cmd.command_id);
    let _ = stage_live_cas_object(
        store,
        &bytes,
        "application/json",
        WIRE_REPLAY_OWNER_KIND,
        &owner_id,
        WIRE_REPLAY_SOURCE_FIELD,
    )?;
    Ok(())
}

fn record_and_read_committed_receipt(
    store: &UnleashStore,
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    wire_digest: Sha256Digest,
) -> Result<CommandReceipt, StoreError> {
    record_ipc_wire_digest(store, actor_id, cmd, wire_digest)?;
    store.read_snapshot(|conn, _| {
        let raw_json: String = conn.query_row(
            "SELECT response_json FROM command_receipts WHERE actor_id = ?1 AND command_id = ?2",
            params![actor_id.as_str(), cmd.command_id.to_string()],
            |r| r.get(0),
        )?;
        Ok(serde_json::from_str(&raw_json)?)
    })
}

fn check_ipc_wire_replay(
    store: &UnleashStore,
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    wire_digest: Sha256Digest,
) -> Result<Option<CommandReceipt>, StoreError> {
    let expected_bytes = wire_replay_object_bytes(actor_id, cmd, wire_digest)?;
    let expected_obj_hash = Sha256Digest::from_bytes(&expected_bytes).as_prefixed_str();
    let owner_id = wire_replay_owner_id(actor_id, cmd.command_id);
    store.read_snapshot(|conn, _| {
        let daemon_auth: String = conn.query_row(
            "SELECT authority_generation FROM daemon_state WHERE singleton = 1",
            [],
            |r| r.get(0),
        )?;
        let expected_gen: unleash_domain::AuthorityGeneration = daemon_auth.parse()?;
        if cmd.authority_generation != expected_gen {
            return Err(StoreError::StaleAuthorityGeneration {
                expected: expected_gen,
                actual: cmd.authority_generation,
                command_id: Some(cmd.command_id),
            });
        }
        let existing: Option<(String, String, String, String, Option<String>, String)> = conn
            .query_row(
                "SELECT receipt_id, command_type, command_digest, response_state, response_json, authority_generation
                   FROM command_receipts
                  WHERE actor_id = ?1 AND command_id = ?2",
                params![actor_id.as_str(), cmd.command_id.to_string()],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .optional()?;
        let Some((receipt_id, existing_type, existing_digest, response_state, response_json, auth_gen)) =
            existing
        else {
            return Ok(None);
        };
        if auth_gen != daemon_auth {
            return Err(StoreError::IdempotencyConflict {
                command_id: cmd.command_id,
            });
        }
        let stored_wire_hash: Option<String> = conn
            .query_row(
                "SELECT object_hash
                   FROM object_references
                  WHERE owner_kind = ?1
                    AND owner_id = ?2
                    AND source_field = ?3
                    AND state = 'live'
                  ORDER BY reference_id ASC
                  LIMIT 1",
                params![WIRE_REPLAY_OWNER_KIND, owner_id, WIRE_REPLAY_SOURCE_FIELD],
                |r| r.get(0),
            )
            .optional()?;
        let matches = match stored_wire_hash {
            Some(hash) => hash == expected_obj_hash,
            None => {
                existing_type == cmd.command_type
                    && existing_digest == wire_digest.as_prefixed_str()
            }
        };
        if !matches {
            return Err(StoreError::IdempotencyConflict {
                command_id: cmd.command_id,
            });
        }
        if response_state == "tombstone" {
            return Err(StoreError::IdempotencyWindowExpired {
                command_id: cmd.command_id,
                receipt_id: receipt_id.parse()?,
            });
        }
        let raw = response_json.ok_or_else(|| {
            StoreError::InvariantViolation(String::from("reçu sans response_json"))
        })?;
        let receipt: CommandReceipt = serde_json::from_str(&raw)?;
        Ok(Some(receipt))
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "Écriture atomique d'événement sur command_receipts différés (BindRole, RecordClaim, RecordObservation, RecordJudgment)"
)]
fn insert_simple_command_event_tx(
    tx: &Transaction<'_>,
    now: TimestampMs,
    event_id: Uuid,
    actor_ref: &str,
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    receipt_id: ReceiptId,
    aggregate_type: &str,
    aggregate_id: &str,
    aggregate_revision: Revision,
    event_type: &str,
    project_id: Option<ProjectId>,
    payload: &Value,
) -> Result<i64, StoreError> {
    let stream_id: String = tx.query_row(
        "SELECT stream_id FROM daemon_state WHERE singleton = 1",
        [],
        |r| r.get(0),
    )?;
    let payload_json = serde_json::to_string(payload)?;
    let payload_hash = canonical_sha256(payload)?.as_prefixed_str();
    let receipt_str = receipt_id.to_string();
    let agg_rev = i64::try_from(aggregate_revision.as_u64()).unwrap_or(1);
    tx.execute(
        "INSERT INTO events(
            event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision, event_ordinal,
            event_type, schema_version, project_id, actor_ref, actor_id, occurred_at_ms,
            recorded_at_ms, payload_json, payload_state, payload_hash, sensitivity,
            command_actor_id, command_id, causation_kind, causation_id, causation_receipt_id,
            correlation_id
         ) VALUES(
            ?1, ?2, ?3, ?4, ?5, 0,
            ?6, 1, ?7, ?8, ?9, ?10,
            ?10, ?11, 'full', ?12, 'project',
            ?9, ?13, 'command', ?14, ?14, ?15
         )",
        params![
            event_id.to_string(),
            stream_id,
            aggregate_type,
            aggregate_id,
            agg_rev,
            event_type,
            project_id.map(|p| p.to_string()),
            actor_ref,
            actor_id.as_str(),
            now.as_i64(),
            payload_json,
            payload_hash,
            cmd.command_id.to_string(),
            receipt_str,
            cmd.request_id.to_string(),
        ],
    )?;
    Ok(tx.last_insert_rowid())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Écriture atomique d'un reçu CommandReceipt complet pour une commande directe"
)]
fn insert_direct_command_receipt_tx(
    tx: &Transaction<'_>,
    now: TimestampMs,
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    receipt_id: ReceiptId,
    wire_digest: Sha256Digest,
    aggregate_uuid: Uuid,
    new_revision: Revision,
    state: ReceiptState,
    first_seq: i64,
    last_seq: i64,
    result_ref: Option<String>,
) -> Result<CommandReceipt, StoreError> {
    let (stream_str, auth_gen): (String, String) = tx.query_row(
        "SELECT stream_id, authority_generation FROM daemon_state WHERE singleton = 1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let stream_id: StreamId = stream_str.parse()?;
    let last_u64 = u64::try_from(last_seq).unwrap_or(0);
    let receipt = CommandReceipt {
        receipt_id,
        command_id: cmd.command_id,
        accepted_at: DateTime::<Utc>::from_timestamp_millis(now.as_i64())
            .unwrap_or(DateTime::UNIX_EPOCH),
        aggregate_id: aggregate_uuid,
        new_revision,
        operation_id: None,
        state,
        event_cursor: EventCursor::new(stream_id, Sequence::new(last_u64)),
        result_ref,
    };
    let response_json = serde_json::to_string(&receipt)?;
    let retained_until_ms = now
        .as_i64()
        .saturating_add(90_i64.saturating_mul(86_400_000));
    let state_str = match state {
        ReceiptState::Accepted => "accepted",
        ReceiptState::Blocked => "blocked",
        ReceiptState::Rejected => "rejected",
        _ => "completed",
    };
    tx.execute(
        "INSERT INTO command_receipts(
            actor_id, command_id, authority_generation, receipt_id, request_id, command_type,
            command_digest, aggregate_id, state, response_state, response_json,
            response_retained_until_ms, first_event_seq, last_event_seq, committed_at_ms
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'full', ?10, ?11, ?12, ?13, ?14)",
        params![
            actor_id.as_str(),
            cmd.command_id.to_string(),
            auth_gen,
            receipt_id.to_string(),
            cmd.request_id.to_string(),
            cmd.command_type,
            wire_digest.as_prefixed_str(),
            aggregate_uuid.to_string(),
            state_str,
            response_json,
            retained_until_ms,
            first_seq,
            last_seq,
            now.as_i64(),
        ],
    )?;
    Ok(receipt)
}

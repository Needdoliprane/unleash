// SPDX-License-Identifier: Apache-2.0
//! Handlers IPC pour les rôles, skills, évaluations, bindings, canal worker
//! (`RecordClaim`/`RecordObservation`/`RecordJudgment`), découverte/connaissance,
//! rapports/exports et publication d'intégration (6 existants + 39 ops Wave 3B-D).

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt::Write as _;
use std::path::{Component, Path};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::time::timeout;
use unleash_domain::{
    ActionId, ActorId, AuthorityGeneration, CommandId, DiscoveryReceiptId, DraftId, EvidenceId,
    LeaseId, ProjectId, ReceiptId, RegistryVersionId, Revision, RunId, Sequence, Sha256Digest,
    StreamId, TimestampMs,
};
use unleash_harness::contract::{
    ClaimProposition, ClaimTruthDisposition, ClaimTruthEvaluation, ClosedPredicateId, ExactRef,
    ExecutionMatchDisposition, ExecutionMatchEvaluation, ExecutionMatchReason,
    ExpectedTestExecution, ObservationMetadata, OnUnknown, PredicateRef, RuleParameters,
    RuleSeverity, SealedCursor, SealedExecutionBinding, TestExecutionObservation,
    ValidatedContractDefinition, ValidatedContractRule, ValidatorCatalogVersion, ValidatorKind,
    VerdictStatus, evaluate_claim_predicate, evaluate_test_execution_matches, parse_claim_value,
    validate_contract_definition_value, validate_contract_profile_value,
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
    KnowledgeEntryProvenance, ListReportsQuery as WireListReportsQuery, ListReportsResponse,
    ListVersionUsagesQuery, ListVersionUsagesResponse, PublishIntegrationPayload,
    PublishRoleVersionPayload, PublishSkillVersionPayload, PublishedVersionState,
    ReadEvidenceQuery as WireReadEvidenceQuery, ReadEvidenceResponse, RebuildIndexPayload,
    RecordClaimPayload, RecordJudgmentPayload, RecordObservationPayload, RegistryDraftProjection,
    RegistrySearchItem, RegistrySearchResponse, RegistryVersionProjection, ReportDiffEntry,
    ReportFormat as WireReportFormat, ReportRowProjection, ReportSnapshotProjection,
    ReportSummaryItem, RequestSkillEvaluationPayload, RevokeRoleVersionPayload,
    RevokeSkillVersionPayload, RoleBindingProjection, RoleModelPolicyProjection,
    SaveRoleDraftPayload, SaveSkillDraftPayload, ScopeKind,
    SearchKnowledgeQuery as WireSearchKnowledgeQuery, SearchKnowledgeResponse, SearchRolesQuery,
    SearchSkillsQuery, TypedRef, ValidateRolePayload, ValidateSkillPayload, VersionArtifactKind,
    VersionDiffEntry, VersionDiffResponse, VersionUsageItem,
};
use unleash_protocol::{
    ClientKind, CommandEnvelope, CommandReceipt, ErrorCode, EventCursor, GitObjectFormat,
    GitObjectId, InventoryCoverageStatus, IpcError, MAX_FRAME_BYTES, QueryEnvelope, QueryResponse,
    ReasonCode, ReceiptState, RetryClass, canonical_sha256, canonicalize_to_vec,
    encode_base64_standard, from_json_str_strict, is_worktree_branch_ref, parse_json_value_strict,
};
use unleash_store::knowledge_index::{
    AttachDiscoveryReceiptRequest, DiscoveryUseKind as StoreDiscoveryUseKind,
    KnowledgeCommandContext, KnowledgeCoverageStatus, KnowledgeEntityKind,
    KnowledgeFreshnessStatus, RebuildIndexRequest, RequiredFreshness,
    SearchKnowledgeQuery as StoreSearchKnowledgeQuery, SourceSnapshotConsistency,
    SourceSnapshotKind,
};
use unleash_store::registry_studio::{
    CreateRegistryDraftRequest, PublicationState, RegistryBundleDocument, RegistryDraftDetail,
    RegistryScopeKind, RegistryVersionRecord, RequestSkillEvaluationRequest,
    SaveRegistryDraftRequest, StudioEntryKind, ValidateRegistryDraftRequest,
};
use unleash_store::reports::{
    CreateReportSnapshotRequest, REPORT_BOUNDARY_CURRENT_SNAPSHOT,
    ReadEvidenceQuery as StoreReadEvidenceQuery, ReportFormat as StoreReportFormat,
    ReportSnapshotRecord, is_supported_report_section, summarize_report_costs_value,
};
use unleash_store::{
    AggregateKind, CommandMutation, CommitOutcome, DirectIntegrationTarget,
    INVENTORY_OBSERVER_PRINCIPAL, IntegrationCandidateId, IntegrationCandidateRecord,
    IntegrationTargetPrecondition, PrepareObjectRequest, PreparedObjectHandle, StoreError,
    UnleashStore, WriteCriticality,
};
use uuid::Uuid;

use crate::auth::{AuthenticatedSession, Capability};
use crate::error::store_error_to_ipc_error;
use crate::git_inspector;
use crate::worker_launch::{
    parse_raw_test_observation_doc, parse_state_str, parsed_report_summary_json,
};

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
        store.read_snapshot(|conn, _| {
            enforce_registry_read_scope(
                conn,
                detail.value.draft.scope_kind,
                &detail.value.draft.scope_owner_key,
                explicit_project,
                allowed.as_ref(),
            )
        })?;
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
        let (version, model_policy, cursor) = if kind == StudioEntryKind::Role {
            let snapshot = store.get_role_version_model_policy(resolved_id)?;
            (snapshot.value.0, snapshot.value.1, snapshot.cursor)
        } else {
            let snapshot = store.get_skill_version_metadata(resolved_id)?;
            (snapshot.value, None, snapshot.cursor)
        };
        store.read_snapshot(|conn, _| {
            enforce_registry_read_scope(
                conn,
                version.scope_kind,
                &version.scope_owner_key,
                explicit_project,
                allowed.as_ref(),
            )
        })?;
        Ok::<_, StoreError>(unleash_store::SnapshotProjection {
            value: map_version_to_wire(&version, model_policy),
            cursor,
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
            enforce_run_project_scope_sql(
                conn,
                input.run_id,
                explicit_project,
                allowed.as_ref(),
                true,
            )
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
            conn,
            l_rec.scope_kind,
            &l_rec.scope_owner_key,
            explicit_project,
            allowed,
        )?;
        enforce_registry_read_scope(
            conn,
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
                        conn,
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
            .ok_or_else(|| StoreError::NotFound(String::from("Preuve introuvable")))?;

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
        )?;

        let summary = format!(
            "{}:{} (producer={})",
            view.kind.as_str(),
            view.snapshot_ref.as_deref().unwrap_or("none"),
            view.producer_id
        );
        let summary = enrich_evidence_read_summary(
            &store,
            &view.availability,
            view.object_state.as_deref(),
            view.object_hash,
            view.kind.as_str(),
            summary,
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
    reason = "Extraction bornée d'un objet CAS de preuve avec propagation stricte de corruption"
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
) -> Result<(u64, String, Option<String>, bool), StoreError> {
    if availability != "available" || object_state != Some("live") {
        return Ok((byte_fallback, media_fallback.to_owned(), None, false));
    }
    let artifacts_dir = store.config().artifacts_dir.clone();
    let bytes = store
        .read_snapshot(|conn, _| read_verified_cas_bytes_conn(conn, &artifacts_dir, object_hash))?;
    let total = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    let start = usize::try_from(offset)
        .unwrap_or(bytes.len())
        .min(bytes.len());
    let max_len = usize::try_from(max_bytes).unwrap_or(DEFAULT_EVIDENCE_MAX_BYTES as usize);
    let end = start.saturating_add(max_len).min(bytes.len());
    let slice = bytes.get(start..end).unwrap_or(&[]);
    let text = String::from_utf8_lossy(slice).into_owned();
    let more = end < bytes.len();
    Ok((total, media_fallback.to_owned(), Some(text), more))
}

fn enrich_evidence_read_summary(
    store: &UnleashStore,
    availability: &str,
    object_state: Option<&str>,
    object_hash: Sha256Digest,
    kind: &str,
    base: String,
) -> String {
    if kind != "observation" || availability != "available" || object_state != Some("live") {
        return base;
    }
    let artifacts_dir = store.config().artifacts_dir.clone();
    let Ok(bytes) = store
        .read_snapshot(|conn, _| read_verified_cas_bytes_conn(conn, &artifacts_dir, object_hash))
    else {
        return base;
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return base;
    };
    let Ok(doc) = parse_json_value_strict(text) else {
        return base;
    };
    match doc.get("schema_version").and_then(Value::as_str) {
        Some("unleash.raw-test-observation.v1") => {
            if let Ok((_obs, _meta, parsed)) = parse_raw_test_observation_doc(&doc) {
                let state = parse_state_str(parsed.parse_state);
                if let Some(counts) = parsed.counts {
                    return format!(
                        "{base}; parse_state={state}; cases={}/{}/{}/{}",
                        counts.total, counts.passed, counts.failed, counts.skipped
                    );
                }
                return format!("{base}; parse_state={state}");
            }
            base
        }
        Some("unleash.test-execution-observation.v1") => {
            if let Some(st) = doc.pointer("/result/parse_state").and_then(Value::as_str) {
                return format!("{base}; parse_state={st}");
            }
            base
        }
        _ => base,
    }
}

const MAX_EXPORT_READ_BLOCK_BYTES: usize = 1_048_576;
const MAX_EXPORT_WIRE_INT: u64 = (1 << 53) - 1;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadExportArtifactPayload {
    artifact_ref: Value,
    offset_bytes: u64,
    limit_bytes: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportArtifactRefObject {
    kind: String,
    export_id: String,
    digest: String,
    #[serde(default)]
    size_bytes: Option<u64>,
    #[serde(default)]
    media_type: Option<String>,
    #[serde(default)]
    schema_version: Option<String>,
}

struct ParsedExportArtifactRef {
    export_id: Uuid,
    digest: Sha256Digest,
    size_bytes: Option<u64>,
}

fn parse_export_artifact_ref(val: &Value) -> Result<ParsedExportArtifactRef, IpcError> {
    let invalid = || invalid_projection();
    match val {
        Value::String(raw) => {
            let rest = raw.strip_prefix("export:").ok_or_else(invalid)?;
            let (id_part, hash_part) = rest.split_once(':').ok_or_else(invalid)?;
            let export_id = Uuid::parse_str(id_part)
                .ok()
                .filter(|id| !id.is_nil() && id.to_string() == id_part)
                .ok_or_else(invalid)?;
            let digest: Sha256Digest = hash_part.parse().map_err(|_| invalid())?;
            Ok(ParsedExportArtifactRef {
                export_id,
                digest,
                size_bytes: None,
            })
        }
        Value::Object(_) => {
            let obj: ExportArtifactRefObject =
                serde_json::from_value(val.clone()).map_err(|_| invalid())?;
            if obj.kind != "artifact_export" {
                return Err(invalid());
            }
            if let Some(ref mt) = obj.media_type
                && mt != "application/json"
            {
                return Err(invalid());
            }
            if let Some(ref sv) = obj.schema_version
                && sv != "1"
                && sv != "unleash.export.v1"
            {
                return Err(invalid());
            }
            if let Some(sz) = obj.size_bytes
                && !(1..=MAX_EXPORT_WIRE_INT).contains(&sz)
            {
                return Err(invalid());
            }
            let export_id = Uuid::parse_str(&obj.export_id)
                .ok()
                .filter(|id| !id.is_nil() && id.to_string() == obj.export_id)
                .ok_or_else(invalid)?;
            let digest: Sha256Digest = obj.digest.parse().map_err(|_| invalid())?;
            Ok(ParsedExportArtifactRef {
                export_id,
                digest,
                size_bytes: obj.size_bytes,
            })
        }
        _ => Err(invalid()),
    }
}

async fn dispatch_read_artifact(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    match query.payload.get("artifact_ref") {
        Some(Value::String(s)) if s.starts_with("export:") => {
            query_read_export_artifact(state, session, query).await
        }
        Some(Value::Object(map))
            if map.get("kind").and_then(Value::as_str) == Some("artifact_export") =>
        {
            query_read_export_artifact(state, session, query).await
        }
        _ => {
            crate::discovery_receipt_service::read(Arc::clone(&state.store), session, query.clone())
                .await
        }
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "Lecture CAS autorisée par projet d'un export Report/Bundle avec bornage trame et vérification empreinte"
)]
async fn query_read_export_artifact(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let payload: ReadExportArtifactPayload = decode_query_payload(query)?;
    ensure_query_project_scope(session, query.project_id)?;
    let parsed = parse_export_artifact_ref(&payload.artifact_ref)?;
    if !(1..=MAX_EXPORT_READ_BLOCK_BYTES).contains(&payload.limit_bytes)
        || payload.offset_bytes > MAX_EXPORT_WIRE_INT
    {
        return Err(invalid_projection());
    }
    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store = Arc::clone(&state.store);
    let artifacts_dir = store.config().artifacts_dir.clone();

    let snapshot = tokio::task::spawn_blocking(move || {
        read_snapshot_projection(&store, move |conn| {
            let export_id_str = parsed.export_id.to_string();
            let row: Option<(Option<String>, String)> = conn
                .query_row(
                    "SELECT project_id, payload_json
                       FROM events
                      WHERE aggregate_type = 'artifact_export'
                        AND aggregate_id = ?1
                        AND event_type IN ('ReportExported', 'BundleExported')
                      ORDER BY sequence DESC
                      LIMIT 1",
                    [&export_id_str],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((proj_raw, ev_payload_raw)) = row else {
                return Err(StoreError::NotFound(String::from(
                    "Artefact d'export introuvable",
                )));
            };
            let export_project = proj_raw
                .as_deref()
                .map(|s| parse_db_project_id(s, "events.project_id"))
                .transpose()?;
            enforce_target_project_visibility(
                export_project,
                explicit_project,
                allowed.as_ref(),
                "Artefact d'export introuvable",
            )?;

            let ev_doc: Value = serde_json::from_str(&ev_payload_raw).map_err(|e| {
                StoreError::StorageCorrupt(format!("events.payload_json export corrompu : {e}"))
            })?;
            let recorded_hash = ev_doc
                .get("artifact_hash")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    StoreError::StorageCorrupt(String::from(
                        "artifact_hash absent sur événement export",
                    ))
                })?;
            if recorded_hash != parsed.digest.as_prefixed_str() {
                return Err(StoreError::NotFound(String::from(
                    "Artefact d'export introuvable",
                )));
            }

            let obj_meta: Option<(i64, String)> = conn
                .query_row(
                    "SELECT o.byte_length, o.media_type
                       FROM object_references r
                       JOIN object_records o ON o.object_hash = r.object_hash
                      WHERE r.owner_kind = 'artifact_export'
                        AND r.owner_id = ?1
                        AND r.object_hash = ?2
                        AND r.state = 'live'
                        AND o.state = 'live'
                      LIMIT 1",
                    params![export_id_str, parsed.digest.as_prefixed_str()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((byte_len_i64, media_type)) = obj_meta else {
                return Err(StoreError::NotFound(String::from(
                    "Artefact d'export introuvable",
                )));
            };
            let total_bytes = u64::try_from(byte_len_i64).map_err(|_| {
                StoreError::StorageCorrupt(String::from("object_records.byte_length négative"))
            })?;
            if let Some(expected_sz) = parsed.size_bytes
                && expected_sz != total_bytes
            {
                return Err(StoreError::NotFound(String::from(
                    "Artefact d'export introuvable",
                )));
            }

            let bytes = read_verified_cas_bytes_conn(conn, &artifacts_dir, parsed.digest)?;
            let actual_bytes = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
            if actual_bytes != total_bytes || payload.offset_bytes > actual_bytes {
                return Err(StoreError::InvalidArgument {
                    reason: None,
                    message: String::from("Plage d'octets hors limites de l'artefact d'export"),
                });
            }
            let start =
                usize::try_from(payload.offset_bytes).map_err(|_| StoreError::InvalidArgument {
                    reason: None,
                    message: String::from("offset_bytes invalide"),
                })?;
            let end = start.saturating_add(payload.limit_bytes).min(bytes.len());
            let chunk = bytes.get(start..end).unwrap_or(&[]);
            let next_offset_bytes =
                (end < bytes.len()).then(|| u64::try_from(end).unwrap_or(u64::MAX));

            Ok(json!({
                "project_id": export_project,
                "artifact_ref": {
                    "kind": "artifact_export",
                    "export_id": export_id_str,
                    "digest": parsed.digest.as_prefixed_str(),
                    "size_bytes": actual_bytes,
                    "media_type": media_type,
                },
                "offset_bytes": payload.offset_bytes,
                "data_base64": encode_base64_standard(chunk),
                "next_offset_bytes": next_offset_bytes,
            }))
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture d'artefact d'export interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    let resp = QueryResponse {
        request_id: query.request_id,
        watermark: Some(snapshot.cursor),
        result: snapshot.value,
    };
    let encoded_len = serde_json::to_vec(&resp)
        .map_err(|_| internal_ipc_error("Sérialisation lecture export impossible", None))?
        .len();
    if encoded_len > MAX_FRAME_BYTES {
        return Err(IpcError::from_reason(
            ReasonCode::LocalResourceExhausted,
            "Le bloc d'artefact d'export dépasse la limite de trame",
        ));
    }
    Ok(resp)
}

fn knowledge_entry_has_individual_proof(
    it: &unleash_store::knowledge_index::KnowledgeSearchItem,
) -> bool {
    it.digest.is_some()
        && it.observed_at_ms.is_some()
        && it.method.is_some()
        && matches!(
            it.consistency.as_deref(),
            Some(
                "git_tree_coherent"
                    | "atomic_fs_coherent"
                    | "immutable_version_coherent"
                    | "recorded"
            )
        )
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
        KnowledgeFreshnessStatus::Unavailable => "unavailable",
    };
    let item_freshness_label = match result.freshness.status {
        KnowledgeFreshnessStatus::Current => "fresh",
        KnowledgeFreshnessStatus::Stale => "stale",
        KnowledgeFreshnessStatus::Unavailable => "unknown",
    };
    let coverage_label = match result.coverage_status {
        KnowledgeCoverageStatus::Complete => "complete",
        KnowledgeCoverageStatus::Partial => "partial",
        KnowledgeCoverageStatus::Stale => "stale",
        KnowledgeCoverageStatus::Unavailable => "unavailable",
    };
    let items = result
        .items
        .into_iter()
        .map(|it| {
            let has_proof = knowledge_entry_has_individual_proof(&it);
            let confidence = if has_proof {
                match result.freshness.status {
                    KnowledgeFreshnessStatus::Current => "verified",
                    KnowledgeFreshnessStatus::Stale => "inferred",
                    KnowledgeFreshnessStatus::Unavailable => "unverified",
                }
            } else {
                "unverified"
            };
            let provenance = KnowledgeEntryProvenance {
                source_kind: it.provenance_kind,
                source_ref: it.reference.clone(),
                digest: it.digest,
                observed_at_ms: it.observed_at_ms.map(|ts| ts.as_i64()),
                consistency: it.consistency,
                method: it.method,
                access_scope: Some(it.access_scope),
            };
            KnowledgeEntryItem {
                entry_id: it.entity_id,
                kind: match it.entity_kind {
                    KnowledgeEntityKind::SourceSnapshot => String::from("snapshot"),
                    KnowledgeEntityKind::Workspace => String::from("artifact"),
                    KnowledgeEntityKind::DiscoveryReceipt => String::from("document"),
                    KnowledgeEntityKind::RegistryEntry => String::from("symbol"),
                },
                title: it.reference,
                freshness: String::from(item_freshness_label),
                confidence: String::from(confidence),
                provenance_ref: it.provenance_ref,
                provenance: Some(provenance),
            }
        })
        .collect();

    query_projection_response(
        query.request_id,
        unleash_store::SnapshotProjection {
            value: SearchKnowledgeResponse {
                items,
                index_generation_id: result.freshness.active_generation_id,
                coverage_status: Some(String::from(coverage_label)),
                freshness_status: Some(String::from(freshness_label)),
                limitations: result.limitations,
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

fn load_visible_report_snapshot(
    store: &UnleashStore,
    report_id: Uuid,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<
    unleash_store::SnapshotProjection<unleash_store::reports::ReportSnapshotDetail>,
    StoreError,
> {
    store.read_snapshot(|conn, _| {
        let row = read_report_snapshot_row_conn(conn, report_id)?;
        enforce_target_project_visibility(
            row.project_id,
            explicit_project,
            allowed,
            "Rapport scellé introuvable",
        )
    })?;
    store
        .get_report_snapshot(report_id)
        .map_err(|err| match err {
            StoreError::ContractViolation {
                reason: Some(ReasonCode::HistoryUnavailable),
                ..
            } => StoreError::NotFound(String::from("Rapport scellé introuvable")),
            other => other,
        })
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
    let artifacts_dir = store.config().artifacts_dir.clone();

    let snapshot = tokio::task::spawn_blocking(move || {
        let detail =
            load_visible_report_snapshot(&store, report_id, explicit_project, allowed.as_ref())?;
        let content_value = if detail.value.report.format == StoreReportFormat::Json {
            let live_on_disk = store.read_snapshot(|conn, _| {
                let obj_state: Option<String> = conn
                    .query_row(
                        "SELECT state FROM object_records WHERE object_hash = ?1",
                        [detail.value.report.content_hash.as_prefixed_str()],
                        |r| r.get(0),
                    )
                    .optional()?;
                if obj_state.as_deref() == Some("live") {
                    let bytes = read_verified_cas_bytes_conn(
                        conn,
                        &artifacts_dir,
                        detail.value.report.content_hash,
                    )?;
                    let val: Value = serde_json::from_slice(&bytes).map_err(|e| {
                        StoreError::StorageCorrupt(format!(
                            "contenu JSON de rapport corrompu : {e}"
                        ))
                    })?;
                    Ok(Some(val))
                } else {
                    Ok(None)
                }
            })?;
            match (live_on_disk, detail.value.content_utf8.as_deref()) {
                (Some(val), _) => Some(val),
                (None, Some(s)) => {
                    let val: Value = serde_json::from_str(s).map_err(|e| {
                        StoreError::StorageCorrupt(format!(
                            "contenu JSON de rapport corrompu : {e}"
                        ))
                    })?;
                    Some(val)
                }
                (None, None) => None,
            }
        } else {
            None
        };
        let proj = map_report_record_to_wire(
            &detail.value.report,
            content_value.as_ref(),
            detail.value.content_utf8.as_deref(),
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

#[expect(
    clippy::too_many_lines,
    reason = "Projection ListReports avec vérification complétude des sections et synthèse de coûts non nulle"
)]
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
    let artifacts_dir = store.config().artifacts_dir.clone();

    let snapshot = tokio::task::spawn_blocking(move || {
        read_snapshot_projection(&store, move |conn| {
            let proj_str = explicit_project.map(|id| id.to_string());
            let fmt_str = store_format.map(|f| f.as_str().to_owned());
            let mut stmt = conn.prepare(
                "SELECT report_id, project_id, subject_kind, subject_id, format,
                        sections_json, missing_sources_json, content_hash, created_at_ms
                   FROM report_snapshots
                  WHERE (?1 IS NULL OR project_id = ?1)
                    AND (?2 IS NULL OR subject_kind = ?2)
                    AND (?3 IS NULL OR subject_id = ?3)
                    AND (?4 IS NULL OR format = ?4)
                  ORDER BY created_at_ms DESC, report_id ASC",
            )?;
            let rows = stmt
                .query_map(
                    params![proj_str, input.subject_kind, input.subject_id, fmt_str],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, Option<String>>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, String>(5)?,
                            r.get::<_, String>(6)?,
                            r.get::<_, String>(7)?,
                            r.get::<_, i64>(8)?,
                        ))
                    },
                )?
                .collect::<Result<Vec<_>, _>>()?;

            let mut filtered = Vec::new();
            for (
                rep_id,
                pid_raw,
                subject_kind,
                subject_id,
                fmt_raw,
                sections_json,
                missing_json,
                hash_raw,
                created_ms,
            ) in rows
            {
                let pid = pid_raw
                    .as_deref()
                    .map(|s| {
                        s.parse::<ProjectId>().map_err(|_| {
                            StoreError::StorageCorrupt(String::from(
                                "report_snapshots.project_id invalide",
                            ))
                        })
                    })
                    .transpose()?;
                let visible = match (pid, explicit_project, allowed.as_ref()) {
                    (Some(p), Some(ep), _) if p != ep => false,
                    (Some(p), _, Some(set)) => set.contains(&p),
                    (None, Some(_), _) | (None, _, Some(_)) => false,
                    _ => true,
                };
                if !visible {
                    continue;
                }
                let fmt = parse_store_report_format_str(&fmt_raw)?;
                let requested_sections: Vec<String> = serde_json::from_str(&sections_json)
                    .map_err(|e| {
                        StoreError::StorageCorrupt(format!("sections_json corrompu : {e}"))
                    })?;
                let missing: Vec<Value> = serde_json::from_str(&missing_json).map_err(|e| {
                    StoreError::StorageCorrupt(format!("missing_sources_json corrompu : {e}"))
                })?;
                let digest: Sha256Digest = hash_raw.parse().map_err(|_| {
                    StoreError::StorageCorrupt(String::from(
                        "report_snapshots.content_hash invalide",
                    ))
                })?;
                let obj_state: Option<String> = conn
                    .query_row(
                        "SELECT state FROM object_records WHERE object_hash = ?1",
                        [digest.as_prefixed_str()],
                        |r| r.get(0),
                    )
                    .optional()?;
                let content_available = obj_state.as_deref() == Some("live");
                let (content_value, content_utf8) = if content_available {
                    match read_verified_cas_bytes_conn(conn, &artifacts_dir, digest) {
                        Ok(bytes) if fmt == StoreReportFormat::Json => {
                            let val = serde_json::from_slice::<Value>(&bytes).ok();
                            (val, None)
                        }
                        Ok(bytes) => (None, String::from_utf8(bytes).ok()),
                        Err(_) => (None, None),
                    }
                } else {
                    (None, None)
                };
                let is_complete = evaluate_report_completeness(
                    fmt,
                    &requested_sections,
                    missing.is_empty(),
                    content_available,
                    content_value.as_ref(),
                    content_utf8.as_deref(),
                );
                let verdict = content_value
                    .as_ref()
                    .and_then(|v| v.pointer("/sections/outcome/latest_verdict"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let cost_summary = content_value
                    .as_ref()
                    .and_then(|v| v.pointer("/sections/costs"))
                    .and_then(summarize_report_costs_value);

                filtered.push(ReportSummaryItem {
                    report_id: rep_id,
                    title: format!("{subject_kind} {subject_id}"),
                    scope: subject_kind,
                    status: String::from(if is_complete { "complete" } else { "partial" }),
                    verdict,
                    cost_summary,
                    format: store_to_wire_report_format(fmt),
                    revision: 1,
                    created_at_ms: created_ms,
                });
            }
            let (items, next_cursor) = paginate_slice(filtered, limit, offset);
            Ok(ListReportsResponse { items, next_cursor })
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
        let left =
            load_visible_report_snapshot(&store, left_id, explicit_project, allowed.as_ref())?;
        let right =
            load_visible_report_snapshot(&store, right_id, explicit_project, allowed.as_ref())?;
        for detail in [&left.value, &right.value] {
            if detail.report.format == StoreReportFormat::Json
                && let Some(raw) = detail.content_utf8.as_deref()
            {
                let _: Value = serde_json::from_str(raw).map_err(|e| {
                    StoreError::StorageCorrupt(format!("contenu JSON de rapport corrompu : {e}"))
                })?;
            }
        }
        let cmp = store
            .compare_reports(left_id, right_id)
            .map_err(|err| match err {
                StoreError::ContractViolation {
                    reason: Some(ReasonCode::HistoryUnavailable),
                    ..
                } => StoreError::NotFound(String::from("Rapport scellé introuvable")),
                other => other,
            })?;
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
    preflight_command_guard(&state.store, cmd).await?;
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

    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        let (scope_kind, scope_owner_key) = store.read_snapshot(|conn, _| {
            let _ = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
            let resolved = resolve_studio_scope(
                conn,
                wire_scope_kind,
                scope_owner_key.as_deref(),
                cmd_clone.project_id,
                allowed.as_ref(),
            )?;
            if resolved.0 != RegistryScopeKind::Global {
                let owner_str = resolved.1.as_str();
                let _ = check_daemon_guard_conn(conn, &cmd_clone, &[owner_str])?;
            }
            Ok(resolved)
        })?;
        let req = CreateRegistryDraftRequest {
            actor_id,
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
        Ok::<_, StoreError>((res.receipt, !res.replayed))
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
    preflight_command_guard(&state.store, cmd).await?;
    if cmd.aggregate_id.is_nil() {
        return Err(invalid_cmd(cmd.command_id, "aggregate_id DraftId requis"));
    }
    let draft_id = DraftId::from_uuid(cmd.aggregate_id);
    let save_input = decode_save_studio_payload(cmd, kind)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        let artifacts_dir = store.config().artifacts_dir.clone();
        if let Some(replayed) = store.read_snapshot(|conn, _| {
            check_studio_draft_replay_conn(
                conn,
                &artifacts_dir,
                kind,
                &actor_id,
                &cmd_clone,
                &save_input,
                draft_id,
                allowed.as_ref(),
            )
        })? {
            return Ok::<_, StoreError>((replayed, false));
        }

        let existing = if kind == StudioEntryKind::Role {
            store.get_role_draft(draft_id)?.value
        } else {
            store.get_skill_draft(draft_id)?.value
        };
        store.read_snapshot(|conn, _| {
            let _ = check_daemon_guard_conn(conn, &cmd_clone, &[&existing.draft.scope_owner_key])?;
            enforce_registry_write_scope(
                conn,
                existing.draft.scope_kind,
                &existing.draft.scope_owner_key,
                cmd_clone.project_id,
                allowed.as_ref(),
            )
        })?;
        let updated_doc = apply_save_studio_merge(&existing.document, save_input);

        let req = SaveRegistryDraftRequest {
            actor_id,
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
        Ok::<_, StoreError>((res.receipt, !res.replayed))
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

#[derive(Clone)]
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
    preflight_command_guard(&state.store, cmd).await?;
    let (draft_opt, artifact_opt) = if kind == StudioEntryKind::Role {
        let p: ValidateRolePayload =
            decode_command_payload(cmd, "Payload ValidateRole invalide ou champs inconnus")?;
        (p.draft_id, p.artifact_id)
    } else {
        let p: ValidateSkillPayload =
            decode_command_payload(cmd, "Payload ValidateSkill invalide ou champs inconnus")?;
        (p.draft_id, p.artifact_id)
    };
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        let draft_id = store.read_snapshot(|conn, _| {
            let _ = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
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
        store.read_snapshot(|conn, _| {
            let _ = check_daemon_guard_conn(
                conn,
                &cmd_clone,
                &[&draft_detail.value.draft.scope_owner_key],
            )?;
            enforce_registry_write_scope(
                conn,
                draft_detail.value.draft.scope_kind,
                &draft_detail.value.draft.scope_owner_key,
                cmd_clone.project_id,
                allowed.as_ref(),
            )
        })?;
        let req = ValidateRegistryDraftRequest {
            actor_id,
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
        Ok::<_, StoreError>((res.receipt, !res.replayed))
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
    preflight_command_guard(&state.store, cmd).await?;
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
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        let (draft_id, reg_ver_id) = store.read_snapshot(|conn, _| {
            let _ = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
            resolve_evaluation_target_conn(conn, &payload, &cmd_clone, allowed.as_ref())
        })?;

        let req = RequestSkillEvaluationRequest {
            actor_id,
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
        Ok::<_, StoreError>((res.receipt, !res.replayed))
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
    cmd: &CommandEnvelope,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(Option<DraftId>, Option<String>), StoreError> {
    if let Some(ref d_raw) = payload.draft_id {
        let d: DraftId = d_raw.parse()?;
        let detail = read_draft_scope_conn(conn, StudioEntryKind::Skill, d)?;
        let _ = check_daemon_guard_conn(conn, cmd, &[&detail.1])?;
        enforce_registry_write_scope(conn, detail.0, &detail.1, cmd.project_id, allowed)?;
        return Ok((Some(d), None));
    }
    if let Some(vid) = payload.registry_version_id {
        let rec = resolve_version_by_uuid_conn(conn, StudioEntryKind::Skill, vid)?;
        let _ = check_daemon_guard_conn(conn, cmd, &[&rec.scope_owner_key])?;
        enforce_registry_write_scope(
            conn,
            rec.scope_kind,
            &rec.scope_owner_key,
            cmd.project_id,
            allowed,
        )?;
        return Ok((None, Some(rec.registry_version_id)));
    }
    if !cmd.aggregate_id.is_nil() {
        let d = DraftId::from_uuid(cmd.aggregate_id);
        let detail = read_draft_scope_conn(conn, StudioEntryKind::Skill, d)?;
        let _ = check_daemon_guard_conn(conn, cmd, &[&detail.1])?;
        enforce_registry_write_scope(conn, detail.0, &detail.1, cmd.project_id, allowed)?;
        return Ok((Some(d), None));
    }
    Err(StoreError::InvalidArgument {
        reason: None,
        message: String::from("draft_id ou registry_version_id requis"),
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "Publication atomique de version rôle/skill en une seule transaction writer avec CAS, révision stricte et outbox"
)]
async fn cmd_publish_studio_version(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    kind: StudioEntryKind,
) -> Result<CommandReceipt, IpcError> {
    preflight_command_guard(&state.store, cmd).await?;
    let (draft_opt, artifact_opt, ver_opt, digest_opt, eval_opt, disc_opt) =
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
            )
        };

    let requested_version = if let Some(ref v_raw) = ver_opt {
        let v = v_raw
            .trim()
            .trim_start_matches('v')
            .parse::<u64>()
            .map_err(|_| invalid_cmd(cmd.command_id, "version de publication invalide"))?;
        if v == 0 {
            return Err(invalid_cmd(
                cmd.command_id,
                "version publiée doit valoir >= 1",
            ));
        }
        Some(v)
    } else {
        None
    };

    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let actor_ref = session.actor_ref.clone();
    let client_kind = session.client_kind;
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        // Precheck lecture seule : replay, scope, révision stricte, et calcul exact du registry_version_id cible
        enum PrepOutcome {
            Replayed(CommandReceipt),
            Stage {
                draft_id: DraftId,
                registry_version_id: String,
                bundle_bytes: Vec<u8>,
                expected_hash: Sha256Digest,
            },
        }
        let artifacts_dir = store.config().artifacts_dir.clone();
        let prep = store.read_snapshot(|conn, _| {
            let daemon = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
            if let Some(replay) = check_direct_replay_tx(
                conn,
                &actor_id,
                &cmd_clone,
                wire_digest,
                daemon.authority_generation,
            )? {
                return Ok(PrepOutcome::Replayed(replay.receipt));
            }
            let draft_id = resolve_draft_id_conn(
                conn,
                kind,
                draft_opt.as_deref(),
                cmd_clone.aggregate_id,
                artifact_opt.as_deref(),
                cmd_clone.project_id,
            )?;
            let draft = read_studio_draft_row_conn(conn, kind, draft_id)?;
            enforce_registry_write_scope(
                conn,
                draft.scope_kind,
                &draft.scope_owner_key,
                cmd_clone.project_id,
                allowed.as_ref(),
            )?;
            if draft.revision != cmd_clone.expected_revision {
                return Err(StoreError::RevisionConflict {
                    current_revision: draft.revision,
                    expected_revision: cmd_clone.expected_revision,
                    command_id: Some(cmd_clone.command_id),
                });
            }
            if let Some(d_exp) = digest_opt
                && d_exp != draft.content_hash
            {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::PublicationConflict),
                    message: String::from(
                        "le content_hash du brouillon ne correspond pas au digest attendu",
                    ),
                });
            }
            let max_v: i64 = conn.query_row(
                "SELECT COALESCE(MAX(version), 0)
                   FROM registry_versions
                  WHERE entry_kind = ?1 AND scope_kind = ?2
                    AND scope_owner_key = ?3 AND entry_id = ?4",
                params![
                    kind.as_str(),
                    draft.scope_kind.as_str(),
                    draft.scope_owner_key,
                    draft.entry_id,
                ],
                |r| r.get(0),
            )?;
            let max_u64 = u64::try_from(max_v).unwrap_or(0);
            let next_ver = max_u64.saturating_add(1);
            if let Some(req_v) = requested_version
                && req_v != next_ver
            {
                return Err(StoreError::RevisionConflict {
                    current_revision: Revision::new(max_u64),
                    expected_revision: Revision::new(req_v.saturating_sub(1)),
                    command_id: Some(cmd_clone.command_id),
                });
            }
            let registry_version_id = format!(
                "{}:{}:{}:{}@{}",
                kind.as_str(),
                draft.scope_kind.as_str(),
                draft.scope_owner_key,
                draft.entry_id,
                next_ver
            );
            let bundle_bytes = read_verified_cas_bytes_conn(conn, &artifacts_dir, draft.content_hash)?;
            Ok(PrepOutcome::Stage {
                draft_id,
                registry_version_id,
                bundle_bytes,
                expected_hash: draft.content_hash,
            })
        })?;

        let (draft_id, reg_ver_id, staged, expected_hash) = match prep {
            PrepOutcome::Replayed(r) => return Ok::<_, StoreError>((r, false)),
            PrepOutcome::Stage {
                draft_id,
                registry_version_id,
                bundle_bytes,
                expected_hash,
            } => {
                let handle = stage_cas_handle(
                    &store,
                    &bundle_bytes,
                    "application/json",
                    "registry_version",
                    &registry_version_id,
                )?;
                (draft_id, registry_version_id, handle, expected_hash)
            }
        };

        let id_gen = Arc::clone(&store.config().id_generator);
        let consumer_ver = store.config().consumer_version.clone();
        let retention_days = store.config().default_receipt_retention_days;
        let staged_tx = staged.clone();

        let tx_res = store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = check_daemon_guard_conn(tx, &cmd_clone, &[])?;
            if let Some(replay) = check_direct_replay_tx(
                tx,
                &actor_id,
                &cmd_clone,
                wire_digest,
                daemon.authority_generation,
            )? {
                return Ok((replay.receipt, false));
            }
            let draft = read_studio_draft_row_conn(tx, kind, draft_id)?;
            let _ = check_daemon_guard_conn(tx, &cmd_clone, &[&draft.scope_owner_key])?;
            enforce_registry_write_scope(
                tx,
                draft.scope_kind,
                &draft.scope_owner_key,
                cmd_clone.project_id,
                allowed.as_ref(),
            )?;
            if draft.revision != cmd_clone.expected_revision {
                return Err(StoreError::RevisionConflict {
                    current_revision: draft.revision,
                    expected_revision: cmd_clone.expected_revision,
                    command_id: Some(cmd_clone.command_id),
                });
            }
            if draft.content_hash != expected_hash || staged_tx.object_hash != draft.content_hash {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::PublicationConflict),
                    message: String::from(
                        "le content_hash du brouillon ne correspond pas au digest attendu",
                    ),
                });
            }

            let bytes = read_verified_cas_bytes_conn(tx, &artifacts_dir, draft.content_hash)?;
            let doc: RegistryBundleDocument = serde_json::from_slice(&bytes).map_err(|e| {
                StoreError::StorageCorrupt(format!("document registre corrompu : {e}"))
            })?;

            let discovery_receipt_id = match disc_opt {
                Some(id) => id,
                None => doc
                    .metadata
                    .get("discovery_receipt_id")
                    .and_then(Value::as_str)
                    .and_then(|s| s.parse::<DiscoveryReceiptId>().ok())
                    .ok_or_else(|| StoreError::ContractViolation {
                        reason: Some(ReasonCode::DiscoveryRequired),
                        message: String::from(
                            "discovery_receipt_id requis pour publier une version",
                        ),
                    })?,
            };
            let evaluation_report_id = match eval_opt.as_deref() {
                Some(raw) => {
                    Uuid::parse_str(raw.trim()).map_err(|_| StoreError::ContractViolation {
                        reason: Some(ReasonCode::ValidationMissing),
                        message: String::from("evaluation_report_id invalide"),
                    })?
                }
                None => draft.validation_report_id.ok_or_else(|| {
                    StoreError::ContractViolation {
                        reason: Some(ReasonCode::ValidationMissing),
                        message: String::from(
                            "validation préalable du brouillon requise avant publication",
                        ),
                    }
                })?,
            };

            let disc_gen_raw: Option<String> = tx
                .query_row(
                    "SELECT authority_generation FROM discovery_receipts WHERE discovery_receipt_id = ?1",
                    [discovery_receipt_id.to_string()],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(disc_gen_str) = disc_gen_raw else {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::DiscoveryRequired),
                    message: String::from("reçu de découverte F009 absent pour publication"),
                });
            };
            let disc_gen: AuthorityGeneration = disc_gen_str.parse()?;
            if disc_gen != daemon.authority_generation {
                return Err(StoreError::StaleAuthorityGeneration {
                    expected: daemon.authority_generation,
                    actual: disc_gen,
                    command_id: Some(cmd_clone.command_id),
                });
            }

            let eval_row: Option<(String, String)> = tx
                .query_row(
                    "SELECT subject_id, result FROM evaluation_reports WHERE evaluation_report_id = ?1",
                    [evaluation_report_id.to_string()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((eval_subject, eval_result)) = eval_row else {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::ValidationMissing),
                    message: String::from("rapport d'évaluation absent"),
                });
            };
            if eval_subject != draft.draft_id.to_string()
                || eval_result != "passed"
                || draft.validation_report_id != Some(evaluation_report_id)
            {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::ValidationMissing),
                    message: String::from(
                        "le rapport d'évaluation ne valide pas la révision courante du brouillon",
                    ),
                });
            }

            let current_max_ver: i64 = tx.query_row(
                "SELECT COALESCE(MAX(version), 0)
                   FROM registry_versions
                  WHERE entry_kind = ?1 AND scope_kind = ?2 AND scope_owner_key = ?3 AND entry_id = ?4",
                params![
                    kind.as_str(),
                    draft.scope_kind.as_str(),
                    draft.scope_owner_key,
                    draft.entry_id,
                ],
                |r| r.get(0),
            )?;
            let current_max_u64 = u64::try_from(current_max_ver).unwrap_or(0);
            let next_version = current_max_u64.saturating_add(1);
            if let Some(req_v) = requested_version
                && req_v != next_version
            {
                return Err(StoreError::RevisionConflict {
                    current_revision: Revision::new(current_max_u64),
                    expected_revision: Revision::new(req_v.saturating_sub(1)),
                    command_id: Some(cmd_clone.command_id),
                });
            }
            let effective_ver_id = format!(
                "{}:{}:{}:{}@{}",
                kind.as_str(),
                draft.scope_kind.as_str(),
                draft.scope_owner_key,
                draft.entry_id,
                next_version
            );
            if effective_ver_id != reg_ver_id {
                return Err(StoreError::RevisionConflict {
                    current_revision: Revision::new(current_max_u64),
                    expected_revision: Revision::new(current_max_u64),
                    command_id: Some(cmd_clone.command_id),
                });
            }

            for dep_id in &doc.dependencies {
                let dep_state: Option<String> = tx
                    .query_row(
                        "SELECT publication_state FROM registry_versions WHERE registry_version_id = ?1",
                        [dep_id.as_str()],
                        |r| r.get(0),
                    )
                    .optional()?;
                match dep_state.as_deref() {
                    Some("published" | "deprecated") => {}
                    Some("revoked") => {
                        return Err(StoreError::CapabilityDenied {
                            reason: ReasonCode::DefinitionRevoked,
                            message: String::from("dépendance de registre révoquée"),
                        });
                    }
                    _ => {
                        return Err(StoreError::ContractViolation {
                            reason: Some(ReasonCode::MissingDependency),
                            message: String::from("dépendance de registre introuvable"),
                        });
                    }
                }
            }

            if current_max_u64 > 0 {
                let prev_hash_opt: Option<String> = tx
                    .query_row(
                        "SELECT content_hash FROM registry_versions
                          WHERE entry_kind = ?1 AND scope_kind = ?2 AND scope_owner_key = ?3
                            AND entry_id = ?4 AND version <= ?5 AND publication_state != 'revoked'
                          ORDER BY version DESC
                          LIMIT 1",
                        params![
                            kind.as_str(),
                            draft.scope_kind.as_str(),
                            draft.scope_owner_key,
                            draft.entry_id,
                            current_max_ver,
                        ],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(prev_hash_str) = prev_hash_opt {
                    let prev_hash: Sha256Digest = prev_hash_str.parse()?;
                    let prev_bytes = read_verified_cas_bytes_conn(tx, &artifacts_dir, prev_hash)?;
                    let prev_doc: RegistryBundleDocument = serde_json::from_slice(&prev_bytes)
                        .map_err(|e| {
                            StoreError::StorageCorrupt(format!("bundle précédent corrompu : {e}"))
                        })?;
                    let prev_perms: BTreeSet<&str> =
                        prev_doc.permissions.iter().map(String::as_str).collect();
                    for perm in &doc.permissions {
                        if !prev_perms.contains(perm.as_str()) {
                            return Err(StoreError::CapabilityDenied {
                                reason: ReasonCode::PermissionExpansionDenied,
                                message: String::from(
                                    "la publication tente d'élargir les permissions sans mandat",
                                ),
                            });
                        }
                    }
                }
            }

            ensure_active_user_principal_tx(tx, client_kind, &actor_ref, &actor_id, now)?;

            let published_hash = tx_publish_cas_handle(
                tx,
                id_gen.as_ref(),
                now,
                daemon.authority_generation,
                &staged_tx,
                "registry_version",
                &effective_ver_id,
                "content_hash",
            )?;
            let agg_uuid = deterministic_version_uuid(&effective_ver_id);
            let receipt_id = ReceiptId::from_uuid(id_gen.new_uuid());
            let event_type = if kind == StudioEntryKind::Role {
                "RoleVersionPublished"
            } else {
                "SkillVersionPublished"
            };
            let seq = insert_direct_event_and_outbox_tx(
                tx,
                &daemon,
                &consumer_ver,
                now,
                id_gen.new_uuid(),
                &actor_ref,
                &actor_id,
                &cmd_clone,
                receipt_id,
                DirectEventParams {
                    aggregate_type: "registry_version",
                    aggregate_id: &agg_uuid.to_string(),
                    aggregate_revision: Revision::new(1),
                    event_ordinal: 0,
                    event_type,
                    project_id: cmd_clone.project_id,
                    sensitivity: "project",
                    payload: &json!({
                        "registry_version_id": effective_ver_id,
                        "entry_kind": kind.as_str(),
                        "version": next_version,
                        "content_hash": published_hash.as_prefixed_str(),
                        "discovery_receipt_id": discovery_receipt_id,
                        "evaluation_report_id": evaluation_report_id,
                    }),
                    outbox_destinations: &["clients"],
                },
            )?;

            tx.execute(
                "INSERT INTO registry_versions(
                    registry_version_id, entry_kind, scope_kind, scope_owner_key, entry_id,
                    version, schema_version, content_hash, publication_state, author_principal_id,
                    discovery_receipt_id, evaluation_report_id, published_at_ms
                 ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, 1, ?7, 'published', ?8, ?9, ?10, ?11)",
                params![
                    effective_ver_id,
                    kind.as_str(),
                    draft.scope_kind.as_str(),
                    draft.scope_owner_key,
                    draft.entry_id,
                    i64::try_from(next_version).unwrap_or(i64::MAX),
                    published_hash.as_prefixed_str(),
                    actor_ref,
                    discovery_receipt_id.to_string(),
                    evaluation_report_id.to_string(),
                    now.as_i64(),
                ],
            )?;

            let alias_id = format!(
                "alias:{}:{}:{}:{}:latest",
                kind.as_str(),
                draft.scope_kind.as_str(),
                draft.scope_owner_key,
                draft.entry_id
            );
            tx.execute(
                "INSERT INTO registry_aliases(
                    alias_id, entry_kind, scope_kind, scope_owner_key, entry_id,
                    target_kind, target_id, revision
                 ) VALUES(?1, ?2, ?3, ?4, ?5, 'version', ?6, 1)
                 ON CONFLICT(alias_id) DO UPDATE SET
                    target_kind = 'version',
                    target_id = excluded.target_id,
                    revision = registry_aliases.revision + 1",
                params![
                    alias_id,
                    kind.as_str(),
                    draft.scope_kind.as_str(),
                    draft.scope_owner_key,
                    draft.entry_id,
                    effective_ver_id,
                ],
            )?;
            tx.execute(
                "UPDATE registry_entries SET revision = revision + 1
                  WHERE entry_kind = ?1 AND scope_kind = ?2 AND scope_owner_key = ?3 AND entry_id = ?4",
                params![
                    kind.as_str(),
                    draft.scope_kind.as_str(),
                    draft.scope_owner_key,
                    draft.entry_id,
                ],
            )?;

            let receipt = insert_direct_receipt_last_tx(
                tx,
                &daemon,
                retention_days,
                now,
                &actor_id,
                &cmd_clone,
                receipt_id,
                wire_digest,
                agg_uuid,
                Revision::new(1),
                ReceiptState::Completed,
                Some(seq),
                Some(seq),
                Some(format!("registry-version:{effective_ver_id}")),
            )?;
            Ok((receipt, true))
        });

        match &tx_res {
            Ok((_, true)) => {}
            _ => release_cas_handle(&store, &staged),
        }
        tx_res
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
    preflight_command_guard(&state.store, cmd).await?;
    let (ver_uuid_opt, artifact_opt, ver_str_opt, reason_opt) =
        decode_state_change_payload(cmd, kind, deprecate)?;
    let reason = reason_opt.unwrap_or_default();
    if reason.trim().is_empty() {
        return Err(invalid_cmd(
            cmd.command_id,
            "reason non vide obligatoire pour déprécier ou révoquer une version",
        ));
    }

    let ver_u64 = ver_str_opt
        .as_deref()
        .map(|raw| {
            let trimmed = raw.trim().trim_start_matches('v');
            let parsed = trimmed
                .parse::<u64>()
                .map_err(|_| invalid_cmd(cmd.command_id, "numéro de version exact invalide"))?;
            if parsed == 0 {
                return Err(invalid_cmd(
                    cmd.command_id,
                    "le numéro de version doit être >= 1",
                ));
            }
            Ok(parsed)
        })
        .transpose()?;

    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let actor_ref = session.actor_ref.clone();
    let client_kind = session.client_kind;
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();
    let target_state = if deprecate {
        PublicationState::Deprecated
    } else {
        PublicationState::Revoked
    };
    let event_type = match (kind, deprecate) {
        (StudioEntryKind::Role, true) => "RoleVersionDeprecated",
        (StudioEntryKind::Role, false) => "RoleVersionRevoked",
        (StudioEntryKind::Skill, true) => "SkillVersionDeprecated",
        (StudioEntryKind::Skill, false) => "SkillVersionRevoked",
    };

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        let id_gen = Arc::clone(&store.config().id_generator);
        let consumer_ver = store.config().consumer_version.clone();
        let retention_days = store.config().default_receipt_retention_days;
        let ver_uuid = ver_uuid_opt.or_else(|| {
            (!cmd_clone.aggregate_id.is_nil())
                .then(|| RegistryVersionId::from_uuid(cmd_clone.aggregate_id))
        });

        store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            change_studio_state_tx(
                tx,
                id_gen.as_ref(),
                &consumer_ver,
                retention_days,
                now,
                client_kind,
                &actor_ref,
                &actor_id,
                &cmd_clone,
                wire_digest,
                kind,
                target_state,
                event_type,
                ver_uuid,
                artifact_opt.as_deref(),
                ver_u64,
                &reason,
                allowed.as_ref(),
            )
        })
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

fn validate_studio_state_transition(
    current: PublicationState,
    target: PublicationState,
) -> Result<(), StoreError> {
    match (current, target) {
        (PublicationState::Revoked, PublicationState::Deprecated) => {
            Err(StoreError::CapabilityDenied {
                reason: ReasonCode::DefinitionRevoked,
                message: String::from("version déjà révoquée : dépréciation interdite"),
            })
        }
        (PublicationState::Revoked, PublicationState::Revoked) => {
            Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::TerminalImmutable),
                message: String::from("version déjà révoquée"),
            })
        }
        (PublicationState::Deprecated, PublicationState::Deprecated) => {
            Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: String::from("version déjà dépréciée"),
            })
        }
        _ => Ok(()),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Transaction atomique Deprecate/Revoke avec résolution, révision stricte et reçu"
)]
fn change_studio_state_tx(
    tx: &Transaction<'_>,
    id_gen: &dyn unleash_domain::IdGeneratorPort,
    consumer_ver: &str,
    retention_days: u32,
    now: TimestampMs,
    client_kind: ClientKind,
    actor_ref: &str,
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    wire_digest: Sha256Digest,
    kind: StudioEntryKind,
    target_state: PublicationState,
    event_type: &str,
    ver_uuid: Option<RegistryVersionId>,
    artifact_id: Option<&str>,
    version: Option<u64>,
    reason: &str,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(CommandReceipt, bool), StoreError> {
    let daemon = check_daemon_guard_conn(tx, cmd, &[])?;
    if let Some(replay) =
        check_direct_replay_tx(tx, actor_id, cmd, wire_digest, daemon.authority_generation)?
    {
        return Ok((replay.receipt, false));
    }
    let resolved_id = resolve_registry_version_string_conn(
        tx,
        kind,
        ver_uuid,
        artifact_id,
        version,
        cmd.project_id,
    )?;
    let current = resolve_version_by_ref_conn(tx, Some(kind), &resolved_id)?;
    let _ = check_daemon_guard_conn(tx, cmd, &[&current.scope_owner_key])?;
    enforce_registry_write_scope(
        tx,
        current.scope_kind,
        &current.scope_owner_key,
        cmd.project_id,
        allowed,
    )?;
    validate_studio_state_transition(current.publication_state, target_state)?;

    let agg_uuid = deterministic_version_uuid(&resolved_id);
    let current_agg_rev_i64: i64 = tx.query_row(
        "SELECT COALESCE(MAX(aggregate_revision), 1)
           FROM events
          WHERE aggregate_type = 'registry_version' AND aggregate_id = ?1",
        [agg_uuid.to_string()],
        |r| r.get(0),
    )?;
    let current_agg_rev = Revision::new(u64::try_from(current_agg_rev_i64).unwrap_or(1));
    if current_agg_rev != cmd.expected_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: current_agg_rev,
            expected_revision: cmd.expected_revision,
            command_id: Some(cmd.command_id),
        });
    }

    ensure_active_user_principal_tx(tx, client_kind, actor_ref, actor_id, now)?;

    let next_rev = current_agg_rev.next();
    tx.execute(
        "UPDATE registry_versions
            SET publication_state = ?1
          WHERE registry_version_id = ?2",
        params![target_state.as_str(), resolved_id],
    )?;

    let receipt_id = ReceiptId::from_uuid(id_gen.new_uuid());
    let seq = insert_direct_event_and_outbox_tx(
        tx,
        &daemon,
        consumer_ver,
        now,
        id_gen.new_uuid(),
        actor_ref,
        actor_id,
        cmd,
        receipt_id,
        DirectEventParams {
            aggregate_type: "registry_version",
            aggregate_id: &agg_uuid.to_string(),
            aggregate_revision: next_rev,
            event_ordinal: 0,
            event_type,
            project_id: cmd.project_id,
            sensitivity: "project",
            payload: &json!({
                "registry_version_id": resolved_id,
                "entry_kind": kind.as_str(),
                "publication_state": target_state.as_str(),
                "reason": reason,
            }),
            outbox_destinations: &["clients"],
        },
    )?;
    let receipt = insert_direct_receipt_last_tx(
        tx,
        &daemon,
        retention_days,
        now,
        actor_id,
        cmd,
        receipt_id,
        wire_digest,
        agg_uuid,
        next_rev,
        ReceiptState::Completed,
        Some(seq),
        Some(seq),
        Some(format!("registry-version:{resolved_id}")),
    )?;
    Ok((receipt, true))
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
// BindRole (F005 / F007 / F019) — transaction writer unique + CAS + outbox
// ============================================================================

#[expect(
    clippy::too_many_lines,
    reason = "Orchestration atomique BindRole (replay check, validation scope/discovery/role/hash, CAS + late binding + outbox + receipt en 1 tx)"
)]
async fn cmd_bind_role(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    preflight_command_guard(&state.store, cmd).await?;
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
    let actor_ref = session.actor_ref.clone();
    let client_kind = session.client_kind;
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed, num_events) = tokio::task::spawn_blocking(move || {
        enum BindPrepOutcome {
            Replayed(CommandReceipt),
            Stage(Box<PreparedBindPlan>),
        }
        let artifacts_dir = store.config().artifacts_dir.clone();
        let prep = store.read_snapshot(|conn, _| {
            let daemon = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
            if let Some(replay) = check_direct_replay_tx(
                conn,
                &actor_id,
                &cmd_clone,
                wire_digest,
                daemon.authority_generation,
            )? {
                return Ok(BindPrepOutcome::Replayed(replay.receipt));
            }
            let now = read_monotonic_event_now_conn(conn)?;
            let plan = prepare_late_binding_conn(
                conn,
                &artifacts_dir,
                &daemon,
                now,
                &cmd_clone,
                &payload,
                run_id,
                allowed.as_ref(),
            )?;
            Ok(BindPrepOutcome::Stage(Box::new(plan)))
        })?;

        let prepared = match prep {
            BindPrepOutcome::Replayed(r) => return Ok::<_, StoreError>((r, false, 0)),
            BindPrepOutcome::Stage(plan) => *plan,
        };

        let run_str = run_id.to_string();
        let staged = stage_cas_handle(
            &store,
            &prepared.bytes,
            "application/json",
            "workflow_run",
            &run_str,
        )?;
        let staged_tx = staged.clone();
        let artifacts_tx = store.config().artifacts_dir.clone();
        let id_gen = Arc::clone(&store.config().id_generator);
        let consumer_ver = store.config().consumer_version.clone();
        let retention_days = store.config().default_receipt_retention_days;

        let tx_res = store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = check_daemon_guard_conn(tx, &cmd_clone, &[&run_str])?;
            if let Some(replay) = check_direct_replay_tx(
                tx,
                &actor_id,
                &cmd_clone,
                wire_digest,
                daemon.authority_generation,
            )? {
                return Ok((replay.receipt, false, 0));
            }
            let header = load_bind_run_header_conn(
                tx,
                run_id,
                cmd_clone.project_id,
                allowed.as_ref(),
            )?;
            let header_proj_str = header.project_id.to_string();
            let _ = check_daemon_guard_conn(tx, &cmd_clone, &[&header_proj_str, &run_str])?;
            if daemon.mode_str != "ready" {
                return Err(StoreError::RecoveryInProgress(String::from(
                    "la liaison tardive exige un daemon prêt",
                )));
            }
            check_bind_run_mutable(&header, cmd_clone.expected_revision, cmd_clone.command_id)?;
            ensure_bind_slot_virgin_conn(tx, run_id, &payload.slot_id, &prepared.slot_nodes)?;
            verify_bind_versions_live_tx(tx, &prepared)?;
            if let Some(ref disc_id) = payload.discovery_receipt_id {
                verify_bind_discovery_receipt_conn(
                    tx,
                    &artifacts_tx,
                    &daemon,
                    now,
                    cmd_clone.command_id,
                    disc_id,
                    header.project_id,
                    &prepared.role_ref,
                    &prepared.role,
                    &payload.slot_id,
                )?;
            }

            ensure_active_user_principal_tx(tx, client_kind, &actor_ref, &actor_id, now)?;

            let source_field = format!("late_binding:{}", payload.slot_id);
            let _ = tx_publish_cas_handle(
                tx,
                id_gen.as_ref(),
                now,
                daemon.authority_generation,
                &staged_tx,
                "workflow_run",
                &run_str,
                &source_field,
            )?;

            let next_revision = header.revision.next();
            let expected_i64 = i64::try_from(header.revision.as_u64()).map_err(|_| {
                StoreError::InvariantViolation(String::from("workflow run revision overflow"))
            })?;
            let next_i64 = i64::try_from(next_revision.as_u64()).map_err(|_| {
                StoreError::InvariantViolation(String::from("workflow run next revision overflow"))
            })?;
            let updated = tx.execute(
                "UPDATE workflow_runs SET revision = ?1 WHERE run_id = ?2 AND revision = ?3",
                params![next_i64, run_str, expected_i64],
            )?;
            if updated != 1 {
                return Err(StoreError::RevisionConflict {
                    current_revision: header.revision,
                    expected_revision: cmd_clone.expected_revision,
                    command_id: Some(cmd_clone.command_id),
                });
            }

            let receipt_id = ReceiptId::from_uuid(id_gen.new_uuid());
            let role_bound_event_id = id_gen.new_uuid();
            let first_seq = insert_direct_event_and_outbox_tx(
                tx,
                &daemon,
                &consumer_ver,
                now,
                role_bound_event_id,
                &actor_ref,
                &actor_id,
                &cmd_clone,
                receipt_id,
                DirectEventParams {
                    aggregate_type: "workflow_run",
                    aggregate_id: &run_str,
                    aggregate_revision: next_revision,
                    event_ordinal: 0,
                    event_type: "RoleBound",
                    project_id: Some(header.project_id),
                    sensitivity: "project",
                    payload: &json!({
                        "run_id": run_id,
                        "slot_id": payload.slot_id,
                        "role_version_id": prepared.role.id,
                        "entry_skill_version_id": prepared.entry_skill.id,
                        "bound_versions_hash": prepared.bound_versions_hash,
                    }),
                    outbox_destinations: &["clients", "harness"],
                },
            )?;
            let mut last_seq = first_seq;
            for (idx, skill) in prepared.skills.iter().enumerate() {
                let ord = i64::try_from(idx + 1).map_err(|_| {
                    StoreError::InvariantViolation(String::from(
                        "skill binding event ordinal overflow",
                    ))
                })?;
                last_seq = insert_direct_event_and_outbox_tx(
                    tx,
                    &daemon,
                    &consumer_ver,
                    now,
                    id_gen.new_uuid(),
                    &actor_ref,
                    &actor_id,
                    &cmd_clone,
                    receipt_id,
                    DirectEventParams {
                        aggregate_type: "workflow_run",
                        aggregate_id: &run_str,
                        aggregate_revision: next_revision,
                        event_ordinal: ord,
                        event_type: "SkillBound",
                        project_id: Some(header.project_id),
                        sensitivity: "project",
                        payload: &json!({
                            "run_id": run_id,
                            "slot_id": payload.slot_id,
                            "skill_version_id": skill.id,
                            "content_hash": skill.content_hash,
                            "is_entry_skill": skill.id == prepared.entry_skill.id,
                        }),
                        outbox_destinations: &["clients", "harness"],
                    },
                )?;
            }

            tx.execute(
                "INSERT INTO registry_bindings(run_id, slot_id, bound_versions_hash, bound_event_id, state)
                 VALUES(?1, ?2, ?3, ?4, 'bound')",
                params![
                    run_str,
                    payload.slot_id,
                    prepared.bound_versions_hash.to_string(),
                    role_bound_event_id.to_string(),
                ],
            )?;

            let total_events = 1_usize.saturating_add(prepared.skills.len());
            let receipt = insert_direct_receipt_last_tx(
                tx,
                &daemon,
                retention_days,
                now,
                &actor_id,
                &cmd_clone,
                receipt_id,
                wire_digest,
                run_id.as_uuid(),
                next_revision,
                ReceiptState::Completed,
                Some(first_seq),
                Some(last_seq),
                Some(format!("binding:{}:{}", run_id, payload.slot_id)),
            )?;
            Ok((receipt, true, total_events))
        });

        match &tx_res {
            Ok((_, true, _)) => {}
            _ => release_cas_handle(&store, &staged),
        }
        tx_res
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
    reason = "Validation worker-only stricte + ancrage invocation/attempt actif + écriture CAS atomique en 1 tx"
)]
async fn cmd_record_claim(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    enforce_worker_channel_strict(session, cmd)?;
    preflight_command_guard(&state.store, cmd).await?;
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
    let socket_pid = session.peer_creds.pid;
    let socket_owner_uid = session.peer_creds.uid;
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        enum ClaimPrep {
            Replayed(CommandReceipt),
            Stage {
                claim_uuid: Uuid,
                resolved_project: Option<ProjectId>,
                effective_run: Option<RunId>,
                obs_now: TimestampMs,
            },
        }
        let prep = store.read_snapshot(|conn, _| {
            let daemon = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
            if let Some(replay) = check_direct_replay_tx(
                conn,
                &actor_id,
                &cmd_clone,
                wire_digest,
                daemon.authority_generation,
            )? {
                return Ok(ClaimPrep::Replayed(replay.receipt));
            }
            verify_claim_worker_principal_conn(conn, &actor_ref)?;
            let (proj, run) = verify_claim_anchor_conn(
                conn,
                &daemon,
                &actor_ref,
                socket_pid,
                socket_owner_uid,
                payload.run_id,
                payload.action_id,
                cmd_clone.project_id,
                allowed.as_ref(),
            )?;
            let now = read_monotonic_event_now_conn(conn)?;
            Ok(ClaimPrep::Stage {
                claim_uuid: derive_uuid(cmd_clone.command_id.as_uuid(), "claim-evidence"),
                resolved_project: proj,
                effective_run: run,
                obs_now: now,
            })
        })?;

        let (claim_uuid, resolved_project, effective_run, obs_now) = match prep {
            ClaimPrep::Replayed(r) => return Ok::<_, StoreError>((r, false)),
            ClaimPrep::Stage {
                claim_uuid,
                resolved_project,
                effective_run,
                obs_now,
            } => (claim_uuid, resolved_project, effective_run, obs_now),
        };

        let claim_doc = json!({
            "claim_id": claim_uuid.to_string(),
            "author_ref": actor_ref,
            "schema_version": payload.schema_version,
            "subject": payload.subject,
            "statement": payload.statement,
            "proposition": payload.proposition,
            "observation_ids": payload.observation_ids,
        });
        parse_claim_value(&claim_doc).map_err(|err| StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceProjectionInvalid),
            message: format!("claim non conforme au schéma unleash.contract-claim.v1 : {err}"),
        })?;
        let claim_bytes = canonicalize_to_vec(&claim_doc)?;
        let staged = stage_cas_handle(
            &store,
            &claim_bytes,
            "application/json",
            "evidence",
            &claim_uuid.to_string(),
        )?;
        let staged_tx = staged.clone();
        let id_gen = Arc::clone(&store.config().id_generator);
        let consumer_ver = store.config().consumer_version.clone();
        let retention_days = store.config().default_receipt_retention_days;

        let tx_res = store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let proj_str_opt = resolved_project.map(|p| p.to_string());
            let run_str_opt = effective_run.map(|r| r.to_string());
            let mut extra_freezes = Vec::new();
            if let Some(ref s) = proj_str_opt {
                extra_freezes.push(s.as_str());
            }
            if let Some(ref s) = run_str_opt {
                extra_freezes.push(s.as_str());
            }
            let daemon = check_daemon_guard_conn(tx, &cmd_clone, &extra_freezes)?;
            if let Some(replay) = check_direct_replay_tx(
                tx,
                &actor_id,
                &cmd_clone,
                wire_digest,
                daemon.authority_generation,
            )? {
                return Ok((replay.receipt, false));
            }
            verify_claim_worker_principal_conn(tx, &actor_ref)?;
            let (tx_proj, tx_run) = verify_claim_anchor_conn(
                tx,
                &daemon,
                &actor_ref,
                socket_pid,
                socket_owner_uid,
                payload.run_id,
                payload.action_id,
                cmd_clone.project_id,
                allowed.as_ref(),
            )?;

            let object_hash = tx_publish_cas_handle(
                tx,
                id_gen.as_ref(),
                now,
                daemon.authority_generation,
                &staged_tx,
                "evidence",
                &claim_uuid.to_string(),
                "object_hash",
            )?;
            tx.execute(
                "INSERT INTO evidence(
                    evidence_id, kind, action_id, run_id, snapshot_ref, object_hash,
                    producer_id, observed_at_ms, schema_version, supersedes_id, availability
                 ) VALUES(?1, 'claim', ?2, ?3, ?4, ?5, ?6, ?7, 1, NULL, 'available')",
                params![
                    claim_uuid.to_string(),
                    payload.action_id.map(|id| id.to_string()),
                    tx_run.map(|id| id.to_string()),
                    payload.subject.snapshot_ref.id,
                    object_hash.as_prefixed_str(),
                    actor_ref,
                    obs_now.as_i64(),
                ],
            )?;

            let receipt_id_typed = ReceiptId::from_uuid(id_gen.new_uuid());
            let seq = insert_direct_event_and_outbox_tx(
                tx,
                &daemon,
                &consumer_ver,
                now,
                id_gen.new_uuid(),
                &actor_ref,
                &actor_id,
                &cmd_clone,
                receipt_id_typed,
                DirectEventParams {
                    aggregate_type: "evidence",
                    aggregate_id: &claim_uuid.to_string(),
                    aggregate_revision: Revision::new(1),
                    event_ordinal: 0,
                    event_type: "ClaimRecorded",
                    project_id: tx_proj,
                    sensitivity: "project",
                    payload: &json!({
                        "evidence_id": claim_uuid,
                        "kind": "claim",
                        "producer_id": actor_ref,
                        "run_id": tx_run,
                        "action_id": payload.action_id,
                        "snapshot_ref": payload.subject.snapshot_ref.id,
                        "object_hash": object_hash.as_prefixed_str(),
                    }),
                    outbox_destinations: &["clients"],
                },
            )?;
            let receipt = insert_direct_receipt_last_tx(
                tx,
                &daemon,
                retention_days,
                now,
                &actor_id,
                &cmd_clone,
                receipt_id_typed,
                wire_digest,
                claim_uuid,
                Revision::new(1),
                ReceiptState::Completed,
                Some(seq),
                Some(seq),
                Some(format!("evidence:{claim_uuid}")),
            )?;
            Ok((receipt, true))
        });

        match &tx_res {
            Ok((_, true)) => {}
            _ => release_cas_handle(&store, &staged),
        }
        tx_res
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
    reason = "Validation stricte producteur service/system + CAS vérifié + commit atomique en 1 tx"
)]
async fn cmd_record_observation(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    enforce_worker_channel_strict(session, cmd)?;
    preflight_command_guard(&state.store, cmd).await?;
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

    let (receipt, newly_committed, published_count) = tokio::task::spawn_blocking(move || {
        enum ObsPrep {
            Replayed(CommandReceipt),
            Ready {
                obs_uuid: Uuid,
                resolved_project: Option<ProjectId>,
                effective_run: Option<RunId>,
                bytes_to_stage: Option<Vec<u8>>,
                f008_kind: F008ObsValidation,
                pre_dispatch_anchor: Option<(String, String, &'static str)>,
            },
        }
        let artifacts_dir = store.config().artifacts_dir.clone();
        let prep = store.read_snapshot(|conn, _| {
            let daemon = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
            if let Some(replay) = check_direct_replay_tx(
                conn,
                &actor_id,
                &cmd_clone,
                wire_digest,
                daemon.authority_generation,
            )? {
                return Ok(ObsPrep::Replayed(replay.receipt));
            }
            require_trusted_service_or_system_principal_conn(conn, &actor_ref)?;
            let (proj, run) = verify_observation_or_judgment_anchor_conn(
                conn,
                payload.run_id,
                payload.action_id,
                cmd_clone.project_id,
                allowed.as_ref(),
                true,
            )?;
            let cas_live: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM object_records WHERE object_hash = ?1 AND state = 'live')",
                [payload.content_hash.as_prefixed_str()],
                |r| r.get(0),
            )?;
            let (bytes_to_stage, doc_val) = if cas_live {
                let bytes = read_verified_cas_bytes_conn(conn, &artifacts_dir, payload.content_hash)?;
                let doc = std::str::from_utf8(&bytes)
                    .ok()
                    .and_then(|s| parse_json_value_strict(s).ok());
                (None, doc)
            } else {
                let Some(ref map) = payload.payload else {
                    return Err(StoreError::EvidenceUnavailable(String::from(
                        "objet d'observation absent du CAS",
                    )));
                };
                let doc = Value::Object(map.clone());
                let canonical_bytes = canonicalize_to_vec(&doc)?;
                let compact_bytes = serde_json::to_vec(map)?;
                let staged_bytes = if Sha256Digest::from_bytes(&canonical_bytes) == payload.content_hash {
                    canonical_bytes
                } else if Sha256Digest::from_bytes(&compact_bytes) == payload.content_hash {
                    compact_bytes
                } else {
                    return Err(StoreError::ContractViolation {
                        reason: Some(ReasonCode::EvidenceUnavailable),
                        message: String::from(
                            "content_hash d'observation ne correspond pas au payload fourni",
                        ),
                    });
                };
                (Some(staged_bytes), Some(doc))
            };
            let (f008_kind, pre_dispatch_anchor) = match doc_val.as_ref() {
                Some(doc) => {
                    let kind = validate_f008_observation_doc_conn(
                        conn,
                        &artifacts_dir,
                        run,
                        payload.action_id,
                        doc,
                    )?;
                    (kind, extract_f008_obs_anchor_ids(doc))
                }
                None => (F008ObsValidation::None, None),
            };
            enforce_target_project_visibility(
                proj,
                cmd_clone.project_id,
                allowed.as_ref(),
                "ancrage hors périmètre projet",
            )?;
            Ok(ObsPrep::Ready {
                obs_uuid: derive_uuid(cmd_clone.command_id.as_uuid(), "observation-evidence"),
                resolved_project: proj,
                effective_run: run,
                bytes_to_stage,
                f008_kind,
                pre_dispatch_anchor,
            })
        })?;

        let (
            obs_uuid,
            resolved_project,
            effective_run,
            bytes_to_stage,
            f008_kind,
            pre_dispatch_anchor,
        ) = match prep {
            ObsPrep::Replayed(r) => return Ok::<_, StoreError>((r, false, 1_usize)),
            ObsPrep::Ready {
                obs_uuid,
                resolved_project,
                effective_run,
                bytes_to_stage,
                f008_kind,
                pre_dispatch_anchor,
            } => (
                obs_uuid,
                resolved_project,
                effective_run,
                bytes_to_stage,
                f008_kind,
                pre_dispatch_anchor,
            ),
        };

        let staged_opt = match bytes_to_stage {
            Some(ref bytes) => Some(stage_cas_handle(
                &store,
                bytes,
                "application/json",
                "evidence",
                &obs_uuid.to_string(),
            )?),
            None => None,
        };
        let snapshot_ref = payload
            .snapshot_ref
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("hash:{}", payload.content_hash));

        let staged_tx = staged_opt.clone();
        let id_gen = Arc::clone(&store.config().id_generator);
        let consumer_ver = store.config().consumer_version.clone();
        let retention_days = store.config().default_receipt_retention_days;

        let tx_res = store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let proj_str_opt = resolved_project.map(|p| p.to_string());
            let run_str_opt = effective_run.map(|r| r.to_string());
            let mut extra_freezes = Vec::new();
            if let Some(ref s) = proj_str_opt {
                extra_freezes.push(s.as_str());
            }
            if let Some(ref s) = run_str_opt {
                extra_freezes.push(s.as_str());
            }
            let daemon = check_daemon_guard_conn(tx, &cmd_clone, &extra_freezes)?;
            if let Some(replay) = check_direct_replay_tx(
                tx,
                &actor_id,
                &cmd_clone,
                wire_digest,
                daemon.authority_generation,
            )? {
                return Ok((replay.receipt, false, 1_usize));
            }
            require_trusted_service_or_system_principal_conn(tx, &actor_ref)?;
            let (tx_proj, tx_run) = verify_observation_or_judgment_anchor_conn(
                tx,
                payload.run_id,
                payload.action_id,
                cmd_clone.project_id,
                allowed.as_ref(),
                true,
            )?;
            if let Some((ref doc_action_id, ref binding_id, kind_label)) = pre_dispatch_anchor {
                verify_f008_obs_action_or_pre_dispatch_seal_conn(
                    tx,
                    tx_run,
                    payload.action_id,
                    doc_action_id,
                    binding_id,
                    kind_label,
                )?;
            }
            enforce_target_project_visibility(
                tx_proj,
                cmd_clone.project_id,
                allowed.as_ref(),
                "ancrage hors périmètre projet",
            )?;
            if let Some(ref handle) = staged_tx {
                let _ = tx_publish_cas_handle(
                    tx,
                    id_gen.as_ref(),
                    now,
                    daemon.authority_generation,
                    handle,
                    "evidence",
                    &obs_uuid.to_string(),
                    "object_hash",
                )?;
            } else {
                let cas_live: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM object_records WHERE object_hash = ?1 AND state = 'live')",
                    [payload.content_hash.as_prefixed_str()],
                    |r| r.get(0),
                )?;
                if !cas_live {
                    return Err(StoreError::EvidenceUnavailable(String::from(
                        "objet d'observation absent ou non live",
                    )));
                }
            }
            tx.execute(
                "INSERT INTO evidence(
                    evidence_id, kind, action_id, run_id, snapshot_ref, object_hash,
                    producer_id, observed_at_ms, schema_version, supersedes_id, availability
                 ) VALUES(?1, 'observation', ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, 'available')",
                params![
                    obs_uuid.to_string(),
                    payload.action_id.map(|id| id.to_string()),
                    tx_run.map(|id| id.to_string()),
                    snapshot_ref,
                    payload.content_hash.as_prefixed_str(),
                    actor_ref,
                    payload.observed_at_ms,
                    i64::from(payload.schema_version),
                ],
            )?;

            let mut obs_ev_payload = json!({
                "evidence_id": obs_uuid,
                "kind": "observation",
                "adapter_id": payload.adapter_id,
                "adapter_provenance": payload.adapter_provenance,
                "producer_id": actor_ref,
                "run_id": tx_run,
                "action_id": payload.action_id,
                "snapshot_ref": snapshot_ref,
                "object_hash": payload.content_hash.as_prefixed_str(),
                "summary": payload.summary,
            });
            if let F008ObsValidation::RawParsed(ref summary) = f008_kind
                && let Some(obj) = obs_ev_payload.as_object_mut()
            {
                obj.insert(String::from("parsed_report"), summary.clone());
            }

            let receipt_id_typed = ReceiptId::from_uuid(id_gen.new_uuid());
            let first_seq = insert_direct_event_and_outbox_tx(
                tx,
                &daemon,
                &consumer_ver,
                now,
                id_gen.new_uuid(),
                &actor_ref,
                &actor_id,
                &cmd_clone,
                receipt_id_typed,
                DirectEventParams {
                    aggregate_type: "evidence",
                    aggregate_id: &obs_uuid.to_string(),
                    aggregate_revision: Revision::new(1),
                    event_ordinal: 0,
                    event_type: "ObservationRecorded",
                    project_id: tx_proj,
                    sensitivity: "project",
                    payload: &obs_ev_payload,
                    outbox_destinations: &["clients"],
                },
            )?;
            let (last_seq, count) = if let F008ObsValidation::SealedBinding {
                ref binding,
                ref expected,
            } = f008_kind
            {
                let expected_bind_seq = next_events_sequence_conn(tx)?;
                let mut authoritative_binding = (**binding).clone();
                authoritative_binding.sealed_cursor = SealedCursor {
                    stream_id: daemon.stream_id.to_string(),
                    sequence: expected_bind_seq,
                };
                let mut bind_ev_payload = json!({
                    "evidence_id": obs_uuid,
                    "binding_id": authoritative_binding.binding_id,
                    "expectation_slot": authoritative_binding.expectation_slot,
                    "expectation_ref": authoritative_binding.expectation_ref,
                    "contract_ref": authoritative_binding.contract_ref,
                    "rule_ids": authoritative_binding.rule_ids,
                    "subject": authoritative_binding.subject,
                    "activation_ref": authoritative_binding.activation_ref,
                    "sealed_cursor": authoritative_binding.sealed_cursor,
                    "run_id": tx_run,
                    "action_id": payload.action_id,
                    "object_hash": payload.content_hash.as_prefixed_str(),
                    "binding": authoritative_binding,
                });
                if let Some(exp) = expected.as_ref()
                    && let Some(obj) = bind_ev_payload.as_object_mut()
                {
                    let _ = obj.insert(String::from("command"), json!(exp.command));
                    let _ = obj.insert(String::from("result_policy"), json!(exp.result_policy));
                }
                let seq_bind = insert_direct_event_and_outbox_tx(
                    tx,
                    &daemon,
                    &consumer_ver,
                    now,
                    id_gen.new_uuid(),
                    &actor_ref,
                    &actor_id,
                    &cmd_clone,
                    receipt_id_typed,
                    DirectEventParams {
                        aggregate_type: "evidence",
                        aggregate_id: &obs_uuid.to_string(),
                        aggregate_revision: Revision::new(1),
                        event_ordinal: 1,
                        event_type: "ExecutionBindingSealed",
                        project_id: tx_proj,
                        sensitivity: "project",
                        payload: &bind_ev_payload,
                        outbox_destinations: &["clients"],
                    },
                )?;
                if u64::try_from(seq_bind).ok() != Some(expected_bind_seq) {
                    return Err(StoreError::InvariantViolation(format!(
                        "séquence ExecutionBindingSealed divergente : attendue {expected_bind_seq}, observée {seq_bind}"
                    )));
                }
                (seq_bind, 2_usize)
            } else {
                (first_seq, 1_usize)
            };
            let receipt = insert_direct_receipt_last_tx(
                tx,
                &daemon,
                retention_days,
                now,
                &actor_id,
                &cmd_clone,
                receipt_id_typed,
                wire_digest,
                obs_uuid,
                Revision::new(1),
                ReceiptState::Completed,
                Some(first_seq),
                Some(last_seq),
                Some(format!("evidence:{obs_uuid}")),
            )?;
            Ok((receipt, true, count))
        });

        if let Some(ref handle) = staged_opt
            && !matches!(tx_res, Ok((_, true, _)))
        {
            release_cas_handle(&store, handle);
        }
        tx_res
    })
    .await
    .map_err(|_| internal_ipc_error("RecordObservation interrompu", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            published_count,
            &[],
        )
        .await;
    }
    Ok(receipt)
}

#[expect(
    clippy::too_many_lines,
    reason = "Validation complète juge service/system sur tous verdicts + contrat + toutes observations/claims + 1 tx atomique"
)]
async fn cmd_record_judgment(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    enforce_worker_channel_strict(session, cmd)?;
    preflight_command_guard(&state.store, cmd).await?;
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
        enum JudgPrep {
            Replayed(CommandReceipt),
            Stage {
                judgment_uuid: Uuid,
                resolved_project: Option<ProjectId>,
                effective_run: Option<RunId>,
                obs_now: TimestampMs,
                truth_evaluation: Option<Value>,
            },
        }
        let artifacts_dir = store.config().artifacts_dir.clone();
        let prep = store.read_snapshot(|conn, _| {
            let daemon = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
            if let Some(replay) = check_direct_replay_tx(
                conn,
                &actor_id,
                &cmd_clone,
                wire_digest,
                daemon.authority_generation,
            )? {
                return Ok(JudgPrep::Replayed(replay.receipt));
            }
            require_trusted_service_or_system_principal_conn(conn, &actor_ref)?;
            let (anchor_proj, run) = verify_observation_or_judgment_anchor_conn(
                conn,
                payload.run_id,
                payload.action_id,
                cmd_clone.project_id,
                allowed.as_ref(),
                true,
            )?;
            let verified = verify_judgment_evidence_inputs_conn(
                conn,
                &artifacts_dir,
                &actor_ref,
                &payload,
                anchor_proj,
                cmd_clone.project_id,
                run,
                daemon.stream_id,
                allowed.as_ref(),
            )?;
            let now = read_monotonic_event_now_conn(conn)?;
            Ok(JudgPrep::Stage {
                judgment_uuid: derive_uuid(cmd_clone.command_id.as_uuid(), "judgment-evidence"),
                resolved_project: verified.project_id,
                effective_run: verified.effective_run,
                obs_now: now,
                truth_evaluation: verified.truth_evaluation,
            })
        })?;

        let (judgment_uuid, resolved_project, effective_run, obs_now, truth_evaluation) = match prep
        {
            JudgPrep::Replayed(r) => return Ok::<_, StoreError>((r, false)),
            JudgPrep::Stage {
                judgment_uuid,
                resolved_project,
                effective_run,
                obs_now,
                truth_evaluation,
            } => (
                judgment_uuid,
                resolved_project,
                effective_run,
                obs_now,
                truth_evaluation,
            ),
        };

        let mut judgment_doc = json!({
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
        if let Some(ref truth) = truth_evaluation
            && let Some(obj) = judgment_doc.as_object_mut()
        {
            obj.insert(String::from("truth_evaluation"), truth.clone());
        }
        let judgment_bytes = canonicalize_to_vec(&judgment_doc)?;
        let staged = stage_cas_handle(
            &store,
            &judgment_bytes,
            "application/json",
            "evidence",
            &judgment_uuid.to_string(),
        )?;
        let staged_tx = staged.clone();
        let id_gen = Arc::clone(&store.config().id_generator);
        let consumer_ver = store.config().consumer_version.clone();
        let retention_days = store.config().default_receipt_retention_days;

        let tx_res = store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let proj_str_opt = resolved_project.map(|p| p.to_string());
            let run_str_opt = effective_run.map(|r| r.to_string());
            let mut extra_freezes = Vec::new();
            if let Some(ref s) = proj_str_opt {
                extra_freezes.push(s.as_str());
            }
            if let Some(ref s) = run_str_opt {
                extra_freezes.push(s.as_str());
            }
            let daemon = check_daemon_guard_conn(tx, &cmd_clone, &extra_freezes)?;
            if let Some(replay) = check_direct_replay_tx(
                tx,
                &actor_id,
                &cmd_clone,
                wire_digest,
                daemon.authority_generation,
            )? {
                return Ok((replay.receipt, false));
            }
            require_trusted_service_or_system_principal_conn(tx, &actor_ref)?;
            let (anchor_tx_proj, tx_run) = verify_observation_or_judgment_anchor_conn(
                tx,
                payload.run_id,
                payload.action_id,
                cmd_clone.project_id,
                allowed.as_ref(),
                true,
            )?;
            let tx_verified = verify_judgment_evidence_inputs_conn(
                tx,
                &artifacts_dir,
                &actor_ref,
                &payload,
                anchor_tx_proj,
                cmd_clone.project_id,
                tx_run,
                daemon.stream_id,
                allowed.as_ref(),
            )?;
            let tx_proj = tx_verified.project_id;
            let tx_effective_run = tx_verified.effective_run;
            if let Some(inferred_rid) = tx_effective_run
                && tx_run != Some(inferred_rid)
            {
                let inferred_run_str = inferred_rid.to_string();
                let _ = check_daemon_guard_conn(tx, &cmd_clone, &[inferred_run_str.as_str()])?;
            }

            let object_hash = tx_publish_cas_handle(
                tx,
                id_gen.as_ref(),
                now,
                daemon.authority_generation,
                &staged_tx,
                "evidence",
                &judgment_uuid.to_string(),
                "object_hash",
            )?;

            let run_text = tx_effective_run.map(|id| id.to_string());
            let action_text = payload.action_id.map(|id| id.to_string());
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
                    obs_now.as_i64(),
                ],
            )?;

            let mut ev_payload = json!({
                "judgment_evidence_id": judgment_uuid,
                "verdict": payload.verdict,
                "snapshot_ref": payload.subject.snapshot_ref.id,
                "claim_ids": payload.claim_ids,
                "observation_ids": payload.observation_ids,
                "reason": payload.reason,
            });
            if let Some(ref truth) = tx_verified.truth_evaluation
                && let Some(obj) = ev_payload.as_object_mut()
            {
                obj.insert(String::from("truth_evaluation"), truth.clone());
            }
            let receipt_id_typed = ReceiptId::from_uuid(id_gen.new_uuid());
            let seq = insert_direct_event_and_outbox_tx(
                tx,
                &daemon,
                &consumer_ver,
                now,
                id_gen.new_uuid(),
                &actor_ref,
                &actor_id,
                &cmd_clone,
                receipt_id_typed,
                DirectEventParams {
                    aggregate_type: "evidence",
                    aggregate_id: &judgment_uuid.to_string(),
                    aggregate_revision: Revision::new(1),
                    event_ordinal: 0,
                    event_type: "ContractualJudgmentRecorded",
                    project_id: tx_proj,
                    sensitivity: "restricted",
                    payload: &ev_payload,
                    outbox_destinations: &["clients"],
                },
            )?;
            let receipt = insert_direct_receipt_last_tx(
                tx,
                &daemon,
                retention_days,
                now,
                &actor_id,
                &cmd_clone,
                receipt_id_typed,
                wire_digest,
                judgment_uuid,
                Revision::new(1),
                ReceiptState::Completed,
                Some(seq),
                Some(seq),
                Some(format!("evidence:{judgment_uuid}")),
            )?;
            Ok((receipt, true))
        });

        match &tx_res {
            Ok((_, true)) => {}
            _ => release_cas_handle(&store, &staged),
        }
        tx_res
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
    preflight_command_guard(&state.store, cmd).await?;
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
    if session
        .allowed_projects
        .as_ref()
        .is_some_and(|set| !set.contains(&project_id))
    {
        return Err(access_denied_projection().with_command_id(cmd.command_id));
    }
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        let was_replayed = store.read_snapshot(|conn, _| {
            let _ = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
            has_command_receipt_conn(conn, &actor_id, cmd_clone.command_id)
        })?;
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
        let receipt = read_committed_receipt_conn(&store, &actor_id, cmd_clone.command_id)?;
        Ok::<_, StoreError>((receipt, !was_replayed))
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
    preflight_command_guard(&state.store, cmd).await?;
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
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        enum RebuildPrep {
            Replayed(CommandReceipt),
            Execute {
                project_id: ProjectId,
                existing_snap: Option<RebuildIndexSnapshotRow>,
                active_rev: Option<Revision>,
            },
        }
        let prep = store.read_snapshot(|conn, _| {
            let daemon = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
            if let Some(replayed) = check_rebuild_index_replay_conn(
                conn,
                &actor_id,
                &cmd_clone,
                &payload,
                allowed.as_ref(),
                daemon.authority_generation,
            )? {
                return Ok(RebuildPrep::Replayed(replayed));
            }
            let (pid, snap, rev) = read_rebuild_index_context_conn(
                conn,
                cmd_clone.project_id,
                payload.snapshot_id.as_deref(),
                allowed.as_ref(),
            )?;
            let pid_str = pid.to_string();
            let _ = check_daemon_guard_conn(conn, &cmd_clone, &[&pid_str])?;
            Ok(RebuildPrep::Execute {
                project_id: pid,
                existing_snap: snap,
                active_rev: rev,
            })
        })?;
        let (project_id, existing_snap, active_rev) = match prep {
            RebuildPrep::Replayed(r) => return Ok::<_, StoreError>((r, false)),
            RebuildPrep::Execute {
                project_id,
                existing_snap,
                active_rev,
            } => (project_id, existing_snap, active_rev),
        };
        let req = build_rebuild_index_request(
            &actor_id,
            &cmd_clone,
            payload,
            project_id,
            existing_snap,
            active_rev,
        )?;
        let _res = store.rebuild_index(req)?;
        let receipt = read_committed_receipt_conn(&store, &actor_id, cmd_clone.command_id)?;
        Ok::<_, StoreError>((receipt, true))
    })
    .await
    .map_err(|_| internal_ipc_error("RebuildIndex interrompu", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            2,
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
            .map(|s| {
                s.parse::<ProjectId>().map_err(|_| {
                    StoreError::StorageCorrupt(String::from("source_snapshots.project_id invalide"))
                })
            })
            .transpose()?
            .ok_or_else(|| StoreError::NotFound(String::from("Snapshot source introuvable")))?;
        if allowed.is_some_and(|set| !set.contains(&parsed)) {
            return Err(StoreError::NotFound(String::from(
                "Snapshot source introuvable",
            )));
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

enum Phase1Result {
    ReplayedCompleted(CommandReceipt),
    Prepared(Box<PreparedIntegrationPublish>),
}

#[expect(
    clippy::too_many_lines,
    reason = "Orchestration atomique PublishIntegration en 3 phases : intention durable in_flight avant Git, CAS Git vérifié, finalisation sous vrai command_id"
)]
async fn cmd_publish_integration(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    preflight_command_guard(&state.store, cmd).await?;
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

    // 1. Phase 1 atomique : contrôle replay + validation candidat/portée/bail + action dispatching + publication in_flight
    let phase1 = tokio::task::spawn_blocking({
        let s = Arc::clone(&store);
        let p = payload.clone();
        let c = cmd_clone.clone();
        let a_id = actor_id.clone();
        let a_ref = actor_ref.clone();
        move || -> Result<Phase1Result, StoreError> {
            let outcome = prepare_and_record_integration_intent_tx(
                &s,
                &c,
                &a_id,
                &a_ref,
                wire_digest,
                &p,
                candidate_id,
                allowed.as_ref(),
            )?;
            match outcome {
                None => {
                    let rec = read_committed_receipt_conn(&s, &a_id, c.command_id)?;
                    Ok(Phase1Result::ReplayedCompleted(rec))
                }
                Some(prep) => Ok(Phase1Result::Prepared(Box::new(prep))),
            }
        }
    })
    .await
    .map_err(|_| {
        internal_ipc_error(
            "Préparation PublishIntegration interrompue",
            Some(cmd.command_id),
        )
    })?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    let prepared = match phase1 {
        Phase1Result::ReplayedCompleted(receipt) => return Ok(receipt),
        Phase1Result::Prepared(prep) => *prep,
    };

    if let Some((stream_id, intent_seq)) = prepared.intent_event_cursor {
        publish_committed_events_ordered(state, stream_id, intent_seq, 1, &[]).await;
    }

    // 2. Phase 2 : exécution CAS réelle sur le dépôt Git + réobservation cible/inventaire post-CAS sous bail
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

    // 3. Phase 3 : finalisation atomique en base + reçu sous vrai cmd.command_id + non-libération bail sur outcome_unknown
    let state_arc = Arc::clone(&state.store);
    let cmd_for_db = cmd_clone;
    let actor_for_db = actor_id;
    let actor_ref_db = actor_ref;

    let finalize_res = tokio::task::spawn_blocking(move || {
        finalize_integration_publish(
            &state_arc,
            &cmd_for_db,
            &actor_for_db,
            &actor_ref_db,
            wire_digest,
            &prepared,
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
    preflight_command_guard(&state.store, cmd).await?;
    let payload: CreateReportSnapshotPayload = decode_command_payload(
        cmd,
        "Charge utile CreateReportSnapshot invalide ou champs inconnus",
    )?;
    let (subject_kind, subject_id, boundary, sections, format) =
        parse_report_snapshot_inputs(cmd, payload)?;

    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let actor_ref = session.actor_ref.clone();
    let client_kind = session.client_kind;
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        let (was_replayed, resolved_project) = store.read_snapshot(|conn, _| {
            let _ = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
            let rep = has_command_receipt_conn(conn, &actor_id, cmd_clone.command_id)?;
            let proj = resolve_and_enforce_report_subject_scope_conn(
                conn,
                &subject_kind,
                &subject_id,
                cmd_clone.project_id,
                allowed.as_ref(),
            )?;
            let proj_str = proj.map(|p| p.to_string());
            let mut extra = Vec::new();
            if let Some(ref ps) = proj_str {
                extra.push(ps.as_str());
            }
            let _ = check_daemon_guard_conn(conn, &cmd_clone, &extra)?;
            Ok((rep, proj))
        })?;
        if !was_replayed {
            let a_ref = actor_ref.clone();
            let a_id = actor_id.clone();
            let c_guard = cmd_clone.clone();
            let extra_proj = resolved_project.map(|p| p.to_string());
            store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                let extra: Vec<&str> = extra_proj.iter().map(String::as_str).collect();
                let _ = check_daemon_guard_conn(tx, &c_guard, &extra)?;
                ensure_active_user_principal_tx(tx, client_kind, &a_ref, &a_id, now)
            })?;
        }
        let res = store.create_report_snapshot(CreateReportSnapshotRequest {
            actor_id,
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
        Ok::<_, StoreError>((res.receipt, !res.replayed))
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

#[expect(
    clippy::too_many_lines,
    reason = "ExportReport atomique : honorant include_evidence_refs, rédaction stricte de secrets, conversion format et 1 tx writer"
)]
async fn cmd_export_report(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    preflight_command_guard(&state.store, cmd).await?;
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
    let actor_ref = session.actor_ref.clone();
    let client_kind = session.client_kind;
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        enum ExpPrep {
            Replayed(CommandReceipt),
            Stage {
                export_id: Uuid,
                report: ReportSnapshotRecord,
                export_bytes: Vec<u8>,
            },
        }
        let artifacts_dir = store.config().artifacts_dir.clone();
        let prep = store.read_snapshot(|conn, _| {
            let daemon = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
            if let Some(replay) = check_direct_replay_tx(
                conn,
                &actor_id,
                &cmd_clone,
                wire_digest,
                daemon.authority_generation,
            )? {
                return Ok(ExpPrep::Replayed(replay.receipt));
            }
            let report = read_report_snapshot_row_conn(conn, report_id)?;
            enforce_target_project_visibility(
                report.project_id,
                cmd_clone.project_id,
                allowed.as_ref(),
                "Rapport scellé introuvable",
            )?;
            let proj_str = report.project_id.map(|p| p.to_string());
            if let Some(ref ps) = proj_str {
                let _ = check_daemon_guard_conn(conn, &cmd_clone, &[ps.as_str()])?;
            }
            let (raw_opt, mut missing_sources) = read_cas_bytes_or_missing_conn(
                conn,
                &artifacts_dir,
                report.content_hash,
                "report_content",
            )?;

            let (evidence_refs, evidence_refs_truncated) = if payload.include_evidence_refs {
                collect_report_evidence_refs_conn(conn, &report)?
            } else {
                (Vec::new(), false)
            };

            let export_id = derive_uuid(cmd_clone.command_id.as_uuid(), "export-report");
            let mut manifest_files = Vec::new();
            let report_payload_str = if let Some(raw_bytes) = raw_opt {
                let converted =
                    redact_and_convert_report_bytes(&report, &raw_bytes, &evidence_refs, format)?;
                let sha = Sha256Digest::from_bytes(&converted);
                manifest_files.push(json!({
                    "path": format!("report-{}.{}", report.report_id, format.as_str()),
                    "media_type": format.media_type(),
                    "byte_length": u64::try_from(converted.len()).unwrap_or(u64::MAX),
                    "sha256": sha.as_prefixed_str(),
                }));
                Some(String::from_utf8_lossy(&converted).into_owned())
            } else {
                None
            };

            missing_sources.sort();
            missing_sources.dedup();

            let export_doc = json!({
                "schema_version": 1,
                "export_id": export_id,
                "kind": "report_export",
                "report_id": report.report_id,
                "format": format.as_str(),
                "as_of_stream_id": report.as_of_stream_id,
                "as_of_sequence": report.as_of_sequence,
                "include_evidence_refs": payload.include_evidence_refs,
                "evidence_refs": evidence_refs,
                "evidence_refs_truncated": evidence_refs_truncated,
                "secrets_redacted": true,
                "manifest_files": manifest_files,
                "missing_sources": missing_sources,
                "report_content": report_payload_str,
            });
            let export_bytes = canonicalize_to_vec(&export_doc)?;
            Ok(ExpPrep::Stage {
                export_id,
                report,
                export_bytes,
            })
        })?;

        let (export_id, report, export_bytes) = match prep {
            ExpPrep::Replayed(r) => return Ok::<_, StoreError>((r, false)),
            ExpPrep::Stage {
                export_id,
                report,
                export_bytes,
            } => (export_id, report, export_bytes),
        };

        let staged = stage_cas_handle(
            &store,
            &export_bytes,
            "application/json",
            "artifact_export",
            &export_id.to_string(),
        )?;
        let staged_tx = staged.clone();
        let id_gen = Arc::clone(&store.config().id_generator);
        let consumer_ver = store.config().consumer_version.clone();
        let retention_days = store.config().default_receipt_retention_days;

        let tx_res = store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let proj_str = report.project_id.map(|p| p.to_string());
            let mut extra = Vec::new();
            if let Some(ref ps) = proj_str {
                extra.push(ps.as_str());
            }
            let daemon = check_daemon_guard_conn(tx, &cmd_clone, &extra)?;
            if let Some(replay) = check_direct_replay_tx(
                tx,
                &actor_id,
                &cmd_clone,
                wire_digest,
                daemon.authority_generation,
            )? {
                return Ok((replay.receipt, false));
            }
            ensure_active_user_principal_tx(tx, client_kind, &actor_ref, &actor_id, now)?;
            let artifact_hash = tx_publish_cas_handle(
                tx,
                id_gen.as_ref(),
                now,
                daemon.authority_generation,
                &staged_tx,
                "artifact_export",
                &export_id.to_string(),
                "export_bundle",
            )?;
            let result_ref = format!("export:{export_id}:{}", artifact_hash.as_prefixed_str());
            let receipt_id = ReceiptId::from_uuid(id_gen.new_uuid());
            let seq = insert_direct_event_and_outbox_tx(
                tx,
                &daemon,
                &consumer_ver,
                now,
                id_gen.new_uuid(),
                &actor_ref,
                &actor_id,
                &cmd_clone,
                receipt_id,
                DirectEventParams {
                    aggregate_type: "artifact_export",
                    aggregate_id: &export_id.to_string(),
                    aggregate_revision: Revision::new(1),
                    event_ordinal: 0,
                    event_type: "ReportExported",
                    project_id: report.project_id,
                    sensitivity: "project",
                    payload: &json!({
                        "export_id": export_id,
                        "report_id": report.report_id,
                        "artifact_hash": artifact_hash.as_prefixed_str(),
                        "format": format.as_str(),
                        "include_evidence_refs": payload.include_evidence_refs,
                    }),
                    outbox_destinations: &["clients"],
                },
            )?;
            let receipt = insert_direct_receipt_last_tx(
                tx,
                &daemon,
                retention_days,
                now,
                &actor_id,
                &cmd_clone,
                receipt_id,
                wire_digest,
                export_id,
                Revision::new(1),
                ReceiptState::Completed,
                Some(seq),
                Some(seq),
                Some(result_ref),
            )?;
            Ok((receipt, true))
        });
        match &tx_res {
            Ok((_, true)) => {}
            _ => release_cas_handle(&store, &staged),
        }
        tx_res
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

#[expect(
    clippy::too_many_lines,
    reason = "ExportBundle atomique : validation format/scope_kind/version/digest + résolution dépendances + rédaction secrets + 1 tx writer"
)]
async fn cmd_export_bundle(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    preflight_command_guard(&state.store, cmd).await?;
    let payload: ExportBundlePayload =
        decode_command_payload(cmd, "Charge utile ExportBundle invalide ou champs inconnus")?;
    if payload.target_ref.id.trim().is_empty() {
        return Err(invalid_cmd(cmd.command_id, "target_ref.id vide"));
    }
    let format = wire_to_store_report_format(payload.format)
        .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;
    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let actor_ref = session.actor_ref.clone();
    let client_kind = session.client_kind;
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        enum BundlePrep {
            Replayed(CommandReceipt),
            Stage {
                export_id: Uuid,
                resolved_project: Option<ProjectId>,
                export_bytes: Vec<u8>,
            },
        }
        let artifacts_dir = store.config().artifacts_dir.clone();
        let prep = store.read_snapshot(|conn, _| {
            let daemon = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
            if let Some(replay) = check_direct_replay_tx(
                conn,
                &actor_id,
                &cmd_clone,
                wire_digest,
                daemon.authority_generation,
            )? {
                return Ok(BundlePrep::Replayed(replay.receipt));
            }
            let (export_id, resolved_project, export_bytes) = build_export_bundle_document_conn(
                conn,
                &artifacts_dir,
                &cmd_clone,
                &payload,
                format,
                allowed.as_ref(),
            )?;
            Ok(BundlePrep::Stage {
                export_id,
                resolved_project,
                export_bytes,
            })
        })?;

        let (export_id, resolved_project, export_bytes) = match prep {
            BundlePrep::Replayed(r) => return Ok::<_, StoreError>((r, false)),
            BundlePrep::Stage {
                export_id,
                resolved_project,
                export_bytes,
            } => (export_id, resolved_project, export_bytes),
        };

        let staged = stage_cas_handle(
            &store,
            &export_bytes,
            "application/json",
            "artifact_export",
            &export_id.to_string(),
        )?;
        let staged_tx = staged.clone();
        let id_gen = Arc::clone(&store.config().id_generator);
        let consumer_ver = store.config().consumer_version.clone();
        let retention_days = store.config().default_receipt_retention_days;

        let tx_res = store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let proj_str = resolved_project.map(|p| p.to_string());
            let mut extra = Vec::new();
            if let Some(ref ps) = proj_str {
                extra.push(ps.as_str());
            }
            let daemon = check_daemon_guard_conn(tx, &cmd_clone, &extra)?;
            if let Some(replay) = check_direct_replay_tx(
                tx,
                &actor_id,
                &cmd_clone,
                wire_digest,
                daemon.authority_generation,
            )? {
                return Ok((replay.receipt, false));
            }
            ensure_active_user_principal_tx(tx, client_kind, &actor_ref, &actor_id, now)?;
            let artifact_hash = tx_publish_cas_handle(
                tx,
                id_gen.as_ref(),
                now,
                daemon.authority_generation,
                &staged_tx,
                "artifact_export",
                &export_id.to_string(),
                "export_bundle",
            )?;
            let result_ref = format!("export:{export_id}:{}", artifact_hash.as_prefixed_str());
            let receipt_id = ReceiptId::from_uuid(id_gen.new_uuid());
            let seq = insert_direct_event_and_outbox_tx(
                tx,
                &daemon,
                &consumer_ver,
                now,
                id_gen.new_uuid(),
                &actor_ref,
                &actor_id,
                &cmd_clone,
                receipt_id,
                DirectEventParams {
                    aggregate_type: "artifact_export",
                    aggregate_id: &export_id.to_string(),
                    aggregate_revision: Revision::new(1),
                    event_ordinal: 0,
                    event_type: "BundleExported",
                    project_id: resolved_project.or(cmd_clone.project_id),
                    sensitivity: "project",
                    payload: &json!({
                        "export_id": export_id,
                        "artifact_hash": artifact_hash.as_prefixed_str(),
                        "format": format.as_str(),
                        "include_dependencies": payload.include_dependencies,
                    }),
                    outbox_destinations: &["clients"],
                },
            )?;
            let receipt = insert_direct_receipt_last_tx(
                tx,
                &daemon,
                retention_days,
                now,
                &actor_id,
                &cmd_clone,
                receipt_id,
                wire_digest,
                export_id,
                Revision::new(1),
                ReceiptState::Completed,
                Some(seq),
                Some(seq),
                Some(result_ref),
            )?;
            Ok((receipt, true))
        });

        match &tx_res {
            Ok((_, true)) => {}
            _ => release_cas_handle(&store, &staged),
        }
        tx_res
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
// Helpers Studio / Scope / Binding
// ============================================================================

pub(super) fn deterministic_version_uuid(registry_version_id: &str) -> Uuid {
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

fn map_version_to_wire(
    v: &RegistryVersionRecord,
    model_policy: Option<RoleModelPolicyProjection>,
) -> RegistryVersionProjection {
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
        model_policy,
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
        && let Ok(mut parsed) = from_json_str_strict::<RegistryBundleDocument>(raw)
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
    if let Ok(mut parsed) = from_json_str_strict::<RegistryBundleDocument>(content) {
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
        && let Ok(parsed) = from_json_str_strict::<RegistryBundleDocument>(raw)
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
        && let Ok(parsed) = from_json_str_strict::<RegistryBundleDocument>(raw)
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

fn resolve_repository_project_ids_conn(
    conn: &Connection,
    repo_id: &str,
) -> Result<Vec<ProjectId>, StoreError> {
    let mut out = BTreeSet::new();
    let mut proj_stmt = conn.prepare("SELECT project_id, repositories_json FROM projects")?;
    let proj_rows = proj_stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    for (pid_raw, repos_json) in proj_rows {
        let pid = pid_raw.parse::<ProjectId>().map_err(|_| {
            StoreError::StorageCorrupt(String::from("projects.project_id invalide en base"))
        })?;
        let repos: Vec<Value> = from_json_str_strict(&repos_json).map_err(|e| {
            StoreError::StorageCorrupt(format!("projects.repositories_json corrompu : {e}"))
        })?;
        if repos
            .iter()
            .any(|item| item.get("repo_id").and_then(Value::as_str) == Some(repo_id))
        {
            out.insert(pid);
        }
    }

    for sql in [
        "SELECT DISTINCT project_id FROM worktrees WHERE repo_id = ?1",
        "SELECT DISTINCT project_id FROM integration_candidates WHERE repo_id = ?1",
    ] {
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt
            .query_map([repo_id], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        for pid_raw in rows {
            let pid = pid_raw.parse::<ProjectId>().map_err(|_| {
                StoreError::StorageCorrupt(String::from("project_id de dépôt corrompu en base"))
            })?;
            out.insert(pid);
        }
    }

    Ok(out.into_iter().collect())
}

fn resolve_studio_scope(
    conn: &Connection,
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
            let repo_id = wire_owner_key
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| StoreError::InvalidArgument {
                    reason: None,
                    message: String::from("scope_owner_key requis pour portée repository"),
                })?;
            let repo_projects = resolve_repository_project_ids_conn(conn, repo_id)?;
            if repo_projects.is_empty() {
                return Err(StoreError::NotFound(String::from(
                    "dépôt de registre introuvable",
                )));
            }
            if let Some(ep) = envelope_project
                && !repo_projects.contains(&ep)
            {
                return Err(StoreError::NotFound(String::from(
                    "dépôt de registre introuvable",
                )));
            }
            if let Some(set) = allowed
                && !repo_projects.iter().any(|p| set.contains(p))
            {
                return Err(StoreError::NotFound(String::from(
                    "dépôt de registre introuvable",
                )));
            }
            repo_id.to_owned()
        }
    };
    Ok((scope_kind, owner_key))
}

pub(super) fn enforce_target_project_visibility(
    target_project: Option<ProjectId>,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    not_found_msg: &str,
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
        (Some(tp), Some(ep), _) if tp != ep => Err(StoreError::NotFound(not_found_msg.to_owned())),
        (Some(tp), _, Some(set)) if !set.contains(&tp) => {
            Err(StoreError::NotFound(not_found_msg.to_owned()))
        }
        (None, Some(_), _) | (None, _, Some(_)) => {
            Err(StoreError::NotFound(not_found_msg.to_owned()))
        }
        _ => Ok(()),
    }
}

fn check_registry_read_visibility(
    conn: &Connection,
    scope_kind: RegistryScopeKind,
    scope_owner_key: &str,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<bool, StoreError> {
    if let Some(ep) = explicit_project
        && allowed.is_some_and(|set| !set.contains(&ep))
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }
    match scope_kind {
        RegistryScopeKind::Project => {
            let pid: ProjectId = scope_owner_key.parse().map_err(|_| {
                StoreError::StorageCorrupt(String::from("scope_owner_key projet invalide en base"))
            })?;
            Ok(explicit_project.is_none_or(|ep| ep == pid)
                && allowed.is_none_or(|set| set.contains(&pid)))
        }
        RegistryScopeKind::Repository => {
            if explicit_project.is_none() && allowed.is_none() {
                return Ok(true);
            }
            let repo_projects = resolve_repository_project_ids_conn(conn, scope_owner_key)?;
            Ok(repo_projects.iter().any(|p| {
                explicit_project.is_none_or(|ep| ep == *p)
                    && allowed.is_none_or(|set| set.contains(p))
            }))
        }
        RegistryScopeKind::Global => Ok(true),
    }
}

fn enforce_registry_read_scope(
    conn: &Connection,
    scope_kind: RegistryScopeKind,
    scope_owner_key: &str,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(), StoreError> {
    if !check_registry_read_visibility(
        conn,
        scope_kind,
        scope_owner_key,
        explicit_project,
        allowed,
    )? {
        return Err(StoreError::NotFound(String::from(
            "entrée de registre introuvable",
        )));
    }
    Ok(())
}

fn enforce_registry_write_scope(
    conn: &Connection,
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
    if scope_kind == RegistryScopeKind::Global && allowed.is_some() {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Modification globale interdite sous portée projet restreinte"),
        });
    }
    if !check_registry_read_visibility(
        conn,
        scope_kind,
        scope_owner_key,
        explicit_project,
        allowed,
    )? {
        return Err(StoreError::NotFound(String::from(
            "entrée de registre introuvable",
        )));
    }
    Ok(())
}

struct StudioDraftRow {
    draft_id: DraftId,
    scope_kind: RegistryScopeKind,
    scope_owner_key: String,
    entry_id: String,
    content_hash: Sha256Digest,
    validation_report_id: Option<Uuid>,
    revision: Revision,
}

fn read_studio_draft_row_conn(
    conn: &Connection,
    kind: StudioEntryKind,
    draft_id: DraftId,
) -> Result<StudioDraftRow, StoreError> {
    let row: Option<(String, String, String, String, Option<String>, i64)> = conn
        .query_row(
            "SELECT scope_kind, scope_owner_key, entry_id, content_hash, validation_report_id, revision
               FROM registry_drafts
              WHERE draft_id = ?1 AND entry_kind = ?2",
            params![draft_id.to_string(), kind.as_str()],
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
    let Some((sk_str, owner, entry_id, hash_str, val_opt, stored_rev)) = row else {
        return Err(StoreError::NotFound(String::from(
            "brouillon de registre introuvable",
        )));
    };
    let draft_revision = u64::try_from(stored_rev).map_err(|_| {
        StoreError::StorageCorrupt(String::from("registry_drafts.revision négative"))
    })?;
    let val_uuid = val_opt
        .as_deref()
        .map(|s| {
            Uuid::parse_str(s).map_err(|_| {
                StoreError::StorageCorrupt(String::from(
                    "registry_drafts.validation_report_id invalide",
                ))
            })
        })
        .transpose()?;
    Ok(StudioDraftRow {
        draft_id,
        scope_kind: parse_registry_scope(&sk_str)?,
        scope_owner_key: owner,
        entry_id,
        content_hash: hash_str.parse().map_err(|_| {
            StoreError::StorageCorrupt(String::from("registry_drafts.content_hash invalide"))
        })?,
        validation_report_id: val_uuid,
        revision: Revision::new(draft_revision),
    })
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
        if !check_registry_read_visibility(conn, sk, &owner, explicit_project, allowed)? {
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
        let rev_u64 = u64::try_from(rev).map_err(|_| {
            StoreError::StorageCorrupt(String::from("registry_drafts.revision négative"))
        })?;
        items.push(RegistrySearchItem {
            id: entry_id,
            draft_id: Some(draft_id),
            version_id: None,
            version: 0,
            namespace: owner,
            status: String::from(st),
            revision: rev_u64,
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
        if !check_registry_read_visibility(conn, sk, &owner, explicit_project, allowed)? {
            continue;
        }
        if let Some(q) = needle
            && !entry_id.to_lowercase().contains(q)
            && !ver_id.to_lowercase().contains(q)
        {
            continue;
        }
        let ver_u32 = u32::try_from(ver_i64).map_err(|_| {
            StoreError::StorageCorrupt(String::from("registry_versions.version hors bornes"))
        })?;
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
        return Err(StoreError::NotFound(String::from(
            "brouillon de registre introuvable",
        )));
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
            return id.parse::<DraftId>().map_err(|_| {
                StoreError::StorageCorrupt(String::from(
                    "registry_drafts.draft_id invalide en base",
                ))
            });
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
    let ver_i64 = i64::try_from(ver).map_err(|_| StoreError::InvalidArgument {
        reason: None,
        message: String::from("numéro de version hors bornes"),
    })?;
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
    found.ok_or_else(|| StoreError::NotFound(String::from("version de registre introuvable")))
}

fn resolve_version_by_uuid_conn(
    conn: &Connection,
    kind: StudioEntryKind,
    vid: RegistryVersionId,
) -> Result<RegistryVersionRecord, StoreError> {
    resolve_version_by_ref_conn(conn, Some(kind), &vid.as_uuid().to_string())
}

fn resolve_version_by_ref_conn(
    conn: &Connection,
    kind_filter: Option<StudioEntryKind>,
    reference: &str,
) -> Result<RegistryVersionRecord, StoreError> {
    let trimmed = reference.trim();
    let kind_str = kind_filter.map(StudioEntryKind::as_str);
    let direct = conn
        .query_row(
            "SELECT registry_version_id, entry_kind, scope_kind, scope_owner_key, entry_id,
                    version, schema_version, content_hash, publication_state, author_principal_id,
                    discovery_receipt_id, evaluation_report_id, published_at_ms
               FROM registry_versions
              WHERE registry_version_id = ?1
                AND (?2 IS NULL OR entry_kind = ?2)",
            params![trimmed, kind_str],
            map_registry_version_row_sql,
        )
        .optional()?;
    if let Some(res) = direct {
        return res;
    }
    if let Ok(target_uuid) = Uuid::parse_str(trimmed) {
        let mut stmt = conn.prepare(
            "SELECT registry_version_id
               FROM registry_versions
              WHERE (?1 IS NULL OR entry_kind = ?1)",
        )?;
        let ids = stmt
            .query_map([kind_str], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(vid) = ids
            .into_iter()
            .find(|id| deterministic_version_uuid(id) == target_uuid)
        {
            return conn.query_row(
                "SELECT registry_version_id, entry_kind, scope_kind, scope_owner_key, entry_id,
                        version, schema_version, content_hash, publication_state,
                        author_principal_id, discovery_receipt_id, evaluation_report_id,
                        published_at_ms
                   FROM registry_versions
                  WHERE registry_version_id = ?1",
                [vid],
                map_registry_version_row_sql,
            )?;
        }
    }
    Err(StoreError::NotFound(String::from(
        "version de registre introuvable",
    )))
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
        let ver_u64 = u64::try_from(version).map_err(|_| {
            StoreError::StorageCorrupt(String::from("registry_versions.version invalide"))
        })?;
        let sv_u32 = u32::try_from(schema_version).map_err(|_| {
            StoreError::StorageCorrupt(String::from("registry_versions.schema_version invalide"))
        })?;
        Ok(RegistryVersionRecord {
            registry_version_id: version_id,
            entry_kind: parse_studio_kind(&entry_kind)?,
            scope_kind: parse_registry_scope(&scope_kind)?,
            scope_owner_key,
            entry_id,
            version: ver_u64,
            schema_version: sv_u32,
            content_hash: content_hash.parse().map_err(|_| {
                StoreError::StorageCorrupt(String::from("registry_versions.content_hash invalide"))
            })?,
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
            discovery_receipt_id: disc_id.parse().map_err(|_| {
                StoreError::StorageCorrupt(String::from(
                    "registry_versions.discovery_receipt_id invalide",
                ))
            })?,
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
            let kind = if subject_kind.starts_with("role") {
                StudioEntryKind::Role
            } else {
                StudioEntryKind::Skill
            };
            let did: DraftId = subject_id.parse().map_err(|_| {
                StoreError::StorageCorrupt(String::from(
                    "evaluation_reports.subject_id DraftId invalide",
                ))
            })?;
            let (sk, owner) = read_draft_scope_conn(conn, kind, did)?;
            enforce_registry_read_scope(conn, sk, &owner, explicit_project, allowed)?;
        }
        "skill_evaluation" => {
            match resolve_version_by_ref_conn(conn, Some(StudioEntryKind::Skill), subject_id) {
                Ok(rec) => {
                    enforce_registry_read_scope(
                        conn,
                        rec.scope_kind,
                        &rec.scope_owner_key,
                        explicit_project,
                        allowed,
                    )?;
                }
                Err(StoreError::NotFound(_)) => {
                    let did: DraftId = subject_id.parse().map_err(|_| {
                        StoreError::StorageCorrupt(String::from(
                            "evaluation_reports.subject_id invalide",
                        ))
                    })?;
                    let (sk, owner) = read_draft_scope_conn(conn, StudioEntryKind::Skill, did)?;
                    enforce_registry_read_scope(conn, sk, &owner, explicit_project, allowed)?;
                }
                Err(err) => return Err(err),
            }
        }
        "role_version" | "skill_version" => {
            let kind = if subject_kind.starts_with("role") {
                StudioEntryKind::Role
            } else {
                StudioEntryKind::Skill
            };
            let rec = resolve_version_by_ref_conn(conn, Some(kind), subject_id)?;
            enforce_registry_read_scope(
                conn,
                rec.scope_kind,
                &rec.scope_owner_key,
                explicit_project,
                allowed,
            )?;
        }
        _ => {
            if explicit_project.is_some() || allowed.is_some() {
                return Err(StoreError::NotFound(String::from(
                    "rapport d'évaluation introuvable",
                )));
            }
        }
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
        .ok_or_else(|| StoreError::NotFound(String::from("version de workflow introuvable")))
    };
    let (l_hash, l_proj) = read_wf(left_ref)?;
    let (r_hash, r_proj) = read_wf(right_ref)?;
    for p_opt in [l_proj, r_proj] {
        let target_pid = p_opt
            .as_deref()
            .map(|s| {
                s.parse::<ProjectId>().map_err(|_| {
                    StoreError::StorageCorrupt(String::from(
                        "workflow_versions.publication_project_id invalide",
                    ))
                })
            })
            .transpose()?;
        enforce_target_project_visibility(
            target_pid,
            explicit_project,
            allowed,
            "version de workflow introuvable",
        )?;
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
        .ok_or_else(|| StoreError::NotFound(String::from("version d'automatisation introuvable")))
    };
    let (l_hash, l_schema, l_sk, l_owner) = read_auto(left_ref)?;
    let (r_hash, r_schema, r_sk, r_owner) = read_auto(right_ref)?;
    enforce_registry_read_scope(
        conn,
        parse_registry_scope(&l_sk)?,
        &l_owner,
        explicit_project,
        allowed,
    )?;
    enforce_registry_read_scope(
        conn,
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
        let pid = pid_str.parse::<ProjectId>().map_err(|_| {
            StoreError::StorageCorrupt(String::from("missions.project_id invalide en base"))
        })?;
        items.push(VersionUsageItem {
            consumer_kind: String::from("mission"),
            consumer_id: id,
            consumer_state: state,
            project_id: Some(pid),
        });
    }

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
        let pid = pid_opt
            .as_deref()
            .map(|s| {
                s.parse::<ProjectId>().map_err(|_| {
                    StoreError::StorageCorrupt(String::from("missions.project_id invalide en base"))
                })
            })
            .transpose()?;
        items.push(VersionUsageItem {
            consumer_kind: String::from("run"),
            consumer_id: id,
            consumer_state: state,
            project_id: pid,
        });
    }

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
        let pid = pid_str.parse::<ProjectId>().map_err(|_| {
            StoreError::StorageCorrupt(String::from("missions.project_id invalide en base"))
        })?;
        items.push(VersionUsageItem {
            consumer_kind: String::from("run"),
            consumer_id: format!("{run_id}:{slot_id}"),
            consumer_state: state,
            project_id: Some(pid),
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
        return Err(StoreError::NotFound(String::from(
            "version de workflow introuvable",
        )));
    };
    let target_pid = p_opt
        .as_deref()
        .map(|s| {
            s.parse::<ProjectId>().map_err(|_| {
                StoreError::StorageCorrupt(String::from(
                    "workflow_versions.publication_project_id invalide",
                ))
            })
        })
        .transpose()?;
    enforce_target_project_visibility(
        target_pid,
        explicit_project,
        allowed,
        "version de workflow introuvable",
    )?;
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
        let pid = pid_str.parse::<ProjectId>().map_err(|_| {
            StoreError::StorageCorrupt(String::from("missions.project_id invalide en base"))
        })?;
        out.push(VersionUsageItem {
            consumer_kind: String::from("run"),
            consumer_id: run_id,
            consumer_state: state,
            project_id: Some(pid),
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
        return Err(StoreError::NotFound(String::from(
            "version d'automatisation introuvable",
        )));
    };
    enforce_registry_read_scope(
        conn,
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
        let pid = pid_str.parse::<ProjectId>().map_err(|_| {
            StoreError::StorageCorrupt(String::from("missions.project_id invalide en base"))
        })?;
        out.push(VersionUsageItem {
            consumer_kind: String::from("automation"),
            consumer_id: run_id,
            consumer_state: state,
            project_id: Some(pid),
        });
    }
    Ok(out)
}

// ============================================================================
// Helpers Liaison Tardive BindRole (F005 / F007)
// ============================================================================

struct BindRunHeader {
    project_id: ProjectId,
    project_state: String,
    mission_id: String,
    mission_state: String,
    workflow_version_id: String,
    definition_hash: Sha256Digest,
    effective_bundle_hash: Sha256Digest,
    state: String,
    revision: Revision,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct BindVersionRef {
    id: String,
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scope: Option<BindRegistryScope>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct BindRegistryScope {
    kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner_id: Option<String>,
}

impl BindRegistryScope {
    fn owner(&self) -> Option<&str> {
        self.owner_id
            .as_deref()
            .or_else(|| (self.kind == "global").then_some("global"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
enum BindWorkflowLevel {
    N,
    #[serde(rename = "N+1")]
    NPlusOne,
    #[serde(rename = "N+2")]
    NPlusTwo,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct BindRegistryVersion {
    #[serde(rename = "registry_version_id")]
    id: String,
    content_hash: Sha256Digest,
    scope: BindRegistryScope,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct BindExecutionVersionPin {
    id: String,
    version: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct BindExecutionVersionsPin {
    compiler: BindExecutionVersionPin,
    evaluator: BindExecutionVersionPin,
    validator_catalog: BindExecutionVersionPin,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum BindRunBinding {
    Bound {
        role: BindRegistryVersion,
        entry_skill: Box<BindRegistryVersion>,
        skills: Vec<BindRegistryVersion>,
        contracts: Vec<BindRegistryVersion>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        execution_versions: Option<Box<BindExecutionVersionsPin>>,
    },
    Unbound {
        level: BindWorkflowLevel,
        capability_ceiling: Vec<String>,
        contract_profile: BindVersionRef,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BindExecutionScope {
    #[expect(dead_code, reason = "Désérialisation stricte du plan engagé")]
    scope_id: String,
    #[expect(dead_code, reason = "Désérialisation stricte du plan engagé")]
    scope_revision: Revision,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BindRunPlan {
    #[expect(dead_code, reason = "Désérialisation stricte du plan engagé")]
    schema_version: u32,
    workflow_version_id: String,
    definition_hash: Sha256Digest,
    mission_id: unleash_domain::MissionId,
    #[expect(dead_code, reason = "Désérialisation stricte du plan engagé")]
    mission_revision: Revision,
    #[expect(dead_code, reason = "Désérialisation stricte du plan engagé")]
    scope_manifest_hash: Sha256Digest,
    #[expect(dead_code, reason = "Désérialisation stricte du plan engagé")]
    scopes: BTreeMap<String, BindExecutionScope>,
    bindings: BTreeMap<String, BindRunBinding>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BindRoleDoc {
    schema_version: String,
    #[serde(rename = "role_id")]
    id: String,
    version: u32,
    #[serde(default)]
    #[expect(
        dead_code,
        reason = "Champ canonique du schéma unleash.role.v1 accepté par deny_unknown_fields"
    )]
    name: Option<String>,
    scope: BindRegistryScope,
    level: Option<BindWorkflowLevel>,
    #[serde(default)]
    #[expect(
        dead_code,
        reason = "Champ canonique du schéma unleash.role.v1 accepté par deny_unknown_fields"
    )]
    objective: Option<String>,
    #[serde(default)]
    #[expect(
        dead_code,
        reason = "Champ canonique du schéma unleash.role.v1 accepté par deny_unknown_fields"
    )]
    responsibilities: Vec<String>,
    entry_skill: BindVersionRef,
    skills: Vec<BindVersionRef>,
    contracts: Vec<BindVersionRef>,
    #[serde(default)]
    #[expect(
        dead_code,
        reason = "Champ canonique du schéma unleash.role.v1 accepté par deny_unknown_fields"
    )]
    model_policy: Option<Value>,
    #[serde(default)]
    requested_capabilities: Vec<String>,
    #[serde(default)]
    #[expect(
        dead_code,
        reason = "Champ canonique du schéma unleash.role.v1 accepté par deny_unknown_fields"
    )]
    permission_constraints: Option<Value>,
    #[serde(default)]
    #[expect(
        dead_code,
        reason = "Champ canonique du schéma unleash.role.v1 accepté par deny_unknown_fields"
    )]
    context_policy: Option<Value>,
    #[serde(default)]
    #[expect(
        dead_code,
        reason = "Champ canonique du schéma unleash.role.v1 accepté par deny_unknown_fields"
    )]
    scope_policy: Option<Value>,
    #[serde(default)]
    #[expect(
        dead_code,
        reason = "Champ canonique du schéma unleash.role.v1 accepté par deny_unknown_fields"
    )]
    provenance: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BindSkillContractDoc {
    contract_id: String,
    version: u32,
    #[serde(default)]
    rules: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BindSkillDoc {
    schema_version: String,
    skill_id: String,
    version: u32,
    scope: Value,
    name: String,
    description: String,
    instructions: String,
    input_schema: Value,
    output_schema: Value,
    #[serde(default)]
    requested_capabilities: Vec<String>,
    #[serde(default)]
    tools: Vec<Value>,
    #[serde(default)]
    resources: Vec<Value>,
    acl: Value,
    evaluation_policy: Value,
    contract: BindSkillContractDoc,
    provenance: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BindProfileRequiredRule {
    id: String,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BindContractProfileDoc {
    schema_version: String,
    profile_id: String,
    version: u32,
    canonicalization: String,
    #[serde(default)]
    allowed_extension_validators: Vec<String>,
    input_schema_sha256: String,
    output_schema_sha256: String,
    #[serde(default)]
    required_rules: Vec<BindProfileRequiredRule>,
    execution_versions: BindExecutionVersionsPin,
}

struct PreparedBindPlan {
    slot_nodes: Vec<String>,
    role_ref: BindVersionRef,
    role: BindRegistryVersion,
    entry_skill: BindRegistryVersion,
    skills: Vec<BindRegistryVersion>,
    contracts: Vec<BindRegistryVersion>,
    bytes: Vec<u8>,
    bound_versions_hash: Sha256Digest,
}

fn load_bind_run_header_conn(
    conn: &Connection,
    run_id: RunId,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<BindRunHeader, StoreError> {
    if let Some(ep) = explicit_project
        && allowed.is_some_and(|set| !set.contains(&ep))
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }
    let row: Option<(
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        i64,
    )> = conn
        .query_row(
            "SELECT m.project_id, p.state, r.mission_id, m.state, r.workflow_version_id,
                    wv.content_hash, r.effective_bundle_hash, r.state, r.revision
               FROM workflow_runs r
               JOIN missions m ON m.mission_id = r.mission_id
               JOIN projects p ON p.project_id = m.project_id
               JOIN workflow_versions wv ON wv.workflow_version_id = r.workflow_version_id
              WHERE r.run_id = ?1",
            [run_id.to_string()],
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
                ))
            },
        )
        .optional()?;
    let Some((
        project_str,
        project_state,
        mission_id,
        mission_state,
        workflow_version_id,
        def_hash_str,
        bundle_hash_str,
        state,
        raw_revision,
    )) = row
    else {
        return Err(StoreError::NotFound(String::from(
            "run de workflow introuvable",
        )));
    };
    let project_id: ProjectId = project_str.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("missions.project_id invalide en base"))
    })?;
    enforce_target_project_visibility(
        Some(project_id),
        explicit_project,
        allowed,
        "run de workflow introuvable",
    )?;
    let rev_val = u64::try_from(raw_revision)
        .map_err(|_| StoreError::StorageCorrupt(String::from("workflow_runs.revision négative")))?;
    let def_hash: Sha256Digest = def_hash_str.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("workflow_versions.content_hash invalide"))
    })?;
    let bundle_hash: Sha256Digest = bundle_hash_str.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("workflow_runs.effective_bundle_hash invalide"))
    })?;
    Ok(BindRunHeader {
        project_id,
        project_state,
        mission_id,
        mission_state,
        workflow_version_id,
        definition_hash: def_hash,
        effective_bundle_hash: bundle_hash,
        state,
        revision: Revision::new(rev_val),
    })
}

fn check_bind_run_mutable(
    header: &BindRunHeader,
    expected_revision: Revision,
    command_id: CommandId,
) -> Result<(), StoreError> {
    if header.project_state != "active"
        || !matches!(header.mission_state.as_str(), "ready" | "active")
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            message: String::from("projet ou mission inactif : liaison tardive interdite"),
        });
    }
    if matches!(
        header.state.as_str(),
        "cancelling" | "succeeded" | "failed" | "cancelled"
    ) {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            message: String::from("run terminal ou en annulation : liaison tardive interdite"),
        });
    }
    if header.revision != expected_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: header.revision,
            expected_revision,
            command_id: Some(command_id),
        });
    }
    Ok(())
}

fn ensure_bind_slot_virgin_conn(
    conn: &Connection,
    run_id: RunId,
    slot_id: &str,
    slot_nodes: &[String],
) -> Result<(), StoreError> {
    let run_str = run_id.to_string();
    let already_bound: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM registry_bindings WHERE run_id = ?1 AND slot_id = ?2)",
        params![run_str, slot_id],
        |row| row.get(0),
    )?;
    if already_bound {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::BindingAlreadyEngaged),
            message: String::from("emplacement late déjà lié sur ce run"),
        });
    }
    for node_id in slot_nodes {
        let activated: bool = conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM step_instances WHERE run_id = ?1 AND definition_node_id = ?2
             )",
            params![run_str, node_id],
            |row| row.get(0),
        )?;
        if activated {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::BindingAlreadyEngaged),
                message: String::from("emplacement late déjà activé par une étape"),
            });
        }
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Validation complète liaison tardive BindRole avant stage CAS et transaction writer"
)]
#[expect(
    clippy::too_many_lines,
    reason = "Résolution de rôle, skills, contrats, profil contractuel v1 et hash bound_versions_hash"
)]
fn prepare_late_binding_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    daemon: &DaemonGuardContext,
    now: TimestampMs,
    cmd: &CommandEnvelope,
    payload: &BindRolePayload,
    run_id: RunId,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<PreparedBindPlan, StoreError> {
    let header = load_bind_run_header_conn(conn, run_id, cmd.project_id, allowed)?;
    let proj_str = header.project_id.to_string();
    let run_str = run_id.to_string();
    let _ = check_daemon_guard_conn(conn, cmd, &[&proj_str, &run_str])?;
    if daemon.mode_str != "ready" {
        return Err(StoreError::RecoveryInProgress(String::from(
            "la liaison tardive exige un daemon prêt",
        )));
    }
    check_bind_run_mutable(&header, cmd.expected_revision, cmd.command_id)?;

    let has_bundle_ref: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM object_references
             WHERE owner_kind = 'workflow_run' AND owner_id = ?1
               AND source_field = 'effective_bundle_hash'
               AND object_hash = ?2 AND state = 'live'
         )",
        params![run_str, header.effective_bundle_hash.as_prefixed_str()],
        |r| r.get(0),
    )?;
    if !has_bundle_ref {
        return Err(StoreError::EvidenceUnavailable(String::from(
            "manifeste effective_bundle_hash du run indisponible",
        )));
    }
    let plan_bytes =
        read_verified_cas_bytes_conn(conn, artifacts_dir, header.effective_bundle_hash)?;
    let plan: BindRunPlan = serde_json::from_slice(&plan_bytes).map_err(|e| {
        StoreError::StorageCorrupt(format!("effective_bundle_hash JSON corrompu : {e}"))
    })?;
    if plan.mission_id.to_string() != header.mission_id
        || plan.workflow_version_id != header.workflow_version_id
        || plan.definition_hash != header.definition_hash
    {
        return Err(StoreError::StorageCorrupt(String::from(
            "manifeste effective_bundle_hash incohérent avec le run",
        )));
    }

    let (slot_level, ceiling, contract_profile) = match plan.bindings.get(&payload.slot_id) {
        Some(BindRunBinding::Unbound {
            level,
            capability_ceiling,
            contract_profile,
        }) => (level, capability_ceiling, contract_profile),
        Some(BindRunBinding::Bound { .. }) => {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::BindingAlreadyEngaged),
                message: String::from("emplacement déjà fixé dans le plan du run"),
            });
        }
        None => {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: String::from("emplacement slot_id inconnu dans le workflow"),
            });
        }
    };

    ensure_bind_slot_virgin_conn(conn, run_id, &payload.slot_id, &[])?;
    let def_bytes = read_verified_cas_bytes_conn(conn, artifacts_dir, header.definition_hash)?;
    let def: Value = serde_json::from_slice(&def_bytes).map_err(|e| {
        StoreError::StorageCorrupt(format!("définition workflow JSON corrompue : {e}"))
    })?;
    let slot_nodes = task_nodes_for_slot(&def, &payload.slot_id);
    ensure_bind_slot_virgin_conn(conn, run_id, &payload.slot_id, &slot_nodes)?;

    let role_ver_ref = resolve_bind_role_ref_conn(conn, header.project_id, payload, allowed)?;

    let role_ver =
        resolve_bind_registry_version_conn(conn, header.project_id, "role", &role_ver_ref)?;
    if let Some(vid) = payload.role_version_id
        && deterministic_version_uuid(&role_ver.id) != vid.as_uuid()
        && role_ver.id != vid.as_uuid().to_string()
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: String::from("role_version_id diverge de role_ref"),
        });
    }

    if let Some(ref disc_id) = payload.discovery_receipt_id {
        verify_bind_discovery_receipt_conn(
            conn,
            artifacts_dir,
            daemon,
            now,
            cmd.command_id,
            disc_id,
            header.project_id,
            &role_ver_ref,
            &role_ver,
            &payload.slot_id,
        )?;
    }

    let role_bytes = read_verified_cas_bytes_conn(conn, artifacts_dir, role_ver.content_hash)?;
    let role_doc: BindRoleDoc = serde_json::from_slice(&role_bytes)
        .map_err(|e| StoreError::StorageCorrupt(format!("document de rôle CAS corrompu : {e}")))?;
    if role_doc.schema_version != "unleash.role.v1"
        || role_doc.id != role_ver_ref.id
        || role_doc.version != role_ver_ref.version
        || role_doc.scope.kind != role_ver.scope.kind
        || role_doc.scope.owner() != role_ver.scope.owner()
        || role_doc.contracts.is_empty()
        || !role_doc.skills.contains(&role_doc.entry_skill)
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::IncompatibleRole),
            message: String::from("le contenu du rôle publié diverge de ses coordonnées"),
        });
    }

    let skills = role_doc
        .skills
        .iter()
        .map(|r| resolve_bind_registry_version_conn(conn, header.project_id, "skill", r))
        .collect::<Result<Vec<_>, _>>()?;
    let entry_skill = resolve_bind_registry_version_conn(
        conn,
        header.project_id,
        "skill",
        &role_doc.entry_skill,
    )?;
    let contracts = role_doc
        .contracts
        .iter()
        .map(|r| resolve_bind_registry_version_conn(conn, header.project_id, "contract", r))
        .collect::<Result<Vec<_>, _>>()?;

    for skill_uuid in &payload.skill_version_ids {
        let rec = resolve_version_by_uuid_conn(conn, StudioEntryKind::Skill, *skill_uuid)?;
        enforce_registry_read_scope(
            conn,
            rec.scope_kind,
            &rec.scope_owner_key,
            Some(header.project_id),
            allowed,
        )?;
        if rec.publication_state == PublicationState::Revoked {
            return Err(StoreError::CapabilityDenied {
                reason: ReasonCode::DefinitionRevoked,
                message: String::from("version de skill révoquée"),
            });
        }
        if !skills.iter().any(|s| s.id == rec.registry_version_id) {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: String::from("skill_version_ids hors des dépendances du rôle"),
            });
        }
    }

    let execution_versions = verify_late_slot_compatibility_conn(
        conn,
        artifacts_dir,
        header.project_id,
        (slot_level, ceiling, contract_profile),
        (&role_doc, &entry_skill, &skills, &contracts),
    )?;

    let binding = BindRunBinding::Bound {
        role: role_ver.clone(),
        entry_skill: Box::new(entry_skill.clone()),
        skills: skills.clone(),
        contracts: contracts.clone(),
        execution_versions: Some(Box::new(execution_versions)),
    };
    let bytes = canonicalize_to_vec(&binding)?;
    let bound_versions_hash = Sha256Digest::from_bytes(&bytes);
    if let Some(exp_hash) = payload.bound_versions_hash
        && exp_hash != bound_versions_hash
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::PublicationConflict),
            message: String::from("bound_versions_hash diverge des versions résolues"),
        });
    }

    Ok(PreparedBindPlan {
        slot_nodes,
        role_ref: role_ver_ref,
        role: role_ver,
        entry_skill,
        skills,
        contracts,
        bytes,
        bound_versions_hash,
    })
}

fn resolve_bind_role_ref_conn(
    conn: &Connection,
    project_id: ProjectId,
    payload: &BindRolePayload,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<BindVersionRef, StoreError> {
    if let Some(ref role_ref) = payload.role_ref {
        if role_ref.id.trim().is_empty() || role_ref.version == 0 {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: String::from("role_ref.id et version >= 1 requis"),
            });
        }
        let scope_kind = match role_ref.scope.kind {
            ScopeKind::Global => "global",
            ScopeKind::Project => "project",
            ScopeKind::Repository => "repository",
            _ => {
                return Err(StoreError::InvalidArgument {
                    reason: None,
                    message: String::from("portée role_ref invalide"),
                });
            }
        };
        let sk = parse_registry_scope(scope_kind)?;
        let owner_id = if sk == RegistryScopeKind::Global {
            String::from("global")
        } else {
            role_ref.scope.owner_id.clone()
        };
        enforce_registry_read_scope(conn, sk, &owner_id, Some(project_id), allowed)?;
        return Ok(BindVersionRef {
            id: role_ref.id.clone(),
            version: role_ref.version,
            scope: Some(BindRegistryScope {
                kind: String::from(scope_kind),
                owner_id: (scope_kind != "global").then_some(role_ref.scope.owner_id.clone()),
            }),
        });
    }
    if let Some(vid) = payload.role_version_id {
        let rec = resolve_version_by_uuid_conn(conn, StudioEntryKind::Role, vid)?;
        enforce_registry_read_scope(
            conn,
            rec.scope_kind,
            &rec.scope_owner_key,
            Some(project_id),
            allowed,
        )?;
        let ver_u32 = u32::try_from(rec.version).map_err(|_| {
            StoreError::StorageCorrupt(String::from("registry_versions.version hors bornes"))
        })?;
        return Ok(BindVersionRef {
            id: rec.entry_id,
            version: ver_u32,
            scope: Some(BindRegistryScope {
                kind: rec.scope_kind.as_str().to_owned(),
                owner_id: (rec.scope_kind != RegistryScopeKind::Global)
                    .then_some(rec.scope_owner_key),
            }),
        });
    }
    Err(StoreError::InvalidArgument {
        reason: None,
        message: String::from("role_ref ou role_version_id requis pour BindRole"),
    })
}

fn resolve_bind_registry_version_conn(
    conn: &Connection,
    project: ProjectId,
    kind: &str,
    reference: &BindVersionRef,
) -> Result<BindRegistryVersion, StoreError> {
    let req_kind = reference.scope.as_ref().map(|s| s.kind.as_str());
    let req_owner = reference.scope.as_ref().and_then(BindRegistryScope::owner);
    if reference.id.trim().is_empty()
        || reference.version == 0
        || (req_kind.is_some() && req_owner.is_none())
    {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: String::from("référence de version de registre invalide"),
        });
    }
    let version_i64 = i64::from(reference.version);
    let mut stmt = conn.prepare(
        "SELECT v.registry_version_id, v.content_hash, v.scope_kind, v.scope_owner_key, v.publication_state
           FROM registry_versions v
           JOIN object_records o ON o.object_hash = v.content_hash AND o.state = 'live'
           JOIN object_references rr ON rr.object_hash = o.object_hash
             AND rr.owner_kind = 'registry_version' AND rr.owner_id = v.registry_version_id
             AND rr.source_field = 'content_hash' AND rr.state = 'live'
          WHERE v.entry_kind = ?1 AND v.entry_id = ?2 AND v.version = ?3
            AND ((v.scope_kind = 'global' AND v.scope_owner_key = 'global')
                 OR (v.scope_kind = 'project' AND v.scope_owner_key = ?4))
            AND (?5 IS NULL OR (v.scope_kind = ?5 AND v.scope_owner_key = ?6))
          LIMIT 2",
    )?;
    let rows = stmt
        .query_map(
            params![
                kind,
                reference.id,
                version_i64,
                project.to_string(),
                req_kind,
                req_owner
            ],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    let [(id, hash_str, scope_kind, scope_owner, pub_state)] = rows.as_slice() else {
        return Err(StoreError::EvidenceUnavailable(String::from(
            "version publiée requise absente ou ambiguë",
        )));
    };
    if pub_state == "revoked" {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::DefinitionRevoked,
            message: String::from("version de registre révoquée"),
        });
    }
    if pub_state != "published" {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::IncompatibleRole),
            message: String::from("la liaison tardive exige une version publiée"),
        });
    }
    let content_hash: Sha256Digest = hash_str.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("registry_versions.content_hash invalide"))
    })?;
    Ok(BindRegistryVersion {
        id: id.clone(),
        content_hash,
        scope: BindRegistryScope {
            kind: scope_kind.clone(),
            owner_id: (scope_kind != "global").then(|| scope_owner.clone()),
        },
    })
}

fn verify_late_slot_compatibility_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    project_id: ProjectId,
    (slot_level, ceiling, contract_profile): (&BindWorkflowLevel, &[String], &BindVersionRef),
    (role_doc, entry_skill, skills, contracts): (
        &BindRoleDoc,
        &BindRegistryVersion,
        &[BindRegistryVersion],
        &[BindRegistryVersion],
    ),
) -> Result<BindExecutionVersionsPin, StoreError> {
    if role_doc.level.as_ref() != Some(slot_level) {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::IncompatibleRole),
            message: String::from("le niveau du rôle candidat ne correspond pas au slot late"),
        });
    }
    let allowed_caps: BTreeSet<&str> = ceiling.iter().map(String::as_str).collect();
    for cap in &role_doc.requested_capabilities {
        if !allowed_caps.contains(cap.as_str()) {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::IncompatibleRole),
                message: String::from("capacité du rôle supérieure au plafond du slot"),
            });
        }
    }
    for skill in skills {
        let skill_doc = load_verified_bind_skill_doc(conn, artifacts_dir, skill)?;
        for cap in &skill_doc.requested_capabilities {
            if !allowed_caps.contains(cap.as_str()) {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::IncompatibleRole),
                    message: String::from("capacité de skill supérieure au plafond du slot"),
                });
            }
        }
    }
    for c in contracts {
        let _ = read_verified_cas_bytes_conn(conn, artifacts_dir, c.content_hash)?;
    }

    let profile_ver =
        resolve_bind_registry_version_conn(conn, project_id, "contract", contract_profile)?;
    let profile_bytes =
        read_verified_cas_bytes_conn(conn, artifacts_dir, profile_ver.content_hash)?;
    let profile: BindContractProfileDoc =
        serde_json::from_slice(&profile_bytes).map_err(|_| StoreError::ContractViolation {
            reason: Some(ReasonCode::IncompatibleRole),
            message: String::from("profil contractuel de slot illisible"),
        })?;
    let versions_ok = !profile.execution_versions.compiler.id.trim().is_empty()
        && profile.execution_versions.compiler.version >= 1
        && !profile.execution_versions.evaluator.id.trim().is_empty()
        && profile.execution_versions.evaluator.version >= 1
        && !profile
            .execution_versions
            .validator_catalog
            .id
            .trim()
            .is_empty()
        && profile.execution_versions.validator_catalog.version >= 1;
    if profile.schema_version != "unleash.contract-profile.v1"
        || profile.canonicalization != "RFC8785"
        || profile.profile_id != contract_profile.id
        || profile.version != contract_profile.version
        || profile.required_rules.is_empty()
        || profile.required_rules.len() > 128
        || !versions_ok
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::IncompatibleRole),
            message: String::from("profil contractuel late slot non pris en charge"),
        });
    }
    let entry_doc = load_verified_bind_skill_doc(conn, artifacts_dir, entry_skill)?;
    if canonical_sha256(&entry_doc.input_schema)?.hex() != profile.input_schema_sha256
        || canonical_sha256(&entry_doc.output_schema)?.hex() != profile.output_schema_sha256
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::IncompatibleRole),
            message: String::from(
                "schéma d'entrée/sortie du skill d'entrée diverge du profil contractuel",
            ),
        });
    }
    verify_bind_skill_contract_rules(&profile, &entry_doc.contract.rules)?;
    Ok(profile.execution_versions)
}

fn load_verified_bind_skill_doc(
    conn: &Connection,
    artifacts_dir: &Path,
    skill: &BindRegistryVersion,
) -> Result<BindSkillDoc, StoreError> {
    let coords: Option<(String, i64)> = conn
        .query_row(
            "SELECT entry_id, version FROM registry_versions
              WHERE registry_version_id = ?1 AND entry_kind = 'skill'",
            [&skill.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((entry_id, raw_version)) = coords else {
        return Err(StoreError::EvidenceUnavailable(String::from(
            "version de skill indisponible",
        )));
    };
    let entry_version = u32::try_from(raw_version).map_err(|_| {
        StoreError::StorageCorrupt(String::from("registry_versions.version skill invalide"))
    })?;
    let bytes = read_verified_cas_bytes_conn(conn, artifacts_dir, skill.content_hash)?;
    let doc: BindSkillDoc =
        serde_json::from_slice(&bytes).map_err(|_| StoreError::ContractViolation {
            reason: Some(ReasonCode::IncompatibleRole),
            message: String::from("document skill candidat non conforme au schéma"),
        })?;
    if doc.schema_version != "unleash.skill.v1"
        || doc.skill_id != entry_id
        || doc.version != entry_version
        || doc.name.trim().is_empty()
        || doc.description.trim().is_empty()
        || doc.instructions.trim().is_empty()
        || doc.contract.contract_id.trim().is_empty()
        || doc.contract.version == 0
        || !doc.scope.is_object()
        || !doc.acl.is_object()
        || !doc.evaluation_policy.is_object()
        || !doc.provenance.is_object()
        || doc.tools.len() > 64
        || doc.resources.len() > 128
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::IncompatibleRole),
            message: String::from("document skill candidat incompatible avec son identité"),
        });
    }
    Ok(doc)
}

fn verify_bind_skill_contract_rules(
    profile: &BindContractProfileDoc,
    rules: &[Value],
) -> Result<(), StoreError> {
    if rules.is_empty() || rules.len() > 128 {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::IncompatibleRole),
            message: String::from("nombre de règles contractuelles du skill hors bornes 1..=128"),
        });
    }
    let mut seen_ids = BTreeSet::new();
    for rule in rules {
        let Some(rule_id) = rule
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty())
        else {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::IncompatibleRole),
                message: String::from("règle contractuelle sans identifiant"),
            });
        };
        if !seen_ids.insert(rule_id) {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::IncompatibleRole),
                message: String::from("identifiant de règle contractuelle en double"),
            });
        }
    }
    let mut required_ids = BTreeSet::new();
    for req_rule in &profile.required_rules {
        let req_id = req_rule.id.as_str();
        if !required_ids.insert(req_id) {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::IncompatibleRole),
                message: String::from("règle requise dupliquée dans le profil"),
            });
        }
        let Some(candidate_rule) = rules
            .iter()
            .find(|rule| rule.get("id").and_then(Value::as_str) == Some(req_id))
        else {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::IncompatibleRole),
                message: String::from("règle contractuelle requise absente"),
            });
        };
        if canonical_sha256(candidate_rule)?.hex() != req_rule.sha256 {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::IncompatibleRole),
                message: String::from("empreinte d'une règle contractuelle diverge du profil"),
            });
        }
    }
    for rule in rules {
        let rule_id = rule.get("id").and_then(Value::as_str).unwrap_or_default();
        if required_ids.contains(rule_id) {
            continue;
        }
        let severity_ok = rule.get("severity").and_then(Value::as_str) == Some("required");
        let on_unknown_ok = matches!(
            rule.get("on_unknown").and_then(Value::as_str),
            Some("block" | "fail")
        );
        let validator_ok = rule
            .get("validator")
            .and_then(Value::as_str)
            .is_some_and(|v| {
                profile
                    .allowed_extension_validators
                    .iter()
                    .any(|allowed| allowed == v)
            });
        if !severity_ok || !validator_ok || !on_unknown_ok {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::IncompatibleRole),
                message: String::from("règle d'extension interdite par le profil du slot"),
            });
        }
    }
    Ok(())
}

fn verify_bind_versions_live_tx(
    conn: &Connection,
    prepared: &PreparedBindPlan,
) -> Result<(), StoreError> {
    for ver in std::iter::once(&prepared.role)
        .chain(std::iter::once(&prepared.entry_skill))
        .chain(&prepared.skills)
        .chain(&prepared.contracts)
    {
        let row: Option<(String, String)> = conn
            .query_row(
                "SELECT publication_state, content_hash
                   FROM registry_versions
                  WHERE registry_version_id = ?1",
                [&ver.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((state, hash)) = row else {
            return Err(StoreError::EvidenceUnavailable(String::from(
                "version référencée par le binding introuvable",
            )));
        };
        if state == "revoked" {
            return Err(StoreError::CapabilityDenied {
                reason: ReasonCode::DefinitionRevoked,
                message: String::from("version de registre révoquée"),
            });
        }
        if state != "published" || hash != ver.content_hash.as_prefixed_str() {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::IncompatibleRole),
                message: String::from("version de registre modifiée ou non publiée"),
            });
        }
    }
    Ok(())
}

type BindDiscoveryReceiptRow = (
    String,
    String,
    String,
    Option<String>,
    Option<i64>,
    Option<String>,
);

#[expect(
    clippy::too_many_arguments,
    reason = "Validation complète discovery_receipt_id avant engagement de BindRole"
)]
fn verify_bind_discovery_receipt_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    daemon: &DaemonGuardContext,
    now: TimestampMs,
    command_id: CommandId,
    disc_id: &str,
    project_id: ProjectId,
    role_ref: &BindVersionRef,
    role_ver: &BindRegistryVersion,
    slot_id: &str,
) -> Result<(), StoreError> {
    let trimmed = disc_id.trim();
    if trimmed.is_empty() {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DiscoveryRequired),
            message: String::from("discovery_receipt_id invalide"),
        });
    }
    let row: Option<BindDiscoveryReceiptRow> = conn
        .query_row(
            "SELECT r.authority_generation, r.decision, r.content_hash,
                    d.project_id, d.valid_until_ms, q.project_id
               FROM discovery_receipts r
               LEFT JOIN discovery_receipt_details d
                 ON d.discovery_receipt_id = r.discovery_receipt_id
               LEFT JOIN discovery_queries q
                 ON q.query_id = d.query_id
              WHERE r.discovery_receipt_id = ?1",
            [trimmed],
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
    let Some((gen_str, decision, hash_str, detail_proj, valid_until, query_proj)) = row else {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DiscoveryRequired),
            message: String::from("reçu de découverte F009 absent pour BindRole"),
        });
    };
    let rec_gen: AuthorityGeneration = gen_str.parse()?;
    if rec_gen != daemon.authority_generation {
        return Err(StoreError::StaleAuthorityGeneration {
            expected: daemon.authority_generation,
            actual: rec_gen,
            command_id: Some(command_id),
        });
    }
    if !matches!(decision.as_str(), "create" | "proceed" | "reuse") {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DiscoveryRequired),
            message: String::from("décision de découverte non favorable pour BindRole"),
        });
    }
    let (Some(d_proj), Some(until)) = (detail_proj, valid_until) else {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DiscoveryRequired),
            message: String::from("détails du reçu de découverte incomplets"),
        });
    };
    let parsed_proj: ProjectId = d_proj.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from(
            "discovery_receipt_details.project_id invalide",
        ))
    })?;
    if parsed_proj != project_id || until < now.as_i64() {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DiscoveryRequired),
            message: String::from("reçu de découverte expiré ou hors projet"),
        });
    }
    if let Some(qp_raw) = query_proj {
        let qp: ProjectId = qp_raw.parse().map_err(|_| {
            StoreError::StorageCorrupt(String::from("discovery_queries.project_id invalide"))
        })?;
        if qp != project_id {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::DiscoveryRequired),
                message: String::from("requête de découverte F009 hors projet cible"),
            });
        }
    }
    if role_ver.scope.kind == "project"
        && role_ver.scope.owner() != Some(project_id.to_string().as_str())
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DiscoveryRequired),
            message: String::from("portée du rôle incompatible avec le projet du reçu"),
        });
    }
    let content_hash: Sha256Digest = hash_str.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("discovery_receipts.content_hash invalide"))
    })?;
    let bytes = read_verified_cas_bytes_conn(conn, artifacts_dir, content_hash)?;
    let doc: Value = serde_json::from_slice(&bytes).map_err(|e| {
        StoreError::StorageCorrupt(format!("contenu JSON du reçu de découverte corrompu : {e}"))
    })?;
    verify_bind_discovery_cas_doc(
        &doc, trimmed, &decision, project_id, role_ref, role_ver, slot_id,
    )?;
    verify_bind_discovery_uses_conn(conn, trimmed, project_id, role_ref, role_ver, slot_id)
}

fn verify_bind_discovery_cas_doc(
    doc: &Value,
    receipt_id: &str,
    decision: &str,
    project_id: ProjectId,
    role_ref: &BindVersionRef,
    role_ver: &BindRegistryVersion,
    slot_id: &str,
) -> Result<(), StoreError> {
    let Some(obj) = doc.as_object() else {
        return Err(StoreError::StorageCorrupt(String::from(
            "document CAS de découverte non objet JSON",
        )));
    };
    let proj_str = project_id.to_string();

    if let Some(cas_rid) = obj.get("receipt_id").and_then(Value::as_str)
        && cas_rid != receipt_id
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DiscoveryRequired),
            message: String::from("receipt_id du reçu CAS diverge de discovery_receipt_id"),
        });
    }
    if let Some(cas_dec) = obj.get("decision").and_then(Value::as_str)
        && cas_dec != decision
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DiscoveryRequired),
            message: String::from("décision du reçu CAS diverge de discovery_receipts.decision"),
        });
    }
    if let Some(fresh) = obj.get("freshness").and_then(Value::as_str)
        && fresh != "valid"
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DiscoveryRequired),
            message: String::from("reçu de découverte F009 non frais (freshness != valid)"),
        });
    }
    let scope_ref = obj
        .get("validation_basis")
        .and_then(|v| v.get("scope_ref"))
        .and_then(Value::as_str)
        .or_else(|| obj.get("project_id").and_then(Value::as_str));
    if let Some(sr) = scope_ref
        && sr != proj_str
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DiscoveryRequired),
            message: String::from("scope_ref du reçu de découverte diverge du projet cible"),
        });
    }
    if let Some(scope_obj) = obj.get("scope").and_then(Value::as_object) {
        let kind_ok = scope_obj
            .get("kind")
            .and_then(Value::as_str)
            .is_some_and(|k| k == role_ver.scope.kind);
        let owner_ok = match scope_obj.get("owner_id") {
            Some(Value::String(owner)) => role_ver.scope.owner() == Some(owner.as_str()),
            Some(Value::Null) | None => role_ver.scope.kind == "global",
            _ => false,
        };
        if !kind_ok || !owner_ok {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::DiscoveryRequired),
                message: String::from("scope du reçu de découverte incompatible avec role_ref"),
            });
        }
    }
    verify_bind_discovery_target_fields(obj, decision, role_ref, role_ver, slot_id)
}

fn verify_bind_discovery_target_fields(
    obj: &serde_json::Map<String, Value>,
    decision: &str,
    role_ref: &BindVersionRef,
    role_ver: &BindRegistryVersion,
    slot_id: &str,
) -> Result<(), StoreError> {
    let scope_owner = role_ver.scope.owner().unwrap_or("global");
    let qualified_role = format!("role:{}:{scope_owner}:{}", role_ver.scope.kind, role_ref.id);
    let matches_role_target =
        |cand: &str| cand == role_ref.id || cand == qualified_role || cand == role_ver.id;

    match obj.get("target_resource_id") {
        Some(Value::String(trid)) if !trid.trim().is_empty() => {
            if !matches_role_target(trid.trim()) {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::DiscoveryRequired),
                    message: String::from(
                        "target_resource_id du reçu de découverte ne correspond pas au rôle ciblé",
                    ),
                });
            }
        }
        Some(Value::Null) | None if decision != "reuse" => {}
        _ => {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::DiscoveryRequired),
                message: String::from(
                    "reçu de découverte reuse/ciblé sans target_resource_id concordant",
                ),
            });
        }
    }
    if let Some(tvr) = obj.get("target_version_ref")
        && !tvr.is_null()
    {
        let ver_str = role_ref.version.to_string();
        let ver_v = format!("v{ver_str}");
        let ver_at = format!("{}@{ver_str}", role_ref.id);
        let ok = match tvr {
            Value::String(s) => s == &role_ver.id || s == &ver_str || s == &ver_v || s == &ver_at,
            Value::Object(m) => {
                let id_ok = m
                    .get("id")
                    .and_then(Value::as_str)
                    .is_none_or(|id| id == role_ref.id);
                let num_ok = m
                    .get("version")
                    .and_then(Value::as_u64)
                    .is_none_or(|v| v == u64::from(role_ref.version));
                id_ok && num_ok
            }
            _ => false,
        };
        if !ok {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::DiscoveryRequired),
                message: String::from("target_version_ref du reçu diverge de role_ref"),
            });
        }
    }
    if let Some(cas_slot) = obj.get("slot_id").and_then(Value::as_str)
        && cas_slot != slot_id
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DiscoveryRequired),
            message: String::from("slot_id du reçu de découverte diverge du slot ciblé"),
        });
    }
    Ok(())
}

fn verify_bind_discovery_uses_conn(
    conn: &Connection,
    receipt_id: &str,
    project_id: ProjectId,
    role_ref: &BindVersionRef,
    role_ver: &BindRegistryVersion,
    slot_id: &str,
) -> Result<(), StoreError> {
    let mut stmt = conn.prepare(
        "SELECT project_id, target_kind, target_id, target_version
           FROM discovery_uses
          WHERE discovery_receipt_id = ?1",
    )?;
    let rows = stmt
        .query_map([receipt_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let proj_str = project_id.to_string();
    let scope_owner = role_ver.scope.owner().unwrap_or("global");
    let qualified_role = format!("role:{}:{scope_owner}:{}", role_ver.scope.kind, role_ref.id);
    let ver_str = role_ref.version.to_string();
    let ver_v = format!("v{ver_str}");
    for (u_proj, target_kind, target_id, target_ver) in rows {
        if u_proj != proj_str {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::DiscoveryRequired),
                message: String::from("usage discovery_uses hors projet cible"),
            });
        }
        if matches!(target_kind.as_str(), "role" | "registry_role") {
            let id_ok =
                target_id == role_ref.id || target_id == qualified_role || target_id == role_ver.id;
            let ver_ok = target_ver
                .as_deref()
                .is_none_or(|tv| tv == ver_str || tv == ver_v || tv == role_ver.id);
            if !id_ok || !ver_ok {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::DiscoveryRequired),
                    message: String::from(
                        "usage discovery_uses incompatible avec la version de rôle ciblée",
                    ),
                });
            }
        } else if matches!(target_kind.as_str(), "slot" | "workflow_slot") && target_id != slot_id {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::DiscoveryRequired),
                message: String::from("usage discovery_uses lié à un autre slot"),
            });
        }
    }
    Ok(())
}

fn task_nodes_for_slot(definition: &Value, slot_id: &str) -> Vec<String> {
    let mut nodes = Vec::new();
    let Some(body) = definition.get("body") else {
        return nodes;
    };
    let mut pending = vec![body];
    while let Some(node) = pending.pop() {
        if node.get("kind").and_then(Value::as_str) == Some("task")
            && node.get("binding").and_then(Value::as_str) == Some(slot_id)
            && let Some(node_id) = node.get("id").and_then(Value::as_str)
        {
            nodes.push(node_id.to_owned());
        }
        push_bind_children(&mut pending, node);
    }
    nodes
}

fn push_bind_children<'a>(pending: &mut Vec<&'a Value>, node: &'a Value) {
    match node.get("kind").and_then(Value::as_str) {
        Some("sequence" | "parallel" | "try") => {
            if let Some(steps) = node.get("steps").and_then(Value::as_array) {
                pending.extend(steps);
            }
            if let Some(catch) = node.get("catch") {
                pending.push(catch);
            }
            if let Some(finally) = node.get("finally") {
                pending.push(finally);
            }
        }
        Some("branch") => {
            if let Some(branches) = node.get("branches").and_then(Value::as_array) {
                for b in branches {
                    if let Some(body) = b.get("body") {
                        pending.push(body);
                    }
                }
            }
            if let Some(default_body) = node.get("default") {
                pending.push(default_body);
            }
        }
        Some("loop") => {
            if let Some(body) = node.get("body") {
                pending.push(body);
            }
        }
        _ => {}
    }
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
            String::from("Opération strictement réservée au canal worker authentifié"),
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
        Some(_) => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: String::from("principal non autorisé à émettre un worker claim"),
        }),
        None if actor_ref.starts_with("worker:uid:") => Ok(()),
        None => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: String::from("principal worker non enregistré ou non autorisé"),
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
            message: String::from(
                "observation et jugement strictement réservés aux services/harness fiables",
            ),
        }),
    }
}

struct ClaimActionAnchor {
    project: Option<ProjectId>,
    run: Option<RunId>,
    invocation_id: Option<String>,
    attempt_id: Option<String>,
    replay_worker_id: Option<String>,
    origin_kind: Option<String>,
}

fn read_claim_action_anchor_conn(
    conn: &Connection,
    action_id: Option<ActionId>,
) -> Result<ClaimActionAnchor, StoreError> {
    let Some(aid) = action_id else {
        return Ok(ClaimActionAnchor {
            project: None,
            run: None,
            invocation_id: None,
            attempt_id: None,
            replay_worker_id: None,
            origin_kind: None,
        });
    };
    let row = conn
        .query_row(
            "SELECT project_id, run_id, invocation_id, attempt_id, replay_worker_id, origin_kind
               FROM actions
              WHERE action_id = ?1",
            [aid.to_string()],
            |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, String>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((act_proj_raw, act_run_raw, invocation_id, attempt_id, replay_worker_id, origin)) =
        row
    else {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: String::from("action cible introuvable pour le claim"),
        });
    };
    if origin == "control_plane" {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: String::from("claim interdit sur une action control_plane"),
        });
    }
    let project = act_proj_raw
        .as_deref()
        .map(|s| {
            s.parse::<ProjectId>().map_err(|_| {
                StoreError::StorageCorrupt(String::from("actions.project_id invalide en base"))
            })
        })
        .transpose()?;
    let run = act_run_raw
        .as_deref()
        .map(|s| {
            s.parse::<RunId>().map_err(|_| {
                StoreError::StorageCorrupt(String::from("actions.run_id invalide en base"))
            })
        })
        .transpose()?;
    Ok(ClaimActionAnchor {
        project,
        run,
        invocation_id,
        attempt_id,
        replay_worker_id,
        origin_kind: Some(origin),
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "Vérification complète d'ancrage worker (UID/PID noyau, tentative active, invocation/agent, projet)"
)]
fn verify_claim_anchor_conn(
    conn: &Connection,
    daemon: &DaemonGuardContext,
    actor_ref: &str,
    socket_pid: Option<u32>,
    socket_owner_uid: u32,
    run_id: Option<RunId>,
    action_id: Option<ActionId>,
    cmd_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(Option<ProjectId>, Option<RunId>), StoreError> {
    if let Some(ep) = cmd_project
        && allowed.is_some_and(|set| !set.contains(&ep))
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }
    let Some(caller_pid) = socket_pid else {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: String::from("PID noyau absent pour vérifier l'identité du worker"),
        });
    };
    if socket_owner_uid != daemon.owner_uid {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: String::from("UID noyau différent du propriétaire du daemon"),
        });
    }

    let anchor = read_claim_action_anchor_conn(conn, action_id)?;
    let action_project = anchor.project;
    let action_run = anchor.run;
    let action_inv = anchor.invocation_id;
    let action_attempt = anchor.attempt_id;
    let action_replay = anchor.replay_worker_id;
    let action_origin = anchor.origin_kind;

    if let (Some(req_r), Some(act_r)) = (run_id, action_run)
        && req_r != act_r
    {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: String::from("divergence entre run_id et action_id du claim"),
        });
    }
    let effective_run = run_id.or(action_run);

    let run_project = resolve_claim_run_project_conn(conn, effective_run)?;

    if let (Some(rp), Some(ap)) = (run_project, action_project)
        && rp != ap
    {
        return Err(StoreError::StorageCorrupt(String::from(
            "actions.project_id diverge de missions.project_id",
        )));
    }
    let resolved_project = run_project.or(action_project);
    let Some(target_proj) = resolved_project else {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: String::from("projet du claim non vérifiable dans le store"),
        });
    };
    if cmd_project.is_some_and(|cp| cp != target_proj)
        || allowed.is_some_and(|set| !set.contains(&target_proj))
    {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: String::from("usurpation ou divergence de projet sur claim worker refusée"),
        });
    }

    let claimed_agent_id = resolve_worker_claimed_agent_conn(conn, actor_ref)?;
    let anchor_ok = verify_claim_execution_anchor_conn(
        conn,
        daemon,
        caller_pid,
        socket_owner_uid,
        claimed_agent_id.as_deref(),
        action_origin.as_deref(),
        action_inv.as_deref(),
        action_attempt.as_deref(),
        action_replay.as_deref(),
        effective_run,
    )?;
    if !anchor_ok {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: String::from(
                "aucune tentative d'invocation active et authentifiée ne correspond à ce worker",
            ),
        });
    }

    Ok((Some(target_proj), effective_run))
}

fn resolve_claim_run_project_conn(
    conn: &Connection,
    effective_run: Option<RunId>,
) -> Result<Option<ProjectId>, StoreError> {
    let Some(rid) = effective_run else {
        return Ok(None);
    };
    let row: Option<String> = conn
        .query_row(
            "SELECT m.project_id
               FROM workflow_runs r
               JOIN missions m ON m.mission_id = r.mission_id
              WHERE r.run_id = ?1",
            [rid.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    let Some(p_str) = row else {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: String::from("run cible introuvable pour le claim"),
        });
    };
    let pid = p_str.parse::<ProjectId>().map_err(|_| {
        StoreError::StorageCorrupt(String::from("missions.project_id invalide en base"))
    })?;
    Ok(Some(pid))
}

fn resolve_worker_claimed_agent_conn(
    conn: &Connection,
    actor_ref: &str,
) -> Result<Option<String>, StoreError> {
    if let Some(stripped) = actor_ref.strip_prefix("worker:agent:") {
        return Ok(Some(stripped.to_owned()));
    }
    let agent_principal: Option<String> = conn
        .query_row(
            "SELECT actor_id FROM principals
              WHERE principal_id = ?1 AND principal_kind = 'agent' AND state = 'active'",
            [actor_ref],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(act) = agent_principal {
        let stripped = act.strip_prefix("worker:agent:").unwrap_or(&act);
        return Ok(Some(stripped.to_owned()));
    }
    Ok(None)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Vérification SQL jointe invocations/tentatives/processus/replay_workers pour ownership worker réel"
)]
fn verify_claim_execution_anchor_conn(
    conn: &Connection,
    daemon: &DaemonGuardContext,
    caller_pid: u32,
    peer_uid: u32,
    claimed_agent_id: Option<&str>,
    action_origin: Option<&str>,
    action_inv: Option<&str>,
    action_attempt: Option<&str>,
    action_replay: Option<&str>,
    effective_run: Option<RunId>,
) -> Result<bool, StoreError> {
    let auth_gen = daemon.authority_generation.to_string();
    let pid_i64 = i64::from(caller_pid);
    let uid_i64 = i64::from(peer_uid);

    if action_origin == Some("replay") {
        let Some(replay_id) = action_replay else {
            return Ok(false);
        };
        if claimed_agent_id.is_some() {
            return Ok(false);
        }
        let ok: bool = conn.query_row(
            "SELECT EXISTS(
                SELECT 1
                  FROM replay_workers rw
                  JOIN processes p ON p.process_id = rw.process_id
                 WHERE rw.replay_worker_id = ?1
                   AND (?2 IS NULL OR rw.run_id = ?2)
                   AND rw.state = 'running'
                   AND rw.authority_generation = ?3
                   AND rw.daemon_epoch = ?4
                   AND p.state = 'live'
                   AND p.authority_generation = ?3
                   AND p.pid = ?5
                   AND p.owner_uid = ?6
             )",
            params![
                replay_id,
                effective_run.map(|r| r.to_string()),
                auth_gen,
                daemon.daemon_epoch,
                pid_i64,
                uid_i64,
            ],
            |r| r.get(0),
        )?;
        return Ok(ok);
    }

    if action_origin == Some("invocation") && (action_inv.is_none() || action_attempt.is_none()) {
        return Ok(false);
    }

    let ok: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1
              FROM invocations i
              JOIN invocation_attempts ia ON ia.invocation_id = i.invocation_id
              JOIN processes p ON p.process_id = ia.process_id
             WHERE (?1 IS NULL OR i.invocation_id = ?1)
               AND (?2 IS NULL OR ia.attempt_id = ?2)
               AND (?3 IS NULL OR i.run_id = ?3)
               AND (?4 IS NULL OR i.agent_id = ?4)
               AND i.state IN ('admitted', 'running', 'checkpointing')
               AND ia.state IN ('admitted', 'running', 'checkpointing')
               AND ia.authority_generation = ?5
               AND ia.daemon_epoch = ?6
               AND p.state = 'live'
               AND p.authority_generation = ?5
               AND p.pid = ?7
               AND p.owner_uid = ?8
         )",
        params![
            action_inv,
            action_attempt,
            effective_run.map(|r| r.to_string()),
            claimed_agent_id,
            auth_gen,
            daemon.daemon_epoch,
            pid_i64,
            uid_i64,
        ],
        |r| r.get(0),
    )?;
    Ok(ok)
}

fn verify_observation_or_judgment_anchor_conn(
    conn: &Connection,
    run_id: Option<RunId>,
    action_id: Option<ActionId>,
    cmd_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    defer_unbound_visibility: bool,
) -> Result<(Option<ProjectId>, Option<RunId>), StoreError> {
    if let Some(ep) = cmd_project
        && allowed.is_some_and(|set| !set.contains(&ep))
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }
    let (action_project, action_run): (Option<ProjectId>, Option<RunId>) = if let Some(aid) =
        action_id
    {
        let row: Option<(Option<String>, Option<String>)> = conn
            .query_row(
                "SELECT project_id, run_id FROM actions WHERE action_id = ?1",
                [aid.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((act_proj_raw, act_run_raw)) = row else {
            return Err(StoreError::NotFound(String::from("action introuvable")));
        };
        let ap = act_proj_raw
            .as_deref()
            .map(|s| {
                s.parse::<ProjectId>().map_err(|_| {
                    StoreError::StorageCorrupt(String::from("actions.project_id invalide en base"))
                })
            })
            .transpose()?;
        let ar = act_run_raw
            .as_deref()
            .map(|s| {
                s.parse::<RunId>().map_err(|_| {
                    StoreError::StorageCorrupt(String::from("actions.run_id invalide en base"))
                })
            })
            .transpose()?;
        (ap, ar)
    } else {
        (None, None)
    };
    if let (Some(r), Some(ar)) = (run_id, action_run)
        && r != ar
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceSnapshotMismatch),
            message: String::from("divergence entre run_id et action_id"),
        });
    }
    let effective_run = run_id.or(action_run);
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
        let p = p_str.ok_or_else(|| StoreError::NotFound(String::from("run introuvable")))?;
        Some(p.parse::<ProjectId>().map_err(|_| {
            StoreError::StorageCorrupt(String::from("missions.project_id invalide en base"))
        })?)
    } else {
        None
    };
    if let (Some(rp), Some(ap)) = (run_project, action_project)
        && rp != ap
    {
        return Err(StoreError::StorageCorrupt(String::from(
            "actions.project_id diverge de missions.project_id",
        )));
    }
    let resolved_project = run_project.or(action_project);
    if !(defer_unbound_visibility && run_id.is_none() && action_id.is_none()) {
        enforce_target_project_visibility(
            resolved_project,
            cmd_project,
            allowed,
            "ancrage hors périmètre projet",
        )?;
    }
    Ok((resolved_project, effective_run))
}

enum F008ObsValidation {
    None,
    RawParsed(Value),
    SealedBinding {
        binding: Box<SealedExecutionBinding>,
        expected: Option<Box<ExpectedTestExecution>>,
    },
}

struct VerifiedJudgmentObs {
    evidence_id: EvidenceId,
    action_id: Option<String>,
    doc: Option<Value>,
}

struct VerifiedJudgmentClaim {
    evidence_id: EvidenceId,
    action_id: Option<String>,
    doc: Value,
}

struct VerifiedContractRef {
    doc: Option<Value>,
}

struct VerifiedJudgmentInputs {
    project_id: Option<ProjectId>,
    effective_run: Option<RunId>,
    truth_evaluation: Option<Value>,
}

struct JudgmentObservationRow {
    kind: String,
    run_raw: Option<String>,
    act_run_raw: Option<String>,
    action_raw: Option<String>,
    obj_hash_raw: String,
    availability: String,
    producer_kind: String,
    obj_state: Option<String>,
    proj_raw: Option<String>,
    superseded: bool,
}

struct JudgmentClaimRow {
    kind: String,
    run_raw: Option<String>,
    act_run_raw: Option<String>,
    action_raw: Option<String>,
    snap: Option<String>,
    obj_hash_str: String,
    producer_id: String,
    availability: String,
    obj_state: Option<String>,
    proj_raw: Option<String>,
    superseded: bool,
}

#[derive(Clone, Copy)]
enum JudgmentProjectScope {
    Unbound,
    Scoped(Option<ProjectId>),
}

#[derive(Clone, Copy)]
enum JudgmentRunScope {
    Unbound,
    Scoped(Option<RunId>),
}

fn resolve_evidence_run_id(
    ev_run_raw: Option<&str>,
    act_run_raw: Option<&str>,
    ev_err_label: &str,
) -> Result<Option<RunId>, StoreError> {
    let ev_run = ev_run_raw
        .map(|s| {
            s.parse::<RunId>()
                .map_err(|_| StoreError::StorageCorrupt(ev_err_label.to_owned()))
        })
        .transpose()?;
    let act_run = act_run_raw
        .map(|s| {
            s.parse::<RunId>().map_err(|_| {
                StoreError::StorageCorrupt(String::from("actions.run_id invalide en base"))
            })
        })
        .transpose()?;
    if let (Some(r1), Some(r2)) = (ev_run, act_run)
        && r1 != r2
    {
        return Err(StoreError::StorageCorrupt(String::from(
            "evidence.run_id diverge de actions.run_id en base",
        )));
    }
    Ok(ev_run.or(act_run))
}

fn track_judgment_evidence_run(
    expected_run: &mut JudgmentRunScope,
    item_run: Option<RunId>,
) -> Result<(), StoreError> {
    match *expected_run {
        JudgmentRunScope::Unbound => *expected_run = JudgmentRunScope::Scoped(item_run),
        JudgmentRunScope::Scoped(prev) if prev != item_run => {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::EvidenceSnapshotMismatch),
                message: String::from(
                    "mélange cross-runs ou divergence de run_id entre preuves dans RecordJudgment",
                ),
            });
        }
        JudgmentRunScope::Scoped(_) => {}
    }
    Ok(())
}

fn resolve_binding_run_hint_conn(
    conn: &Connection,
    daemon_stream_id: StreamId,
    binding_id: &str,
) -> Result<Option<RunId>, StoreError> {
    let run_str_opt: Option<Option<String>> = conn
        .query_row(
            "SELECT json_extract(payload_json, '$.run_id')
               FROM events
              WHERE event_type = 'ExecutionBindingSealed'
                AND stream_id = ?1
                AND json_extract(payload_json, '$.binding_id') = ?2
              ORDER BY sequence DESC
              LIMIT 1",
            params![daemon_stream_id.to_string(), binding_id],
            |r| r.get(0),
        )
        .optional()?;
    run_str_opt
        .flatten()
        .map(|s| {
            s.parse::<RunId>().map_err(|_| {
                StoreError::StorageCorrupt(String::from(
                    "run_id invalide dans ExecutionBindingSealed",
                ))
            })
        })
        .transpose()
}

fn track_judgment_evidence_project(
    expected_proj: &mut JudgmentProjectScope,
    item_proj: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(), StoreError> {
    if let Some(pid) = item_proj
        && allowed.is_some_and(|set| !set.contains(&pid))
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceSnapshotMismatch),
            message: String::from("preuve hors périmètre projet autorisé"),
        });
    }
    if item_proj.is_none() && allowed.is_some() {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceSnapshotMismatch),
            message: String::from("preuve sans ancrage projet sous session restreinte"),
        });
    }
    match *expected_proj {
        JudgmentProjectScope::Unbound => *expected_proj = JudgmentProjectScope::Scoped(item_proj),
        JudgmentProjectScope::Scoped(prev) if prev != item_proj => {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::EvidenceSnapshotMismatch),
                message: String::from(
                    "mélange cross-projets ou divergence de projet entre preuves dans RecordJudgment",
                ),
            });
        }
        JudgmentProjectScope::Scoped(_) => {}
    }
    Ok(())
}

fn read_judgment_observation_row_conn(
    conn: &Connection,
    obs_id: EvidenceId,
) -> Result<JudgmentObservationRow, StoreError> {
    let row = conn
        .query_row(
            "SELECT e.kind, e.run_id, a.run_id, e.action_id, e.object_hash, e.availability,
                    p.principal_kind, o.state,
                    COALESCE(
                        wm.project_id,
                        a.project_id,
                        awm.project_id,
                        (SELECT ev.project_id
                           FROM events ev
                          WHERE ev.aggregate_type = 'evidence'
                            AND ev.aggregate_id = e.evidence_id
                            AND ev.project_id IS NOT NULL
                          ORDER BY ev.sequence ASC
                          LIMIT 1)
                    ),
                    EXISTS(SELECT 1 FROM evidence s WHERE s.supersedes_id = e.evidence_id)
               FROM evidence e
               LEFT JOIN principals p ON p.principal_id = e.producer_id
               LEFT JOIN object_records o ON o.object_hash = e.object_hash
               LEFT JOIN workflow_runs wr ON wr.run_id = e.run_id
               LEFT JOIN missions wm ON wm.mission_id = wr.mission_id
               LEFT JOIN actions a ON a.action_id = e.action_id
               LEFT JOIN workflow_runs awr ON awr.run_id = a.run_id
               LEFT JOIN missions awm ON awm.mission_id = awr.mission_id
              WHERE e.evidence_id = ?1",
            [obs_id.to_string()],
            |r| {
                Ok(JudgmentObservationRow {
                    kind: r.get(0)?,
                    run_raw: r.get(1)?,
                    act_run_raw: r.get(2)?,
                    action_raw: r.get(3)?,
                    obj_hash_raw: r.get(4)?,
                    availability: r.get(5)?,
                    producer_kind: r.get::<_, Option<String>>(6)?.unwrap_or_default(),
                    obj_state: r.get(7)?,
                    proj_raw: r.get(8)?,
                    superseded: r.get(9)?,
                })
            },
        )
        .optional()?;
    row.ok_or_else(|| StoreError::ContractViolation {
        reason: Some(ReasonCode::EvidenceUnavailable),
        message: String::from("observation référencée absente"),
    })
}

fn verify_judgment_observation_item_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    obs_id: EvidenceId,
    daemon_stream_id: StreamId,
    expected_run: &mut JudgmentRunScope,
    expected_proj: &mut JudgmentProjectScope,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<VerifiedJudgmentObs, StoreError> {
    let obs_row = read_judgment_observation_row_conn(conn, obs_id)?;
    if obs_row.kind != "observation" {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: String::from("preuve non conforme : observation attendue"),
        });
    }
    if !matches!(obs_row.producer_kind.as_str(), "service" | "system") {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: String::from("observation non émise par un principal fiable service/system"),
        });
    }
    if obs_row.availability != "available" || obs_row.obj_state.as_deref() != Some("live") {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceUnavailable),
            message: String::from("observation ou objet CAS indisponible"),
        });
    }
    if obs_row.superseded {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceUnavailable),
            message: String::from("observation supplantée par une révision plus récente"),
        });
    }
    let obs_run = resolve_evidence_run_id(
        obs_row.run_raw.as_deref(),
        obs_row.act_run_raw.as_deref(),
        "evidence.run_id invalide en base",
    )?;
    let obs_proj = obs_row
        .proj_raw
        .as_deref()
        .map(|s| {
            s.parse::<ProjectId>().map_err(|_| {
                StoreError::StorageCorrupt(String::from("projet d'observation invalide en base"))
            })
        })
        .transpose()?;
    track_judgment_evidence_project(expected_proj, obs_proj, allowed)?;
    let digest: Sha256Digest = obs_row.obj_hash_raw.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("evidence.object_hash observation invalide"))
    })?;
    let bytes = read_verified_cas_bytes_conn(conn, artifacts_dir, digest)?;
    let doc = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|text| parse_json_value_strict(text).ok());
    let effective_obs_run = if obs_run.is_some() {
        obs_run
    } else if let Some(bid) = doc
        .as_ref()
        .and_then(|d| {
            d.get("execution_binding_id")
                .or_else(|| d.get("binding_id"))
        })
        .and_then(Value::as_str)
    {
        resolve_binding_run_hint_conn(conn, daemon_stream_id, bid)?
    } else {
        None
    };
    track_judgment_evidence_run(expected_run, effective_obs_run)?;
    Ok(VerifiedJudgmentObs {
        evidence_id: obs_id,
        action_id: obs_row.action_raw,
        doc,
    })
}

fn read_judgment_claim_row_conn(
    conn: &Connection,
    claim_id: EvidenceId,
) -> Result<JudgmentClaimRow, StoreError> {
    let row = conn
        .query_row(
            "SELECT e.kind, e.run_id, a.run_id, e.action_id, e.snapshot_ref, e.object_hash, e.producer_id,
                    e.availability, o.state,
                    COALESCE(
                        wm.project_id,
                        a.project_id,
                        awm.project_id,
                        (SELECT ev.project_id
                           FROM events ev
                          WHERE ev.aggregate_type = 'evidence'
                            AND ev.aggregate_id = e.evidence_id
                            AND ev.project_id IS NOT NULL
                          ORDER BY ev.sequence ASC
                          LIMIT 1)
                    ),
                    EXISTS(SELECT 1 FROM evidence s WHERE s.supersedes_id = e.evidence_id)
               FROM evidence e
               LEFT JOIN object_records o ON o.object_hash = e.object_hash
               LEFT JOIN workflow_runs wr ON wr.run_id = e.run_id
               LEFT JOIN missions wm ON wm.mission_id = wr.mission_id
               LEFT JOIN actions a ON a.action_id = e.action_id
               LEFT JOIN workflow_runs awr ON awr.run_id = a.run_id
               LEFT JOIN missions awm ON awm.mission_id = awr.mission_id
              WHERE e.evidence_id = ?1",
            [claim_id.to_string()],
            |r| {
                Ok(JudgmentClaimRow {
                    kind: r.get(0)?,
                    run_raw: r.get(1)?,
                    act_run_raw: r.get(2)?,
                    action_raw: r.get(3)?,
                    snap: r.get(4)?,
                    obj_hash_str: r.get(5)?,
                    producer_id: r.get(6)?,
                    availability: r.get(7)?,
                    obj_state: r.get(8)?,
                    proj_raw: r.get(9)?,
                    superseded: r.get(10)?,
                })
            },
        )
        .optional()?;
    row.ok_or_else(|| StoreError::ContractViolation {
        reason: Some(ReasonCode::EvidenceUnavailable),
        message: String::from("claim référencé introuvable"),
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "Validation complète de chaque claim référencé et cohérence projet/run cross-preuves"
)]
fn verify_judgment_claim_item_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    judge_actor_ref: &str,
    payload: &RecordJudgmentPayload,
    claim_id: EvidenceId,
    daemon_stream_id: StreamId,
    expected_run: &mut JudgmentRunScope,
    expected_proj: &mut JudgmentProjectScope,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<VerifiedJudgmentClaim, StoreError> {
    let claim_row = read_judgment_claim_row_conn(conn, claim_id)?;
    if claim_row.kind != "claim" {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: String::from("preuve référencée dans claim_ids n'est pas un claim"),
        });
    }
    if claim_row.availability != "available" || claim_row.obj_state.as_deref() != Some("live") {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceUnavailable),
            message: String::from("claim ou objet CAS indisponible"),
        });
    }
    if claim_row.superseded {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceUnavailable),
            message: String::from("claim supplanté par une révision plus récente"),
        });
    }
    if claim_row.producer_id == judge_actor_ref {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: String::from("auto-certification interdite : juge == producteur du claim"),
        });
    }
    let claim_run = resolve_evidence_run_id(
        claim_row.run_raw.as_deref(),
        claim_row.act_run_raw.as_deref(),
        "evidence.run_id claim invalide",
    )?;
    if claim_row.snap.as_deref() != Some(payload.subject.snapshot_ref.id.as_str()) {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceSnapshotMismatch),
            message: String::from("divergence de snapshot_ref entre claim et jugement"),
        });
    }
    let digest: Sha256Digest = claim_row.obj_hash_str.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("evidence.object_hash claim invalide"))
    })?;
    let bytes = read_verified_cas_bytes_conn(conn, artifacts_dir, digest)?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|e| StoreError::StorageCorrupt(format!("document claim CAS non UTF-8 : {e}")))?;
    let doc: Value = parse_json_value_strict(text)
        .map_err(|e| StoreError::StorageCorrupt(format!("JSON du claim CAS corrompu : {e}")))?;
    let Some(claim_sha) = doc
        .pointer("/subject/snapshot_ref/sha256")
        .and_then(Value::as_str)
    else {
        return Err(StoreError::StorageCorrupt(String::from(
            "subject.snapshot_ref.sha256 absent du document claim",
        )));
    };
    if claim_sha != payload.subject.snapshot_ref.sha256 {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceSnapshotMismatch),
            message: String::from("divergence de snapshot_ref.sha256 entre claim et jugement"),
        });
    }
    let effective_claim_run = if claim_run.is_some() {
        claim_run
    } else if let Some(bid) = doc
        .pointer("/proposition/execution_binding_id")
        .and_then(Value::as_str)
    {
        resolve_binding_run_hint_conn(conn, daemon_stream_id, bid)?
    } else {
        None
    };
    track_judgment_evidence_run(expected_run, effective_claim_run)?;
    let claim_proj = match claim_row.proj_raw.as_deref() {
        Some(s) => Some(s.parse::<ProjectId>().map_err(|_| {
            StoreError::StorageCorrupt(String::from("projet du claim invalide en base"))
        })?),
        None => doc
            .pointer("/subject/scope_id")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<ProjectId>().ok()),
    };
    track_judgment_evidence_project(expected_proj, claim_proj, allowed)?;
    Ok(VerifiedJudgmentClaim {
        evidence_id: claim_id,
        action_id: claim_row.action_raw,
        doc,
    })
}

fn verify_inferred_run_project_conn(
    conn: &Connection,
    effective_run: Option<RunId>,
    inferred_run: Option<RunId>,
    expected_proj: &mut JudgmentProjectScope,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(), StoreError> {
    if let Some(rid) = inferred_run
        && effective_run.is_none()
    {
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
        let p = p_str.ok_or_else(|| StoreError::NotFound(String::from("run introuvable")))?;
        let run_proj = p.parse::<ProjectId>().map_err(|_| {
            StoreError::StorageCorrupt(String::from("missions.project_id invalide en base"))
        })?;
        track_judgment_evidence_project(expected_proj, Some(run_proj), allowed)?;
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Validation finale de cohérence run/projet/visibilité et scope_id sur jugement"
)]
fn finalize_inferred_judgment_scope_conn(
    conn: &Connection,
    resolved_project: Option<ProjectId>,
    cmd_project: Option<ProjectId>,
    effective_run: Option<RunId>,
    inferred_run: Option<RunId>,
    expected_proj: &mut JudgmentProjectScope,
    payload: &RecordJudgmentPayload,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Option<ProjectId>, StoreError> {
    verify_inferred_run_project_conn(conn, effective_run, inferred_run, expected_proj, allowed)?;
    let inferred_project = match *expected_proj {
        JudgmentProjectScope::Scoped(pid) => pid.or(resolved_project),
        JudgmentProjectScope::Unbound => resolved_project,
    };
    enforce_target_project_visibility(
        inferred_project,
        cmd_project,
        allowed,
        "ancrage hors périmètre projet",
    )?;
    if let (Some(ip), Ok(scope_pid)) = (
        inferred_project,
        payload.subject.scope_id.parse::<ProjectId>(),
    ) && scope_pid != ip
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceSnapshotMismatch),
            message: String::from("subject.scope_id diverge du projet des preuves du jugement"),
        });
    }
    Ok(inferred_project)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Validation structurale complète + vérification F008 de vérité sur une lecture/transaction"
)]
fn verify_judgment_evidence_inputs_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    judge_actor_ref: &str,
    payload: &RecordJudgmentPayload,
    resolved_project: Option<ProjectId>,
    cmd_project: Option<ProjectId>,
    effective_run: Option<RunId>,
    daemon_stream_id: StreamId,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<VerifiedJudgmentInputs, StoreError> {
    if payload.verdict == JudgmentVerdict::Satisfied && payload.observation_ids.is_empty() {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceUnavailable),
            message: String::from(
                "un verdict satisfied exige au moins une observation probante vérifiée",
            ),
        });
    }

    let mut expected_proj = match resolved_project {
        Some(pid) => JudgmentProjectScope::Scoped(Some(pid)),
        None => JudgmentProjectScope::Unbound,
    };
    let mut expected_run = match effective_run {
        Some(rid) => JudgmentRunScope::Scoped(Some(rid)),
        None => JudgmentRunScope::Unbound,
    };
    let mut linked_obs = Vec::with_capacity(payload.observation_ids.len());
    for obs_id in &payload.observation_ids {
        linked_obs.push(verify_judgment_observation_item_conn(
            conn,
            artifacts_dir,
            *obs_id,
            daemon_stream_id,
            &mut expected_run,
            &mut expected_proj,
            allowed,
        )?);
    }
    let mut linked_claims = Vec::with_capacity(payload.claim_ids.len());
    for claim_id in &payload.claim_ids {
        linked_claims.push(verify_judgment_claim_item_conn(
            conn,
            artifacts_dir,
            judge_actor_ref,
            payload,
            *claim_id,
            daemon_stream_id,
            &mut expected_run,
            &mut expected_proj,
            allowed,
        )?);
    }

    let inferred_run = match expected_run {
        JudgmentRunScope::Scoped(rid) => rid.or(effective_run),
        JudgmentRunScope::Unbound => effective_run,
    };
    let inferred_project = finalize_inferred_judgment_scope_conn(
        conn,
        resolved_project,
        cmd_project,
        effective_run,
        inferred_run,
        &mut expected_proj,
        payload,
        allowed,
    )?;
    let contract_ref = verify_judgment_contract_ref_conn(
        conn,
        artifacts_dir,
        &payload.contract_ref,
        inferred_project,
    )?;

    let truth_evaluation = evaluate_judgment_truth_if_active_conn(
        conn,
        artifacts_dir,
        judge_actor_ref,
        payload,
        inferred_project,
        inferred_run,
        daemon_stream_id,
        allowed,
        &linked_obs,
        &linked_claims,
        contract_ref.doc.as_ref(),
    )?;

    Ok(VerifiedJudgmentInputs {
        project_id: inferred_project,
        effective_run: inferred_run,
        truth_evaluation,
    })
}

fn verify_judgment_contract_ref_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    contract_ref: &TypedRef,
    resolved_project: Option<ProjectId>,
) -> Result<VerifiedContractRef, StoreError> {
    if !matches!(
        contract_ref.kind.as_str(),
        "contract" | "contract_profile" | "registry_version"
    ) {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: String::from("contract_ref.kind doit désigner un contrat de registre"),
        });
    }
    let version_num = contract_ref
        .version
        .as_deref()
        .map(|raw| {
            raw.trim()
                .trim_start_matches('v')
                .parse::<i64>()
                .map_err(|_| StoreError::InvalidArgument {
                    reason: None,
                    message: String::from("contract_ref.version invalide"),
                })
        })
        .transpose()?;
    let proj_str = resolved_project.map(|p| p.to_string());
    let row: Option<(String, String, Option<String>)> = conn
        .query_row(
            "SELECT v.content_hash, v.publication_state, o.state
               FROM registry_versions v
               LEFT JOIN object_records o ON o.object_hash = v.content_hash
              WHERE v.entry_kind IN ('contract', 'contract_profile')
                AND (v.registry_version_id = ?1 OR v.entry_id = ?1)
                AND (?2 IS NULL OR v.version = ?2)
                AND ((v.scope_kind = 'global' AND v.scope_owner_key = 'global')
                     OR (?3 IS NOT NULL AND v.scope_kind = 'project' AND v.scope_owner_key = ?3))
              ORDER BY CASE v.scope_kind WHEN 'project' THEN 0 ELSE 1 END ASC, v.version DESC
              LIMIT 1",
            params![contract_ref.id, version_num, proj_str],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((hash_str, pub_state, obj_state)) = row else {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: String::from("contrat de référence introuvable ou hors périmètre"),
        });
    };
    if pub_state == "revoked" {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::DefinitionRevoked,
            message: String::from("contrat de référence révoqué"),
        });
    }
    if obj_state.as_deref() != Some("live") {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceUnavailable),
            message: String::from("objet CAS du contrat de référence indisponible"),
        });
    }
    let digest: Sha256Digest = hash_str.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("content_hash du contrat invalide"))
    })?;
    if let Some(exp) = contract_ref.digest
        && exp != digest
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: String::from("contract_ref.digest diverge du contrat enregistré"),
        });
    }
    let bytes = read_verified_cas_bytes_conn(conn, artifacts_dir, digest)?;
    let text = std::str::from_utf8(&bytes).map_err(|e| {
        StoreError::StorageCorrupt(format!("document CAS du contrat non UTF-8 : {e}"))
    })?;
    let doc = parse_json_value_strict(text)
        .map_err(|e| StoreError::StorageCorrupt(format!("JSON CAS du contrat invalide : {e}")))?;
    Ok(VerifiedContractRef { doc: Some(doc) })
}

fn next_events_sequence_conn(conn: &Connection) -> Result<u64, StoreError> {
    let next_i64: i64 = conn.query_row(
        "SELECT MAX(
            COALESCE((SELECT seq FROM sqlite_sequence WHERE name = 'events'), 0),
            COALESCE((SELECT MAX(sequence) FROM events), 0)
         ) + 1",
        [],
        |r| r.get(0),
    )?;
    u64::try_from(next_i64)
        .map_err(|_| StoreError::StorageCorrupt(String::from("séquence events hors bornes")))
}

fn extract_f008_obs_anchor_ids(doc: &Value) -> Option<(String, String, &'static str)> {
    let label = match doc.get("schema_version").and_then(Value::as_str) {
        Some("unleash.test-execution-observation.v1") => "test-execution-observation",
        Some("unleash.raw-test-observation.v1") => "raw-test-observation",
        _ => return None,
    };
    let action_id = doc.get("action_id").and_then(Value::as_str)?.to_owned();
    let binding_id = doc
        .get("execution_binding_id")
        .and_then(Value::as_str)?
        .to_owned();
    Some((action_id, binding_id, label))
}

fn check_pre_dispatch_seal_event_match_conn(
    conn: &Connection,
    ev_json: &str,
    run_str: &str,
    doc_action_id: &str,
    doc_binding_id: &str,
) -> Result<bool, StoreError> {
    let Ok(ev_val) = parse_json_value_strict(ev_json) else {
        return Ok(false);
    };
    let Some(b_val) = ev_val.get("binding") else {
        return Ok(false);
    };
    let Ok(binding) = serde_json::from_value::<SealedExecutionBinding>(b_val.clone()) else {
        return Ok(false);
    };
    if binding.validate().is_err()
        || binding.binding_id != doc_binding_id
        || binding.action_id != doc_action_id
    {
        return Ok(false);
    }
    let inv_belongs_to_run: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM invocations WHERE invocation_id = ?1 AND run_id = ?2
        )",
        params![binding.activation_ref.id, run_str],
        |r| r.get(0),
    )?;
    if !inv_belongs_to_run {
        return Ok(false);
    }
    let ev_live = ev_val
        .get("evidence_id")
        .and_then(Value::as_str)
        .map(|eid| {
            conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM evidence e
                    JOIN object_records o ON o.object_hash = e.object_hash
                   WHERE e.evidence_id = ?1
                     AND e.availability = 'available'
                     AND o.state = 'live'
                     AND e.run_id = ?2
                     AND NOT EXISTS(SELECT 1 FROM evidence s WHERE s.supersedes_id = e.evidence_id)
                )",
                params![eid, run_str],
                |r| r.get::<_, bool>(0),
            )
        })
        .transpose()?
        .unwrap_or(false);
    Ok(ev_live)
}

fn verify_f008_obs_action_or_pre_dispatch_seal_conn(
    conn: &Connection,
    run_id: Option<RunId>,
    action_id: Option<ActionId>,
    doc_action_id: &str,
    doc_binding_id: &str,
    kind_label: &str,
) -> Result<(), StoreError> {
    if let Some(aid) = action_id {
        if aid.to_string() == doc_action_id {
            return Ok(());
        }
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceExecutionMismatch),
            message: format!("action_id divergent de {kind_label} dans RecordObservation"),
        });
    }
    let Some(rid) = run_id else {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceExecutionMismatch),
            message: format!("action_id ou run_id requis pour {kind_label} dans RecordObservation"),
        });
    };
    let has_action_row: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM actions WHERE action_id = ?1)",
        [doc_action_id],
        |r| r.get(0),
    )?;
    if has_action_row {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceExecutionMismatch),
            message: format!(
                "action_id explicite requis dans RecordObservation pour l'action existante ({kind_label})"
            ),
        });
    }
    let stream_id: String = conn.query_row(
        "SELECT stream_id FROM daemon_state WHERE singleton = 1",
        [],
        |r| r.get(0),
    )?;
    let run_str = rid.to_string();
    let mut stmt = conn.prepare(
        "SELECT payload_json
           FROM events
          WHERE event_type = 'ExecutionBindingSealed'
            AND stream_id = ?1
            AND json_extract(payload_json, '$.run_id') = ?2
            AND json_extract(payload_json, '$.binding_id') = ?3
          ORDER BY sequence DESC",
    )?;
    let rows = stmt
        .query_map(params![stream_id, run_str, doc_binding_id], |r| {
            r.get::<_, String>(0)
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for ev_json in rows {
        if check_pre_dispatch_seal_event_match_conn(
            conn,
            &ev_json,
            &run_str,
            doc_action_id,
            doc_binding_id,
        )? {
            return Ok(());
        }
    }
    Err(StoreError::ContractViolation {
        reason: Some(ReasonCode::EvidenceExecutionMismatch),
        message: format!(
            "aucun binding scellé actif du run pour {kind_label} sans action_id dans RecordObservation"
        ),
    })
}

fn validate_f008_observation_doc_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    run_id: Option<RunId>,
    action_id: Option<ActionId>,
    doc: &Value,
) -> Result<F008ObsValidation, StoreError> {
    let invalid_proj = |msg: String| StoreError::ContractViolation {
        reason: Some(ReasonCode::EvidenceProjectionInvalid),
        message: msg,
    };
    let check_action_match = |doc_action: &str, kind_label: &str| {
        if action_id.map(|a| a.to_string()).as_deref() == Some(doc_action) {
            Ok(())
        } else {
            Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::EvidenceExecutionMismatch),
                message: format!(
                    "action_id absent ou divergent de {kind_label} dans RecordObservation"
                ),
            })
        }
    };
    match doc.get("schema_version").and_then(Value::as_str) {
        Some("unleash.expected-test-execution.v1") => {
            let exp: ExpectedTestExecution = serde_json::from_value(doc.clone())
                .map_err(|e| invalid_proj(format!("expected-test-execution invalide : {e}")))?;
            exp.validate().map_err(|e| invalid_proj(e.to_string()))?;
            Ok(F008ObsValidation::None)
        }
        Some("unleash.expected-execution-binding.v1") => {
            let binding: SealedExecutionBinding = serde_json::from_value(doc.clone())
                .map_err(|e| invalid_proj(format!("expected-execution-binding invalide : {e}")))?;
            binding
                .validate()
                .map_err(|e| invalid_proj(e.to_string()))?;
            check_action_match(&binding.action_id, "expected-execution-binding")?;
            let Some(expected) = find_live_expected_execution_conn(
                conn,
                artifacts_dir,
                run_id,
                action_id,
                &binding.expectation_ref,
            )?
            else {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::ExpectedExecutionMissing),
                    message: String::from(
                        "attendu d'exécution introuvable avant scellement du binding",
                    ),
                });
            };
            if let Err(reason) = binding.verify_against_expectation(&expected) {
                let rc = match reason {
                    ExecutionMatchReason::EvidenceSnapshotMismatch => {
                        ReasonCode::EvidenceSnapshotMismatch
                    }
                    ExecutionMatchReason::EvidenceProjectionInvalid => {
                        ReasonCode::EvidenceProjectionInvalid
                    }
                    _ => ReasonCode::EvidenceExecutionMismatch,
                };
                return Err(StoreError::ContractViolation {
                    reason: Some(rc),
                    message: String::from(
                        "binding scellé incompatible avec l'attendu d'exécution enregistré",
                    ),
                });
            }
            Ok(F008ObsValidation::SealedBinding {
                binding: Box::new(binding),
                expected: Some(Box::new(expected)),
            })
        }
        Some("unleash.test-execution-observation.v1") => {
            let obs: TestExecutionObservation = serde_json::from_value(doc.clone())
                .map_err(|e| invalid_proj(format!("test-execution-observation invalide : {e}")))?;
            obs.validate().map_err(|reason| {
                invalid_proj(format!("invariants d'observation violés : {reason:?}"))
            })?;
            verify_f008_obs_action_or_pre_dispatch_seal_conn(
                conn,
                run_id,
                action_id,
                &obs.action_id,
                &obs.execution_binding_id,
                "test-execution-observation",
            )?;
            Ok(F008ObsValidation::None)
        }
        Some("unleash.raw-test-observation.v1") => {
            let (obs, _meta, parsed) = parse_raw_test_observation_doc(doc).map_err(invalid_proj)?;
            verify_f008_obs_action_or_pre_dispatch_seal_conn(
                conn,
                run_id,
                action_id,
                &obs.action_id,
                &obs.execution_binding_id,
                "raw-test-observation",
            )?;
            Ok(F008ObsValidation::RawParsed(parsed_report_summary_json(
                &parsed,
            )))
        }
        _ => Ok(F008ObsValidation::None),
    }
}

fn find_live_expected_execution_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    run_id: Option<RunId>,
    action_id: Option<ActionId>,
    expected_ref: &ExactRef,
) -> Result<Option<ExpectedTestExecution>, StoreError> {
    let run_str = run_id.map(|r| r.to_string());
    let action_str = action_id.map(|a| a.to_string());
    let mut stmt = conn.prepare(
        "SELECT e.object_hash
           FROM evidence e
           LEFT JOIN principals p ON p.principal_id = e.producer_id
           LEFT JOIN object_records o ON o.object_hash = e.object_hash
          WHERE e.kind = 'observation'
            AND e.availability = 'available'
            AND o.state = 'live'
            AND COALESCE(p.principal_kind, CASE WHEN e.producer_id = 'system:harness' THEN 'system' ELSE '' END) IN ('service', 'system')
            AND NOT EXISTS(SELECT 1 FROM evidence s WHERE s.supersedes_id = e.evidence_id)
            AND ((?1 IS NOT NULL AND e.action_id = ?1)
                 OR (?2 IS NOT NULL AND e.run_id = ?2))
          ORDER BY e.observed_at_ms ASC",
    )?;
    let hashes = stmt
        .query_map(params![action_str, run_str], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    for hash_str in hashes {
        let Ok(digest) = hash_str.parse::<Sha256Digest>() else {
            continue;
        };
        let Ok(bytes) = read_verified_cas_bytes_conn(conn, artifacts_dir, digest) else {
            continue;
        };
        let Some(val) = std::str::from_utf8(&bytes)
            .ok()
            .and_then(|s| parse_json_value_strict(s).ok())
        else {
            continue;
        };
        if val.get("schema_version").and_then(Value::as_str)
            == Some("unleash.expected-test-execution.v1")
            && let Ok(exp) = serde_json::from_value::<ExpectedTestExecution>(val)
            && exp.exact_ref().ok().as_ref() == Some(expected_ref)
        {
            return Ok(Some(exp));
        }
    }
    Ok(None)
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum BlockingPriority {
    SnapshotMismatch = 0,
    StaleEvidence = 1,
    ExecutionMismatch = 2,
    ProjectionInvalid = 3,
    EvidenceAmbiguous = 4,
    ExpectedMissing = 5,
    ClaimContradicted = 6,
    ContractRejected = 7,
    EvidenceUnavailable = 8,
}

impl BlockingPriority {
    const fn reason_code(self) -> ReasonCode {
        match self {
            Self::SnapshotMismatch => ReasonCode::EvidenceSnapshotMismatch,
            Self::StaleEvidence => ReasonCode::StaleEvidence,
            Self::ExecutionMismatch => ReasonCode::EvidenceExecutionMismatch,
            Self::ProjectionInvalid => ReasonCode::EvidenceProjectionInvalid,
            Self::EvidenceAmbiguous => ReasonCode::EvidenceAmbiguous,
            Self::ExpectedMissing => ReasonCode::ExpectedExecutionMissing,
            Self::ClaimContradicted => ReasonCode::ClaimContradicted,
            Self::ContractRejected => ReasonCode::ContractRejected,
            Self::EvidenceUnavailable => ReasonCode::EvidenceUnavailable,
        }
    }

    const fn from_match_reason(reason: ExecutionMatchReason) -> Self {
        match reason {
            ExecutionMatchReason::Matched | ExecutionMatchReason::EvidenceMissing => {
                Self::EvidenceUnavailable
            }
            ExecutionMatchReason::ExpectedExecutionMissing => Self::ExpectedMissing,
            ExecutionMatchReason::EvidenceAmbiguous => Self::EvidenceAmbiguous,
            ExecutionMatchReason::EvidenceProjectionInvalid => Self::ProjectionInvalid,
            ExecutionMatchReason::EvidenceSnapshotMismatch => Self::SnapshotMismatch,
            ExecutionMatchReason::EvidenceExecutionMismatch => Self::ExecutionMismatch,
            ExecutionMatchReason::StaleEvidence => Self::StaleEvidence,
            ExecutionMatchReason::ProcessResultFailed | ExecutionMatchReason::TestCasesFailed => {
                Self::ContractRejected
            }
        }
    }

    const fn from_claim_disposition(disposition: &ClaimTruthDisposition) -> Option<Self> {
        match disposition {
            ClaimTruthDisposition::Pass => None,
            ClaimTruthDisposition::Contradicted { .. } => Some(Self::ClaimContradicted),
            ClaimTruthDisposition::LinkMismatch(r) | ClaimTruthDisposition::Unknown(r) => {
                Some(Self::from_match_reason(*r))
            }
        }
    }
}

struct LoadedActionObservation {
    obs: TestExecutionObservation,
    meta: ObservationMetadata,
}

#[derive(Default)]
struct TruthEvidencePool {
    bindings: BTreeMap<String, SealedExecutionBinding>,
    expectations: Vec<ExpectedTestExecution>,
    observations: Vec<LoadedActionObservation>,
    saw_f008_doc: bool,
    linked_test_obs_count: usize,
    snapshot_mismatch: Option<String>,
    execution_mismatch: Option<String>,
    projection_invalid: Option<String>,
}

fn is_f008_schema_doc(doc: &Value) -> bool {
    matches!(
        doc.get("schema_version").and_then(Value::as_str),
        Some(
            "unleash.expected-test-execution.v1"
                | "unleash.expected-execution-binding.v1"
                | "unleash.test-execution-observation.v1"
                | "unleash.raw-test-observation.v1"
        )
    )
}

#[derive(Clone, Copy)]
struct TruthRulePolicy {
    severity: RuleSeverity,
    on_unknown: OnUnknown,
}

#[derive(Default)]
struct ResolvedTruthSpec {
    has_truth_rules: bool,
    has_unresolved_required_rules: bool,
    requires_claim_rule: bool,
    predicates: Vec<PredicateRef>,
    execution_rules: Vec<TruthRulePolicy>,
    predicate_rules: Vec<(PredicateRef, TruthRulePolicy)>,
    claim_link_rules: Vec<TruthRulePolicy>,
}

impl ResolvedTruthSpec {
    fn required_policies_allow_fail(policies: &[TruthRulePolicy]) -> bool {
        let mut saw_required = false;
        for pol in policies {
            if pol.severity == RuleSeverity::Required {
                saw_required = true;
                if pol.on_unknown != OnUnknown::Fail {
                    return false;
                }
            }
        }
        saw_required
    }

    fn claim_rules_allow_fail(&self) -> bool {
        let mut combined: Vec<TruthRulePolicy> = self
            .predicate_rules
            .iter()
            .map(|(_, policy)| *policy)
            .collect();
        combined.extend_from_slice(&self.claim_link_rules);
        Self::required_policies_allow_fail(&combined)
    }

    fn execution_allows_fail(&self) -> bool {
        if !self.execution_rules.is_empty() {
            return Self::required_policies_allow_fail(&self.execution_rules);
        }
        if !self.predicate_rules.is_empty() || !self.claim_link_rules.is_empty() {
            return self.claim_rules_allow_fail();
        }
        false
    }

    fn predicate_allows_fail(&self, pred: PredicateRef) -> bool {
        let matching: Vec<TruthRulePolicy> = self
            .predicate_rules
            .iter()
            .filter_map(|(p, policy)| (*p == pred).then_some(*policy))
            .collect();
        Self::required_policies_allow_fail(&matching)
    }

    fn claim_eval_allows_fail(&self, claim_pred: Option<PredicateRef>) -> bool {
        match claim_pred {
            Some(cp) if self.predicate_rules.iter().any(|(p, _)| *p == cp) => {
                self.predicate_allows_fail(cp)
            }
            _ => self.claim_rules_allow_fail(),
        }
    }
}

fn record_validated_rule_into_spec(rule: &ValidatedContractRule, spec: &mut ResolvedTruthSpec) {
    if rule.validator != ValidatorKind::JsonSchema {
        spec.has_truth_rules = true;
    }
    let policy = TruthRulePolicy {
        severity: rule.severity,
        on_unknown: rule.on_unknown,
    };
    match &rule.parameters {
        RuleParameters::TestExecutionMatches { .. }
        | RuleParameters::TestObservationMatches { .. }
        | RuleParameters::ObservedProcessExit { .. } => {
            spec.execution_rules.push(policy);
        }
        RuleParameters::ClaimPredicateMatches { predicate_ref, .. } => {
            if rule.severity == RuleSeverity::Required {
                spec.requires_claim_rule = true;
                if !spec.predicates.contains(predicate_ref) {
                    spec.predicates.push(*predicate_ref);
                }
            }
            spec.predicate_rules.push((*predicate_ref, policy));
        }
        RuleParameters::ClaimEvidenceLinks { .. } => {
            if rule.severity == RuleSeverity::Required {
                spec.requires_claim_rule = true;
            }
            spec.claim_link_rules.push(policy);
        }
        _ => {}
    }
}

fn parse_registry_cas_json_strict(
    conn: &Connection,
    artifacts_dir: &Path,
    hash_str: &str,
) -> Option<Value> {
    let digest = hash_str.parse::<Sha256Digest>().ok()?;
    let bytes = read_verified_cas_bytes_conn(conn, artifacts_dir, digest).ok()?;
    std::str::from_utf8(&bytes)
        .ok()
        .and_then(|text| parse_json_value_strict(text).ok())
}

fn resolve_run_entry_skill_contract_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    effective_run: Option<RunId>,
) -> Result<Option<ValidatedContractDefinition>, StoreError> {
    let Some(run_id) = effective_run else {
        return Ok(None);
    };
    let row_opt: Option<(String, String)> = conn
        .query_row(
            "SELECT rv.content_hash, m.project_id
               FROM workflow_runs wr
               JOIN missions m ON m.mission_id = wr.mission_id
               JOIN effective_bundles eb ON eb.bundle_hash = wr.effective_bundle_hash
               JOIN registry_versions rv ON rv.registry_version_id = eb.role_version_id
              WHERE wr.run_id = ?1
              LIMIT 1",
            [run_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((role_hash_str, run_project_id)) = row_opt else {
        return Ok(None);
    };
    let Some(role_val) = parse_registry_cas_json_strict(conn, artifacts_dir, &role_hash_str) else {
        return Ok(None);
    };
    let Some(entry_skill_obj) = role_val.get("entry_skill") else {
        return Ok(None);
    };
    let Some(skill_id) = entry_skill_obj.get("id").and_then(Value::as_str) else {
        return Ok(None);
    };
    let Some(skill_ver) = entry_skill_obj.get("version").and_then(Value::as_i64) else {
        return Ok(None);
    };
    let (scope_kind, scope_owner) = match entry_skill_obj.get("scope") {
        Some(sc) => {
            let kind = sc.get("kind").and_then(Value::as_str).unwrap_or("global");
            let owner = if kind == "project" {
                sc.get("owner_id")
                    .and_then(Value::as_str)
                    .unwrap_or(run_project_id.as_str())
            } else {
                "global"
            };
            (kind, owner)
        }
        None => ("project", run_project_id.as_str()),
    };
    let mut skill_hash_opt: Option<String> = conn
        .query_row(
            "SELECT v.content_hash
               FROM registry_versions v
               JOIN object_records o ON o.object_hash = v.content_hash
              WHERE v.entry_kind = 'skill'
                AND v.entry_id = ?1
                AND v.version = ?2
                AND v.scope_kind = ?3
                AND v.scope_owner_key = ?4
                AND v.publication_state != 'revoked'
                AND o.state = 'live'
              LIMIT 1",
            params![skill_id, skill_ver, scope_kind, scope_owner],
            |r| r.get(0),
        )
        .optional()?;
    if skill_hash_opt.is_none() && entry_skill_obj.get("scope").is_none() {
        skill_hash_opt = conn
            .query_row(
                "SELECT v.content_hash
                   FROM registry_versions v
                   JOIN object_records o ON o.object_hash = v.content_hash
                  WHERE v.entry_kind = 'skill'
                    AND v.entry_id = ?1
                    AND v.version = ?2
                    AND v.scope_kind = 'global'
                    AND v.scope_owner_key = 'global'
                    AND v.publication_state != 'revoked'
                    AND o.state = 'live'
                  LIMIT 1",
                params![skill_id, skill_ver],
                |r| r.get(0),
            )
            .optional()?;
    }
    let Some(skill_hash_str) = skill_hash_opt else {
        return Ok(None);
    };
    let Some(skill_val) = parse_registry_cas_json_strict(conn, artifacts_dir, &skill_hash_str)
    else {
        return Ok(None);
    };
    let Some(contract_val) = skill_val.get("contract") else {
        return Ok(None);
    };
    Ok(validate_contract_definition_value(contract_val, ValidatorCatalogVersion::V2).ok())
}

fn collect_profile_rule_map_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    resolved_project: Option<ProjectId>,
    profile_id: &str,
    profile_version: u64,
    entry_contract: Option<&ValidatedContractDefinition>,
) -> Result<BTreeMap<Sha256Digest, ValidatedContractRule>, StoreError> {
    let mut rule_map: BTreeMap<Sha256Digest, ValidatedContractRule> = BTreeMap::new();
    if let Some(ec) = entry_contract
        && ec.contract_id == profile_id
        && ec.version == profile_version
    {
        for rule in &ec.rules {
            let _ = rule_map.entry(rule.digest).or_insert_with(|| rule.clone());
        }
    }
    let proj_str = resolved_project.map(|p| p.to_string());
    let mut stmt = conn.prepare(
        "SELECT v.entry_kind, v.content_hash
           FROM registry_versions v
           JOIN object_records o ON o.object_hash = v.content_hash
          WHERE v.entry_kind IN ('contract', 'skill')
            AND v.publication_state != 'revoked'
            AND o.state = 'live'
            AND ((v.scope_kind = 'global' AND v.scope_owner_key = 'global')
                 OR (?1 IS NOT NULL AND v.scope_kind = 'project' AND v.scope_owner_key = ?1))
          ORDER BY CASE v.scope_kind WHEN 'project' THEN 0 ELSE 1 END ASC, v.version DESC",
    )?;
    let rows = stmt
        .query_map([proj_str], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (kind, hash_str) in rows {
        let Some(doc) = parse_registry_cas_json_strict(conn, artifacts_dir, &hash_str) else {
            continue;
        };
        let contract_val = if kind == "skill" {
            let Some(c) = doc.get("contract") else {
                continue;
            };
            c
        } else if doc.get("schema_version").and_then(Value::as_str)
            == Some("unleash.contract-profile.v1")
        {
            continue;
        } else {
            &doc
        };
        let Ok(validated) =
            validate_contract_definition_value(contract_val, ValidatorCatalogVersion::V2)
        else {
            continue;
        };
        if validated.contract_id == profile_id && validated.version == profile_version {
            for rule in validated.rules {
                let _ = rule_map.entry(rule.digest).or_insert(rule);
            }
        }
    }
    Ok(rule_map)
}

fn resolve_contract_truth_spec_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    contract_doc: Option<&Value>,
    resolved_project: Option<ProjectId>,
    effective_run: Option<RunId>,
) -> Result<ResolvedTruthSpec, StoreError> {
    let mut spec = ResolvedTruthSpec::default();
    let entry_contract = resolve_run_entry_skill_contract_conn(conn, artifacts_dir, effective_run)?;
    let Some(doc) = contract_doc else {
        if let Some(ref ec) = entry_contract {
            for rule in &ec.rules {
                record_validated_rule_into_spec(rule, &mut spec);
            }
        }
        return Ok(spec);
    };
    if doc.get("schema_version").and_then(Value::as_str) == Some("unleash.contract-profile.v1") {
        let profile =
            validate_contract_profile_value(doc).map_err(|err| StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: format!("profil contractuel de référence invalide : {err}"),
            })?;
        for ext in &profile.allowed_extension_validators {
            if *ext != ValidatorKind::JsonSchema {
                spec.has_truth_rules = true;
            }
        }
        let rule_map = collect_profile_rule_map_conn(
            conn,
            artifacts_dir,
            resolved_project,
            &profile.profile_id,
            profile.version,
            entry_contract.as_ref(),
        )?;
        let mut resolved_ids = BTreeSet::new();
        for req in &profile.required_rules {
            if let Some(rule) = rule_map.get(&req.sha256)
                && rule.id == req.id
            {
                let _ = resolved_ids.insert(rule.id.clone());
                record_validated_rule_into_spec(rule, &mut spec);
            } else {
                spec.has_unresolved_required_rules = true;
            }
        }
        if let Some(ref ec) = entry_contract
            && ec.contract_id == profile.profile_id
            && ec.version == profile.version
        {
            for rule in &ec.rules {
                if !resolved_ids.contains(&rule.id) {
                    record_validated_rule_into_spec(rule, &mut spec);
                }
            }
        }
        return Ok(spec);
    }

    let validated =
        validate_contract_definition_value(doc, ValidatorCatalogVersion::V2).map_err(|err| {
            StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: format!("contrat de référence invalide : {err}"),
            }
        })?;
    for rule in &validated.rules {
        record_validated_rule_into_spec(rule, &mut spec);
    }
    Ok(spec)
}

fn collect_target_scope(
    payload: &RecordJudgmentPayload,
    linked_obs: &[VerifiedJudgmentObs],
    linked_claims: &[VerifiedJudgmentClaim],
) -> (BTreeSet<String>, BTreeSet<String>, BTreeSet<String>) {
    let mut actions = BTreeSet::new();
    let mut binding_ids = BTreeSet::new();
    if let Some(aid) = payload.action_id {
        let _ = actions.insert(aid.to_string());
    }
    for obs in linked_obs {
        if let Some(ref aid) = obs.action_id {
            let _ = actions.insert(aid.clone());
        }
        if let Some(ref doc) = obs.doc {
            if let Some(bid) = doc
                .get("execution_binding_id")
                .or_else(|| doc.get("binding_id"))
                .and_then(Value::as_str)
            {
                let _ = binding_ids.insert(bid.to_owned());
            }
            if let Some(aid) = doc.get("action_id").and_then(Value::as_str) {
                let _ = actions.insert(aid.to_owned());
            }
        }
    }
    for claim in linked_claims {
        if let Some(ref aid) = claim.action_id {
            let _ = actions.insert(aid.clone());
        }
        if let Some(bid) = claim
            .doc
            .pointer("/proposition/execution_binding_id")
            .and_then(Value::as_str)
        {
            let _ = binding_ids.insert(bid.to_owned());
        }
    }
    let linked_ev_ids = linked_obs
        .iter()
        .map(|o| o.evidence_id.to_string())
        .collect();
    (actions, binding_ids, linked_ev_ids)
}

fn append_sealed_binding_query(
    conn: &Connection,
    sql: &str,
    stream_str: &str,
    keys: &[&str],
    raw: &mut BTreeMap<i64, (String, String)>,
) -> Result<(), StoreError> {
    let mut stmt = conn.prepare(sql)?;
    for key in keys {
        let rows = stmt
            .query_map(params![stream_str, key], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for (seq, stream, payload_json) in rows {
            let _ = raw.insert(seq, (stream, payload_json));
        }
    }
    Ok(())
}

fn collect_sealed_binding_events_conn(
    conn: &Connection,
    effective_run: Option<RunId>,
    daemon_stream_id: StreamId,
    target_actions: &BTreeSet<String>,
    mentioned_bindings: &BTreeSet<String>,
) -> Result<BTreeMap<i64, (String, String)>, StoreError> {
    let run_str = effective_run.map(|r| r.to_string());
    let stream_str = daemon_stream_id.to_string();
    let mut raw_events: BTreeMap<i64, (String, String)> = BTreeMap::new();
    if let Some(ref rs) = run_str {
        append_sealed_binding_query(
            conn,
            "SELECT sequence, stream_id, payload_json FROM events
              WHERE event_type = 'ExecutionBindingSealed' AND stream_id = ?1
                AND json_extract(payload_json, '$.run_id') = ?2 ORDER BY sequence ASC",
            &stream_str,
            &[rs.as_str()],
            &mut raw_events,
        )?;
    }
    let act_keys: Vec<&str> = target_actions.iter().map(String::as_str).collect();
    if !act_keys.is_empty() {
        append_sealed_binding_query(
            conn,
            "SELECT sequence, stream_id, payload_json FROM events
              WHERE event_type = 'ExecutionBindingSealed' AND stream_id = ?1
                AND json_extract(payload_json, '$.action_id') = ?2 ORDER BY sequence ASC",
            &stream_str,
            &act_keys,
            &mut raw_events,
        )?;
    }
    let bind_keys: Vec<&str> = mentioned_bindings.iter().map(String::as_str).collect();
    if !bind_keys.is_empty() {
        append_sealed_binding_query(
            conn,
            "SELECT sequence, stream_id, payload_json FROM events
              WHERE event_type = 'ExecutionBindingSealed' AND stream_id = ?1
                AND json_extract(payload_json, '$.binding_id') = ?2 ORDER BY sequence ASC",
            &stream_str,
            &bind_keys,
            &mut raw_events,
        )?;
    }
    Ok(raw_events)
}

fn load_truth_bindings_into_pool_conn(
    conn: &Connection,
    effective_run: Option<RunId>,
    payload_action_id: Option<ActionId>,
    daemon_stream_id: StreamId,
    target_actions: &BTreeSet<String>,
    mentioned_bindings: &BTreeSet<String>,
    pool: &mut TruthEvidencePool,
) -> Result<(), StoreError> {
    let raw_events = collect_sealed_binding_events_conn(
        conn,
        effective_run,
        daemon_stream_id,
        target_actions,
        mentioned_bindings,
    )?;
    for (seq_i64, (stream_id, ev_json)) in raw_events {
        let Ok(ev_val) = parse_json_value_strict(&ev_json) else {
            let _ = pool.projection_invalid.get_or_insert_with(|| {
                String::from("événement ExecutionBindingSealed JSON malformé")
            });
            continue;
        };
        let Some(b_val) = ev_val.get("binding") else {
            let _ = pool.projection_invalid.get_or_insert_with(|| {
                String::from("champ binding absent de l'événement ExecutionBindingSealed")
            });
            continue;
        };
        let mut binding = match serde_json::from_value::<SealedExecutionBinding>(b_val.clone()) {
            Ok(b) => b,
            Err(err) => {
                let _ = pool
                    .projection_invalid
                    .get_or_insert_with(|| format!("binding scellé malformé : {err}"));
                continue;
            }
        };
        let matches_scope = target_actions.contains(&binding.action_id)
            || mentioned_bindings.contains(&binding.binding_id)
            || (payload_action_id.is_none() && effective_run.is_some());
        if !matches_scope {
            continue;
        }
        let Ok(seq_u64) = u64::try_from(seq_i64) else {
            let _ = pool
                .projection_invalid
                .get_or_insert_with(|| String::from("séquence ExecutionBindingSealed négative"));
            continue;
        };
        binding.sealed_cursor = SealedCursor {
            stream_id,
            sequence: seq_u64,
        };
        if let Err(err) = binding.validate() {
            let _ = pool
                .projection_invalid
                .get_or_insert_with(|| format!("invariants de binding scellé violés : {err}"));
            continue;
        }
        let _ = pool.bindings.insert(binding.binding_id.clone(), binding);
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Ingestion et vérification CAS d'une observation autorisée dans le pool F008"
)]
fn ingest_truth_obs_row_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    payload: &RecordJudgmentPayload,
    linked_ev_ids: &BTreeSet<String>,
    ev_id: &str,
    hash_str: &str,
    available: bool,
    obs_cursor: Option<SealedCursor>,
    pool: &mut TruthEvidencePool,
) {
    let Ok(digest) = hash_str.parse::<Sha256Digest>() else {
        if available {
            let _ = pool
                .projection_invalid
                .get_or_insert_with(|| format!("object_hash invalide sur l'observation {ev_id}"));
        }
        return;
    };
    let Ok(bytes) = read_verified_cas_bytes_conn(conn, artifacts_dir, digest) else {
        if available {
            let _ = pool.projection_invalid.get_or_insert_with(|| {
                format!("objet CAS d'observation {ev_id} corrompu ou introuvable")
            });
        }
        return;
    };
    let Some(doc) = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|s| parse_json_value_strict(s).ok())
    else {
        if available {
            let _ = pool.projection_invalid.get_or_insert_with(|| {
                format!("document CAS d'observation {ev_id} non JSON strict")
            });
        }
        return;
    };
    if is_f008_schema_doc(&doc) {
        pool.saw_f008_doc = true;
    }
    let is_linked = linked_ev_ids.contains(ev_id);
    match doc.get("schema_version").and_then(Value::as_str) {
        Some("unleash.expected-test-execution.v1") => {
            match serde_json::from_value::<ExpectedTestExecution>(doc) {
                Ok(exp) if exp.validate().is_ok() => pool.expectations.push(exp),
                Ok(_) | Err(_) => {
                    let _ = pool
                        .projection_invalid
                        .get_or_insert_with(|| format!("expected-test-execution {ev_id} invalide"));
                }
            }
        }
        Some("unleash.test-execution-observation.v1") => {
            match serde_json::from_value::<TestExecutionObservation>(doc) {
                Ok(obs) if obs.validate().is_ok() => {
                    if is_linked {
                        pool.linked_test_obs_count = pool.linked_test_obs_count.saturating_add(1);
                        check_obs_subject_vs_judgment(&obs, payload, pool);
                    }
                    pool.observations.push(LoadedActionObservation {
                        obs,
                        meta: ObservationMetadata {
                            observation_cursor: obs_cursor,
                            available,
                            require_observation_cursor: true,
                            ..ObservationMetadata::default()
                        },
                    });
                }
                Ok(_) | Err(_) => {
                    let _ = pool.projection_invalid.get_or_insert_with(|| {
                        format!("observation {ev_id} viole le schéma test-execution-observation")
                    });
                }
            }
        }
        Some("unleash.raw-test-observation.v1") => match parse_raw_test_observation_doc(&doc) {
            Ok((obs, mut meta, _)) => {
                meta.observation_cursor = obs_cursor;
                meta.available = available;
                meta.require_observation_cursor = true;
                if is_linked {
                    pool.linked_test_obs_count = pool.linked_test_obs_count.saturating_add(1);
                    check_obs_subject_vs_judgment(&obs, payload, pool);
                }
                pool.observations
                    .push(LoadedActionObservation { obs, meta });
            }
            Err(err) => {
                let _ = pool
                    .projection_invalid
                    .get_or_insert_with(|| format!("observation brute {ev_id} invalide : {err}"));
            }
        },
        _ => {}
    }
}

fn check_obs_subject_vs_judgment(
    obs: &TestExecutionObservation,
    payload: &RecordJudgmentPayload,
    pool: &mut TruthEvidencePool,
) {
    if obs.subject.snapshot_ref.sha256.hex() != payload.subject.snapshot_ref.sha256
        || obs.subject.snapshot_ref.id != payload.subject.snapshot_ref.id
    {
        let _ = pool.snapshot_mismatch.get_or_insert_with(|| {
            format!(
                "snapshot de l'observation {} diverge du sujet du jugement",
                obs.observation_id
            )
        });
    } else if obs.subject.subject_id != payload.subject.subject_id
        || obs.subject.subject_revision != payload.subject.subject_revision
        || obs.subject.scope_id != payload.subject.scope_id
        || obs.subject.scope_revision != payload.subject.scope_revision
    {
        let _ = pool.execution_mismatch.get_or_insert_with(|| {
            format!(
                "sujet ou scope de l'observation {} diverge du jugement",
                obs.observation_id
            )
        });
    }
}

fn obs_doc_matches_binding_scope(
    conn: &Connection,
    artifacts_dir: &Path,
    hash_str: &str,
    scope_binding_ids: &BTreeSet<String>,
    scope_exp_refs: &[ExactRef],
) -> bool {
    let Ok(digest) = hash_str.parse::<Sha256Digest>() else {
        return false;
    };
    let Ok(bytes) = read_verified_cas_bytes_conn(conn, artifacts_dir, digest) else {
        return false;
    };
    let Some(doc) = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|s| parse_json_value_strict(s).ok())
    else {
        return false;
    };
    if doc
        .get("execution_binding_id")
        .or_else(|| doc.get("binding_id"))
        .and_then(Value::as_str)
        .is_some_and(|bid| scope_binding_ids.contains(bid))
    {
        return true;
    }
    doc.get("schema_version").and_then(Value::as_str) == Some("unleash.expected-test-execution.v1")
        && serde_json::from_value::<ExpectedTestExecution>(doc)
            .ok()
            .and_then(|exp| exp.exact_ref().ok())
            .is_some_and(|eref| scope_exp_refs.contains(&eref))
}

struct ObsPoolQueryRow {
    ev_id: String,
    hash_str: String,
    avail: String,
    obj_state: Option<String>,
    ev_stream_opt: Option<String>,
    ev_seq_opt: Option<i64>,
}

impl ObsPoolQueryRow {
    fn from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            ev_id: r.get(0)?,
            hash_str: r.get(1)?,
            avail: r.get(2)?,
            obj_state: r.get(3)?,
            ev_stream_opt: r.get(4)?,
            ev_seq_opt: r.get(5)?,
        })
    }

    fn ingest_into_pool(
        self,
        conn: &Connection,
        artifacts_dir: &Path,
        payload: &RecordJudgmentPayload,
        linked_ev_ids: &BTreeSet<String>,
        pool: &mut TruthEvidencePool,
    ) {
        let obs_cursor = match (
            self.ev_stream_opt,
            self.ev_seq_opt.and_then(|v| u64::try_from(v).ok()),
        ) {
            (Some(stream_id), Some(sequence)) => Some(SealedCursor {
                stream_id,
                sequence,
            }),
            _ => None,
        };
        let available = self.avail == "available" && self.obj_state.as_deref() == Some("live");
        ingest_truth_obs_row_conn(
            conn,
            artifacts_dir,
            payload,
            linked_ev_ids,
            &self.ev_id,
            &self.hash_str,
            available,
            obs_cursor,
            pool,
        );
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Chargement des observations/attentes sans run_id liées aux bindings du jugement"
)]
fn load_unbound_binding_obs_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    payload: &RecordJudgmentPayload,
    inferred_project: Option<ProjectId>,
    stream_str: &str,
    linked_ev_ids: &BTreeSet<String>,
    scope_binding_ids: &BTreeSet<String>,
    scope_exp_refs: &[ExactRef],
    seen_obs: &mut BTreeSet<String>,
    pool: &mut TruthEvidencePool,
) -> Result<(), StoreError> {
    let proj_str = inferred_project.map(|p| p.to_string());
    let mut bind_stmt = conn.prepare(
        "SELECT e.evidence_id, e.object_hash, e.availability, o.state, ev.stream_id, ev.sequence
           FROM evidence e
           LEFT JOIN principals p ON p.principal_id = e.producer_id
           LEFT JOIN object_records o ON o.object_hash = e.object_hash
           LEFT JOIN actions a ON a.action_id = e.action_id
           LEFT JOIN events ev ON ev.stream_id = ?1
                AND ev.aggregate_type = 'evidence'
                AND ev.aggregate_id = e.evidence_id
                AND ev.event_type = 'ObservationRecorded'
          WHERE e.kind = 'observation'
            AND e.run_id IS NULL
            AND COALESCE(p.principal_kind, CASE WHEN e.producer_id = 'system:harness' THEN 'system' ELSE '' END) IN ('service', 'system')
            AND NOT EXISTS(SELECT 1 FROM evidence s WHERE s.supersedes_id = e.evidence_id)
            AND (?2 IS NULL OR COALESCE(
                a.project_id,
                (SELECT ep.project_id FROM events ep
                  WHERE ep.aggregate_type = 'evidence'
                    AND ep.aggregate_id = e.evidence_id
                    AND ep.project_id IS NOT NULL
                  ORDER BY ep.sequence ASC LIMIT 1)
            ) = ?2)
          ORDER BY COALESCE(ev.sequence, 0) ASC, e.observed_at_ms ASC",
    )?;
    let rows = bind_stmt
        .query_map(params![stream_str, proj_str], ObsPoolQueryRow::from_row)?
        .collect::<Result<Vec<_>, _>>()?;
    for row in rows {
        if seen_obs.contains(&row.ev_id)
            || !obs_doc_matches_binding_scope(
                conn,
                artifacts_dir,
                &row.hash_str,
                scope_binding_ids,
                scope_exp_refs,
            )
        {
            continue;
        }
        let _ = seen_obs.insert(row.ev_id.clone());
        row.ingest_into_pool(conn, artifacts_dir, payload, linked_ev_ids, pool);
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Chargement complet du pool de vérité F008 pour le run, l'action et les bindings liés"
)]
fn load_truth_pool_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    payload: &RecordJudgmentPayload,
    inferred_project: Option<ProjectId>,
    effective_run: Option<RunId>,
    daemon_stream_id: StreamId,
    linked_obs: &[VerifiedJudgmentObs],
    linked_claims: &[VerifiedJudgmentClaim],
) -> Result<TruthEvidencePool, StoreError> {
    let (target_actions, mentioned_bindings, linked_ev_ids) =
        collect_target_scope(payload, linked_obs, linked_claims);
    let mut pool = TruthEvidencePool::default();
    load_truth_bindings_into_pool_conn(
        conn,
        effective_run,
        payload.action_id,
        daemon_stream_id,
        &target_actions,
        &mentioned_bindings,
        &mut pool,
    )?;

    let mut scope_actions = target_actions;
    for binding in pool.bindings.values() {
        let _ = scope_actions.insert(binding.action_id.clone());
    }
    let mut scope_binding_ids = mentioned_bindings;
    scope_binding_ids.extend(pool.bindings.keys().cloned());
    let scope_exp_refs: Vec<ExactRef> = pool
        .bindings
        .values()
        .map(|b| b.expectation_ref.clone())
        .collect();

    let mut seen_obs = BTreeSet::new();
    let run_str = effective_run.map(|r| r.to_string());
    let stream_str = daemon_stream_id.to_string();
    let mut query_stmt = conn.prepare(
        "SELECT e.evidence_id, e.object_hash, e.availability, o.state, ev.stream_id, ev.sequence
           FROM evidence e
           LEFT JOIN principals p ON p.principal_id = e.producer_id
           LEFT JOIN object_records o ON o.object_hash = e.object_hash
           LEFT JOIN events ev ON ev.stream_id = ?4
                AND ev.aggregate_type = 'evidence'
                AND ev.aggregate_id = e.evidence_id
                AND ev.event_type = 'ObservationRecorded'
          WHERE e.kind = 'observation'
            AND COALESCE(p.principal_kind, CASE WHEN e.producer_id = 'system:harness' THEN 'system' ELSE '' END) IN ('service', 'system')
            AND NOT EXISTS(SELECT 1 FROM evidence s WHERE s.supersedes_id = e.evidence_id)
            AND ((?1 IS NOT NULL AND e.action_id = ?1)
                 OR (?2 IS NOT NULL AND e.evidence_id = ?2)
                 OR (?3 IS NOT NULL AND e.run_id = ?3 AND (?5 = 1 OR e.action_id IS NULL)))
          ORDER BY COALESCE(ev.sequence, 0) ASC, e.observed_at_ms ASC",
    )?;

    let mut action_or_ev_keys: Vec<(Option<&str>, Option<&str>, Option<&str>, i64)> = scope_actions
        .iter()
        .map(|a| (Some(a.as_str()), None, None, 0))
        .collect();
    for obs_id in &linked_ev_ids {
        action_or_ev_keys.push((None, Some(obs_id.as_str()), None, 0));
    }
    if let Some(ref rs) = run_str {
        let include_action_rows = i64::from(payload.action_id.is_none());
        action_or_ev_keys.push((None, None, Some(rs.as_str()), include_action_rows));
    }

    for (act_k, ev_k, run_k, include_all_run) in action_or_ev_keys {
        let rows = query_stmt
            .query_map(
                params![act_k, ev_k, run_k, stream_str, include_all_run],
                ObsPoolQueryRow::from_row,
            )?
            .collect::<Result<Vec<_>, _>>()?;
        for row in rows {
            if seen_obs.insert(row.ev_id.clone()) {
                row.ingest_into_pool(conn, artifacts_dir, payload, &linked_ev_ids, &mut pool);
            }
        }
    }

    if effective_run.is_none() && (!scope_binding_ids.is_empty() || !scope_exp_refs.is_empty()) {
        load_unbound_binding_obs_conn(
            conn,
            artifacts_dir,
            payload,
            inferred_project,
            &stream_str,
            &linked_ev_ids,
            &scope_binding_ids,
            &scope_exp_refs,
            &mut seen_obs,
            &mut pool,
        )?;
    }

    Ok(pool)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Chargement d'un claim individuel du périmètre avec vérification CAS, run & projet"
)]
fn load_one_scope_claim_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    judge_actor_ref: &str,
    cid: EvidenceId,
    direct_scope: bool,
    effective_run: Option<RunId>,
    scope_binding_ids: &BTreeSet<String>,
    scope_proj: &mut JudgmentProjectScope,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Option<VerifiedJudgmentClaim>, StoreError> {
    let claim_row = read_judgment_claim_row_conn(conn, cid)?;
    if claim_row.availability != "available" || claim_row.obj_state.as_deref() != Some("live") {
        if !direct_scope {
            return Ok(None);
        }
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceUnavailable),
            message: String::from("claim du périmètre ou objet CAS indisponible"),
        });
    }
    let claim_run = resolve_evidence_run_id(
        claim_row.run_raw.as_deref(),
        claim_row.act_run_raw.as_deref(),
        "evidence.run_id claim invalide",
    )?;
    let digest: Sha256Digest = claim_row.obj_hash_str.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("evidence.object_hash claim invalide"))
    })?;
    let bytes = read_verified_cas_bytes_conn(conn, artifacts_dir, digest)?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|e| StoreError::StorageCorrupt(format!("document claim CAS non UTF-8 : {e}")))?;
    let doc: Value = parse_json_value_strict(text)
        .map_err(|e| StoreError::StorageCorrupt(format!("JSON du claim CAS corrompu : {e}")))?;
    let references_scope_binding = doc
        .pointer("/proposition/execution_binding_id")
        .and_then(Value::as_str)
        .is_some_and(|bid| scope_binding_ids.contains(bid));
    if !direct_scope && !references_scope_binding {
        return Ok(None);
    }
    if let Some(er) = effective_run
        && claim_run != Some(er)
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceSnapshotMismatch),
            message: String::from("divergence de run_id entre claim du périmètre et jugement"),
        });
    }
    if claim_row.producer_id == judge_actor_ref {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: String::from(
                "auto-certification interdite : juge == producteur d'un claim du périmètre",
            ),
        });
    }
    let claim_proj = match claim_row.proj_raw.as_deref() {
        Some(s) => Some(s.parse::<ProjectId>().map_err(|_| {
            StoreError::StorageCorrupt(String::from("projet du claim invalide en base"))
        })?),
        None => doc
            .pointer("/subject/scope_id")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<ProjectId>().ok()),
    };
    track_judgment_evidence_project(scope_proj, claim_proj, allowed)?;
    Ok(Some(VerifiedJudgmentClaim {
        evidence_id: cid,
        action_id: claim_row.action_raw,
        doc,
    }))
}

#[expect(
    clippy::too_many_arguments,
    reason = "Chargement des claims sans run_id liés aux bindings du périmètre"
)]
fn load_unbound_binding_claims_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    judge_actor_ref: &str,
    inferred_project: Option<ProjectId>,
    scope_binding_ids: &BTreeSet<String>,
    seen: &mut BTreeSet<EvidenceId>,
    scope_proj: &mut JudgmentProjectScope,
    allowed: Option<&HashSet<ProjectId>>,
    out: &mut Vec<(VerifiedJudgmentClaim, bool)>,
) -> Result<(), StoreError> {
    let proj_str = inferred_project.map(|p| p.to_string());
    let mut bind_stmt = conn.prepare(
        "SELECT e.evidence_id
           FROM evidence e
           LEFT JOIN actions a ON a.action_id = e.action_id
          WHERE e.kind = 'claim'
            AND e.run_id IS NULL
            AND NOT EXISTS(SELECT 1 FROM evidence s WHERE s.supersedes_id = e.evidence_id)
            AND (?1 IS NULL OR COALESCE(
                a.project_id,
                (SELECT ep.project_id FROM events ep
                  WHERE ep.aggregate_type = 'evidence'
                    AND ep.aggregate_id = e.evidence_id
                    AND ep.project_id IS NOT NULL
                  ORDER BY ep.sequence ASC LIMIT 1)
            ) = ?1)
          ORDER BY e.observed_at_ms ASC",
    )?;
    let ids = bind_stmt
        .query_map([proj_str], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    for id_str in ids {
        let Ok(cid) = id_str.parse::<EvidenceId>() else {
            continue;
        };
        if !seen.insert(cid) {
            continue;
        }
        if let Some(claim) = load_one_scope_claim_conn(
            conn,
            artifacts_dir,
            judge_actor_ref,
            cid,
            false,
            None,
            scope_binding_ids,
            scope_proj,
            allowed,
        )? {
            out.push((claim, false));
        }
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Chargement complet des claims non supplantés du périmètre (ferme l'omission via claim_ids: [])"
)]
fn load_all_scope_claims_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    judge_actor_ref: &str,
    payload: &RecordJudgmentPayload,
    effective_run: Option<RunId>,
    inferred_project: Option<ProjectId>,
    linked_obs: &[VerifiedJudgmentObs],
    linked_claims: &[VerifiedJudgmentClaim],
    pool: &TruthEvidencePool,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Vec<(VerifiedJudgmentClaim, bool)>, StoreError> {
    let mut out = Vec::with_capacity(linked_claims.len());
    let mut seen: BTreeSet<EvidenceId> = BTreeSet::new();
    for lc in linked_claims {
        if seen.insert(lc.evidence_id) {
            out.push((
                VerifiedJudgmentClaim {
                    evidence_id: lc.evidence_id,
                    action_id: lc.action_id.clone(),
                    doc: lc.doc.clone(),
                },
                true,
            ));
        }
    }
    let (target_actions, mentioned_bindings, _) =
        collect_target_scope(payload, linked_obs, linked_claims);
    let mut scope_actions = target_actions;
    for binding in pool.bindings.values() {
        let _ = scope_actions.insert(binding.action_id.clone());
    }
    let mut scope_binding_ids: BTreeSet<String> = pool.bindings.keys().cloned().collect();
    scope_binding_ids.extend(mentioned_bindings);
    for entry in &pool.observations {
        let _ = scope_binding_ids.insert(entry.obs.execution_binding_id.clone());
    }
    let run_str = effective_run.map(|r| r.to_string());
    let mut stmt = conn.prepare(
        "SELECT e.evidence_id, e.action_id, e.run_id
           FROM evidence e
          WHERE e.kind = 'claim'
            AND NOT EXISTS(SELECT 1 FROM evidence s WHERE s.supersedes_id = e.evidence_id)
            AND ((?1 IS NOT NULL AND e.action_id = ?1)
                 OR (?2 IS NOT NULL AND e.run_id = ?2))
          ORDER BY e.observed_at_ms ASC",
    )?;
    let mut keys: Vec<(Option<&str>, Option<&str>)> = scope_actions
        .iter()
        .map(|a| (Some(a.as_str()), None))
        .collect();
    if let Some(ref rs) = run_str {
        keys.push((None, Some(rs.as_str())));
    }
    let mut scope_proj = JudgmentProjectScope::Scoped(inferred_project);
    for (act_k, run_k) in keys {
        let ids = stmt
            .query_map(params![act_k, run_k], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for (id_str, row_action_opt, row_run_opt) in ids {
            let Ok(cid) = id_str.parse::<EvidenceId>() else {
                continue;
            };
            if !seen.insert(cid) {
                continue;
            }
            let same_run_scope = payload.action_id.is_none()
                && run_str.as_deref().is_some()
                && row_run_opt.as_deref() == run_str.as_deref();
            let direct_scope = same_run_scope
                || scope_actions.is_empty()
                || row_action_opt
                    .as_deref()
                    .is_none_or(|a| scope_actions.contains(a));
            if let Some(claim) = load_one_scope_claim_conn(
                conn,
                artifacts_dir,
                judge_actor_ref,
                cid,
                direct_scope,
                effective_run,
                &scope_binding_ids,
                &mut scope_proj,
                allowed,
            )? {
                out.push((claim, false));
            }
        }
    }
    if effective_run.is_none() && !scope_binding_ids.is_empty() {
        load_unbound_binding_claims_conn(
            conn,
            artifacts_dir,
            judge_actor_ref,
            inferred_project,
            &scope_binding_ids,
            &mut seen,
            &mut scope_proj,
            allowed,
            &mut out,
        )?;
    }
    Ok(out)
}

fn find_expectation_for_binding<'a>(
    binding: &SealedExecutionBinding,
    expectations: &'a [ExpectedTestExecution],
) -> Option<&'a ExpectedTestExecution> {
    expectations
        .iter()
        .find(|exp| exp.exact_ref().ok().as_ref() == Some(&binding.expectation_ref))
}

fn collect_obs_for_binding<'a>(
    pool: &'a TruthEvidencePool,
    binding_id: &str,
    binding_opt: Option<&SealedExecutionBinding>,
) -> Vec<(&'a TestExecutionObservation, ObservationMetadata)> {
    pool.observations
        .iter()
        .filter(|entry| {
            entry.obs.execution_binding_id == binding_id
                || binding_opt.is_some_and(|b| entry.obs.action_id == b.action_id)
        })
        .map(|entry| (&entry.obs, entry.meta.clone()))
        .collect()
}

fn eval_single_claim_against_pool(
    claim: &VerifiedJudgmentClaim,
    pool: &TruthEvidencePool,
    contract_preds: &[PredicateRef],
) -> (
    ClaimTruthEvaluation,
    Option<BlockingPriority>,
    Option<PredicateRef>,
    Option<PredicateRef>,
) {
    let parsed = match parse_claim_value(&claim.doc) {
        Ok(c) => c,
        Err(err) => {
            let eval = ClaimTruthEvaluation {
                status: VerdictStatus::Fail,
                disposition: ClaimTruthDisposition::LinkMismatch(
                    ExecutionMatchReason::EvidenceProjectionInvalid,
                ),
                reason_code_name: "EvidenceProjectionInvalid",
                detail: format!("claim {} malformé : {err}", claim.evidence_id),
            };
            return (eval, Some(BlockingPriority::ProjectionInvalid), None, None);
        }
    };
    let (claim_pred_opt, binding_id_opt) = match &parsed.proposition {
        ClaimProposition::Qualitative => (None, None),
        ClaimProposition::ProcessExitCode {
            execution_binding_id,
            ..
        } => (
            Some(PredicateRef {
                id: ClosedPredicateId::ProcessExitCode,
                version: 1,
            }),
            Some(execution_binding_id.as_str()),
        ),
        ClaimProposition::TestExpectationSatisfied {
            execution_binding_id,
            ..
        } => (
            Some(PredicateRef {
                id: ClosedPredicateId::TestExpectationSatisfied,
                version: 1,
            }),
            Some(execution_binding_id.as_str()),
        ),
    };
    let required_pred = match claim_pred_opt {
        Some(cp) if contract_preds.is_empty() || contract_preds.contains(&cp) => cp,
        _ => contract_preds.first().copied().unwrap_or(PredicateRef {
            id: ClosedPredicateId::TestExpectationSatisfied,
            version: 1,
        }),
    };
    let (binding_opt, exp_opt, obs_slice) = match binding_id_opt {
        Some(bid) => {
            let b = pool.bindings.get(bid);
            let e = b.and_then(|binding| find_expectation_for_binding(binding, &pool.expectations));
            (b, e, collect_obs_for_binding(pool, bid, b))
        }
        None => (None, None, Vec::new()),
    };
    let eval = evaluate_claim_predicate(required_pred, binding_opt, exp_opt, &parsed, &obs_slice);
    let prio = BlockingPriority::from_claim_disposition(&eval.disposition);
    let verified_pred = if eval.status == VerdictStatus::Pass {
        claim_pred_opt
    } else {
        None
    };
    (eval, prio, verified_pred, claim_pred_opt)
}

fn collect_judgment_binding_ids(
    pool: &TruthEvidencePool,
    all_claims: &[(VerifiedJudgmentClaim, bool)],
) -> BTreeSet<String> {
    let mut binding_ids: BTreeSet<String> = pool.bindings.keys().cloned().collect();
    for entry in &pool.observations {
        let _ = binding_ids.insert(entry.obs.execution_binding_id.clone());
    }
    for (claim, _) in all_claims {
        if let Some(bid) = claim
            .doc
            .pointer("/proposition/execution_binding_id")
            .and_then(Value::as_str)
        {
            let _ = binding_ids.insert(bid.to_owned());
        }
    }
    binding_ids
}

fn evaluate_binding_executions_against_pool(
    pool: &TruthEvidencePool,
    binding_ids: &BTreeSet<String>,
    statuses: &mut Vec<VerdictStatus>,
    priorities: &mut Vec<(BlockingPriority, String)>,
) -> (Vec<Value>, bool) {
    if binding_ids.is_empty() {
        let eval: ExecutionMatchEvaluation = evaluate_test_execution_matches(None, None, &[]);
        statuses.push(eval.status);
        priorities.push((BlockingPriority::ExpectedMissing, eval.detail.clone()));
        return (
            vec![json!({
                "binding_id": Value::Null,
                "status": "unknown",
                "reason": "ExpectedExecutionMissing",
                "detail": eval.detail,
            })],
            eval.status == VerdictStatus::Unknown,
        );
    }
    let mut exec_checks = Vec::with_capacity(binding_ids.len());
    let mut any_unknown = false;
    for bid in binding_ids {
        let b = pool.bindings.get(bid.as_str());
        let e = b.and_then(|binding| find_expectation_for_binding(binding, &pool.expectations));
        let matching = collect_obs_for_binding(pool, bid, b);
        let eval = evaluate_test_execution_matches(b, e, &matching);
        statuses.push(eval.status);
        if eval.status == VerdictStatus::Unknown {
            any_unknown = true;
        }
        let reason_name = match eval.disposition {
            ExecutionMatchDisposition::Pass => "Matched",
            ExecutionMatchDisposition::Contradicted(r) | ExecutionMatchDisposition::Unknown(r) => {
                priorities.push((BlockingPriority::from_match_reason(r), eval.detail.clone()));
                r.engine_reason_name()
            }
        };
        exec_checks.push(json!({
            "binding_id": bid,
            "status": verdict_status_str_for_judgment(eval.status),
            "reason": reason_name,
            "detail": eval.detail,
        }));
    }
    (exec_checks, any_unknown)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Orchestration complète de vérité F008 lorsque le contrat, le profil ou les preuves sont F008"
)]
fn evaluate_judgment_truth_if_active_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    judge_actor_ref: &str,
    payload: &RecordJudgmentPayload,
    inferred_project: Option<ProjectId>,
    effective_run: Option<RunId>,
    daemon_stream_id: StreamId,
    allowed: Option<&HashSet<ProjectId>>,
    linked_obs: &[VerifiedJudgmentObs],
    linked_claims: &[VerifiedJudgmentClaim],
    contract_doc: Option<&Value>,
) -> Result<Option<Value>, StoreError> {
    let pool = load_truth_pool_conn(
        conn,
        artifacts_dir,
        payload,
        inferred_project,
        effective_run,
        daemon_stream_id,
        linked_obs,
        linked_claims,
    )?;
    let spec = resolve_contract_truth_spec_conn(
        conn,
        artifacts_dir,
        contract_doc,
        inferred_project,
        effective_run,
    )?;
    let truth_mode = pool.saw_f008_doc
        || !pool.bindings.is_empty()
        || spec.has_truth_rules
        || spec.has_unresolved_required_rules;
    if !truth_mode {
        return Ok(None);
    }

    let all_claims = load_all_scope_claims_conn(
        conn,
        artifacts_dir,
        judge_actor_ref,
        payload,
        effective_run,
        inferred_project,
        linked_obs,
        linked_claims,
        &pool,
        allowed,
    )?;
    let scored = score_truth_judgment_checks(&pool, &spec, payload, &all_claims);
    enforce_judgment_verdict_against_truth(
        payload.verdict,
        scored.overall_status,
        scored.allow_violated_on_unknown,
        &scored.priorities,
    )?;

    Ok(Some(json!({
        "overall_status": verdict_status_str_for_judgment(scored.overall_status),
        "execution_checks": scored.exec_checks,
        "claim_checks": scored.claim_checks,
    })))
}

struct ScoredTruthResult {
    overall_status: VerdictStatus,
    allow_violated_on_unknown: bool,
    exec_checks: Vec<Value>,
    claim_checks: Vec<Value>,
    priorities: Vec<(BlockingPriority, String)>,
}

struct TruthScoreAccum {
    statuses: Vec<VerdictStatus>,
    priorities: Vec<(BlockingPriority, String)>,
    all_unknowns_allow_fail: bool,
}

impl Default for TruthScoreAccum {
    fn default() -> Self {
        Self {
            statuses: Vec::new(),
            priorities: Vec::new(),
            all_unknowns_allow_fail: true,
        }
    }
}

fn collect_pool_and_spec_truth_blocks(
    pool: &TruthEvidencePool,
    spec: &ResolvedTruthSpec,
    acc: &mut TruthScoreAccum,
) {
    if let Some(ref msg) = pool.snapshot_mismatch {
        acc.statuses.push(VerdictStatus::Fail);
        acc.priorities
            .push((BlockingPriority::SnapshotMismatch, msg.clone()));
    }
    if let Some(ref msg) = pool.execution_mismatch {
        acc.statuses.push(VerdictStatus::Fail);
        acc.priorities
            .push((BlockingPriority::ExecutionMismatch, msg.clone()));
    }
    if let Some(ref msg) = pool.projection_invalid {
        acc.statuses.push(VerdictStatus::Fail);
        acc.priorities
            .push((BlockingPriority::ProjectionInvalid, msg.clone()));
    }
    if spec.has_unresolved_required_rules {
        acc.statuses.push(VerdictStatus::Unknown);
        acc.all_unknowns_allow_fail = false;
        acc.priorities.push((
            BlockingPriority::ContractRejected,
            String::from("règle requise du profil de contrat non résolue dans le registre épinglé"),
        ));
    }
}

fn collect_unsatisfied_truth_requirements(
    pool: &TruthEvidencePool,
    spec: &ResolvedTruthSpec,
    verdict: JudgmentVerdict,
    all_claims_empty: bool,
    satisfied_preds: &[PredicateRef],
    acc: &mut TruthScoreAccum,
) {
    for req_pred in &spec.predicates {
        if !satisfied_preds.contains(req_pred) {
            acc.statuses.push(VerdictStatus::Unknown);
            if !spec.predicate_allows_fail(*req_pred) {
                acc.all_unknowns_allow_fail = false;
            }
            acc.priorities.push((
                BlockingPriority::EvidenceUnavailable,
                format!(
                    "aucun claim vérifié passant pour le prédicat requis {}@{}",
                    req_pred.id.as_str(),
                    req_pred.version
                ),
            ));
        }
    }
    if spec.requires_claim_rule && all_claims_empty {
        acc.statuses.push(VerdictStatus::Unknown);
        if !spec.claim_rules_allow_fail() {
            acc.all_unknowns_allow_fail = false;
        }
        acc.priorities.push((
            BlockingPriority::EvidenceUnavailable,
            String::from("claim vérifiable requis absent"),
        ));
    }
    if verdict == JudgmentVerdict::Satisfied && pool.linked_test_obs_count == 0 {
        acc.statuses.push(VerdictStatus::Unknown);
        acc.all_unknowns_allow_fail = false;
        let fallback_prio = if pool.bindings.is_empty() {
            BlockingPriority::ExpectedMissing
        } else {
            BlockingPriority::EvidenceUnavailable
        };
        acc.priorities.push((
            fallback_prio,
            String::from(
                "verdict satisfied exige au moins une observation d'exécution de tests vérifiée",
            ),
        ));
    }
}

fn score_truth_judgment_checks(
    pool: &TruthEvidencePool,
    spec: &ResolvedTruthSpec,
    payload: &RecordJudgmentPayload,
    all_claims: &[(VerifiedJudgmentClaim, bool)],
) -> ScoredTruthResult {
    let binding_ids = collect_judgment_binding_ids(pool, all_claims);
    let mut acc = TruthScoreAccum::default();
    collect_pool_and_spec_truth_blocks(pool, spec, &mut acc);

    let (exec_checks, any_exec_unknown) = evaluate_binding_executions_against_pool(
        pool,
        &binding_ids,
        &mut acc.statuses,
        &mut acc.priorities,
    );
    if any_exec_unknown && !spec.execution_allows_fail() {
        acc.all_unknowns_allow_fail = false;
    }
    let (claim_checks, satisfied_preds, all_claim_unknowns_allow_fail) =
        evaluate_all_scope_claims_against_pool(
            pool,
            spec,
            payload,
            all_claims,
            &mut acc.statuses,
            &mut acc.priorities,
        );
    if !all_claim_unknowns_allow_fail {
        acc.all_unknowns_allow_fail = false;
    }
    collect_unsatisfied_truth_requirements(
        pool,
        spec,
        payload.verdict,
        all_claims.is_empty(),
        &satisfied_preds,
        &mut acc,
    );

    let overall_status = if acc.statuses.contains(&VerdictStatus::Fail) {
        VerdictStatus::Fail
    } else if acc.statuses.is_empty() || acc.statuses.contains(&VerdictStatus::Unknown) {
        VerdictStatus::Unknown
    } else {
        VerdictStatus::Pass
    };
    ScoredTruthResult {
        overall_status,
        allow_violated_on_unknown: overall_status == VerdictStatus::Unknown
            && acc.all_unknowns_allow_fail,
        exec_checks,
        claim_checks,
        priorities: acc.priorities,
    }
}

fn evaluate_all_scope_claims_against_pool(
    pool: &TruthEvidencePool,
    spec: &ResolvedTruthSpec,
    payload: &RecordJudgmentPayload,
    all_claims: &[(VerifiedJudgmentClaim, bool)],
    statuses: &mut Vec<VerdictStatus>,
    priorities: &mut Vec<(BlockingPriority, String)>,
) -> (Vec<Value>, Vec<PredicateRef>, bool) {
    let mut claim_checks = Vec::with_capacity(all_claims.len());
    let mut satisfied_preds: Vec<PredicateRef> = Vec::new();
    let mut all_unknowns_allow_fail = true;
    for (claim, is_linked) in all_claims {
        if !is_linked {
            let snap_sha = claim
                .doc
                .pointer("/subject/snapshot_ref/sha256")
                .and_then(Value::as_str);
            if snap_sha != Some(payload.subject.snapshot_ref.sha256.as_str()) {
                statuses.push(VerdictStatus::Fail);
                priorities.push((
                    BlockingPriority::SnapshotMismatch,
                    format!(
                        "snapshot_ref du claim {} diverge du jugement",
                        claim.evidence_id
                    ),
                ));
            }
        }
        let (eval, prio_opt, verified_pred, claim_pred_opt) =
            eval_single_claim_against_pool(claim, pool, &spec.predicates);
        statuses.push(eval.status);
        if eval.status == VerdictStatus::Unknown && !spec.claim_eval_allows_fail(claim_pred_opt) {
            all_unknowns_allow_fail = false;
        }
        if let Some(p) = prio_opt {
            priorities.push((p, eval.detail.clone()));
        }
        if let Some(vp) = verified_pred
            && !satisfied_preds.contains(&vp)
        {
            satisfied_preds.push(vp);
        }
        claim_checks.push(json!({
            "claim_id": claim.evidence_id,
            "linked_in_payload": is_linked,
            "status": verdict_status_str_for_judgment(eval.status),
            "reason": eval.reason_code_name,
            "detail": eval.detail,
        }));
    }
    (claim_checks, satisfied_preds, all_unknowns_allow_fail)
}

fn enforce_judgment_verdict_against_truth(
    verdict: JudgmentVerdict,
    overall_status: VerdictStatus,
    allow_violated_on_unknown: bool,
    priorities: &[(BlockingPriority, String)],
) -> Result<(), StoreError> {
    match verdict {
        JudgmentVerdict::Satisfied if overall_status != VerdictStatus::Pass => {
            let (prio, detail) = priorities
                .iter()
                .min_by_key(|(p, _)| *p)
                .cloned()
                .unwrap_or((
                    BlockingPriority::EvidenceUnavailable,
                    String::from("conditions contractuelles de vérité non satisfaites"),
                ));
            Err(StoreError::ContractViolation {
                reason: Some(prio.reason_code()),
                message: detail,
            })
        }
        JudgmentVerdict::Violated
            if overall_status == VerdictStatus::Pass
                || (overall_status == VerdictStatus::Unknown && !allow_violated_on_unknown) =>
        {
            Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: if overall_status == VerdictStatus::Pass {
                    String::from(
                        "verdict violated refusé : l'exécution et les claims vérifiables sont passants",
                    )
                } else {
                    String::from(
                        "verdict violated refusé : preuve inconnue soumise à une politique on_unknown = block",
                    )
                },
            })
        }
        JudgmentVerdict::Unknown if overall_status != VerdictStatus::Unknown => {
            Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: if overall_status == VerdictStatus::Pass {
                    String::from(
                        "verdict unknown refusé : toutes les preuves observables sont complètes et passantes",
                    )
                } else {
                    String::from(
                        "verdict unknown refusé : une contradiction ou un échec prouvé impose violated",
                    )
                },
            })
        }
        _ => Ok(()),
    }
}

const fn verdict_status_str_for_judgment(status: VerdictStatus) -> &'static str {
    match status {
        VerdictStatus::Pass => "pass",
        VerdictStatus::Fail => "fail",
        VerdictStatus::Unknown => "unknown",
    }
}

fn is_valid_sha256_hex(raw: &str) -> bool {
    raw.len() == 64 && raw.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

// ============================================================================
// Helpers Publication Git (F010) — Phase 1 Intention + Phase 2 CAS Git + Phase 3 Finalisation
// ============================================================================

struct PreparedIntegrationPublish {
    candidate: IntegrationCandidateRecord,
    publication_id: String,
    lease_id: LeaseId,
    lease_epoch: u64,
    auto_acquired_lease: bool,
    action_id: ActionId,
    intent_event_cursor: Option<(StreamId, u64)>,
}

#[expect(
    clippy::too_many_arguments,
    reason = "Phase 1 atomique PublishIntegration : garde daemon, replay, candidat, bail, action et publication in_flight en 1 tx"
)]
#[expect(
    clippy::too_many_lines,
    reason = "Transaction Phase 1 complète garantissant intention durable et bail avant tout effet Git"
)]
fn prepare_and_record_integration_intent_tx(
    store: &UnleashStore,
    cmd: &CommandEnvelope,
    actor_id: &ActorId,
    actor_ref: &str,
    wire_digest: Sha256Digest,
    payload: &PublishIntegrationPayload,
    candidate_id: IntegrationCandidateId,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Option<PreparedIntegrationPublish>, StoreError> {
    let id_gen = Arc::clone(&store.config().id_generator);
    let consumer_ver = store.config().consumer_version.clone();
    let retention_days = store.config().default_receipt_retention_days;
    let payload_owned = payload.clone();
    let cmd_owned = cmd.clone();
    let actor_id_owned = actor_id.clone();
    let actor_ref_owned = actor_ref.to_owned();
    let allowed_owned = allowed.cloned();

    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        let daemon = check_daemon_guard_conn(tx, &cmd_owned, &[])?;
        if let Some(replay) = check_direct_replay_tx(
            tx,
            &actor_id_owned,
            &cmd_owned,
            wire_digest,
            daemon.authority_generation,
        )? {
            let action_id =
                ActionId::from_uuid(derive_uuid(cmd_owned.command_id.as_uuid(), "pub-action"));
            return match replay.db_state {
                ReceiptState::Blocked | ReceiptState::Accepted => {
                    Err(StoreError::ActionOutcomeUnknown {
                        action_id,
                        detail: String::from(
                            "publication outcome_unknown ou interrompue : réconciliation requise",
                        ),
                    })
                }
                ReceiptState::Rejected => Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::TargetMoved),
                    message: String::from(
                        "publication antérieure en échec avéré (état terminal)",
                    ),
                }),
                // Completed et variantes futures terminées : rejeu idempotent du reçu complet.
                _ => Ok(None),
            };
        }

        let cand = validate_integration_candidate_conn(
            tx,
            &cmd_owned,
            &payload_owned,
            candidate_id,
            allowed_owned.as_ref(),
        )?;
        let proj_str = cand.project_id.to_string();
        let cand_str = cand.candidate_id.to_string();
        let _ = check_daemon_guard_conn(tx, &cmd_owned, &[&proj_str, &cand_str])?;

        let action_id =
            ActionId::from_uuid(derive_uuid(cmd_owned.command_id.as_uuid(), "pub-action"));
        let blocking_pub: Option<String> = tx
            .query_row(
                "SELECT state FROM integration_publications
                  WHERE candidate_id = ?1
                    AND state IN ('outcome_unknown', 'published', 'reconciled', 'intended', 'in_flight')
                  ORDER BY CASE state
                             WHEN 'outcome_unknown' THEN 0
                             WHEN 'in_flight' THEN 1
                             WHEN 'intended' THEN 2
                             WHEN 'published' THEN 3
                             ELSE 4
                           END ASC
                  LIMIT 1",
                [&cand_str],
                |r| r.get(0),
            )
            .optional()?;
        match blocking_pub.as_deref() {
            Some("published" | "reconciled") => {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::TerminalImmutable),
                    message: String::from(
                        "candidat déjà publié ou réconcilié (état terminal immutable)",
                    ),
                });
            }
            Some("outcome_unknown" | "intended" | "in_flight") => {
                return Err(StoreError::ActionOutcomeUnknown {
                    action_id,
                    detail: String::from(
                        "publication en cours ou outcome_unknown existante : réconciliation requise avant nouvelle tentative",
                    ),
                });
            }
            _ => {}
        }
        let action_exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM actions WHERE action_id = ?1)",
            [action_id.to_string()],
            |r| r.get(0),
        )?;
        if action_exists {
            return Err(StoreError::ActionOutcomeUnknown {
                action_id,
                detail: String::from(
                    "intention de publication déjà engagée pour cette commande : réconciliation requise",
                ),
            });
        }

        ensure_active_user_principal_tx(
            tx,
            ClientKind::Cli,
            &actor_ref_owned,
            &actor_id_owned,
            now,
        )?;

        let expected_key = format!("{}:{}", cand.repo_id, cand.target.ref_name);
        let (lease_id, lease_epoch, auto_acquired_lease) = match (
            &payload_owned.lease_id,
            payload_owned.lease_epoch,
        ) {
            (Some(lid_str), Some(epoch)) => {
                let lid: LeaseId = lid_str.parse().map_err(|_| StoreError::StaleFence {
                    message: String::from("bail d'intégration invalide"),
                })?;
                verify_existing_lease_tx(tx, &daemon, now, lid, epoch, &expected_key)?;
                (lid, epoch, false)
            }
            (None, None) => {
                let owner_id = format!("publish-integration:{}", cmd_owned.command_id);
                let (lid, epoch) = acquire_git_lease_tx(
                    tx,
                    id_gen.as_ref(),
                    &daemon,
                    now,
                    &expected_key,
                    &owner_id,
                )?;
                (lid, epoch, true)
            }
            _ => {
                return Err(StoreError::InvalidArgument {
                    reason: None,
                    message: String::from("lease_id et lease_epoch doivent être appairés"),
                });
            }
        };

        let payload_hash = canonical_sha256(&json!({
            "candidate_id": cand_str,
            "repo_id": cand.repo_id,
            "target_ref": cand.target.ref_name,
            "new_oid": cand.new_oid,
        }))?
        .as_prefixed_str();
        let scope_id = payload_owned
            .scope_id
            .clone()
            .unwrap_or_else(|| format!("repo:{}", cand.repo_id));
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
                actor_ref_owned,
                payload_hash,
                lease_id.to_string(),
                daemon.authority_generation.to_string(),
                daemon.daemon_epoch,
                i64::try_from(lease_epoch).unwrap_or(0),
                now.as_i64(),
                proj_str,
                scope_id,
                cand_str,
            ],
        )?;

        let pub_base = format!("pub-{cand_str}");
        let base_exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM integration_publications WHERE publication_id = ?1)",
            [&pub_base],
            |r| r.get(0),
        )?;
        let publication_id = if base_exists {
            format!("pub-{cand_str}-{}", cmd_owned.command_id)
        } else {
            pub_base
        };

        let observed_old = match &cand.target.precondition {
            IntegrationTargetPrecondition::ObservedOid(oid) => Some(oid.clone()),
            IntegrationTargetPrecondition::RefAbsent => None,
        };
        let old_oid_json = observed_old.as_ref().map(serde_json::to_string).transpose()?;
        let intent_receipt_id = ReceiptId::from_uuid(id_gen.new_uuid());
        let mut intent_cmd = cmd_owned.clone();
        intent_cmd.command_id =
            CommandId::from_uuid(derive_uuid(cmd_owned.command_id.as_uuid(), "pub-intent"));
        let intent_digest = compute_wire_digest(&intent_cmd).map_err(|_| {
            StoreError::InvariantViolation(String::from("calcul digest intention impossible"))
        })?;
        let cand_rev_i64 = i64::try_from(cand.revision.as_u64()).unwrap_or(0);
        let lease_epoch_i64 = i64::try_from(lease_epoch).unwrap_or(0);

        tx.execute(
            "INSERT INTO integration_publications(
                publication_id, candidate_id, candidate_revision, project_id, repo_id, target_ref,
                action_id, lease_id, lease_epoch, scope_id, state, reconciliation_status,
                observed_old_oid_json, observed_new_oid_json, evidence_id, command_receipt_id,
                revision, created_at_ms, updated_at_ms
             ) VALUES(
                ?1, ?2, ?3, ?4, ?5, ?6,
                ?7, ?8, ?9, ?10, 'in_flight', NULL,
                ?11, NULL, NULL, ?12,
                1, ?13, ?13
             )",
            params![
                publication_id,
                cand_str,
                cand_rev_i64,
                proj_str,
                cand.repo_id,
                cand.target.ref_name,
                action_id.to_string(),
                lease_id.to_string(),
                lease_epoch_i64,
                scope_id,
                old_oid_json,
                intent_receipt_id.to_string(),
                now.as_i64(),
            ],
        )?;

        let seq = insert_direct_event_and_outbox_tx(
            tx,
            &daemon,
            &consumer_ver,
            now,
            id_gen.new_uuid(),
            &actor_ref_owned,
            &actor_id_owned,
            &intent_cmd,
            intent_receipt_id,
            DirectEventParams {
                aggregate_type: "integration_publication",
                aggregate_id: &publication_id,
                aggregate_revision: Revision::new(1),
                event_ordinal: 0,
                event_type: "IntegrationPublishIntended",
                project_id: Some(cand.project_id),
                sensitivity: "project",
                payload: &json!({
                    "publication_id": publication_id,
                    "candidate_id": cand_str,
                    "action_id": action_id.to_string(),
                    "lease_id": lease_id.to_string(),
                    "lease_epoch": lease_epoch,
                    "state": "in_flight",
                    "reconciliation_status": null,
                }),
                outbox_destinations: &["clients"],
            },
        )?;
        let _intent_rcpt = insert_direct_receipt_last_tx(
            tx,
            &daemon,
            retention_days,
            now,
            &actor_id_owned,
            &intent_cmd,
            intent_receipt_id,
            intent_digest,
            cand.candidate_id.as_uuid(),
            Revision::new(1),
            ReceiptState::Accepted,
            Some(seq),
            Some(seq),
            Some(format!("integration-publication:{publication_id}")),
        )?;

        let seq_u64 = u64::try_from(seq).unwrap_or(0);
        Ok(Some(PreparedIntegrationPublish {
            candidate: cand,
            publication_id,
            lease_id,
            lease_epoch,
            auto_acquired_lease,
            action_id,
            intent_event_cursor: Some((daemon.stream_id, seq_u64)),
        }))
    })
}

fn validate_integration_candidate_conn(
    conn: &Connection,
    cmd: &CommandEnvelope,
    payload: &PublishIntegrationPayload,
    candidate_id: IntegrationCandidateId,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<IntegrationCandidateRecord, StoreError> {
    if let Some(ep) = cmd.project_id
        && allowed.is_some_and(|set| !set.contains(&ep))
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }
    let rec = read_integration_candidate_sql(conn, candidate_id)?;
    enforce_target_project_visibility(
        Some(rec.project_id),
        cmd.project_id,
        allowed,
        "candidat d'intégration introuvable",
    )?;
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
    Ok(rec)
}

fn verify_existing_lease_tx(
    conn: &Connection,
    daemon: &DaemonGuardContext,
    now: TimestampMs,
    lease_id: LeaseId,
    expected_epoch: u64,
    expected_key: &str,
) -> Result<(), StoreError> {
    let auth_gen = daemon.authority_generation.to_string();
    let row: Option<(String, String, String, i64, i64, i64, String)> = conn
        .query_row(
            "SELECT authority_generation, resource_kind, resource_key, daemon_epoch, fence,
                    expires_at_ms, state
               FROM resource_leases
              WHERE lease_id = ?1",
            [lease_id.to_string()],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .optional()?;
    let Some((l_auth, l_kind, l_key, l_epoch, l_fence, expires_ms, state)) = row else {
        return Err(StoreError::StaleFence {
            message: String::from("bail d'intégration introuvable"),
        });
    };
    if l_auth != auth_gen
        || l_kind != "git_ref"
        || l_epoch != daemon.daemon_epoch
        || l_key != expected_key
        || state != "held"
        || expires_ms <= now.as_i64()
        || u64::try_from(l_fence).unwrap_or(0) != expected_epoch
    {
        return Err(StoreError::StaleFence {
            message: String::from("bail d'intégration périmé, expiré ou incompatible"),
        });
    }
    let last_fence: i64 = conn.query_row(
        "SELECT last_fence FROM resource_fences
          WHERE authority_generation = ?1 AND resource_kind = 'git_ref' AND resource_key = ?2",
        params![auth_gen, expected_key],
        |r| r.get(0),
    )?;
    if l_fence < last_fence {
        return Err(StoreError::StaleFence {
            message: String::from("fence du bail inférieur à last_fence"),
        });
    }
    Ok(())
}

fn acquire_git_lease_tx(
    tx: &Transaction<'_>,
    id_gen: &dyn unleash_domain::IdGeneratorPort,
    daemon: &DaemonGuardContext,
    now: TimestampMs,
    resource_key: &str,
    owner_id: &str,
) -> Result<(LeaseId, u64), StoreError> {
    let auth_gen = daemon.authority_generation.to_string();
    let existing_active: Option<String> = tx
        .query_row(
            "SELECT lease_id FROM resource_leases
              WHERE authority_generation = ?1 AND resource_kind = 'git_ref' AND resource_key = ?2
                AND state IN ('held', 'suspect', 'reconciling')",
            params![auth_gen, resource_key],
            |r| r.get(0),
        )
        .optional()?;
    if existing_active.is_some() {
        return Err(StoreError::CapacityBlocked(String::from(
            "branche Git déjà verrouillée par un bail actif",
        )));
    }
    let last_fence: Option<i64> = tx
        .query_row(
            "SELECT last_fence FROM resource_fences
              WHERE authority_generation = ?1 AND resource_kind = 'git_ref' AND resource_key = ?2",
            params![auth_gen, resource_key],
            |r| r.get(0),
        )
        .optional()?;
    let next_fence = if let Some(prev) = last_fence {
        let next = prev.saturating_add(1);
        tx.execute(
            "UPDATE resource_fences SET last_fence = ?1
              WHERE authority_generation = ?2 AND resource_kind = 'git_ref' AND resource_key = ?3",
            params![next, auth_gen, resource_key],
        )?;
        next
    } else {
        tx.execute(
            "INSERT INTO resource_fences(authority_generation, resource_kind, resource_key, last_fence)
             VALUES(?1, 'git_ref', ?2, 1)",
            params![auth_gen, resource_key],
        )?;
        1
    };
    let lease_id = LeaseId::from_uuid(id_gen.new_uuid());
    let ttl_ms = 60_000_i64;
    let expires_at = now.as_i64().saturating_add(ttl_ms);
    tx.execute(
        "INSERT INTO resource_leases(
            lease_id, authority_generation, resource_kind, resource_key, owner_type, owner_id,
            daemon_epoch, fence, boot_identity, ttl_ms, last_heartbeat_seq, expires_at_ms, state
         ) VALUES(?1, ?2, 'git_ref', ?3, 'control_plane', ?4, ?5, ?6, ?7, ?8, 0, ?9, 'held')",
        params![
            lease_id.to_string(),
            auth_gen,
            resource_key,
            owner_id,
            daemon.daemon_epoch,
            next_fence,
            daemon.boot_identity,
            ttl_ms,
            expires_at,
        ],
    )?;
    let epoch_u64 = u64::try_from(next_fence).unwrap_or(1);
    Ok((lease_id, epoch_u64))
}

type PublishFinalizeOutcome =
    Result<(CommandReceipt, StreamId, u64, usize), (IpcError, Option<(StreamId, u64)>)>;

#[derive(Debug, Clone, PartialEq, Eq)]
struct GitCasPostObservation {
    observed_new_oid: Option<GitObjectId>,
    inventory_coverage: Option<InventoryCoverageStatus>,
    target_checked_out: Option<bool>,
    git_profile_digest: Option<Sha256Digest>,
    detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum GitCasPublishOutcome {
    VerifiedSuccess {
        observed_old_oid: Option<GitObjectId>,
        observed_new_oid: GitObjectId,
        post: GitCasPostObservation,
    },
    FailedOrUnknown {
        error: IpcError,
        reconciliation_status: &'static str,
        observed_old_oid: Option<GitObjectId>,
        post: GitCasPostObservation,
    },
}

fn finalize_integration_publish(
    store: &UnleashStore,
    cmd: &CommandEnvelope,
    actor_id: &ActorId,
    actor_ref: &str,
    wire_digest: Sha256Digest,
    prepared: &PreparedIntegrationPublish,
    git_outcome: GitCasPublishOutcome,
) -> PublishFinalizeOutcome {
    match git_outcome {
        GitCasPublishOutcome::VerifiedSuccess {
            observed_old_oid,
            observed_new_oid,
            post,
        } => finalize_integration_success(
            store,
            cmd,
            actor_id,
            actor_ref,
            wire_digest,
            prepared,
            observed_old_oid.as_ref(),
            &observed_new_oid,
            &post,
        ),
        GitCasPublishOutcome::FailedOrUnknown {
            error,
            reconciliation_status,
            observed_old_oid,
            post,
        } => finalize_integration_failure(
            store,
            cmd,
            actor_id,
            actor_ref,
            wire_digest,
            prepared,
            observed_old_oid.as_ref(),
            reconciliation_status,
            &post,
            error,
        ),
    }
}

fn classify_finalize_tx_error(
    command_id: CommandId,
    prior_err: Option<IpcError>,
    store_err: &StoreError,
) -> IpcError {
    if matches!(
        store_err,
        StoreError::BuildUnqualified { .. }
            | StoreError::StorageFull(_)
            | StoreError::StorageUnavailable(_)
            | StoreError::StorageCorrupt(_)
            | StoreError::InvariantViolation(_)
            | StoreError::UnsupportedSchemaVersion { .. }
            | StoreError::SqliteSchemaMismatch(_)
            | StoreError::Io(_)
            | StoreError::Json(_)
            | StoreError::CutpointInjected { .. }
    ) {
        return store_error_to_ipc_error(store_err, Some(command_id));
    }
    if let Some(err) = prior_err {
        if err.code == ErrorCode::OutcomeUnknown
            || err.reason_code == Some(ReasonCode::GitOutcomeUnknown)
        {
            return err;
        }
        return IpcError::from_reason(
            ReasonCode::GitOutcomeUnknown,
            format!(
                "Finalisation d'échec Git interrompue ({store_err} ; cause : {}) ; réconciliation requise",
                err.message
            ),
        )
        .with_command_id(command_id);
    }
    IpcError::from_reason(
        ReasonCode::GitOutcomeUnknown,
        "Issue inconnue lors de l'enregistrement final de publication Git ; réconciliation requise",
    )
    .with_command_id(command_id)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Finalisation transactionnelle complète avec preuve CAS post-réobservation"
)]
#[expect(
    clippy::too_many_lines,
    reason = "Transaction atomique complète finalisant observation, publication, bail et reçu réel"
)]
fn finalize_integration_success(
    store: &UnleashStore,
    cmd: &CommandEnvelope,
    actor_id: &ActorId,
    actor_ref: &str,
    wire_digest: Sha256Digest,
    prepared: &PreparedIntegrationPublish,
    observed_old: Option<&GitObjectId>,
    observed_new: &GitObjectId,
    post: &GitCasPostObservation,
) -> PublishFinalizeOutcome {
    let old_oid_json = observed_old
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| {
            tracing::error!(error = %e, "Échec sérialisation observed_old Git");
            (
                store_error_to_ipc_error(&StoreError::from(e), Some(cmd.command_id)),
                None,
            )
        })?;
    let new_oid_json = serde_json::to_string(observed_new).map_err(|e| {
        tracing::error!(error = %e, "Échec sérialisation observed_new Git");
        (
            store_error_to_ipc_error(&StoreError::from(e), Some(cmd.command_id)),
            None,
        )
    })?;
    let ev_id = derive_uuid(cmd.command_id.as_uuid(), "pub-obs-evidence");
    let obs_bytes = canonicalize_to_vec(&json!({
        "kind": "git_publish_observation",
        "candidate_id": prepared.candidate.candidate_id.to_string(),
        "target_ref": prepared.candidate.target.ref_name,
        "expected_new_oid": prepared.candidate.new_oid,
        "observed_old_oid": observed_old,
        "observed_new_oid": observed_new,
        "post_cas_inventory_coverage": post.inventory_coverage,
        "post_cas_target_checked_out": post.target_checked_out,
        "post_cas_git_profile_digest": post.git_profile_digest,
        "action_id": prepared.action_id,
    }))
    .map_err(|_| {
        (
            IpcError::from_reason(
                ReasonCode::GitOutcomeUnknown,
                "Issue inconnue lors de la sérialisation d'observation Git ; réconciliation requise",
            ),
            None,
        )
    })?;
    let staged = stage_cas_handle(
        store,
        &obs_bytes,
        "application/json",
        "evidence",
        &ev_id.to_string(),
    )
    .map_err(|_| {
        (
            IpcError::from_reason(
                ReasonCode::GitOutcomeUnknown,
                "Issue inconnue lors du stockage d'observation Git ; réconciliation requise",
            ),
            None,
        )
    })?;

    let id_gen = Arc::clone(&store.config().id_generator);
    let consumer_ver = store.config().consumer_version.clone();
    let retention_days = store.config().default_receipt_retention_days;
    let staged_tx = staged.clone();
    let cmd_owned = cmd.clone();
    let actor_id_owned = actor_id.clone();
    let actor_ref_owned = actor_ref.to_owned();
    let pub_id = prepared.publication_id.clone();
    let action_id = prepared.action_id;
    let cand = prepared.candidate.clone();
    let lease_id = prepared.lease_id;
    let lease_epoch = prepared.lease_epoch;
    let auto_lease = prepared.auto_acquired_lease;

    let tx_res = store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        let daemon = read_daemon_guard_lineage_tx(tx, &cmd_owned)?;
        if let Some(replay) = check_direct_replay_tx(
            tx,
            &actor_id_owned,
            &cmd_owned,
            wire_digest,
            daemon.authority_generation,
        )? {
            let seq_u64 = replay.receipt.event_cursor.sequence.as_u64();
            return Ok((replay.receipt, daemon.stream_id, seq_u64, false));
        }

        let obj_hash = tx_publish_cas_handle(
            tx,
            id_gen.as_ref(),
            now,
            daemon.authority_generation,
            &staged_tx,
            "evidence",
            &ev_id.to_string(),
            "object_hash",
        )?;
        let git_snap_ref = format!("git-ref:{}", cand.target.ref_name);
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
        tx.execute(
            "UPDATE actions
                SET state = 'observed_success',
                    reconciliation_status = 'effect_observed',
                    revision = revision + 1,
                    updated_at_ms = ?1
              WHERE action_id = ?2",
            params![now.as_i64(), action_id.to_string()],
        )?;

        let final_receipt_id = ReceiptId::from_uuid(id_gen.new_uuid());
        tx.execute(
            "UPDATE integration_publications
                SET state = 'published',
                    reconciliation_status = 'effect_observed',
                    observed_old_oid_json = ?1,
                    observed_new_oid_json = ?2,
                    evidence_id = ?3,
                    command_receipt_id = ?4,
                    revision = revision + 1,
                    updated_at_ms = ?5
              WHERE publication_id = ?6",
            params![
                old_oid_json,
                new_oid_json,
                ev_id.to_string(),
                final_receipt_id.to_string(),
                now.as_i64(),
                pub_id,
            ],
        )?;
        if auto_lease {
            let _ = tx.execute(
                "UPDATE resource_leases
                    SET state = 'released'
                  WHERE lease_id = ?1 AND state IN ('held', 'suspect', 'reconciling')",
                [lease_id.to_string()],
            )?;
        }

        let seq = insert_direct_event_and_outbox_tx(
            tx,
            &daemon,
            &consumer_ver,
            now,
            id_gen.new_uuid(),
            &actor_ref_owned,
            &actor_id_owned,
            &cmd_owned,
            final_receipt_id,
            DirectEventParams {
                aggregate_type: "integration_publication",
                aggregate_id: &pub_id,
                aggregate_revision: Revision::new(2),
                event_ordinal: 0,
                event_type: "IntegrationEffectObserved",
                project_id: Some(cand.project_id),
                sensitivity: "project",
                payload: &json!({
                    "publication_id": pub_id,
                    "candidate_id": cand.candidate_id.to_string(),
                    "action_id": action_id.to_string(),
                    "lease_id": lease_id.to_string(),
                    "lease_epoch": lease_epoch,
                    "state": "published",
                    "reconciliation_status": "effect_observed",
                    "evidence_id": ev_id.to_string(),
                }),
                outbox_destinations: &["clients"],
            },
        )?;
        let receipt = insert_direct_receipt_last_tx(
            tx,
            &daemon,
            retention_days,
            now,
            &actor_id_owned,
            &cmd_owned,
            final_receipt_id,
            wire_digest,
            cand.candidate_id.as_uuid(),
            Revision::new(2),
            ReceiptState::Completed,
            Some(seq),
            Some(seq),
            Some(format!("integration-publication:{pub_id}")),
        )?;
        let seq_u64 = u64::try_from(seq).unwrap_or(0);
        Ok((receipt, daemon.stream_id, seq_u64, true))
    });

    match tx_res {
        Ok((receipt, stream_id, seq, true)) => Ok((receipt, stream_id, seq, 1)),
        Ok((receipt, stream_id, seq, false)) => {
            release_cas_handle(store, &staged);
            Ok((receipt, stream_id, seq, 0))
        }
        Err(store_err) => {
            release_cas_handle(store, &staged);
            tracing::error!(
                error = %store_err,
                publication_id = %prepared.publication_id,
                action_id = %prepared.action_id,
                "Échec SQLite lors de la finalisation de publication Git réussie"
            );
            Err((
                classify_finalize_tx_error(cmd.command_id, None, &store_err),
                None,
            ))
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Journalisation durable failure ou outcome_unknown sous vrai command_id sans libérer le bail sur outcome_unknown"
)]
#[expect(
    clippy::too_many_lines,
    reason = "Finalisation transactionnelle failure/outcome_unknown en une transaction writer unique"
)]
fn finalize_integration_failure(
    store: &UnleashStore,
    cmd: &CommandEnvelope,
    actor_id: &ActorId,
    actor_ref: &str,
    wire_digest: Sha256Digest,
    prepared: &PreparedIntegrationPublish,
    observed_old: Option<&GitObjectId>,
    reconciliation_status: &'static str,
    post: &GitCasPostObservation,
    err: IpcError,
) -> PublishFinalizeOutcome {
    let old_oid_json = observed_old
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| {
            tracing::error!(error = %e, "Échec sérialisation observed_old Git");
            (
                store_error_to_ipc_error(&StoreError::from(e), Some(cmd.command_id)),
                None,
            )
        })?;
    let new_oid_json = post
        .observed_new_oid
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| {
            tracing::error!(error = %e, "Échec sérialisation observed_new Git");
            (
                store_error_to_ipc_error(&StoreError::from(e), Some(cmd.command_id)),
                None,
            )
        })?;
    let is_unknown = err.code == ErrorCode::OutcomeUnknown
        || err.reason_code == Some(ReasonCode::GitOutcomeUnknown)
        || err.code == ErrorCode::InternalFailure;
    let target_action_state = if is_unknown {
        "outcome_unknown"
    } else {
        "observed_failure"
    };
    let target_pub_state = if is_unknown {
        "outcome_unknown"
    } else {
        "failed"
    };
    let target_rec_status = reconciliation_status;
    let target_rcpt_state = if is_unknown {
        ReceiptState::Blocked
    } else {
        ReceiptState::Rejected
    };

    let ev_id = derive_uuid(cmd.command_id.as_uuid(), "pub-obs-evidence");
    let obs_bytes_res = canonicalize_to_vec(&json!({
        "kind": "git_publish_observation",
        "candidate_id": prepared.candidate.candidate_id.to_string(),
        "target_ref": prepared.candidate.target.ref_name,
        "expected_new_oid": prepared.candidate.new_oid,
        "observed_old_oid": observed_old,
        "observed_new_oid": post.observed_new_oid,
        "reconciliation_status": target_rec_status,
        "post_cas_inventory_coverage": post.inventory_coverage,
        "post_cas_target_checked_out": post.target_checked_out,
        "post_cas_git_profile_digest": post.git_profile_digest,
        "detail": post.detail,
        "action_id": prepared.action_id,
    }));
    let staged_opt = obs_bytes_res.ok().and_then(|bytes| {
        stage_cas_handle(
            store,
            &bytes,
            "application/json",
            "evidence",
            &ev_id.to_string(),
        )
        .ok()
    });

    let id_gen = Arc::clone(&store.config().id_generator);
    let consumer_ver = store.config().consumer_version.clone();
    let retention_days = store.config().default_receipt_retention_days;
    let staged_tx = staged_opt.clone();
    let cmd_owned = cmd.clone();
    let actor_id_owned = actor_id.clone();
    let actor_ref_owned = actor_ref.to_owned();
    let pub_id = prepared.publication_id.clone();
    let action_id = prepared.action_id;
    let cand = prepared.candidate.clone();
    let lease_id = prepared.lease_id;
    let lease_epoch = prepared.lease_epoch;
    let auto_lease = prepared.auto_acquired_lease;

    let cursor_res = store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        let daemon = read_daemon_guard_lineage_tx(tx, &cmd_owned)?;
        if check_direct_replay_tx(
            tx,
            &actor_id_owned,
            &cmd_owned,
            wire_digest,
            daemon.authority_generation,
        )?
        .is_some()
        {
            return Ok((None, false));
        }

        let stored_ev_id = if let Some(ref staged_handle) = staged_tx {
            let obj_hash = tx_publish_cas_handle(
                tx,
                id_gen.as_ref(),
                now,
                daemon.authority_generation,
                staged_handle,
                "evidence",
                &ev_id.to_string(),
                "object_hash",
            )?;
            let git_snap_ref = format!("git-ref:{}", cand.target.ref_name);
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
            Some(ev_id.to_string())
        } else {
            None
        };

        tx.execute(
            "UPDATE actions
                SET state = ?1,
                    reconciliation_status = ?2,
                    revision = revision + 1,
                    updated_at_ms = ?3
              WHERE action_id = ?4",
            params![
                target_action_state,
                target_rec_status,
                now.as_i64(),
                action_id.to_string(),
            ],
        )?;

        let final_receipt_id = ReceiptId::from_uuid(id_gen.new_uuid());
        tx.execute(
            "UPDATE integration_publications
                SET state = ?1,
                    reconciliation_status = ?2,
                    observed_old_oid_json = ?3,
                    observed_new_oid_json = ?4,
                    evidence_id = ?5,
                    command_receipt_id = ?6,
                    revision = revision + 1,
                    updated_at_ms = ?7
              WHERE publication_id = ?8",
            params![
                target_pub_state,
                target_rec_status,
                old_oid_json,
                new_oid_json,
                stored_ev_id,
                final_receipt_id.to_string(),
                now.as_i64(),
                pub_id,
            ],
        )?;

        // Règle F010 : ne jamais libérer le bail sur outcome_unknown !
        if !is_unknown && auto_lease {
            let _ = tx.execute(
                "UPDATE resource_leases
                    SET state = 'released'
                  WHERE lease_id = ?1 AND state IN ('held', 'suspect', 'reconciling')",
                [lease_id.to_string()],
            )?;
        }

        let seq = insert_direct_event_and_outbox_tx(
            tx,
            &daemon,
            &consumer_ver,
            now,
            id_gen.new_uuid(),
            &actor_ref_owned,
            &actor_id_owned,
            &cmd_owned,
            final_receipt_id,
            DirectEventParams {
                aggregate_type: "integration_publication",
                aggregate_id: &pub_id,
                aggregate_revision: Revision::new(2),
                event_ordinal: 0,
                event_type: "IntegrationEffectObserved",
                project_id: Some(cand.project_id),
                sensitivity: "project",
                payload: &json!({
                    "publication_id": pub_id,
                    "candidate_id": cand.candidate_id.to_string(),
                    "action_id": action_id.to_string(),
                    "lease_id": lease_id.to_string(),
                    "lease_epoch": lease_epoch,
                    "state": target_pub_state,
                    "reconciliation_status": target_rec_status,
                    "evidence_id": stored_ev_id,
                }),
                outbox_destinations: &["clients"],
            },
        )?;
        let _rcpt = insert_direct_receipt_last_tx(
            tx,
            &daemon,
            retention_days,
            now,
            &actor_id_owned,
            &cmd_owned,
            final_receipt_id,
            wire_digest,
            cand.candidate_id.as_uuid(),
            Revision::new(2),
            target_rcpt_state,
            Some(seq),
            Some(seq),
            Some(format!("integration-publication:{pub_id}")),
        )?;
        let seq_u64 = u64::try_from(seq).unwrap_or(0);
        Ok((Some((daemon.stream_id, seq_u64)), true))
    });

    match cursor_res {
        Ok((cursor, committed)) => {
            if !committed && let Some(ref staged) = staged_opt {
                release_cas_handle(store, staged);
            }
            Err((err, cursor))
        }
        Err(store_err) => {
            if let Some(ref staged) = staged_opt {
                release_cas_handle(store, staged);
            }
            tracing::error!(
                error = %store_err,
                publication_id = %prepared.publication_id,
                action_id = %prepared.action_id,
                "Échec SQLite lors de la finalisation d'échec de publication Git"
            );
            Err((
                classify_finalize_tx_error(cmd.command_id, Some(err), &store_err),
                None,
            ))
        }
    }
}

fn target_is_checked_out_or_reserved(
    inventory: &git_inspector::WorktreeInventory,
    target_ref: &str,
) -> bool {
    inventory.items.iter().any(|item| {
        item.branch_ref.as_deref() == Some(target_ref)
            || item
                .operation_branches
                .iter()
                .any(|operation| operation.branch_ref == target_ref)
    })
}

async fn collect_git_inventory_ipc(
    repo: &Path,
) -> Result<git_inspector::WorktreeInventory, IpcError> {
    git_inspector::collect(repo, None)
        .await
        .map_err(|error| match error {
            git_inspector::InventoryError::GitUnavailable { .. }
            | git_inspector::InventoryError::VersionUnsupported => {
                IpcError::from_reason(ReasonCode::GitVersionUnsupported, error.to_string())
            }
            _ => internal_ipc_error(&error.to_string(), None),
        })
}

async fn reobserve_post_cas_real(
    repo: std::path::PathBuf,
    target_ref: String,
    format: GitObjectFormat,
) -> Result<(GitObjectId, git_inspector::WorktreeInventory), String> {
    let oid = read_direct_ref_oid(&repo, &target_ref, format)
        .await
        .map_err(|err| format!("relecture cible post-CAS échouée : {}", err.message))?;
    let inv = git_inspector::collect(&repo, None)
        .await
        .map_err(|err| format!("réobservation inventaire post-CAS échouée : {err}"))?;
    Ok((oid, inv))
}

fn empty_git_cas_post_observation() -> GitCasPostObservation {
    GitCasPostObservation {
        observed_new_oid: None,
        inventory_coverage: None,
        target_checked_out: None,
        git_profile_digest: None,
        detail: None,
    }
}

struct CasPrecheckOk {
    inventory: git_inspector::WorktreeInventory,
    format: GitObjectFormat,
    before: Option<GitObjectId>,
}

async fn prepare_cas_publication_prechecks(
    repo: &Path,
    target_ref: &str,
    old_oid: Option<&GitObjectId>,
    new_oid: &GitObjectId,
) -> Result<CasPrecheckOk, GitCasPublishOutcome> {
    let pre_old = old_oid.cloned();
    let empty_post = empty_git_cas_post_observation();
    if !is_worktree_branch_ref(target_ref) {
        return Err(GitCasPublishOutcome::FailedOrUnknown {
            error: IpcError::new(
                ErrorCode::InvalidArgument,
                None,
                "La cible doit être une branche Git complète",
                RetryClass::Never,
            ),
            reconciliation_status: "target_diverged",
            observed_old_oid: pre_old,
            post: empty_post,
        });
    }
    let inventory = match collect_git_inventory_ipc(repo).await {
        Ok(inv) => inv,
        Err(error) => {
            return Err(GitCasPublishOutcome::FailedOrUnknown {
                error,
                reconciliation_status: "observation_unavailable",
                observed_old_oid: pre_old,
                post: empty_post,
            });
        }
    };
    if target_is_checked_out_or_reserved(&inventory, target_ref) {
        return Err(GitCasPublishOutcome::FailedOrUnknown {
            error: IpcError::from_reason(
                ReasonCode::TargetCheckedOut,
                "La branche cible est checkout ou réservée par une opération Git",
            ),
            reconciliation_status: "target_diverged",
            observed_old_oid: pre_old,
            post: GitCasPostObservation {
                observed_new_oid: None,
                inventory_coverage: Some(inventory.coverage.status),
                target_checked_out: Some(true),
                git_profile_digest: Some(inventory.git_profile_digest),
                detail: Some(String::from("cible checkout avant CAS")),
            },
        });
    }
    if inventory.coverage.status != InventoryCoverageStatus::Complete {
        return Err(GitCasPublishOutcome::FailedOrUnknown {
            error: IpcError::new(
                ErrorCode::ResourceBusy,
                None,
                "L'inventaire incomplet ne permet pas de déclarer la branche libre",
                RetryClass::AfterRefresh,
            ),
            reconciliation_status: "observation_unavailable",
            observed_old_oid: pre_old,
            post: GitCasPostObservation {
                observed_new_oid: None,
                inventory_coverage: Some(inventory.coverage.status),
                target_checked_out: Some(false),
                git_profile_digest: Some(inventory.git_profile_digest),
                detail: Some(String::from("inventaire incomplet avant CAS")),
            },
        });
    }
    let format = inventory.object_format;
    verify_cas_commit_oids(repo, format, old_oid, new_oid).await?;
    let before = if old_oid.is_some() {
        match read_direct_ref_oid(repo, target_ref, format).await {
            Ok(oid) => Some(oid),
            Err(error) => {
                return Err(GitCasPublishOutcome::FailedOrUnknown {
                    error,
                    reconciliation_status: "observation_unavailable",
                    observed_old_oid: pre_old,
                    post: empty_post,
                });
            }
        }
    } else {
        None
    };
    Ok(CasPrecheckOk {
        inventory,
        format,
        before,
    })
}

async fn verify_cas_commit_oids(
    repo: &Path,
    format: GitObjectFormat,
    old_oid: Option<&GitObjectId>,
    new_oid: &GitObjectId,
) -> Result<(), GitCasPublishOutcome> {
    let pre_old = old_oid.cloned();
    let empty_post = empty_git_cas_post_observation();
    for oid in old_oid.into_iter().chain(std::iter::once(new_oid)) {
        if oid.format != format || oid.is_null() || GitObjectId::parse(format, &oid.hex).is_err() {
            return Err(GitCasPublishOutcome::FailedOrUnknown {
                error: IpcError::new(
                    ErrorCode::InvalidArgument,
                    None,
                    "OID complet non nul au format du dépôt requis",
                    RetryClass::Never,
                ),
                reconciliation_status: "target_diverged",
                observed_old_oid: pre_old,
                post: empty_post,
            });
        }
        let object = match run_git_cas_command(repo, &["cat-file", "-t", &oid.hex]).await {
            Ok(o) => o,
            Err(error) => {
                return Err(GitCasPublishOutcome::FailedOrUnknown {
                    error,
                    reconciliation_status: "observation_unavailable",
                    observed_old_oid: pre_old,
                    post: empty_post,
                });
            }
        };
        if !object.status.success() || object.stdout.as_slice() != b"commit\n" {
            return Err(GitCasPublishOutcome::FailedOrUnknown {
                error: IpcError::new(
                    ErrorCode::InvalidArgument,
                    None,
                    "Un OID d'adoption ne désigne pas un commit",
                    RetryClass::Never,
                ),
                reconciliation_status: "target_diverged",
                observed_old_oid: pre_old,
                post: empty_post,
            });
        }
    }
    Ok(())
}

async fn verify_post_cas_observation(
    repo: &Path,
    target_ref: &str,
    pre_old: Option<GitObjectId>,
    new_oid: &GitObjectId,
    format: GitObjectFormat,
    obs_res: Result<(GitObjectId, git_inspector::WorktreeInventory), String>,
) -> GitCasPublishOutcome {
    let (post_oid, post_inv) = match obs_res {
        Ok(obs) => obs,
        Err(detail) => {
            let fallback_oid = read_direct_ref_oid(repo, target_ref, format).await.ok();
            return GitCasPublishOutcome::FailedOrUnknown {
                error: IpcError::from_reason(
                    ReasonCode::GitOutcomeUnknown,
                    "Réobservation post-CAS impossible ; réconciliation requise",
                ),
                reconciliation_status: "observation_unavailable",
                observed_old_oid: pre_old,
                post: GitCasPostObservation {
                    observed_new_oid: fallback_oid,
                    inventory_coverage: None,
                    target_checked_out: None,
                    git_profile_digest: None,
                    detail: Some(detail),
                },
            };
        }
    };
    let checked_out_now = target_is_checked_out_or_reserved(&post_inv, target_ref);
    if post_inv.coverage.status != InventoryCoverageStatus::Complete {
        return GitCasPublishOutcome::FailedOrUnknown {
            error: IpcError::from_reason(
                ReasonCode::GitOutcomeUnknown,
                "Inventaire post-CAS incomplet ; réconciliation requise",
            ),
            reconciliation_status: "observation_unavailable",
            observed_old_oid: pre_old,
            post: GitCasPostObservation {
                observed_new_oid: Some(post_oid),
                inventory_coverage: Some(post_inv.coverage.status),
                target_checked_out: Some(checked_out_now),
                git_profile_digest: Some(post_inv.git_profile_digest),
                detail: Some(String::from("inventaire post-CAS incomplet")),
            },
        };
    }
    if checked_out_now {
        return GitCasPublishOutcome::FailedOrUnknown {
            error: IpcError::from_reason(
                ReasonCode::GitOutcomeUnknown,
                "La branche cible est devenue checkout ou réservée pendant le CAS ; réconciliation requise",
            ),
            reconciliation_status: "target_diverged",
            observed_old_oid: pre_old,
            post: GitCasPostObservation {
                observed_new_oid: Some(post_oid),
                inventory_coverage: Some(post_inv.coverage.status),
                target_checked_out: Some(true),
                git_profile_digest: Some(post_inv.git_profile_digest),
                detail: Some(String::from("checkout ou opération apparue après CAS")),
            },
        };
    }
    if &post_oid != new_oid {
        let detail = format!(
            "OID réobservé post-CAS ({}) diffère de candidate.new_oid ({})",
            post_oid.hex, new_oid.hex
        );
        return GitCasPublishOutcome::FailedOrUnknown {
            error: IpcError::from_reason(
                ReasonCode::GitOutcomeUnknown,
                "Divergence post-CAS de la branche cible ; réconciliation requise",
            ),
            reconciliation_status: "target_diverged",
            observed_old_oid: pre_old,
            post: GitCasPostObservation {
                observed_new_oid: Some(post_oid),
                inventory_coverage: Some(post_inv.coverage.status),
                target_checked_out: Some(false),
                git_profile_digest: Some(post_inv.git_profile_digest),
                detail: Some(detail),
            },
        };
    }
    GitCasPublishOutcome::VerifiedSuccess {
        observed_old_oid: pre_old,
        observed_new_oid: post_oid.clone(),
        post: GitCasPostObservation {
            observed_new_oid: Some(post_oid),
            inventory_coverage: Some(post_inv.coverage.status),
            target_checked_out: Some(false),
            git_profile_digest: Some(post_inv.git_profile_digest),
            detail: None,
        },
    }
}

fn target_moved_cas_outcome(
    pre: &CasPrecheckOk,
    observed_old_oid: Option<GitObjectId>,
    after_oid: Option<GitObjectId>,
    message: &str,
    detail: &str,
) -> GitCasPublishOutcome {
    GitCasPublishOutcome::FailedOrUnknown {
        error: IpcError::from_reason(ReasonCode::TargetMoved, message),
        reconciliation_status: "target_diverged",
        observed_old_oid,
        post: GitCasPostObservation {
            observed_new_oid: after_oid,
            inventory_coverage: Some(pre.inventory.coverage.status),
            target_checked_out: Some(false),
            git_profile_digest: Some(pre.inventory.git_profile_digest),
            detail: Some(detail.to_owned()),
        },
    }
}

async fn classify_cas_non_zero_exit(
    repo: &Path,
    target_ref: &str,
    old_oid: Option<&GitObjectId>,
    new_oid: &GitObjectId,
    pre: &CasPrecheckOk,
    outcome: &std::process::Output,
) -> GitCasPublishOutcome {
    let pre_old = old_oid.cloned();
    let stderr_text = String::from_utf8_lossy(&outcome.stderr);
    let has_lock_issue = stderr_text.contains(".lock")
        || stderr_text.contains("Unable to create")
        || stderr_text.contains("File exists");
    let after_oid = read_direct_ref_oid(repo, target_ref, pre.format).await.ok();
    if outcome.status.code().is_some() && !has_lock_issue {
        if let (Some(expected_old), Some(before_oid)) = (old_oid, pre.before.as_ref())
            && before_oid != expected_old
            && after_oid.as_ref().is_some_and(|after| after == before_oid)
        {
            return target_moved_cas_outcome(
                pre,
                pre_old,
                after_oid,
                "L'OID courant de la branche diffère de l'ancien OID attendu",
                "cible déplacée avant CAS",
            );
        }
        if after_oid.as_ref().is_some_and(|after| after == new_oid) {
            return GitCasPublishOutcome::FailedOrUnknown {
                error: IpcError::from_reason(
                    ReasonCode::GitOutcomeUnknown,
                    "L'état cible attendu est déjà présent sur la référence ; réconciliation requise",
                ),
                reconciliation_status: "desired_state_present",
                observed_old_oid: pre_old,
                post: GitCasPostObservation {
                    observed_new_oid: after_oid,
                    inventory_coverage: Some(pre.inventory.coverage.status),
                    target_checked_out: Some(false),
                    git_profile_digest: Some(pre.inventory.git_profile_digest),
                    detail: Some(String::from(
                        "état cible déjà présent sur la référence lors du CAS",
                    )),
                },
            };
        }
        if let Some(expected_old) = old_oid {
            let moved_to_other_oid = after_oid
                .as_ref()
                .is_some_and(|after| after != expected_old);
            let ref_deleted = after_oid.is_none()
                && run_git_cas_command(repo, &["show-ref", "--verify", "--quiet", target_ref])
                    .await
                    .is_ok_and(|chk| chk.status.code() == Some(1));
            if moved_to_other_oid || ref_deleted {
                return target_moved_cas_outcome(
                    pre,
                    pre_old,
                    after_oid,
                    "L'OID courant de la branche diffère de l'ancien OID attendu",
                    "cible déplacée avant CAS",
                );
            }
        }
        if old_oid.is_none()
            && run_git_cas_command(repo, &["show-ref", "--verify", "--quiet", target_ref])
                .await
                .is_ok_and(|chk| chk.status.success())
        {
            return target_moved_cas_outcome(
                pre,
                pre_old,
                after_oid,
                "La référence cible existe déjà",
                "référence cible déjà créée avant CAS",
            );
        }
    }
    GitCasPublishOutcome::FailedOrUnknown {
        error: IpcError::from_reason(
            ReasonCode::GitOutcomeUnknown,
            "Issue du CAS Git à réconcilier",
        ),
        reconciliation_status: "outcome_unknown",
        observed_old_oid: pre_old,
        post: GitCasPostObservation {
            observed_new_oid: after_oid,
            inventory_coverage: None,
            target_checked_out: None,
            git_profile_digest: None,
            detail: Some(String::from("issue CAS Git incertaine")),
        },
    }
}

async fn execute_ref_cas_with_observer<F, Fut>(
    repo: &Path,
    target_ref: &str,
    old_oid: Option<&GitObjectId>,
    new_oid: &GitObjectId,
    reobserve: F,
) -> GitCasPublishOutcome
where
    F: FnOnce(std::path::PathBuf, String, GitObjectFormat) -> Fut,
    Fut: std::future::Future<
            Output = Result<(GitObjectId, git_inspector::WorktreeInventory), String>,
        >,
{
    execute_ref_cas_with_hooks(
        repo,
        target_ref,
        old_oid,
        new_oid,
        |_, _, _| async {},
        reobserve,
    )
    .await
}

async fn execute_ref_cas_with_hooks<B, BFut, F, Fut>(
    repo: &Path,
    target_ref: &str,
    old_oid: Option<&GitObjectId>,
    new_oid: &GitObjectId,
    before_cas: B,
    reobserve: F,
) -> GitCasPublishOutcome
where
    B: FnOnce(std::path::PathBuf, String, GitObjectFormat) -> BFut,
    BFut: std::future::Future<Output = ()>,
    F: FnOnce(std::path::PathBuf, String, GitObjectFormat) -> Fut,
    Fut: std::future::Future<
            Output = Result<(GitObjectId, git_inspector::WorktreeInventory), String>,
        >,
{
    let pre = match prepare_cas_publication_prechecks(repo, target_ref, old_oid, new_oid).await {
        Ok(pre) => pre,
        Err(err_outcome) => return err_outcome,
    };
    before_cas(repo.to_path_buf(), target_ref.to_owned(), pre.format).await;
    let expected_cas_old = match old_oid {
        Some(old) => old.hex.as_str(),
        None => match pre.format {
            GitObjectFormat::Sha1 => "0000000000000000000000000000000000000000",
            GitObjectFormat::Sha256 => {
                "0000000000000000000000000000000000000000000000000000000000000000"
            }
        },
    };
    let Ok(outcome) = run_git_cas_command(
        repo,
        &[
            "update-ref",
            "--no-deref",
            target_ref,
            &new_oid.hex,
            expected_cas_old,
        ],
    )
    .await
    else {
        return GitCasPublishOutcome::FailedOrUnknown {
            error: IpcError::from_reason(
                ReasonCode::GitOutcomeUnknown,
                "Issue du CAS Git à réconcilier",
            ),
            reconciliation_status: "outcome_unknown",
            observed_old_oid: old_oid.cloned(),
            post: empty_git_cas_post_observation(),
        };
    };

    if outcome.status.success() {
        let obs_res = reobserve(repo.to_path_buf(), target_ref.to_owned(), pre.format).await;
        return verify_post_cas_observation(
            repo,
            target_ref,
            old_oid.cloned(),
            new_oid,
            pre.format,
            obs_res,
        )
        .await;
    }

    classify_cas_non_zero_exit(repo, target_ref, old_oid, new_oid, &pre, &outcome).await
}

async fn apply_adoption_ref_cas(
    repo: &Path,
    target_ref: &str,
    old_oid: &GitObjectId,
    new_oid: &GitObjectId,
) -> GitCasPublishOutcome {
    execute_ref_cas_with_observer(
        repo,
        target_ref,
        Some(old_oid),
        new_oid,
        reobserve_post_cas_real,
    )
    .await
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
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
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
        return Err(IpcError::from_reason(
            ReasonCode::GitOutcomeUnknown,
            "Délai ou erreur système lors de la commande Git ; réconciliation requise",
        ));
    };
    Ok(output)
}

async fn apply_ref_creation_cas(
    repo: &Path,
    target_ref: &str,
    new_oid: &GitObjectId,
) -> GitCasPublishOutcome {
    execute_ref_cas_with_observer(repo, target_ref, None, new_oid, reobserve_post_cas_real).await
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
        return Err(StoreError::NotFound(String::from(
            "candidat d'intégration introuvable",
        )));
    };
    let rev_u64 = u64::try_from(rev).map_err(|_| {
        StoreError::StorageCorrupt(String::from("integration_candidates.revision négative"))
    })?;
    let proj_rev_u64 = u64::try_from(proj_rev).map_err(|_| {
        StoreError::StorageCorrupt(String::from(
            "integration_candidates.project_revision négative",
        ))
    })?;
    let project_id: ProjectId = proj_str.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("integration_candidates.project_id invalide"))
    })?;
    let git_profile_digest = profile_digest.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from(
            "integration_candidates.git_profile_digest invalide",
        ))
    })?;
    let old_oid: Option<GitObjectId> = old_json
        .as_deref()
        .map(|s| {
            serde_json::from_str(s).map_err(|e| {
                StoreError::StorageCorrupt(format!(
                    "integration_candidates.old_oid_json corrompu : {e}"
                ))
            })
        })
        .transpose()?;
    let source_oid: GitObjectId = serde_json::from_str(&source_json).map_err(|e| {
        StoreError::StorageCorrupt(format!(
            "integration_candidates.source_oid_json corrompu : {e}"
        ))
    })?;
    let new_oid: GitObjectId = serde_json::from_str(&new_json).map_err(|e| {
        StoreError::StorageCorrupt(format!(
            "integration_candidates.new_oid_json corrompu : {e}"
        ))
    })?;
    Ok(IntegrationCandidateRecord {
        candidate_id,
        revision: Revision::new(rev_u64),
        project_id,
        project_revision: Revision::new(proj_rev_u64),
        repo_id,
        repository_root_path: repo_root,
        target: DirectIntegrationTarget {
            ref_name: target_ref,
            precondition: match old_oid {
                Some(oid) => IntegrationTargetPrecondition::ObservedOid(oid),
                None => IntegrationTargetPrecondition::RefAbsent,
            },
            git_profile_digest,
        },
        source_oid,
        new_oid,
    })
}

fn resolve_integration_candidate_uuid_conn(
    conn: &Connection,
    input: &GetIntegrationQuery,
) -> Result<Uuid, StoreError> {
    let resolved_from_pub: Option<Uuid> = if let Some(ref pub_id) = input.integration_id {
        let found: Option<String> = conn
            .query_row(
                "SELECT candidate_id FROM integration_publications WHERE publication_id = ?1",
                [pub_id.trim()],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(cid) = found {
            let parsed = Uuid::parse_str(cid.trim()).map_err(|_| {
                StoreError::StorageCorrupt(String::from(
                    "integration_publications.candidate_id invalide",
                ))
            })?;
            Some(parsed)
        } else {
            let trimmed = pub_id.trim().trim_start_matches("cand-");
            Some(
                Uuid::parse_str(trimmed)
                    .map_err(|_| StoreError::NotFound(String::from("intégration introuvable")))?,
            )
        }
    } else {
        None
    };

    let explicit_cand: Option<Uuid> = if let Some(ref cid) = input.candidate_id {
        let trimmed = cid.trim().trim_start_matches("cand-");
        Some(
            Uuid::parse_str(trimmed)
                .map_err(|_| StoreError::NotFound(String::from("intégration introuvable")))?,
        )
    } else {
        None
    };

    match (resolved_from_pub, explicit_cand) {
        (Some(a), Some(b)) if a != b => Err(StoreError::NotFound(String::from(
            "intégration introuvable",
        ))),
        (Some(a), _) | (None, Some(a)) => Ok(a),
        (None, None) => Err(StoreError::InvalidArgument {
            reason: None,
            message: String::from("integration_id ou candidate_id requis"),
        }),
    }
}

fn read_get_integration_conn(
    conn: &Connection,
    input: &GetIntegrationQuery,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<GetIntegrationResponse, StoreError> {
    if let Some(ep) = explicit_project
        && allowed.is_some_and(|set| !set.contains(&ep))
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }
    let cand_uuid = resolve_integration_candidate_uuid_conn(conn, input)?;

    let cand = read_integration_candidate_sql(conn, IntegrationCandidateId::from_uuid(cand_uuid))?;
    if let Some(ref expected_repo) = input.repo_id
        && expected_repo != &cand.repo_id
    {
        return Err(StoreError::NotFound(String::from(
            "intégration introuvable",
        )));
    }
    enforce_target_project_visibility(
        Some(cand.project_id),
        explicit_project,
        allowed,
        "intégration introuvable",
    )?;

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

fn read_integration_publication_row(
    r: &rusqlite::Row<'_>,
) -> rusqlite::Result<IntegrationPublicationRow> {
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
}

fn decode_integration_publication_row(
    row: IntegrationPublicationRow,
) -> Result<IntegrationPublicationProjection, StoreError> {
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
    ) = row;
    let cand_rev_u64 = u64::try_from(cand_rev).map_err(|_| {
        StoreError::StorageCorrupt(String::from(
            "integration_publications.candidate_revision négative",
        ))
    })?;
    let lease_epoch_u64 = u64::try_from(lease_epoch).map_err(|_| {
        StoreError::StorageCorrupt(String::from("integration_publications.lease_epoch négatif"))
    })?;
    let rev_u64 = u64::try_from(rev).map_err(|_| {
        StoreError::StorageCorrupt(String::from("integration_publications.revision négative"))
    })?;
    let project_id: ProjectId = pid_str.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("integration_publications.project_id invalide"))
    })?;
    let observed_old_oid: Option<GitObjectId> = old_json
        .as_deref()
        .map(|s| {
            serde_json::from_str(s).map_err(|e| {
                StoreError::StorageCorrupt(format!(
                    "integration_publications.observed_old_oid_json corrompu : {e}"
                ))
            })
        })
        .transpose()?;
    let observed_new_oid: Option<GitObjectId> = new_json
        .as_deref()
        .map(|s| {
            serde_json::from_str(s).map_err(|e| {
                StoreError::StorageCorrupt(format!(
                    "integration_publications.observed_new_oid_json corrompu : {e}"
                ))
            })
        })
        .transpose()?;
    Ok(IntegrationPublicationProjection {
        publication_id: pub_id,
        candidate_id: cid,
        candidate_revision: cand_rev_u64,
        project_id,
        repo_id,
        target_ref,
        action_id,
        lease_id,
        lease_epoch: lease_epoch_u64,
        scope_id,
        state: parse_wire_pub_state(&state_str)?,
        reconciliation_status: rec_str
            .as_deref()
            .map(parse_wire_reconcile_status)
            .transpose()?,
        observed_old_oid,
        observed_new_oid,
        evidence_id: ev_id,
        revision: rev_u64,
        created_at_ms: created_ms,
        updated_at_ms: updated_ms,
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
    let rows = stmt.query_map([candidate_id.to_string()], read_integration_publication_row)?;
    let mut publications = Vec::new();
    for row in rows {
        publications.push(decode_integration_publication_row(row?)?);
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
// Helpers Rapports / Exports / Rédaction stricte / CAS / Guards / Receipts
// ============================================================================

fn parse_db_project_id(raw: &str, column: &str) -> Result<ProjectId, StoreError> {
    raw.parse::<ProjectId>()
        .map_err(|_| StoreError::StorageCorrupt(format!("{column} invalide en base")))
}

fn resolve_and_enforce_report_subject_scope_conn(
    conn: &Connection,
    subject_kind: &str,
    subject_id: &str,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Option<ProjectId>, StoreError> {
    if let Some(ep) = explicit_project
        && allowed.is_some_and(|set| !set.contains(&ep))
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }

    let resolved: Option<ProjectId> = match subject_kind {
        "project" => {
            let pid: ProjectId = subject_id
                .parse()
                .map_err(|_| StoreError::InvalidArgument {
                    reason: None,
                    message: String::from("Identifiant de projet invalide dans subject.id"),
                })?;
            let exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM projects WHERE project_id = ?1)",
                [pid.to_string()],
                |r| r.get(0),
            )?;
            if !exists {
                return Err(StoreError::NotFound(String::from(
                    "Sujet de rapport introuvable",
                )));
            }
            Some(pid)
        }
        "mission" => {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT project_id FROM missions WHERE mission_id = ?1",
                    [subject_id],
                    |r| r.get(0),
                )
                .optional()?;
            let pid_str = raw.ok_or_else(|| {
                StoreError::NotFound(String::from("Sujet de rapport introuvable"))
            })?;
            Some(parse_db_project_id(&pid_str, "missions.project_id")?)
        }
        "run" | "automation" => {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT m.project_id
                       FROM workflow_runs r
                       JOIN missions m ON m.mission_id = r.mission_id
                      WHERE r.run_id = ?1",
                    [subject_id],
                    |r| r.get(0),
                )
                .optional()?;
            let pid_str = raw.ok_or_else(|| {
                StoreError::NotFound(String::from("Sujet de rapport introuvable"))
            })?;
            Some(parse_db_project_id(&pid_str, "missions.project_id")?)
        }
        "goal" => {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT project_id FROM goals WHERE goal_id = ?1",
                    [subject_id],
                    |r| r.get(0),
                )
                .optional()?;
            let pid_str = raw.ok_or_else(|| {
                StoreError::NotFound(String::from("Sujet de rapport introuvable"))
            })?;
            Some(parse_db_project_id(&pid_str, "goals.project_id")?)
        }
        "global" | "daemon" => None,
        _ => {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: String::from("Nature de sujet de rapport non supportée"),
            });
        }
    };

    if resolved.is_none() && (explicit_project.is_some() || allowed.is_some()) {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Rapport global interdit sous portée projet restreinte"),
        });
    }
    enforce_target_project_visibility(
        resolved,
        explicit_project,
        allowed,
        "Sujet de rapport introuvable",
    )?;
    Ok(resolved)
}

type ReportRowTuple = (
    String,
    Option<String>,
    String,
    String,
    i64,
    String,
    String,
    i64,
    i64,
    String,
    String,
    String,
    String,
    String,
    String,
    i64,
);

fn read_report_snapshot_row_conn(
    conn: &Connection,
    report_id: Uuid,
) -> Result<ReportSnapshotRecord, StoreError> {
    let row: Option<ReportRowTuple> = conn
        .query_row(
            "SELECT report_id, project_id, subject_kind, subject_id, schema_version,
                    boundary, as_of_stream_id, as_of_sequence, access_policy_revision,
                    format, sections_json, missing_sources_json, content_hash,
                    created_by_principal_id, command_receipt_id, created_at_ms
               FROM report_snapshots
              WHERE report_id = ?1",
            [report_id.to_string()],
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
                    r.get(10)?,
                    r.get(11)?,
                    r.get(12)?,
                    r.get(13)?,
                    r.get(14)?,
                    r.get(15)?,
                ))
            },
        )
        .optional()?;
    let Some(tuple) = row else {
        return Err(StoreError::NotFound(String::from(
            "Rapport scellé introuvable",
        )));
    };
    parse_report_snapshot_row(tuple)
}

fn parse_report_snapshot_row(row: ReportRowTuple) -> Result<ReportSnapshotRecord, StoreError> {
    let (
        rid_str,
        pid_opt,
        subject_kind,
        subject_id,
        schema_ver,
        boundary,
        stream_str,
        stored_seq,
        stored_policy_rev,
        fmt_str,
        sections_json,
        missing_json,
        hash_str,
        creator,
        receipt_str,
        created_at_ms,
    ) = row;

    let parsed_rid = Uuid::parse_str(rid_str.trim()).map_err(|_| {
        StoreError::StorageCorrupt(String::from("report_snapshots.report_id invalide"))
    })?;
    let project_id = pid_opt
        .as_deref()
        .map(|s| parse_db_project_id(s, "report_snapshots.project_id"))
        .transpose()?;
    let schema_version = u32::try_from(schema_ver).map_err(|_| {
        StoreError::StorageCorrupt(String::from("report_snapshots.schema_version invalide"))
    })?;
    let as_of_stream_id: StreamId = stream_str.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("report_snapshots.as_of_stream_id invalide"))
    })?;
    let as_of_seq = u64::try_from(stored_seq).map_err(|_| {
        StoreError::StorageCorrupt(String::from("report_snapshots.as_of_sequence négative"))
    })?;
    let policy_revision = u64::try_from(stored_policy_rev).map_err(|_| {
        StoreError::StorageCorrupt(String::from(
            "report_snapshots.access_policy_revision négative",
        ))
    })?;
    let format = parse_store_report_format_str(&fmt_str)?;
    let sections: Vec<String> = serde_json::from_str(&sections_json).map_err(|e| {
        StoreError::StorageCorrupt(format!("report_snapshots.sections_json corrompu : {e}"))
    })?;
    let missing_sources: Vec<unleash_store::reports::MissingSourceEntry> =
        serde_json::from_str(&missing_json).map_err(|e| {
            StoreError::StorageCorrupt(format!(
                "report_snapshots.missing_sources_json corrompu : {e}"
            ))
        })?;
    let content_hash: Sha256Digest = hash_str.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("report_snapshots.content_hash invalide"))
    })?;
    let command_receipt_id: ReceiptId = receipt_str.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("report_snapshots.command_receipt_id invalide"))
    })?;

    Ok(ReportSnapshotRecord {
        report_id: parsed_rid,
        project_id,
        subject_kind,
        subject_id,
        schema_version,
        boundary,
        as_of_stream_id,
        as_of_sequence: Sequence::new(as_of_seq),
        access_policy_revision: Revision::new(policy_revision),
        format,
        sections,
        missing_sources,
        content_hash,
        created_by_principal_id: creator,
        command_receipt_id,
        created_at_ms: TimestampMs::new(created_at_ms),
    })
}

fn read_cas_bytes_or_missing_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    object_hash: Sha256Digest,
    missing_kind: &str,
) -> Result<(Option<Vec<u8>>, Vec<String>), StoreError> {
    let state: Option<String> = conn
        .query_row(
            "SELECT state FROM object_records WHERE object_hash = ?1",
            [object_hash.as_prefixed_str()],
            |r| r.get(0),
        )
        .optional()?;
    match state.as_deref() {
        None | Some("tombstone" | "deleting" | "prepared") => Ok((
            None,
            vec![format!(
                "{missing_kind}:{} (purged_or_unavailable)",
                object_hash.as_prefixed_str()
            )],
        )),
        Some("live" | "quarantined") => {
            let bytes = read_verified_cas_bytes_conn(conn, artifacts_dir, object_hash)?;
            Ok((Some(bytes), Vec::new()))
        }
        Some(other) => Err(StoreError::StorageCorrupt(format!(
            "object_records.state inconnu : {other}"
        ))),
    }
}

fn collect_report_evidence_refs_conn(
    conn: &Connection,
    report: &ReportSnapshotRecord,
) -> Result<(Vec<Value>, bool), StoreError> {
    let cutoff_ms = report.created_at_ms.as_i64();
    let proj_str = report.project_id.map(|p| p.to_string());
    let mut stmt = conn.prepare(
        "SELECT e.evidence_id, e.kind, e.object_hash, e.snapshot_ref, e.availability, e.observed_at_ms
           FROM evidence e
           LEFT JOIN workflow_runs wr ON wr.run_id = e.run_id
           LEFT JOIN missions wm ON wm.mission_id = wr.mission_id
           LEFT JOIN actions a ON a.action_id = e.action_id
           LEFT JOIN workflow_runs awr ON awr.run_id = a.run_id
           LEFT JOIN missions awm ON awm.mission_id = awr.mission_id
          WHERE e.observed_at_ms <= ?1
            AND (?4 IS NULL OR COALESCE(wm.project_id, a.project_id, awm.project_id) = ?4)
            AND (
                (?2 IN ('run', 'automation') AND COALESCE(e.run_id, a.run_id) = ?3)
                OR (?2 = 'mission' AND COALESCE(wr.mission_id, awr.mission_id) = ?3)
                OR (?2 = 'goal' AND COALESCE(wm.goal_id, awm.goal_id) = ?3)
                OR (?2 = 'project' AND COALESCE(wm.project_id, a.project_id, awm.project_id) = ?3)
                OR (?2 = 'action' AND e.action_id = ?3)
                OR (?2 IN ('global', 'daemon'))
                OR (?2 NOT IN ('run', 'automation', 'mission', 'goal', 'project', 'action', 'global', 'daemon')
                    AND a.subject_kind = ?2 AND a.subject_id = ?3)
            )
          ORDER BY e.observed_at_ms ASC, e.evidence_id ASC
          LIMIT 257",
    )?;
    let mut rows = stmt
        .query_map(
            params![
                cutoff_ms,
                report.subject_kind.as_str(),
                report.subject_id.as_str(),
                proj_str
            ],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;

    let truncated = rows.len() > 256;
    if truncated {
        rows.truncate(256);
    }
    let mut refs = Vec::with_capacity(rows.len());
    for (eid, kind, obj_hash, snap_ref, availability, observed_at_ms) in rows {
        refs.push(json!({
            "evidence_id": eid,
            "kind": kind,
            "object_hash": obj_hash,
            "snapshot_ref": snap_ref.map(|s| redact_secrets_in_text(&s)),
            "availability": availability,
            "observed_at_ms": observed_at_ms,
        }));
    }
    Ok((refs, truncated))
}

fn redact_and_convert_report_bytes(
    report: &ReportSnapshotRecord,
    raw_bytes: &[u8],
    evidence_refs: &[Value],
    target_format: StoreReportFormat,
) -> Result<Vec<u8>, StoreError> {
    if report.format == StoreReportFormat::Json {
        let mut parsed: Value = serde_json::from_slice(raw_bytes).map_err(|e| {
            StoreError::StorageCorrupt(format!("contenu JSON du rapport scellé corrompu : {e}"))
        })?;
        if !evidence_refs.is_empty()
            && let Value::Object(ref mut map) = parsed
        {
            map.insert(
                String::from("evidence_refs"),
                Value::Array(evidence_refs.to_vec()),
            );
        }
        let redacted = redact_secrets_in_json(parsed);
        return convert_redacted_value_to_format(
            &format!("Rapport {}", report.report_id),
            &format!(
                "Sujet : `{}` `{}` | Stream : `{}` @ `{}`",
                redact_secrets_in_text(&report.subject_kind),
                redact_secrets_in_text(&report.subject_id),
                report.as_of_stream_id,
                report.as_of_sequence.as_u64()
            ),
            &redacted,
            target_format,
        );
    }

    let raw_text = String::from_utf8(raw_bytes.to_vec()).map_err(|_| {
        StoreError::StorageCorrupt(String::from("contenu UTF-8 du rapport scellé invalide"))
    })?;
    let redacted_text = redact_secrets_in_text(&raw_text);
    let sanitized_refs = redact_secrets_in_json(Value::Array(evidence_refs.to_vec()));
    match target_format {
        StoreReportFormat::Json => {
            let mut obj = serde_json::Map::new();
            obj.insert(String::from("report_id"), json!(report.report_id));
            obj.insert(String::from("source_format"), json!(report.format.as_str()));
            obj.insert(
                String::from("subject_kind"),
                json!(redact_secrets_in_text(&report.subject_kind)),
            );
            obj.insert(
                String::from("subject_id"),
                json!(redact_secrets_in_text(&report.subject_id)),
            );
            obj.insert(
                String::from("as_of_stream_id"),
                json!(report.as_of_stream_id),
            );
            obj.insert(String::from("as_of_sequence"), json!(report.as_of_sequence));
            obj.insert(String::from("body"), Value::String(redacted_text));
            if !evidence_refs.is_empty() {
                obj.insert(String::from("evidence_refs"), sanitized_refs);
            }
            Ok(canonicalize_to_vec(&Value::Object(obj))?)
        }
        StoreReportFormat::Markdown => {
            let mut md = redacted_text;
            if !evidence_refs.is_empty() {
                let pretty_refs = serde_json::to_string_pretty(&sanitized_refs)?;
                let _ = write!(
                    md,
                    "\n\n## Références de preuves\n\n```json\n{pretty_refs}\n```\n"
                );
            }
            Ok(md.into_bytes())
        }
        StoreReportFormat::Html => {
            let refs_html = if evidence_refs.is_empty() {
                String::new()
            } else {
                let pretty_refs = serde_json::to_string_pretty(&sanitized_refs)?;
                format!(
                    "<section><h2>Références de preuves</h2><pre>{}</pre></section>",
                    escape_html(&pretty_refs)
                )
            };
            if report.format == StoreReportFormat::Html {
                Ok(format!("{redacted_text}{refs_html}").into_bytes())
            } else {
                Ok(format!(
                    "<!doctype html><html><body><h1>Rapport {}</h1><p>{}:{}</p><pre>{}</pre>{}</body></html>",
                    report.report_id,
                    escape_html(&redact_secrets_in_text(&report.subject_kind)),
                    escape_html(&redact_secrets_in_text(&report.subject_id)),
                    escape_html(&redacted_text),
                    refs_html,
                )
                .into_bytes())
            }
        }
    }
}

fn convert_redacted_value_to_format(
    heading: &str,
    subtitle: &str,
    redacted_val: &Value,
    target_format: StoreReportFormat,
) -> Result<Vec<u8>, StoreError> {
    match target_format {
        StoreReportFormat::Json => Ok(canonicalize_to_vec(redacted_val)?),
        StoreReportFormat::Markdown => {
            let pretty = serde_json::to_string_pretty(redacted_val)?;
            let mut md = format!("# {heading}\n\n- {subtitle}\n\n```json\n{pretty}\n```\n");
            if md.ends_with('\n') {
                return Ok(md.into_bytes());
            }
            md.push('\n');
            Ok(md.into_bytes())
        }
        StoreReportFormat::Html => {
            let pretty = serde_json::to_string_pretty(redacted_val)?;
            let html = format!(
                "<!doctype html><html><body><h1>{}</h1><p>{}</p><pre>{}</pre></body></html>",
                escape_html(heading),
                escape_html(subtitle),
                escape_html(&pretty),
            );
            Ok(html.into_bytes())
        }
    }
}

fn is_sensitive_json_key(key: &str) -> bool {
    const PATTERNS: [&str; 22] = [
        "secret",
        "token",
        "password",
        "passwd",
        "api_key",
        "apikey",
        "api-key",
        "authorization",
        "credential",
        "private_key",
        "private-key",
        "access_key",
        "access-key",
        "refresh_token",
        "client_secret",
        "code_verifier",
        "auth_code",
        "bearer",
        "cookie",
        "session_secret",
        "signing_key",
        "oauth_secret",
    ];
    let lower = key.to_ascii_lowercase();
    PATTERNS.iter().any(|pat| lower.contains(pat))
}

fn redact_pem_blocks(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(begin_pos) = rest.find("-----BEGIN ") {
        let Some(head_tail) = rest.get(begin_pos..) else {
            break;
        };
        let Some(header_end) = head_tail
            .get(11..)
            .and_then(|after_begin| after_begin.find("-----"))
            .map(|idx| 11 + idx + 5)
        else {
            out.push_str(rest);
            return out;
        };
        let header = head_tail.get(..header_end).unwrap_or("");
        if !header.to_ascii_uppercase().contains("PRIVATE KEY") {
            let step = begin_pos + header_end;
            out.push_str(rest.get(..step).unwrap_or(""));
            rest = rest.get(step..).unwrap_or("");
            continue;
        }
        out.push_str(rest.get(..begin_pos).unwrap_or(""));
        out.push_str("[REDACTED_PRIVATE_KEY]");
        let after_header = head_tail.get(header_end..).unwrap_or("");
        if let Some(end_marker) = after_header.find("-----END ") {
            let after_end_marker = after_header.get(end_marker + 9..).unwrap_or("");
            if let Some(close_dashes) = after_end_marker.find("-----") {
                rest = after_end_marker.get(close_dashes + 5..).unwrap_or("");
                continue;
            }
        }
        return out;
    }
    out.push_str(rest);
    out
}

fn redact_url_credentials(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(scheme_pos) = rest.find("://") {
        let after_scheme = scheme_pos + 3;
        out.push_str(rest.get(..after_scheme).unwrap_or(""));
        rest = rest.get(after_scheme..).unwrap_or("");
        let authority_end = rest
            .find(|c: char| {
                c.is_whitespace()
                    || matches!(c, '/' | '?' | '#' | '"' | '\'' | ')' | '>' | ',' | ';')
            })
            .unwrap_or(rest.len());
        let authority = rest.get(..authority_end).unwrap_or("");
        if let Some(at_pos) = authority.rfind('@')
            && authority.get(..at_pos).is_some_and(|u| !u.is_empty())
            && authority.get(at_pos + 1..).is_some_and(|h| !h.is_empty())
        {
            out.push_str("[REDACTED]@");
            out.push_str(authority.get(at_pos + 1..).unwrap_or(""));
            rest = rest.get(authority_end..).unwrap_or("");
        }
    }
    out.push_str(rest);
    out
}

const fn is_secret_token_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | '+' | '/' | '=')
}

fn redact_prefixed_tokens(input: &str) -> String {
    const PREFIXES: [&str; 12] = [
        "sk-",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "AKIA",
        "xoxb-",
        "xoxp-",
        "glpat-",
        "eyJ",
    ];
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while let Some(slice) = input.get(i..) {
        if slice.is_empty() {
            break;
        }
        if slice.len() >= 7
            && slice
                .get(..7)
                .is_some_and(|h| h.eq_ignore_ascii_case("bearer "))
        {
            let after = slice.get(7..).unwrap_or("");
            let tok_len = after
                .char_indices()
                .take_while(|(_, c)| is_secret_token_char(*c))
                .last()
                .map_or(0, |(idx, c)| idx + c.len_utf8());
            if tok_len >= 4 {
                out.push_str("Bearer [REDACTED]");
                i += 7 + tok_len;
                continue;
            }
        }
        if slice.len() >= 6
            && slice
                .get(..6)
                .is_some_and(|h| h.eq_ignore_ascii_case("basic "))
        {
            let after = slice.get(6..).unwrap_or("");
            let tok_len = after
                .char_indices()
                .take_while(|(_, c)| is_secret_token_char(*c))
                .last()
                .map_or(0, |(idx, c)| idx + c.len_utf8());
            if tok_len >= 6 {
                out.push_str("Basic [REDACTED]");
                i += 6 + tok_len;
                continue;
            }
        }
        if let Some(prefix) = PREFIXES.iter().find(|p| slice.starts_with(*p)) {
            let prev_ok = i == 0
                || input
                    .get(..i)
                    .and_then(|head| head.chars().next_back())
                    .is_none_or(|c| !c.is_ascii_alphanumeric());
            if prev_ok {
                let after = slice.get(prefix.len()..).unwrap_or("");
                let tok_len = after
                    .char_indices()
                    .take_while(|(_, c)| is_secret_token_char(*c))
                    .last()
                    .map_or(0, |(idx, c)| idx + c.len_utf8());
                let min_len = if *prefix == "eyJ" { 16 } else { 4 };
                if tok_len >= min_len {
                    out.push_str("[REDACTED]");
                    i += prefix.len() + tok_len;
                    continue;
                }
            }
        }
        if let Some(ch) = slice.chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn is_sensitive_kv_key(key: &str) -> bool {
    let norm = key.to_ascii_lowercase().replace('-', "_");
    matches!(
        norm.as_str(),
        "api_key"
            | "apikey"
            | "token"
            | "secret"
            | "password"
            | "passwd"
            | "authorization"
            | "credential"
            | "credentials"
            | "bearer"
            | "cookie"
            | "code_verifier"
            | "auth_code"
    ) || [
        "_token",
        "_secret",
        "_password",
        "_passwd",
        "_api_key",
        "_apikey",
        "_key",
        "_credential",
        "_credentials",
    ]
    .iter()
    .any(|suffix| norm.ends_with(suffix))
}

fn redact_inline_kv_secrets(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while let Some(slice) = input.get(i..) {
        if slice.is_empty() {
            break;
        }
        let prev_ok = i == 0
            || input
                .get(..i)
                .and_then(|head| head.chars().next_back())
                .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_' && c != '-');
        if prev_ok {
            let key_len = slice
                .char_indices()
                .take_while(|(_, c)| c.is_ascii_alphanumeric() || matches!(*c, '_' | '-'))
                .last()
                .map_or(0, |(idx, c)| idx + c.len_utf8());
            if key_len > 0
                && slice.get(key_len..key_len + 1) == Some("=")
                && let Some(key) = slice.get(..key_len)
                && is_sensitive_kv_key(key)
            {
                let after = slice.get(key_len + 1..).unwrap_or("");
                out.push_str(key);
                out.push('=');
                if let Some(quote) = after.chars().next().filter(|c| *c == '"' || *c == '\'')
                    && let Some(after_q) = after.get(1..)
                    && let Some(end_q) = after_q.find(quote)
                    && !after_q
                        .get(..end_q)
                        .is_some_and(|s| s.contains('\n') || s.contains('\r'))
                {
                    out.push(quote);
                    out.push_str("[REDACTED]");
                    out.push(quote);
                    i += key_len + 1 + 1 + end_q + 1;
                    continue;
                }
                let val_len = after
                    .char_indices()
                    .take_while(|(_, c)| {
                        !c.is_whitespace() && !matches!(*c, '&' | ';' | '"' | '\'' | ',' | ')')
                    })
                    .last()
                    .map_or(0, |(idx, c)| idx + c.len_utf8());
                out.push_str("[REDACTED]");
                i += key_len + 1 + val_len;
                continue;
            }
        }
        if let Some(ch) = slice.chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn redact_secrets_in_text(input: &str) -> String {
    let step1 = redact_pem_blocks(input);
    let step2 = redact_url_credentials(&step1);
    let step3 = redact_prefixed_tokens(&step2);
    redact_inline_kv_secrets(&step3)
}

fn redact_secrets_in_json(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                if is_sensitive_json_key(&k) {
                    out.insert(k, Value::String(String::from("[REDACTED]")));
                } else {
                    out.insert(k, redact_secrets_in_json(v));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => {
            Value::Array(items.into_iter().map(redact_secrets_in_json).collect())
        }
        Value::String(s) => Value::String(redact_secrets_in_text(&s)),
        other => other,
    }
}

fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

fn parse_requested_bundle_version(raw: &str) -> Result<u64, StoreError> {
    let trimmed = raw.trim().trim_start_matches('v');
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("latest") {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: String::from("target_ref.version doit être une version exacte"),
        });
    }
    trimmed
        .parse::<u64>()
        .map_err(|_| StoreError::InvalidArgument {
            reason: None,
            message: String::from("target_ref.version invalide"),
        })
}

fn resolve_bundle_registry_version_conn(
    conn: &Connection,
    kind_filter: Option<StudioEntryKind>,
    target_ref: &TypedRef,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<RegistryVersionRecord, StoreError> {
    let version_req = target_ref
        .version
        .as_deref()
        .map(parse_requested_bundle_version)
        .transpose()?;

    match resolve_version_by_ref_conn(conn, kind_filter, target_ref.id.trim()) {
        Ok(rec) => {
            if let Some(expected_ver) = version_req
                && rec.version != expected_ver
            {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::PublicationConflict),
                    message: String::from(
                        "target_ref.version ne correspond pas à la version référencée",
                    ),
                });
            }
            Ok(rec)
        }
        Err(StoreError::NotFound(_)) if version_req.is_some() => {
            let expected_ver = version_req.unwrap_or(0);
            let ver_i64 = i64::try_from(expected_ver).map_err(|_| StoreError::InvalidArgument {
                reason: None,
                message: String::from("target_ref.version hors bornes"),
            })?;
            let kind_str = kind_filter.map(StudioEntryKind::as_str);
            let mut stmt = conn.prepare(
                "SELECT registry_version_id, entry_kind, scope_kind, scope_owner_key, entry_id,
                        version, schema_version, content_hash, publication_state, author_principal_id,
                        discovery_receipt_id, evaluation_report_id, published_at_ms
                   FROM registry_versions
                  WHERE (?1 IS NULL OR entry_kind = ?1)
                    AND entry_id = ?2
                    AND version = ?3
                  ORDER BY CASE scope_kind WHEN 'project' THEN 0 WHEN 'repository' THEN 1 ELSE 2 END ASC",
            )?;
            let rows = stmt
                .query_map(
                    params![kind_str, target_ref.id.trim(), ver_i64],
                    map_registry_version_row_sql,
                )?
                .collect::<Result<Vec<_>, _>>()?;
            for item in rows {
                let rec = item?;
                if check_registry_read_visibility(
                    conn,
                    rec.scope_kind,
                    &rec.scope_owner_key,
                    explicit_project,
                    allowed,
                )? {
                    return Ok(rec);
                }
            }
            Err(StoreError::NotFound(String::from(
                "version de registre introuvable",
            )))
        }
        Err(err) => Err(err),
    }
}

fn check_bundle_scope_kind_match(
    requested: Option<ScopeKind>,
    actual: RegistryScopeKind,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(), StoreError> {
    let Some(req) = requested else {
        return Ok(());
    };
    if req == ScopeKind::Global && allowed.is_some() {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Portée globale refusée sous session projet restreinte"),
        });
    }
    let matches = matches!(
        (req, actual),
        (ScopeKind::Global, RegistryScopeKind::Global)
            | (ScopeKind::Project, RegistryScopeKind::Project)
            | (ScopeKind::Repository, RegistryScopeKind::Repository)
    );
    if !matches {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: String::from("scope_kind demandé incompatible avec l'artefact cible"),
        });
    }
    Ok(())
}

fn collect_dependency_refs_from_json(value: &Value, out: &mut Vec<String>) {
    let Some(obj) = value.as_object() else {
        return;
    };
    for array_key in ["dependencies", "required_skills", "skills", "roles"] {
        if let Some(arr) = obj.get(array_key).and_then(Value::as_array) {
            for item in arr {
                match item {
                    Value::String(s) if !s.trim().is_empty() => out.push(s.trim().to_owned()),
                    Value::Object(m) => {
                        for id_key in [
                            "registry_version_id",
                            "version_id",
                            "skill_version_id",
                            "role_version_id",
                            "id",
                        ] {
                            if let Some(s) = m.get(id_key).and_then(Value::as_str)
                                && !s.trim().is_empty()
                            {
                                out.push(s.trim().to_owned());
                                break;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    if let Some(entry_skill) = obj.get("entry_skill_version_id").and_then(Value::as_str)
        && !entry_skill.trim().is_empty()
    {
        out.push(entry_skill.trim().to_owned());
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "ExportBundle : résolution cible exacte (kind/version/digest/scope_kind), dépendances transitives et rédaction stricte"
)]
fn build_export_bundle_document_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    cmd: &CommandEnvelope,
    payload: &ExportBundlePayload,
    format: StoreReportFormat,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(Uuid, Option<ProjectId>, Vec<u8>), StoreError> {
    if let Some(ep) = cmd.project_id
        && allowed.is_some_and(|set| !set.contains(&ep))
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }
    if payload.scope_kind == Some(ScopeKind::Global) && allowed.is_some() {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("ExportBundle global refusé sous portée projet restreinte"),
        });
    }
    if let Some(ref raw_ver) = payload.target_ref.version {
        let _ = parse_requested_bundle_version(raw_ver)?;
    }

    let mut visited = BTreeSet::new();
    let mut dep_refs = Vec::new();
    let (resolved_project, target_key, artifact_json) = match payload.target_ref.kind.as_str() {
        "role" | "role_version" | "skill" | "skill_version" | "registry_version" | "automation"
        | "automation_version" => {
            let kind_filter = match payload.target_ref.kind.as_str() {
                "role" | "role_version" => Some(StudioEntryKind::Role),
                "skill" | "skill_version" => Some(StudioEntryKind::Skill),
                _ => None,
            };
            let rec = resolve_bundle_registry_version_conn(
                conn,
                kind_filter,
                &payload.target_ref,
                cmd.project_id,
                allowed,
            )?;
            enforce_registry_read_scope(
                conn,
                rec.scope_kind,
                &rec.scope_owner_key,
                cmd.project_id,
                allowed,
            )?;
            check_bundle_scope_kind_match(payload.scope_kind, rec.scope_kind, allowed)?;
            if let Some(expected_digest) = payload.target_ref.digest
                && rec.content_hash != expected_digest
            {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::PublicationConflict),
                    message: String::from(
                        "target_ref.digest ne correspond pas à l'empreinte de la version",
                    ),
                });
            }
            let bytes = read_verified_cas_bytes_conn(conn, artifacts_dir, rec.content_hash)?;
            let doc_val: Value = serde_json::from_slice(&bytes).map_err(|e| {
                StoreError::StorageCorrupt(format!("contenu JSON du bundle corrompu : {e}"))
            })?;
            if payload.include_dependencies {
                collect_dependency_refs_from_json(&doc_val, &mut dep_refs);
            }
            let pid = match rec.scope_kind {
                RegistryScopeKind::Project => Some(parse_db_project_id(
                    &rec.scope_owner_key,
                    "registry_versions.scope_owner_key",
                )?),
                RegistryScopeKind::Repository => cmd.project_id,
                RegistryScopeKind::Global => None,
            };
            visited.insert(rec.registry_version_id.clone());
            let art = json!({
                "kind": rec.entry_kind.as_str(),
                "registry_version_id": rec.registry_version_id,
                "scope_kind": rec.scope_kind.as_str(),
                "scope_owner_key": rec.scope_owner_key,
                "entry_id": rec.entry_id,
                "version": rec.version,
                "publication_state": rec.publication_state.as_str(),
                "content_hash": rec.content_hash.as_prefixed_str(),
                "document": redact_secrets_in_json(doc_val),
            });
            (pid, format!("reg:{}", rec.registry_version_id), art)
        }
        "workflow" | "workflow_version" => {
            let row: Option<(Option<String>, String, String, Option<i64>)> = conn
                .query_row(
                    "SELECT w.publication_project_id, w.visibility, w.content_hash, rv.version
                       FROM workflow_versions w
                       LEFT JOIN registry_versions rv ON rv.registry_version_id = w.registry_version_id
                      WHERE w.workflow_version_id = ?1",
                    [payload.target_ref.id.trim()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            let Some((proj_opt, visibility, hash_str, ver_opt)) = row else {
                return Err(StoreError::NotFound(String::from(
                    "version de workflow introuvable",
                )));
            };
            let pid = proj_opt
                .as_deref()
                .map(|s| parse_db_project_id(s, "workflow_versions.publication_project_id"))
                .transpose()?;
            enforce_target_project_visibility(
                pid,
                cmd.project_id,
                allowed,
                "version de workflow introuvable",
            )?;
            let actual_scope = if pid.is_some() {
                RegistryScopeKind::Project
            } else {
                RegistryScopeKind::Global
            };
            check_bundle_scope_kind_match(payload.scope_kind, actual_scope, allowed)?;
            if let Some(ref raw_ver) = payload.target_ref.version {
                let req_ver = parse_requested_bundle_version(raw_ver)?;
                let actual_ver = ver_opt
                    .map(|v| {
                        u64::try_from(v).map_err(|_| {
                            StoreError::StorageCorrupt(String::from(
                                "registry_versions.version négative",
                            ))
                        })
                    })
                    .transpose()?;
                if actual_ver != Some(req_ver) {
                    return Err(StoreError::ContractViolation {
                        reason: Some(ReasonCode::PublicationConflict),
                        message: String::from(
                            "target_ref.version ne correspond pas à la version de workflow",
                        ),
                    });
                }
            }
            let content_hash: Sha256Digest = hash_str.parse().map_err(|_| {
                StoreError::StorageCorrupt(String::from("workflow_versions.content_hash invalide"))
            })?;
            if let Some(expected_digest) = payload.target_ref.digest
                && content_hash != expected_digest
            {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::PublicationConflict),
                    message: String::from(
                        "target_ref.digest ne correspond pas à l'empreinte du workflow",
                    ),
                });
            }
            let bytes = read_verified_cas_bytes_conn(conn, artifacts_dir, content_hash)?;
            let doc_val: Value = serde_json::from_slice(&bytes).map_err(|e| {
                StoreError::StorageCorrupt(format!("contenu JSON du workflow corrompu : {e}"))
            })?;
            if payload.include_dependencies {
                collect_dependency_refs_from_json(&doc_val, &mut dep_refs);
            }
            let wid = payload.target_ref.id.trim().to_owned();
            visited.insert(wid.clone());
            let art = json!({
                "kind": "workflow_version",
                "workflow_version_id": wid,
                "visibility": visibility,
                "content_hash": content_hash.as_prefixed_str(),
                "document": redact_secrets_in_json(doc_val),
            });
            (pid, format!("wf:{wid}"), art)
        }
        _ => {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: String::from("nature de bundle non supportée"),
            });
        }
    };

    let mut resolved_deps = Vec::new();
    let mut idx = 0_usize;
    while let Some(dep_ref) = dep_refs.get(idx).cloned() {
        idx = idx.saturating_add(1);
        let dep_rec = resolve_version_by_ref_conn(conn, None, &dep_ref)?;
        if !visited.insert(dep_rec.registry_version_id.clone()) {
            continue;
        }
        enforce_registry_read_scope(
            conn,
            dep_rec.scope_kind,
            &dep_rec.scope_owner_key,
            cmd.project_id,
            allowed,
        )?;
        let dep_bytes = read_verified_cas_bytes_conn(conn, artifacts_dir, dep_rec.content_hash)?;
        let dep_val: Value = serde_json::from_slice(&dep_bytes)
            .map_err(|e| StoreError::StorageCorrupt(format!("dépendance JSON corrompue : {e}")))?;
        collect_dependency_refs_from_json(&dep_val, &mut dep_refs);
        resolved_deps.push(json!({
            "kind": dep_rec.entry_kind.as_str(),
            "registry_version_id": dep_rec.registry_version_id,
            "entry_id": dep_rec.entry_id,
            "version": dep_rec.version,
            "publication_state": dep_rec.publication_state.as_str(),
            "content_hash": dep_rec.content_hash.as_prefixed_str(),
            "document": redact_secrets_in_json(dep_val),
        }));
    }

    let export_id = derive_uuid(cmd.command_id.as_uuid(), "export-bundle");
    let canonical_bundle = json!({
        "schema_version": 1,
        "export_id": export_id,
        "kind": "bundle_export",
        "target_ref": {
            "kind": payload.target_ref.kind,
            "id": payload.target_ref.id,
            "version": payload.target_ref.version,
            "digest": payload.target_ref.digest,
        },
        "scope_kind": payload.scope_kind,
        "include_dependencies": payload.include_dependencies,
        "secrets_redacted": true,
        "artifact": artifact_json,
        "dependencies": resolved_deps,
    });
    let rendered_bytes = convert_redacted_value_to_format(
        &format!("Bundle {target_key}"),
        &format!(
            "Export {} | format={} | include_dependencies={}",
            export_id,
            format.as_str(),
            payload.include_dependencies
        ),
        &canonical_bundle,
        format,
    )?;
    let rendered_sha = Sha256Digest::from_bytes(&rendered_bytes);
    let manifest_files = vec![json!({
        "path": format!("bundle-{export_id}.{}", format.as_str()),
        "media_type": format.media_type(),
        "byte_length": u64::try_from(rendered_bytes.len()).unwrap_or(u64::MAX),
        "sha256": rendered_sha.as_prefixed_str(),
    })];
    let rendered_str = String::from_utf8(rendered_bytes).map_err(|_| {
        StoreError::StorageCorrupt(String::from("rendu ExportBundle UTF-8 invalide"))
    })?;
    let mut envelope_obj = match canonical_bundle {
        Value::Object(m) => m,
        _ => serde_json::Map::new(),
    };
    envelope_obj.insert(String::from("format"), json!(format.as_str()));
    envelope_obj.insert(String::from("manifest_files"), Value::Array(manifest_files));
    envelope_obj.insert(String::from("bundle_content"), Value::String(rendered_str));
    let export_bytes = canonicalize_to_vec(&Value::Object(envelope_obj))?;
    Ok((export_id, resolved_project, export_bytes))
}

fn evaluate_report_completeness(
    format: StoreReportFormat,
    requested_sections: &[String],
    no_missing_sources: bool,
    content_available: bool,
    content_value: Option<&Value>,
    content_utf8: Option<&str>,
) -> bool {
    if !content_available || !no_missing_sources || requested_sections.is_empty() {
        return false;
    }
    match format {
        StoreReportFormat::Json => {
            let Some(val) = content_value else {
                return false;
            };
            if val.get("status").and_then(Value::as_str) == Some("partial") {
                return false;
            }
            let Some(sections_obj) = val.get("sections").and_then(Value::as_object) else {
                return false;
            };
            requested_sections.iter().all(|sec_name| {
                sections_obj
                    .get(sec_name)
                    .and_then(|s| s.get("status"))
                    .and_then(Value::as_str)
                    == Some("complete")
            })
        }
        StoreReportFormat::Markdown => {
            requested_sections
                .iter()
                .all(|s| is_supported_report_section(s))
                && !content_utf8.is_some_and(|txt| txt.contains("- Statut : `partial`"))
        }
        StoreReportFormat::Html => {
            requested_sections
                .iter()
                .all(|s| is_supported_report_section(s))
                && !content_utf8.is_some_and(|txt| txt.contains("<p>status=partial</p>"))
        }
    }
}

fn map_report_record_to_wire(
    rec: &ReportSnapshotRecord,
    content_value: Option<&Value>,
    content_utf8: Option<&str>,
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
    let deliverables_arr = sections.get("deliverables").and_then(|d| {
        d.as_array()
            .or_else(|| d.get("items").and_then(Value::as_array))
    });
    let rows = deliverables_arr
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

    let is_complete = evaluate_report_completeness(
        rec.format,
        &rec.sections,
        missing.is_empty(),
        content_available,
        content_value,
        content_utf8,
    );

    ReportSnapshotProjection {
        report_id: rec.report_id.to_string(),
        project_id: rec.project_id,
        subject_kind: rec.subject_kind.clone(),
        subject_id: rec.subject_id.clone(),
        scope: rec.subject_kind.clone(),
        title: format!("{} {}", rec.subject_kind, rec.subject_id),
        status: String::from(if is_complete { "complete" } else { "partial" }),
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

fn parse_store_report_format_str(raw: &str) -> Result<StoreReportFormat, StoreError> {
    match raw {
        "json" => Ok(StoreReportFormat::Json),
        "markdown" => Ok(StoreReportFormat::Markdown),
        "html" => Ok(StoreReportFormat::Html),
        other => Err(StoreError::StorageCorrupt(format!(
            "report_snapshots.format inconnu : {other}"
        ))),
    }
}

fn enforce_evidence_project_scope_sql(
    conn: &Connection,
    evidence_id: EvidenceId,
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
    let Some((proj_opt, run_opt, _act_opt)) = row else {
        return Err(StoreError::NotFound(String::from("Preuve introuvable")));
    };
    if proj_opt.is_none() && run_opt.is_some() {
        return Err(StoreError::StorageCorrupt(String::from(
            "lignée projet absente sur evidence.run_id",
        )));
    }
    let resolved = proj_opt
        .as_deref()
        .map(|s| parse_db_project_id(s, "evidence.project_id"))
        .transpose()?;
    enforce_target_project_visibility(resolved, explicit_project, allowed, "Preuve introuvable")
}

fn enforce_run_project_scope_sql(
    conn: &Connection,
    run_id: RunId,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    non_oracle: bool,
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
    let proj_str = proj_raw.ok_or_else(|| StoreError::NotFound(String::from("run introuvable")))?;
    let pid = parse_db_project_id(&proj_str, "missions.project_id")?;
    if explicit_project.is_some_and(|ep| ep != pid)
        || allowed.is_some_and(|set| !set.contains(&pid))
    {
        if non_oracle {
            return Err(StoreError::NotFound(String::from("run introuvable")));
        }
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Run hors du périmètre projet autorisé"),
        });
    }
    Ok(pid)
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

fn knowledge_ctx(actor_id: &ActorId, cmd: &CommandEnvelope) -> KnowledgeCommandContext {
    KnowledgeCommandContext {
        actor_id: actor_id.clone(),
        command_id: cmd.command_id,
        request_id: cmd.request_id,
        authority_generation: cmd.authority_generation,
    }
}

// ============================================================================
// Primitives partagées `pub(super)` (`skills_reports.rs` + `connectors.rs`)
// ============================================================================

pub(super) fn ensure_query_project_scope(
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

pub(super) fn parse_pagination(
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

pub(super) fn paginate_slice<T>(
    mut items: Vec<T>,
    limit: usize,
    offset: usize,
) -> (Vec<T>, Option<String>) {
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

#[derive(Debug, Clone)]
pub(super) struct DaemonGuardContext {
    pub(super) owner_uid: u32,
    pub(super) authority_generation: AuthorityGeneration,
    pub(super) daemon_epoch: i64,
    pub(super) boot_identity: String,
    pub(super) stream_id: StreamId,
    pub(super) mode_str: String,
}

pub(super) fn read_daemon_guard_lineage_tx(
    conn: &Connection,
    cmd: &CommandEnvelope,
) -> Result<DaemonGuardContext, StoreError> {
    let (uid_i64, auth_str, epoch_i64, boot_id, stream_str, mode_str): (
        i64,
        String,
        i64,
        String,
        String,
        String,
    ) = conn.query_row(
        "SELECT owner_uid, authority_generation, daemon_epoch, boot_identity, stream_id, mode
           FROM daemon_state
          WHERE singleton = 1",
        [],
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
    )?;
    let owner_uid = u32::try_from(uid_i64).map_err(|_| {
        StoreError::StorageCorrupt(String::from("daemon_state.owner_uid hors bornes"))
    })?;
    let expected_gen: AuthorityGeneration = auth_str.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("daemon_state.authority_generation invalide"))
    })?;
    if cmd.authority_generation != expected_gen {
        return Err(StoreError::StaleAuthorityGeneration {
            expected: expected_gen,
            actual: cmd.authority_generation,
            command_id: Some(cmd.command_id),
        });
    }
    if epoch_i64 < 0 {
        return Err(StoreError::StorageCorrupt(String::from(
            "daemon_state.daemon_epoch négatif",
        )));
    }
    let stream_id: StreamId = stream_str
        .parse()
        .map_err(|_| StoreError::StorageCorrupt(String::from("daemon_state.stream_id invalide")))?;
    Ok(DaemonGuardContext {
        owner_uid,
        authority_generation: expected_gen,
        daemon_epoch: epoch_i64,
        boot_identity: boot_id,
        stream_id,
        mode_str,
    })
}

pub(super) fn check_daemon_guard_conn(
    conn: &Connection,
    cmd: &CommandEnvelope,
    extra_scopes: &[&str],
) -> Result<DaemonGuardContext, StoreError> {
    let daemon = read_daemon_guard_lineage_tx(conn, cmd)?;
    if daemon.mode_str == "read_only_recovery" {
        return Err(StoreError::RecoveryInProgress(String::from(
            "daemon en mode récupération lecture seule (read_only_recovery)",
        )));
    }
    let global_frozen: i64 = conn.query_row(
        "SELECT COUNT(*) FROM recovery_scope_freezes
          WHERE state = 'frozen' AND global_freeze = 1",
        [],
        |r| r.get(0),
    )?;
    if global_frozen > 0 {
        return Err(StoreError::RecoveryInProgress(String::from(
            "gel global post-restauration actif tant que la récupération n'est pas disposée",
        )));
    }

    let mut candidates: Vec<String> = Vec::new();
    if let Some(pid) = cmd.project_id {
        candidates.push(pid.to_string());
    }
    if !cmd.aggregate_id.is_nil() {
        let agg = cmd.aggregate_id.to_string();
        if let Some(run_proj) = conn
            .query_row(
                "SELECT m.project_id
                   FROM workflow_runs wr
                   JOIN missions m ON m.mission_id = wr.mission_id
                  WHERE wr.run_id = ?1",
                [&agg],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        {
            candidates.push(run_proj);
        }
        candidates.push(agg);
    }
    for scope in extra_scopes {
        if !scope.is_empty() {
            candidates.push((*scope).to_owned());
        }
    }

    for cand in &candidates {
        let frozen: i64 = conn.query_row(
            "SELECT COUNT(*) FROM recovery_scope_freezes
              WHERE state = 'frozen' AND scope_id = ?1",
            [cand],
            |r| r.get(0),
        )?;
        if frozen > 0 {
            return Err(StoreError::RecoveryInProgress(format!(
                "scope '{cand}' gelé post-restauration en attente de disposition"
            )));
        }
    }
    Ok(daemon)
}

pub(super) async fn preflight_command_guard(
    store: &Arc<UnleashStore>,
    cmd: &CommandEnvelope,
) -> Result<(), IpcError> {
    let store_arc = Arc::clone(store);
    let cmd_clone = cmd.clone();
    let command_id = cmd.command_id;
    tokio::task::spawn_blocking(move || {
        store_arc.read_snapshot(|conn, _| {
            let _ = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
            Ok(())
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Contrôle préalable daemon interrompu", Some(command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(command_id)))
}

pub(super) struct DirectReplayOutcome {
    pub(super) receipt: CommandReceipt,
    pub(super) db_state: ReceiptState,
}

type ReplayReceiptRow = (
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    String,
);

pub(super) fn check_direct_replay_tx(
    conn: &Connection,
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    wire_digest: Sha256Digest,
    expected_auth_gen: AuthorityGeneration,
) -> Result<Option<DirectReplayOutcome>, StoreError> {
    if cmd.authority_generation != expected_auth_gen {
        return Err(StoreError::StaleAuthorityGeneration {
            expected: expected_auth_gen,
            actual: cmd.authority_generation,
            command_id: Some(cmd.command_id),
        });
    }
    let existing: Option<ReplayReceiptRow> = conn
        .query_row(
            "SELECT receipt_id, command_type, command_digest, state, response_state,
                    response_json, authority_generation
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
                    r.get(6)?,
                ))
            },
        )
        .optional()?;
    let Some((
        receipt_id,
        existing_type,
        existing_digest,
        db_state_str,
        response_state,
        response_json,
        stored_auth,
    )) = existing
    else {
        return Ok(None);
    };
    let db_state = match db_state_str.as_str() {
        "accepted" => ReceiptState::Accepted,
        "completed" => ReceiptState::Completed,
        "blocked" => ReceiptState::Blocked,
        "rejected" => ReceiptState::Rejected,
        other => {
            return Err(StoreError::StorageCorrupt(format!(
                "command_receipts.state inconnu : {other}"
            )));
        }
    };
    let lineage_bound = matches!(
        cmd.command_type.as_str(),
        "BindRole" | "RecordClaim" | "RecordObservation" | "RecordJudgment" | "PublishIntegration"
    );
    let expected_auth_str = expected_auth_gen.to_string();
    if (lineage_bound && stored_auth != expected_auth_str)
        || existing_type != cmd.command_type
        || existing_digest != wire_digest.as_prefixed_str()
    {
        return Err(StoreError::IdempotencyConflict {
            command_id: cmd.command_id,
        });
    }
    if response_state == "tombstone" {
        let parsed_rid = receipt_id.parse().map_err(|_| {
            StoreError::StorageCorrupt(String::from("command_receipts.receipt_id invalide"))
        })?;
        return Err(StoreError::IdempotencyWindowExpired {
            command_id: cmd.command_id,
            receipt_id: parsed_rid,
        });
    }
    let raw = response_json
        .ok_or_else(|| StoreError::StorageCorrupt(String::from("reçu full sans response_json")))?;
    let receipt: CommandReceipt = serde_json::from_str(&raw).map_err(|e| {
        StoreError::StorageCorrupt(format!("command_receipts.response_json corrompu : {e}"))
    })?;
    Ok(Some(DirectReplayOutcome { receipt, db_state }))
}

pub(super) fn has_command_receipt_conn(
    conn: &Connection,
    actor_id: &ActorId,
    command_id: CommandId,
) -> Result<bool, StoreError> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM command_receipts WHERE actor_id = ?1 AND command_id = ?2)",
        params![actor_id.as_str(), command_id.to_string()],
        |r| r.get(0),
    )?;
    Ok(exists)
}

pub(super) fn read_committed_receipt_conn(
    store: &UnleashStore,
    actor_id: &ActorId,
    command_id: CommandId,
) -> Result<CommandReceipt, StoreError> {
    store.read_snapshot(|conn, _| {
        let raw_json: String = conn.query_row(
            "SELECT response_json
               FROM command_receipts
              WHERE actor_id = ?1 AND command_id = ?2 AND response_state = 'full'",
            params![actor_id.as_str(), command_id.to_string()],
            |r| r.get(0),
        )?;
        serde_json::from_str(&raw_json).map_err(|e| {
            StoreError::StorageCorrupt(format!("command_receipts.response_json corrompu : {e}"))
        })
    })
}

pub(super) fn ensure_active_user_principal_tx(
    tx: &Transaction<'_>,
    client_kind: ClientKind,
    actor_ref: &str,
    actor_id: &ActorId,
    now: TimestampMs,
) -> Result<(), StoreError> {
    if client_kind == ClientKind::Worker {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: String::from("Opération non autorisée pour un worker"),
        });
    }
    let existing: Option<String> = tx
        .query_row(
            "SELECT state FROM principals WHERE principal_id = ?1",
            [actor_ref],
            |r| r.get(0),
        )
        .optional()?;
    match existing.as_deref() {
        Some("active") => Ok(()),
        Some(_) => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: String::from("principal inactif ou révoqué"),
        }),
        None => {
            tx.execute(
                "INSERT INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
                 VALUES(?1, 'user', ?2, 'active', ?3)",
                params![actor_ref, actor_id.as_str(), now.as_i64()],
            )?;
            Ok(())
        }
    }
}

pub(super) fn stage_cas_handle(
    store: &UnleashStore,
    bytes: &[u8],
    media_type: &str,
    owner_kind: &str,
    owner_id: &str,
) -> Result<PreparedObjectHandle, StoreError> {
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
    if !handle.already_live
        && handle.is_physical_writer
        && let Err(err) = store.write_prepared_object_bytes(&handle, bytes)
    {
        let _ = store.release_pin(&handle.pin_id);
        return Err(err);
    }
    Ok(handle)
}

pub(super) fn release_cas_handle(store: &UnleashStore, handle: &PreparedObjectHandle) {
    let _ = store.release_pin(&handle.pin_id);
}

#[expect(
    clippy::too_many_arguments,
    reason = "Publication CAS atomique dans la même transaction writer que la mutation métier"
)]
pub(super) fn tx_publish_cas_handle(
    tx: &Transaction<'_>,
    id_gen: &dyn unleash_domain::IdGeneratorPort,
    now: TimestampMs,
    authority: AuthorityGeneration,
    handle: &PreparedObjectHandle,
    owner_kind: &str,
    owner_id: &str,
    source_field: &str,
) -> Result<Sha256Digest, StoreError> {
    let hash_str = handle.object_hash.as_prefixed_str();
    let pin_valid: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM object_pins
             WHERE pin_id = ?1 AND authority_generation = ?2
               AND object_hash = ?3 AND object_generation = ?4
               AND state IN ('held', 'reconciling')
         )",
        params![
            handle.pin_id,
            authority.to_string(),
            hash_str,
            handle.object_generation
        ],
        |r| r.get(0),
    )?;
    if !pin_valid {
        return Err(StoreError::InvariantViolation(String::from(
            "pin de préparation absent de la lignée active",
        )));
    }
    promote_cas_object_live_tx(tx, handle, &hash_str)?;
    tx.execute(
        "INSERT INTO object_references(
            reference_id, object_hash, owner_kind, owner_id, source_field, state, tombstone_reason
         ) VALUES(?1, ?2, ?3, ?4, ?5, 'live', NULL)
         ON CONFLICT(owner_kind, owner_id, source_field, object_hash) DO UPDATE SET
            state = 'live',
            tombstone_reason = NULL",
        params![
            id_gen.new_uuid().to_string(),
            hash_str,
            owner_kind,
            owner_id,
            source_field
        ],
    )?;
    tx.execute(
        "UPDATE object_pins SET state = 'released', released_at_ms = ?1
          WHERE pin_id = ?2 AND object_hash = ?3 AND object_generation = ?4
            AND state IN ('held', 'reconciling')",
        params![
            now.as_i64(),
            handle.pin_id,
            hash_str,
            handle.object_generation
        ],
    )?;
    Ok(handle.object_hash)
}

fn promote_cas_object_live_tx(
    tx: &Transaction<'_>,
    handle: &PreparedObjectHandle,
    hash_str: &str,
) -> Result<(), StoreError> {
    let rec: Option<(i64, String)> = tx
        .query_row(
            "SELECT object_generation, state FROM object_records WHERE object_hash = ?1",
            [hash_str],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((cur_gen, state_str)) = rec else {
        return Err(StoreError::NotFound(String::from("objet CAS introuvable")));
    };
    match state_str.as_str() {
        "prepared" => {
            if cur_gen != handle.object_generation {
                return Err(StoreError::InvariantViolation(String::from(
                    "génération d'objet CAS divergente",
                )));
            }
            tx.execute(
                "UPDATE object_records SET state = 'live'
                  WHERE object_hash = ?1 AND object_generation = ?2 AND state = 'prepared'",
                params![hash_str, handle.object_generation],
            )?;
        }
        "live" if cur_gen != handle.object_generation => {
            return Err(StoreError::InvariantViolation(String::from(
                "génération d'objet CAS divergente",
            )));
        }
        "live" => {}
        "deleting" => {
            return Err(StoreError::ObjectDeleting {
                object_hash: handle.object_hash,
            });
        }
        "quarantined" => {
            return Err(StoreError::StorageCorrupt(String::from(
                "objet CAS en quarantaine",
            )));
        }
        other => {
            return Err(StoreError::InvariantViolation(format!(
                "état CAS non publiable : {other}"
            )));
        }
    }
    Ok(())
}

pub(super) fn read_verified_cas_bytes_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    expected_hash: Sha256Digest,
) -> Result<Vec<u8>, StoreError> {
    let rec: Option<(String, String, i64)> = conn
        .query_row(
            "SELECT state, relative_path, byte_length
               FROM object_records
              WHERE object_hash = ?1",
            [expected_hash.as_prefixed_str()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((state, rel_path, byte_len_i64)) = rec else {
        return Err(StoreError::EvidenceUnavailable(format!(
            "objet CAS {} absent du catalogue",
            expected_hash.as_prefixed_str()
        )));
    };
    match state.as_str() {
        "live" => {}
        "quarantined" => {
            return Err(StoreError::StorageCorrupt(String::from(
                "objet CAS en quarantaine",
            )));
        }
        "tombstone" | "deleting" | "prepared" => {
            return Err(StoreError::EvidenceUnavailable(format!(
                "objet CAS {} indisponible (état {state})",
                expected_hash.as_prefixed_str()
            )));
        }
        other => {
            return Err(StoreError::StorageCorrupt(format!(
                "object_records.state inconnu : {other}"
            )));
        }
    }
    let expected_len = usize::try_from(byte_len_i64).map_err(|_| {
        StoreError::StorageCorrupt(String::from("object_records.byte_length invalide"))
    })?;
    let rel = Path::new(&rel_path);
    if rel_path.trim().is_empty()
        || rel.is_absolute()
        || rel.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(StoreError::StorageCorrupt(String::from(
            "object_records.relative_path invalide",
        )));
    }
    let full_path = artifacts_dir.join(rel);
    let bytes = std::fs::read(&full_path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            StoreError::StorageCorrupt(format!("fichier CAS live absent : {rel_path}"))
        } else {
            StoreError::Io(err)
        }
    })?;
    if bytes.len() != expected_len || Sha256Digest::from_bytes(&bytes) != expected_hash {
        return Err(StoreError::StorageCorrupt(format!(
            "intégrité CAS compromise pour {}",
            expected_hash.as_prefixed_str()
        )));
    }
    Ok(bytes)
}

pub(super) fn read_monotonic_event_now_conn(conn: &Connection) -> Result<TimestampMs, StoreError> {
    let max_ts: i64 = conn.query_row(
        "SELECT COALESCE(MAX(recorded_at_ms), 0) FROM events",
        [],
        |r| r.get(0),
    )?;
    Ok(TimestampMs::new(Utc::now().timestamp_millis().max(max_ts)))
}

pub(super) fn invalid_cmd(command_id: CommandId, message: &str) -> IpcError {
    IpcError::new(ErrorCode::InvalidArgument, None, message, RetryClass::Never)
        .with_command_id(command_id)
}

pub(super) fn compute_wire_digest(cmd: &CommandEnvelope) -> Result<Sha256Digest, IpcError> {
    canonical_sha256(&json!({
        "command_type": cmd.command_type,
        "project_id": cmd.project_id,
        "aggregate_id": cmd.aggregate_id,
        "expected_revision": cmd.expected_revision,
        "payload": cmd.payload,
    }))
    .map_err(|e| store_error_to_ipc_error(&StoreError::from(e), Some(cmd.command_id)))
}

pub(super) fn derive_uuid(base: Uuid, tag: &str) -> Uuid {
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

pub(super) fn read_snapshot_projection<T>(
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
        let seq_u64 = u64::try_from(high).map_err(|_| {
            StoreError::StorageCorrupt(String::from("events.sequence maximale négative"))
        })?;
        let value = read(conn)?;
        Ok(unleash_store::SnapshotProjection {
            value,
            cursor: EventCursor::new(stream_id, Sequence::new(seq_u64)),
        })
    })
}

#[derive(Clone, Copy)]
pub(super) struct DirectEventParams<'a> {
    pub(super) aggregate_type: &'a str,
    pub(super) aggregate_id: &'a str,
    pub(super) aggregate_revision: Revision,
    pub(super) event_ordinal: i64,
    pub(super) event_type: &'a str,
    pub(super) project_id: Option<ProjectId>,
    pub(super) sensitivity: &'a str,
    pub(super) payload: &'a Value,
    pub(super) outbox_destinations: &'a [&'a str],
}

#[expect(
    clippy::too_many_arguments,
    reason = "Écriture atomique d'événement + outbox dans la même transaction writer SQLite avant insertion du reçu"
)]
pub(super) fn insert_direct_event_and_outbox_tx(
    tx: &Transaction<'_>,
    daemon: &DaemonGuardContext,
    consumer_version: &str,
    now: TimestampMs,
    event_id: Uuid,
    actor_ref: &str,
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    receipt_id: ReceiptId,
    params_ev: DirectEventParams<'_>,
) -> Result<i64, StoreError> {
    let payload_json = serde_json::to_string(params_ev.payload)?;
    let payload_hash = canonical_sha256(params_ev.payload)?.as_prefixed_str();
    let receipt_str = receipt_id.to_string();
    let event_id_str = event_id.to_string();
    let stream_str = daemon.stream_id.to_string();
    let canonical_agg_id =
        unleash_store::events::deterministic_aggregate_uuid(params_ev.aggregate_id).to_string();
    let agg_rev = i64::try_from(params_ev.aggregate_revision.as_u64()).map_err(|_| {
        StoreError::InvariantViolation(String::from("aggregate_revision hors bornes i64"))
    })?;
    tx.execute(
        "INSERT INTO events(
            event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision, event_ordinal,
            event_type, schema_version, project_id, actor_ref, actor_id, occurred_at_ms,
            recorded_at_ms, payload_json, payload_state, payload_hash, sensitivity,
            command_actor_id, command_id, causation_kind, causation_id, causation_receipt_id,
            correlation_id
         ) VALUES(
            ?1, ?2, ?3, ?4, ?5, ?6,
            ?7, 1, ?8, ?9, ?10, ?11,
            ?11, ?12, 'full', ?13, ?14,
            ?10, ?15, 'command', ?16, ?16, ?17
         )",
        params![
            event_id_str,
            stream_str,
            params_ev.aggregate_type,
            canonical_agg_id,
            agg_rev,
            params_ev.event_ordinal,
            params_ev.event_type,
            params_ev.project_id.map(|p| p.to_string()),
            actor_ref,
            actor_id.as_str(),
            now.as_i64(),
            payload_json,
            payload_hash,
            params_ev.sensitivity,
            cmd.command_id.to_string(),
            receipt_str,
            cmd.request_id.to_string(),
        ],
    )?;
    let seq = tx.last_insert_rowid();
    let auth_gen_str = daemon.authority_generation.to_string();
    for destination in params_ev.outbox_destinations {
        let delivery_key = format!("{event_id_str}:{destination}");
        tx.execute(
            "INSERT INTO outbox(
                event_id, destination, state, delivery_attempt, next_attempt_at_ms,
                authority_generation, consumer_version, delivery_key, rearm_count
             ) VALUES(?1, ?2, 'pending', 0, ?3, ?4, ?5, ?6, 0)",
            params![
                event_id_str,
                destination,
                now.as_i64(),
                auth_gen_str,
                consumer_version,
                delivery_key,
            ],
        )?;
    }
    Ok(seq)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Écriture atomique d'un reçu CommandReceipt complet en fin de transaction writer"
)]
pub(super) fn insert_direct_receipt_last_tx(
    tx: &Transaction<'_>,
    daemon: &DaemonGuardContext,
    retention_days: u32,
    now: TimestampMs,
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    receipt_id: ReceiptId,
    wire_digest: Sha256Digest,
    aggregate_uuid: Uuid,
    new_revision: Revision,
    state: ReceiptState,
    first_seq: Option<i64>,
    last_seq: Option<i64>,
    result_ref: Option<String>,
) -> Result<CommandReceipt, StoreError> {
    let raw_cursor_seq = match last_seq {
        Some(s) => s,
        None => tx.query_row(
            "SELECT COALESCE(MAX(sequence), 0) FROM events WHERE stream_id = ?1",
            [daemon.stream_id.to_string()],
            |r| r.get(0),
        )?,
    };
    let cursor_sequence = u64::try_from(raw_cursor_seq).map_err(|_| {
        StoreError::StorageCorrupt(String::from("last_event_seq négative pour le reçu"))
    })?;
    let receipt = CommandReceipt {
        receipt_id,
        command_id: cmd.command_id,
        accepted_at: DateTime::<Utc>::from_timestamp_millis(now.as_i64())
            .unwrap_or(DateTime::UNIX_EPOCH),
        aggregate_id: aggregate_uuid,
        new_revision,
        operation_id: None,
        state,
        event_cursor: EventCursor::new(daemon.stream_id, Sequence::new(cursor_sequence)),
        result_ref,
    };
    let response_json = serde_json::to_string(&receipt)?;
    let retained_until_ms = now
        .as_i64()
        .saturating_add(i64::from(retention_days.max(1)).saturating_mul(86_400_000));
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
            daemon.authority_generation.to_string(),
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

pub(super) struct StoredCommandReceiptRow {
    pub(super) receipt_id: String,
    pub(super) command_digest: String,
    pub(super) response_state: String,
    pub(super) response_json: Option<String>,
    pub(super) stored_aggregate_id: String,
    pub(super) last_event_seq: Option<i64>,
    pub(super) result_ref: Option<String>,
}

pub(super) fn compute_store_request_digest<T: Serialize>(
    command_type: &str,
    request: &T,
    nested_command: bool,
) -> Result<Sha256Digest, StoreError> {
    let mut val = serde_json::to_value(request)?;
    if nested_command {
        if let Some(cmd_obj) = val.get_mut("command").and_then(Value::as_object_mut) {
            cmd_obj.remove("request_id");
        }
    } else if let Value::Object(ref mut map) = val {
        map.remove("request_id");
    }
    Ok(canonical_sha256(&json!({
        "command_type": command_type,
        "request": val,
    }))?)
}

type ReceiptMetaTuple = (
    String,
    String,
    String,
    String,
    Option<String>,
    String,
    String,
    Option<i64>,
    Option<String>,
);

pub(super) fn lookup_verified_command_receipt_meta_conn(
    conn: &Connection,
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    expected_auth_gen: AuthorityGeneration,
    expected_agg_id: Option<&str>,
) -> Result<Option<StoredCommandReceiptRow>, StoreError> {
    if cmd.authority_generation != expected_auth_gen {
        return Err(StoreError::StaleAuthorityGeneration {
            expected: expected_auth_gen,
            actual: cmd.authority_generation,
            command_id: Some(cmd.command_id),
        });
    }
    let row: Option<ReceiptMetaTuple> = conn
        .query_row(
            "SELECT r.receipt_id, r.command_type, r.command_digest, r.response_state,
                    r.response_json, r.authority_generation, r.aggregate_id, r.last_event_seq,
                    json_extract(r.response_json, '$.result_ref')
               FROM command_receipts r
              WHERE r.actor_id = ?1 AND r.command_id = ?2",
            params![actor_id.as_str(), cmd.command_id.to_string()],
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
                ))
            },
        )
        .optional()?;
    let Some((
        receipt_id,
        existing_type,
        command_digest,
        response_state,
        response_json,
        stored_auth,
        stored_aggregate_id,
        last_event_seq,
        result_ref,
    )) = row
    else {
        return Ok(None);
    };
    let agg_matches = expected_agg_id.is_none_or(|exp| exp == stored_aggregate_id);
    if stored_auth != expected_auth_gen.to_string()
        || existing_type != cmd.command_type
        || !agg_matches
    {
        return Err(StoreError::IdempotencyConflict {
            command_id: cmd.command_id,
        });
    }
    Ok(Some(StoredCommandReceiptRow {
        receipt_id,
        command_digest,
        response_state,
        response_json,
        stored_aggregate_id,
        last_event_seq,
        result_ref,
    }))
}

pub(super) fn finalize_verified_replay_receipt(
    command_id: CommandId,
    row: StoredCommandReceiptRow,
    expected_digest: Sha256Digest,
) -> Result<CommandReceipt, StoreError> {
    if row.command_digest != expected_digest.as_prefixed_str() {
        return Err(StoreError::IdempotencyConflict { command_id });
    }
    if row.response_state == "tombstone" {
        let parsed_rid = row.receipt_id.parse().map_err(|_| {
            StoreError::StorageCorrupt(String::from("command_receipts.receipt_id invalide"))
        })?;
        return Err(StoreError::IdempotencyWindowExpired {
            command_id,
            receipt_id: parsed_rid,
        });
    }
    let raw = row
        .response_json
        .ok_or_else(|| StoreError::StorageCorrupt(String::from("reçu full sans response_json")))?;
    serde_json::from_str(&raw).map_err(|e| {
        StoreError::StorageCorrupt(format!("command_receipts.response_json corrompu : {e}"))
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "Court-circuit vérifié d'idempotence SaveRoleDraft/SaveSkillDraft avant lecture/fusion mutable"
)]
fn check_studio_draft_replay_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    kind: StudioEntryKind,
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    save_input: &SaveStudioInput,
    draft_id: DraftId,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Option<CommandReceipt>, StoreError> {
    let daemon = check_daemon_guard_conn(conn, cmd, &[])?;
    let draft_id_str = draft_id.to_string();
    let Some(meta) = lookup_verified_command_receipt_meta_conn(
        conn,
        actor_id,
        cmd,
        daemon.authority_generation,
        Some(&draft_id_str),
    )?
    else {
        return Ok(None);
    };

    let draft_row = read_studio_draft_row_conn(conn, kind, draft_id)?;
    let _ = check_daemon_guard_conn(conn, cmd, &[&draft_row.scope_owner_key])?;
    enforce_registry_write_scope(
        conn,
        draft_row.scope_kind,
        &draft_row.scope_owner_key,
        cmd.project_id,
        allowed,
    )?;

    let Some(seq) = meta.last_event_seq else {
        return Err(StoreError::StorageCorrupt(String::from(
            "command_receipts.last_event_seq absent pour SaveDraft",
        )));
    };
    let ev_json: String = conn.query_row(
        "SELECT payload_json FROM events WHERE sequence = ?1",
        [seq],
        |r| r.get(0),
    )?;
    let ev_val: Value = serde_json::from_str(&ev_json).map_err(|e| {
        StoreError::StorageCorrupt(format!("events.payload_json corrompu au rejeu : {e}"))
    })?;
    let Some(hash_str) = ev_val.get("content_hash").and_then(Value::as_str) else {
        return Err(StoreError::StorageCorrupt(String::from(
            "events.payload_json.content_hash absent au rejeu SaveDraft",
        )));
    };
    let content_hash: Sha256Digest = hash_str.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("content_hash invalide au rejeu SaveDraft"))
    })?;
    let bytes = read_verified_cas_bytes_conn(conn, artifacts_dir, content_hash)?;
    let committed_doc: RegistryBundleDocument = serde_json::from_slice(&bytes).map_err(|e| {
        StoreError::StorageCorrupt(format!("bundle draft CAS corrompu au rejeu : {e}"))
    })?;
    if apply_save_studio_merge(&committed_doc, save_input.clone()) != committed_doc {
        return Err(StoreError::IdempotencyConflict {
            command_id: cmd.command_id,
        });
    }
    let req = SaveRegistryDraftRequest {
        actor_id: actor_id.clone(),
        command_id: cmd.command_id,
        request_id: cmd.request_id,
        authority_generation: cmd.authority_generation,
        project_id: cmd.project_id,
        draft_id,
        expected_revision: cmd.expected_revision,
        document: committed_doc,
    };
    let digest = compute_store_request_digest(cmd.command_type.as_str(), &req, false)?;
    finalize_verified_replay_receipt(cmd.command_id, meta, digest).map(Some)
}

type CommittedSnapReplayRow = (
    String,
    String,
    String,
    String,
    i64,
    String,
    Option<String>,
    i64,
    Option<i64>,
);

#[expect(
    clippy::too_many_lines,
    reason = "Court-circuit vérifié d'idempotence RebuildIndex avant lecture/construction sur générations mutables"
)]
fn check_rebuild_index_replay_conn(
    conn: &Connection,
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    payload: &RebuildIndexPayload,
    allowed: Option<&HashSet<ProjectId>>,
    expected_auth_gen: AuthorityGeneration,
) -> Result<Option<CommandReceipt>, StoreError> {
    if let Some(ep) = cmd.project_id
        && allowed.is_some_and(|set| !set.contains(&ep))
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }
    let expected_gen_id = if cmd.aggregate_id.is_nil() {
        format!("gen-{}", cmd.command_id)
    } else {
        cmd.aggregate_id.to_string()
    };
    let Some(meta) = lookup_verified_command_receipt_meta_conn(
        conn,
        actor_id,
        cmd,
        expected_auth_gen,
        Some(&expected_gen_id),
    )?
    else {
        return Ok(None);
    };

    let snap_id = format!("snap-{}", cmd.command_id);
    let snap_row: Option<CommittedSnapReplayRow> = conn
        .query_row(
            "SELECT project_id, source_kind, source_ref, content_digest, generation,
                    consistency, manifest_object_hash, policy_revision, retained_until_ms
               FROM source_snapshots
              WHERE snapshot_id = ?1",
            [&snap_id],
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
                ))
            },
        )
        .optional()?;
    let Some((
        proj_raw,
        sk_raw,
        source_ref,
        content_digest,
        gen_i64,
        cons_raw,
        manifest_raw,
        policy_rev_raw,
        retained_ms_opt,
    )) = snap_row
    else {
        return Err(StoreError::StorageCorrupt(String::from(
            "source_snapshot RebuildIndex absent au rejeu",
        )));
    };
    let project_id = parse_db_project_id(&proj_raw, "source_snapshots.project_id")?;
    let pid_str = project_id.to_string();
    let daemon = check_daemon_guard_conn(conn, cmd, &[&pid_str])?;
    if cmd.project_id.is_some_and(|ep| ep != project_id) {
        return Err(StoreError::IdempotencyConflict {
            command_id: cmd.command_id,
        });
    }
    if cmd.project_id.is_none()
        && (payload.snapshot_id.is_none() || allowed.is_some_and(|set| !set.contains(&project_id)))
    {
        return Err(StoreError::IdempotencyConflict {
            command_id: cmd.command_id,
        });
    }

    let source_kind = parse_source_snapshot_kind(&sk_raw)?;
    let consistency = parse_source_consistency(&cons_raw)?;
    let source_generation = u64::try_from(gen_i64).map_err(|_| {
        StoreError::StorageCorrupt(String::from("source_snapshots.generation négative"))
    })?;
    if source_generation == 1
        && source_kind == SourceSnapshotKind::FileSnapshot
        && consistency == SourceSnapshotConsistency::Unverified
    {
        let exp_ref = payload
            .snapshot_id
            .clone()
            .unwrap_or_else(|| format!("project:{project_id}"));
        let exp_digest = canonical_sha256(&json!({
            "project_id": project_id,
            "source_ref": exp_ref,
            "reason": payload.reason,
        }))?
        .as_prefixed_str();
        if source_ref != exp_ref || content_digest != exp_digest {
            return Err(StoreError::IdempotencyConflict {
                command_id: cmd.command_id,
            });
        }
    } else if let Some(ref sid) = payload.snapshot_id {
        let matched: Option<(String, String, String)> = conn
            .query_row(
                "SELECT source_kind, source_ref, content_digest
                   FROM source_snapshots
                  WHERE snapshot_id = ?1 AND project_id = ?2",
                params![sid, pid_str],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if matched
            .is_none_or(|(mk, mr, md)| mk != sk_raw || mr != source_ref || md != content_digest)
        {
            return Err(StoreError::IdempotencyConflict {
                command_id: cmd.command_id,
            });
        }
    }

    let index_db_relpath: String = conn
        .query_row(
            "SELECT index_db_relpath FROM index_generations WHERE generation_id = ?1",
            [&expected_gen_id],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(|| {
            StoreError::StorageCorrupt(String::from(
                "index_generation RebuildIndex absente au rejeu",
            ))
        })?;

    let Some(seq) = meta.last_event_seq else {
        return Err(StoreError::StorageCorrupt(String::from(
            "command_receipts.last_event_seq absent pour RebuildIndex",
        )));
    };
    let ev_json: String = conn.query_row(
        "SELECT payload_json FROM events WHERE sequence = ?1",
        [seq],
        |r| r.get(0),
    )?;
    let ev_val: Value = serde_json::from_str(&ev_json).map_err(|e| {
        StoreError::StorageCorrupt(format!("events.payload_json corrompu au rejeu : {e}"))
    })?;
    let expected_active_generation_revision =
        if let Some(prev_id) = ev_val.get("previous_generation_id").and_then(Value::as_str) {
            let prev_rev_raw: i64 = conn.query_row(
                "SELECT revision FROM index_generations WHERE generation_id = ?1",
                [prev_id],
                |r| r.get(0),
            )?;
            let parsed_prev_rev = u64::try_from(prev_rev_raw).map_err(|_| {
                StoreError::StorageCorrupt(String::from("index_generations.revision négative"))
            })?;
            let later_count: i64 = conn.query_row(
                "SELECT COUNT(*)
               FROM events
              WHERE stream_id = ?1
                AND project_id = ?2
                AND event_type = 'IndexGenerationPublished'
                AND sequence > ?3",
                params![daemon.stream_id.to_string(), pid_str, seq],
                |r| r.get(0),
            )?;
            let demotions = if later_count == 0 { 1 } else { 2 };
            Some(Revision::new(parsed_prev_rev.saturating_sub(demotions)))
        } else {
            None
        };

    let manifest_object_hash = manifest_raw
        .as_deref()
        .map(|s| {
            s.parse::<Sha256Digest>().map_err(|_| {
                StoreError::StorageCorrupt(String::from(
                    "source_snapshots.manifest_object_hash invalide",
                ))
            })
        })
        .transpose()?;
    let parsed_policy_rev = u64::try_from(policy_rev_raw).map_err(|_| {
        StoreError::StorageCorrupt(String::from("source_snapshots.policy_revision négative"))
    })?;

    let req = RebuildIndexRequest {
        command: knowledge_ctx(actor_id, cmd),
        project_id,
        snapshot_id: snap_id,
        source_kind,
        source_ref,
        content_digest,
        source_generation,
        consistency,
        manifest_object_hash,
        policy_revision: Revision::new(parsed_policy_rev),
        retained_until_ms: retained_ms_opt.map(TimestampMs::new),
        generation_id: expected_gen_id,
        index_db_relpath,
        analyzer_profile: Value::Object(payload.analyzer_profile.clone().unwrap_or_default()),
        workspace_id: None,
        expected_active_generation_revision,
    };
    let digest = compute_store_request_digest("RebuildIndex", &req, true)?;
    finalize_verified_replay_receipt(cmd.command_id, meta, digest).map(Some)
}

#[cfg(test)]
mod delta_tests {
    use super::*;

    #[test]
    fn redacts_url_userinfo_with_or_without_colon() {
        assert_eq!(
            redact_url_credentials("https://secret_token@host/path"),
            "https://[REDACTED]@host/path"
        );
        assert_eq!(
            redact_url_credentials("https://user:pass@host.example:8443/repo?a=1"),
            "https://[REDACTED]@host.example:8443/repo?a=1"
        );
        assert_eq!(
            redact_url_credentials("https://host.example/no-creds"),
            "https://host.example/no-creds"
        );
    }

    #[test]
    fn sec_p3_2_bind_role_doc_denies_unknown_fields() {
        let valid = serde_json::json!({
            "schema_version": "unleash.role.v1",
            "role_id": "role.impl",
            "version": 1,
            "name": "Impl",
            "scope": { "kind": "global" },
            "level": "N",
            "entry_skill": { "id": "skill.entry", "version": 1 },
            "skills": [],
            "contracts": [],
            "requested_capabilities": [],
            "context_policy": {
                "allowed_sources": ["mission"],
                "max_input_tokens": 1024,
                "include_private_reasoning": false
            }
        });
        assert!(serde_json::from_value::<BindRoleDoc>(valid.clone()).is_ok());

        let mut extra = valid;
        if let Some(obj) = extra.as_object_mut() {
            obj.insert(String::from("unexpected_field"), serde_json::json!(true));
        }
        assert!(serde_json::from_value::<BindRoleDoc>(extra).is_err());
    }

    #[test]
    fn redacts_inline_kv_sensitive_suffixes_without_false_positives() {
        let sample = "access_token=abc auth_token=def session_secret=ghi bearer_token=jkl oauth_secret=mno signing_key=pqr custom_credential=stu svc_credentials=vwx mode=json count=5";
        let redacted = redact_secrets_in_text(sample);
        assert_eq!(
            redacted,
            "access_token=[REDACTED] auth_token=[REDACTED] session_secret=[REDACTED] bearer_token=[REDACTED] oauth_secret=[REDACTED] signing_key=[REDACTED] custom_credential=[REDACTED] svc_credentials=[REDACTED] mode=json count=5"
        );
        assert_eq!(
            redact_inline_kv_secrets("access_token=\"quoted secret\" ok_flag=true"),
            "access_token=\"[REDACTED]\" ok_flag=true"
        );
    }

    #[test]
    fn classify_finalize_tx_error_never_swallows_store_error() {
        let cid = CommandId::from_u128(0x9999);
        let conflict = IpcError::from_reason(ReasonCode::TargetMoved, "head changed");
        let escalated = classify_finalize_tx_error(
            cid,
            Some(conflict),
            &StoreError::RecoveryInProgress(String::from("frozen")),
        );
        assert_eq!(escalated.code, ErrorCode::OutcomeUnknown);
        assert_eq!(escalated.reason_code, Some(ReasonCode::GitOutcomeUnknown));

        let corrupt = classify_finalize_tx_error(
            cid,
            Some(IpcError::from_reason(
                ReasonCode::TargetMoved,
                "head changed",
            )),
            &StoreError::StorageCorrupt(String::from("corrupt receipt row")),
        );
        assert_eq!(corrupt.code, ErrorCode::InternalFailure);
        assert_eq!(corrupt.reason_code, Some(ReasonCode::StorageCorrupt));

        let unknown = IpcError::from_reason(ReasonCode::GitOutcomeUnknown, "git status uncertain");
        let kept = classify_finalize_tx_error(
            cid,
            Some(unknown),
            &StoreError::RecoveryInProgress(String::from("frozen")),
        );
        assert_eq!(kept.code, ErrorCode::OutcomeUnknown);
        assert_eq!(kept.reason_code, Some(ReasonCode::GitOutcomeUnknown));
    }

    fn make_publish_cmd(
        auth: unleash_domain::AuthorityGeneration,
        actor_str: &str,
        project_id: ProjectId,
        cid: unleash_store::IntegrationCandidateId,
        target_ref: &str,
        salt: u128,
    ) -> CommandEnvelope {
        CommandEnvelope {
            protocol_version: unleash_protocol::ProtocolVersion,
            request_id: unleash_domain::RequestId::from_u128(0x6172_2000 + salt),
            command_id: CommandId::from_u128(0x6172_3000 + salt),
            authority_generation: auth,
            actor_ref: Some(actor_str.to_owned()),
            project_id: Some(project_id),
            aggregate_id: cid.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "PublishIntegration".to_owned(),
            payload: serde_json::from_value(json!({
                "candidate_id": cid.to_string(),
                "target_ref": target_ref,
                "repo_id": "repo-1",
            }))
            .unwrap(),
        }
    }

    fn setup_git02_bench(
        rt: &tokio::runtime::Runtime,
        repo: &Path,
        old_oid: &GitObjectId,
        new_oid: &GitObjectId,
    ) -> (
        tempfile::TempDir,
        Arc<UnleashStore>,
        unleash_domain::AuthorityGeneration,
        ProjectId,
        [unleash_store::IntegrationCandidateId; 3],
    ) {
        use unleash_store::{
            DirectIntegrationTarget, IntegrationTargetPrecondition,
            PreparedIntegrationCandidateInput, ProjectRepositorySpec, StoreConfig,
        };
        let data_dir = unleash_testkit::local_test_dir("git02-postcas-store").unwrap();
        let store = Arc::new(UnleashStore::open(StoreConfig::new(data_dir.path())).unwrap());
        store.initialize_daemon_principals().unwrap();
        let auth = store.daemon_state().unwrap().authority_generation;
        let actor_str = "user:git02-test";
        let project_id = ProjectId::from_u128(0x6172_0001);
        store
            .register_principal(actor_str, "user", actor_str)
            .unwrap();
        let repos_json = serde_json::to_string(&vec![ProjectRepositorySpec {
            repo_id: "repo-1".to_owned(),
            root_path: repo.to_string_lossy().into_owned(),
            default_branch: None,
        }])
        .unwrap();
        store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                tx.execute(
                    "INSERT INTO projects(project_id, name, state, repositories_json, created_at_ms, revision)
                     VALUES(?1, 'GIT02', 'active', ?2, ?3, 1)",
                    params![project_id.to_string(), repos_json, now.as_i64()],
                )?;
                Ok(())
            })
            .unwrap();
        let base_inv = rt.block_on(git_inspector::collect(repo, None)).unwrap();
        let mut cids = Vec::new();
        for tref in [
            "refs/heads/integration_ok",
            "refs/heads/integration_chk",
            "refs/heads/integration_unavail",
        ] {
            let rec = store
                .record_prepared_integration_candidate(PreparedIntegrationCandidateInput {
                    project_id,
                    expected_project_revision: Revision::new(1),
                    repo_id: "repo-1".to_owned(),
                    target: DirectIntegrationTarget {
                        ref_name: tref.to_owned(),
                        precondition: IntegrationTargetPrecondition::ObservedOid(old_oid.clone()),
                        git_profile_digest: base_inv.git_profile_digest,
                    },
                    source_oid: old_oid.clone(),
                    new_oid: new_oid.clone(),
                })
                .unwrap();
            cids.push(rec.candidate_id);
        }
        let trio: [unleash_store::IntegrationCandidateId; 3] = cids.try_into().unwrap();
        (data_dir, store, auth, project_id, trio)
    }

    struct Git02Run<'a> {
        rt: &'a tokio::runtime::Runtime,
        store: &'a Arc<UnleashStore>,
        repo: &'a Path,
        auth: unleash_domain::AuthorityGeneration,
        project_id: ProjectId,
        old_oid: &'a GitObjectId,
        new_oid: &'a GitObjectId,
    }

    fn run_git02_case<F, Fut>(
        ctx: &Git02Run<'_>,
        (cid, target_ref, salt): (unleash_store::IntegrationCandidateId, &str, u128),
        reobserve: F,
    ) -> (
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        String,
    )
    where
        F: FnOnce(std::path::PathBuf, String, GitObjectFormat) -> Fut,
        Fut: std::future::Future<
                Output = Result<(GitObjectId, git_inspector::WorktreeInventory), String>,
            >,
    {
        let actor_str = "user:git02-test";
        let actor_id = ActorId::new(actor_str).unwrap();
        let cmd = make_publish_cmd(ctx.auth, actor_str, ctx.project_id, cid, target_ref, salt);
        let payload: PublishIntegrationPayload =
            serde_json::from_value(Value::Object(cmd.payload.clone())).unwrap();
        let digest = compute_wire_digest(&cmd).unwrap();
        let prep = prepare_and_record_integration_intent_tx(
            ctx.store, &cmd, &actor_id, actor_str, digest, &payload, cid, None,
        )
        .unwrap()
        .unwrap();
        let outcome = ctx.rt.block_on(execute_ref_cas_with_observer(
            ctx.repo,
            target_ref,
            Some(ctx.old_oid),
            ctx.new_oid,
            reobserve,
        ));
        let err = finalize_integration_publish(
            ctx.store, &cmd, &actor_id, actor_str, digest, &prep, outcome,
        )
        .unwrap_err()
        .0;
        assert_eq!(err.code, ErrorCode::OutcomeUnknown);
        assert_eq!(err.reason_code, Some(ReasonCode::GitOutcomeUnknown));
        ctx.store
            .read_snapshot(|conn, _| {
                conn.query_row(
                    "SELECT p.state, p.reconciliation_status, p.observed_new_oid_json, p.evidence_id, l.state
                       FROM integration_publications p
                       JOIN resource_leases l ON l.lease_id = p.lease_id
                      WHERE p.publication_id = ?1",
                    [&prep.publication_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .map_err(StoreError::from_rusqlite)
            })
            .unwrap()
    }

    #[test]
    fn t_git02_post_cas_divergence_or_checkout_keeps_outcome_unknown_and_lease() {
        use crate::git_ref_adoption::tests::GitFixture;

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (fixture, repo, old_oid, new_oid, diverged_oid) = rt.block_on(async {
            let fixture = GitFixture::initialize("main").await.unwrap();
            let repo = fixture.path().canonicalize().unwrap();
            let old_oid = fixture.oid("HEAD").await.unwrap();
            let new_oid = fixture
                .commit_after(&old_oid, "candidate commit")
                .await
                .unwrap();
            let diverged_oid = fixture
                .commit_after(&new_oid, "concurrent post-cas push")
                .await
                .unwrap();
            for branch in ["integration_ok", "integration_chk", "integration_unavail"] {
                fixture
                    .git(&["branch", branch, &old_oid.hex])
                    .await
                    .unwrap();
            }
            (fixture, repo, old_oid, new_oid, diverged_oid)
        });
        let (_data_dir, store, auth, project_id, [cand_div, cand_chk, cand_unavail]) =
            setup_git02_bench(&rt, &repo, &old_oid, &new_oid);
        let ctx = Git02Run {
            rt: &rt,
            store: &store,
            repo: &repo,
            auth,
            project_id,
            old_oid: &old_oid,
            new_oid: &new_oid,
        };

        // 1. Divergence post-CAS : update-ref réussit, mais la réobservation lit `diverged_oid` != `new_oid`
        let (state1, rec1, obs_new1, ev1, lease1) =
            run_git02_case(&ctx, (cand_div, "refs/heads/integration_ok", 1), {
                let d = diverged_oid.clone();
                |r, _tref, _fmt| async move {
                    let inv = git_inspector::collect(&r, None)
                        .await
                        .map_err(|e| e.to_string())?;
                    Ok((d, inv))
                }
            });
        assert_eq!(state1, "outcome_unknown");
        assert_eq!(rec1.as_deref(), Some("target_diverged"));
        let parsed_new1: GitObjectId = serde_json::from_str(obs_new1.as_deref().unwrap()).unwrap();
        assert_eq!(parsed_new1, diverged_oid);
        assert!(ev1.is_some());
        assert_eq!(lease1, "held");

        // 2. Apparition checkout post-CAS -> outcome_unknown + target_diverged + bail non libéré
        let (state2, rec2, _, _, lease2) =
            run_git02_case(&ctx, (cand_chk, "refs/heads/integration_chk", 2), {
                let n = new_oid.clone();
                |r, tref, _fmt| async move {
                    let mut inv = git_inspector::collect(&r, None)
                        .await
                        .map_err(|e| e.to_string())?;
                    if let Some(first) = inv.items.first_mut() {
                        first.branch_ref = Some(tref);
                    }
                    Ok((n, inv))
                }
            });
        assert_eq!(state2, "outcome_unknown");
        assert_eq!(rec2.as_deref(), Some("target_diverged"));
        assert_eq!(lease2, "held");

        // 3. Observation post-CAS indisponible -> outcome_unknown + observation_unavailable
        let (state3, rec3, _, _, lease3) = run_git02_case(
            &ctx,
            (cand_unavail, "refs/heads/integration_unavail", 3),
            |_r, _tref, _fmt| async { Err(String::from("inventaire post-CAS indisponible")) },
        );
        assert_eq!(state3, "outcome_unknown");
        assert_eq!(rec3.as_deref(), Some("observation_unavailable"));
        assert_eq!(lease3, "held");

        drop(fixture);
        Arc::try_unwrap(store).ok().unwrap().shutdown().unwrap();
    }

    fn run_pre_update_cas_race_case(
        ctx: &Git02Run<'_>,
        candidate_id: unleash_store::IntegrationCandidateId,
        target_ref: &str,
        raced_oid: &GitObjectId,
        seq: u128,
    ) -> (IpcError, String, String, Option<String>) {
        let actor_str = "user:git02-test";
        let actor_id = ActorId::new(actor_str).unwrap();
        let cmd = make_publish_cmd(
            ctx.auth,
            actor_str,
            ctx.project_id,
            candidate_id,
            target_ref,
            seq,
        );
        let payload: PublishIntegrationPayload =
            serde_json::from_value(Value::Object(cmd.payload.clone())).unwrap();
        let digest = compute_wire_digest(&cmd).unwrap();
        let prep = prepare_and_record_integration_intent_tx(
            ctx.store,
            &cmd,
            &actor_id,
            actor_str,
            digest,
            &payload,
            candidate_id,
            None,
        )
        .unwrap()
        .unwrap();
        let raced_hex = raced_oid.hex.clone();
        let outcome = ctx.rt.block_on(execute_ref_cas_with_hooks(
            ctx.repo,
            target_ref,
            Some(ctx.old_oid),
            ctx.new_oid,
            |repo_p, tref, _| async move {
                let _ = run_git_cas_command(&repo_p, &["update-ref", &tref, &raced_hex]).await;
            },
            reobserve_post_cas_real,
        ));
        let err = finalize_integration_publish(
            ctx.store, &cmd, &actor_id, actor_str, digest, &prep, outcome,
        )
        .unwrap_err()
        .0;
        let (state, lease_state, rec): (String, String, Option<String>) = ctx
            .store
            .read_snapshot(|conn, _| {
                conn.query_row(
                    "SELECT p.state, l.state, p.reconciliation_status
                     FROM integration_publications p
                     JOIN resource_leases l ON l.lease_id = p.lease_id
                     WHERE p.publication_id = ?1",
                    [&prep.publication_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .map_err(StoreError::from_rusqlite)
            })
            .unwrap();
        (err, state, lease_state, rec)
    }

    #[test]
    fn t_a01_203_cas_pre_update_race_returns_target_moved_and_r4_desired_state_present() {
        use crate::git_ref_adoption::tests::GitFixture;

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (fixture, repo, old_oid, new_oid, concurrent_oid) = rt.block_on(async {
            let fixture = GitFixture::initialize("main").await.unwrap();
            let repo = fixture.path().canonicalize().unwrap();
            let old_oid = fixture.oid("HEAD").await.unwrap();
            let new_oid = fixture
                .commit_after(&old_oid, "candidate commit")
                .await
                .unwrap();
            let concurrent_oid = fixture
                .commit_after(&old_oid, "concurrent pre-cas commit")
                .await
                .unwrap();
            for branch in ["integration_ok", "integration_chk", "integration_unavail"] {
                fixture
                    .git(&["branch", branch, &old_oid.hex])
                    .await
                    .unwrap();
            }
            (fixture, repo, old_oid, new_oid, concurrent_oid)
        });
        let (_data_dir, store, auth, project_id, [cand_r1, cand_r4, _]) =
            setup_git02_bench(&rt, &repo, &old_oid, &new_oid);
        let ctx = Git02Run {
            rt: &rt,
            store: &store,
            repo: &repo,
            auth,
            project_id,
            old_oid: &old_oid,
            new_oid: &new_oid,
        };

        let (err_r1, state_r1, lease_r1, _) = run_pre_update_cas_race_case(
            &ctx,
            cand_r1,
            "refs/heads/integration_ok",
            &concurrent_oid,
            10,
        );
        assert_eq!(
            err_r1.reason_code,
            Some(ReasonCode::TargetMoved),
            "R1 doit rendre TargetMoved quand une course déplace la cible avant update-ref"
        );
        assert_eq!(state_r1, "failed");
        assert_eq!(lease_r1, "released");

        let (err_r4, state_r4, _, rec_r4) =
            run_pre_update_cas_race_case(&ctx, cand_r4, "refs/heads/integration_chk", &new_oid, 11);
        assert_eq!(err_r4.reason_code, Some(ReasonCode::GitOutcomeUnknown));
        assert_eq!(state_r4, "outcome_unknown");
        assert_eq!(rec_r4.as_deref(), Some("desired_state_present"));

        drop(fixture);
        Arc::try_unwrap(store).ok().unwrap().shutdown().unwrap();
    }
}

// SPDX-License-Identifier: Apache-2.0
//! Handlers IPC d'administration cœur : statut daemon, diagnostics, projets,
//! dépôts, workspaces, worktrees, processus/terminaux, admission, baux,
//! profils provider/modèle et reçus de commande.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex as StdMutex, OnceLock, Weak};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::io::AsyncReadExt;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
use unleash_domain::{
    AuthorityGeneration, CommandId, DaemonEpoch, DaemonInstanceId, DaemonMode, ManifestId,
    OperationId, ProcessId, ProcessRunUuid, ProjectId, ReceiptId, RequestId, Revision, Sequence,
    SessionId, Sha256Digest, StreamId, TerminalId, TimestampMs, WorktreeId,
};
use unleash_protocol::dto::{
    AlertProjection, CompareContextsQuery, CompareContextsResponse, ContextDiffEntry,
    ContextManifestProjection, DiscoverTerminalsQuery, DiscoverTerminalsResponse,
    GetActivitySnapshotQuery, GetActivitySnapshotResponse, GetClientCapabilitiesQuery,
    GetClientCapabilitiesResponse, GetContextManifestQuery, GetOperationQuery,
    GetOperationResponse, GetOverviewQuery, GetOverviewResponse, GetProcessQuery, GetSnapshotQuery,
    GetWorkspaceDiffQuery, GetWorkspaceDiffResponse, GetWorkspaceQuery, GetWorktreeQuery,
    GetWorktreeResponse, GuidedSetupDraftOverviewItem, IsolationMode, ListAlertsQuery,
    ListAlertsResponse, ListProcessesQuery, ListProcessesResponse, ListWorkspacesQuery,
    ListWorkspacesResponse, OverviewAlertSummary, OverviewTaskSummary, ProcessProjection,
    RequestContextCompactionPayload, RetireWorktreePayload, ScopeKind, SearchEventsQuery,
    SearchEventsResponse, SnapshotConsistency, SourceSnapshotKind, SourceSnapshotProjection,
    StopProcessPayload, TerminalSummaryProjection, WorkspaceDiffEntry, WorkspaceKind,
    WorkspaceProjection, WorkspaceState,
};
use unleash_protocol::{
    CommandEnvelope, CommandReceipt, ErrorCode, EventCausation, EventCausationKind, EventCursor,
    EventEnvelope, GitObjectId, InventoryCoverageStatus, IpcError, MAX_FRAME_BYTES, OperationName,
    QueryEnvelope, QueryResponse, ReasonCode, ReceiptState, RetryClass, Sensitivity, WorktreeDirty,
    canonical_sha256, canonicalize_to_vec, compute_command_digest_v2,
};
use unleash_store::integration_publication::{
    FinalizeRetireWorktreeOutcome, FinalizeRetireWorktreeRequest, IntegrationCommandContext,
    RetireWorktreePhysicalOutcome, RetireWorktreeRequest,
};
use unleash_store::objects::PublishedObjectReference;
use unleash_store::security_recovery_ext::{
    ContextAncestryRelation, RequestContextCompactionRequest, StopProcessRequest,
};
use unleash_store::{
    AggregateKind, AlertSeverity, CallerAuthority, CallerRole, CommandMutation, EventAppendSpec,
    NewAlertSpec, ObjectState, PolicyIsolationMode, PrepareObjectRequest,
    PublishObjectReferenceRequest, ReceiptInspectionOutcome, SnapshotProjection, StoreError,
    UnleashStore,
};
use uuid::Uuid;

use crate::auth::{AuthenticatedSession, Capability};
use crate::error::store_error_to_ipc_error;

use super::{
    DaemonRuntimeState, DispatchRequest, DispatchResponse, PreparedCommand,
    access_denied_projection, decode_command_payload, decode_payload, decode_query_payload,
    execute_prepared_command, finish_direct_command, has_only_keys, internal_ipc_error,
    invalid_projection, project_list_response, projection_response,
    publish_committed_events_ordered, query_projection_response, run_prepared_command,
    simple_prepared_command,
};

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
    if !query.payload.is_empty()
        && matches!(
            query.query_type.as_str(),
            "GetDaemonStatus" | "GetHealth" | "GetStateSnapshot"
        )
    {
        return Some(Err(IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "Payload de requête invalide",
            RetryClass::Never,
        )));
    }
    match query.query_type.as_str() {
        "GetDaemonStatus" => Some(query_daemon_status(state, session, query.request_id).await),
        "GetHealth" => Some(query_health(state, session, query.request_id).await),
        "GetStateSnapshot" => Some(query_state_snapshot(state, session, query).await),
        "GetCommandReceipt" => Some(query_command_receipt(state, session, query).await),
        "ReadTerminalLog" => {
            Some(crate::terminal_service::read_log(state, session, query.clone()).await)
        }
        "GetProviderProfile" => Some(
            crate::provider_profile_validation_service::query(
                Arc::clone(&state.store),
                session.clone(),
                query.clone(),
            )
            .await,
        ),
        "ListProviderProfiles" => Some(
            crate::provider_profile_validation_service::list(
                Arc::clone(&state.store),
                session,
                query.clone(),
            )
            .await,
        ),
        "ListProjects" | "GetProject" | "ReadSettings" => {
            Some(query_project_or_settings(state, session, query).await)
        }
        "ListWorktrees" => {
            Some(crate::worktree_inventory::query(state, session, query.clone()).await)
        }
        "GetClientCapabilities" => Some(query_client_capabilities(state, session, query).await),
        "GetOverview" => Some(query_overview(state, session, query).await),
        "GetActivitySnapshot" => Some(query_activity_snapshot(state, session, query).await),
        "ListAlerts" => Some(query_list_alerts(state, session, query).await),
        "GetOperation" => Some(query_get_operation(state, session, query).await),
        "GetProcess" => Some(query_get_process(state, session, query).await),
        "ListProcesses" => Some(query_list_processes(state, session, query).await),
        "DiscoverTerminals" => Some(query_discover_terminals(state, session, query).await),
        "GetWorktree" => Some(query_get_worktree(state, session, query).await),
        "GetWorkspace" => Some(query_get_workspace(state, session, query).await),
        "ListWorkspaces" => Some(query_list_workspaces(state, session, query).await),
        "GetWorkspaceDiff" => Some(query_get_workspace_diff(state, session, query).await),
        "GetSnapshot" => Some(query_get_snapshot(state, session, query).await),
        "GetContextManifest" => Some(query_get_context_manifest(state, session, query).await),
        "CompareContexts" => Some(query_compare_contexts(state, session, query).await),
        "SearchEvents" => Some(query_search_events(state, session, query).await),
        _ => None,
    }
}

async fn try_dispatch_command(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Option<Result<CommandReceipt, IpcError>> {
    match cmd.command_type.as_str() {
        "ReconcileProcess" => Some(
            match crate::terminal_service::reconcile_release(state, session, cmd.clone()).await {
                Ok(outcome) => Ok(finish_direct_command(state, outcome, 2, false).await),
                Err(err) => Err(err),
            },
        ),
        "SetProviderProfile" | "TestProviderProfile" => {
            Some(handle_provider_profile_command(state, session, cmd).await)
        }
        "CreateProject" => Some(match prepare_create_project(session, cmd.clone()) {
            Ok(prepared) => run_prepared_command(state, session, prepared).await,
            Err(err) => Err(err),
        }),
        "ReviseProject" => Some(match prepare_revise_project(session, cmd.clone()) {
            Ok(prepared) => run_prepared_command(state, session, prepared).await,
            Err(err) => Err(err),
        }),
        "SetSettings" => Some(
            match prepare_set_settings(state, session, cmd.clone()).await {
                Ok(prepared) => run_prepared_command(state, session, prepared).await,
                Err(err) => Err(err),
            },
        ),
        "AcquireTerminal" | "SendTerminalInput" | "ReleaseTerminal" | "ResizeTerminal" => {
            Some(handle_terminal_command(state, session, cmd).await)
        }
        "StopDaemon" => Some(handle_stop_daemon_command(state, session, cmd).await),
        "StopProcess" => Some(handle_stop_process_command(state, session, cmd).await),
        "RetireWorktree" => Some(handle_retire_worktree_command(state, session, cmd).await),
        "RequestContextCompaction" => {
            Some(handle_request_context_compaction_command(state, session, cmd).await)
        }
        _ => None,
    }
}

async fn handle_provider_profile_command(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let outcome = if cmd.command_type == "SetProviderProfile" {
        crate::provider_profile_service::commit(
            Arc::clone(&state.store),
            session.clone(),
            cmd.clone(),
        )
        .await?
    } else if matches!(
        cmd.payload.get("phase").and_then(Value::as_str),
        Some("connect" | "inventory")
    ) {
        crate::provider_probe_connect_service::commit(state, session.clone(), cmd.clone()).await?
    } else {
        crate::provider_profile_validation_service::commit(
            Arc::clone(&state.store),
            session.clone(),
            cmd.clone(),
        )
        .await?
    };

    let receipt = finish_direct_command(state, outcome, 1, true).await;
    // On a replay the Store checks whether this generation is still waiting for placement.
    if cmd.command_type == "TestProviderProfile"
        && cmd.payload.get("phase").and_then(Value::as_str) == Some("generation_probe")
        && receipt.state == ReceiptState::Accepted
    {
        crate::provider_probe_generation_service::start(state, session, cmd);
    }
    Ok(receipt)
}

async fn handle_terminal_command(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let req = match cmd.command_type.as_str() {
        "AcquireTerminal" => {
            crate::terminal_service::prepare_acquisition(state, session, cmd.clone()).await?
        }
        "SendTerminalInput" => crate::terminal_service::prepare_input(session, cmd.clone())?,
        "ReleaseTerminal" => crate::terminal_service::prepare_release(session, cmd.clone())?,
        "ResizeTerminal" => crate::terminal_service::prepare_resize(session, cmd.clone())?,
        other => {
            return Err(internal_ipc_error(
                &format!("Commande terminal inattendue : '{other}'"),
                Some(cmd.command_id),
            ));
        }
    };
    let prepared = PreparedCommand {
        req,
        stop_reason: None,
        stop_drain_timeout: None,
    };
    let (receipt, newly_committed, _, _) =
        execute_prepared_command(state, session, prepared).await?;

    if cmd.command_type == "AcquireTerminal" {
        if cmd.payload.contains_key("terminal_id") {
            if newly_committed {
                crate::terminal_service::start_registered(
                    state,
                    session.actor_id.clone(),
                    cmd.command_id,
                );
            }
        } else {
            crate::terminal_service::start(
                state,
                unleash_domain::TerminalId::from_uuid(cmd.aggregate_id),
            );
        }
    }
    if newly_committed && cmd.command_type == "ReleaseTerminal" {
        crate::terminal_service::start_release(state, session.actor_id.clone(), cmd.command_id);
    }
    if newly_committed
        && cmd.command_type == "SendTerminalInput"
        && let Ok(input) = crate::terminal_service::decode_input(cmd)
    {
        crate::terminal_service::start_input(
            state,
            session.actor_id.clone(),
            cmd.command_id,
            input,
        );
    }
    if newly_committed && cmd.command_type == "ResizeTerminal" {
        crate::terminal_service::start_resize(state, session.actor_id.clone(), cmd.command_id);
    }

    Ok(receipt)
}

async fn handle_stop_daemon_command(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let prepared = prepare_stop_daemon(state, session, cmd.clone())?;
    let (receipt, newly_committed, stop_reason, stop_drain_timeout) =
        execute_prepared_command(state, session, prepared).await?;
    if newly_committed && let Some(stop_reason) = stop_reason {
        state.mark_draining();
        let _ = state.stop_tx.try_send(super::StopRequest {
            reason: stop_reason,
            drain_timeout_override: stop_drain_timeout,
            ack: None,
        });
    }
    Ok(receipt)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReceiptQueryPayload {
    pub(super) command_id: CommandId,
    #[serde(default, deserialize_with = "deserialize_result_reference")]
    pub(super) result_ref: Option<String>,
}

fn deserialize_result_reference<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let reference = String::deserialize(deserializer)?;
    if reference.is_empty() || reference.len() > 128 || reference.chars().any(char::is_control) {
        return Err(serde::de::Error::custom("invalid result reference"));
    }
    Ok(Some(reference))
}

const DISCOVERY_QUERY_PREFIX: &str = "discovery-query:";

async fn query_discovery_page(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    request_id: RequestId,
    project_id: Option<ProjectId>,
    command: CommandId,
    reference: &str,
) -> Result<QueryResponse, IpcError> {
    let invalid = || {
        IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "La page de découverte requiert son projet et sa référence exacte",
            RetryClass::Never,
        )
        .with_command_id(command)
    };
    let project = project_id
        .filter(|project| !project.as_uuid().is_nil())
        .ok_or_else(invalid)?;
    let query_id = reference
        .strip_prefix(DISCOVERY_QUERY_PREFIX)
        .and_then(|suffix| Uuid::parse_str(suffix).ok())
        .filter(|id| !id.is_nil() && unleash_protocol::discovery_query_result_ref(*id) == reference)
        .ok_or_else(invalid)?;

    let store = Arc::clone(&state.store);
    let actor = session.actor_id.clone();
    let snapshot = tokio::task::spawn_blocking(move || {
        store.inspect_discovery_query_result(&actor, command, query_id, project)
    })
    .await
    .map_err(|_| {
        internal_ipc_error(
            "Lecture de la page de découverte interrompue",
            Some(command),
        )
    })?
    .map_err(|error| store_error_to_ipc_error(&error, Some(command)))?;
    Ok(QueryResponse {
        request_id,
        watermark: Some(snapshot.cursor),
        result: snapshot.value,
    })
}

async fn query_terminal_acquisition_result(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    request_id: RequestId,
    project_id: Option<ProjectId>,
    command: CommandId,
    reference: String,
) -> Result<QueryResponse, IpcError> {
    let project = project_id.ok_or_else(|| {
        IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "Acquisition result requires its exact project",
            RetryClass::Never,
        )
    })?;
    let store = Arc::clone(&state.store);
    let actor = session.actor_id.clone();
    let snapshot = tokio::task::spawn_blocking(move || {
        store.inspect_terminal_acquisition_result(&actor, command, &reference, project)
    })
    .await
    .map_err(|_| internal_ipc_error("Acquisition result inspection task failed", Some(command)))?
    .map_err(|error| store_error_to_ipc_error(&error, Some(command)))?;
    let result = serde_json::to_value(snapshot.value).map_err(|_| {
        internal_ipc_error("Acquisition result serialization failed", Some(command))
    })?;
    Ok(QueryResponse {
        request_id,
        watermark: Some(snapshot.cursor),
        result,
    })
}

pub(super) fn parse_receipt_query(
    session: &AuthenticatedSession,
    payload: Map<String, Value>,
) -> Result<(ReceiptQueryPayload, bool), IpcError> {
    let discovery = payload
        .get("result_ref")
        .and_then(Value::as_str)
        .is_some_and(|reference| reference.starts_with(DISCOVERY_QUERY_PREFIX));
    // Le project_id de la requête est déclaré par le client, pas la provenance du reçu.
    // Seule la lecture de découverte vérifie ici cette provenance et la portée du projet.
    if session.allowed_projects.is_some() && !discovery {
        return Err(IpcError::from_reason(
            ReasonCode::AccessDenied,
            "Provenance du reçu non vérifiée pour cette portée",
        ));
    }
    let parsed = serde_json::from_value(Value::Object(payload)).map_err(|_| {
        IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "Payload GetCommandReceipt invalide",
            RetryClass::Never,
        )
    })?;
    Ok((parsed, discovery))
}

async fn query_command_receipt(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let (payload, discovery) = parse_receipt_query(session, query.payload.clone())?;
    let cmd_id = payload.command_id;
    if let Some(reference) = payload.result_ref {
        if discovery {
            return query_discovery_page(
                state,
                session,
                query.request_id,
                query.project_id,
                cmd_id,
                &reference,
            )
            .await;
        }
        if reference.starts_with(
            unleash_store::terminal_allocations::terminal_release_history::TERMINAL_RELEASE_HISTORY_PREFIX,
        ) {
            let project = query.project_id.ok_or_else(|| {
                IpcError::new(
                    ErrorCode::InvalidArgument,
                    None,
                    "Historical release result requires its exact project",
                    RetryClass::Never,
                )
                .with_command_id(cmd_id)
            })?;
            let store = Arc::clone(&state.store);
            let caller = CallerAuthority {
                actor_id: session.actor_id.clone(),
                role: CallerRole::PolicyAdmin,
            };
            let snapshot = tokio::task::spawn_blocking(move || {
                store.inspect_terminal_release_reconciliation_result(
                    &caller,
                    cmd_id,
                    &reference,
                    project,
                )
            })
            .await
            .map_err(|_| {
                internal_ipc_error("Historical release result inspection task failed", Some(cmd_id))
            })?
            .map_err(|error| store_error_to_ipc_error(&error, Some(cmd_id)))?;
            let result = serde_json::to_value(snapshot.value).map_err(|_| {
                internal_ipc_error(
                    "Historical release result serialization failed",
                    Some(cmd_id),
                )
            })?;
            return Ok(QueryResponse {
                request_id: query.request_id,
                watermark: Some(snapshot.cursor),
                result,
            });
        }
        return query_terminal_acquisition_result(
            state,
            session,
            query.request_id,
            query.project_id,
            cmd_id,
            reference,
        )
        .await;
    }
    query_receipt_body(state, session, query.request_id, cmd_id).await
}

async fn query_receipt_body(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    request_id: RequestId,
    cmd_id: CommandId,
) -> Result<QueryResponse, IpcError> {
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();

    let outcome =
        tokio::task::spawn_blocking(move || store.inspect_command_receipt(&actor_id, cmd_id))
            .await
            .map_err(|e| {
                internal_ipc_error(&format!("Join error GetCommandReceipt: {e}"), Some(cmd_id))
            })?
            .map_err(|e| store_error_to_ipc_error(&e, Some(cmd_id)))?;

    receipt_inspection_response(request_id, cmd_id, outcome)
}

pub(super) fn receipt_inspection_response(
    request_id: RequestId,
    cmd_id: CommandId,
    outcome: ReceiptInspectionOutcome,
) -> Result<QueryResponse, IpcError> {
    match outcome {
        ReceiptInspectionOutcome::Full(inspection) => {
            let result = serde_json::to_value(inspection).map_err(|e| {
                internal_ipc_error(
                    &format!("Sérialisation CommandReceiptInspection échouée : {e}"),
                    Some(cmd_id),
                )
            })?;
            Ok(QueryResponse {
                request_id,
                watermark: None,
                result,
            })
        }
        ReceiptInspectionOutcome::Tombstone {
            receipt_id,
            command_id,
            ..
        } => Err(IpcError::from_reason(
            ReasonCode::IdempotencyWindowExpired,
            format!("Réponse complète expirée et purgée en tombstone (reçu {receipt_id})"),
        )
        .with_command_id(command_id)),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsQueryPayload {
    scope_kind: unleash_store::SettingsScopeKind,
    scope_id: String,
}

fn parse_settings_query(
    query: &QueryEnvelope,
    restricted: bool,
) -> Result<SettingsQueryPayload, IpcError> {
    let parsed: SettingsQueryPayload = decode_query_payload(query)?;
    match parsed.scope_kind {
        unleash_store::SettingsScopeKind::Project
            if query
                .project_id
                .is_some_and(|p| p.to_string() == parsed.scope_id) => {}
        unleash_store::SettingsScopeKind::User
            if query.project_id.is_none() && parsed.scope_id == "default" =>
        {
            if restricted {
                return Err(access_denied_projection());
            }
        }
        _ => return Err(invalid_projection()),
    }
    Ok(parsed)
}

async fn query_project_or_settings(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let name = query.query_type.clone();
    let project_id = query.project_id;
    let allowed = session.allowed_projects.clone();
    let settings = if name == "ReadSettings" {
        Some(parse_settings_query(query, allowed.is_some())?)
    } else {
        if !query.payload.is_empty() {
            return Err(invalid_projection());
        }
        if name == "GetProject" && project_id.is_none() {
            return Err(invalid_projection());
        }
        None
    };
    let store = Arc::clone(&state.store);
    let (value, cursor) =
        tokio::task::spawn_blocking(move || -> Result<(Value, EventCursor), IpcError> {
            let map_error = |e: StoreError| store_error_to_ipc_error(&e, None);
            match name.as_str() {
                "ListProjects" => project_list_response(
                    store.list_projects_snapshot().map_err(map_error)?,
                    project_id,
                    allowed.as_ref(),
                ),
                "GetProject" => projection_response(
                    store
                        .get_project_snapshot(project_id.ok_or_else(invalid_projection)?)
                        .map_err(map_error)?,
                ),
                "ReadSettings" => {
                    let settings = settings.ok_or_else(invalid_projection)?;
                    projection_response(
                        store
                            .read_settings_snapshot(settings.scope_kind, &settings.scope_id)
                            .map_err(map_error)?,
                    )
                }
                _ => Err(invalid_projection()),
            }
        })
        .await
        .map_err(|_| internal_ipc_error("Lecture de projection interrompue", None))??;
    Ok(QueryResponse {
        request_id: query.request_id,
        watermark: Some(cursor),
        result: value,
    })
}

async fn query_daemon_status(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    request_id: RequestId,
) -> Result<QueryResponse, IpcError> {
    if !session.capabilities.contains(&Capability::Administer) {
        return Ok(QueryResponse {
            request_id,
            watermark: None,
            result: json!({"mode": state.current_mode().to_string()}),
        });
    }
    let store = Arc::clone(&state.store);
    let mode_mem = state.current_mode();
    let allowed = session.allowed_projects.clone();
    let is_scoped = allowed.is_some();
    let (daemon_row, watermark, dead_letters) = tokio::task::spawn_blocking(move || {
        let dl = match allowed {
            Some(ref allowed_projects) => store.list_dead_letters_for_projects(allowed_projects)?,
            None => store.list_dead_letters()?,
        };
        let snap = store.read_snapshot(|conn, _ctx| {
            let row = read_daemon_row_conn(conn)?;
            let wm = read_watermark_conn(conn, row.stream_id)?;
            Ok((row, wm))
        })?;
        Ok::<_, StoreError>((snap.0, snap.1, dl))
    })
    .await
    .map_err(|e| internal_ipc_error(&format!("Join error GetDaemonStatus: {e}"), None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    let result = json!({
        "mode": mode_mem.to_string(),
        "persisted_mode": daemon_row.mode.to_string(),
        "authority_generation": daemon_row.authority_generation,
        "daemon_epoch": daemon_row.daemon_epoch.as_u64(),
        "daemon_instance_id": if is_scoped { Value::Null } else { json!(daemon_row.daemon_instance_id) },
        "stream_id": daemon_row.stream_id,
        "revision": daemon_row.revision.as_u64(),
        "owner_uid": if is_scoped { Value::Null } else { json!(daemon_row.owner_uid) },
        "actor_id": if is_scoped { Value::Null } else { json!(session.actor_id.as_str()) },
        "started_at_ms": daemon_row.started_at_ms.as_i64(),
        "dead_letter": dead_letters,
        "dead_letter_count": dead_letters.len(),
        "watermark": watermark,
    });
    Ok(QueryResponse {
        request_id,
        watermark: Some(watermark),
        result,
    })
}

async fn query_health(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    request_id: RequestId,
) -> Result<QueryResponse, IpcError> {
    let store = Arc::clone(&state.store);
    let search_paths = state.browser_search_paths.clone();
    let mode_mem = state.current_mode();
    let allowed = session.allowed_projects.clone();
    let is_scoped = allowed.is_some();
    let (daemon_row, watermark, dead_letters, telemetry) = tokio::task::spawn_blocking(move || {
        let dl = match allowed {
            Some(ref allowed_projects) => store.list_dead_letters_for_projects(allowed_projects)?,
            None => store.list_dead_letters()?,
        };
        let telemetry = if allowed.is_some() {
            None
        } else {
            Some((store.wal_telemetry(), store.runtime_manifest().clone()))
        };
        let snap = store.read_snapshot(|conn, _ctx| {
            let row = read_daemon_row_conn(conn)?;
            let wm = read_watermark_conn(conn, row.stream_id)?;
            Ok((row, wm))
        })?;
        Ok::<_, StoreError>((snap.0, snap.1, dl, telemetry))
    })
    .await
    .map_err(|e| internal_ipc_error(&format!("Join error GetHealth: {e}"), None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;
    // Inventaire hors de la fermeture Store et borné dans le temps (ENG-ASYNC-003) :
    // une métadonnée/entrée bloquante ne doit ni retenir le Store ni suspendre l'arrêt.
    // En portée projet restreinte (`SEC-P2-1`), la télémétrie globale multi-projets reste masquée.
    let browser_runtimes = if is_scoped {
        Value::Null
    } else {
        let inventory_task = tokio::task::spawn_blocking(move || {
            unleash_browser::inventory_local_runtimes(&search_paths)
        });
        let inv =
            match tokio::time::timeout(std::time::Duration::from_secs(2), inventory_task).await {
                Ok(Ok(inv)) => inv,
                Ok(Err(_)) | Err(_) => unleash_browser::LocalRuntimeInventory {
                    chrome_for_testing: Vec::new(),
                    chromedrivers: Vec::new(),
                    paired_chrome_driver_ready: false,
                    status_note: "Inventaire local navigateur indisponible ou expiré".to_owned(),
                },
            };
        serde_json::to_value(inv).unwrap_or(Value::Null)
    };

    let (sqlite_runtime_json, wal_telemetry_json) = match telemetry {
        Some((wal, manifest)) => (
            serde_json::to_value(manifest).unwrap_or(Value::Null),
            json!({
                "queue_depth": wal.queue_depth,
                "max_queue_depth_observed": wal.max_queue_depth_observed,
                "total_submitted": wal.total_submitted,
                "total_rejected_backpressure": wal.total_rejected_backpressure,
                "total_rejected_wal_stop": wal.total_rejected_wal_stop,
                "wal_bytes": wal.wal_bytes,
                "max_wal_bytes_observed": wal.max_wal_bytes_observed,
                "passive_checkpoints": wal.passive_checkpoints,
                "truncate_checkpoints": wal.truncate_checkpoints,
                "last_checkpoint_frames": wal.last_checkpoint_frames,
                "active_readers": wal.active_readers,
                "oldest_reader_age_ms": wal.oldest_reader_age_ms,
                "expired_readers_terminated": wal.expired_readers_terminated,
                "reader_neutralization_blocked": wal.reader_neutralization_blocked,
            }),
        ),
        None => (Value::Null, Value::Null),
    };

    let health_status = if matches!(
        mode_mem,
        DaemonMode::Degraded | DaemonMode::ReadOnlyRecovery
    ) || !dead_letters.is_empty()
    {
        "degraded"
    } else {
        "healthy"
    };
    let result = json!({
        "status": health_status,
        "mode": mode_mem.to_string(),
        "authority_generation": daemon_row.authority_generation,
        "daemon_epoch": daemon_row.daemon_epoch.as_u64(),
        "revision": daemon_row.revision.as_u64(),
        "dead_letter": dead_letters,
        "dead_letter_count": dead_letters.len(),
        "browser_runtimes": browser_runtimes,
        "sqlite_runtime": sqlite_runtime_json,
        "wal_telemetry": wal_telemetry_json,
        "watermark": watermark,
    });
    Ok(QueryResponse {
        request_id,
        watermark: Some(watermark),
        result,
    })
}

async fn query_state_snapshot(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let store = Arc::clone(&state.store);
    let proj_filter = query.project_id;
    let allowed_projects = session.allowed_projects.clone();
    let terminal_actor = session.actor_id.clone();
    let (snapshot_val, watermark) = tokio::task::spawn_blocking(move || {
        store.read_snapshot(|conn, _ctx| {
            let daemon_row = read_daemon_row_conn(conn)?;
            let wm = read_watermark_conn(conn, daemon_row.stream_id)?;
            let projects = read_projects_conn(conn, proj_filter, allowed_projects.as_ref())?;
            let missions = read_missions_conn(conn, proj_filter, allowed_projects.as_ref())?;
            let terminals = crate::terminal_service::read_terminal_metadata(
                conn,
                &terminal_actor,
                proj_filter,
                allowed_projects.as_ref(),
            )?;
            let val = json!({
                "daemon": {
                    "authority_generation": daemon_row.authority_generation,
                    "daemon_epoch": daemon_row.daemon_epoch.as_u64(),
                    "daemon_instance_id": daemon_row.daemon_instance_id,
                    "stream_id": daemon_row.stream_id,
                    "mode": daemon_row.mode.to_string(),
                    "revision": daemon_row.revision.as_u64(),
                },
                "projects": projects,
                "missions": missions,
                "terminals": terminals,
            });
            Ok((val, wm))
        })
    })
    .await
    .map_err(|e| internal_ipc_error(&format!("Join error GetStateSnapshot: {e}"), None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    Ok(QueryResponse {
        request_id: query.request_id,
        watermark: Some(watermark),
        result: snapshot_val,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetSettingsPayload {
    scope_kind: unleash_store::SettingsScopeKind,
    scope_id: String,
    patch: Value,
}

fn validate_settings_patch_keys(value: &Value) -> Option<()> {
    if !has_only_keys(
        value,
        &[
            "execution_pool",
            "retention_policy",
            "confirm_retention_shortening",
            "analyzer_paths",
            "terminal_runtime",
            "budget_account",
            "chat_default_profile",
        ],
    ) {
        return None;
    }
    let object = value.as_object()?;
    if let Some(pool) = object.get("execution_pool").filter(|v| !v.is_null())
        && !has_only_keys(
            pool,
            &[
                "max_active_executions",
                "control_reserve_mode",
                "control_reserved_units",
                "control_burst_limit",
                "checkpoint_escalation_s",
                "project_weight",
            ],
        )
    {
        return None;
    }
    if let Some(policy) = object.get("retention_policy").filter(|v| !v.is_null())
        && !has_only_keys(
            policy,
            &[
                "policy_version",
                "command_receipts_min_days",
                "events_min_days",
                "model_payloads_days",
                "tool_terminal_logs_days",
                "browser_artifacts_days",
                "dirty_captures_days",
                "automation_data_days",
                "document_copies_days",
                "export_artifacts_days",
                "logs_telemetry_days",
                "local_backups_daily",
                "local_backups_weekly",
                "max_backup_rotation_days",
            ],
        )
    {
        return None;
    }
    // Les chemins d'analyseurs ne sont pas encore validés jusqu'au binaire/source effectif.
    if let Some(paths) = object.get("analyzer_paths").filter(|v| !v.is_null())
        && !paths.as_array().is_some_and(Vec::is_empty)
    {
        return None;
    }
    Some(())
}

fn strict_settings_patch(
    mut value: Value,
    scope_kind: unleash_store::SettingsScopeKind,
    scope_id: &str,
) -> Option<unleash_store::SettingsPatch> {
    validate_settings_patch_keys(&value)?;
    let terminal = value
        .as_object_mut()?
        .remove("terminal_runtime")
        .filter(|v| !v.is_null());
    let budget_account = value
        .as_object_mut()?
        .remove("budget_account")
        .filter(|v| !v.is_null());
    let chat_default_profile = value
        .as_object_mut()?
        .remove("chat_default_profile")
        .map(serde_json::from_value::<unleash_protocol::dto::ChatDefaultProfileChange>)
        .transpose()
        .ok()?;
    if terminal.is_some() || budget_account.is_some() || chat_default_profile.is_some() {
        value
            .as_object_mut()?
            .entry("confirm_retention_shortening")
            .or_insert(Value::Bool(false));
    }
    let mut patch: unleash_store::SettingsPatch = serde_json::from_value(value).ok()?;
    let mut extra = Map::new();
    if let Some(raw) = terminal {
        let typed: unleash_store::terminal_allocations::TerminalRuntimeSettings =
            serde_json::from_value(raw).ok()?;
        typed.validate().ok()?;
        extra.insert("terminal_runtime".into(), serde_json::to_value(typed).ok()?);
    }
    if let Some(raw_budget) = budget_account {
        let typed: unleash_store::BudgetAccountSettingsPatch =
            serde_json::from_value(raw_budget).ok()?;
        typed.validate(scope_kind, scope_id).ok()?;
        extra.insert("budget_account".into(), serde_json::to_value(typed).ok()?);
    }
    if let Some(change) = chat_default_profile {
        extra.insert(
            "chat_default_profile".into(),
            serde_json::to_value(change).ok()?,
        );
    }
    if !extra.is_empty() {
        patch.extra_typed = Some(extra);
    }
    Some(patch)
}

fn invalid_admin_command(command_id: CommandId) -> IpcError {
    IpcError::new(
        ErrorCode::InvalidArgument,
        None,
        "Commande administrative invalide ou non prise en charge",
        RetryClass::Never,
    )
    .with_command_id(command_id)
}

async fn prepare_set_settings(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
) -> Result<PreparedCommand, IpcError> {
    let cid = cmd.command_id;
    let invalid = || invalid_admin_command(cid);
    let caller = CallerAuthority {
        actor_id: session.actor_id.clone(),
        role: CallerRole::PolicyAdmin,
    };
    let payload: SetSettingsPayload =
        serde_json::from_value(Value::Object(cmd.payload.clone())).map_err(|_| invalid())?;
    match payload.scope_kind {
        unleash_store::SettingsScopeKind::User
            if payload.scope_id == "default"
                && cmd.project_id.is_none()
                && cmd.aggregate_id == state.authority_generation.as_uuid() => {}
        unleash_store::SettingsScopeKind::Project
            if cmd.project_id.is_some_and(|id| {
                id.to_string() == payload.scope_id && id.as_uuid() == cmd.aggregate_id
            }) => {}
        _ => return Err(invalid()),
    }
    let mut patch = payload.patch;
    let fields = patch.as_object_mut().ok_or_else(invalid)?;
    let binding: Option<unleash_store::ModelSelectionBindingChange> = fields
        .remove("model_selection_binding")
        .map(serde_json::from_value)
        .transpose()
        .map_err(|_| invalid())?;
    // Patch fermé (REQ-MODEL-002) : version, auteur et reçu ne viennent jamais du client.
    let policy: Option<unleash_store::ModelPolicyVersionChange> = fields
        .remove("model_policy_version")
        .map(serde_json::from_value)
        .transpose()
        .map_err(|_| invalid())?;
    if binding.is_some() || policy.is_some() {
        fields
            .entry("confirm_retention_shortening")
            .or_insert(Value::Bool(false));
    }
    let patch =
        strict_settings_patch(patch, payload.scope_kind, &payload.scope_id).ok_or_else(invalid)?;
    let mutation = match (binding, policy) {
        (None, None) => CommandMutation::SetSettings {
            scope_kind: payload.scope_kind,
            scope_id: payload.scope_id,
            caller,
            patch,
        },
        (binding, policy) => CommandMutation::SetSettingsWithModelConfiguration {
            scope_kind: payload.scope_kind,
            scope_id: payload.scope_id,
            caller,
            patch,
            binding: binding.map(Box::new),
            policy: policy.map(Box::new),
        },
    };
    let mut prepared = simple_prepared_command(
        session,
        cmd.clone(),
        AggregateKind::Settings,
        ReceiptState::Accepted,
        None,
        mutation,
        Vec::new(),
    );
    if let Some(pins) =
        crate::terminal_service::prepare_configuration_objects(state, &session.actor_id, &cmd)
            .await?
        && let CommandMutation::SetSettings { patch, .. }
        | CommandMutation::SetSettingsWithModelSelectionBinding { patch, .. }
        | CommandMutation::SetSettingsWithModelConfiguration { patch, .. } =
            &mut prepared.req.mutation
    {
        patch.extra_typed.get_or_insert_with(Map::new).insert(
            "__terminal_prepared".into(),
            serde_json::to_value(pins)
                .map_err(|_| internal_ipc_error("Terminal preparation serialization", Some(cid)))?,
        );
    }
    Ok(prepared)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviseProjectPayload {
    name: String,
    description: String,
    weight: i64,
    primary_root_path: Option<String>,
    sources: Vec<StrictProjectSource>,
    repositories: Vec<StrictProjectRepository>,
    settings_json: Map<String, Value>,
    #[serde(default)]
    adopt_workspace: Option<unleash_protocol::dto::core_admin::AdoptWorkspacePayload>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StrictProjectSource {
    kind: String,
    path_or_uri: String,
    label: String,
    read_only: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StrictProjectRepository {
    repo_id: String,
    root_path: String,
    default_branch: Option<String>,
}

fn prepare_revise_project(
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
) -> Result<PreparedCommand, IpcError> {
    let cid = cmd.command_id;
    let invalid = || {
        IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "ReviseProject : payload ou cible invalide",
            RetryClass::Never,
        )
        .with_command_id(cid)
    };
    let project_id = cmd.project_id.ok_or_else(invalid)?;
    if project_id.as_uuid() != cmd.aggregate_id {
        return Err(invalid());
    }
    let payload: ReviseProjectPayload =
        decode_command_payload(&cmd, "ReviseProject : payload ou cible invalide")?;
    // Sans schéma de paramètres versionné ni validation des URI distantes, refuser ces entrées.
    if !payload.settings_json.is_empty()
        || payload
            .sources
            .iter()
            .any(|s| !matches!(s.kind.as_str(), "directory" | "git" | "local"))
    {
        return Err(invalid());
    }
    let sources = payload
        .sources
        .into_iter()
        .map(|s| unleash_store::ProjectSourceSpec {
            kind: s.kind,
            path_or_uri: s.path_or_uri,
            label: s.label,
            read_only: s.read_only,
        })
        .collect();
    let repositories = payload
        .repositories
        .into_iter()
        .map(|r| unleash_store::ProjectRepositorySpec {
            repo_id: r.repo_id,
            root_path: r.root_path,
            default_branch: r.default_branch,
        })
        .collect();
    let project = unleash_store::projects_settings::ProjectRevisionSpec {
        project_id,
        name: payload.name,
        description: payload.description,
        weight: payload.weight,
        primary_root_path: payload.primary_root_path,
        sources,
        repositories,
        settings_json: Value::Object(payload.settings_json),
    };
    let mutation = match payload.adopt_workspace {
        Some(adoption) => CommandMutation::ReviseProjectWithWorkspace {
            project,
            root_path: adoption.root_path,
        },
        None => CommandMutation::ReviseProject {
            project_id: project.project_id,
            name: project.name,
            description: project.description,
            weight: project.weight,
            primary_root_path: project.primary_root_path,
            sources: project.sources,
            repositories: project.repositories,
            settings_json: project.settings_json,
        },
    };
    Ok(simple_prepared_command(
        session,
        cmd,
        AggregateKind::Project,
        ReceiptState::Accepted,
        None,
        mutation,
        Vec::new(),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateProjectPayload {
    name: Option<String>,
    weight: Option<i64>,
    #[serde(default)]
    workspace_slug: Option<String>,
}

fn validate_project_workspace_slug(raw: &str) -> Result<String, &'static str> {
    let normalized = raw.trim().to_ascii_lowercase();
    if normalized.is_empty() || normalized.len() > 128 {
        return Err("CreateProject : workspace_slug doit contenir entre 1 et 128 caractères");
    }
    if normalized.contains("..")
        || !normalized.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.')
        })
    {
        return Err("CreateProject : workspace_slug contient des caractères interdits");
    }
    Ok(normalized)
}

pub(super) fn prepare_create_project(
    session: &AuthenticatedSession,
    mut cmd: CommandEnvelope,
) -> Result<PreparedCommand, IpcError> {
    let cid = cmd.command_id;
    let correlation_id = cmd.request_id.as_uuid();
    let project_id = match cmd.project_id {
        Some(pid) => {
            if pid.as_uuid() != cmd.aggregate_id {
                return Err(IpcError::new(
                    ErrorCode::InvalidArgument,
                    None,
                    "CreateProject : aggregate_id doit correspondre à project_id",
                    RetryClass::Never,
                )
                .with_command_id(cid));
            }
            pid
        }
        None => ProjectId::from_uuid(cmd.aggregate_id),
    };
    let payload: CreateProjectPayload =
        decode_command_payload(&cmd, "Payload CreateProject invalide")?;
    if let Some(ref raw_ws) = payload.workspace_slug {
        let normalized_ws = validate_project_workspace_slug(raw_ws).map_err(|msg| {
            IpcError::new(ErrorCode::InvalidArgument, None, msg, RetryClass::Never)
                .with_command_id(cid)
        })?;
        cmd.payload
            .insert(String::from("workspace_slug"), Value::String(normalized_ws));
    }
    let name = payload
        .name
        .unwrap_or_else(|| format!("project-{project_id}"));
    if name.trim().is_empty() {
        return Err(IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "CreateProject : name ne peut pas être vide",
            RetryClass::Never,
        )
        .with_command_id(cid));
    }
    let weight = payload.weight.unwrap_or(1);
    if !(1..=10).contains(&weight) {
        return Err(IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "CreateProject : weight doit être compris entre 1 et 10",
            RetryClass::Never,
        )
        .with_command_id(cid));
    }

    let mut ev_payload = Map::new();
    ev_payload.insert(String::from("name"), Value::String(name.clone()));
    ev_payload.insert(String::from("weight"), Value::from(weight));

    Ok(simple_prepared_command(
        session,
        cmd,
        AggregateKind::Project,
        ReceiptState::Completed,
        None,
        CommandMutation::CreateProject {
            project_id,
            name,
            weight,
        },
        vec![EventAppendSpec {
            event_type: String::from("ProjectCreated"),
            aggregate_type: AggregateKind::Project,
            aggregate_id: project_id.as_uuid(),
            aggregate_revision: Revision::new(1),
            project_id: Some(project_id),
            correlation_id,
            causation_kind: EventCausationKind::Command,
            causation_id: None,
            payload: ev_payload,
            sensitivity: Sensitivity::Project,
            outbox_destinations: Vec::new(),
        }],
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StopDaemonPayload {
    #[serde(rename = "reason")]
    _reason: Option<String>,
    #[serde(rename = "drain_timeout_ms")]
    _drain_timeout_ms: Option<u64>,
}

pub(super) fn validate_stop_daemon_payload(cmd: &CommandEnvelope) -> Result<(), IpcError> {
    decode_payload::<StopDaemonPayload>(&cmd.payload)
        .map(|_| ())
        .map_err(|_| {
            IpcError::new(
                ErrorCode::InvalidArgument,
                None,
                "Payload de commande invalide",
                RetryClass::Never,
            )
            .with_command_id(cmd.command_id)
        })
}

pub(super) fn validate_stop_drain_timeout_ms(
    payload: &Map<String, Value>,
    cid: CommandId,
) -> Result<Option<Duration>, IpcError> {
    let Some(val) = payload.get("drain_timeout_ms") else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let Some(ms) = val.as_u64() else {
        return Err(IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "StopDaemon : drain_timeout_ms doit être un entier positif ou nul en millisecondes",
            RetryClass::Never,
        )
        .with_command_id(cid));
    };
    if ms > 3_600_000 {
        return Err(IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "StopDaemon : drain_timeout_ms dépasse la borne maximale de 3600000 ms",
            RetryClass::Never,
        )
        .with_command_id(cid));
    }
    Ok(Some(Duration::from_millis(ms)))
}

fn prepare_stop_daemon(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
) -> Result<PreparedCommand, IpcError> {
    validate_stop_daemon_payload(&cmd)?;
    let cid = cmd.command_id;
    let correlation_id = cmd.request_id.as_uuid();
    if cmd.aggregate_id != state.authority_generation.as_uuid() {
        return Err(IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "StopDaemon requiert aggregate_id = authority_generation",
            RetryClass::Never,
        )
        .with_command_id(cid));
    }
    let drain_timeout_override = validate_stop_drain_timeout_ms(&cmd.payload, cid)?;
    let reason = cmd
        .payload
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("arrêt demandé via IPC")
        .to_owned();
    let op_id = OperationId::from_uuid(state.store.config().id_generator.new_uuid());
    let next_rev = cmd.expected_revision.next();
    let mut ev_payload = Map::new();
    ev_payload.insert(String::from("reason"), Value::String(reason.clone()));
    ev_payload.insert(
        String::from("operation_id"),
        Value::String(op_id.to_string()),
    );
    if let Some(dur) = drain_timeout_override {
        let ms = u64::try_from(dur.as_millis()).unwrap_or(u64::MAX);
        ev_payload.insert(String::from("drain_timeout_ms"), Value::from(ms));
    }

    Ok(PreparedCommand {
        req: unleash_store::CommitCommandRequest {
            actor_id: session.actor_id.clone(),
            envelope: cmd,
            target_aggregate: AggregateKind::Daemon,
            operation_id: Some(op_id),
            receipt_state: ReceiptState::Accepted,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::TransitionDaemonMode {
                target_mode: DaemonMode::Draining,
            },
            events: vec![EventAppendSpec {
                event_type: String::from("DaemonStopRequested"),
                aggregate_type: AggregateKind::Daemon,
                aggregate_id: state.authority_generation.as_uuid(),
                aggregate_revision: next_rev,
                project_id: None,
                correlation_id,
                causation_kind: EventCausationKind::Command,
                causation_id: None,
                payload: ev_payload,
                sensitivity: Sensitivity::Public,
                outbox_destinations: Vec::new(),
            }],
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        },
        stop_reason: Some(reason),
        stop_drain_timeout: drain_timeout_override,
    })
}

pub(super) fn read_daemon_row_conn(
    conn: &Connection,
) -> Result<unleash_store::DaemonStateRow, StoreError> {
    use unleash_domain::{DaemonMode as Dm, Revision as Rev};
    let row = conn
        .query_row(
            "SELECT owner_uid, authority_generation, daemon_epoch, daemon_instance_id, boot_identity,
                    stream_id, schema_version, mode, revision, started_at_ms
             FROM daemon_state WHERE singleton = 1",
            [],
            |r| {
                let owner_uid_i64: i64 = r.get(0)?;
                let auth_str: String = r.get(1)?;
                let epoch_i64: i64 = r.get(2)?;
                let inst_str: String = r.get(3)?;
                let boot_identity: String = r.get(4)?;
                let stream_str: String = r.get(5)?;
                let schema_version: i64 = r.get(6)?;
                let mode_str: String = r.get(7)?;
                let rev_i64: i64 = r.get(8)?;
                let started_i64: i64 = r.get(9)?;
                Ok((
                    owner_uid_i64,
                    auth_str,
                    epoch_i64,
                    inst_str,
                    boot_identity,
                    stream_str,
                    schema_version,
                    mode_str,
                    rev_i64,
                    started_i64,
                ))
            },
        )
        .map_err(StoreError::from_rusqlite)?;

    let owner_uid = u32::try_from(row.0)
        .map_err(|_| StoreError::InvariantViolation(String::from("owner_uid négatif")))?;
    let authority_generation = row.1.parse::<AuthorityGeneration>().map_err(|e| {
        StoreError::InvariantViolation(format!("authority_generation invalide : {e}"))
    })?;
    let daemon_epoch = DaemonEpoch::new(
        u64::try_from(row.2)
            .map_err(|_| StoreError::InvariantViolation(String::from("daemon_epoch invalide")))?,
    );
    let daemon_instance_id = row.3.parse::<DaemonInstanceId>().map_err(|e| {
        StoreError::InvariantViolation(format!("daemon_instance_id invalide : {e}"))
    })?;
    let stream_id = row
        .5
        .parse::<StreamId>()
        .map_err(|e| StoreError::InvariantViolation(format!("stream_id invalide : {e}")))?;
    let mode = match row.7.as_str() {
        "starting" => Dm::Starting,
        "recovering" => Dm::Recovering,
        "ready" => Dm::Ready,
        "degraded" => Dm::Degraded,
        "read_only_recovery" => Dm::ReadOnlyRecovery,
        "draining" => Dm::Draining,
        "stopped" => Dm::Stopped,
        other => {
            return Err(StoreError::InvariantViolation(format!(
                "mode daemon inconnu : '{other}'"
            )));
        }
    };
    let revision = Rev::new(u64::try_from(row.8).unwrap_or(0));
    let started_at_ms = TimestampMs::new(row.9);

    Ok(unleash_store::DaemonStateRow {
        owner_uid,
        authority_generation,
        daemon_epoch,
        daemon_instance_id,
        boot_identity: row.4,
        stream_id,
        schema_version: row.6,
        mode,
        revision,
        started_at_ms,
    })
}

fn read_watermark_conn(conn: &Connection, stream_id: StreamId) -> Result<EventCursor, StoreError> {
    let max_seq_i64: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(sequence), 0) FROM events WHERE stream_id = ?1",
            [stream_id.to_string()],
            |r| r.get(0),
        )
        .map_err(StoreError::from_rusqlite)?;
    Ok(EventCursor::new(
        stream_id,
        Sequence::new(u64::try_from(max_seq_i64).unwrap_or(0)),
    ))
}

fn project_scope_sql_filter(
    column: &str,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Option<(String, Option<String>)>, StoreError> {
    match (proj_filter, allowed) {
        (Some(project), Some(allowed_set)) if !allowed_set.contains(&project) => Ok(None),
        (Some(project), _) => Ok(Some((format!("{column} = ?1"), Some(project.to_string())))),
        (None, Some(allowed_set)) if allowed_set.is_empty() => Ok(None),
        (None, Some(allowed_set)) => {
            let ids: Vec<String> = allowed_set.iter().map(ToString::to_string).collect();
            Ok(Some((
                format!("{column} IN (SELECT value FROM json_each(?1))"),
                Some(serde_json::to_string(&ids)?),
            )))
        }
        (None, None) => Ok(Some((String::from("?1 IS NULL"), None))),
    }
}

fn read_projects_conn(
    conn: &Connection,
    project_filter: Option<ProjectId>,
    allowed_projects: Option<&std::collections::HashSet<ProjectId>>,
) -> Result<Vec<Value>, StoreError> {
    let Some((predicate, scope)) =
        project_scope_sql_filter("project_id", project_filter, allowed_projects)?
    else {
        return Ok(Vec::new());
    };
    let mut stmt = conn
        .prepare(&format!(
            "SELECT project_id, name, weight, state, revision, created_at_ms
             FROM projects
             WHERE {predicate}
             ORDER BY created_at_ms ASC, project_id ASC"
        ))
        .map_err(StoreError::from_rusqlite)?;
    let rows = stmt
        .query_map([scope], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
            ))
        })
        .map_err(StoreError::from_rusqlite)?;
    let mut out = Vec::new();
    for item in rows {
        let (pid_str, name, weight, state, rev, created_at_ms) =
            item.map_err(StoreError::from_rusqlite)?;
        let _ = pid_str.parse::<ProjectId>()?;
        out.push(json!({
            "project_id": pid_str,
            "name": name,
            "weight": weight,
            "state": state,
            "revision": rev,
            "created_at_ms": created_at_ms,
        }));
    }
    Ok(out)
}

fn read_missions_conn(
    conn: &Connection,
    project_filter: Option<ProjectId>,
    allowed_projects: Option<&std::collections::HashSet<ProjectId>>,
) -> Result<Vec<Value>, StoreError> {
    let Some((predicate, scope)) =
        project_scope_sql_filter("project_id", project_filter, allowed_projects)?
    else {
        return Ok(Vec::new());
    };
    let mut stmt = conn
        .prepare(&format!(
            "SELECT mission_id, goal_id, project_id, owner_kind, completion_policy, state, revision
             FROM missions
             WHERE {predicate}
             ORDER BY project_id ASC, mission_id ASC"
        ))
        .map_err(StoreError::from_rusqlite)?;
    let rows = stmt
        .query_map([scope], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, i64>(6)?,
            ))
        })
        .map_err(StoreError::from_rusqlite)?;
    let mut out = Vec::new();
    for item in rows {
        let (mid_str, goal_id, pid_str, owner_kind, policy, state, rev) =
            item.map_err(StoreError::from_rusqlite)?;
        let _ = pid_str.parse::<ProjectId>()?;
        out.push(json!({
            "mission_id": mid_str,
            "goal_id": goal_id,
            "project_id": pid_str,
            "owner_kind": owner_kind,
            "completion_policy": policy,
            "state": state,
            "revision": rev,
        }));
    }
    Ok(out)
}

// ============================================================================
// Wave 3B-A : Helpers partagés et 19 opérations core_admin (16 queries + 3 cmds)
// ============================================================================

const DEFAULT_PAGE_SIZE: u32 = 50;
const DEFAULT_DIFF_PAGE_SIZE: u32 = 100;
const MAX_PAGE_SIZE: u32 = 200;

/// Valide `page_size` (`1..=200`) et décode un curseur opaque `"offset:<n>"`.
pub(super) fn parse_page_params(
    page_size: Option<u32>,
    opaque_cursor: Option<&str>,
    default_size: u32,
) -> Result<(usize, usize), IpcError> {
    let limit_u32 = page_size.unwrap_or(default_size);
    if limit_u32 == 0 || limit_u32 > MAX_PAGE_SIZE {
        return Err(invalid_projection());
    }
    let offset = match opaque_cursor {
        None => 0,
        Some(raw) => raw
            .strip_prefix("offset:")
            .and_then(|digits| {
                if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                    None
                } else {
                    digits.parse::<usize>().ok()
                }
            })
            .ok_or_else(invalid_projection)?,
    };
    Ok((offset, limit_u32 as usize))
}

/// Coupe une page récupérée avec `LIMIT (limit + 1) OFFSET offset` et produit `next_cursor`.
pub(super) fn finalize_page<T>(
    mut items: Vec<T>,
    offset: usize,
    limit: usize,
) -> (Vec<T>, Option<String>) {
    if items.len() > limit {
        items.truncate(limit);
        let next = offset.saturating_add(limit);
        (items, Some(format!("offset:{next}")))
    } else {
        (items, None)
    }
}

/// Construit un [`IpcError`] `NotFoundOrHidden`.
pub(super) fn not_found_projection(message: &str) -> IpcError {
    IpcError::new(
        ErrorCode::NotFoundOrHidden,
        None,
        message,
        RetryClass::Never,
    )
}

/// Exécute une lecture transactionnelle cohérente et capture le curseur de flux associé.
pub(super) fn read_snapshot_projection<T>(
    store: &UnleashStore,
    read: impl FnOnce(&Connection) -> Result<T, StoreError>,
) -> Result<SnapshotProjection<T>, StoreError> {
    store.read_snapshot(|conn, _ctx| {
        let daemon = read_daemon_row_conn(conn)?;
        let cursor = read_watermark_conn(conn, daemon.stream_id)?;
        let value = read(conn)?;
        Ok(SnapshotProjection { value, cursor })
    })
}

/// Exécute une lecture transactionnelle cohérente pouvant retourner un [`IpcError`] métier.
pub(super) fn read_snapshot_projection_ipc<T>(
    store: &UnleashStore,
    read: impl FnOnce(&Connection) -> Result<Result<T, IpcError>, StoreError>,
) -> Result<Result<SnapshotProjection<T>, IpcError>, StoreError> {
    store.read_snapshot(|conn, _ctx| {
        let daemon = read_daemon_row_conn(conn)?;
        let cursor = read_watermark_conn(conn, daemon.stream_id)?;
        match read(conn)? {
            Ok(value) => Ok(Ok(SnapshotProjection { value, cursor })),
            Err(ipc) => Ok(Err(ipc)),
        }
    })
}

/// Déplie un résultat de snapshot imbriquant un [`IpcError`] métier/périmètre.
pub(super) fn unwrap_snapshot_ipc<T>(
    res: Result<Result<SnapshotProjection<T>, IpcError>, StoreError>,
) -> Result<SnapshotProjection<T>, IpcError> {
    match res {
        Ok(Ok(proj)) => Ok(proj),
        Ok(Err(ipc)) => Err(ipc),
        Err(store_err) => Err(store_error_to_ipc_error(&store_err, None)),
    }
}

/// Construit un [`IpcError`] `InvalidArgument` rattaché à `command_id`.
pub(super) fn invalid_command_arg(command_id: CommandId, message: &str) -> IpcError {
    IpcError::new(ErrorCode::InvalidArgument, None, message, RetryClass::Never)
        .with_command_id(command_id)
}

/// Résultat du précontrôle canonique `E1 + E2` (`authority_generation` puis idempotence filaire).
#[derive(Debug)]
pub(super) enum WireCommandPreflight {
    /// Commande nouvelle : poursuivre avec le digest filaire complet.
    Proceed(Sha256Digest),
    /// Reçu `SQLite` déjà engagé mais sidecar filaire absent (reprise coupure C2) :
    /// déléguer le contrôle de digest au store sans exécuter d'effets préalables.
    ProceedExistingReceipt(Sha256Digest),
    /// Rejeu exact déjà engagé pour la lignée courante : renvoyer le reçu sans muter.
    Replay(CommandReceipt),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireDigestSidecarRecord {
    authority_generation: AuthorityGeneration,
    command_type: String,
    aggregate_id: Uuid,
    wire_digest: Sha256Digest,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct WireLockKey {
    actor_id: String,
    command_id: CommandId,
}

static WIRE_COMMAND_LOCKS: OnceLock<StdMutex<HashMap<WireLockKey, Weak<AsyncMutex<()>>>>> =
    OnceLock::new();

/// Sérialise les tentatives concurrentes portant la même clé d'idempotence `(actor_id, command_id)`.
pub(super) async fn acquire_wire_command_lock(
    actor_id: &unleash_domain::ActorId,
    command_id: CommandId,
) -> OwnedMutexGuard<()> {
    let mutex = {
        let registry = WIRE_COMMAND_LOCKS.get_or_init(|| StdMutex::new(HashMap::new()));
        let mut map = registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.retain(|_, weak| weak.strong_count() > 0);
        let key = WireLockKey {
            actor_id: actor_id.as_str().to_owned(),
            command_id,
        };
        if let Some(existing) = map.get(&key).and_then(Weak::upgrade) {
            existing
        } else {
            let fresh = Arc::new(AsyncMutex::new(()));
            map.insert(key, Arc::downgrade(&fresh));
            fresh
        }
    };
    mutex.lock_owned().await
}

fn wire_sidecar_path(
    data_root: &Path,
    actor_id: &unleash_domain::ActorId,
    command_id: CommandId,
) -> PathBuf {
    let actor_hash = Sha256Digest::from_bytes(actor_id.as_str().as_bytes());
    let actor_prefixed = actor_hash.as_prefixed_str();
    let actor_hex = actor_prefixed
        .strip_prefix("sha256:")
        .unwrap_or(&actor_prefixed);
    data_root
        .join("ipc-wire-digests")
        .join(actor_hex)
        .join(format!("{command_id}.json"))
}

fn read_wire_sidecar(
    data_root: &Path,
    actor_id: &unleash_domain::ActorId,
    command_id: CommandId,
) -> Result<Option<WireDigestSidecarRecord>, StoreError> {
    let path = wire_sidecar_path(data_root, actor_id, command_id);
    unleash_platform::assert_not_under_claude(&path)
        .map_err(|e| StoreError::InvariantViolation(e.to_string()))?;
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {
            return Err(StoreError::StorageCorrupt(format!(
                "sidecar digest filaire invalide : {}",
                path.display()
            )));
        }
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(StoreError::Io(err)),
    }
    let bytes = std::fs::read(&path).map_err(StoreError::Io)?;
    let record = serde_json::from_slice::<WireDigestSidecarRecord>(&bytes).map_err(|e| {
        StoreError::StorageCorrupt(format!("sidecar digest filaire corrompu : {e}"))
    })?;
    Ok(Some(record))
}

/// Persiste atomiquement (`0600` sous `0700`) le digest filaire complet d'une commande engagée.
pub(super) fn write_wire_sidecar(
    data_root: &Path,
    actor_id: &unleash_domain::ActorId,
    cmd: &CommandEnvelope,
    wire_digest: Sha256Digest,
) -> Result<(), StoreError> {
    let path = wire_sidecar_path(data_root, actor_id, cmd.command_id);
    unleash_platform::assert_not_under_claude(&path)
        .map_err(|e| StoreError::InvariantViolation(e.to_string()))?;
    let root_dir = data_root.join("ipc-wire-digests");
    if let Some(actor_dir) = path.parent() {
        std::fs::create_dir_all(actor_dir).map_err(StoreError::Io)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&root_dir, std::fs::Permissions::from_mode(0o700))
                .map_err(StoreError::Io)?;
            std::fs::set_permissions(actor_dir, std::fs::Permissions::from_mode(0o700))
                .map_err(StoreError::Io)?;
        }
    }
    let record = WireDigestSidecarRecord {
        authority_generation: cmd.authority_generation,
        command_type: cmd.command_type.clone(),
        aggregate_id: cmd.aggregate_id,
        wire_digest,
    };
    let bytes = serde_json::to_vec(&record)?;
    unleash_platform::write_private_file_atomic(&path, &bytes)
        .map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))?;
    Ok(())
}

type ReceiptPreflightRow = (
    String,
    String,
    String,
    String,
    String,
    String,
    Option<String>,
);

fn command_allowed_in_read_only_recovery(command_type: &str) -> bool {
    matches!(
        command_type,
        "ValidateBackup"
            | "RestoreBackup"
            | "TransitionDaemonMode"
            | "ReconcileAction"
            | "ResolveActionOutcome"
            | "ResolveActionApproval"
            | "AcknowledgeAlert"
            | "RevokeSecretReference"
            | "SuspendSubject"
            | "RevokeSubject"
            | "PurgeHistory"
            | "StopDaemon"
    )
}

fn ensure_writable_mode_for_command(
    daemon: &unleash_store::DaemonStateRow,
    command_type: &str,
) -> Result<(), StoreError> {
    if daemon.mode == DaemonMode::ReadOnlyRecovery
        && !command_allowed_in_read_only_recovery(command_type)
    {
        return Err(StoreError::RecoveryInProgress(format!(
            "commande '{command_type}' refusée en mode read_only_recovery"
        )));
    }
    Ok(())
}

/// Vérifie **`authority_generation` en premier (`E1`)**, puis l'idempotence filaire complète (`E2`)
/// et la barrière `read_only_recovery` dans un snapshot cohérent AVANT tout contrôle d'entité,
/// scope, révision ou sous-processus (`git`).
pub(super) fn preflight_wire_command_conn(
    conn: &Connection,
    data_root: &Path,
    actor_id: &unleash_domain::ActorId,
    cmd: &CommandEnvelope,
    wire_digest: Sha256Digest,
    check_sidecar: bool,
) -> Result<WireCommandPreflight, StoreError> {
    let daemon = read_daemon_row_conn(conn)?;
    if cmd.authority_generation != daemon.authority_generation {
        return Err(StoreError::StaleAuthorityGeneration {
            expected: daemon.authority_generation,
            actual: cmd.authority_generation,
            command_id: Some(cmd.command_id),
        });
    }

    let row: Option<ReceiptPreflightRow> = conn
        .query_row(
            "SELECT receipt_id, authority_generation, command_type, command_digest, aggregate_id,
                    response_state, response_json
             FROM command_receipts
             WHERE actor_id = ?1 AND command_id = ?2",
            rusqlite::params![actor_id.as_str(), cmd.command_id.to_string()],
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
        receipt_id_str,
        stored_auth,
        stored_cmd_type,
        stored_digest,
        _stored_agg_id,
        response_state,
        response_json,
    )) = row
    else {
        ensure_writable_mode_for_command(&daemon, &cmd.command_type)?;
        return Ok(WireCommandPreflight::Proceed(wire_digest));
    };

    if stored_auth != daemon.authority_generation.to_string() || stored_cmd_type != cmd.command_type
    {
        return Err(StoreError::IdempotencyConflict {
            command_id: cmd.command_id,
        });
    }

    if check_sidecar {
        if let Some(sidecar) = read_wire_sidecar(data_root, actor_id, cmd.command_id)? {
            if sidecar.authority_generation != daemon.authority_generation
                || sidecar.command_type != cmd.command_type
                || sidecar.aggregate_id != cmd.aggregate_id
                || sidecar.wire_digest != wire_digest
            {
                return Err(StoreError::IdempotencyConflict {
                    command_id: cmd.command_id,
                });
            }
        } else {
            // Reprise après coupure C2 avant écriture sidecar : ne jamais rejouer
            // aveuglément sans vérification de digest ni laisser muter en read_only_recovery.
            ensure_writable_mode_for_command(&daemon, &cmd.command_type)?;
            return Ok(WireCommandPreflight::ProceedExistingReceipt(wire_digest));
        }
    } else if stored_digest != wire_digest.as_prefixed_str() {
        return Err(StoreError::IdempotencyConflict {
            command_id: cmd.command_id,
        });
    }

    if response_state == "tombstone" {
        return Err(StoreError::IdempotencyWindowExpired {
            command_id: cmd.command_id,
            receipt_id: receipt_id_str.parse()?,
        });
    }
    let raw = response_json.ok_or_else(|| {
        StoreError::StorageCorrupt("reçu command_receipts full sans response_json".to_owned())
    })?;
    let receipt: CommandReceipt = serde_json::from_str(&raw).map_err(|e| {
        StoreError::StorageCorrupt(format!("response_json command_receipts corrompu : {e}"))
    })?;
    Ok(WireCommandPreflight::Replay(receipt))
}

/// Exécute le précontrôle bloquant `E1 + E2` sur le store.
pub(super) async fn preflight_wire_command_blocking(
    store: &Arc<UnleashStore>,
    actor_id: &unleash_domain::ActorId,
    cmd: &CommandEnvelope,
    check_sidecar: bool,
) -> Result<WireCommandPreflight, IpcError> {
    let cid = cmd.command_id;
    let wire_digest = compute_command_digest_v2(cmd).map_err(|_| {
        internal_ipc_error(
            &format!("Digest filaire impossible pour '{}'", cmd.command_type),
            Some(cid),
        )
    })?;
    let store_ref = Arc::clone(store);
    let data_root = store.config().data_root.clone();
    let actor = actor_id.clone();
    let cmd_cloned = cmd.clone();
    tokio::task::spawn_blocking(move || {
        store_ref.read_snapshot(move |conn, _ctx| {
            preflight_wire_command_conn(
                conn,
                &data_root,
                &actor,
                &cmd_cloned,
                wire_digest,
                check_sidecar,
            )
        })
    })
    .await
    .map_err(|_| {
        internal_ipc_error(
            &format!("Précontrôle '{}' interrompu", cmd.command_type),
            Some(cid),
        )
    })?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
}

/// Enregistre de façon bloquante le sidecar de digest filaire complet après commit.
///
/// Après commit `SQLite` durable, un échec FS du sidecar ne doit ni annuler le reçu
/// ni empêcher la publication des événements : l'anomalie est journalisée (`tracing::warn!`)
/// et `preflight_wire_command_conn` bascule sur le contrôle de digest `SQLite` du store.
pub(super) async fn record_wire_sidecar_blocking(
    store: &Arc<UnleashStore>,
    actor_id: &unleash_domain::ActorId,
    cmd: &CommandEnvelope,
    wire_digest: Sha256Digest,
) {
    let cid = cmd.command_id;
    let cmd_type = cmd.command_type.clone();
    let data_root = store.config().data_root.clone();
    let actor = actor_id.clone();
    let cmd_cloned = cmd.clone();
    match tokio::task::spawn_blocking(move || {
        write_wire_sidecar(&data_root, &actor, &cmd_cloned, wire_digest)
    })
    .await
    {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            tracing::warn!(
                command_id = %cid,
                command_type = %cmd_type,
                error = %err,
                "Échec d'écriture du sidecar filaire après commit SQLite ; bascule store préservée"
            );
        }
        Err(join_err) => {
            tracing::warn!(
                command_id = %cid,
                command_type = %cmd_type,
                error = %join_err,
                "Tâche d'écriture du sidecar filaire interrompue après commit SQLite"
            );
        }
    }
}

/// Vérifie qu'une entité rattachée à `entity_project` est visible par la session et `query.project_id`.
///
/// Règle non-oracle (`E3`) : lorsque la cible identifiée par UUID appartient à un projet exclu
/// de `allowed` (ou du filtre `query.project_id`), retourne `NotFoundOrHidden` afin de ne jamais
/// divulguer l'existence d'une entité hors périmètre.
pub(super) fn enforce_query_entity_project(
    query_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    entity_project: Option<ProjectId>,
    missing_in_project_msg: &str,
) -> Result<(), IpcError> {
    if let Some(allowed_set) = allowed
        && !entity_project.is_some_and(|pid| allowed_set.contains(&pid))
    {
        return Err(not_found_projection(missing_in_project_msg));
    }
    if let Some(filter) = query_project
        && entity_project != Some(filter)
    {
        return Err(not_found_projection(missing_in_project_msg));
    }
    Ok(())
}

/// Lit le mode d'isolation effectif dans un snapshot `conn` sans ouvrir une seconde transaction.
pub(super) fn read_effective_isolation_mode_conn(
    conn: &Connection,
    project_id: Option<ProjectId>,
) -> Result<PolicyIsolationMode, StoreError> {
    let global_s: Option<String> = conn
        .query_row(
            "SELECT isolation_mode FROM security_policies
             WHERE scope_kind = 'global' AND scope_id = 'global'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let proj_s: Option<String> = if let Some(pid) = project_id {
        conn.query_row(
            "SELECT isolation_mode FROM security_policies
             WHERE scope_kind = 'project' AND scope_id = ?1",
            [pid.to_string()],
            |r| r.get(0),
        )
        .optional()?
    } else {
        None
    };
    let parse_mode = |raw: Option<String>| -> Result<Option<PolicyIsolationMode>, StoreError> {
        match raw.as_deref() {
            None => Ok(None),
            Some("standard") => Ok(Some(PolicyIsolationMode::Standard)),
            Some("strict") => Ok(Some(PolicyIsolationMode::Strict)),
            Some(other) => Err(StoreError::StorageCorrupt(format!(
                "isolation_mode SQL invalide : '{other}'"
            ))),
        }
    };
    match (parse_mode(global_s)?, parse_mode(proj_s)?) {
        (Some(PolicyIsolationMode::Strict), _) | (_, Some(PolicyIsolationMode::Strict)) => {
            Ok(PolicyIsolationMode::Strict)
        }
        _ => Ok(PolicyIsolationMode::Standard),
    }
}

/// Vérifie la visibilité d'une ligne de collection filtrée par `query_project` et `allowed`.
fn project_row_visible(
    row_project: Option<ProjectId>,
    query_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> bool {
    if let Some(allowed_set) = allowed
        && !row_project.is_some_and(|pid| allowed_set.contains(&pid))
    {
        return false;
    }
    if let Some(filter) = query_project
        && row_project != Some(filter)
    {
        return false;
    }
    true
}

/// Parse un [`ProjectId`] optionnel depuis une colonne texte `SQLite`.
pub(super) fn parse_opt_project_id(raw: Option<&str>) -> Result<Option<ProjectId>, StoreError> {
    raw.map(str::parse::<ProjectId>)
        .transpose()
        .map_err(|e| StoreError::InvariantViolation(format!("project_id SQL invalide : {e}")))
}

fn deterministic_aggregate_uuid(raw: &str) -> Uuid {
    unleash_store::events::deterministic_aggregate_uuid(raw)
}

fn timestamp_ms_to_utc(ms: i64) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms)
        .unwrap_or(chrono::DateTime::UNIX_EPOCH)
}

fn row_to_event_envelope(row: &rusqlite::Row<'_>) -> Result<EventEnvelope, StoreError> {
    let event_id_s: String = row.get(0)?;
    let stream_s: String = row.get(1)?;
    let seq_i64: i64 = row.get(2)?;
    let event_type: String = row.get(3)?;
    let schema_version: u32 = row.get(4)?;
    let occ_ms: i64 = row.get(5)?;
    let rec_ms: i64 = row.get(6)?;
    let proj_opt: Option<String> = row.get(7)?;
    let agg_id_s: String = row.get(8)?;
    let agg_rev_i64: i64 = row.get(9)?;
    let actor_ref: String = row.get(10)?;
    let corr_s: String = row.get(11)?;
    let caus_kind_s: String = row.get(12)?;
    let caus_id: String = row.get(13)?;
    let cmd_id_opt: Option<String> = row.get(14)?;
    let payload_hash_s: String = row.get(15)?;
    let payload_json_s: String = row.get(16)?;
    let sens_s: String = row.get(17)?;

    let caus_kind = match caus_kind_s.as_str() {
        "command" => EventCausationKind::Command,
        "event" => EventCausationKind::Event,
        "action" => EventCausationKind::Action,
        "timer" => EventCausationKind::Timer,
        _ => EventCausationKind::External,
    };
    let sensitivity = match sens_s.as_str() {
        "public" => Sensitivity::Public,
        "project" => Sensitivity::Project,
        "confidential" => Sensitivity::Confidential,
        "restricted" => Sensitivity::Restricted,
        other => {
            return Err(StoreError::InvariantViolation(format!(
                "sensibilité événement inconnue : '{other}'"
            )));
        }
    };
    let payload = match serde_json::from_str::<Map<String, Value>>(&payload_json_s) {
        Ok(map) => map,
        Err(err) => {
            return Err(StoreError::StorageCorrupt(format!(
                "payload_json événement {event_id_s} corrompu : {err}"
            )));
        }
    };

    Ok(EventEnvelope {
        event_id: event_id_s
            .parse()
            .map_err(|_| StoreError::InvariantViolation("event_id UUID invalide".to_owned()))?,
        stream_id: stream_s.parse()?,
        sequence: Sequence::new(u64::try_from(seq_i64).unwrap_or(0)),
        event_type,
        schema_version,
        occurred_at: timestamp_ms_to_utc(occ_ms),
        recorded_at: timestamp_ms_to_utc(rec_ms),
        project_id: parse_opt_project_id(proj_opt.as_deref())?,
        aggregate_id: deterministic_aggregate_uuid(&agg_id_s),
        aggregate_revision: Revision::new(u64::try_from(agg_rev_i64).unwrap_or(1).max(1)),
        actor_ref,
        correlation_id: deterministic_aggregate_uuid(&corr_s),
        causation: EventCausation {
            kind: caus_kind,
            id: caus_id,
        },
        command_id: cmd_id_opt.as_deref().map(str::parse).transpose()?,
        payload_hash: payload_hash_s.parse()?,
        payload,
        sensitivity,
    })
}

fn session_capability_names(session: &AuthenticatedSession) -> Vec<String> {
    let mut labels = Vec::with_capacity(session.capabilities.len());
    for cap in &session.capabilities {
        let name = match cap {
            Capability::Administer => "administer",
            Capability::QueryDaemonDiagnostic => "query_daemon_diagnostic",
            Capability::QueryState => "query_state",
            Capability::ManageProjects => "manage_projects",
            Capability::ManageMissions => "manage_missions",
            Capability::StopDaemon => "stop_daemon",
            Capability::WorkerReport => "worker_report",
        };
        labels.push(String::from(name));
    }
    labels.sort();
    labels
}

fn to_dto_isolation_mode(mode: unleash_store::PolicyIsolationMode) -> IsolationMode {
    match mode {
        unleash_store::PolicyIsolationMode::Strict => IsolationMode::Strict,
        unleash_store::PolicyIsolationMode::Standard => IsolationMode::Standard,
    }
}

// ---------------------------------------------------------------------------
// 1. GetClientCapabilities
// ---------------------------------------------------------------------------

async fn query_client_capabilities(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: GetClientCapabilitiesQuery = decode_query_payload(query)?;
    let target_project = resolve_capabilities_scope(
        input.scope_kind,
        input.scope_id.as_deref(),
        query.project_id,
        session.allowed_projects.as_ref(),
    )?;

    let store = Arc::clone(&state.store);
    let (isolation_mode, schema_ver, cursor) = tokio::task::spawn_blocking(move || {
        let proj = read_snapshot_projection(&store, |conn| {
            let daemon = read_daemon_row_conn(conn)?;
            let iso = read_effective_isolation_mode_conn(conn, target_project)?;
            Ok((iso, daemon.schema_version))
        })?;
        Ok::<_, StoreError>((proj.value.0, proj.value.1, proj.cursor))
    })
    .await
    .map_err(|_| internal_ipc_error("Tâche GetClientCapabilities interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    let mut schema_versions = BTreeMap::new();
    schema_versions.insert(String::from("ipc"), String::from("unleash.ipc.v2"));
    schema_versions.insert(String::from("events"), String::from("1"));
    schema_versions.insert(String::from("sqlite"), format!("v{schema_ver}"));
    schema_versions.insert(String::from("workflow_dsl"), String::from("v1.2"));

    let response = GetClientCapabilitiesResponse {
        protocol_version: String::from("unleash.ipc.v2"),
        catalog_revision: String::from("R7"),
        supported_operations: OperationName::all_operations().to_vec(),
        schema_versions,
        domains: vec![
            String::from("core_admin"),
            String::from("missions_conv"),
            String::from("workflows_auto"),
            String::from("skills_reports"),
            String::from("connectors"),
            String::from("security_recovery"),
        ],
        run_source_variants: vec![
            String::from("workflow_version"),
            String::from("automation_version"),
        ],
        workflow_profiles: vec![
            String::from("v1"),
            String::from("v1.1"),
            String::from("v1.2"),
        ],
        automation_modes: vec![String::from("replay"), String::from("supervised")],
        max_frame_bytes: u32::try_from(MAX_FRAME_BYTES).unwrap_or(u32::MAX),
        max_page_size: MAX_PAGE_SIZE,
        effective_isolation_mode: to_dto_isolation_mode(isolation_mode),
        granted_capabilities: session_capability_names(session),
    };
    query_projection_response(
        query.request_id,
        unleash_store::SnapshotProjection {
            value: response,
            cursor,
        },
    )
}

fn resolve_capabilities_scope(
    scope_kind: Option<ScopeKind>,
    scope_id: Option<&str>,
    query_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Option<ProjectId>, IpcError> {
    match scope_kind {
        None => {
            if scope_id.is_some() {
                return Err(invalid_projection());
            }
            if allowed.is_some() && query_project.is_none() {
                // Une session restreinte sans project_id explicite n'accède pas à la politique globale
                // mais peut tout de même inspecter son jeu de capacités pour un projet autorisé si unique.
                if let Some(pid) =
                    allowed.and_then(|s| (s.len() == 1).then(|| s.iter().next().copied()).flatten())
                {
                    return Ok(Some(pid));
                }
                return Err(access_denied_projection());
            }
            Ok(query_project)
        }
        Some(ScopeKind::Global) => {
            if scope_id.is_some_and(|s| s != "global") || query_project.is_some() {
                return Err(invalid_projection());
            }
            if allowed.is_some() {
                return Err(access_denied_projection());
            }
            Ok(None)
        }
        Some(ScopeKind::User) => {
            if scope_id.is_some_and(|s| s != "default") || query_project.is_some() {
                return Err(invalid_projection());
            }
            if allowed.is_some() {
                return Err(access_denied_projection());
            }
            Ok(None)
        }
        Some(ScopeKind::Project) => {
            let parsed = match scope_id {
                Some(raw) => Some(raw.parse::<ProjectId>().map_err(|_| invalid_projection())?),
                None => query_project,
            };
            let Some(pid) = parsed else {
                return Err(invalid_projection());
            };
            if query_project.is_some_and(|q| q != pid) {
                return Err(invalid_projection());
            }
            if let Some(allowed_set) = allowed
                && !allowed_set.contains(&pid)
            {
                return Err(access_denied_projection());
            }
            Ok(Some(pid))
        }
        Some(_) => Err(invalid_projection()),
    }
}

// ---------------------------------------------------------------------------
// 2. GetOverview
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct OverviewPageRequest<'a> {
    scope_hash: &'a str,
    expected_auth_gen: Option<AuthorityGeneration>,
    offset: usize,
    limit: usize,
}

fn overview_scope_hash(
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> String {
    let allowed_canonical = match allowed {
        None => String::from("*"),
        Some(set) => {
            let mut sorted: Vec<String> = set.iter().map(ToString::to_string).collect();
            sorted.sort();
            sorted.join(",")
        }
    };
    let proj_canonical = proj_filter.map_or_else(|| String::from("all"), |p| p.to_string());
    let canonical = format!("ov1:proj={proj_canonical}|allowed={allowed_canonical}");
    Sha256Digest::from_bytes(canonical.as_bytes()).hex()
}

fn parse_overview_cursor(
    page_size: Option<u32>,
    opaque_cursor: Option<&str>,
    scope_hash: &str,
) -> Result<(usize, usize, Option<AuthorityGeneration>), IpcError> {
    let limit_u32 = page_size.unwrap_or(DEFAULT_PAGE_SIZE);
    if limit_u32 == 0 || limit_u32 > MAX_PAGE_SIZE {
        return Err(invalid_projection());
    }
    let Some(raw) = opaque_cursor else {
        return Ok((0, limit_u32 as usize, None));
    };
    let Some(rest) = raw.strip_prefix("ov1:") else {
        return Err(invalid_projection());
    };
    let mut parts = rest.split(':');
    let (Some(cursor_scope), Some(cursor_gen), Some(cursor_offset), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(invalid_projection());
    };
    if cursor_scope != scope_hash {
        return Err(invalid_projection());
    }
    let expected_gen = cursor_gen
        .parse::<AuthorityGeneration>()
        .map_err(|_| invalid_projection())?;
    if cursor_offset.is_empty() || !cursor_offset.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid_projection());
    }
    let offset = cursor_offset
        .parse::<usize>()
        .map_err(|_| invalid_projection())?;
    Ok((offset, limit_u32 as usize, Some(expected_gen)))
}

fn finalize_overview_page(
    mut items: Vec<GuidedSetupDraftOverviewItem>,
    offset: usize,
    limit: usize,
    scope_hash: &str,
    authority_generation: AuthorityGeneration,
) -> (Vec<GuidedSetupDraftOverviewItem>, Option<String>) {
    if items.len() > limit {
        items.truncate(limit);
        let next = offset.saturating_add(limit);
        (
            items,
            Some(format!("ov1:{scope_hash}:{authority_generation}:{next}")),
        )
    } else {
        (items, None)
    }
}

async fn query_overview(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: GetOverviewQuery = decode_query_payload(query)?;
    let proj_filter = query.project_id;
    let allowed = session.allowed_projects.clone();
    let scope_hash = overview_scope_hash(proj_filter, allowed.as_ref());
    let (offset, limit, expected_auth_gen) =
        parse_overview_cursor(input.page_size, input.opaque_cursor.as_deref(), &scope_hash)?;
    let store = Arc::clone(&state.store);

    let policy_proj = proj_filter.or_else(|| {
        allowed
            .as_ref()
            .and_then(|s| (s.len() == 1).then(|| s.iter().next().copied()).flatten())
    });

    let snapshot = tokio::task::spawn_blocking(move || {
        read_snapshot_projection(&store, move |conn| {
            let effective_isolation = read_effective_isolation_mode_conn(conn, policy_proj)?;
            read_overview_projection_conn(
                conn,
                proj_filter,
                allowed.as_ref(),
                effective_isolation,
                OverviewPageRequest {
                    scope_hash: &scope_hash,
                    expected_auth_gen,
                    offset,
                    limit,
                },
            )
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Tâche GetOverview interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    let projection = SnapshotProjection {
        value: snapshot.value?,
        cursor: snapshot.cursor,
    };
    query_projection_response(query.request_id, projection)
}

fn read_overview_projection_conn(
    conn: &Connection,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    effective_isolation: PolicyIsolationMode,
    page: OverviewPageRequest<'_>,
) -> Result<Result<GetOverviewResponse, IpcError>, StoreError> {
    let daemon = read_daemon_row_conn(conn)?;
    if page
        .expected_auth_gen
        .is_some_and(|expected_gen| expected_gen != daemon.authority_generation)
    {
        return Ok(Err(invalid_projection()));
    }

    let projects_count = count_scoped_projects(conn, proj_filter, allowed)?;
    let active_goals_count = count_scoped_goals(conn, proj_filter, allowed)?;
    let active_missions_count = count_scoped_missions(conn, proj_filter, allowed)?;
    let active_runs_count = count_scoped_runs(conn, proj_filter, allowed)?;
    let (active_slots, configured_limit, hard_max_limit) = read_pool_capacity_overview(conn)?;
    let tasks = read_overview_tasks_conn(conn, proj_filter, allowed)?;
    let alerts = read_overview_alerts_conn(conn, proj_filter, allowed)?;
    let (guided_setup_drafts, next_cursor) = read_overview_drafts_conn(
        conn,
        proj_filter,
        allowed,
        &page,
        daemon.authority_generation,
    )?;

    Ok(Ok(GetOverviewResponse {
        mode: daemon.mode,
        effective_isolation_mode: to_dto_isolation_mode(effective_isolation),
        projects_count,
        active_goals_count,
        active_missions_count,
        active_runs_count,
        active_slots,
        configured_limit,
        hard_max_limit,
        tasks,
        alerts,
        guided_setup_drafts,
        next_cursor,
    }))
}

fn count_scoped_query(
    conn: &Connection,
    sql_prefix: &str,
    has_where: bool,
    column: &str,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<u64, StoreError> {
    let Some((predicate, scope)) = project_scope_sql_filter(column, proj_filter, allowed)? else {
        return Ok(0);
    };
    let joiner = if has_where { "AND" } else { "WHERE" };
    let count: i64 = conn.query_row(
        &format!("{sql_prefix} {joiner} ({predicate})"),
        [scope],
        |r| r.get(0),
    )?;
    Ok(u64::try_from(count).unwrap_or(0))
}

fn count_scoped_projects(
    conn: &Connection,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<u64, StoreError> {
    count_scoped_query(
        conn,
        "SELECT COUNT(*) FROM projects",
        false,
        "project_id",
        proj_filter,
        allowed,
    )
}

fn count_scoped_goals(
    conn: &Connection,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<u64, StoreError> {
    count_scoped_query(
        conn,
        "SELECT COUNT(*) FROM goals WHERE state = 'active'",
        true,
        "project_id",
        proj_filter,
        allowed,
    )
}

fn count_scoped_missions(
    conn: &Connection,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<u64, StoreError> {
    count_scoped_query(
        conn,
        "SELECT COUNT(*) FROM missions WHERE state = 'active'",
        true,
        "project_id",
        proj_filter,
        allowed,
    )
}

fn count_scoped_runs(
    conn: &Connection,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<u64, StoreError> {
    count_scoped_query(
        conn,
        "SELECT COUNT(*) FROM workflow_runs r JOIN missions m ON m.mission_id = r.mission_id WHERE r.state IN ('prepared', 'running', 'paused', 'blocked', 'cancelling')",
        true,
        "m.project_id",
        proj_filter,
        allowed,
    )
}

fn read_pool_capacity_overview(conn: &Connection) -> Result<(u32, u32, u32), StoreError> {
    let row: Option<(String, i64, i64)> = conn
        .query_row(
            "SELECT pool_id, effective_limit, hard_limit
             FROM capacity_pools
             WHERE pool_kind = 'execution'
             LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((pool_id, effective, hard)) = row else {
        return Ok((0, 5, 50));
    };
    let held: i64 = conn.query_row(
        "SELECT COALESCE(SUM(amount), 0)
         FROM capacity_reservations
         WHERE pool_id = ?1 AND state IN ('held', 'reconciling')",
        [pool_id],
        |r| r.get(0),
    )?;
    Ok((
        u32::try_from(held).unwrap_or(0),
        u32::try_from(effective).unwrap_or(5),
        u32::try_from(hard).unwrap_or(50),
    ))
}

fn read_overview_tasks_conn(
    conn: &Connection,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Vec<OverviewTaskSummary>, StoreError> {
    let Some((predicate, scope)) = project_scope_sql_filter("m.project_id", proj_filter, allowed)?
    else {
        return Ok(Vec::new());
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT t.task_id, t.contract_version_id, t.scope_id, t.state, t.mission_id
         FROM tasks t
         JOIN missions m ON m.mission_id = t.mission_id
         WHERE {predicate}
         ORDER BY t.rowid DESC
         LIMIT 50"
    ))?;
    let rows = stmt.query_map([scope], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
        ))
    })?;
    let mut out = Vec::new();
    for item in rows {
        let (task_id, contract, scope_id, state, mission_id) = item?;
        out.push(OverviewTaskSummary {
            task_id,
            title: format!("{contract} ({scope_id})"),
            state,
            mission_id: Some(mission_id),
        });
    }
    Ok(out)
}

fn read_overview_alerts_conn(
    conn: &Connection,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Vec<OverviewAlertSummary>, StoreError> {
    let Some((predicate, scope)) = project_scope_sql_filter("project_id", proj_filter, allowed)?
    else {
        return Ok(Vec::new());
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT alert_id, severity, title, summary, blocking
         FROM alerts
         WHERE state = 'active' AND ({predicate})
         ORDER BY blocking DESC, created_at_ms DESC, alert_id ASC
         LIMIT 50"
    ))?;
    let rows = stmt.query_map([scope], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, i64>(4)?,
        ))
    })?;
    let mut out = Vec::new();
    for item in rows {
        let (alert_id, severity, title, message, blocking_i64) = item?;
        out.push(OverviewAlertSummary {
            alert_id,
            severity,
            title,
            message,
            blocking: blocking_i64 != 0,
        });
    }
    Ok(out)
}

fn read_overview_drafts_conn(
    conn: &Connection,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    page_req: &OverviewPageRequest<'_>,
    authority_generation: AuthorityGeneration,
) -> Result<(Vec<GuidedSetupDraftOverviewItem>, Option<String>), StoreError> {
    let Some((predicate, scope)) = project_scope_sql_filter("project_id", proj_filter, allowed)?
    else {
        return Ok((Vec::new(), None));
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT draft_id, name, project_id, template_version_id, state, revision, saved_at_ms
         FROM guided_setup_drafts
         WHERE {predicate}
         ORDER BY saved_at_ms DESC, draft_id ASC
         LIMIT ?2 OFFSET ?3"
    ))?;
    let limit_with_cursor = i64::try_from(page_req.limit.saturating_add(1)).unwrap_or(i64::MAX);
    let offset_param = i64::try_from(page_req.offset).unwrap_or(i64::MAX);
    let rows = stmt.query_map(
        rusqlite::params![scope, limit_with_cursor, offset_param],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, i64>(6)?,
            ))
        },
    )?;
    let mut page = Vec::new();
    for row in rows {
        let (draft_id, name, proj_opt, template_version_id, state, rev_i64, saved_at_ms) = row?;
        let project_id = parse_opt_project_id(proj_opt.as_deref())?;
        if !project_row_visible(project_id, proj_filter, allowed) {
            return Err(StoreError::InvariantViolation(
                "brouillon guidé hors périmètre de la page".to_owned(),
            ));
        }
        page.push(GuidedSetupDraftOverviewItem {
            draft_id,
            name,
            project_id,
            template_version_id,
            state,
            revision: u64::try_from(rev_i64).unwrap_or(0),
            saved_at_ms,
        });
    }
    Ok(finalize_overview_page(
        page,
        page_req.offset,
        page_req.limit,
        page_req.scope_hash,
        authority_generation,
    ))
}

// ---------------------------------------------------------------------------
// 3. GetActivitySnapshot
// ---------------------------------------------------------------------------

async fn query_activity_snapshot(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: GetActivitySnapshotQuery = decode_query_payload(query)?;
    let limit = input.limit.unwrap_or(DEFAULT_PAGE_SIZE);
    if limit == 0 || limit > MAX_PAGE_SIZE {
        return Err(invalid_projection());
    }
    let store = Arc::clone(&state.store);
    let proj_filter = query.project_id;
    let allowed = session.allowed_projects.clone();

    let snapshot = tokio::task::spawn_blocking(move || {
        read_snapshot_projection_ipc(&store, move |conn| {
            read_activity_snapshot_conn(conn, &input, proj_filter, allowed.as_ref(), limit as usize)
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Tâche GetActivitySnapshot interrompue", None))?;

    query_projection_response(query.request_id, unwrap_snapshot_ipc(snapshot)?)
}

fn validate_activity_scope_conn(
    conn: &Connection,
    input: &GetActivitySnapshotQuery,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Result<(), IpcError>, StoreError> {
    if let Some(rid) = input.run_id {
        let run_meta: Option<(String, String)> = conn
            .query_row(
                "SELECT m.project_id, r.mission_id
                 FROM workflow_runs r
                 JOIN missions m ON m.mission_id = r.mission_id
                 WHERE r.run_id = ?1",
                [rid.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((p_s, run_mission_s)) = run_meta {
            let pid = parse_opt_project_id(Some(&p_s))?;
            if project_row_visible(pid, proj_filter, allowed)
                && let Some(expected_mid) = input.mission_id
                && expected_mid.to_string() != run_mission_s
            {
                return Ok(Err(not_found_projection(
                    "Run absent de la mission demandée",
                )));
            }
        }
    }
    Ok(Ok(()))
}

fn count_active_runs_and_terminals_conn(
    conn: &Connection,
    mission_str: Option<&str>,
    run_str: Option<&str>,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(u64, u64), StoreError> {
    let mut active_runs = 0_u64;
    let mut run_stmt = conn.prepare(
        "SELECT m.project_id, r.mission_id, r.run_id
         FROM workflow_runs r
         JOIN missions m ON m.mission_id = r.mission_id
         WHERE r.state IN ('prepared', 'running', 'paused', 'blocked', 'cancelling')",
    )?;
    let run_rows = run_stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    for item in run_rows {
        let (p_s, m_s, r_s) = item?;
        let pid = p_s.parse::<ProjectId>()?;
        if !project_row_visible(Some(pid), proj_filter, allowed) {
            continue;
        }
        if mission_str.is_some_and(|m| m != m_s) || run_str.is_some_and(|r| r != r_s) {
            continue;
        }
        active_runs = active_runs.saturating_add(1);
    }

    let mut active_terminals = 0_u64;
    let mut term_stmt = conn.prepare(
        "SELECT m.project_id, t.mission_id
         FROM terminal_sessions t
         JOIN missions m ON m.mission_id = t.mission_id
         WHERE t.state IN ('preparing', 'ready', 'busy', 'detached', 'stopping')
           AND (?1 IS NULL OR t.mission_id = (
               SELECT r.mission_id FROM workflow_runs r WHERE r.run_id = ?1
           ))",
    )?;
    let term_rows = term_stmt.query_map([run_str], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    for item in term_rows {
        let (p_s, m_s) = item?;
        let pid = p_s.parse::<ProjectId>()?;
        if !project_row_visible(Some(pid), proj_filter, allowed) {
            continue;
        }
        if mission_str.is_some_and(|m| m != m_s) {
            continue;
        }
        active_terminals = active_terminals.saturating_add(1);
    }
    Ok((active_runs, active_terminals))
}

fn count_unknown_outcome_actions_conn(
    conn: &Connection,
    mission_str: Option<&str>,
    run_str: Option<&str>,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<u64, StoreError> {
    let mut unknown = 0_u64;
    let mut stmt = conn.prepare(
        "SELECT COALESCE(a.project_id, m.project_id), a.run_id, r.mission_id
         FROM actions a
         LEFT JOIN workflow_runs r ON r.run_id = a.run_id
         LEFT JOIN missions m ON m.mission_id = r.mission_id
         WHERE a.state = 'outcome_unknown'
           AND COALESCE(a.disposition, '') != 'external_effect_confirmed_by_evidence'",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, Option<String>>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, Option<String>>(2)?,
        ))
    })?;
    for item in rows {
        let (p_opt, r_opt, m_opt) = item?;
        let pid = parse_opt_project_id(p_opt.as_deref())?;
        if !project_row_visible(pid, proj_filter, allowed) {
            continue;
        }
        if run_str.is_some_and(|expected| r_opt.as_deref() != Some(expected)) {
            continue;
        }
        if mission_str.is_some_and(|expected| m_opt.as_deref() != Some(expected)) {
            continue;
        }
        unknown = unknown.saturating_add(1);
    }
    Ok(unknown)
}

fn read_recent_activity_events_conn(
    conn: &Connection,
    stream_id: StreamId,
    mission_str: Option<&str>,
    run_str: Option<&str>,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    limit: usize,
) -> Result<Vec<EventEnvelope>, StoreError> {
    let mut recent_events = Vec::new();
    let mut mission_runs = HashSet::new();
    if let Some(mid) = mission_str {
        let mut query = conn.prepare("SELECT run_id FROM workflow_runs WHERE mission_id=?1")?;
        let rows = query.query_map([mid], |row| row.get::<_, String>(0))?;
        for rid in rows {
            let _ = mission_runs.insert(rid?);
        }
    }
    let mut stmt = conn.prepare(
        "SELECT event_id, stream_id, sequence, event_type, schema_version, occurred_at_ms,
                recorded_at_ms, project_id, aggregate_id, aggregate_revision, actor_ref,
                correlation_id, causation_kind, causation_id, command_id, payload_hash,
                payload_json, sensitivity
         FROM events
         WHERE stream_id = ?1
         ORDER BY sequence DESC",
    )?;
    let mut rows = stmt.query([stream_id.to_string()])?;
    while let Some(row) = rows.next()? {
        let ev = row_to_event_envelope(row)?;
        if !project_row_visible(ev.project_id, proj_filter, allowed) {
            continue;
        }
        if let Some(mid_s) = mission_str {
            let matches_mission = ev.aggregate_id.to_string() == mid_s
                || ev.payload.get("mission_id").and_then(Value::as_str) == Some(mid_s)
                || ev
                    .payload
                    .get("run_id")
                    .and_then(Value::as_str)
                    .is_some_and(|rid| mission_runs.contains(rid));
            if !matches_mission {
                continue;
            }
        }
        if let Some(rid_s) = run_str {
            let matches_run = ev.aggregate_id.to_string() == rid_s
                || ev.payload.get("run_id").and_then(Value::as_str) == Some(rid_s);
            if !matches_run {
                continue;
            }
        }
        recent_events.push(ev);
        if recent_events.len() >= limit {
            break;
        }
    }
    recent_events.reverse();
    Ok(recent_events)
}

fn read_activity_snapshot_conn(
    conn: &Connection,
    input: &GetActivitySnapshotQuery,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    limit: usize,
) -> Result<Result<GetActivitySnapshotResponse, IpcError>, StoreError> {
    let daemon = read_daemon_row_conn(conn)?;
    let watermark = read_watermark_conn(conn, daemon.stream_id)?;
    if let Err(ipc) = validate_activity_scope_conn(conn, input, proj_filter, allowed)? {
        return Ok(Err(ipc));
    }

    let mission_str = input.mission_id.map(|id| id.to_string());
    let run_str = input.run_id.map(|id| id.to_string());
    let (active_runs, active_terminals) = count_active_runs_and_terminals_conn(
        conn,
        mission_str.as_deref(),
        run_str.as_deref(),
        proj_filter,
        allowed,
    )?;
    let unknown_outcome_actions = count_unknown_outcome_actions_conn(
        conn,
        mission_str.as_deref(),
        run_str.as_deref(),
        proj_filter,
        allowed,
    )?;
    let recent_events = read_recent_activity_events_conn(
        conn,
        daemon.stream_id,
        mission_str.as_deref(),
        run_str.as_deref(),
        proj_filter,
        allowed,
        limit,
    )?;

    Ok(Ok(GetActivitySnapshotResponse {
        stream_id: daemon.stream_id,
        sequence: watermark.sequence,
        active_runs,
        active_terminals,
        unknown_outcome_actions,
        recent_events,
    }))
}

// ---------------------------------------------------------------------------
// 4. ListAlerts
// ---------------------------------------------------------------------------

async fn query_list_alerts(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: ListAlertsQuery = decode_query_payload(query)?;
    if let Some(ref st) = input.state
        && !matches!(
            st.as_str(),
            "active" | "acknowledged" | "resolved" | "superseded"
        )
    {
        return Err(invalid_projection());
    }
    if let Some(ref sev) = input.severity
        && !matches!(sev.as_str(), "info" | "warning" | "error" | "blocking")
    {
        return Err(invalid_projection());
    }
    let (offset, limit) = parse_page_params(
        input.page_size,
        input.opaque_cursor.as_deref(),
        DEFAULT_PAGE_SIZE,
    )?;
    let store = Arc::clone(&state.store);
    let proj_filter = query.project_id;
    let allowed = session.allowed_projects.clone();

    let snapshot = tokio::task::spawn_blocking(move || {
        read_snapshot_projection(&store, move |conn| {
            read_alerts_page_conn(conn, &input, proj_filter, allowed.as_ref(), offset, limit)
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Tâche ListAlerts interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}

fn read_alerts_page_conn(
    conn: &Connection,
    input: &ListAlertsQuery,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    offset: usize,
    limit: usize,
) -> Result<ListAlertsResponse, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT alert_id, kind, severity, state, blocking, project_id, subject_kind, subject_id,
                title, summary, reason_code, evidence_ref, allowed_operations_json, revision,
                created_at_ms, updated_at_ms, resolved_at_ms
         FROM alerts
         WHERE (?1 IS NULL OR state = ?1)
           AND (?2 IS NULL OR severity = ?2)
           AND (?3 = 0 OR blocking = 1)
         ORDER BY blocking DESC, created_at_ms DESC, alert_id ASC",
    )?;
    let blocking_flag = i64::from(input.blocking_only == Some(true));
    let mut rows = stmt.query(rusqlite::params![
        input.state,
        input.severity,
        blocking_flag
    ])?;
    let mut filtered = Vec::new();
    while let Some(r) = rows.next()? {
        let proj_opt: Option<String> = r.get(5)?;
        let project_id = parse_opt_project_id(proj_opt.as_deref())?;
        if !project_row_visible(project_id, proj_filter, allowed) {
            continue;
        }
        let ops_json: String = r.get(12)?;
        let allowed_operations: Vec<String> = serde_json::from_str(&ops_json).map_err(|e| {
            StoreError::StorageCorrupt(format!("allowed_operations_json alerte corrompu : {e}"))
        })?;
        filtered.push(AlertProjection {
            alert_id: r.get(0)?,
            kind: r.get(1)?,
            severity: r.get(2)?,
            state: r.get(3)?,
            blocking: r.get::<_, i64>(4)? != 0,
            project_id,
            subject_kind: r.get(6)?,
            subject_id: r.get(7)?,
            title: r.get(8)?,
            message: r.get(9)?,
            reason_code: r.get(10)?,
            evidence_ref: r.get(11)?,
            allowed_operations,
            revision: u64::try_from(r.get::<_, i64>(13)?).unwrap_or(0),
            created_at_ms: r.get(14)?,
            updated_at_ms: r.get(15)?,
            resolved_at_ms: r.get(16)?,
        });
    }
    let slice: Vec<AlertProjection> = filtered
        .into_iter()
        .skip(offset)
        .take(limit.saturating_add(1))
        .collect();
    let (items, next_cursor) = finalize_page(slice, offset, limit);
    Ok(ListAlertsResponse { items, next_cursor })
}

// ---------------------------------------------------------------------------
// 5. GetOperation
// ---------------------------------------------------------------------------

async fn query_get_operation(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: GetOperationQuery = decode_query_payload(query)?;
    if input.operation_id.as_uuid().is_nil() {
        return Err(invalid_projection());
    }
    let store = Arc::clone(&state.store);
    let proj_filter = query.project_id;
    let allowed = session.allowed_projects.clone();
    let op_id = input.operation_id;

    let snapshot = tokio::task::spawn_blocking(move || {
        read_snapshot_projection_ipc(&store, move |conn| {
            read_operation_projection_conn(conn, op_id, proj_filter, allowed.as_ref())
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Tâche GetOperation interrompue", None))?;

    query_projection_response(query.request_id, unwrap_snapshot_ipc(snapshot)?)
}

type OperationReceiptRow = (
    String,
    String,
    String,
    String,
    Option<String>,
    i64,
    Option<String>,
);

fn find_operation_receipt_conn(
    conn: &Connection,
    op_str: &str,
) -> Result<Option<OperationReceiptRow>, StoreError> {
    let direct: Option<OperationReceiptRow> = conn
        .query_row(
            "SELECT receipt_id, command_type, aggregate_id, state, response_json, committed_at_ms,
                    (SELECT project_id FROM events WHERE causation_receipt_id = command_receipts.receipt_id LIMIT 1)
             FROM command_receipts
             WHERE (response_state = 'full' AND json_valid(response_json) AND json_extract(response_json, '$.operation_id') = ?1)
             LIMIT 1",
            [op_str],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
        )
        .optional()?;
    if direct.is_some() {
        return Ok(direct);
    }
    conn.query_row(
        "SELECT c.receipt_id, c.command_type, c.aggregate_id, c.state, c.response_json, c.committed_at_ms, e.project_id
         FROM events e
         JOIN command_receipts c ON c.receipt_id = e.causation_receipt_id
         WHERE e.payload_state = 'full' AND json_valid(e.payload_json)
           AND json_extract(e.payload_json, '$.operation_id') = ?1
         ORDER BY e.sequence DESC
         LIMIT 1",
        [op_str],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
    )
    .optional()
    .map_err(StoreError::from_rusqlite)
}

fn read_operation_from_deletion_conn(
    conn: &Connection,
    operation_id: OperationId,
    op_str: &str,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Result<GetOperationResponse, IpcError>, StoreError> {
    type DeletionRow = (
        String,
        String,
        String,
        Option<String>,
        i64,
        Option<i64>,
        Option<String>,
    );
    let del_row: Option<DeletionRow> = conn
        .query_row(
            "SELECT d.object_hash, d.state, d.reason, d.decision_receipt_id, d.created_at_ms,
                    d.completed_at_ms, o.project_id
             FROM object_deletions d
             LEFT JOIN object_records o ON o.object_hash = d.object_hash AND o.delete_operation_id = d.delete_operation_id
             WHERE d.delete_operation_id = ?1
             LIMIT 1",
            [op_str],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
        )
        .optional()?;

    let Some((
        object_hash,
        del_state,
        reason,
        dec_rcpt_s,
        created_at_ms,
        completed_at_ms,
        proj_opt,
    )) = del_row
    else {
        return Ok(Err(not_found_projection(
            "Opération introuvable ou masquée",
        )));
    };
    let project_id = parse_opt_project_id(proj_opt.as_deref())?;
    if let Err(ipc) = enforce_query_entity_project(
        proj_filter,
        allowed,
        project_id,
        "Opération introuvable ou masquée",
    ) {
        return Ok(Err(ipc));
    }

    let mapped_state = match del_state.as_str() {
        "prepared" => "queued",
        "unlinked" => "running",
        "completed" => "completed",
        "aborted" => "cancelled",
        _ => "outcome_unknown",
    };
    let command_receipt_id = dec_rcpt_s
        .as_deref()
        .map(str::parse::<ReceiptId>)
        .transpose()?;
    Ok(Ok(GetOperationResponse {
        operation_id,
        operation_kind: String::from("object_deletion"),
        state: String::from(mapped_state),
        project_id,
        command_receipt_id,
        progress_percent: Some(if mapped_state == "completed" { 100 } else { 50 }),
        result_ref: Some(format!("object:{object_hash}")),
        error_code: None,
        reason: Some(reason),
        revision: 1,
        created_at_ms,
        updated_at_ms: completed_at_ms.unwrap_or(created_at_ms),
    }))
}

fn read_operation_projection_conn(
    conn: &Connection,
    operation_id: OperationId,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Result<GetOperationResponse, IpcError>, StoreError> {
    let op_str = operation_id.to_string();
    if let Some((
        receipt_id_s,
        command_type,
        aggregate_id,
        rcpt_state,
        resp_json,
        committed_ms,
        ev_proj,
    )) = find_operation_receipt_conn(conn, &op_str)?
    {
        let parsed_receipt: Option<CommandReceipt> = resp_json
            .as_deref()
            .map(|raw| {
                serde_json::from_str::<CommandReceipt>(raw).map_err(|e| {
                    StoreError::StorageCorrupt(format!(
                        "response_json reçu '{receipt_id_s}' corrompu : {e}"
                    ))
                })
            })
            .transpose()?;
        let project_id = parse_opt_project_id(ev_proj.as_deref())?;
        if let Err(ipc) = enforce_query_entity_project(
            proj_filter,
            allowed,
            project_id,
            "Opération introuvable ou masquée",
        ) {
            return Ok(Err(ipc));
        }
        let receipt_id = receipt_id_s.parse::<ReceiptId>()?;
        let (state, progress_percent, error_code, reason) =
            derive_operation_state_from_receipt(conn, &command_type, &aggregate_id, &rcpt_state)?;
        let updated_ms: i64 = conn.query_row(
            "SELECT COALESCE(MAX(recorded_at_ms), ?1) FROM events WHERE causation_receipt_id = ?2",
            rusqlite::params![committed_ms, receipt_id_s],
            |r| r.get(0),
        )?;
        let revision = parsed_receipt
            .as_ref()
            .map_or(1, |r| r.new_revision.as_u64());
        return Ok(Ok(GetOperationResponse {
            operation_id,
            operation_kind: command_type,
            state,
            project_id,
            command_receipt_id: Some(receipt_id),
            progress_percent,
            result_ref: parsed_receipt.and_then(|r| r.result_ref),
            error_code,
            reason,
            revision,
            created_at_ms: committed_ms,
            updated_at_ms: updated_ms,
        }));
    }

    read_operation_from_deletion_conn(conn, operation_id, &op_str, proj_filter, allowed)
}

fn derive_operation_state_from_receipt(
    conn: &Connection,
    command_type: &str,
    aggregate_id: &str,
    receipt_state: &str,
) -> Result<(String, Option<u8>, Option<String>, Option<String>), StoreError> {
    if command_type == "StopDaemon" {
        let daemon = read_daemon_row_conn(conn)?;
        let (st, pct) = match daemon.mode {
            DaemonMode::Draining => ("running", Some(50)),
            DaemonMode::Stopped => ("completed", Some(100)),
            _ => match receipt_state {
                "completed" => ("completed", Some(100)),
                "rejected" => ("failed", None),
                "blocked" => ("outcome_unknown", None),
                _ => ("running", Some(25)),
            },
        };
        return Ok((String::from(st), pct, None, None));
    }
    if command_type == "RequestBackup" {
        let req_row: Option<(String, Option<String>, Option<String>)> = conn
            .query_row(
                "SELECT b.state, b.block_reason, a.state
                 FROM backup_requests b
                 LEFT JOIN actions a ON a.action_id = b.action_id
                 WHERE b.backup_id = ?1",
                [aggregate_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((b_state, block_reason, act_state)) = req_row {
            let (st, pct, err) = match b_state.as_str() {
                "completed" => ("completed", Some(100), None),
                "blocked" => ("failed", None, Some(String::from("BACKUP_BLOCKED"))),
                _ if act_state.as_deref() == Some("outcome_unknown") => (
                    "outcome_unknown",
                    None,
                    Some(String::from("UNRESOLVED_EFFECT")),
                ),
                "reserved" => ("queued", Some(10), None),
                _ => ("running", Some(50), None),
            };
            return Ok((String::from(st), pct, err, block_reason));
        }
    }
    let (st, pct) = match receipt_state {
        "completed" => ("completed", Some(100)),
        "accepted" => ("running", Some(25)),
        "rejected" => ("failed", None),
        _ => ("outcome_unknown", None),
    };
    Ok((String::from(st), pct, None, None))
}

// ---------------------------------------------------------------------------
// 6 & 7. GetProcess & ListProcesses
// ---------------------------------------------------------------------------

async fn query_get_process(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: GetProcessQuery = decode_query_payload(query)?;
    if input.process_id.is_none() && input.terminal_id.is_none() && input.process_run_uuid.is_none()
    {
        return Err(invalid_projection());
    }
    let store = Arc::clone(&state.store);
    let proj_filter = query.project_id;
    let allowed = session.allowed_projects.clone();

    let snapshot = tokio::task::spawn_blocking(move || {
        read_snapshot_projection_ipc(&store, |conn| {
            read_single_process_projection_conn(
                conn,
                &input,
                proj_filter,
                allowed.as_ref(),
                terminal_lease_observation_time(&store),
            )
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Tâche GetProcess interrompue", None))?;

    query_projection_response(query.request_id, unwrap_snapshot_ipc(snapshot)?)
}

// The fence remains available for inspection regardless of control eligibility.
const ACTIVE_TERMINAL_LEASE_SQL: &str =
    "CASE WHEN p.state = 'live' AND t.state IN ('ready', 'busy', 'detached')
               AND p.authority_generation = d.authority_generation
               AND p.boot_identity = d.boot_identity
               AND l.state = 'held' AND l.resource_kind = 'terminal'
               AND l.owner_type = 'principal'
               AND l.authority_generation = d.authority_generation
               AND l.daemon_epoch = d.daemon_epoch AND l.boot_identity = d.boot_identity
               AND l.expires_at_ms > :observed_at_ms
          THEN l.lease_id END";

fn process_projection_sql() -> String {
    format!(
        "SELECT p.process_id, p.action_id, p.process_run_uuid, t.terminal_id,
            p.authority_generation, p.host_id, p.pid, p.pgid, p.identity_backend,
            p.owner_uid, p.cwd_ref, p.worktree_id, p.state,
            {ACTIVE_TERMINAL_LEASE_SQL},
            l.fence, t.input_seq, COALESCE(t.control_revision, 0),
            a.revision, p.last_observed_at_ms, p.exit_code, p.exit_signal,
            COALESCE(a.project_id, m.project_id)
     FROM processes p
     JOIN actions a ON a.action_id = p.action_id
     JOIN daemon_state d ON d.singleton = 1
     LEFT JOIN terminal_sessions t ON t.process_id = p.process_id
     LEFT JOIN resource_leases l ON l.lease_id = t.lease_id
     LEFT JOIN missions m ON m.mission_id = t.mission_id"
    )
}

fn terminal_lease_observation_time(store: &UnleashStore) -> Option<i64> {
    let config = store.config();
    let observed_at_ms = config.clock.now_ms().as_i64();
    (!config.clock_uncertain.load(Ordering::Acquire)).then_some(observed_at_ms)
}

fn read_single_process_projection_conn(
    conn: &Connection,
    input: &GetProcessQuery,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    observed_at_ms: Option<i64>,
) -> Result<Result<ProcessProjection, IpcError>, StoreError> {
    let run_uuid_str = input.process_run_uuid.map(|u| u.to_string());
    let projection = process_projection_sql();
    let mut stmt = conn.prepare(&format!(
        "{projection}
         WHERE (:process_id IS NULL OR p.process_id = :process_id)
           AND (:terminal_id IS NULL OR t.terminal_id = :terminal_id)
           AND (:run_uuid IS NULL OR p.process_run_uuid = :run_uuid)
         LIMIT 1"
    ))?;
    let row = stmt
        .query_row(
            rusqlite::named_params! {
                ":observed_at_ms": observed_at_ms,
                ":process_id": input.process_id,
                ":terminal_id": input.terminal_id,
                ":run_uuid": run_uuid_str,
            },
            parse_process_projection_row,
        )
        .optional()?;
    let Some((projection, project_id)) = row else {
        return Ok(Err(not_found_projection("Processus introuvable ou masqué")));
    };
    let projection = projection?;
    let project_id = project_id?;
    if let Err(ipc) = enforce_query_entity_project(
        proj_filter,
        allowed,
        project_id,
        "Processus introuvable ou masqué",
    ) {
        return Ok(Err(ipc));
    }
    Ok(Ok(projection))
}

fn parse_process_projection_row(
    r: &rusqlite::Row<'_>,
) -> rusqlite::Result<(
    Result<ProcessProjection, StoreError>,
    Result<Option<ProjectId>, StoreError>,
)> {
    let worktree_id: Option<String> = r.get(11)?;
    let cwd_ref: String = r.get(10)?;
    let input_seq_opt: Option<i64> = r.get(15)?;
    let raw_pid_opt: Option<i64> = r.get(6)?;
    let process_group_opt: Option<i64> = r.get(7)?;
    let fence_opt: Option<i64> = r.get(14)?;
    let proj_opt: Option<String> = r.get(21)?;

    let proj = Ok(ProcessProjection {
        process_id: r.get(0)?,
        action_id: r.get(1)?,
        process_run_uuid: r.get(2)?,
        terminal_id: r.get(3)?,
        authority_generation: r.get(4)?,
        host_id: r.get(5)?,
        pid: raw_pid_opt.and_then(|v| u32::try_from(v).ok()),
        pgid: process_group_opt.and_then(|v| u32::try_from(v).ok()),
        identity_backend: r.get(8)?,
        owner_uid: u32::try_from(r.get::<_, i64>(9)?).unwrap_or(0),
        cwd_ref: cwd_ref.clone(),
        cwd_canonical: cwd_ref,
        worktree_id: worktree_id.clone(),
        worktree: worktree_id,
        state: r.get(12)?,
        lease_id: r.get(13)?,
        resource_fence: fence_opt.and_then(|v| u64::try_from(v).ok()),
        next_input_seq: input_seq_opt.map(|s| u64::try_from(s).unwrap_or(0).saturating_add(1)),
        control_revision: u64::try_from(r.get::<_, i64>(16)?).unwrap_or(0),
        revision: u64::try_from(r.get::<_, i64>(17)?).unwrap_or(0),
        last_observed_at_ms: r.get(18)?,
        exit_code: r.get(19)?,
        exit_signal: r.get(20)?,
    });
    let parsed_project = parse_opt_project_id(proj_opt.as_deref());
    Ok((proj, parsed_project))
}

async fn query_list_processes(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let _ = crate::terminal_service::reap_exited_terminal_children(state);
    let input: ListProcessesQuery = decode_query_payload(query)?;
    let (offset, limit) = parse_page_params(
        input.page_size,
        input.opaque_cursor.as_deref(),
        DEFAULT_PAGE_SIZE,
    )?;
    let store = Arc::clone(&state.store);
    let proj_filter = query.project_id;
    let allowed = session.allowed_projects.clone();

    let snapshot = tokio::task::spawn_blocking(move || {
        read_snapshot_projection_ipc(&store, |conn| {
            read_processes_page_conn(
                conn,
                &input,
                proj_filter,
                allowed.as_ref(),
                offset,
                limit,
                terminal_lease_observation_time(&store),
            )
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Tâche ListProcesses interrompue", None))?;

    query_projection_response(query.request_id, unwrap_snapshot_ipc(snapshot)?)
}

fn read_processes_page_conn(
    conn: &Connection,
    input: &ListProcessesQuery,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    offset: usize,
    limit: usize,
    observed_at_ms: Option<i64>,
) -> Result<Result<ListProcessesResponse, IpcError>, StoreError> {
    let mission_str = input.mission_id.map(|id| id.to_string());
    let projection = process_projection_sql();
    let mut stmt = conn.prepare(&format!(
        "{projection}
         WHERE (:mission_id IS NULL OR t.mission_id = :mission_id)
           AND (:worktree_id IS NULL OR p.worktree_id = :worktree_id)
           AND (:state IS NULL OR p.state = :state)
         ORDER BY p.last_observed_at_ms DESC, p.process_id ASC"
    ))?;
    let mut rows = stmt.query(rusqlite::named_params! {
        ":observed_at_ms": observed_at_ms,
        ":mission_id": mission_str,
        ":worktree_id": input.worktree_id,
        ":state": input.state,
    })?;
    let mut filtered = Vec::new();
    while let Some(r) = rows.next()? {
        let (proj_res, pid_res) = parse_process_projection_row(r)?;
        let projection = proj_res?;
        let pid = pid_res?;
        if !project_row_visible(pid, proj_filter, allowed) {
            continue;
        }
        filtered.push(projection);
    }
    let slice: Vec<ProcessProjection> = filtered
        .into_iter()
        .skip(offset)
        .take(limit.saturating_add(1))
        .collect();
    let (items, next_cursor) = finalize_page(slice, offset, limit);
    Ok(Ok(ListProcessesResponse { items, next_cursor }))
}

// ---------------------------------------------------------------------------
// 8. DiscoverTerminals
// ---------------------------------------------------------------------------

async fn query_discover_terminals(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let _ = crate::terminal_service::reap_exited_terminal_children(state);
    let input: DiscoverTerminalsQuery = decode_query_payload(query)?;
    let (offset, limit) = parse_page_params(
        input.page_size,
        input.opaque_cursor.as_deref(),
        DEFAULT_PAGE_SIZE,
    )?;
    let store = Arc::clone(&state.store);
    let proj_filter = query.project_id;
    let allowed = session.allowed_projects.clone();

    let snapshot = tokio::task::spawn_blocking(move || {
        read_snapshot_projection_ipc(&store, |conn| {
            read_discover_terminals_conn(
                conn,
                &input,
                proj_filter,
                allowed.as_ref(),
                offset,
                limit,
                terminal_lease_observation_time(&store),
            )
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Tâche DiscoverTerminals interrompue", None))?;

    query_projection_response(query.request_id, unwrap_snapshot_ipc(snapshot)?)
}

fn read_discover_terminals_conn(
    conn: &Connection,
    input: &DiscoverTerminalsQuery,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    offset: usize,
    limit: usize,
    observed_at_ms: Option<i64>,
) -> Result<Result<DiscoverTerminalsResponse, IpcError>, StoreError> {
    let include_exited_flag = i64::from(input.include_exited == Some(true));
    let mission_str = input.mission_id.map(|id| id.to_string());
    let agent_str = input.agent_id.map(|id| id.to_string());
    let mut stmt = conn.prepare(&format!(
        "SELECT t.terminal_id, t.process_id, p.process_run_uuid, t.mission_id,
                t.owner_agent_id, t.purpose_key, t.rows, t.cols, {ACTIVE_TERMINAL_LEASE_SQL},
                l.fence, t.input_seq, t.durable_log_seq, t.state, t.control_revision,
                p.cwd_ref, p.worktree_id, m.project_id
         FROM terminal_sessions t
         JOIN processes p ON p.process_id = t.process_id
         JOIN missions m ON m.mission_id = t.mission_id
         JOIN resource_leases l ON l.lease_id = t.lease_id
         JOIN daemon_state d ON d.singleton = 1
         WHERE (:mission_id IS NULL OR t.mission_id = :mission_id)
           AND (:include_exited = 1 OR t.state NOT IN ('exited', 'unavailable'))
           AND (:agent_id IS NULL OR EXISTS (
               SELECT 1 FROM agents a
                WHERE a.agent_id = :agent_id AND a.project_id = m.project_id
                  AND (t.owner_agent_id = a.agent_id OR EXISTS (
                      SELECT 1 FROM mission_assignments ma
                       WHERE ma.agent_id = a.agent_id
                         AND ma.mission_id = t.mission_id
                         AND ma.state = 'active'
                  ))
           ))
         ORDER BY t.terminal_id ASC"
    ))?;
    let mut rows = stmt.query(rusqlite::named_params! {
        ":observed_at_ms": observed_at_ms,
        ":mission_id": mission_str,
        ":include_exited": include_exited_flag,
        ":agent_id": agent_str,
    })?;
    let mut filtered = Vec::new();
    while let Some(r) = rows.next()? {
        let proj_s: String = r.get(16)?;
        let pid = proj_s.parse::<ProjectId>()?;
        if !project_row_visible(Some(pid), proj_filter, allowed) {
            continue;
        }
        let input_seq = u64::try_from(r.get::<_, i64>(10)?).unwrap_or(0);
        let worktree_id: Option<String> = r.get(15)?;
        filtered.push(TerminalSummaryProjection {
            terminal_id: r.get(0)?,
            process_id: r.get(1)?,
            process_run_uuid: r.get(2)?,
            mission_id: r.get(3)?,
            owner_agent_id: r.get(4)?,
            purpose_key: r.get(5)?,
            rows: u16::try_from(r.get::<_, i64>(6)?).unwrap_or(24),
            cols: u16::try_from(r.get::<_, i64>(7)?).unwrap_or(80),
            lease_id: r.get(8)?,
            resource_fence: u64::try_from(r.get::<_, i64>(9)?).unwrap_or(0),
            input_seq,
            next_input_seq: input_seq.saturating_add(1),
            durable_log_seq: u64::try_from(r.get::<_, i64>(11)?).unwrap_or(0),
            state: r.get(12)?,
            control_revision: u64::try_from(r.get::<_, i64>(13)?).unwrap_or(0),
            cwd_canonical: r.get(14)?,
            worktree: worktree_id,
        });
    }
    let slice: Vec<TerminalSummaryProjection> = filtered
        .into_iter()
        .skip(offset)
        .take(limit.saturating_add(1))
        .collect();
    let (items, next_cursor) = finalize_page(slice, offset, limit);
    Ok(Ok(DiscoverTerminalsResponse { items, next_cursor }))
}

// ---------------------------------------------------------------------------
// 9. GetWorktree
// ---------------------------------------------------------------------------

struct WorktreeMetaRow {
    worktree_id: String,
    project_id: ProjectId,
    repo_id: String,
    canonical_path: String,
    state: String,
    active_processes: u32,
    revision: u64,
    created_at_ms: i64,
}

async fn query_get_worktree(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: GetWorktreeQuery = decode_query_payload(query)?;
    if input.worktree_id.trim().is_empty() {
        return Err(invalid_projection());
    }
    let store = Arc::clone(&state.store);
    let proj_filter = query.project_id;
    let allowed = session.allowed_projects.clone();
    let worktree_id = input.worktree_id.clone();
    let repo_filter = input.repo_id.clone();

    let snapshot = tokio::task::spawn_blocking(move || {
        read_snapshot_projection_ipc(&store, move |conn| {
            read_worktree_meta_conn(
                conn,
                &worktree_id,
                repo_filter.as_deref(),
                proj_filter,
                allowed.as_ref(),
            )
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Tâche GetWorktree interrompue", None))?;

    let snapshot = unwrap_snapshot_ipc(snapshot)?;

    let meta = snapshot.value;
    let (branch_ref, head_oid, dirty) =
        match observe_worktree_git_state(Path::new(&meta.canonical_path)).await {
            WorktreeGitObservation::Observed {
                branch_ref,
                head_oid,
                dirty: git_dirty,
            } => (branch_ref, head_oid, git_dirty || meta.state == "dirty"),
            WorktreeGitObservation::Unavailable { .. } => (None, None, meta.state != "retired"),
        };

    query_projection_response(
        query.request_id,
        unleash_store::SnapshotProjection {
            value: GetWorktreeResponse {
                worktree_id: meta.worktree_id,
                project_id: meta.project_id,
                repo_id: meta.repo_id,
                canonical_path: meta.canonical_path,
                branch_ref,
                head_oid,
                dirty,
                state: meta.state,
                active_processes: meta.active_processes,
                revision: meta.revision,
                created_at_ms: meta.created_at_ms,
            },
            cursor: snapshot.cursor,
        },
    )
}

fn read_worktree_meta_conn(
    conn: &Connection,
    worktree_id: &str,
    repo_filter: Option<&str>,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Result<WorktreeMetaRow, IpcError>, StoreError> {
    let row: Option<(String, String, String, String, i64, i64)> = conn
        .query_row(
            "SELECT project_id, repo_id, canonical_path, state, revision, created_at_ms
             FROM worktrees
             WHERE worktree_id = ?1",
            [worktree_id],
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
    let Some((proj_s, repo_id, canonical_path, state, rev_i64, created_at_ms)) = row else {
        return Ok(Err(not_found_projection("Worktree introuvable ou masqué")));
    };
    let project_id = proj_s.parse::<ProjectId>()?;
    if let Err(ipc) = enforce_query_entity_project(
        proj_filter,
        allowed,
        Some(project_id),
        "Worktree introuvable ou masqué",
    ) {
        return Ok(Err(ipc));
    }
    if let Some(expected_repo) = repo_filter
        && expected_repo != repo_id
    {
        return Ok(Err(not_found_projection(
            "Worktree absent du dépôt demandé",
        )));
    }
    let active_processes: i64 = conn.query_row(
        "SELECT COUNT(*) FROM processes WHERE worktree_id = ?1 AND state != 'exited'",
        [worktree_id],
        |r| r.get(0),
    )?;
    Ok(Ok(WorktreeMetaRow {
        worktree_id: worktree_id.to_owned(),
        project_id,
        repo_id,
        canonical_path,
        state,
        active_processes: u32::try_from(active_processes).unwrap_or(u32::MAX),
        revision: u64::try_from(rev_i64).unwrap_or(0),
        created_at_ms,
    }))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum WorktreeGitObservation {
    Observed {
        branch_ref: Option<String>,
        head_oid: Option<GitObjectId>,
        dirty: bool,
    },
    Unavailable {
        reason: String,
    },
}

async fn observe_worktree_git_state(path: &Path) -> WorktreeGitObservation {
    if !tokio::fs::try_exists(path).await.unwrap_or(false) {
        return WorktreeGitObservation::Unavailable {
            reason: String::from("répertoire du worktree absent du disque"),
        };
    }
    if !tokio::fs::try_exists(path.join(".git"))
        .await
        .unwrap_or(false)
    {
        return WorktreeGitObservation::Unavailable {
            reason: String::from("métadonnées .git absentes dans le worktree"),
        };
    }
    let canonical_target = tokio::fs::canonicalize(path)
        .await
        .unwrap_or_else(|_| path.to_path_buf());
    let Ok(inventory) = crate::git_inspector::collect(path, None).await else {
        return WorktreeGitObservation::Unavailable {
            reason: String::from("inspection Git du worktree impossible"),
        };
    };
    if inventory.coverage.status != InventoryCoverageStatus::Complete {
        return WorktreeGitObservation::Unavailable {
            reason: String::from("inventaire Git du worktree incomplet"),
        };
    }
    let Some(item) = inventory
        .items
        .into_iter()
        .find(|item| Path::new(&item.path) == canonical_target)
    else {
        return WorktreeGitObservation::Unavailable {
            reason: String::from("worktree introuvable dans l'inventaire Git du dépôt"),
        };
    };
    if matches!(item.dirty, WorktreeDirty::Unknown) {
        return WorktreeGitObservation::Unavailable {
            reason: String::from("propreté du worktree incertaine (unknown)"),
        };
    }
    WorktreeGitObservation::Observed {
        branch_ref: item.branch_ref,
        head_oid: item.head_oid,
        dirty: !matches!(item.dirty, WorktreeDirty::Clean),
    }
}

// ---------------------------------------------------------------------------
// 10 & 11. GetWorkspace & ListWorkspaces
// ---------------------------------------------------------------------------

async fn query_get_workspace(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: GetWorkspaceQuery = decode_query_payload(query)?;
    if input.workspace_id.trim().is_empty() {
        return Err(invalid_projection());
    }
    let store = Arc::clone(&state.store);
    let proj_filter = query.project_id;
    let allowed = session.allowed_projects.clone();
    let workspace_id = input.workspace_id;

    let snapshot = tokio::task::spawn_blocking(move || {
        read_snapshot_projection_ipc(&store, move |conn| {
            read_workspace_projection_conn(conn, &workspace_id, proj_filter, allowed.as_ref())
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Tâche GetWorkspace interrompue", None))?;

    query_projection_response(query.request_id, unwrap_snapshot_ipc(snapshot)?)
}

fn parse_workspace_kind_str(raw: &str) -> Result<WorkspaceKind, StoreError> {
    match raw {
        "git_worktree" => Ok(WorkspaceKind::GitWorktree),
        "directory" => Ok(WorkspaceKind::Directory),
        "document_scope" => Ok(WorkspaceKind::DocumentScope),
        other => Err(StoreError::InvariantViolation(format!(
            "kind workspace inconnu : '{other}'"
        ))),
    }
}

fn workspace_kind_as_str(kind: WorkspaceKind) -> &'static str {
    match kind {
        WorkspaceKind::GitWorktree => "git_worktree",
        WorkspaceKind::Directory => "directory",
        WorkspaceKind::DocumentScope => "document_scope",
        _ => "unknown",
    }
}

fn parse_workspace_state_str(raw: &str) -> Result<WorkspaceState, StoreError> {
    match raw {
        "active" => Ok(WorkspaceState::Active),
        "stale" => Ok(WorkspaceState::Stale),
        "retired" => Ok(WorkspaceState::Retired),
        other => Err(StoreError::InvariantViolation(format!(
            "state workspace inconnu : '{other}'"
        ))),
    }
}

fn workspace_state_as_str(state: WorkspaceState) -> &'static str {
    match state {
        WorkspaceState::Active => "active",
        WorkspaceState::Stale => "stale",
        WorkspaceState::Retired => "retired",
        _ => "unknown",
    }
}

fn workspace_repository_for_root(
    repositories_json: &str,
    root_path: &str,
) -> Result<Option<String>, StoreError> {
    let repositories: Vec<unleash_store::ProjectRepositorySpec> =
        serde_json::from_str(repositories_json).map_err(|_| {
            StoreError::StorageCorrupt("déclarations de dépôts du projet illisibles".to_owned())
        })?;
    let mut matching = repositories.iter().filter(|repo| {
        std::fs::canonicalize(&repo.root_path)
            .is_ok_and(|canonical| canonical == Path::new(root_path) && canonical.is_dir())
    });
    let Some(first) = matching.next() else {
        return Ok(None);
    };
    if matching.any(|repo| repo.repo_id != first.repo_id) {
        return Ok(None);
    }
    Ok(Some(first.repo_id.clone()))
}

fn row_to_workspace_projection(r: &rusqlite::Row<'_>) -> Result<WorkspaceProjection, StoreError> {
    let kind_s: String = r.get(2)?;
    let status_s: String = r.get(7)?;
    let proj_s: String = r.get(1)?;
    let root_path: String = r.get(5)?;
    let worktree_repo_id: Option<String> = r.get(4)?;
    let repo_id = match worktree_repo_id {
        Some(repo_id) => Some(repo_id),
        None if kind_s == "directory" => {
            let repositories_json: String = r.get(11)?;
            workspace_repository_for_root(&repositories_json, &root_path)?
        }
        None => None,
    };
    Ok(WorkspaceProjection {
        workspace_id: r.get(0)?,
        project_id: proj_s.parse()?,
        kind: parse_workspace_kind_str(&kind_s)?,
        worktree_id: r.get(3)?,
        repo_id,
        root_path,
        active_snapshot_id: r.get(6)?,
        status: parse_workspace_state_str(&status_s)?,
        revision: u64::try_from(r.get::<_, i64>(8)?).unwrap_or(0),
        created_at_ms: r.get(9)?,
        updated_at_ms: r.get(10)?,
    })
}

fn read_workspace_projection_conn(
    conn: &Connection,
    workspace_id: &str,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Result<WorkspaceProjection, IpcError>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT w.workspace_id, w.project_id, w.kind, w.worktree_id, wt.repo_id,
                w.root_path, w.active_snapshot_id, w.state, w.revision,
                w.created_at_ms, w.updated_at_ms, p.repositories_json
         FROM workspaces w
         JOIN projects p ON p.project_id = w.project_id
         LEFT JOIN worktrees wt ON wt.worktree_id = w.worktree_id
         WHERE w.workspace_id = ?1",
    )?;
    let row = stmt
        .query_row([workspace_id], |r| Ok(row_to_workspace_projection(r)))
        .optional()?;
    let Some(parsed) = row else {
        return Ok(Err(not_found_projection(
            "Espace de travail introuvable ou masqué",
        )));
    };
    let projection = parsed?;
    if let Err(ipc) = enforce_query_entity_project(
        proj_filter,
        allowed,
        Some(projection.project_id),
        "Espace de travail introuvable ou masqué",
    ) {
        return Ok(Err(ipc));
    }
    Ok(Ok(projection))
}

async fn query_list_workspaces(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: ListWorkspacesQuery = decode_query_payload(query)?;
    let (offset, limit) = parse_page_params(
        input.page_size,
        input.opaque_cursor.as_deref(),
        DEFAULT_PAGE_SIZE,
    )?;
    let store = Arc::clone(&state.store);
    let proj_filter = query.project_id;
    let allowed = session.allowed_projects.clone();

    let snapshot = tokio::task::spawn_blocking(move || {
        read_snapshot_projection(&store, move |conn| {
            read_workspaces_page_conn(conn, &input, proj_filter, allowed.as_ref(), offset, limit)
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Tâche ListWorkspaces interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}

fn read_workspaces_page_conn(
    conn: &Connection,
    input: &ListWorkspacesQuery,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    offset: usize,
    limit: usize,
) -> Result<ListWorkspacesResponse, StoreError> {
    let state_filter = input.state.map(workspace_state_as_str);
    let kind_filter = input.kind.map(workspace_kind_as_str);
    let mut stmt = conn.prepare(
        "SELECT w.workspace_id, w.project_id, w.kind, w.worktree_id, wt.repo_id,
                w.root_path, w.active_snapshot_id, w.state, w.revision,
                w.created_at_ms, w.updated_at_ms, p.repositories_json
         FROM workspaces w
         JOIN projects p ON p.project_id = w.project_id
         LEFT JOIN worktrees wt ON wt.worktree_id = w.worktree_id
         WHERE (?1 IS NULL OR w.state = ?1)
           AND (?2 IS NULL OR w.kind = ?2)
         ORDER BY w.updated_at_ms DESC, w.workspace_id ASC",
    )?;
    let mut rows = stmt.query(rusqlite::params![state_filter, kind_filter])?;
    let mut filtered = Vec::new();
    while let Some(r) = rows.next()? {
        let ws = row_to_workspace_projection(r)?;
        if !project_row_visible(Some(ws.project_id), proj_filter, allowed) {
            continue;
        }
        filtered.push(ws);
    }
    let slice: Vec<WorkspaceProjection> = filtered
        .into_iter()
        .skip(offset)
        .take(limit.saturating_add(1))
        .collect();
    let (items, next_cursor) = finalize_page(slice, offset, limit);
    Ok(ListWorkspacesResponse { items, next_cursor })
}

// ---------------------------------------------------------------------------
// 12. GetWorkspaceDiff
// ---------------------------------------------------------------------------

struct DiffTargetContext {
    git_root: Option<PathBuf>,
    base_label: String,
    target_label: String,
    snapshot_entry: Option<WorkspaceDiffEntry>,
    snapshot_lines: Vec<String>,
}

fn is_safe_git_ref(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 256
        && !raw.starts_with('-')
        && !raw.contains('\0')
        && !raw.contains('\r')
        && !raw.contains('\n')
        && !raw.contains("..")
        && !raw.contains(':')
}

fn is_safe_rel_path(raw: &str) -> bool {
    if raw.is_empty()
        || raw.len() > 1024
        || raw.starts_with('-')
        || raw.contains('\0')
        || raw.contains('\r')
        || raw.contains('\n')
    {
        return false;
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        return false;
    }
    path.components().all(|c| {
        !matches!(
            c,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    })
}

fn validate_workspace_diff_inputs(
    input: &GetWorkspaceDiffQuery,
) -> Result<(usize, usize, Vec<String>), IpcError> {
    let (offset, limit) = parse_page_params(
        input.page_size,
        input.opaque_cursor.as_deref(),
        DEFAULT_DIFF_PAGE_SIZE,
    )?;
    if let Some(ref r) = input.base_ref
        && !is_safe_git_ref(r)
    {
        return Err(invalid_projection());
    }
    if let Some(ref r) = input.target_ref
        && !is_safe_git_ref(r)
    {
        return Err(invalid_projection());
    }
    let mut path_filters = Vec::new();
    if let Some(ref p) = input.path {
        if !is_safe_rel_path(p) {
            return Err(invalid_projection());
        }
        path_filters.push(p.clone());
    }
    if let Some(ref many) = input.path_filters {
        for p in many {
            if !is_safe_rel_path(p) {
                return Err(invalid_projection());
            }
            path_filters.push(p.clone());
        }
    }
    if input.repo_id.is_none()
        && input.worktree_id.is_none()
        && input.base_snapshot_id.is_none()
        && input.target_snapshot_id.is_none()
    {
        return Err(invalid_projection());
    }
    Ok((offset, limit, path_filters))
}

async fn query_get_workspace_diff(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: GetWorkspaceDiffQuery = decode_query_payload(query)?;
    let (offset, limit, path_filters) = validate_workspace_diff_inputs(&input)?;

    let store = Arc::clone(&state.store);
    let proj_filter = query.project_id;
    let allowed = session.allowed_projects.clone();
    let input_clone = input.clone();

    let snapshot = tokio::task::spawn_blocking(move || {
        read_snapshot_projection_ipc(&store, move |conn| {
            resolve_workspace_diff_context_conn(conn, &input_clone, proj_filter, allowed.as_ref())
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Tâche GetWorkspaceDiff interrompue", None))?;

    let snapshot = unwrap_snapshot_ipc(snapshot)?;
    let ctx = snapshot.value;
    let mut all_entry_spans: Vec<(usize, WorkspaceDiffEntry)> = Vec::new();
    let mut all_lines = ctx.snapshot_lines;
    if let Some(entry) = ctx.snapshot_entry {
        all_entry_spans.push((0, entry));
    }

    let mut git_truncated = false;
    if let Some(ref root) = ctx.git_root {
        if !is_git_repository_root(root).await {
            return Err(IpcError::new(
                ErrorCode::InternalFailure,
                None,
                "Racine Git absente ou invalide pour GetWorkspaceDiff",
                RetryClass::Never,
            ));
        }
        let git_line_base = all_lines.len();
        let (git_entries, git_lines, was_truncated) = collect_readonly_git_diff_with_timeout(
            root,
            input.base_ref.as_deref(),
            input.target_ref.as_deref(),
            &path_filters,
            WORKSPACE_DIFF_TIMEOUT,
        )
        .await
        .map_err(git_diff_failure_to_ipc_error)?;
        git_truncated = was_truncated;
        for (rel_start, entry) in git_entries {
            all_entry_spans.push((git_line_base.saturating_add(rel_start), entry));
        }
        all_lines.extend(git_lines);
    }

    let total_lines = all_lines.len();
    let page_end = offset.saturating_add(limit);
    let sliced_lines: Vec<String> = all_lines.into_iter().skip(offset).take(limit).collect();
    let page_truncated = page_end < total_lines;
    let truncated = git_truncated || page_truncated;
    let next_cursor = page_truncated.then(|| format!("offset:{page_end}"));
    let entries: Vec<WorkspaceDiffEntry> = all_entry_spans
        .into_iter()
        .filter_map(|(start_line, entry)| {
            (start_line >= offset && start_line < page_end).then_some(entry)
        })
        .collect();

    query_projection_response(
        query.request_id,
        unleash_store::SnapshotProjection {
            value: GetWorkspaceDiffResponse {
                base_ref: ctx.base_label,
                target_ref: ctx.target_label,
                entries,
                lines: sliced_lines,
                truncated,
                next_cursor,
            },
            cursor: snapshot.cursor,
        },
    )
}

fn resolve_workspace_diff_context_conn(
    conn: &Connection,
    input: &GetWorkspaceDiffQuery,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Result<DiffTargetContext, IpcError>, StoreError> {
    let mut git_root: Option<PathBuf> = None;

    if let Some(ref wt_id) = input.worktree_id {
        let wt = match read_worktree_meta_conn(
            conn,
            wt_id,
            input.repo_id.as_deref(),
            proj_filter,
            allowed,
        )? {
            Ok(w) => w,
            Err(ipc) => return Ok(Err(ipc)),
        };
        git_root = Some(PathBuf::from(wt.canonical_path));
    } else if let Some(ref repo_id) = input.repo_id {
        git_root = match resolve_repo_root_scoped_conn(conn, repo_id, proj_filter, allowed)? {
            Ok(p) => Some(p),
            Err(ipc) => return Ok(Err(ipc)),
        };
    }

    let base_snap = match input.base_snapshot_id.as_deref() {
        Some(id) => match read_snapshot_projection_conn(conn, id, proj_filter, allowed)? {
            Ok(s) => Some(s),
            Err(ipc) => return Ok(Err(ipc)),
        },
        None => None,
    };
    let target_snap = match input.target_snapshot_id.as_deref() {
        Some(id) => match read_snapshot_projection_conn(conn, id, proj_filter, allowed)? {
            Ok(s) => Some(s),
            Err(ipc) => return Ok(Err(ipc)),
        },
        None => None,
    };

    let (snapshot_entry, snapshot_lines) = match (&base_snap, &target_snap) {
        (Some(base), Some(target)) => {
            let changed = base.content_digest != target.content_digest;
            let kind = if changed { "modified" } else { "unchanged" };
            let lines = vec![
                format!(
                    "--- snapshot/{} ({})",
                    base.snapshot_id, base.content_digest
                ),
                format!(
                    "+++ snapshot/{} ({})",
                    target.snapshot_id, target.content_digest
                ),
            ];
            let entry = WorkspaceDiffEntry {
                path: target.source_ref.clone(),
                change_kind: String::from(kind),
                old_digest: Some(base.content_digest),
                new_digest: Some(target.content_digest),
                hunks: lines.clone(),
            };
            (Some(entry), lines)
        }
        _ => (None, Vec::new()),
    };

    let base_label = input
        .base_ref
        .clone()
        .or_else(|| base_snap.as_ref().map(|s| s.snapshot_id.clone()))
        .unwrap_or_else(|| String::from("HEAD"));
    let target_label = input
        .target_ref
        .clone()
        .or_else(|| target_snap.as_ref().map(|s| s.snapshot_id.clone()))
        .unwrap_or_else(|| String::from("WORKTREE"));

    Ok(Ok(DiffTargetContext {
        git_root,
        base_label,
        target_label,
        snapshot_entry,
        snapshot_lines,
    }))
}

fn resolve_repo_root_scoped_conn(
    conn: &Connection,
    repo_id: &str,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Result<PathBuf, IpcError>, StoreError> {
    let mut wt_stmt = conn.prepare(
        "SELECT project_id, canonical_path
         FROM worktrees
         WHERE repo_id = ?1 AND state != 'retired'
         ORDER BY revision DESC, created_at_ms DESC",
    )?;
    let mut wt_rows = wt_stmt.query([repo_id])?;
    while let Some(r) = wt_rows.next()? {
        let proj_s: String = r.get(0)?;
        let path_s: String = r.get(1)?;
        let pid = proj_s.parse::<ProjectId>()?;
        if !project_row_visible(Some(pid), proj_filter, allowed) {
            continue;
        }
        return Ok(Ok(PathBuf::from(path_s)));
    }
    drop(wt_rows);
    drop(wt_stmt);

    let mut proj_stmt = conn.prepare("SELECT project_id, repositories_json FROM projects")?;
    let mut proj_rows = proj_stmt.query([])?;
    while let Some(r) = proj_rows.next()? {
        let proj_s: String = r.get(0)?;
        let repos_json: String = r.get(1)?;
        let pid = proj_s.parse::<ProjectId>()?;
        let repos = serde_json::from_str::<Vec<Value>>(&repos_json).map_err(|e| {
            StoreError::StorageCorrupt(format!("repositories_json projet {proj_s} corrompu : {e}"))
        })?;
        let matching_path = repos.iter().find_map(|item| {
            if item.get("repo_id").and_then(Value::as_str) == Some(repo_id) {
                item.get("root_path")
                    .and_then(Value::as_str)
                    .map(PathBuf::from)
            } else {
                None
            }
        });
        let Some(root_path) = matching_path else {
            continue;
        };
        if !project_row_visible(Some(pid), proj_filter, allowed) {
            continue;
        }
        return Ok(Ok(root_path));
    }

    Ok(Err(not_found_projection("Dépôt introuvable ou masqué")))
}

const WORKSPACE_DIFF_MAX_STDOUT_BYTES: usize = 512 * 1024;
const WORKSPACE_DIFF_MAX_STDERR_BYTES: usize = 16 * 1024;
const WORKSPACE_DIFF_TIMEOUT: Duration = Duration::from_secs(10);
const WORKSPACE_DIFF_CHILD_GRACE: Duration = Duration::from_secs(2);
const WORKSPACE_DIFF_DIAGNOSTIC_MAX_CHARS: usize = 512;

#[derive(Debug, PartialEq, Eq)]
enum GitDiffFailure {
    Unavailable(String),
    MissingRef(String),
    Failed(String),
    Timeout,
}

fn git_diff_failure_to_ipc_error(err: GitDiffFailure) -> IpcError {
    match err {
        GitDiffFailure::Timeout => IpcError::from_reason(
            ReasonCode::LocalResourceExhausted,
            "Inspection diff Git expirée (timeout)",
        ),
        GitDiffFailure::MissingRef(diag) => IpcError::from_reason(
            ReasonCode::SourceMissing,
            format!("Référence ou objet Git introuvable : {diag}"),
        ),
        GitDiffFailure::Unavailable(diag) => IpcError::from_reason(
            ReasonCode::GitVersionUnsupported,
            format!("Exécution Git impossible pour GetWorkspaceDiff : {diag}"),
        ),
        GitDiffFailure::Failed(diag) => IpcError::new(
            ErrorCode::InternalFailure,
            None,
            format!("Échec de l'inspection diff Git : {diag}"),
            RetryClass::Never,
        ),
    }
}

async fn is_git_repository_root(root: &Path) -> bool {
    if tokio::fs::try_exists(root.join(".git"))
        .await
        .unwrap_or(false)
    {
        return true;
    }
    tokio::fs::try_exists(root.join("HEAD"))
        .await
        .unwrap_or(false)
        && tokio::fs::try_exists(root.join("objects"))
            .await
            .unwrap_or(false)
        && tokio::fs::try_exists(root.join("refs"))
            .await
            .unwrap_or(false)
}

async fn collect_readonly_git_diff_with_timeout(
    root: &Path,
    base_ref: Option<&str>,
    target_ref: Option<&str>,
    path_filters: &[String],
    timeout: Duration,
) -> Result<(Vec<(usize, WorkspaceDiffEntry)>, Vec<String>, bool), GitDiffFailure> {
    let mut args = vec![
        String::from("--no-replace-objects"),
        String::from("-c"),
        String::from("core.fsmonitor=false"),
        String::from("-c"),
        String::from("core.quotepath=false"),
        String::from("-c"),
        String::from("protocol.allow=never"),
        String::from("diff"),
        String::from("--no-color"),
        String::from("--no-ext-diff"),
        String::from("--no-textconv"),
        String::from("--unified=3"),
    ];
    match (base_ref, target_ref) {
        (Some(base), Some(target)) => {
            args.push(base.to_owned());
            args.push(target.to_owned());
        }
        (Some(base), None) => args.push(base.to_owned()),
        (None, Some(target)) => {
            args.push(String::from("HEAD"));
            args.push(target.to_owned());
        }
        (None, None) => args.push(String::from("HEAD")),
    }
    args.push(String::from("--"));
    for p in path_filters {
        args.push(p.clone());
    }

    let (output_bytes, truncated) =
        run_readonly_git_stdout_with_timeout(root, &args, WORKSPACE_DIFF_MAX_STDOUT_BYTES, timeout)
            .await?;
    let text = String::from_utf8_lossy(&output_bytes);
    let (entries, lines) = parse_unified_diff(&text);
    Ok((entries, lines, truncated))
}

async fn drain_bounded_stderr(mut stderr: tokio::process::ChildStderr, cap: usize) -> Vec<u8> {
    let mut kept = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        match stderr.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let room = cap.saturating_sub(kept.len());
                if room > 0
                    && let Some(slice) = chunk.get(..n.min(room))
                {
                    kept.extend_from_slice(slice);
                }
            }
        }
    }
    kept
}

fn exited_with_sigpipe(status: std::process::ExitStatus) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status.signal() == Some(13) || status.code() == Some(141)
    }
    #[cfg(not(unix))]
    {
        let _ = status;
        false
    }
}

fn is_missing_git_ref_diagnostic(diag: &str) -> bool {
    let lower = diag.to_ascii_lowercase();
    [
        "bad revision",
        "unknown revision",
        "not a valid object name",
        "ambiguous argument",
        "invalid object name",
        "bad object",
        "unknown object",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

#[expect(
    clippy::too_many_lines,
    reason = "Exécution Git bornée avec capture stdout, drain stderr borné, timeout et rédaction"
)]
async fn run_readonly_git_stdout_with_timeout(
    root: &Path,
    args: &[String],
    max_bytes: usize,
    timeout: Duration,
) -> Result<(Vec<u8>, bool), GitDiffFailure> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.current_dir(root)
        .args(args)
        .env_clear()
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for key in ["PATH", "TMPDIR", "TEMP", "TMP"] {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }
    let mut child = cmd
        .spawn()
        .map_err(|err| GitDiffFailure::Unavailable(err.kind().to_string()))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| GitDiffFailure::Failed(String::from("sortie stdout Git indisponible")))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| GitDiffFailure::Failed(String::from("sortie stderr Git indisponible")))?;
    let mut stderr_task = tokio::spawn(drain_bounded_stderr(
        stderr,
        WORKSPACE_DIFF_MAX_STDERR_BYTES,
    ));

    let probe_limit = max_bytes.saturating_add(1);
    let read_res = tokio::time::timeout(timeout, async {
        let mut buf = Vec::new();
        let mut chunk = [0_u8; 8192];
        loop {
            let n = stdout.read(&mut chunk).await.map_err(|err| {
                GitDiffFailure::Failed(format!("lecture stdout Git : {}", err.kind()))
            })?;
            if n == 0 {
                break;
            }
            let remaining = probe_limit.saturating_sub(buf.len());
            if let Some(slice) = chunk.get(..n.min(remaining)) {
                buf.extend_from_slice(slice);
            }
            if buf.len() >= probe_limit {
                break;
            }
        }
        drop(stdout);
        let truncated = buf.len() > max_bytes;
        if truncated {
            buf.truncate(max_bytes);
        }
        Ok::<(Vec<u8>, bool), GitDiffFailure>((buf, truncated))
    })
    .await;

    let (buf, truncated) = match read_res {
        Ok(Ok(pair)) => pair,
        Ok(Err(err)) => {
            let _ = child.kill().await;
            let _ = tokio::time::timeout(WORKSPACE_DIFF_CHILD_GRACE, child.wait()).await;
            stderr_task.abort();
            return Err(err);
        }
        Err(_) => {
            let _ = child.kill().await;
            let _ = tokio::time::timeout(WORKSPACE_DIFF_CHILD_GRACE, child.wait()).await;
            stderr_task.abort();
            return Err(GitDiffFailure::Timeout);
        }
    };

    let status = match tokio::time::timeout(WORKSPACE_DIFF_CHILD_GRACE, child.wait()).await {
        Ok(Ok(status)) => status,
        Ok(Err(err)) => {
            stderr_task.abort();
            return Err(GitDiffFailure::Failed(format!(
                "attente processus Git : {}",
                err.kind()
            )));
        }
        Err(_) => {
            let _ = child.kill().await;
            let _ = tokio::time::timeout(WORKSPACE_DIFF_CHILD_GRACE, child.wait()).await;
            stderr_task.abort();
            return Err(GitDiffFailure::Timeout);
        }
    };

    let stderr_bytes = if let Ok(Ok(bytes)) =
        tokio::time::timeout(WORKSPACE_DIFF_CHILD_GRACE, &mut stderr_task).await
    {
        bytes
    } else {
        stderr_task.abort();
        Vec::new()
    };
    let diag = redact_git_diagnostic(&stderr_bytes);

    if status.success() || (truncated && exited_with_sigpipe(status) && diag.is_empty()) {
        return Ok((buf, truncated));
    }

    let detail = if diag.is_empty() {
        format!("git diff terminé avec statut {status}")
    } else {
        diag
    };
    if is_missing_git_ref_diagnostic(&detail) {
        Err(GitDiffFailure::MissingRef(detail))
    } else {
        Err(GitDiffFailure::Failed(detail))
    }
}

fn redact_git_diagnostic(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    let step1 = redact_pem_blocks(&text);
    let step2 = redact_url_credentials(&step1);
    let step3 = redact_prefixed_tokens(&step2);
    let step4 = redact_inline_kv_secrets(&step3);

    let mut clean = String::with_capacity(step4.len().min(WORKSPACE_DIFF_DIAGNOSTIC_MAX_CHARS + 4));
    let mut prev_space = true;
    for ch in step4.chars() {
        let mapped = if ch.is_control() || ch.is_whitespace() {
            ' '
        } else {
            ch
        };
        if mapped == ' ' {
            if !prev_space {
                clean.push(' ');
                prev_space = true;
            }
        } else {
            clean.push(mapped);
            prev_space = false;
        }
    }
    let trimmed = clean.trim();
    let mut out = String::new();
    for (count, ch) in trimmed.chars().enumerate() {
        if count >= WORKSPACE_DIFF_DIAGNOSTIC_MAX_CHARS {
            out.push_str("...");
            break;
        }
        out.push(ch);
    }
    out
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

fn starts_with_sensitive_kv_assignment(slice: &str) -> bool {
    let key_len = slice
        .char_indices()
        .take_while(|(_, c)| c.is_ascii_alphanumeric() || matches!(*c, '_' | '-'))
        .last()
        .map_or(0, |(idx, c)| idx + c.len_utf8());
    key_len > 0
        && slice.get(key_len..key_len + 1) == Some("=")
        && slice.get(..key_len).is_some_and(is_sensitive_kv_key)
}

fn redact_prefixed_tokens(input: &str) -> String {
    const PREFIXES: [&str; 16] = [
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
        "secret_",
        "ntn_",
        "ya29.",
        "AIza",
        "eyJ",
    ];
    let mut out = String::with_capacity(input.len());
    let mut i = 0_usize;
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
            if prev_ok && !starts_with_sensitive_kv_assignment(slice) {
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

fn redact_inline_kv_secrets(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0_usize;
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

fn unquote_git_c_string(quoted: &str) -> Option<(String, &str)> {
    let rest = quoted.strip_prefix('"')?;
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0_usize;
    while i < bytes.len() {
        let b = *bytes.get(i)?;
        if b == b'"' {
            let decoded = String::from_utf8_lossy(&out).into_owned();
            return Some((decoded, rest.get(i + 1..)?));
        }
        if b != b'\\' {
            out.push(b);
            i += 1;
            continue;
        }
        i += 1;
        let esc = *bytes.get(i)?;
        match esc {
            b'a' => out.push(0x07),
            b'b' => out.push(0x08),
            b't' => out.push(b'\t'),
            b'n' => out.push(b'\n'),
            b'v' => out.push(0x0b),
            b'f' => out.push(0x0c),
            b'r' => out.push(b'\r'),
            b'"' => out.push(b'"'),
            b'\\' => out.push(b'\\'),
            b'0'..=b'7' => {
                let d0 = esc - b'0';
                let d1 = *bytes.get(i + 1)?;
                let d2 = *bytes.get(i + 2)?;
                if !(b'0'..=b'7').contains(&d1) || !(b'0'..=b'7').contains(&d2) {
                    return None;
                }
                let val = (d0 << 6) | ((d1 - b'0') << 3) | (d2 - b'0');
                out.push(val);
                i += 2;
            }
            other => out.push(other),
        }
        i += 1;
    }
    None
}

fn decode_git_path_token(raw: &str) -> String {
    if raw.starts_with('"')
        && let Some((decoded, "")) = unquote_git_c_string(raw)
    {
        return decoded;
    }
    raw.to_owned()
}

fn strip_diff_side_prefix(path: &str, prefix: &str) -> String {
    path.strip_prefix(prefix).unwrap_or(path).to_owned()
}

fn parse_diff_git_path(rest: &str) -> String {
    if rest.starts_with('"')
        && let Some((left_raw, after_left)) = unquote_git_c_string(rest)
    {
        let _ = left_raw;
        if let Some(right_part) = after_left.strip_prefix(' ') {
            let right_raw = decode_git_path_token(right_part.trim_end());
            return strip_diff_side_prefix(&right_raw, "b/");
        }
    }

    if let Some((_before_quote, right_quoted)) = rest.split_once(" \"b/") {
        let candidate = format!("\"b/{}", right_quoted.trim_end());
        let right_raw = decode_git_path_token(&candidate);
        return strip_diff_side_prefix(&right_raw, "b/");
    }

    if let Some(after_a) = rest.strip_prefix("a/") {
        for (idx, _) in after_a.match_indices(" b/") {
            if let (Some(left), Some(right)) = (after_a.get(..idx), after_a.get(idx + 3..))
                && left == right
            {
                return right.to_owned();
            }
        }
        if let Some((_, right)) = after_a.split_once(" b/") {
            return right.to_owned();
        }
        return after_a.to_owned();
    }

    rest.split(" b/").nth(1).unwrap_or(rest).to_owned()
}

fn parse_unified_diff(text: &str) -> (Vec<(usize, WorkspaceDiffEntry)>, Vec<String>) {
    let mut entries: Vec<(usize, WorkspaceDiffEntry)> = Vec::new();
    let mut all_lines: Vec<String> = Vec::new();
    let mut current: Option<(usize, WorkspaceDiffEntry)> = None;

    for raw_line in text.lines() {
        let line_idx = all_lines.len();
        let line = raw_line.to_owned();
        all_lines.push(line.clone());
        if let Some(rest) = raw_line.strip_prefix("diff --git ") {
            if let Some(prev) = current.take() {
                entries.push(prev);
            }
            let path = parse_diff_git_path(rest);
            current = Some((
                line_idx,
                WorkspaceDiffEntry {
                    path,
                    change_kind: String::from("modified"),
                    old_digest: None,
                    new_digest: None,
                    hunks: vec![line],
                },
            ));
            continue;
        }
        if let Some((_, entry)) = current.as_mut() {
            if raw_line.starts_with("new file mode ") {
                entry.change_kind = String::from("added");
            } else if raw_line.starts_with("deleted file mode ") {
                entry.change_kind = String::from("deleted");
            } else if raw_line.starts_with("rename from ") {
                entry.change_kind = String::from("renamed");
            } else if let Some(target_raw) = raw_line.strip_prefix("rename to ") {
                entry.change_kind = String::from("renamed");
                entry.path = decode_git_path_token(target_raw);
            }
            entry.hunks.push(line);
        }
    }
    if let Some(last) = current.take() {
        entries.push(last);
    }
    (entries, all_lines)
}

// ---------------------------------------------------------------------------
// 13. GetSnapshot
// ---------------------------------------------------------------------------

async fn query_get_snapshot(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: GetSnapshotQuery = decode_query_payload(query)?;
    if input.snapshot_id.trim().is_empty() {
        return Err(invalid_projection());
    }
    let store = Arc::clone(&state.store);
    let proj_filter = query.project_id;
    let allowed = session.allowed_projects.clone();
    let snap_id = input.snapshot_id;

    let snapshot = tokio::task::spawn_blocking(move || {
        read_snapshot_projection_ipc(&store, move |conn| {
            read_snapshot_projection_conn(conn, &snap_id, proj_filter, allowed.as_ref())
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Tâche GetSnapshot interrompue", None))?;

    query_projection_response(query.request_id, unwrap_snapshot_ipc(snapshot)?)
}

fn parse_source_snapshot_kind(raw: &str) -> Result<SourceSnapshotKind, StoreError> {
    match raw {
        "git_snapshot" => Ok(SourceSnapshotKind::GitSnapshot),
        "resource_snapshot" => Ok(SourceSnapshotKind::ResourceSnapshot),
        "file_snapshot" => Ok(SourceSnapshotKind::FileSnapshot),
        "registry_version" => Ok(SourceSnapshotKind::RegistryVersion),
        other => Err(StoreError::InvariantViolation(format!(
            "source_kind inconnu : '{other}'"
        ))),
    }
}

fn parse_snapshot_consistency(raw: &str) -> Result<SnapshotConsistency, StoreError> {
    match raw {
        "git_tree_coherent" => Ok(SnapshotConsistency::GitTreeCoherent),
        "atomic_fs_coherent" => Ok(SnapshotConsistency::AtomicFsCoherent),
        "immutable_version_coherent" => Ok(SnapshotConsistency::ImmutableVersionCoherent),
        "unverified" => Ok(SnapshotConsistency::Unverified),
        "inconsistent" => Ok(SnapshotConsistency::Inconsistent),
        other => Err(StoreError::InvariantViolation(format!(
            "consistency snapshot inconnue : '{other}'"
        ))),
    }
}

fn read_snapshot_projection_conn(
    conn: &Connection,
    snapshot_id: &str,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Result<SourceSnapshotProjection, IpcError>, StoreError> {
    #[expect(clippy::type_complexity, reason = "Tuple SQLite source_snapshots")]
    let row: Option<(
        String,
        String,
        String,
        String,
        String,
        i64,
        String,
        Option<String>,
        i64,
        i64,
        i64,
        Option<i64>,
        String,
    )> = conn
        .query_row(
            "SELECT snapshot_id, project_id, source_kind, source_ref, content_digest,
                    generation, consistency, manifest_object_hash, policy_revision,
                    revision, observed_at_ms, retained_until_ms, state
             FROM source_snapshots
             WHERE snapshot_id = ?1",
            [snapshot_id],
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
                ))
            },
        )
        .optional()?;
    let Some((
        id,
        proj_s,
        source_kind_s,
        source_ref,
        digest_s,
        generation,
        consistency_s,
        manifest_obj_opt,
        policy_rev,
        rev,
        observed_at_ms,
        retained_until_ms,
        state,
    )) = row
    else {
        return Ok(Err(not_found_projection(
            "Snapshot source introuvable ou masqué",
        )));
    };
    let project_id = proj_s.parse::<ProjectId>()?;
    if let Err(ipc) = enforce_query_entity_project(
        proj_filter,
        allowed,
        Some(project_id),
        "Snapshot source introuvable ou masqué",
    ) {
        return Ok(Err(ipc));
    }
    let content_digest = digest_s.parse::<Sha256Digest>()?;
    let manifest_object_hash = manifest_obj_opt
        .as_deref()
        .map(str::parse::<Sha256Digest>)
        .transpose()?;
    Ok(Ok(SourceSnapshotProjection {
        snapshot_id: id,
        project_id,
        source_kind: parse_source_snapshot_kind(&source_kind_s)?,
        source_ref,
        content_digest,
        generation: u64::try_from(generation).unwrap_or(1).max(1),
        consistency: parse_snapshot_consistency(&consistency_s)?,
        manifest_object_hash,
        policy_revision: u64::try_from(policy_rev).unwrap_or(0),
        revision: u64::try_from(rev).unwrap_or(0),
        observed_at_ms,
        retained_until_ms,
        state,
    }))
}

// ---------------------------------------------------------------------------
// 14 & 15. GetContextManifest & CompareContexts
// ---------------------------------------------------------------------------

async fn query_get_context_manifest(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: GetContextManifestQuery = decode_query_payload(query)?;
    if input.manifest_id.is_none() && input.session_id.is_none() && input.invocation_id.is_none() {
        return Err(invalid_projection());
    }
    let store = Arc::clone(&state.store);
    let proj_filter = query.project_id;
    let allowed = session.allowed_projects.clone();
    let now_ms = state.store.config().clock.now_ms();

    let snapshot = tokio::task::spawn_blocking(move || {
        read_snapshot_projection_ipc(&store, move |conn| {
            read_context_manifest_projection_conn(
                conn,
                &input,
                proj_filter,
                allowed.as_ref(),
                now_ms,
            )
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Tâche GetContextManifest interrompue", None))?;

    query_projection_response(query.request_id, unwrap_snapshot_ipc(snapshot)?)
}

fn resolve_target_manifest_id_conn(
    conn: &Connection,
    input: &GetContextManifestQuery,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Result<ManifestId, IpcError>, StoreError> {
    let mut target_manifest = input.manifest_id;

    if let Some(sid) = input.session_id {
        let sess_row: Option<(Option<String>, Option<String>)> = conn
            .query_row(
                "SELECT s.head_manifest_id, a.project_id
                 FROM sessions s
                 JOIN agents a ON a.agent_id = s.agent_id
                 WHERE s.session_id = ?1",
                [sid.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((head_opt, proj_opt)) = sess_row else {
            return Ok(Err(not_found_projection("Session introuvable ou masquée")));
        };
        if let Err(ipc) = enforce_query_entity_project(
            proj_filter,
            allowed,
            parse_opt_project_id(proj_opt.as_deref())?,
            "Session introuvable ou masquée",
        ) {
            return Ok(Err(ipc));
        }
        let Some(head_s) = head_opt else {
            return Ok(Err(not_found_projection(
                "Session sans manifeste de contexte",
            )));
        };
        let head_id: ManifestId = head_s.parse()?;
        if let Some(explicit) = target_manifest
            && explicit != head_id
        {
            return Ok(Err(not_found_projection(
                "Le manifeste demandé ne correspond pas à la session",
            )));
        }
        target_manifest = Some(head_id);
    }

    if let Some(inv_id) = input.invocation_id {
        let inv_row: Option<(String, String, Option<String>)> = conn
            .query_row(
                "SELECT i.context_manifest_id, i.session_id, a.project_id
                 FROM invocations i
                 JOIN agents a ON a.agent_id = i.agent_id
                 WHERE i.invocation_id = ?1",
                [inv_id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((inv_manifest_s, inv_session_s, proj_opt)) = inv_row else {
            return Ok(Err(not_found_projection(
                "Invocation introuvable ou masquée",
            )));
        };
        if let Err(ipc) = enforce_query_entity_project(
            proj_filter,
            allowed,
            parse_opt_project_id(proj_opt.as_deref())?,
            "Invocation introuvable ou masquée",
        ) {
            return Ok(Err(ipc));
        }
        if let Some(expected_sid) = input.session_id
            && expected_sid.to_string() != inv_session_s
        {
            return Ok(Err(not_found_projection(
                "L'invocation n'appartient pas à cette session",
            )));
        }
        let inv_man_id: ManifestId = inv_manifest_s.parse()?;
        if let Some(explicit) = target_manifest
            && explicit != inv_man_id
        {
            return Ok(Err(not_found_projection(
                "Le manifeste demandé ne correspond pas à l'invocation",
            )));
        }
        target_manifest = Some(inv_man_id);
    }

    Ok(target_manifest.ok_or_else(invalid_projection))
}

type ManifestRow = (
    String,
    String,
    Option<String>,
    i64,
    String,
    i64,
    Option<String>,
    i64,
    Option<String>,
);

fn build_manifest_projection_from_row(
    conn: &Connection,
    row: ManifestRow,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    now_ms: TimestampMs,
) -> Result<Result<ContextManifestProjection, IpcError>, StoreError> {
    let (
        m_id,
        session_id,
        parent_manifest_id,
        base_rev,
        content_hash_s,
        schema_ver,
        obj_state_opt,
        created_at_ms,
        proj_opt,
    ) = row;
    let project_id = parse_opt_project_id(proj_opt.as_deref())?;
    if let Err(ipc) = enforce_query_entity_project(
        proj_filter,
        allowed,
        project_id,
        "Manifeste de contexte introuvable ou masqué",
    ) {
        return Ok(Err(ipc));
    }
    let availability = match obj_state_opt.as_deref() {
        Some("live") => "available",
        Some("tombstone") => "purged",
        _ => "unavailable",
    };
    let transmitted: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM model_call_manifests WHERE context_manifest_id = ?1)",
        [&m_id],
        |r| r.get(0),
    )?;
    let transmission_state = if transmitted {
        "transmitted"
    } else {
        "not_transmitted"
    };
    let mut dec_stmt = conn.prepare(
        "SELECT decision_id FROM domain_decisions
         WHERE decision_kind = 'declassification'
           AND verdict = 'approved'
           AND project_id IS ?1
           AND json_valid(payload_json)
           AND CAST(json_extract(payload_json, '$.valid_until_ms') AS INTEGER) > ?2
           AND (subject_id = ?3 OR json_extract(payload_json, '$.content_digest') = ?4)
         ORDER BY created_at_ms ASC",
    )?;
    let proj_s = project_id.map(|p| p.to_string());
    let declassification_refs: Vec<String> = dec_stmt
        .query_map(
            rusqlite::params![proj_s, now_ms.as_i64(), m_id, content_hash_s],
            |r| r.get(0),
        )?
        .collect::<Result<_, _>>()?;
    let entry_count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM session_entries WHERE session_id = ?1 AND entry_seq <= ?2",
        rusqlite::params![session_id, base_rev],
        |r| r.get(0),
    )?;
    Ok(Ok(ContextManifestProjection {
        manifest_id: m_id,
        session_id,
        parent_manifest_id,
        base_session_revision: u64::try_from(base_rev).unwrap_or(0),
        content_hash: content_hash_s.parse()?,
        schema_version: u32::try_from(schema_ver).unwrap_or(1),
        availability: String::from(availability),
        transmission_state: String::from(transmission_state),
        selection: format!("session_entries_up_to_seq:{base_rev};count={entry_count}"),
        declassification_refs,
        created_at_ms,
    }))
}

fn read_context_manifest_projection_conn(
    conn: &Connection,
    input: &GetContextManifestQuery,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    now_ms: TimestampMs,
) -> Result<Result<ContextManifestProjection, IpcError>, StoreError> {
    let manifest_id = match resolve_target_manifest_id_conn(conn, input, proj_filter, allowed)? {
        Ok(id) => id,
        Err(ipc) => return Ok(Err(ipc)),
    };
    let row: Option<ManifestRow> = conn
        .query_row(
            "SELECT m.manifest_id, m.session_id, m.parent_manifest_id, m.base_session_revision,
                    m.content_hash, m.schema_version, o.state, m.created_at_ms, a.project_id
             FROM context_manifests m
             JOIN sessions s ON s.session_id = m.session_id
             JOIN agents a ON a.agent_id = s.agent_id
             LEFT JOIN object_records o ON o.object_hash = m.content_hash
             WHERE m.manifest_id = ?1",
            [manifest_id.to_string()],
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
    let Some(row) = row else {
        return Ok(Err(not_found_projection(
            "Manifeste de contexte introuvable ou masqué",
        )));
    };
    build_manifest_projection_from_row(conn, row, proj_filter, allowed, now_ms)
}

async fn query_compare_contexts(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: CompareContextsQuery = decode_query_payload(query)?;
    let (offset, limit) = parse_page_params(
        input.page_size,
        input.opaque_cursor.as_deref(),
        DEFAULT_PAGE_SIZE,
    )?;
    let store = Arc::clone(&state.store);
    let proj_filter = query.project_id;
    let allowed = session.allowed_projects.clone();

    let snapshot = tokio::task::spawn_blocking(move || {
        read_snapshot_projection_ipc(&store, move |conn| {
            read_compare_contexts_conn(conn, &input, proj_filter, allowed.as_ref(), offset, limit)
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Tâche CompareContexts interrompue", None))?;

    query_projection_response(query.request_id, unwrap_snapshot_ipc(snapshot)?)
}

struct ManifestProjectAvailability {
    project_id: Option<ProjectId>,
    session_id: String,
    content_hash: String,
    base_rev: i64,
    object_state: String,
    schema_ver: u32,
}

fn read_manifest_project_and_availability(
    conn: &Connection,
    manifest_id: ManifestId,
) -> Result<Option<ManifestProjectAvailability>, StoreError> {
    let row: Option<(Option<String>, String, String, i64, String, i64)> = conn
        .query_row(
            "SELECT a.project_id, m.session_id, m.content_hash, m.base_session_revision,
                    COALESCE(o.state, 'unavailable'), m.schema_version
             FROM context_manifests m
             JOIN sessions s ON s.session_id = m.session_id
             JOIN agents a ON a.agent_id = s.agent_id
             LEFT JOIN object_records o ON o.object_hash = m.content_hash
             WHERE m.manifest_id = ?1",
            [manifest_id.to_string()],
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
    row.map(
        |(proj_s, session_id, hash_s, base_rev, obj_state, schema_ver)| {
            Ok(ManifestProjectAvailability {
                project_id: parse_opt_project_id(proj_s.as_deref())?,
                session_id,
                content_hash: hash_s,
                base_rev,
                object_state: obj_state,
                schema_ver: u32::try_from(schema_ver).unwrap_or(1),
            })
        },
    )
    .transpose()
}

fn collect_manifest_ancestors_conn(
    conn: &Connection,
    start: ManifestId,
) -> Result<Vec<ManifestId>, StoreError> {
    let mut chain = Vec::new();
    let mut visited = HashSet::new();
    let mut current = Some(start);
    while let Some(mid) = current {
        if !visited.insert(mid) {
            return Err(StoreError::StorageCorrupt(format!(
                "cycle détecté dans parent_manifest_id pour '{mid}'"
            )));
        }
        chain.push(mid);
        let parent_opt: Option<Option<String>> = conn
            .query_row(
                "SELECT parent_manifest_id FROM context_manifests WHERE manifest_id = ?1",
                [mid.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        let Some(Some(parent_s)) = parent_opt else {
            break;
        };
        current = Some(parent_s.parse::<ManifestId>()?);
    }
    Ok(chain)
}

fn compute_ancestry_in_snapshot_conn(
    conn: &Connection,
    left_id: ManifestId,
    left_session: &str,
    right_id: ManifestId,
    right_session: &str,
) -> Result<ContextAncestryRelation, StoreError> {
    if left_id == right_id {
        return Ok(ContextAncestryRelation::Identical);
    }
    if left_session != right_session {
        return Ok(ContextAncestryRelation::DifferentSessions);
    }
    let left_chain = collect_manifest_ancestors_conn(conn, left_id)?;
    let right_chain = collect_manifest_ancestors_conn(conn, right_id)?;
    if right_chain.contains(&left_id) {
        Ok(ContextAncestryRelation::LeftAncestorOfRight)
    } else if left_chain.contains(&right_id) {
        Ok(ContextAncestryRelation::RightAncestorOfLeft)
    } else {
        Ok(ContextAncestryRelation::Divergent)
    }
}

fn build_compare_context_entries(
    left_digest: Sha256Digest,
    right_digest: Sha256Digest,
    left_rev: i64,
    right_rev: i64,
    left_schema: u32,
    right_schema: u32,
    ancestry_summary: &str,
) -> Vec<ContextDiffEntry> {
    vec![
        ContextDiffEntry {
            section: String::from("content"),
            change_kind: String::from(if left_digest == right_digest {
                "unchanged"
            } else {
                "modified"
            }),
            left_digest: Some(left_digest),
            right_digest: Some(right_digest),
            summary: format!("généalogie: {ancestry_summary}"),
        },
        ContextDiffEntry {
            section: String::from("session_revision"),
            change_kind: String::from(if left_rev == right_rev {
                "unchanged"
            } else {
                "modified"
            }),
            left_digest: None,
            right_digest: None,
            summary: format!(
                "base_session_revision: {left_rev} -> {right_rev}; schema: v{left_schema} -> v{right_schema}"
            ),
        },
    ]
}

fn read_compare_contexts_conn(
    conn: &Connection,
    input: &CompareContextsQuery,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    offset: usize,
    limit: usize,
) -> Result<Result<CompareContextsResponse, IpcError>, StoreError> {
    let Some(left) = read_manifest_project_and_availability(conn, input.left_manifest_id)? else {
        return Ok(Err(not_found_projection(
            "Manifeste de gauche introuvable ou masqué",
        )));
    };
    if let Err(ipc) = enforce_query_entity_project(
        proj_filter,
        allowed,
        left.project_id,
        "Manifeste de gauche introuvable ou masqué",
    ) {
        return Ok(Err(ipc));
    }

    let Some(right) = read_manifest_project_and_availability(conn, input.right_manifest_id)? else {
        return Ok(Err(not_found_projection(
            "Manifeste de droite introuvable ou masqué",
        )));
    };
    if let Err(ipc) = enforce_query_entity_project(
        proj_filter,
        allowed,
        right.project_id,
        "Manifeste de droite introuvable ou masqué",
    ) {
        return Ok(Err(ipc));
    }

    let left_digest: Sha256Digest = left.content_hash.parse()?;
    let right_digest: Sha256Digest = right.content_hash.parse()?;
    let mut missing_sections = Vec::new();
    if left.object_state != "live" {
        missing_sections.push(format!("left.content ({})", left.object_state));
    }
    if right.object_state != "live" {
        missing_sections.push(format!("right.content ({})", right.object_state));
    }

    let ancestry = compute_ancestry_in_snapshot_conn(
        conn,
        input.left_manifest_id,
        &left.session_id,
        input.right_manifest_id,
        &right.session_id,
    )?;
    let ancestry_summary = match ancestry {
        ContextAncestryRelation::Identical => "identique",
        ContextAncestryRelation::LeftAncestorOfRight => "gauche ancêtre de droite",
        ContextAncestryRelation::RightAncestorOfLeft => "droite ancêtre de gauche",
        ContextAncestryRelation::Divergent => "branches divergentes",
        ContextAncestryRelation::DifferentSessions => "sessions distinctes",
    };

    let entries_all = build_compare_context_entries(
        left_digest,
        right_digest,
        left.base_rev,
        right.base_rev,
        left.schema_ver,
        right.schema_ver,
        ancestry_summary,
    );
    let total = entries_all.len();
    let slice: Vec<ContextDiffEntry> = entries_all.into_iter().skip(offset).take(limit).collect();
    let truncated = offset.saturating_add(limit) < total;
    let next_cursor = truncated.then(|| format!("offset:{}", offset.saturating_add(limit)));

    Ok(Ok(CompareContextsResponse {
        left_manifest_id: input.left_manifest_id,
        right_manifest_id: input.right_manifest_id,
        entries: slice,
        missing_sections,
        truncated,
        next_cursor,
    }))
}

// ---------------------------------------------------------------------------
// 16. SearchEvents
// ---------------------------------------------------------------------------

async fn query_search_events(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: SearchEventsQuery = decode_query_payload(query)?;
    let (offset, limit) = parse_page_params(
        input.page_size,
        input.opaque_cursor.as_deref(),
        DEFAULT_PAGE_SIZE,
    )?;
    if let (Some(after), Some(before)) = (input.after_sequence, input.before_sequence)
        && after.as_u64() >= before.as_u64()
    {
        return Err(invalid_projection());
    }
    let store = Arc::clone(&state.store);
    let proj_filter = query.project_id;
    let allowed = session.allowed_projects.clone();

    let snapshot = tokio::task::spawn_blocking(move || {
        read_snapshot_projection(&store, move |conn| {
            search_events_page_conn(conn, &input, proj_filter, allowed.as_ref(), offset, limit)
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Tâche SearchEvents interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}

fn search_events_page_conn(
    conn: &Connection,
    input: &SearchEventsQuery,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    offset: usize,
    limit: usize,
) -> Result<SearchEventsResponse, StoreError> {
    let daemon = read_daemon_row_conn(conn)?;
    let agg_str = input.aggregate_id.map(|id| id.to_string());
    let after_i64 = input
        .after_sequence
        .map(|s| i64::try_from(s.as_u64()).unwrap_or(i64::MAX));
    let before_i64 = input
        .before_sequence
        .map(|s| i64::try_from(s.as_u64()).unwrap_or(i64::MAX));
    let text_needle = input.query.as_deref().map(str::to_lowercase);

    let mut stmt = conn.prepare(
        "SELECT event_id, stream_id, sequence, event_type, schema_version, occurred_at_ms,
                recorded_at_ms, project_id, aggregate_id, aggregate_revision, actor_ref,
                correlation_id, causation_kind, causation_id, command_id, payload_hash,
                payload_json, sensitivity
         FROM events
         WHERE stream_id = ?1
           AND (?2 IS NULL OR event_type = ?2)
           AND (?3 IS NULL OR aggregate_id = ?3)
           AND (?4 IS NULL OR sequence > ?4)
           AND (?5 IS NULL OR sequence <= ?5)
         ORDER BY sequence DESC",
    )?;
    let mut rows = stmt.query(rusqlite::params![
        daemon.stream_id.to_string(),
        input.event_type,
        agg_str,
        after_i64,
        before_i64
    ])?;

    let mut matched = Vec::new();
    while let Some(r) = rows.next()? {
        let ev = row_to_event_envelope(r)?;
        if !project_row_visible(ev.project_id, proj_filter, allowed) {
            continue;
        }
        if let Some(ref needle) = text_needle {
            let haystack = format!(
                "{} {} {}",
                ev.event_type.to_lowercase(),
                ev.actor_ref.to_lowercase(),
                serde_json::to_string(&ev.payload)
                    .unwrap_or_default()
                    .to_lowercase()
            );
            if !haystack.contains(needle.as_str()) {
                continue;
            }
        }
        matched.push(ev);
    }

    let slice: Vec<EventEnvelope> = matched
        .into_iter()
        .skip(offset)
        .take(limit.saturating_add(1))
        .collect();
    let (items, next_cursor) = finalize_page(slice, offset, limit);
    Ok(SearchEventsResponse { items, next_cursor })
}

// ---------------------------------------------------------------------------
// 17. StopProcess (command)
// ---------------------------------------------------------------------------

struct ProcessTargetInfo {
    process_id: ProcessId,
    process_run_uuid: ProcessRunUuid,
    terminal_id: Option<TerminalId>,
    lease_id: Option<String>,
    lease_fence: Option<u64>,
    host_id: Option<String>,
    pid: Option<u32>,
    os_identity: Option<unleash_platform::OsProcessIdentity>,
    project_id: Option<ProjectId>,
    action_id: unleash_domain::ActionId,
}

fn validate_stop_process_target(
    cmd: &CommandEnvelope,
    cmd_project: ProjectId,
    payload: &StopProcessPayload,
    target: &ProcessTargetInfo,
) -> Result<(), IpcError> {
    let cid = cmd.command_id;
    if target.project_id != Some(cmd_project) {
        return Err(
            not_found_projection("Processus cible introuvable ou masqué").with_command_id(cid),
        );
    }
    if let Some(expected_term) = payload.terminal_id
        && target.terminal_id != Some(expected_term)
    {
        return Err(invalid_command_arg(
            cid,
            "StopProcess : terminal_id divergent pour ce processus",
        ));
    }
    if let Some(expected_run) = payload.process_run_uuid
        && target.process_run_uuid != expected_run
    {
        return Err(store_error_to_ipc_error(
            &StoreError::StaleFence {
                message: String::from("process_run_uuid divergent sur StopProcess"),
            },
            Some(cid),
        ));
    }
    if target.process_id.as_uuid() != cmd.aggregate_id
        && target.terminal_id.map(|t| t.as_uuid()) != Some(cmd.aggregate_id)
        && target.process_run_uuid.as_uuid() != cmd.aggregate_id
    {
        return Err(invalid_command_arg(
            cid,
            "StopProcess : aggregate_id doit identifier le processus, son terminal ou son process_run_uuid",
        ));
    }
    if let Some(expected_lease) = payload.lease_id
        && target.lease_id.as_deref() != Some(expected_lease.to_string().as_str())
    {
        return Err(store_error_to_ipc_error(
            &StoreError::StaleFence {
                message: String::from("lease_id divergent sur StopProcess"),
            },
            Some(cid),
        ));
    }
    if let Some(expected_fence) = payload.fence
        && target.lease_fence != Some(expected_fence)
    {
        return Err(store_error_to_ipc_error(
            &StoreError::StaleFence {
                message: String::from("fence divergent sur StopProcess"),
            },
            Some(cid),
        ));
    }
    if target.host_id.is_some() && target.lease_fence.is_none_or(|fence| fence == 0) {
        return Err(store_error_to_ipc_error(
            &StoreError::StaleFence {
                message: String::from(
                    "fence de bail actif requis pour signaler l'hôte de processus",
                ),
            },
            Some(cid),
        ));
    }
    Ok(())
}

fn validate_stop_process_inputs(
    cmd: &CommandEnvelope,
    payload: &StopProcessPayload,
) -> Result<ProjectId, IpcError> {
    let cid = cmd.command_id;
    let Some(cmd_project) = cmd.project_id else {
        return Err(invalid_command_arg(
            cid,
            "StopProcess requiert un project_id explicite",
        ));
    };
    if let Some(grace) = payload.grace_timeout_ms
        && grace > 3_600_000
    {
        return Err(invalid_command_arg(
            cid,
            "StopProcess : grace_timeout_ms dépasse 3600000 ms",
        ));
    }
    if payload.process_id.is_some_and(|p| p.as_uuid().is_nil())
        || payload.terminal_id.is_some_and(|t| t.as_uuid().is_nil())
        || payload
            .process_run_uuid
            .is_some_and(|r| r.as_uuid().is_nil())
        || (payload.process_id.is_none()
            && payload.terminal_id.is_none()
            && payload.process_run_uuid.is_none()
            && cmd.aggregate_id.is_nil())
    {
        return Err(invalid_command_arg(
            cid,
            "StopProcess : identifiant de processus, terminal ou process_run_uuid requis",
        ));
    }
    Ok(cmd_project)
}

async fn handle_stop_process_command(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let _wire_guard = acquire_wire_command_lock(&session.actor_id, cid).await;
    let payload: StopProcessPayload = decode_command_payload(cmd, "Payload StopProcess invalide")?;
    let wire_digest =
        match preflight_wire_command_blocking(&state.store, &session.actor_id, cmd, true).await? {
            WireCommandPreflight::Replay(replay) => return Ok(replay),
            WireCommandPreflight::Proceed(d) | WireCommandPreflight::ProceedExistingReceipt(d) => d,
        };
    let cmd_project = validate_stop_process_inputs(cmd, &payload)?;

    let store = Arc::clone(&state.store);
    let p_id_arg = payload.process_id;
    let t_id_arg = payload.terminal_id;
    let run_uuid_arg = payload.process_run_uuid;
    let aggregate_id = cmd.aggregate_id;
    let target = tokio::task::spawn_blocking(move || {
        store.read_snapshot(move |conn, _ctx| {
            resolve_stop_process_target_conn(conn, p_id_arg, t_id_arg, run_uuid_arg, aggregate_id)
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture cible StopProcess interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?
    .ok_or_else(|| {
        not_found_projection("Processus cible introuvable ou masqué").with_command_id(cid)
    })?;

    validate_stop_process_target(cmd, cmd_project, &payload, &target)?;

    let reason = payload
        .reason
        .unwrap_or_else(|| String::from("arrêt contrôlé demandé via IPC"));
    let req = StopProcessRequest {
        command_id: cmd.command_id,
        request_id: cmd.request_id,
        actor_id: session.actor_id.clone(),
        authority_generation: cmd.authority_generation,
        process_id: target.process_id,
        process_run_uuid: payload.process_run_uuid.unwrap_or(target.process_run_uuid),
        expected_revision: cmd.expected_revision,
        reason,
    };

    let store_exec = Arc::clone(&state.store);
    let commit = tokio::task::spawn_blocking(move || store_exec.stop_process(req))
        .await
        .map_err(|_| internal_ipc_error("Exécution StopProcess interrompue", Some(cid)))?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

    record_wire_sidecar_blocking(&state.store, &session.actor_id, cmd, wire_digest).await;

    if !commit.replayed {
        publish_committed_events_ordered(
            state,
            commit.receipt.event_cursor.stream_id,
            commit.receipt.event_cursor.sequence.as_u64(),
            1,
            &[],
        )
        .await;
        if let Some(host_id) = target.host_id
            && let Some(lease_fence) = target.lease_fence
        {
            signal_process_host_stop_if_present(
                state,
                host_id,
                target.process_id,
                target.process_run_uuid,
                target.action_id,
                target.pid,
                target.os_identity,
                lease_fence,
                wire_digest,
                cmd_project,
                payload.grace_timeout_ms == Some(0),
            )
            .await;
        }
    }
    Ok(commit.receipt)
}

fn resolve_stop_process_target_conn(
    conn: &Connection,
    process_id: Option<ProcessId>,
    terminal_id: Option<TerminalId>,
    run_uuid: Option<ProcessRunUuid>,
    aggregate_id: Uuid,
) -> Result<Option<ProcessTargetInfo>, StoreError> {
    struct StopProcessTargetRow {
        pid_s: String,
        pr_uuid_s: String,
        term_opt: Option<String>,
        lease_id: Option<String>,
        fence_opt: Option<i64>,
        host_id: Option<String>,
        os_pid_opt: Option<i64>,
        proj_opt: Option<String>,
        action_id_s: String,
        pgid_opt: Option<i64>,
        boot_id_opt: Option<String>,
        start_id_opt: Option<String>,
        backend_s: String,
        owner_uid_i64: i64,
    }

    let p_str = process_id.map(|p| p.to_string());
    let t_str = terminal_id.map(|t| t.to_string());
    let r_str = run_uuid.map(|u| u.to_string());
    let agg_str = aggregate_id.to_string();

    let use_agg = p_str.is_none() && t_str.is_none() && r_str.is_none();
    if use_agg && aggregate_id.is_nil() {
        return Ok(None);
    }
    let row = conn
        .query_row(
            "SELECT p.process_id, p.process_run_uuid, t.terminal_id, t.lease_id, l.fence,
                    p.host_id, p.pid, COALESCE(a.project_id, m.project_id), p.action_id,
                    p.pgid, p.boot_identity, p.start_identity, p.identity_backend, p.owner_uid
             FROM processes p
             JOIN actions a ON a.action_id = p.action_id
             LEFT JOIN terminal_sessions t ON t.process_id = p.process_id
             LEFT JOIN resource_leases l ON l.lease_id = t.lease_id
             LEFT JOIN missions m ON m.mission_id = t.mission_id
             WHERE (?1 IS NULL OR p.process_id = ?1)
               AND (?2 IS NULL OR t.terminal_id = ?2)
               AND (?3 IS NULL OR p.process_run_uuid = ?3)
               AND (?4 = 0 OR p.process_id = ?5 OR t.terminal_id = ?5 OR p.process_run_uuid = ?5)
             LIMIT 1",
            rusqlite::params![p_str, t_str, r_str, i64::from(use_agg), agg_str],
            |r| {
                Ok(StopProcessTargetRow {
                    pid_s: r.get(0)?,
                    pr_uuid_s: r.get(1)?,
                    term_opt: r.get(2)?,
                    lease_id: r.get(3)?,
                    fence_opt: r.get(4)?,
                    host_id: r.get(5)?,
                    os_pid_opt: r.get(6)?,
                    proj_opt: r.get(7)?,
                    action_id_s: r.get(8)?,
                    pgid_opt: r.get(9)?,
                    boot_id_opt: r.get(10)?,
                    start_id_opt: r.get(11)?,
                    backend_s: r.get(12)?,
                    owner_uid_i64: r.get(13)?,
                })
            },
        )
        .optional()?;

    let Some(target) = row else {
        return Ok(None);
    };
    let pid = target.os_pid_opt.and_then(|v| u32::try_from(v).ok());
    let os_identity = build_stop_target_os_identity(
        pid,
        target.pgid_opt,
        target.boot_id_opt.as_deref(),
        target.start_id_opt.as_deref(),
        &target.backend_s,
        target.owner_uid_i64,
    );
    Ok(Some(ProcessTargetInfo {
        process_id: target.pid_s.parse()?,
        process_run_uuid: target.pr_uuid_s.parse()?,
        terminal_id: target.term_opt.as_deref().map(str::parse).transpose()?,
        lease_id: target.lease_id,
        lease_fence: target.fence_opt.and_then(|v| u64::try_from(v).ok()),
        host_id: target.host_id,
        pid,
        os_identity,
        project_id: parse_opt_project_id(target.proj_opt.as_deref())?,
        action_id: target.action_id_s.parse()?,
    }))
}

fn build_stop_target_os_identity(
    os_pid: Option<u32>,
    pgid_opt: Option<i64>,
    boot_id_opt: Option<&str>,
    start_id_opt: Option<&str>,
    backend_s: &str,
    owner_uid_i64: i64,
) -> Option<unleash_platform::OsProcessIdentity> {
    let resolved_pid = os_pid.filter(|&p| p > 0)?;
    let group_id = pgid_opt
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&p| p > 0)?;
    let owner_uid = u32::try_from(owner_uid_i64).ok()?;
    let boot_identity = unleash_platform::BootIdentity::new(boot_id_opt?).ok()?;
    let start_identity = unleash_platform::StartIdentity::new(start_id_opt?).ok()?;
    let backend = match backend_s {
        "macos_proc_pidinfo" => unleash_platform::IdentityBackend::MacosProcPidinfo,
        "linux_procfs" => unleash_platform::IdentityBackend::LinuxProcfs,
        _ => return None,
    };
    Some(unleash_platform::OsProcessIdentity {
        pid: resolved_pid,
        pgid: group_id,
        owner_uid,
        boot_identity,
        start_identity,
        backend,
    })
}

fn collect_descendant_pids_from_pairs(root_pid: u32, pairs: &[(u32, u32)]) -> Vec<u32> {
    if root_pid == 0 {
        return Vec::new();
    }
    let mut children_by_ppid: std::collections::HashMap<u32, Vec<u32>> =
        std::collections::HashMap::new();
    for &(pid, ppid) in pairs {
        if pid != 0 && pid != ppid {
            children_by_ppid.entry(ppid).or_default().push(pid);
        }
    }
    let mut visited = std::collections::BTreeSet::new();
    let mut queue = std::collections::VecDeque::from([root_pid]);
    while let Some(parent) = queue.pop_front() {
        if let Some(children) = children_by_ppid.get(&parent) {
            for &child in children {
                if child != root_pid && visited.insert(child) {
                    queue.push_back(child);
                }
            }
        }
    }
    visited.into_iter().collect()
}

#[cfg(target_os = "linux")]
fn collect_descendant_pids(root_pid: u32) -> Vec<u32> {
    if root_pid == 0 {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut pairs = Vec::new();
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Some(rparen) = stat.rfind(')') else {
            continue;
        };
        let Some(after) = stat.get(rparen + 1..) else {
            continue;
        };
        if let Some(ppid_str) = after.split_whitespace().nth(1)
            && let Ok(ppid) = ppid_str.parse::<u32>()
        {
            pairs.push((pid, ppid));
        }
    }
    collect_descendant_pids_from_pairs(root_pid, &pairs)
}

#[cfg(not(target_os = "linux"))]
fn collect_descendant_pids(root_pid: u32) -> Vec<u32> {
    if root_pid == 0 {
        return Vec::new();
    }
    let ps_bin = if Path::new("/bin/ps").exists() {
        "/bin/ps"
    } else {
        "ps"
    };
    let mut cmd = std::process::Command::new(ps_bin);
    cmd.env_clear()
        .env("LC_ALL", "C")
        .args(["-axo", "pid=,ppid="])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(path) = std::env::var_os("PATH") {
        cmd.env("PATH", path);
    }
    let Ok(out) = cmd.output() else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut pairs = Vec::new();
    for line in stdout.lines() {
        let mut fields = line.split_whitespace();
        if let (Some(pid_s), Some(ppid_s)) = (fields.next(), fields.next())
            && let (Ok(pid), Ok(ppid)) = (pid_s.parse::<u32>(), ppid_s.parse::<u32>())
        {
            pairs.push((pid, ppid));
        }
    }
    collect_descendant_pids_from_pairs(root_pid, &pairs)
}

async fn persist_process_stop_observation(
    state: &Arc<DaemonRuntimeState>,
    process_id: ProcessId,
    process_run_uuid: ProcessRunUuid,
    project_id: ProjectId,
    observation: unleash_process_host::StopObservation,
) -> Option<String> {
    let store = Arc::clone(&state.store);
    let record_res = tokio::task::spawn_blocking(move || {
        let (direct_exit_code, direct_exit_signal) = observation
            .direct_exit
            .as_ref()
            .map_or((None, None), |e| (e.exit_code, e.exit_signal));
        store.record_process_stop_observation(
            unleash_store::security_recovery_ext::ProcessStopObservationInput {
                process_id,
                process_run_uuid,
                project_id,
                direct_exit_code,
                direct_exit_signal,
                direct_exit_observed: observation.direct_exit.is_some(),
                group_signaled: observation.group_signaled,
                remaining_group_pids: observation.remaining_group_pids,
                detached_or_unknown_descendants: observation.detached_or_unknown_descendants,
                confirmed_group_clear: observation.confirmed_group_clear,
                observation_note: observation.observation_note,
            },
        )
    })
    .await;
    match record_res {
        Ok(Ok(obs_commit)) => {
            publish_committed_events_ordered(
                state,
                obs_commit.event_cursor.stream_id,
                obs_commit.event_cursor.sequence.as_u64(),
                1,
                &[],
            )
            .await;
            None
        }
        Ok(Err(err)) => Some(format!("persistance observation StopProcess : {err}")),
        Err(join_err) => Some(format!(
            "tâche persistance observation StopProcess interrompue : {join_err}"
        )),
    }
}

struct HostStopFailure {
    auth_failed: bool,
    detail: String,
}

struct HostStopRequest<'a> {
    data_root: &'a Path,
    host_id: &'a str,
    process_run_uuid: ProcessRunUuid,
    authority: unleash_domain::AuthorityGeneration,
    epoch: unleash_domain::DaemonEpoch,
    lease_fence: u64,
    cmd_id: CommandId,
    action_id: unleash_domain::ActionId,
    os_pid: Option<u32>,
    command_digest: Sha256Digest,
    escalate_to_sigkill: bool,
}

fn call_host_stop_blocking(
    req: &HostStopRequest<'_>,
) -> Result<unleash_process_host::StopObservation, HostStopFailure> {
    let runtime_dir = req.data_root.join("process-hosts").join(req.host_id);
    let socket_path = runtime_dir.join(unleash_process_host::HOST_SOCKET_FILENAME);
    let secret_path = runtime_dir.join(unleash_process_host::CONTROL_SECRET_FILENAME);
    if !socket_path.exists() || !secret_path.exists() {
        return Err(HostStopFailure {
            auth_failed: socket_path.exists() && !secret_path.exists(),
            detail: format!(
                "canal hôte absent pour '{}' ({})",
                req.host_id,
                socket_path.display()
            ),
        });
    }
    let secret =
        unleash_process_host::load_control_secret(&secret_path).map_err(|e| HostStopFailure {
            auth_failed: matches!(
                e,
                unleash_process_host::ProcessHostError::AuthenticationFailed { .. }
            ),
            detail: format!("lecture secret hôte '{}': {e}", req.host_id),
        })?;
    let fence = unleash_domain::Fence::new(req.lease_fence);
    let mut client = unleash_process_host::HostClient::connect(
        &socket_path,
        req.process_run_uuid,
        req.authority,
        req.epoch,
        fence,
    )
    .map_err(|e| HostStopFailure {
        auth_failed: false,
        detail: format!("connexion hôte '{}': {e}", req.host_id),
    })?;
    let known_descendant_pids = req.os_pid.map(collect_descendant_pids).unwrap_or_default();
    let header = client.make_header(req.cmd_id, req.action_id, req.command_digest);
    let response = client
        .call(&unleash_process_host::HostRequest::Stop {
            header,
            secret: secret.expose_secret().to_owned(),
            escalate_to_sigkill: req.escalate_to_sigkill,
            known_descendant_pids,
        })
        .map_err(|e| HostStopFailure {
            auth_failed: false,
            detail: format!("appel Stop hôte '{}': {e}", req.host_id),
        })?;
    match response {
        unleash_process_host::HostResponse::StopObserved { observation } => Ok(observation),
        unleash_process_host::HostResponse::Error { error } => Err(HostStopFailure {
            auth_failed: error.code == unleash_protocol::ErrorCode::AuthenticationFailed,
            detail: format!(
                "rejet hôte '{}' ({:?}): {}",
                req.host_id, error.code, error.message
            ),
        }),
        other => Err(HostStopFailure {
            auth_failed: false,
            detail: format!("réponse inattendue de l'hôte '{}' : {other:?}", req.host_id),
        }),
    }
}

fn attempt_verified_fallback_kill(
    os_identity: Option<&unleash_platform::OsProcessIdentity>,
    escalate_to_sigkill: bool,
    failure: &mut HostStopFailure,
) {
    let Some(expected) = os_identity else {
        return;
    };
    let sig = if escalate_to_sigkill || failure.auth_failed {
        unleash_process_host::HostSignal::Kill
    } else {
        unleash_process_host::HostSignal::Term
    };
    match unleash_process_host::signal_verified_process_fallback(expected, sig) {
        Ok(true) => {
            let _ = write!(
                failure.detail,
                " ; kill de repli vérifié (pid={}, {:?}) exécuté",
                expected.pid, sig
            );
        }
        Ok(false) => {
            let _ = write!(
                failure.detail,
                " ; processus cible (pid={}) déjà terminé lors du contrôle OS",
                expected.pid
            );
        }
        Err(err) => {
            let _ = write!(failure.detail, " ; kill de repli vérifié refusé ({err})");
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Signalement hôte typé nécessitant identités process, bail, digest et délai d'escalade"
)]
async fn signal_process_host_stop_if_present(
    state: &Arc<DaemonRuntimeState>,
    host_id: String,
    process_id: ProcessId,
    process_run_uuid: ProcessRunUuid,
    action_id: unleash_domain::ActionId,
    os_pid: Option<u32>,
    os_identity: Option<unleash_platform::OsProcessIdentity>,
    lease_fence: u64,
    command_digest: Sha256Digest,
    project_id: ProjectId,
    escalate_to_sigkill: bool,
) {
    let data_root = state.store.config().data_root.clone();
    let authority = state.authority_generation;
    let epoch = state.daemon_epoch;
    let cmd_id = CommandId::from_uuid(state.store.config().id_generator.new_uuid());
    let host_for_log = host_id.clone();
    let res = tokio::task::spawn_blocking(move || {
        let mut outcome = call_host_stop_blocking(&HostStopRequest {
            data_root: &data_root,
            host_id: &host_id,
            process_run_uuid,
            authority,
            epoch,
            lease_fence,
            cmd_id,
            action_id,
            os_pid,
            command_digest,
            escalate_to_sigkill,
        });
        if let Err(ref mut failure) = outcome {
            attempt_verified_fallback_kill(os_identity.as_ref(), escalate_to_sigkill, failure);
        }
        outcome
    })
    .await;

    let err_failure = match res {
        Ok(Ok(observation)) => {
            let error = persist_process_stop_observation(
                state,
                process_id,
                process_run_uuid,
                project_id,
                observation,
            )
            .await;
            if error.is_none() {
                crate::terminal_lifecycle::retire_stopped_process(
                    state,
                    Some((process_id, process_run_uuid)),
                )
                .await;
            }
            error.map(|detail| HostStopFailure {
                auth_failed: false,
                detail,
            })
        }
        Ok(Err(failure)) => Some(failure),
        Err(join_err) => Some(HostStopFailure {
            auth_failed: false,
            detail: format!("tâche signalement hôte interrompue : {join_err}"),
        }),
    };
    if let Some(failure) = err_failure {
        record_process_host_stop_failure(state, process_id, &host_for_log, project_id, failure)
            .await;
    }
}

async fn record_process_host_stop_failure(
    state: &Arc<DaemonRuntimeState>,
    process_id: ProcessId,
    host_id: &str,
    project_id: ProjectId,
    failure: HostStopFailure,
) {
    tracing::warn!(
        process_id = %process_id,
        host_id = %host_id,
        auth_failed = failure.auth_failed,
        error = %failure.detail,
        "Échec du signalement StopProcess vers unleash-process-host"
    );
    let store = Arc::clone(&state.store);
    let severity = if failure.auth_failed {
        AlertSeverity::Blocking
    } else {
        AlertSeverity::Warning
    };
    let blocking = failure.auth_failed;
    let reason_code = if failure.auth_failed {
        String::from("HOST_AUTH_FAILED")
    } else {
        String::from("HOST_RPC_FAILED")
    };
    let title = if failure.auth_failed {
        String::from("Authentification canal process-host compromise sur StopProcess")
    } else {
        String::from("Signalement arrêt processus échoué")
    };
    match tokio::task::spawn_blocking(move || {
        store.record_alert(NewAlertSpec {
            alert_id: format!("stop-process-host-signal:{process_id}"),
            kind: String::from("process_host_signal_failed"),
            severity,
            blocking,
            project_id: Some(project_id),
            subject_kind: String::from("process"),
            subject_id: process_id.to_string(),
            title,
            summary: failure.detail,
            reason_code: Some(reason_code),
            evidence_ref: None,
            allowed_operations: vec![
                String::from("StopProcess"),
                String::from("ReconcileProcess"),
            ],
        })
    })
    .await
    {
        Ok(Ok(_)) => {}
        Ok(Err(err)) => tracing::error!(
            process_id = %process_id,
            error = %err,
            "Échec persistance alerte d'arrêt process-host"
        ),
        Err(err) => tracing::error!(
            process_id = %process_id,
            error = %err,
            "Join error persistance alerte d'arrêt process-host"
        ),
    }
}

// ---------------------------------------------------------------------------
// 18. RetireWorktree (command)
// ---------------------------------------------------------------------------

async fn preflight_retire_worktree(
    state: &DaemonRuntimeState,
    cid: CommandId,
    cmd_project: ProjectId,
    worktree_id: WorktreeId,
    client_path: Option<&str>,
) -> Result<(String, String), IpcError> {
    let store_read = Arc::clone(&state.store);
    let wt_str = worktree_id.to_string();
    let wt_meta_opt =
        tokio::task::spawn_blocking(move || {
            store_read.read_snapshot(move |conn, _ctx| {
                conn.query_row(
                "SELECT project_id, canonical_path, state FROM worktrees WHERE worktree_id = ?1",
                [&wt_str],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
            )
            .optional()
            .map_err(StoreError::from_rusqlite)
            })
        })
        .await
        .map_err(|_| internal_ipc_error("Lecture worktree RetireWorktree interrompue", Some(cid)))?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

    let Some((wt_proj_s, wt_canonical_path, wt_state)) = wt_meta_opt else {
        return Err(
            not_found_projection("Worktree cible introuvable ou masqué").with_command_id(cid)
        );
    };
    let wt_proj: ProjectId = wt_proj_s
        .parse()
        .map_err(|e: unleash_domain::IdValidationError| invalid_command_arg(cid, &e.to_string()))?;
    if wt_proj != cmd_project {
        return Err(
            not_found_projection("Worktree cible introuvable ou masqué").with_command_id(cid)
        );
    }
    if let Some(cp) = client_path {
        let same_raw = cp == wt_canonical_path;
        let same_canon = if same_raw {
            true
        } else {
            let (cp_canon, wt_canon) = tokio::join!(
                tokio::fs::canonicalize(cp),
                tokio::fs::canonicalize(&wt_canonical_path)
            );
            cp_canon
                .ok()
                .zip(wt_canon.ok())
                .is_some_and(|(a, b)| a == b)
        };
        if !same_canon {
            return Err(invalid_command_arg(
                cid,
                "RetireWorktree : path ne correspond pas au canonical_path enregistré",
            ));
        }
    }
    Ok((wt_canonical_path, wt_state))
}

async fn run_worktree_git_cmd(cwd: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    let path = std::env::var_os("PATH").ok_or_else(|| String::from("PATH Git absent"))?;
    let mut cmd = tokio::process::Command::new("git");
    cmd.current_dir(cwd)
        .env_clear()
        .env("PATH", path)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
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
    match tokio::time::timeout(Duration::from_secs(15), cmd.output()).await {
        Ok(Ok(out)) => Ok(out),
        Ok(Err(err)) => Err(format!(
            "exécution Git worktree impossible : {}",
            err.kind()
        )),
        Err(_) => Err(String::from(
            "délai dépassé lors de l'opération Git worktree",
        )),
    }
}

async fn resolve_git_common_repo_root(wt_path: &Path) -> Result<PathBuf, String> {
    let out = run_worktree_git_cmd(
        wt_path,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .await?;
    if !out.status.success() {
        return Err(String::from(
            "impossible de résoudre le dépôt Git commun du worktree",
        ));
    }
    let raw = std::str::from_utf8(&out.stdout)
        .map_err(|_| String::from("chemin git-common-dir non UTF-8"))?
        .trim_end_matches(['\r', '\n']);
    let common_path = Path::new(raw);
    let repo_root = if common_path.file_name().and_then(|n| n.to_str()) == Some(".git") {
        common_path.parent().unwrap_or(common_path).to_path_buf()
    } else {
        common_path.to_path_buf()
    };
    Ok(tokio::fs::canonicalize(&repo_root)
        .await
        .unwrap_or(repo_root))
}

async fn check_worktree_retention_and_reachability(
    repo_root: &Path,
    branch_ref: Option<&str>,
    head_oid: Option<&GitObjectId>,
    retention_policy: &str,
) -> Result<Result<(), String>, String> {
    let Some(oid) = head_oid else {
        // Branche unborn sans commit : aucun historique à conserver.
        return Ok(Ok(()));
    };
    let out = run_worktree_git_cmd(
        repo_root,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "--contains",
            &oid.hex,
            "refs/heads",
            "refs/tags",
            "refs/unleash",
        ],
    )
    .await?;
    if !out.status.success() {
        return Err(String::from(
            "impossible de vérifier l'atteignabilité du commit du worktree",
        ));
    }
    let containing: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    match retention_policy {
        "keep_branch" | "archive" => {
            if containing.is_empty() {
                return Ok(Err(String::from(
                    "commit HEAD détaché non atteignable par aucune branche ou référence de conservation",
                )));
            }
            Ok(Ok(()))
        }
        "delete_if_merged" | "standard_q12" => {
            let has_other_ref = containing.iter().any(|r| Some(r.as_str()) != branch_ref);
            if !has_other_ref {
                return Ok(Err(format!(
                    "politique '{retention_policy}' refusée : le commit {} n'est pas atteignable depuis une autre référence publiée ou conservée",
                    oid.hex
                )));
            }
            Ok(Ok(()))
        }
        other => Ok(Err(format!(
            "politique de rétention non reconnue : {other}"
        ))),
    }
}

async fn is_worktree_locked_in_git(repo_root: &Path, wt_canon: &Path) -> bool {
    let Ok(out) = run_worktree_git_cmd(repo_root, &["worktree", "list", "--porcelain", "-z"]).await
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let records = out.stdout.split(|b| *b == 0);
    let mut current_matches = false;
    for field in records {
        if field.is_empty() {
            current_matches = false;
            continue;
        }
        if let Some(raw_path) = field.strip_prefix(b"worktree ") {
            let path_s = String::from_utf8_lossy(raw_path);
            let p = Path::new(path_s.as_ref());
            current_matches = p == wt_canon
                || tokio::fs::canonicalize(p)
                    .await
                    .is_ok_and(|c| c == wt_canon);
        } else if current_matches && (field == b"locked" || field.starts_with(b"locked ")) {
            return true;
        }
    }
    false
}

async fn execute_physical_worktree_retirement(
    repo_root: &Path,
    wt_path: &Path,
    branch_ref: Option<&str>,
    retention_policy: &str,
) -> RetireWorktreePhysicalOutcome {
    let wt_canon = tokio::fs::canonicalize(wt_path)
        .await
        .unwrap_or_else(|_| wt_path.to_path_buf());
    let wt_str = wt_canon.to_string_lossy().into_owned();

    let locked = is_worktree_locked_in_git(repo_root, &wt_canon).await;
    if locked {
        match run_worktree_git_cmd(repo_root, &["worktree", "unlock", &wt_str]).await {
            Ok(unlock_out) if unlock_out.status.success() => {}
            Ok(unlock_out) => {
                let diag = redact_git_diagnostic(&unlock_out.stderr);
                return RetireWorktreePhysicalOutcome::FailedOrUncertain {
                    reconciliation_status: "outcome_unknown",
                    detail: format!("déverrouillage du worktree impossible avant retrait : {diag}"),
                    observation_json: json!({
                        "phase": "unlock",
                        "locked": true,
                        "unlocked": false,
                    }),
                };
            }
            Err(err) => {
                return RetireWorktreePhysicalOutcome::FailedOrUncertain {
                    reconciliation_status: "outcome_unknown",
                    detail: err,
                    observation_json: json!({
                        "phase": "unlock",
                        "locked": true,
                        "unlocked": false,
                    }),
                };
            }
        }
    }

    let remove_out = match run_worktree_git_cmd(repo_root, &["worktree", "remove", &wt_str]).await {
        Ok(out) => out,
        Err(err) => {
            return RetireWorktreePhysicalOutcome::FailedOrUncertain {
                reconciliation_status: "outcome_unknown",
                detail: err,
                observation_json: json!({
                    "phase": "worktree_remove",
                    "removed_from_git": false,
                }),
            };
        }
    };
    if !remove_out.status.success() {
        let diag = redact_git_diagnostic(&remove_out.stderr);
        let still_exists = tokio::fs::try_exists(&wt_canon).await.unwrap_or(true);
        return RetireWorktreePhysicalOutcome::FailedOrUncertain {
            reconciliation_status: "target_diverged",
            detail: format!("git worktree remove a refusé ou échoué ({diag})"),
            observation_json: json!({
                "phase": "worktree_remove",
                "exit_code": remove_out.status.code(),
                "disk_exists_after": still_exists,
            }),
        };
    }

    let mut branch_deleted = false;
    if retention_policy == "delete_if_merged"
        && let Some(short) = branch_ref.and_then(|r| r.strip_prefix("refs/heads/"))
        && short != "main"
        && short != "master"
        && let Ok(del_out) = run_worktree_git_cmd(repo_root, &["branch", "-d", short]).await
    {
        branch_deleted = del_out.status.success();
    }

    verify_physical_worktree_gone(
        repo_root,
        wt_path,
        &wt_canon,
        retention_policy,
        branch_deleted,
    )
    .await
}

async fn verify_physical_worktree_gone(
    repo_root: &Path,
    wt_path: &Path,
    wt_canon: &Path,
    retention_policy: &str,
    branch_deleted: bool,
) -> RetireWorktreePhysicalOutcome {
    let disk_gone = matches!(tokio::fs::try_exists(wt_canon).await, Ok(false))
        && matches!(tokio::fs::try_exists(wt_path).await, Ok(false));
    let Ok(inv) = crate::git_inspector::collect(repo_root, None).await else {
        return RetireWorktreePhysicalOutcome::FailedOrUncertain {
            reconciliation_status: "observation_unavailable",
            detail: String::from(
                "réobservation Git après git worktree remove indisponible ; réconciliation requise",
            ),
            observation_json: json!({
                "phase": "post_remove_verify",
                "disk_gone": disk_gone,
                "inventory_complete": false,
            }),
        };
    };
    let still_in_git = inv
        .items
        .iter()
        .any(|item| Path::new(&item.path) == wt_canon);
    if inv.coverage.status != InventoryCoverageStatus::Complete {
        return RetireWorktreePhysicalOutcome::FailedOrUncertain {
            reconciliation_status: "observation_unavailable",
            detail: String::from("inventaire Git post-retrait incomplet ; réconciliation requise"),
            observation_json: json!({
                "phase": "post_remove_verify",
                "disk_gone": disk_gone,
                "still_in_git": still_in_git,
                "inventory_complete": false,
            }),
        };
    }
    if !disk_gone || still_in_git {
        return RetireWorktreePhysicalOutcome::FailedOrUncertain {
            reconciliation_status: "target_diverged",
            detail: String::from(
                "le worktree reste visible sur disque ou dans git worktree list après retrait",
            ),
            observation_json: json!({
                "phase": "post_remove_verify",
                "disk_gone": disk_gone,
                "still_in_git": still_in_git,
                "inventory_complete": true,
            }),
        };
    }

    RetireWorktreePhysicalOutcome::VerifiedRemoved {
        observation_json: json!({
            "removed_from_disk": true,
            "removed_from_git": true,
            "retention_policy": retention_policy,
            "branch_deleted": branch_deleted,
            "post_inventory_coverage": "complete",
        }),
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "Orchestration atomique RetireWorktree en 3 phases (précontrôles/atteignabilité, intention durable, retrait Git+disque vérifié, finalisation)"
)]
async fn handle_retire_worktree_command(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let _wire_guard = acquire_wire_command_lock(&session.actor_id, cid).await;
    let payload: RetireWorktreePayload =
        decode_command_payload(cmd, "Payload RetireWorktree invalide")?;
    let (wire_digest, existing_receipt) =
        match preflight_wire_command_blocking(&state.store, &session.actor_id, cmd, true).await? {
            WireCommandPreflight::Replay(replay) => return Ok(replay),
            WireCommandPreflight::Proceed(d) => (d, false),
            WireCommandPreflight::ProceedExistingReceipt(d) => (d, true),
        };

    let Some(cmd_project) = cmd.project_id else {
        return Err(invalid_command_arg(
            cid,
            "RetireWorktree requiert un project_id explicite",
        ));
    };
    let worktree_id: WorktreeId = payload
        .worktree_id
        .parse()
        .map_err(|_| invalid_command_arg(cid, "worktree_id invalide pour RetireWorktree"))?;
    if worktree_id.as_uuid().is_nil() || worktree_id.as_uuid() != cmd.aggregate_id {
        return Err(invalid_command_arg(
            cid,
            "RetireWorktree : aggregate_id doit égaler worktree_id non nul",
        ));
    }

    let retention_policy = payload
        .retention_policy
        .clone()
        .unwrap_or_else(|| String::from("keep_branch"));
    if !matches!(
        retention_policy.as_str(),
        "keep_branch" | "archive" | "delete_if_merged" | "standard_q12"
    ) {
        return Err(invalid_command_arg(
            cid,
            "RetireWorktree : retention_policy invalide",
        ));
    }

    let (wt_canonical_path, wt_state) = preflight_retire_worktree(
        state,
        cid,
        cmd_project,
        worktree_id,
        payload.path.as_deref(),
    )
    .await?;

    let req = RetireWorktreeRequest {
        command: IntegrationCommandContext {
            actor_id: session.actor_id.clone(),
            command_id: cmd.command_id,
            request_id: cmd.request_id,
            authority_generation: cmd.authority_generation,
        },
        project_id: cmd_project,
        worktree_id,
        expected_revision: cmd.expected_revision,
        reason: payload
            .reason
            .clone()
            .unwrap_or_else(|| String::from("retrait du worktree demandé via IPC")),
        retention_policy: retention_policy.clone(),
        is_dirty: false,
    };

    if existing_receipt {
        let store_exec = Arc::clone(&state.store);
        let actor_exec = session.actor_id.clone();
        let req_exec = req;
        let receipt = tokio::task::spawn_blocking(move || {
            let _res = store_exec.retire_worktree(req_exec)?;
            inspect_retire_receipt_blocking(&store_exec, &actor_exec, cid)
        })
        .await
        .map_err(|_| internal_ipc_error("Rejeu RetireWorktree interrompu", Some(cid)))?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
        record_wire_sidecar_blocking(&state.store, &session.actor_id, cmd, wire_digest).await;
        return Ok(receipt);
    }

    let store_pre = Arc::clone(&state.store);
    let req_pre = RetireWorktreeRequest {
        is_dirty: wt_state == "dirty",
        ..req.clone()
    };
    tokio::task::spawn_blocking(move || store_pre.check_retire_worktree_preconditions(&req_pre))
        .await
        .map_err(|_| internal_ipc_error("Précontrôle RetireWorktree interrompu", Some(cid)))?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

    let wt_path = PathBuf::from(&wt_canonical_path);
    let (branch_ref, head_oid) = match observe_worktree_git_state(&wt_path).await {
        WorktreeGitObservation::Observed {
            branch_ref,
            head_oid,
            dirty,
        } => {
            if dirty {
                return Err(store_error_to_ipc_error(
                    &StoreError::ContractViolation {
                        reason: Some(ReasonCode::DirtyWorktree),
                        message: format!(
                            "worktree '{worktree_id}' contient du travail non committé"
                        ),
                    },
                    Some(cid),
                ));
            }
            (branch_ref, head_oid)
        }
        WorktreeGitObservation::Unavailable { reason } => {
            return Err(fail_retire_worktree_unknown(
                state,
                cid,
                cmd_project,
                worktree_id,
                cmd.expected_revision,
                &req.command,
                &reason,
            )
            .await);
        }
    };

    let repo_root = match resolve_git_common_repo_root(&wt_path).await {
        Ok(root) => root,
        Err(reason) => {
            return Err(fail_retire_worktree_unknown(
                state,
                cid,
                cmd_project,
                worktree_id,
                cmd.expected_revision,
                &req.command,
                &reason,
            )
            .await);
        }
    };
    match check_worktree_retention_and_reachability(
        &repo_root,
        branch_ref.as_deref(),
        head_oid.as_ref(),
        &retention_policy,
    )
    .await
    {
        Ok(Ok(())) => {}
        Ok(Err(retention_err)) => {
            return Err(store_error_to_ipc_error(
                &StoreError::ContractViolation {
                    reason: Some(ReasonCode::DirtyWorktree),
                    message: retention_err,
                },
                Some(cid),
            ));
        }
        Err(obs_err) => {
            return Err(fail_retire_worktree_unknown(
                state,
                cid,
                cmd_project,
                worktree_id,
                cmd.expected_revision,
                &req.command,
                &obs_err,
            )
            .await);
        }
    }

    let store_intent = Arc::clone(&state.store);
    let actor_ref = session.actor_ref.clone();
    let actor_id_p = session.actor_id.clone();
    let client_kind = session.client_kind;
    let req_intent = req.clone();
    let intent = tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
        let principal_ref = actor_ref.clone();
        store_intent.execute_in_writer_tx(
            unleash_store::WriteCriticality::Normal,
            move |tx, now| {
                super::skills_reports::ensure_active_user_principal_tx(
                    tx,
                    client_kind,
                    &principal_ref,
                    &actor_id_p,
                    now,
                )
            },
        )?;
        store_intent.prepare_retire_worktree_intent(req_intent, actor_ref)
    })
    .await
    .map_err(|_| internal_ipc_error("Intention RetireWorktree interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

    if intent.replayed.is_some() {
        let store_r = Arc::clone(&state.store);
        let actor_r = session.actor_id.clone();
        let receipt = tokio::task::spawn_blocking(move || {
            inspect_retire_receipt_blocking(&store_r, &actor_r, cid)
        })
        .await
        .map_err(|_| internal_ipc_error("Inspection reçu RetireWorktree interrompue", Some(cid)))?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
        record_wire_sidecar_blocking(&state.store, &session.actor_id, cmd, wire_digest).await;
        return Ok(receipt);
    }

    let physical_outcome = execute_physical_worktree_retirement(
        &repo_root,
        &wt_path,
        branch_ref.as_deref(),
        &retention_policy,
    )
    .await;

    let store_fin = Arc::clone(&state.store);
    let actor_fin = session.actor_id.clone();
    let action_id = intent.action_id;
    let fin_res = tokio::task::spawn_blocking(move || -> Result<CommandReceipt, StoreError> {
        match store_fin.finalize_retire_worktree_outcome(FinalizeRetireWorktreeRequest {
            request: req,
            action_id,
            evidence_id: None,
            outcome: physical_outcome,
        })? {
            FinalizeRetireWorktreeOutcome::Retired(_) => {
                inspect_retire_receipt_blocking(&store_fin, &actor_fin, cid)
            }
            FinalizeRetireWorktreeOutcome::NeedsReconciliation { detail, .. } => {
                Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::GitOutcomeUnknown),
                    message: detail,
                })
            }
        }
    })
    .await
    .map_err(|_| {
        IpcError::from_reason(
            ReasonCode::GitOutcomeUnknown,
            "Issue inconnue lors de la finalisation RetireWorktree ; réconciliation requise",
        )
        .with_command_id(cid)
    })?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

    record_wire_sidecar_blocking(&state.store, &session.actor_id, cmd, wire_digest).await;
    publish_committed_events_ordered(
        state,
        fin_res.event_cursor.stream_id,
        fin_res.event_cursor.sequence.as_u64(),
        1,
        &[],
    )
    .await;
    Ok(fin_res)
}

async fn fail_retire_worktree_unknown(
    state: &DaemonRuntimeState,
    cid: CommandId,
    project_id: ProjectId,
    worktree_id: WorktreeId,
    expected_revision: Revision,
    command: &IntegrationCommandContext,
    reason: &str,
) -> IpcError {
    let store_rec = Arc::clone(&state.store);
    let cmd_rec = command.clone();
    let reason_cp = reason.to_owned();
    let _ = tokio::task::spawn_blocking(move || {
        store_rec.mark_worktree_needs_reconciliation(
            project_id,
            worktree_id,
            expected_revision,
            &cmd_rec,
            &reason_cp,
        )
    })
    .await;
    IpcError::from_reason(
        ReasonCode::GitOutcomeUnknown,
        format!("Retrait du worktree bloqué : {reason} ; réconciliation requise"),
    )
    .with_command_id(cid)
}

fn inspect_retire_receipt_blocking(
    store: &UnleashStore,
    actor_id: &unleash_domain::ActorId,
    cid: CommandId,
) -> Result<CommandReceipt, StoreError> {
    match store.inspect_command_receipt(actor_id, cid)? {
        ReceiptInspectionOutcome::Full(full) => Ok(full.receipt),
        ReceiptInspectionOutcome::Tombstone { receipt_id, .. } => {
            Err(StoreError::IdempotencyWindowExpired {
                command_id: cid,
                receipt_id,
            })
        }
    }
}

// ---------------------------------------------------------------------------
// 19. RequestContextCompaction (command)
// ---------------------------------------------------------------------------

fn build_compaction_manifest_artifact(
    cmd: &CommandEnvelope,
    session_id: SessionId,
    payload: &RequestContextCompactionPayload,
    reason: &str,
) -> Result<(ManifestId, Sha256Digest, Vec<u8>), IpcError> {
    let cid = cmd.command_id;
    let compaction_doc = json!({
        "kind": "context_compaction_v1",
        "authority_generation": cmd.authority_generation.to_string(),
        "session_id": session_id.to_string(),
        "source_manifest_id": payload.manifest_id.map(|m| m.to_string()),
        "branch_id": payload.branch_id,
        "strategy": payload.strategy,
        "target_token_budget": payload.target_token_budget,
        "expected_session_revision": cmd.expected_revision.as_u64(),
        "reason": reason,
    });
    let doc_bytes = canonicalize_to_vec(&compaction_doc).map_err(|_| {
        internal_ipc_error("Canonisation manifeste compaction impossible", Some(cid))
    })?;
    let content_hash = Sha256Digest::from_bytes(&doc_bytes);
    let id_digest = canonical_sha256(&json!({
        "command_id": cmd.command_id.to_string(),
        "authority_generation": cmd.authority_generation.to_string(),
        "session_id": session_id.to_string(),
    }))
    .map_err(|_| internal_ipc_error("Dérivation identifiant manifeste impossible", Some(cid)))?;
    let mut id_bytes = [0_u8; 16];
    for (dst, src) in id_bytes.iter_mut().zip(id_digest.as_raw_bytes().iter()) {
        *dst = *src;
    }
    Ok((
        ManifestId::from_uuid(Uuid::from_bytes(id_bytes)),
        content_hash,
        doc_bytes,
    ))
}

fn validate_compaction_session_conn(
    conn: &Connection,
    cid: CommandId,
    req_authority: AuthorityGeneration,
    session_id: SessionId,
    cmd_project: ProjectId,
    expected_revision: Revision,
    source_manifest_arg: Option<ManifestId>,
) -> Result<(), StoreError> {
    let daemon = read_daemon_row_conn(conn)?;
    if daemon.authority_generation != req_authority {
        return Err(StoreError::StaleAuthorityGeneration {
            expected: daemon.authority_generation,
            actual: req_authority,
            command_id: Some(cid),
        });
    }
    match daemon.mode {
        DaemonMode::Ready | DaemonMode::Degraded => {}
        DaemonMode::ReadOnlyRecovery => {
            return Err(StoreError::RecoveryInProgress(
                "daemon en mode read_only_recovery".to_owned(),
            ));
        }
        DaemonMode::Starting | DaemonMode::Recovering => {
            return Err(StoreError::RecoveryInProgress(
                "récupération daemon en cours".to_owned(),
            ));
        }
        DaemonMode::Draining | DaemonMode::Stopped => {
            return Err(StoreError::CapacityBlocked(format!(
                "daemon en arrêt ({})",
                daemon.mode
            )));
        }
    }
    let row: Option<(Option<String>, String, i64)> = conn
        .query_row(
            "SELECT a.project_id, s.state, s.revision
             FROM sessions s
             JOIN agents a ON a.agent_id = s.agent_id
             WHERE s.session_id = ?1",
            [session_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((proj_opt, sess_state, rev_i64)) = row else {
        return Err(StoreError::NotFound(String::from(
            "session introuvable ou masquée",
        )));
    };
    if parse_opt_project_id(proj_opt.as_deref())? != Some(cmd_project) {
        return Err(StoreError::NotFound(String::from(
            "session introuvable ou masquée",
        )));
    }
    let scope_frozen: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM recovery_scope_freezes
            WHERE state = 'frozen' AND (global_freeze = 1 OR scope_id = ?1)
        )",
        [cmd_project.to_string()],
        |r| r.get(0),
    )?;
    if scope_frozen {
        return Err(StoreError::RecoveryInProgress(format!(
            "portée '{cmd_project}' gelée par récupération"
        )));
    }
    let current_rev = Revision::new(u64::try_from(rev_i64).unwrap_or(0));
    if current_rev != expected_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: current_rev,
            expected_revision,
            command_id: Some(cid),
        });
    }
    if sess_state != "open" {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            message: format!("la session {session_id} n'est pas ouverte ('{sess_state}')"),
        });
    }
    if let Some(src_man) = source_manifest_arg {
        let matches_sess: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM context_manifests WHERE manifest_id = ?1 AND session_id = ?2)",
            rusqlite::params![src_man.to_string(), session_id.to_string()],
            |r| r.get(0),
        )?;
        if !matches_sess {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: String::from("manifest_id source absent de cette session"),
            });
        }
    }
    Ok(())
}

fn publish_compaction_object_if_absent(
    store: &UnleashStore,
    new_manifest_id: ManifestId,
    content_hash: Sha256Digest,
    doc_bytes: &[u8],
) -> Result<Option<(String, PublishedObjectReference)>, StoreError> {
    match store.object_record(content_hash) {
        Ok(rec) if rec.state == ObjectState::Live => return Ok(None),
        Ok(_rec) => {
            return Err(StoreError::ObjectDeleting {
                object_hash: content_hash,
            });
        }
        Err(StoreError::NotFound(_)) => {}
        Err(other) => return Err(other),
    }
    let handle = store.prepare_object(PrepareObjectRequest {
        object_hash: content_hash,
        byte_length: u64::try_from(doc_bytes.len()).map_err(|_| StoreError::InvalidArgument {
            reason: None,
            message: String::from("Taille manifeste hors plage"),
        })?,
        media_type: String::from("application/json"),
        owner_kind: String::from("context_manifest"),
        owner_id: new_manifest_id.to_string(),
    })?;
    if let Err(err) = store.write_prepared_object_bytes(&handle, doc_bytes) {
        let _ = store.release_pin(&handle.pin_id);
        return Err(err);
    }
    match store.publish_owned_object_reference(PublishObjectReferenceRequest {
        pin_id: handle.pin_id.clone(),
        object_hash: content_hash,
        object_generation: handle.object_generation,
        owner_kind: String::from("context_manifest"),
        owner_id: new_manifest_id.to_string(),
        source_field: String::from("context_compaction"),
    }) {
        Ok(owned_ref) => Ok(Some((handle.pin_id, owned_ref))),
        Err(err) => {
            let _ = store.release_pin(&handle.pin_id);
            Err(err)
        }
    }
}

async fn handle_request_context_compaction_command(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let _wire_guard = acquire_wire_command_lock(&session.actor_id, cid).await;
    let payload: RequestContextCompactionPayload =
        decode_command_payload(cmd, "Payload RequestContextCompaction invalide")?;
    let (wire_digest, existing_receipt) =
        match preflight_wire_command_blocking(&state.store, &session.actor_id, cmd, true).await? {
            WireCommandPreflight::Replay(replay) => return Ok(replay),
            WireCommandPreflight::Proceed(d) => (d, false),
            WireCommandPreflight::ProceedExistingReceipt(d) => (d, true),
        };

    let Some(cmd_project) = cmd.project_id else {
        return Err(invalid_command_arg(
            cid,
            "RequestContextCompaction requiert un project_id explicite",
        ));
    };
    let session_id = payload
        .session_id
        .unwrap_or_else(|| SessionId::from_uuid(cmd.aggregate_id));
    if session_id.as_uuid().is_nil() || session_id.as_uuid() != cmd.aggregate_id {
        return Err(invalid_command_arg(
            cid,
            "RequestContextCompaction : aggregate_id doit égaler session_id",
        ));
    }
    let reason = payload
        .reason
        .clone()
        .unwrap_or_else(|| String::from("compaction de contexte demandée via IPC"));
    if reason.trim().is_empty() {
        return Err(invalid_command_arg(
            cid,
            "RequestContextCompaction : reason ne peut pas être vide",
        ));
    }

    let (new_manifest_id, content_hash, doc_bytes) =
        build_compaction_manifest_artifact(cmd, session_id, &payload, &reason)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let source_manifest_arg = payload.manifest_id;
    let req_authority = cmd.authority_generation;
    let req_request_id = cmd.request_id;
    let req_expected_rev = cmd.expected_revision;

    let commit = tokio::task::spawn_blocking(move || {
        let published = if existing_receipt {
            None
        } else {
            store.read_snapshot(move |conn, _ctx| {
                validate_compaction_session_conn(
                    conn,
                    cid,
                    req_authority,
                    session_id,
                    cmd_project,
                    req_expected_rev,
                    source_manifest_arg,
                )
            })?;
            publish_compaction_object_if_absent(&store, new_manifest_id, content_hash, &doc_bytes)?
        };
        match store.request_context_compaction(RequestContextCompactionRequest {
            command_id: cid,
            request_id: req_request_id,
            actor_id,
            authority_generation: req_authority,
            session_id,
            expected_session_revision: req_expected_rev,
            new_manifest_id,
            content_hash,
            schema_version: 1,
            reason,
        }) {
            Ok(commit) => Ok(commit),
            Err(err) => {
                if let Some((pin_id, owned_ref)) = published {
                    let _ = store
                        .retire_owned_object_reference(owned_ref, "rollback_compaction_failed");
                    let _ = store.release_pin(&pin_id);
                }
                Err(err)
            }
        }
    })
    .await
    .map_err(|_| internal_ipc_error("Exécution RequestContextCompaction interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

    record_wire_sidecar_blocking(&state.store, &session.actor_id, cmd, wire_digest).await;

    if !commit.replayed {
        publish_committed_events_ordered(
            state,
            commit.receipt.event_cursor.stream_id,
            commit.receipt.event_cursor.sequence.as_u64(),
            1,
            &[],
        )
        .await;
    }
    Ok(commit.receipt)
}

#[cfg(test)]
mod tests {
    use unleash_domain::ActorId;
    use unleash_protocol::ProtocolVersion;
    use unleash_store::{
        AggregateKind, CommandMutation, CommitCommandRequest, EventAppendSpec, StoreConfig,
    };
    use unleash_testkit::local_test_dir;

    use super::*;

    fn seed_committed_create_project_cmd(
        store: &UnleashStore,
        actor: &ActorId,
        auth: AuthorityGeneration,
        pid: ProjectId,
        cid: CommandId,
    ) -> CommandEnvelope {
        let cmd = CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0xCA01_0011),
            command_id: cid,
            authority_generation: auth,
            actor_ref: None,
            project_id: Some(pid),
            aggregate_id: pid.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "CreateProject".to_owned(),
            payload: Map::new(),
        };
        let mut ev_p = Map::new();
        ev_p.insert(String::from("name"), Value::String(String::from("P1")));
        ev_p.insert(String::from("weight"), Value::from(1));
        store
            .commit_command(CommitCommandRequest {
                actor_id: actor.clone(),
                envelope: cmd.clone(),
                target_aggregate: AggregateKind::Project,
                operation_id: None,
                receipt_state: ReceiptState::Completed,
                result_ref: None,
                retention_days_override: None,
                fence_assertion: None,
                mutation: CommandMutation::CreateProject {
                    project_id: pid,
                    name: String::from("P1"),
                    weight: 1,
                },
                events: vec![EventAppendSpec {
                    event_type: String::from("ProjectCreated"),
                    aggregate_type: AggregateKind::Project,
                    aggregate_id: pid.as_uuid(),
                    aggregate_revision: Revision::new(1),
                    project_id: Some(pid),
                    correlation_id: pid.as_uuid(),
                    causation_kind: EventCausationKind::Command,
                    causation_id: None,
                    payload: ev_p,
                    sensitivity: Sensitivity::Project,
                    outbox_destinations: Vec::new(),
                }],
                capacity_reservations: Vec::new(),
                budget_reservations: Vec::new(),
            })
            .unwrap();
        cmd
    }

    #[test]
    fn preflight_wire_rejects_mutating_commands_in_read_only_recovery_and_closes_c2_gap() {
        let dir = local_test_dir("core-admin-preflight").unwrap();
        let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
        let auth = store.active_authority_generation().unwrap();
        let actor = ActorId::new(format!("uid:{}", store.config().owner_uid)).unwrap();
        let pid = ProjectId::from_u128(0xCA01_0001);
        let cmd = seed_committed_create_project_cmd(
            &store,
            &actor,
            auth,
            pid,
            CommandId::from_u128(0xCA01_0010),
        );
        let wire_digest = compute_command_digest_v2(&cmd).unwrap();

        // Avec check_sidecar = true mais sans sidecar sur disque, C2 doit retourner
        // ProceedExistingReceipt et JAMAIS Replay sans vérification du digest.
        let c2_res = store
            .read_snapshot(|conn, _| {
                preflight_wire_command_conn(conn, dir.path(), &actor, &cmd, wire_digest, true)
            })
            .unwrap();
        assert!(matches!(
            c2_res,
            WireCommandPreflight::ProceedExistingReceipt(_)
        ));

        write_wire_sidecar(dir.path(), &actor, &cmd, wire_digest).unwrap();
        store
            .execute_in_writer_tx(unleash_store::WriteCriticality::Normal, |tx, _| {
                tx.execute(
                    "UPDATE daemon_state SET mode = 'read_only_recovery' WHERE singleton = 1",
                    [],
                )?;
                Ok(())
            })
            .unwrap();

        let replay_ro = store
            .read_snapshot(|conn, _| {
                preflight_wire_command_conn(conn, dir.path(), &actor, &cmd, wire_digest, true)
            })
            .unwrap();
        assert!(matches!(replay_ro, WireCommandPreflight::Replay(_)));

        let new_retire_cmd = CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0xCA01_0020),
            command_id: CommandId::from_u128(0xCA01_0021),
            authority_generation: auth,
            actor_ref: None,
            project_id: Some(pid),
            aggregate_id: Uuid::from_u128(0xCA01_0022),
            expected_revision: Revision::new(1),
            command_type: "RetireWorktree".to_owned(),
            payload: Map::new(),
        };
        let new_digest = compute_command_digest_v2(&new_retire_cmd).unwrap();
        let ro_err = store
            .read_snapshot(|conn, _| {
                preflight_wire_command_conn(
                    conn,
                    dir.path(),
                    &actor,
                    &new_retire_cmd,
                    new_digest,
                    true,
                )
            })
            .unwrap_err();
        assert!(matches!(ro_err, StoreError::RecoveryInProgress(_)));
    }

    #[test]
    fn redact_git_diagnostic_strips_secrets_control_chars_and_bounds_length() {
        let raw = format!(
            "fatal:\nhttps://alice:hunter2@git.example.com/repo.git Bearer secTok9999 token=topsecret_val sk-live-canary12345 {}\n-----BEGIN PRIVATE KEY-----\nabc\n-----END PRIVATE KEY-----",
            "x".repeat(700)
        );
        let redacted = redact_git_diagnostic(raw.as_bytes());
        assert!(!redacted.contains("hunter2"));
        assert!(!redacted.contains("secTok9999"));
        assert!(!redacted.contains("topsecret_val"));
        assert!(!redacted.contains("sk-live-canary12345"));
        assert!(!redacted.contains('\n'));
        assert!(redacted.contains("[REDACTED]@git.example.com"));
        assert!(redacted.contains("Bearer [REDACTED]"));
        assert!(redacted.contains("token=[REDACTED]"));
        assert!(redacted.ends_with("..."));
        assert!(redacted.chars().count() <= WORKSPACE_DIFF_DIAGNOSTIC_MAX_CHARS + 3);
    }

    #[test]
    fn t_git01_parse_unified_diff_decodes_unicode_c_quoted_spaced_and_renamed_paths() {
        let diff_text = concat!(
            "diff --git \"a/caf\\303\\251.txt\" \"b/caf\\303\\251.txt\"\n",
            "index 1111111..2222222 100644\n",
            "--- \"a/caf\\303\\251.txt\"\n",
            "+++ \"b/caf\\303\\251.txt\"\n",
            "@@ -1 +1,2 @@\n",
            " bonjour\n",
            "+crème\n",
            "diff --git a/dir with spaces/my file.txt b/dir with spaces/my file.txt\n",
            "new file mode 100644\n",
            "--- /dev/null\n",
            "+++ b/dir with spaces/my file.txt\n",
            "@@ -0,0 +1 @@\n",
            "+hello\n",
            "diff --git \"a/old \\\"q\\\".txt\" \"b/new \\\"q\\\" café.txt\"\n",
            "similarity index 100%\n",
            "rename from \"old \\\"q\\\".txt\"\n",
            "rename to \"new \\\"q\\\" café.txt\"\n",
        );
        let (entries, lines) = super::parse_unified_diff(diff_text);
        assert_eq!(lines.len(), 17);
        assert_eq!(entries.len(), 3);
        let e0 = entries.first().unwrap();
        let e1 = entries.get(1).unwrap();
        let e2 = entries.get(2).unwrap();
        assert_eq!(e0.0, 0);
        assert_eq!(e0.1.path, "café.txt");
        assert_eq!(e0.1.change_kind, "modified");
        assert_eq!(e0.1.hunks.len(), 7);
        assert_eq!(e1.0, 7);
        assert_eq!(e1.1.path, "dir with spaces/my file.txt");
        assert_eq!(e1.1.change_kind, "added");
        assert_eq!(e2.0, 13);
        assert_eq!(e2.1.path, "new \"q\" café.txt");
        assert_eq!(e2.1.change_kind, "renamed");
    }

    fn spawn_auth_failure_host_server(
        data_root: &std::path::Path,
        host_id: &str,
    ) -> std::thread::JoinHandle<()> {
        use std::os::unix::fs::PermissionsExt as _;
        use std::os::unix::net::UnixListener;

        let runtime_dir = data_root.join("process-hosts").join(host_id);
        std::fs::create_dir_all(&runtime_dir).unwrap();
        std::fs::set_permissions(&runtime_dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        let secret_path = runtime_dir.join(unleash_process_host::CONTROL_SECRET_FILENAME);
        std::fs::write(&secret_path, "a".repeat(64)).unwrap();
        std::fs::set_permissions(&secret_path, std::fs::Permissions::from_mode(0o600)).unwrap();

        let socket_path = runtime_dir.join(unleash_process_host::HOST_SOCKET_FILENAME);
        let listener = UnixListener::bind(&socket_path).unwrap();
        std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600)).unwrap();

        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let raw = unleash_protocol::codec::read_frame(&mut stream)
                .unwrap()
                .expect("Stop request frame expected");
            let req: unleash_process_host::HostRequest = serde_json::from_slice(&raw).unwrap();
            assert!(matches!(
                req,
                unleash_process_host::HostRequest::Stop { .. }
            ));
            let err_resp = unleash_process_host::HostResponse::Error {
                error: unleash_protocol::IpcError::new(
                    unleash_protocol::ErrorCode::AuthenticationFailed,
                    None,
                    "secret de contrôle refusé par l'hôte",
                    unleash_protocol::RetryClass::Never,
                ),
            };
            let bytes = serde_json::to_vec(&err_resp).unwrap();
            unleash_protocol::codec::write_frame(&mut stream, &bytes).unwrap();
        })
    }

    fn build_stop_alert_test_state(
        data_root: &std::path::Path,
        store: &Arc<UnleashStore>,
        daemon: &unleash_store::DaemonStateRow,
    ) -> Arc<DaemonRuntimeState> {
        use std::sync::{Mutex, RwLock};
        use tokio::sync::{Mutex as AsyncMutex, Semaphore, mpsc, watch};

        let rdv_dir = data_root.join("rdv");
        std::fs::create_dir_all(&rdv_dir).unwrap();
        let config = crate::DaemonConfig::default();
        let (drain_started_tx, _) = watch::channel(false);
        let (stop_tx, _) = mpsc::channel(1);
        Arc::new(DaemonRuntimeState {
            rendezvous_dir: rdv_dir.clone(),
            terminal_children: Mutex::new(Vec::new()),
            terminal_host_launcher: config.terminal_host_launcher,
            broker_activity: crate::broker_activity::BrokerActivity::new(),
            invocation_workers: crate::managed_workers::ManagedWorkers::default(),
            provider_service_hosts:
                crate::provider_service_evaluation::ManagedProviderServiceHosts::new(rdv_dir),
            provider_transport:
                crate::provider_probe_generation_service::RemoteProbeEnvironment::default(),
            store: Arc::clone(store),
            worktree_inventories: crate::worktree_inventory::RetainedWorktreeInventories::default(),
            authority_generation: daemon.authority_generation,
            daemon_epoch: daemon.daemon_epoch,
            daemon_instance_id: daemon.daemon_instance_id,
            stream_id: daemon.stream_id,
            mode: Arc::new(RwLock::new(daemon.mode)),
            browser_search_paths: unleash_browser::LocalInventorySearchPaths::default(),
            access: crate::ipc::SocketAccess::new(config.auth_verifier, 1),
            post_commit_hook: None,
            subscriptions: crate::subscriptions::SubscriptionHub::new(16),
            last_published_seq: Arc::new(AsyncMutex::new(None)),
            subscriber_write_timeout: config.subscriber_write_timeout,
            in_flight_mutations: Arc::new(Semaphore::new(1)),
            drain_started_tx,
            stop_tx,
            supported_execution_versions: crate::config::ExecutionVersionsAvailability::default(),
            restore_activation_supported: true,
        })
    }

    #[test]
    fn t_aud_unl_014_stop_auth_failure_triggers_verified_fallback_kill_and_blocking_alert() {
        use unleash_store::AlertSeverity;

        let dir = local_test_dir("cadm014").unwrap();
        let data_root = dir.path();
        let host_id = "h1";
        let server = spawn_auth_failure_host_server(data_root, host_id);

        let store = Arc::new(UnleashStore::open(StoreConfig::new(data_root)).unwrap());
        let daemon = store.daemon_state().unwrap();
        let actor = ActorId::new(format!("uid:{}", store.config().owner_uid)).unwrap();
        let pid = ProjectId::from_u128(0xCA14_0001);
        seed_committed_create_project_cmd(
            &store,
            &actor,
            daemon.authority_generation,
            pid,
            CommandId::from_u128(0xCA14_0010),
        );
        let proc_id = ProcessId::from_u128(0xCA14_0002);
        let run_uuid = unleash_domain::ProcessRunUuid::from_u128(0xCA14_0003);

        // 1. AuthenticationFailed renvoyé par le host doit positionner failure.auth_failed == true
        let mut failure = call_host_stop_blocking(&HostStopRequest {
            data_root,
            host_id,
            process_run_uuid: run_uuid,
            authority: daemon.authority_generation,
            epoch: daemon.daemon_epoch,
            lease_fence: 1,
            cmd_id: CommandId::from_u128(0xCA14_0004),
            action_id: unleash_domain::ActionId::from_u128(0xCA14_0005),
            os_pid: None,
            command_digest: Sha256Digest::from_bytes(b"stop-auth-fail"),
            escalate_to_sigkill: false,
        })
        .expect_err("AuthenticationFailed doit échouer sur Stop");
        server.join().unwrap();
        assert!(failure.auth_failed);

        // 2. Kill de repli vérifié : une start_identity erronée laisse l'enfant vivant,
        // l'identité exacte le termine (escalade SIGKILL sur auth_failed).
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .expect("spawn /bin/sleep");
        let real_identity = unleash_platform::inspect_process_identity(child.id())
            .expect("inspect spawned /bin/sleep identity");
        let mut wrong_identity = real_identity.clone();
        wrong_identity.start_identity =
            unleash_platform::StartIdentity::new("mismatched-start-identity").unwrap();

        attempt_verified_fallback_kill(Some(&wrong_identity), false, &mut failure);
        assert!(child.try_wait().unwrap().is_none());
        assert!(failure.detail.contains("refusé"));

        attempt_verified_fallback_kill(Some(&real_identity), false, &mut failure);
        let status = child.wait().expect("reap terminated /bin/sleep");
        assert!(!status.success());
        assert!(failure.detail.contains("kill de repli vérifié"));

        // 3. L'alerte durable bloquante HOST_AUTH_FAILED est enregistrée.
        let state = build_stop_alert_test_state(data_root, &store, &daemon);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(record_process_host_stop_failure(
            &state, proc_id, host_id, pid, failure,
        ));

        let alerts = store
            .list_alerts(&unleash_store::ListAlertsFilter {
                project_id: Some(pid),
                state: None,
                severity: Some(AlertSeverity::Blocking),
                include_blocking_regardless_of_filter: true,
            })
            .unwrap();
        let expected_id = format!("stop-process-host-signal:{proc_id}");
        let alert = alerts
            .iter()
            .find(|a| a.alert_id == expected_id)
            .expect("alerte HOST_AUTH_FAILED attendue");
        assert!(alert.blocking);
        assert_eq!(alert.severity, AlertSeverity::Blocking);
        assert_eq!(alert.reason_code.as_deref(), Some("HOST_AUTH_FAILED"));
    }
}

#[cfg(test)]
mod workspace_repository_tests {
    #![allow(clippy::unwrap_used)]
    use super::workspace_repository_for_root;
    use serde_json::json;

    #[test]
    fn t_v2_workspace_repository_requires_exact_unique_root() {
        let source = unleash_testkit::local_test_dir("workspace-repo-root").unwrap();
        let other = unleash_testkit::local_test_dir("workspace-repo-other").unwrap();
        let root = std::fs::canonicalize(source.path()).unwrap();
        let other_root = std::fs::canonicalize(other.path()).unwrap();
        let repositories = json!([
            {"repo_id":"repo-a","root_path":root,"default_branch":null},
            {"repo_id":"repo-b","root_path":other_root,"default_branch":null}
        ])
        .to_string();
        assert_eq!(
            workspace_repository_for_root(&repositories, root.to_str().unwrap()).unwrap(),
            Some("repo-a".to_owned())
        );
        assert_eq!(
            workspace_repository_for_root(&repositories, root.join("nested").to_str().unwrap())
                .unwrap(),
            None
        );
        let ambiguous = json!([
            {"repo_id":"repo-a","root_path":root,"default_branch":null},
            {"repo_id":"repo-b","root_path":root,"default_branch":null}
        ])
        .to_string();
        assert_eq!(
            workspace_repository_for_root(&ambiguous, root.to_str().unwrap()).unwrap(),
            None
        );
    }

    #[test]
    fn t_v2_workspace_repository_aliases_are_observed_and_retargeting_removes_link() {
        let source = unleash_testkit::local_test_dir("workspace-repo-alias-source").unwrap();
        let other = unleash_testkit::local_test_dir("workspace-repo-alias-other").unwrap();
        let aliases = unleash_testkit::local_test_dir("workspace-repo-alias-links").unwrap();
        let link = aliases.path().join("repo");
        let root = std::fs::canonicalize(source.path()).unwrap();
        std::os::unix::fs::symlink(source.path(), &link).unwrap();
        let repositories =
            json!([{"repo_id":"repo-a","root_path":link,"default_branch":null}]).to_string();
        assert_eq!(
            workspace_repository_for_root(&repositories, root.to_str().unwrap()).unwrap(),
            Some("repo-a".to_owned())
        );
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(other.path(), &link).unwrap();
        assert_eq!(
            workspace_repository_for_root(&repositories, root.to_str().unwrap()).unwrap(),
            None
        );
        std::fs::remove_file(&link).unwrap();
        assert_eq!(
            workspace_repository_for_root(&repositories, root.to_str().unwrap()).unwrap(),
            None
        );
    }

    #[test]
    fn t_v2_workspace_repository_corrupt_declarations_are_errors() {
        assert!(workspace_repository_for_root("{broken", "/project/a").is_err());
    }

    #[test]
    fn sec_p3_1_git_diff_uses_dev_null_global_config_without_home() {
        let dir = unleash_testkit::local_test_dir("sec-p3-1-git-cfg").unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let init = tokio::process::Command::new("git")
                .current_dir(dir.path())
                .args(["init", "-q"])
                .status()
                .await
                .unwrap();
            assert!(init.success());

            let args = [
                String::from("config"),
                String::from("--list"),
                String::from("--show-origin"),
            ];
            let (out, truncated) = super::run_readonly_git_stdout_with_timeout(
                dir.path(),
                &args,
                64 * 1024,
                std::time::Duration::from_secs(5),
            )
            .await
            .unwrap();
            assert!(!truncated);
            let text = String::from_utf8_lossy(&out);
            for line in text.lines().filter(|l| !l.trim().is_empty()) {
                assert!(
                    line.starts_with("file:.git/config\t") || line.starts_with("command line:\t"),
                    "config git hors dépôt inattendue (HOME/global/system) : {line}"
                );
            }
        });
    }

    #[test]
    fn bug_m58_09_resolve_repo_root_skips_retired_worktree_and_falls_back_to_project_repo() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE worktrees (
                worktree_id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL,
                repo_id TEXT NOT NULL,
                canonical_path TEXT NOT NULL,
                state TEXT NOT NULL,
                revision INTEGER NOT NULL,
                created_at_ms INTEGER NOT NULL
            );
            CREATE TABLE projects (
                project_id TEXT PRIMARY KEY,
                repositories_json TEXT NOT NULL
            );",
        )
        .unwrap();
        let pid = unleash_domain::ProjectId::from_uuid(uuid::Uuid::new_v4());
        let repos_json = json!([
            {"repo_id": "repo-retire", "root_path": "/repos/live-main", "default_branch": "main"}
        ])
        .to_string();
        conn.execute(
            "INSERT INTO projects (project_id, repositories_json) VALUES (?1, ?2)",
            rusqlite::params![pid.to_string(), repos_json],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO worktrees (worktree_id, project_id, repo_id, canonical_path, state, revision, created_at_ms)
             VALUES ('wt-retired', ?1, 'repo-retire', '/repos/deleted-worktree', 'retired', 2, 2000)",
            rusqlite::params![pid.to_string()],
        )
        .unwrap();

        let resolved = super::resolve_repo_root_scoped_conn(&conn, "repo-retire", Some(pid), None)
            .unwrap()
            .unwrap();
        assert_eq!(resolved, std::path::PathBuf::from("/repos/live-main"));
    }
}

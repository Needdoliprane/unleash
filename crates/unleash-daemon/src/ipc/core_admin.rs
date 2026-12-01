// SPDX-License-Identifier: Apache-2.0
//! Handlers IPC d'administration cœur : statut daemon, diagnostics, projets,
//! dépôts, workspaces, worktrees, processus/terminaux, admission, baux,
//! profils provider/modèle et reçus de commande.

use std::sync::Arc;
use std::time::Duration;

use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::sync::OwnedSemaphorePermit;
use unleash_domain::{
    AuthorityGeneration, CommandId, DaemonEpoch, DaemonInstanceId, DaemonMode, OperationId,
    ProjectId, RequestId, Revision, Sequence, StreamId, TimestampMs,
};
use unleash_protocol::{
    CommandEnvelope, CommandReceipt, ErrorCode, EventCausationKind, EventCursor, IpcError,
    QueryEnvelope, QueryResponse, ReasonCode, ReceiptState, RetryClass, Sensitivity,
};
use unleash_store::{
    AggregateKind, CallerAuthority, CallerRole, CommandMutation, EventAppendSpec,
    ReceiptInspectionOutcome, StoreError,
};
use uuid::Uuid;

use crate::auth::{AuthenticatedSession, Capability};
use crate::error::store_error_to_ipc_error;

use super::{
    DaemonRuntimeState, DispatchRequest, DispatchResponse, PreparedCommand,
    access_denied_projection, decode_command_payload, decode_payload, decode_query_payload,
    execute_prepared_command, finish_direct_command, has_only_keys, internal_ipc_error,
    invalid_projection, project_list_response, projection_response, run_prepared_command,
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
        DispatchRequest::Command { cmd, permit } => {
            try_dispatch_command(state, session, cmd, permit)
                .await
                .map(|res| res.map(DispatchResponse::Command))
        }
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
        "GetHealth" => Some(query_health(state, query.request_id).await),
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
        _ => None,
    }
}

async fn try_dispatch_command(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    permit: &Arc<OwnedSemaphorePermit>,
) -> Option<Result<CommandReceipt, IpcError>> {
    match cmd.command_type.as_str() {
        "ReconcileProcess" => Some(
            match crate::terminal_service::reconcile_release(state, session, cmd.clone()).await {
                Ok(outcome) => Ok(finish_direct_command(state, outcome, 2, false).await),
                Err(err) => Err(err),
            },
        ),
        "SetProviderProfile" | "TestProviderProfile" => {
            Some(handle_provider_profile_command(state, session, cmd, permit).await)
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
        _ => None,
    }
}

async fn handle_provider_profile_command(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    permit: &Arc<OwnedSemaphorePermit>,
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
        crate::provider_probe_generation_service::start(state, session, cmd, Arc::clone(permit));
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
    let (daemon_row, watermark, dead_letters) = tokio::task::spawn_blocking(move || {
        let dl = store.list_dead_letters()?;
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
        "daemon_instance_id": daemon_row.daemon_instance_id,
        "stream_id": daemon_row.stream_id,
        "revision": daemon_row.revision.as_u64(),
        "owner_uid": daemon_row.owner_uid,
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
    request_id: RequestId,
) -> Result<QueryResponse, IpcError> {
    let store = Arc::clone(&state.store);
    let search_paths = state.browser_search_paths.clone();
    let mode_mem = state.current_mode();
    let (daemon_row, watermark, dead_letters, wal, sqlite_manifest, browser_runtimes) =
        tokio::task::spawn_blocking(move || {
            let dl = store.list_dead_letters()?;
            let wal = store.wal_telemetry();
            let manifest = store.runtime_manifest().clone();
            let snap = store.read_snapshot(|conn, _ctx| {
                let row = read_daemon_row_conn(conn)?;
                let wm = read_watermark_conn(conn, row.stream_id)?;
                Ok((row, wm))
            })?;
            let inventory = unleash_browser::inventory_local_runtimes(&search_paths);
            Ok::<_, StoreError>((snap.0, snap.1, dl, wal, manifest, inventory))
        })
        .await
        .map_err(|e| internal_ipc_error(&format!("Join error GetHealth: {e}"), None))?
        .map_err(|e| store_error_to_ipc_error(&e, None))?;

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
        "sqlite_runtime": sqlite_manifest,
        "wal_telemetry": {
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
        },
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

fn strict_settings_patch(mut value: Value) -> Option<unleash_store::SettingsPatch> {
    if !has_only_keys(
        &value,
        &[
            "execution_pool",
            "retention_policy",
            "confirm_retention_shortening",
            "analyzer_paths",
            "terminal_runtime",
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
    let terminal = value.as_object_mut()?.remove("terminal_runtime");
    if terminal.is_some() {
        value
            .as_object_mut()?
            .entry("confirm_retention_shortening")
            .or_insert(Value::Bool(false));
    }
    let mut patch: unleash_store::SettingsPatch = serde_json::from_value(value).ok()?;
    if let Some(raw) = terminal {
        let typed: unleash_store::terminal_allocations::TerminalRuntimeSettings =
            serde_json::from_value(raw).ok()?;
        typed.validate().ok()?;
        patch.extra_typed = Some(Map::from_iter([(
            "terminal_runtime".into(),
            serde_json::to_value(typed).ok()?,
        )]));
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
    let patch = strict_settings_patch(patch).ok_or_else(invalid)?;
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
    Ok(simple_prepared_command(
        session,
        cmd,
        AggregateKind::Project,
        ReceiptState::Accepted,
        None,
        CommandMutation::ReviseProject {
            project_id,
            name: payload.name,
            description: payload.description,
            weight: payload.weight,
            primary_root_path: payload.primary_root_path,
            sources,
            repositories,
            settings_json: Value::Object(payload.settings_json),
        },
        Vec::new(),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateProjectPayload {
    name: Option<String>,
    weight: Option<i64>,
}

pub(super) fn prepare_create_project(
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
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

fn read_daemon_row_conn(conn: &Connection) -> Result<unleash_store::DaemonStateRow, StoreError> {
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

fn read_projects_conn(
    conn: &Connection,
    project_filter: Option<ProjectId>,
    allowed_projects: Option<&std::collections::HashSet<ProjectId>>,
) -> Result<Vec<Value>, StoreError> {
    let mut stmt = conn
        .prepare(
            "SELECT project_id, name, weight, state, revision, created_at_ms
             FROM projects
             ORDER BY created_at_ms ASC, project_id ASC",
        )
        .map_err(StoreError::from_rusqlite)?;
    let rows = stmt
        .query_map([], |r| {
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
        let pid_opt = Uuid::parse_str(&pid_str).ok().map(ProjectId::from_uuid);
        if let Some(filter) = project_filter
            && pid_opt != Some(filter)
        {
            continue;
        }
        if let Some(allowed) = allowed_projects
            && pid_opt.is_none_or(|p| !allowed.contains(&p))
        {
            continue;
        }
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
    let mut stmt = conn
        .prepare(
            "SELECT mission_id, goal_id, project_id, owner_kind, completion_policy, state, revision
             FROM missions
             ORDER BY project_id ASC, mission_id ASC",
        )
        .map_err(StoreError::from_rusqlite)?;
    let rows = stmt
        .query_map([], |r| {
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
        let pid_opt = Uuid::parse_str(&pid_str).ok().map(ProjectId::from_uuid);
        if let Some(filter) = project_filter
            && pid_opt != Some(filter)
        {
            continue;
        }
        if let Some(allowed) = allowed_projects
            && pid_opt.is_none_or(|p| !allowed.contains(&p))
        {
            continue;
        }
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

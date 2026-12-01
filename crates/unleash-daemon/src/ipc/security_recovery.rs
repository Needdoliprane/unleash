// SPDX-License-Identifier: Apache-2.0
//! Handlers IPC pour AI-Guard, approbations/autorisations, secrets, backups,
//! reprise (`recovery`), réconciliation et isolation.

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};
use unleash_domain::{CommandId, Revision, TimestampMs};
use unleash_protocol::{
    CommandEnvelope, CommandReceipt, ErrorCode, EventCursor, IpcError, QueryEnvelope,
    QueryResponse, ReceiptState, RetryClass,
};
use unleash_store::{
    AggregateKind, CallerAuthority, CallerRole, CommandMutation, ReceiptInspectionOutcome,
    SnapshotProjection, StoreError, UnleashStore,
};

use crate::auth::AuthenticatedSession;
use crate::error::store_error_to_ipc_error;

use super::{
    DaemonRuntimeState, DispatchRequest, DispatchResponse, PreparedCommand, StoreCommitError,
    access_denied_projection, commit_prepared_raw, decode_command_payload, decode_query_payload,
    has_only_keys, internal_ipc_error, invalid_projection, is_indeterminate_storage_error,
    projection_response, publish_command_events, publish_existing_receipt_cursor,
    run_prepared_command, simple_prepared_command, split_commit_outcome,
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
    match query.query_type.as_str() {
        "GetBackupManifest" => Some(query_backup_manifest(state, session, query).await),
        "ReadPolicySummary" | "ReadGuardHealth" | "InspectRecovery" => {
            Some(query_security_or_recovery_projection(state, session, query).await)
        }
        _ => None,
    }
}

async fn try_dispatch_command(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Option<Result<CommandReceipt, IpcError>> {
    match cmd.command_type.as_str() {
        "SetPolicy" => Some(match prepare_policy_command(state, session, cmd.clone()) {
            Ok(prepared) => run_prepared_command(state, session, prepared).await,
            Err(err) => Err(err),
        }),
        "ConfigureGuard" => Some(match prepare_guard_command(state, session, cmd.clone()) {
            Ok(prepared) => run_prepared_command(state, session, prepared).await,
            Err(err) => Err(err),
        }),
        "PurgeHistory" => Some(match prepare_purge_history(session, cmd.clone()) {
            Ok(prepared) => {
                commit_with_indeterminate_reconcile(state, session, cmd, prepared, false).await
            }
            Err(err) => Err(err),
        }),
        "RequestBackup" => Some(handle_request_backup(state, session, cmd).await),
        _ => None,
    }
}

async fn handle_request_backup(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let prepared = prepare_request_backup(session, cmd.clone())?;
    let receipt = commit_with_indeterminate_reconcile(state, session, cmd, prepared, true).await?;
    crate::backup_service::start(state, unleash_domain::BackupId::from_uuid(cmd.aggregate_id));
    Ok(receipt)
}

async fn commit_with_indeterminate_reconcile(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    prepared: PreparedCommand,
    reconcile_backup: bool,
) -> Result<CommandReceipt, IpcError> {
    let num_events = prepared.req.events.len();
    let outcome = match commit_prepared_raw(state, session, prepared.req).await {
        Ok(outcome) => outcome,
        Err(StoreCommitError::Ipc(ipc)) => return Err(ipc),
        Err(StoreCommitError::Store(err)) => {
            let mut ipc = store_error_to_ipc_error(&err, Some(cmd.command_id));
            if is_indeterminate_storage_error(&err) {
                // Le Store peut avoir committé avant une erreur de finalisation physique.
                // La recherche ci-dessous ne change pas la réponse en succès.
                publish_existing_receipt_cursor(state, session, cmd.command_id).await;
                if reconcile_backup {
                    reconcile_accepted_backup(state, session, cmd).await;
                }
                ipc.retry_class = RetryClass::AfterReconciliation;
                ipc.message = String::from(
                    "Issue de commande indéterminée ; inspecter le reçu et la récupération",
                );
            }
            return Err(ipc);
        }
    };
    let (receipt, newly_committed) = split_commit_outcome(outcome);
    publish_command_events(state, &receipt, num_events, newly_committed, false).await;
    Ok(receipt)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BackupManifestQuery {
    backup_id: unleash_domain::BackupId,
}

async fn query_backup_manifest(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    if session.allowed_projects.is_some() {
        return Err(access_denied_projection());
    }
    let input: BackupManifestQuery = decode_query_payload(query)?;
    if query.project_id.is_some() || input.backup_id.as_uuid().is_nil() {
        return Err(invalid_projection());
    }
    let store = Arc::clone(&state.store);
    let snapshot =
        tokio::task::spawn_blocking(move || store.inspect_backup_request_snapshot(input.backup_id))
            .await
            .map_err(|_| internal_ipc_error("Lecture de sauvegarde interrompue", None))?
            .map_err(|error| store_error_to_ipc_error(&error, None))?;
    let record = snapshot.value.ok_or_else(|| {
        IpcError::new(
            ErrorCode::NotFoundOrHidden,
            None,
            "Sauvegarde introuvable ou masquée",
            RetryClass::Never,
        )
    })?;
    Ok(QueryResponse {
        request_id: query.request_id,
        watermark: Some(snapshot.cursor),
        result: json!({
            "backup_id": record.backup_id,
            "authority_generation": record.authority_generation,
            "lineage_status": if record.authority_generation == state.authority_generation { "current" } else { "historical" },
            "state": record.state,
            "action_state": record.action_state,
            "blocked_reason": record.block_reason,
            "manifest": record.manifest,
            "manifest_digest": record.manifest_digest,
        }),
    })
}

fn retain_unverified_guard_health(guard: &mut unleash_store::GuardConfigRecord) {
    guard.health_status = unleash_store::GuardHealthStatus::Unknown;
    guard.negotiated_version = None;
    guard.capabilities.clear();
    guard.last_health_check_ms = None;
    if guard.guard_mapping_profile != "none_accepted" {
        guard.guard_mapping_profile = String::from("unverified");
    }
}

fn read_guard_health(store: &UnleashStore) -> Result<(Value, EventCursor), IpcError> {
    let snapshot = store
        .read_policy_summary_snapshot(None)
        .map_err(|e| store_error_to_ipc_error(&e, None))?;
    let value = snapshot.value.guard_config.map(|mut guard| {
        retain_unverified_guard_health(&mut guard);
        json!({
            "guard_mode": guard.guard_mode, "guard_mapping_profile": guard.guard_mapping_profile,
            "health_status": "unknown", "negotiated_version": null,
            "capabilities": [], "last_health_check_ms": null,
        })
    });
    projection_response(SnapshotProjection {
        value,
        cursor: snapshot.cursor,
    })
}

async fn query_security_or_recovery_projection(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    if !query.payload.is_empty() {
        return Err(invalid_projection());
    }
    let name = query.query_type.clone();
    let project_id = query.project_id;
    if matches!(name.as_str(), "InspectRecovery" | "ReadGuardHealth") && project_id.is_some() {
        return Err(invalid_projection());
    }
    // Ces rapports contiennent des données globales non filtrables par projet.
    if session.allowed_projects.is_some() {
        return Err(access_denied_projection());
    }
    let store = Arc::clone(&state.store);
    let (value, cursor) =
        tokio::task::spawn_blocking(move || -> Result<(Value, EventCursor), IpcError> {
            let map_error = |e: StoreError| store_error_to_ipc_error(&e, None);
            match name.as_str() {
                "ReadPolicySummary" => {
                    let mut snapshot = store
                        .read_policy_summary_snapshot(project_id)
                        .map_err(map_error)?;
                    if let Some(guard) = &mut snapshot.value.guard_config {
                        retain_unverified_guard_health(guard);
                    }
                    projection_response(snapshot)
                }
                "ReadGuardHealth" => read_guard_health(&store),
                "InspectRecovery" => {
                    projection_response(store.inspect_recovery_snapshot().map_err(map_error)?)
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

async fn reconcile_accepted_backup(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) {
    let store = Arc::clone(&state.store);
    let actor = session.actor_id.clone();
    let command_id = cmd.command_id;
    let backup_id = unleash_domain::BackupId::from_uuid(cmd.aggregate_id);
    let generation = state.authority_generation;
    let attested = tokio::task::spawn_blocking(move || {
        let ReceiptInspectionOutcome::Full(receipt) =
            store.inspect_command_receipt(&actor, command_id).ok()?
        else {
            return None;
        };
        let record = store
            .inspect_backup_request_snapshot(backup_id)
            .ok()?
            .value?;
        Some(
            receipt.lineage_status == unleash_protocol::LineageStatus::Current
                && receipt.authority_generation == generation
                && receipt.receipt.command_id == command_id
                && receipt.receipt.aggregate_id == backup_id.as_uuid()
                && receipt.receipt.state == ReceiptState::Accepted
                && record.receipt_id == receipt.receipt.receipt_id
                && record.actor_id == actor
                && record.authority_generation == generation
                && record.state == unleash_store::BackupRequestState::Reserved,
        )
    })
    .await;
    if matches!(attested, Ok(Some(true))) {
        crate::backup_service::start(state, backup_id);
    }
}

fn prepare_request_backup(
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
) -> Result<PreparedCommand, IpcError> {
    validate_request_backup_command(&cmd)?;
    let backup_id = unleash_domain::BackupId::from_uuid(cmd.aggregate_id);
    Ok(simple_prepared_command(
        session,
        cmd,
        AggregateKind::BackupJob,
        ReceiptState::Accepted,
        None,
        CommandMutation::RequestBackup { backup_id },
        Vec::new(),
    ))
}

fn validate_request_backup_command(cmd: &CommandEnvelope) -> Result<(), IpcError> {
    if !cmd.payload.is_empty() || cmd.project_id.is_some() || cmd.aggregate_id.is_nil() {
        return Err(IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "Paramètres de sauvegarde invalides",
            RetryClass::Never,
        )
        .with_command_id(cmd.command_id));
    }
    if cmd.expected_revision != Revision::INITIAL {
        return Err(store_error_to_ipc_error(
            &StoreError::RevisionConflict {
                current_revision: Revision::INITIAL,
                expected_revision: cmd.expected_revision,
                command_id: Some(cmd.command_id),
            },
            Some(cmd.command_id),
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PurgeHistoryPayload {
    scope_kind: String,
    scope_id: String,
    reason: String,
    older_than_override_ms: Option<TimestampMs>,
}

fn prepare_purge_history(
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
) -> Result<PreparedCommand, IpcError> {
    let cid = cmd.command_id;
    let invalid = || {
        IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "Périmètre ou paramètres de purge invalides",
            RetryClass::Never,
        )
        .with_command_id(cid)
    };
    let payload: PurgeHistoryPayload =
        decode_command_payload(&cmd, "Périmètre ou paramètres de purge invalides")?;
    // Le Store courant sélectionne globalement ; ne pas présenter cette opération comme limitée à un projet.
    if payload.scope_kind != "user"
        || payload.scope_id != "default"
        || cmd.project_id.is_some()
        || cmd.aggregate_id.is_nil()
        || payload.reason.trim().is_empty()
        || payload.reason.len() > 1024
    {
        return Err(invalid());
    }
    if cmd.expected_revision != Revision::INITIAL {
        return Err(store_error_to_ipc_error(
            &StoreError::RevisionConflict {
                current_revision: Revision::INITIAL,
                expected_revision: cmd.expected_revision,
                command_id: Some(cid),
            },
            Some(cid),
        ));
    }
    let request = unleash_store::RetentionPurgeRequest {
        scope_kind: payload.scope_kind,
        scope_id: payload.scope_id,
        requested_by_actor: session.actor_id.as_str().to_owned(),
        reason: payload.reason,
        older_than_override_ms: payload.older_than_override_ms,
        is_automatic_sweep: false,
    };
    Ok(simple_prepared_command(
        session,
        cmd,
        AggregateKind::RetentionPurge,
        ReceiptState::Accepted,
        None,
        CommandMutation::PurgeHistory { request },
        Vec::new(),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetPolicyPayload {
    scope_kind: unleash_store::PolicyScopeKind,
    scope_id: String,
    isolation_mode: unleash_store::PolicyIsolationMode,
    policy_version: String,
    reason: String,
    #[serde(default)]
    provider_probe_mandate: Option<unleash_store::ProviderProbeMandateChange>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigureGuardPayload {
    config: Value,
}

fn invalid_security_admin_command(command_id: CommandId) -> IpcError {
    IpcError::new(
        ErrorCode::InvalidArgument,
        None,
        "Commande administrative invalide ou non prise en charge",
        RetryClass::Never,
    )
    .with_command_id(command_id)
}

fn prepare_policy_command(
    state: &DaemonRuntimeState,
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
) -> Result<PreparedCommand, IpcError> {
    let caller = CallerAuthority {
        actor_id: session.actor_id.clone(),
        role: CallerRole::PolicyAdmin,
    };
    let raw = Value::Object(cmd.payload.clone());
    let (kind, mutation) = prepare_policy_mutation(&cmd, raw, caller, state.authority_generation)?;
    Ok(simple_prepared_command(
        session,
        cmd,
        kind,
        ReceiptState::Accepted,
        None,
        mutation,
        Vec::new(),
    ))
}

fn prepare_guard_command(
    state: &DaemonRuntimeState,
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
) -> Result<PreparedCommand, IpcError> {
    let caller = CallerAuthority {
        actor_id: session.actor_id.clone(),
        role: CallerRole::PolicyAdmin,
    };
    let raw = Value::Object(cmd.payload.clone());
    let (kind, mutation) = prepare_guard_mutation(state, &cmd, raw, caller)?;
    Ok(simple_prepared_command(
        session,
        cmd,
        kind,
        ReceiptState::Accepted,
        None,
        mutation,
        Vec::new(),
    ))
}

fn prepare_guard_mutation(
    state: &DaemonRuntimeState,
    cmd: &CommandEnvelope,
    raw: Value,
    caller: CallerAuthority,
) -> Result<(AggregateKind, CommandMutation), IpcError> {
    let invalid = || invalid_security_admin_command(cmd.command_id);
    let payload: ConfigureGuardPayload = serde_json::from_value(raw).map_err(|_| invalid())?;
    if cmd.project_id.is_some()
        || cmd.aggregate_id != state.authority_generation.as_uuid()
        || !has_only_keys(
            &payload.config,
            &[
                "config_id",
                "guard_mode",
                "endpoint",
                "transport",
                "secret_ref_id",
                "evaluate_timeout_ms",
                "health_check_interval_s",
                "decision_cache_max_age_s",
                "fallback_policy_ref",
                "guard_mapping_profile",
                "reason",
            ],
        )
    {
        return Err(invalid());
    }
    let config: unleash_store::GuardConfigInput =
        serde_json::from_value(payload.config).map_err(|_| invalid())?;
    if config.config_id != "default"
        || config.guard_mode != unleash_store::GuardPolicyMode::BrokerOnly
        || config.endpoint.is_some()
        || config.transport != unleash_store::GuardTransport::None
        || config.secret_ref_id.is_some()
        || config.fallback_policy_ref.is_some()
        || config.guard_mapping_profile != "none_accepted"
        || config.reason.len() > 1024
    {
        return Err(invalid());
    }
    Ok((
        AggregateKind::GuardConfig,
        CommandMutation::ConfigureGuard { config, caller },
    ))
}

fn prepare_policy_mutation(
    cmd: &CommandEnvelope,
    raw: Value,
    caller: CallerAuthority,
    generation: unleash_domain::AuthorityGeneration,
) -> Result<(AggregateKind, CommandMutation), IpcError> {
    let invalid = || invalid_security_admin_command(cmd.command_id);
    if raw
        .get("provider_probe_mandate")
        .is_some_and(Value::is_null)
    {
        return Err(invalid());
    }
    let payload: SetPolicyPayload = serde_json::from_value(raw).map_err(|_| invalid())?;
    match payload.scope_kind {
        unleash_store::PolicyScopeKind::Global
            if payload.scope_id == "global"
                && cmd.project_id.is_none()
                && cmd.aggregate_id == generation.as_uuid() => {}
        unleash_store::PolicyScopeKind::Project
            if cmd.project_id.is_some_and(|id| {
                id.to_string() == payload.scope_id && id.as_uuid() == cmd.aggregate_id
            }) => {}
        _ => return Err(invalid()),
    }
    if payload.reason.len() > 1024 || payload.policy_version.len() > 128 {
        return Err(invalid());
    }
    let mutation = if let Some(mandate) = payload.provider_probe_mandate {
        CommandMutation::SetPolicyWithProviderProbeMandate {
            scope_kind: payload.scope_kind,
            scope_id: payload.scope_id,
            isolation_mode: payload.isolation_mode,
            policy_version: payload.policy_version,
            reason: payload.reason,
            caller,
            mandate,
        }
    } else {
        CommandMutation::SetPolicy {
            scope_kind: payload.scope_kind,
            scope_id: payload.scope_id,
            isolation_mode: payload.isolation_mode,
            policy_version: payload.policy_version,
            reason: payload.reason,
            caller,
        }
    };
    Ok((AggregateKind::SecurityPolicy, mutation))
}

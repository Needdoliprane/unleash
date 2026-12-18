// SPDX-License-Identifier: Apache-2.0
//! Handlers IPC pour AI-Guard, approbations/autorisations, secrets, backups,
//! reprise (`recovery`), réconciliation, déclassification et isolation.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, OnceLock, PoisonError};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Mutex as AsyncMutex;
use unleash_domain::states::daemon::transition_daemon_mode;
use unleash_domain::{
    ActionId, AuthorityGeneration, BackupId, CommandId, DaemonMode, EvidenceId, ProjectId,
    ReceiptId, RestoreId, Revision, Sequence, Sha256Digest, TimestampMs,
};
use unleash_protocol::dto::{
    ApprovalDecision as DtoApprovalDecision, BeginSecretImportPayload,
    GetSecretReferenceStatusQuery, GetSecretReferenceStatusResponse, ReconcileActionOutcome,
    ReconcileActionPayload, RecordDeclassificationDecisionPayload,
    RemoteRevocationState as DtoRemoteRevocationState, ResolveActionApprovalPayload,
    ResolveActionOutcomePayload, RestoreBackupPayload, ResumeRecoveredInvocationPayload,
    ResumeSubjectPayload, RevocationScope, RevokeSecretReferencePayload, RevokeSubjectPayload,
    ScopeKind, SecretImportClientKind as DtoSecretImportClientKind,
    SecretReferenceState as DtoSecretReferenceState, SecretReferenceStatusProjection,
    SetSecretReferencePayload, SuspendSubjectPayload, ValidateBackupPayload,
};
use unleash_protocol::{
    ClientKind, CommandEnvelope, CommandReceipt, ErrorCode, EventCursor, IpcError, MAX_FRAME_BYTES,
    QueryEnvelope, QueryResponse, ReasonCode, ReceiptState, RetryClass, canonical_sha256,
    compute_command_digest_v2,
};
use unleash_store::decisions::{DeclassificationVerdict, RecordDeclassificationDecisionRequest};
use unleash_store::restore::{
    MaintenanceRestoreManifest, RestoreRequestState, read_maintenance_manifest,
    read_restore_barrier_manifest, remove_restore_barrier_file, write_restore_barrier_manifest,
};
use unleash_store::security_recovery_ext::{
    BeginSecretImportRequest, CompleteSecretImportRequest, ResumeRecoveredInvocationRequest,
    SecretImportClientKind,
};
use unleash_store::{
    ActionOutcomeDisposition, AggregateKind, ApprovalDecision, CallerAuthority, CallerRole,
    CommandMutation, ExecutorInventoryItem, ExecutorNeutralizer, ReceiptInspectionOutcome,
    ReconcileOutcome, RestoreBackupRequest, SecretReferenceInput, SnapshotProjection, StoreConfig,
    StoreError, SubjectKind, UnleashStore, ValidateBackupReport, WriteCriticality,
    bound_recovery_report_to_budget, encoded_json_bytes,
};
use uuid::Uuid;

use crate::auth::AuthenticatedSession;
use crate::error::store_error_to_ipc_error;
use crate::executors::{ExecutorDrainPort, RendezvousExecutorController};

use super::core_admin::{
    WireCommandPreflight, acquire_wire_command_lock, finalize_page, invalid_command_arg,
    not_found_projection, parse_opt_project_id, parse_page_params, preflight_wire_command_blocking,
    preflight_wire_command_conn, read_daemon_row_conn, read_snapshot_projection,
    record_wire_sidecar_blocking,
};
use super::{
    DaemonRuntimeState, DispatchRequest, DispatchResponse, PreparedCommand, StoreCommitError,
    access_denied_projection, commit_prepared_raw, decode_command_payload, decode_query_payload,
    has_only_keys, internal_ipc_error, invalid_projection, is_indeterminate_storage_error,
    projection_response, publish_command_events, publish_committed_events_ordered,
    publish_existing_receipt_cursor, query_projection_response, run_prepared_command,
    simple_prepared_command, split_commit_outcome,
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
        "GetSecretReferenceStatus" => {
            Some(query_secret_reference_status(state, session, query).await)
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
        "BeginSecretImport" => Some(handle_begin_secret_import(state, session, cmd).await),
        "SetSecretReference" => Some(handle_set_secret_reference(state, session, cmd).await),
        "RevokeSecretReference" => Some(handle_revoke_secret_reference(state, session, cmd).await),
        "ValidateBackup" => Some(handle_validate_backup(state, session, cmd).await),
        "RestoreBackup" => Some(handle_restore_backup(state, session, cmd).await),
        "ResolveActionApproval" => Some(handle_resolve_action_approval(state, session, cmd).await),
        "ReconcileAction" => Some(handle_reconcile_action(state, session, cmd).await),
        "ResolveActionOutcome" => Some(handle_resolve_action_outcome(state, session, cmd).await),
        "ResumeRecoveredInvocation" => {
            Some(handle_resume_recovered_invocation(state, session, cmd).await)
        }
        "SuspendSubject" | "ResumeSubject" | "RevokeSubject" => {
            Some(handle_subject_transition(state, session, cmd).await)
        }
        "RecordDeclassificationDecision" => {
            Some(handle_record_declassification_decision(state, session, cmd).await)
        }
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
    let (value, cursor) = match name.as_str() {
        "ReadPolicySummary" => {
            let mut snapshot = tokio::task::spawn_blocking(move || {
                store
                    .read_policy_summary_snapshot(project_id)
                    .map_err(|e| store_error_to_ipc_error(&e, None))
            })
            .await
            .map_err(|_| internal_ipc_error("Lecture de projection interrompue", None))??;
            if let Some(guard) = &mut snapshot.value.guard_config {
                crate::guard_runtime::inspect_live_guard_health(state, guard).await;
            }
            projection_response(snapshot)?
        }
        "ReadGuardHealth" => {
            let mut snapshot = tokio::task::spawn_blocking(move || {
                store
                    .read_policy_summary_snapshot(None)
                    .map_err(|e| store_error_to_ipc_error(&e, None))
            })
            .await
            .map_err(|_| internal_ipc_error("Lecture de projection interrompue", None))??;
            let guard_value = if let Some(mut guard) = snapshot.value.guard_config.take() {
                crate::guard_runtime::inspect_live_guard_health(state, &mut guard).await;
                Some(json!({
                    "guard_mode": guard.guard_mode,
                    "guard_mapping_profile": guard.guard_mapping_profile,
                    "health_status": guard.health_status,
                    "negotiated_version": guard.negotiated_version,
                    "capabilities": guard.capabilities,
                    "last_health_check_ms": guard.last_health_check_ms,
                }))
            } else {
                None
            };
            projection_response(SnapshotProjection {
                value: guard_value,
                cursor: snapshot.cursor,
            })?
        }
        "InspectRecovery" => {
            let req_id = query.request_id;
            tokio::task::spawn_blocking(move || -> Result<(Value, EventCursor), IpcError> {
                let mut snapshot = store
                    .inspect_recovery_snapshot()
                    .map_err(|e| store_error_to_ipc_error(&e, None))?;
                let cursor = snapshot.cursor;
                bound_recovery_report_to_budget(&mut snapshot.value, MAX_FRAME_BYTES, |report| {
                    let response = QueryResponse {
                        request_id: req_id,
                        watermark: Some(cursor),
                        result: serde_json::to_value(report)?,
                    };
                    encoded_json_bytes(&response)
                })
                .map_err(|e| store_error_to_ipc_error(&e, None))?;
                projection_response(snapshot)
            })
            .await
            .map_err(|_| internal_ipc_error("Lecture de projection interrompue", None))??
        }
        _ => return Err(invalid_projection()),
    };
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

fn is_valid_secret_ref_handle(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 256 || trimmed != raw {
        return false;
    }
    if trimmed
        .bytes()
        .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    !(lower.contains("://")
        || trimmed.contains('@')
        || trimmed.starts_with("sk-")
        || trimmed.starts_with("sk_live_")
        || trimmed.starts_with("ghp_")
        || trimmed.starts_with("xoxb-")
        || trimmed.starts_with("AKIA"))
}

fn normalize_guard_transport_alias(
    config_json: &mut Value,
    allow_loopback: bool,
    command_id: CommandId,
) -> Result<bool, IpcError> {
    let mut http_transport_alias = false;
    if let Some(transport_val) = config_json.get_mut("transport")
        && let Some(transport_str) = transport_val.as_str()
    {
        match transport_str {
            "http" => {
                if !allow_loopback {
                    return Err(invalid_security_admin_command(command_id));
                }
                http_transport_alias = true;
                *transport_val = Value::String(String::from("https_tls"));
            }
            "https" => {
                *transport_val = Value::String(String::from("https_tls"));
            }
            "unix_socket" => return Err(invalid_security_admin_command(command_id)),
            _ => {}
        }
    }
    Ok(http_transport_alias)
}

fn validate_external_guard_config(
    config: &mut unleash_store::GuardConfigInput,
    http_transport_alias: bool,
    allow_loopback: bool,
    has_pinned_mtls_dir: bool,
    command_id: CommandId,
) -> Result<(), IpcError> {
    let invalid = || invalid_security_admin_command(command_id);
    if !matches!(
        config.transport,
        unleash_store::GuardTransport::HttpsTls | unleash_store::GuardTransport::HttpsMtls
    ) {
        return Err(invalid());
    }
    let Some(raw_ep) = config.endpoint.take() else {
        return Err(invalid());
    };
    let trimmed_ep = raw_ep.trim().to_owned();
    if trimmed_ep.is_empty()
        || trimmed_ep.len() > 1024
        || (config.transport == unleash_store::GuardTransport::HttpsMtls
            && (!trimmed_ep.starts_with("https://")
                || (!has_pinned_mtls_dir
                    && config
                        .secret_ref_id
                        .as_deref()
                        .map(str::trim)
                        .is_none_or(str::is_empty))))
        || (http_transport_alias && !trimmed_ep.starts_with("http://"))
    {
        return Err(invalid());
    }
    unleash_guard_adapter::GuardAdapterConfig::builder(&trimmed_ep)
        .allow_loopback_http(allow_loopback)
        .build()
        .map_err(|_| invalid())?;
    config.endpoint = Some(trimmed_ep);

    crate::guard_runtime::parse_mapping_profile(&config.guard_mapping_profile)
        .map_err(|_| invalid())?;

    if config.guard_mode == unleash_store::GuardPolicyMode::GuardRequired {
        if config.fallback_policy_ref.is_some() {
            return Err(invalid());
        }
    } else {
        let fb = config
            .fallback_policy_ref
            .as_deref()
            .map(str::trim)
            .ok_or_else(invalid)?;
        if fb != crate::guard_runtime::PREAUTHORIZED_FALLBACK_POLICY_REF {
            return Err(invalid());
        }
        config.fallback_policy_ref = Some(fb.to_owned());
    }
    Ok(())
}

fn prepare_guard_mutation(
    state: &DaemonRuntimeState,
    cmd: &CommandEnvelope,
    raw: Value,
    caller: CallerAuthority,
) -> Result<(AggregateKind, CommandMutation), IpcError> {
    let invalid = || invalid_security_admin_command(cmd.command_id);
    let mut payload: ConfigureGuardPayload = serde_json::from_value(raw).map_err(|_| invalid())?;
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
    let allow_loopback = crate::guard_runtime::allow_loopback_http_guard(state);
    let http_transport_alias =
        normalize_guard_transport_alias(&mut payload.config, allow_loopback, cmd.command_id)?;
    let mut config: unleash_store::GuardConfigInput =
        serde_json::from_value(payload.config).map_err(|_| invalid())?;
    if config.config_id != "default"
        || config.reason.trim().is_empty()
        || config.reason.len() > 1024
        || !(100..=60_000).contains(&config.evaluate_timeout_ms)
        || !(5..=3_600).contains(&config.health_check_interval_s)
        || config.decision_cache_max_age_s > 3_600
    {
        return Err(invalid());
    }
    if let Some(ref sref_id) = config.secret_ref_id
        && !is_valid_secret_ref_handle(sref_id)
    {
        return Err(invalid());
    }
    match config.guard_mode {
        unleash_store::GuardPolicyMode::BrokerOnly => {
            if config.endpoint.is_some()
                || config.transport != unleash_store::GuardTransport::None
                || config.secret_ref_id.is_some()
                || config.fallback_policy_ref.is_some()
                || config.guard_mapping_profile != "none_accepted"
                || http_transport_alias
            {
                return Err(invalid());
            }
        }
        unleash_store::GuardPolicyMode::GuardRequired
        | unleash_store::GuardPolicyMode::GuardOptional => {
            let has_pinned_mtls_dir = crate::guard_runtime::pinned_guard_mtls_dir(state).is_some();
            validate_external_guard_config(
                &mut config,
                http_transport_alias,
                allow_loopback,
                has_pinned_mtls_dir,
                cmd.command_id,
            )?;
        }
    }
    crate::guard_runtime::check_guard_pin(
        crate::guard_runtime::pinned_guard_endpoint(state).as_deref(),
        Some((config.guard_mode, config.endpoint.as_deref())),
    )
    .map_err(|_| invalid())?;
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

// ============================================================================
// Wave 3B-A : 14 opérations security_recovery (1 query + 13 commands)
// ============================================================================

const DEFAULT_SECRET_STATUS_PAGE_SIZE: u32 = 50;
const SECRET_IMPORT_DEFAULT_TTL_MS: u64 = 600_000;

fn scope_kind_as_str(kind: ScopeKind) -> &'static str {
    match kind {
        ScopeKind::Global => "global",
        ScopeKind::User => "user",
        ScopeKind::Project => "project",
        ScopeKind::Repository => "repository",
        ScopeKind::Workspace => "workspace",
        _ => "unknown",
    }
}

fn parse_dto_scope_kind(raw: &str) -> Result<ScopeKind, StoreError> {
    match raw {
        "global" => Ok(ScopeKind::Global),
        "user" => Ok(ScopeKind::User),
        "project" => Ok(ScopeKind::Project),
        "repository" => Ok(ScopeKind::Repository),
        "workspace" => Ok(ScopeKind::Workspace),
        other => Err(StoreError::InvariantViolation(format!(
            "scope_kind inconnu : '{other}'"
        ))),
    }
}

fn parse_dto_secret_state(raw: &str) -> Result<DtoSecretReferenceState, StoreError> {
    match raw {
        "pending_import" => Ok(DtoSecretReferenceState::PendingImport),
        "active" => Ok(DtoSecretReferenceState::Active),
        "locked" => Ok(DtoSecretReferenceState::Locked),
        "revoked_local" => Ok(DtoSecretReferenceState::RevokedLocal),
        "revoked_remote" => Ok(DtoSecretReferenceState::RevokedRemote),
        other => Err(StoreError::InvariantViolation(format!(
            "statut secret_references inconnu : '{other}'"
        ))),
    }
}

fn parse_dto_remote_revocation_state(raw: &str) -> Result<DtoRemoteRevocationState, StoreError> {
    match raw {
        "not_applicable" => Ok(DtoRemoteRevocationState::NotApplicable),
        "unsupported" => Ok(DtoRemoteRevocationState::Unsupported),
        "pending" => Ok(DtoRemoteRevocationState::Pending),
        "confirmed" => Ok(DtoRemoteRevocationState::Confirmed),
        "failed" => Ok(DtoRemoteRevocationState::Failed),
        other => Err(StoreError::InvariantViolation(format!(
            "remote_revocation_state inconnu : '{other}'"
        ))),
    }
}

fn has_embedded_url_userinfo(trimmed: &str) -> bool {
    let mut rest = trimmed;
    while let Some(scheme_pos) = rest.find("://") {
        let after_scheme = scheme_pos.saturating_add(3);
        let Some(after) = rest.get(after_scheme..) else {
            break;
        };
        let authority_end = after
            .find(|c: char| {
                c.is_whitespace()
                    || matches!(c, '/' | '?' | '#' | '"' | '\'' | ')' | '>' | ',' | ';')
            })
            .unwrap_or(after.len());
        let authority = after.get(..authority_end).unwrap_or("");
        if let Some(at_pos) = authority.rfind('@')
            && authority.get(..at_pos).is_some_and(|u| !u.is_empty())
            && authority
                .get(at_pos.saturating_add(1)..)
                .is_some_and(|h| !h.is_empty())
        {
            return true;
        }
        rest = after.get(authority_end..).unwrap_or("");
    }
    false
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

const CANONICAL_OPAQUE_SECRET_PREFIXES: &[&str] = &[
    "os-secret:",
    "keychain://",
    "keychain:",
    "vault://",
    "vault:",
    "env-ref:",
];

fn canonical_opaque_ref_body(trimmed: &str) -> Option<&str> {
    let lower = trimmed.to_ascii_lowercase();
    for prefix in CANONICAL_OPAQUE_SECRET_PREFIXES {
        if lower.starts_with(prefix) {
            return trimmed.get(prefix.len()..);
        }
    }
    None
}

fn has_known_raw_secret_prefix(trimmed: &str) -> bool {
    let lower = trimmed.to_ascii_lowercase();
    trimmed.starts_with("sk-")
        || trimmed.starts_with("sk_live_")
        || trimmed.starts_with("sk_test_")
        || trimmed.starts_with("rk_live_")
        || trimmed.starts_with("rk_test_")
        || trimmed.starts_with("pk_live_")
        || trimmed.starts_with("pk_test_")
        || trimmed.starts_with("whsec_")
        || trimmed.starts_with("ghp_")
        || trimmed.starts_with("gho_")
        || trimmed.starts_with("ghu_")
        || trimmed.starts_with("ghs_")
        || trimmed.starts_with("ghr_")
        || trimmed.starts_with("github_pat_")
        || trimmed.starts_with("glpat-")
        || trimmed.starts_with("glsa_")
        || trimmed.starts_with("gldt-")
        || trimmed.starts_with("npm_")
        || trimmed.starts_with("hf_")
        || trimmed.starts_with("pypi-")
        || trimmed.starts_with("ya29.")
        || trimmed.starts_with("eyJ")
        || trimmed.starts_with("xoxb-")
        || trimmed.starts_with("xoxp-")
        || trimmed.starts_with("xoxa-")
        || trimmed.starts_with("xoxr-")
        || trimmed.starts_with("xoxs-")
        || trimmed.starts_with("AIza")
        || trimmed.starts_with("AKIA")
        || trimmed.starts_with("ASIA")
        || lower.starts_with("bearer ")
        || lower.starts_with("basic ")
}

fn matches_sensitive_kv_at(prev_char: Option<char>, key: &str, after_key: &str) -> bool {
    if !is_sensitive_kv_key(key) {
        return false;
    }
    if let Some(opening_quote) = prev_char.filter(|c| matches!(*c, '"' | '\''))
        && let Some(after_quote) = after_key.strip_prefix(opening_quote)
        && let Some(after_colon) = after_quote
            .trim_start_matches([' ', '\t'])
            .strip_prefix(':')
    {
        let rhs = after_colon.trim_start_matches([' ', '\t']);
        if !rhs.is_empty()
            && !rhs.starts_with("null")
            && !rhs.starts_with("\"\"")
            && !rhs.starts_with("''")
            && !matches!(rhs.chars().next(), Some(',' | '}' | ']'))
        {
            return true;
        }
    }
    let after_key_ws = after_key.trim_start_matches([' ', '\t']);
    if after_key_ws.starts_with('=') {
        return true;
    }
    let norm_key = key.to_ascii_lowercase().replace('-', "_");
    if matches!(norm_key.as_str(), "authorization" | "proxy_authorization")
        && let Some(after_colon) = after_key_ws.strip_prefix(':')
    {
        let rhs_lower = after_colon
            .trim_start_matches([' ', '\t'])
            .to_ascii_lowercase();
        if rhs_lower
            .strip_prefix("bearer")
            .is_some_and(|rest| rest.starts_with(char::is_whitespace))
            || rhs_lower
                .strip_prefix("basic")
                .is_some_and(|rest| rest.starts_with(char::is_whitespace))
        {
            return true;
        }
    }
    false
}

fn has_sensitive_kv_assignment(trimmed: &str) -> bool {
    let mut i = 0;
    while let Some(slice) = trimmed.get(i..) {
        if slice.is_empty() {
            break;
        }
        let prev_char = trimmed.get(..i).and_then(|head| head.chars().next_back());
        let prev_ok = prev_char.is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_' && c != '-');
        if prev_ok {
            let key_len = slice
                .char_indices()
                .take_while(|(_, c)| c.is_ascii_alphanumeric() || matches!(*c, '_' | '-'))
                .last()
                .map_or(0, |(idx, c)| idx + c.len_utf8());
            if key_len > 0
                && let Some(key) = slice.get(..key_len)
                && let Some(after_key) = slice.get(key_len..)
                && matches_sensitive_kv_at(prev_char, key, after_key)
            {
                return true;
            }
        }
        let Some(ch) = slice.chars().next() else {
            break;
        };
        i += ch.len_utf8();
    }
    false
}

fn looks_like_raw_secret(value: &str) -> bool {
    let trimmed = value.trim();
    let upper = trimmed.to_ascii_uppercase();
    if upper.contains("-----BEGIN ") || upper.contains("PRIVATE KEY") {
        return true;
    }
    if has_embedded_url_userinfo(trimmed) || has_sensitive_kv_assignment(trimmed) {
        return true;
    }
    if let Some(body) = canonical_opaque_ref_body(trimmed) {
        let trimmed_body = body.trim_start_matches('/');
        return body.contains('@')
            || body.contains('=')
            || has_known_raw_secret_prefix(body)
            || has_known_raw_secret_prefix(trimmed_body);
    }
    has_known_raw_secret_prefix(trimmed)
}

fn reject_if_raw_secret(
    command_id: CommandId,
    field_label: &str,
    value: &str,
) -> Result<(), IpcError> {
    if looks_like_raw_secret(value) {
        return Err(invalid_command_arg(
            command_id,
            &format!("Champ '{field_label}' refusé : aucun secret brut admis"),
        ));
    }
    Ok(())
}

fn access_denied_cmd(command_id: CommandId, message: &str) -> IpcError {
    IpcError::from_reason(ReasonCode::AccessDenied, message).with_command_id(command_id)
}

// ---------------------------------------------------------------------------
// 1. GetSecretReferenceStatus (query — ZÉRO octet secret ni opaque_secret_ref)
// ---------------------------------------------------------------------------

async fn query_secret_reference_status(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: GetSecretReferenceStatusQuery = decode_query_payload(query)?;
    let (offset, limit) = parse_page_params(
        input.page_size,
        input.opaque_cursor.as_deref(),
        DEFAULT_SECRET_STATUS_PAGE_SIZE,
    )?;
    validate_secret_status_scope(&input, query.project_id, session.allowed_projects.as_ref())?;

    let store = Arc::clone(&state.store);
    let proj_filter = query.project_id;
    let allowed = session.allowed_projects.clone();

    let snapshot = tokio::task::spawn_blocking(move || {
        read_snapshot_projection(&store, move |conn| {
            read_secret_status_page_conn(conn, &input, proj_filter, allowed.as_ref(), offset, limit)
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Tâche GetSecretReferenceStatus interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}

fn validate_secret_status_scope(
    input: &GetSecretReferenceStatusQuery,
    query_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(), IpcError> {
    if let Some(allowed_set) = allowed {
        if let Some(sk) = input.scope_kind
            && sk != ScopeKind::Project
        {
            return Err(access_denied_projection());
        }
        if input.scope_kind == Some(ScopeKind::Project)
            && let Some(ref sid) = input.scope_id
        {
            let pid: ProjectId = sid.parse().map_err(|_| invalid_projection())?;
            if !allowed_set.contains(&pid) {
                return Err(access_denied_projection());
            }
        }
    }
    if let Some(sk) = input.scope_kind {
        if sk != ScopeKind::Project && query_project.is_some() {
            return Err(invalid_projection());
        }
        if sk == ScopeKind::Project
            && let Some(ref sid) = input.scope_id
        {
            let pid: ProjectId = sid.parse().map_err(|_| invalid_projection())?;
            if query_project.is_some_and(|q| q != pid) {
                return Err(invalid_projection());
            }
        }
    }
    Ok(())
}

fn read_secret_status_page_conn(
    conn: &Connection,
    input: &GetSecretReferenceStatusQuery,
    proj_filter: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    offset: usize,
    limit: usize,
) -> Result<GetSecretReferenceStatusResponse, StoreError> {
    let scope_kind_filter = input.scope_kind.map(scope_kind_as_str);
    // INV-048 / REQ-SEC-003 : ne JAMAIS sélectionner `opaque_secret_ref`.
    let mut stmt = conn.prepare(
        "SELECT secret_ref_id, namespace, purpose, secret_kind, target_kind, target_id,
                scope_kind, scope_id, backend_kind, status, local_revoked_at_ms,
                remote_revocation_state, revision, created_at_ms, updated_at_ms
         FROM secret_references
         WHERE (?1 IS NULL OR secret_ref_id = ?1)
           AND (?2 IS NULL OR namespace = ?2)
           AND (?3 IS NULL OR target_kind = ?3)
           AND (?4 IS NULL OR target_id = ?4)
           AND (?5 IS NULL OR scope_kind = ?5)
           AND (?6 IS NULL OR scope_id = ?6)
         ORDER BY secret_ref_id ASC",
    )?;
    let mut rows = stmt.query(params![
        input.secret_ref_id,
        input.namespace,
        input.target_kind,
        input.target_id,
        scope_kind_filter,
        input.scope_id
    ])?;

    let mut filtered = Vec::new();
    while let Some(r) = rows.next()? {
        let sk_raw: String = r.get(6)?;
        let scope_id: String = r.get(7)?;
        let scope_kind = parse_dto_scope_kind(&sk_raw)?;
        let row_project = if scope_kind == ScopeKind::Project {
            Some(scope_id.parse::<ProjectId>()?)
        } else {
            None
        };
        if let Some(allowed_set) = allowed
            && !row_project.is_some_and(|pid| allowed_set.contains(&pid))
        {
            continue;
        }
        if let Some(filter_pid) = proj_filter
            && row_project != Some(filter_pid)
        {
            continue;
        }
        let status_raw: String = r.get(9)?;
        let remote_raw: String = r.get(11)?;
        filtered.push(SecretReferenceStatusProjection {
            secret_ref_id: r.get(0)?,
            namespace: r.get(1)?,
            purpose: r.get(2)?,
            secret_kind: r.get(3)?,
            target_kind: r.get(4)?,
            target_id: r.get(5)?,
            scope_kind,
            scope_id,
            backend_kind: r.get(8)?,
            status: parse_dto_secret_state(&status_raw)?,
            local_revoked_at_ms: r.get(10)?,
            remote_revocation_state: parse_dto_remote_revocation_state(&remote_raw)?,
            revision: u64::try_from(r.get::<_, i64>(12)?).unwrap_or(0),
            created_at_ms: r.get(13)?,
            updated_at_ms: r.get(14)?,
        });
    }

    let slice: Vec<SecretReferenceStatusProjection> = filtered
        .into_iter()
        .skip(offset)
        .take(limit.saturating_add(1))
        .collect();
    let (items, next_cursor) = finalize_page(slice, offset, limit);
    Ok(GetSecretReferenceStatusResponse { items, next_cursor })
}

// ---------------------------------------------------------------------------
// 2. BeginSecretImport (command)
// ---------------------------------------------------------------------------

fn validate_begin_secret_import_args(
    cmd: &CommandEnvelope,
    payload: &BeginSecretImportPayload,
) -> Result<(), IpcError> {
    let cid = cmd.command_id;
    if cmd.aggregate_id.is_nil() {
        return Err(invalid_command_arg(
            cid,
            "BeginSecretImport requiert aggregate_id non nul",
        ));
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
    reject_if_raw_secret(cid, "namespace", &payload.namespace)?;
    reject_if_raw_secret(cid, "purpose", &payload.purpose)?;
    reject_if_raw_secret(cid, "target_kind", &payload.target_kind)?;
    if let Some(ref sk) = payload.secret_kind {
        reject_if_raw_secret(cid, "secret_kind", sk)?;
    }
    if let Some(ref tid) = payload.target_id {
        reject_if_raw_secret(cid, "target_id", tid)?;
    }
    if let Some(ref sid) = payload.scope_id {
        reject_if_raw_secret(cid, "scope_id", sid)?;
    }
    if payload.namespace.trim().is_empty()
        || payload.purpose.trim().is_empty()
        || payload.target_kind.trim().is_empty()
    {
        return Err(invalid_command_arg(
            cid,
            "BeginSecretImport : namespace, purpose et target_kind obligatoires",
        ));
    }
    Ok(())
}

async fn handle_begin_secret_import(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let _wire_guard = acquire_wire_command_lock(&session.actor_id, cid).await;
    let payload: BeginSecretImportPayload =
        decode_command_payload(cmd, "Payload BeginSecretImport invalide")?;
    let wire_digest =
        match preflight_wire_command_blocking(&state.store, &session.actor_id, cmd, true).await? {
            WireCommandPreflight::Replay(replay) => return Ok(replay),
            WireCommandPreflight::Proceed(d) | WireCommandPreflight::ProceedExistingReceipt(d) => d,
        };
    validate_begin_secret_import_args(cmd, &payload)?;

    let (scope_kind, scope_id) = resolve_secret_scope(
        cid,
        cmd.project_id,
        payload.scope_kind,
        payload.scope_id.as_deref(),
    )?;

    let client_kind = match payload.client_kind {
        Some(DtoSecretImportClientKind::GuiNative) => SecretImportClientKind::GuiNative,
        Some(DtoSecretImportClientKind::Tui) => SecretImportClientKind::Tui,
        Some(DtoSecretImportClientKind::Cli) => SecretImportClientKind::Cli,
        Some(_) => {
            return Err(invalid_command_arg(
                cid,
                "client_kind non reconnu pour BeginSecretImport",
            ));
        }
        None => match session.client_kind {
            ClientKind::Gui => SecretImportClientKind::GuiNative,
            ClientKind::Tui => SecretImportClientKind::Tui,
            _ => SecretImportClientKind::Cli,
        },
    };

    let req = BeginSecretImportRequest {
        command_id: cmd.command_id,
        request_id: cmd.request_id,
        actor_id: session.actor_id.clone(),
        authority_generation: cmd.authority_generation,
        import_session_id: cmd.aggregate_id.to_string(),
        namespace: payload.namespace,
        purpose: payload.purpose,
        secret_kind: payload
            .secret_kind
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| String::from("api_key")),
        target_kind: payload.target_kind,
        target_id: payload
            .target_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| cmd.aggregate_id.to_string()),
        scope_kind,
        scope_id,
        client_kind,
        ttl_ms: SECRET_IMPORT_DEFAULT_TTL_MS,
    };

    let store = Arc::clone(&state.store);
    let commit = tokio::task::spawn_blocking(move || store.begin_secret_import(req))
        .await
        .map_err(|_| internal_ipc_error("Exécution BeginSecretImport interrompue", Some(cid)))?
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

fn resolve_secret_scope(
    cid: CommandId,
    cmd_project: Option<ProjectId>,
    scope_kind: Option<ScopeKind>,
    scope_id: Option<&str>,
) -> Result<(String, String), IpcError> {
    let effective_kind = scope_kind.unwrap_or(if cmd_project.is_some() {
        ScopeKind::Project
    } else {
        ScopeKind::User
    });
    match (effective_kind, cmd_project) {
        (ScopeKind::Project, Some(pid)) => {
            if let Some(sid) = scope_id
                && sid != pid.to_string()
            {
                return Err(invalid_command_arg(
                    cid,
                    "scope_id projet divergent de project_id",
                ));
            }
            Ok((String::from("project"), pid.to_string()))
        }
        (ScopeKind::User, None) => {
            let sid = scope_id.unwrap_or("default");
            if sid.trim().is_empty() {
                return Err(invalid_command_arg(cid, "scope_id utilisateur vide"));
            }
            Ok((String::from("user"), sid.to_owned()))
        }
        _ => Err(invalid_command_arg(
            cid,
            "Combinaison scope_kind / project_id invalide pour cette opération secrète",
        )),
    }
}

// ---------------------------------------------------------------------------
// 3. SetSecretReference (command)
// ---------------------------------------------------------------------------

fn validate_set_secret_reference_args(
    cmd: &CommandEnvelope,
    payload: &SetSecretReferencePayload,
) -> Result<(), IpcError> {
    let cid = cmd.command_id;
    if cmd.aggregate_id.is_nil() {
        return Err(invalid_command_arg(
            cid,
            "SetSecretReference requiert aggregate_id non nul",
        ));
    }
    let opaque_raw = payload.opaque_secret_ref.as_opaque_str();
    if opaque_raw.trim().is_empty()
        || opaque_raw.contains(char::is_whitespace)
        || looks_like_raw_secret(opaque_raw)
    {
        return Err(invalid_command_arg(
            cid,
            "Référence opaque invalide : aucun secret brut ni espace admis",
        ));
    }
    reject_if_raw_secret(cid, "target_kind", &payload.target_kind)?;
    reject_if_raw_secret(cid, "target_id", &payload.target_id)?;
    if let Some(ref srid) = payload.secret_ref_id {
        reject_if_raw_secret(cid, "secret_ref_id", srid)?;
        if srid.trim().is_empty() {
            return Err(invalid_command_arg(cid, "secret_ref_id vide"));
        }
    }
    if let Some(ref reason) = payload.reason {
        reject_if_raw_secret(cid, "reason", reason)?;
    }
    Ok(())
}

async fn handle_set_secret_reference(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let payload: SetSecretReferencePayload =
        decode_command_payload(cmd, "Payload SetSecretReference invalide")?;
    if let WireCommandPreflight::Replay(replay) =
        preflight_wire_command_blocking(&state.store, &session.actor_id, cmd, false).await?
    {
        return Ok(replay);
    }
    validate_set_secret_reference_args(cmd, &payload)?;

    let secret_ref_id = payload
        .secret_ref_id
        .clone()
        .unwrap_or_else(|| cmd.aggregate_id.to_string());
    let (scope_kind, scope_id) = resolve_secret_scope(
        cid,
        cmd.project_id,
        payload.scope_kind,
        payload.scope_id.as_deref(),
    )?;

    let store = Arc::clone(&state.store);
    let ref_lookup = secret_ref_id.clone();
    let target_kind_c = payload.target_kind.clone();
    let target_id_c = payload.target_id.clone();
    let scope_kind_c = scope_kind.clone();
    let scope_id_c = scope_id.clone();
    let cmd_proj = cmd.project_id;
    let allowed = session.allowed_projects.clone();
    let meta = tokio::task::spawn_blocking(move || {
        store.read_snapshot(move |conn, _ctx| {
            resolve_secret_reference_metadata_conn(
                conn,
                cid,
                &ref_lookup,
                &target_kind_c,
                &target_id_c,
                &scope_kind_c,
                &scope_id_c,
                cmd_proj,
                allowed.as_ref(),
            )
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture secret_references interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

    let (namespace, purpose, secret_kind, backend_kind, pending_import) = meta?;
    let input = SecretReferenceInput {
        secret_ref_id: secret_ref_id.clone(),
        secret_ref: payload.opaque_secret_ref,
        namespace,
        purpose,
        secret_kind,
        target_kind: payload.target_kind,
        target_id: payload.target_id,
        scope_kind,
        scope_id,
        backend_kind,
    };
    let prepared = simple_prepared_command(
        session,
        cmd.clone(),
        AggregateKind::SecretReference,
        ReceiptState::Completed,
        Some(format!("secret-reference:{secret_ref_id}")),
        CommandMutation::SetSecretReference {
            input,
            caller: CallerAuthority {
                actor_id: session.actor_id.clone(),
                role: CallerRole::PolicyAdmin,
            },
        },
        Vec::new(),
    );
    let receipt = run_prepared_command(state, session, prepared).await?;
    // CDX-UNL-031 : clôturer durablement la session BeginSecretImport associée dans le Store.
    if let Some((import_session_id, expected_revision)) = pending_import {
        let complete_req = CompleteSecretImportRequest {
            command_id: CommandId::from_uuid(Uuid::new_v4()),
            request_id: cmd.request_id,
            actor_id: session.actor_id.clone(),
            authority_generation: cmd.authority_generation,
            import_session_id,
            expected_revision,
            secret_ref_id,
        };
        let store_close = Arc::clone(&state.store);
        let close_res =
            tokio::task::spawn_blocking(move || store_close.complete_secret_import(complete_req))
                .await;
        if let Err(err) = close_res {
            tracing::warn!(error = %err, "Clôture durable CompleteSecretImport interrompue");
        } else if let Ok(Err(err)) = close_res {
            tracing::warn!(error = %err, "Clôture durable CompleteSecretImport non applicable");
        }
    }
    Ok(receipt)
}

type SecretRefResolvedMeta = (String, String, String, String, Option<(String, Revision)>);

#[expect(
    clippy::too_many_arguments,
    reason = "Résolution de métadonnées de référence secrète avec vérification stricte de portée"
)]
fn resolve_secret_reference_metadata_conn(
    conn: &Connection,
    cid: CommandId,
    secret_ref_id: &str,
    target_kind: &str,
    target_id: &str,
    scope_kind: &str,
    scope_id: &str,
    cmd_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Result<SecretRefResolvedMeta, IpcError>, StoreError> {
    let existing: Option<(String, String, String, String, String, String)> = conn
        .query_row(
            "SELECT namespace, purpose, secret_kind, backend_kind, scope_kind, scope_id
             FROM secret_references
             WHERE secret_ref_id = ?1",
            [secret_ref_id],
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
    if let Some((ns, purpose, skind, backend, ex_sk, ex_sid)) = existing {
        if let Some(allowed_set) = allowed
            && (ex_sk != "project"
                || !ex_sid
                    .parse::<ProjectId>()
                    .is_ok_and(|p| allowed_set.contains(&p)))
        {
            return Ok(Err(not_found_projection(
                "Référence secrète introuvable ou masquée",
            )
            .with_command_id(cid)));
        }
        if let Some(pid) = cmd_project {
            if ex_sk != "project" || ex_sid != pid.to_string() {
                return Ok(Err(not_found_projection(
                    "Référence secrète introuvable ou masquée",
                )
                .with_command_id(cid)));
            }
        } else if ex_sk == "project" && (scope_kind != "project" || scope_id != ex_sid) {
            return Ok(Err(invalid_command_arg(
                cid,
                "Une commande globale ne peut pas écraser la portée projet d'une référence secrète existante",
            )));
        }
        return Ok(Ok((ns, purpose, skind, backend, None)));
    }

    let import_meta: Option<(String, String, String, String, i64)> = conn
        .query_row(
            "SELECT import_session_id, namespace, purpose, secret_kind, revision
             FROM secret_import_sessions
             WHERE target_kind = ?1 AND target_id = ?2
               AND scope_kind = ?3 AND scope_id = ?4
               AND state IN ('pending', 'awaiting_input')
             ORDER BY created_at_ms DESC
             LIMIT 1",
            params![target_kind, target_id, scope_kind, scope_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    if let Some((import_session_id, ns, purpose, skind, rev)) = import_meta {
        let revision = Revision::new(u64::try_from(rev).unwrap_or(1));
        return Ok(Ok((
            ns,
            purpose,
            skind,
            String::from("os_keychain"),
            Some((import_session_id, revision)),
        )));
    }

    Ok(Ok((
        target_kind.to_owned(),
        String::from("credential"),
        String::from("opaque_ref"),
        String::from("os_keychain"),
        None,
    )))
}

// ---------------------------------------------------------------------------
// 4. RevokeSecretReference (command)
// ---------------------------------------------------------------------------

async fn lookup_secret_purge_target(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cid: CommandId,
    cmd_proj: Option<ProjectId>,
    secret_ref_id: &str,
) -> Result<Option<(Option<ProjectId>, String)>, IpcError> {
    let store = Arc::clone(&state.store);
    let ref_lookup = secret_ref_id.to_owned();
    let scope_row: Option<(String, String, String)> = tokio::task::spawn_blocking(move || {
        store.read_snapshot(move |conn, _ctx| {
            conn.query_row(
                "SELECT scope_kind, scope_id, opaque_secret_ref FROM secret_references WHERE secret_ref_id = ?1",
                [&ref_lookup],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(StoreError::from_rusqlite)
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture secret_references interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

    let Some((sk, sid, opaque_ref)) = scope_row else {
        return Ok(None);
    };
    if let Some(allowed_set) = &session.allowed_projects
        && (sk != "project"
            || !sid
                .parse::<ProjectId>()
                .is_ok_and(|p| allowed_set.contains(&p)))
    {
        return Err(
            not_found_projection("Référence secrète introuvable ou masquée").with_command_id(cid),
        );
    }
    if let Some(pid) = cmd_proj
        && (sk != "project" || sid != pid.to_string())
    {
        return Err(
            not_found_projection("Référence secrète introuvable ou masquée").with_command_id(cid),
        );
    }
    let proj = if sk == "project" {
        sid.parse::<ProjectId>().ok()
    } else {
        None
    };
    Ok(Some((proj, opaque_ref)))
}

async fn handle_revoke_secret_reference(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let payload: RevokeSecretReferencePayload =
        decode_command_payload(cmd, "Payload RevokeSecretReference invalide")?;
    if let WireCommandPreflight::Replay(replay) =
        preflight_wire_command_blocking(&state.store, &session.actor_id, cmd, false).await?
    {
        return Ok(replay);
    }
    if cmd.aggregate_id.is_nil() {
        return Err(invalid_command_arg(
            cid,
            "RevokeSecretReference requiert aggregate_id non nul",
        ));
    }
    let secret_ref_id = payload
        .secret_ref_id
        .unwrap_or_else(|| cmd.aggregate_id.to_string());
    if secret_ref_id.trim().is_empty() {
        return Err(invalid_command_arg(cid, "secret_ref_id vide"));
    }
    reject_if_raw_secret(cid, "secret_ref_id", &secret_ref_id)?;
    let reason = payload
        .reason
        .unwrap_or_else(|| String::from("révocation de référence secrète demandée via IPC"));
    if reason.trim().is_empty() {
        return Err(invalid_command_arg(cid, "reason vide"));
    }
    reject_if_raw_secret(cid, "reason", &reason)?;

    let purge_target =
        lookup_secret_purge_target(state, session, cid, cmd.project_id, &secret_ref_id).await?;

    let remote_revocation_supported =
        matches!(payload.revocation, Some(RevocationScope::LocalAndRemote));
    let secret_ref_id_for_purge = secret_ref_id.clone();
    let prepared = simple_prepared_command(
        session,
        cmd.clone(),
        AggregateKind::SecretReference,
        ReceiptState::Completed,
        Some(format!("secret-reference:{secret_ref_id}")),
        CommandMutation::RevokeSecretReference {
            secret_ref_id,
            reason,
            caller: CallerAuthority {
                actor_id: session.actor_id.clone(),
                role: CallerRole::PolicyAdmin,
            },
            remote_revocation_supported,
            remote_revocation_confirmed: false,
        },
        Vec::new(),
    );
    let (mut receipt, newly_committed, _, _) =
        super::execute_prepared_command(state, session, prepared).await?;
    if newly_committed
        && let Some((proj, opaque_ref)) = purge_target
        && let Ok(parsed_ref) = unleash_domain::SecretRef::new(&opaque_ref)
    {
        let pending_diag_ref = format!("secret-purge-pending:{secret_ref_id_for_purge}");
        let purged = crate::connector_runtime::purge_revoked_secret_in_keyring(
            state,
            &secret_ref_id_for_purge,
            &parsed_ref,
            proj,
            Some((
                session.actor_id.clone(),
                cid,
                Some(pending_diag_ref.clone()),
            )),
        )
        .await;
        if !purged {
            receipt.result_ref = Some(pending_diag_ref);
        }
    }
    Ok(receipt)
}

// ---------------------------------------------------------------------------
// 5 & 6. ValidateBackup & RestoreBackup (commands globales exclusives)
// ---------------------------------------------------------------------------

const RESTORE_EXECUTOR_DRAIN_TIMEOUT: Duration = Duration::from_secs(6);

struct DaemonExecutorNeutralizer {
    state: Arc<DaemonRuntimeState>,
    check_sqlite_live: bool,
}

impl DaemonExecutorNeutralizer {
    fn inspect_sqlite_live_executors(&self) -> Result<Option<String>, StoreError> {
        let daemon_pid = i64::from(std::process::id());
        self.state.store.read_snapshot(move |conn, _ctx| {
            if let Some(reason) = find_active_dispatch_or_action_conn(conn)? {
                return Ok(Some(reason));
            }
            find_active_worker_or_process_conn(conn, daemon_pid)
        })
    }
}

fn find_active_dispatch_or_action_conn(conn: &Connection) -> Result<Option<String>, StoreError> {
    let active_action: Option<(String, String)> = conn
        .query_row(
            "SELECT action_id, state FROM actions
             WHERE state IN ('dispatching', 'in_flight', 'cancel_requested')
             ORDER BY created_at_ms ASC, rowid ASC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((action_id, act_state)) = active_action {
        return Ok(Some(format!(
            "action externe '{action_id}' toujours active (état '{act_state}')"
        )));
    }

    let open_dispatch: Option<(String, String)> = conn
        .query_row(
            "SELECT dispatch_id, action_id FROM action_dispatches
             WHERE ended_at_ms IS NULL
             ORDER BY started_at_ms ASC, rowid ASC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(open_dispatch.map(|(dispatch_id, action_id)| {
        format!("dispatch externe '{dispatch_id}' (action '{action_id}') sans terminaison attestée")
    }))
}

fn find_active_worker_or_process_conn(
    conn: &Connection,
    daemon_pid: i64,
) -> Result<Option<String>, StoreError> {
    let active_inv: Option<(String, String)> = conn
        .query_row(
            "SELECT i.invocation_id, i.state FROM invocations i
             WHERE i.state IN ('admitted', 'running', 'checkpointing')
               AND (
                 EXISTS(
                   SELECT 1 FROM execution_reservation_owners o
                   JOIN capacity_reservations c ON c.reservation_id = o.reservation_id
                   WHERE o.invocation_id = i.invocation_id
                     AND c.state IN ('held', 'reconciling')
                 )
                 OR EXISTS(
                   SELECT 1 FROM resource_leases l
                   WHERE l.state != 'released'
                     AND (
                       l.owner_id = i.invocation_id
                       OR EXISTS(
                         SELECT 1 FROM invocation_attempts a
                         WHERE a.invocation_id = i.invocation_id
                           AND a.attempt_id = l.owner_id
                       )
                     )
                 )
               )
             ORDER BY i.rowid ASC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((inv_id, inv_state)) = active_inv {
        return Ok(Some(format!(
            "invocation '{inv_id}' toujours active (état '{inv_state}')"
        )));
    }

    for (sql, label) in [
        (
            "SELECT replay_worker_id, state FROM replay_workers
             WHERE state IN ('admitted', 'running', 'checkpointing')
             ORDER BY rowid ASC LIMIT 1",
            "worker de rejeu",
        ),
        (
            "SELECT probe_id, state FROM provider_probes
             WHERE state IN ('admitted', 'running')
             ORDER BY rowid ASC LIMIT 1",
            "sonde modèle",
        ),
        (
            "SELECT terminal_id, state FROM terminal_sessions
             WHERE state IN ('preparing', 'ready', 'busy', 'detached', 'stopping', 'suspect')
             ORDER BY rowid ASC LIMIT 1",
            "session terminale",
        ),
    ] {
        let row: Option<(String, String)> = conn
            .query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        if let Some((id, state)) = row {
            return Ok(Some(format!(
                "{label} '{id}' toujours actif (état '{state}')"
            )));
        }
    }

    let live_proc: Option<(String, Option<i64>)> = conn
        .query_row(
            "SELECT process_id, pid FROM processes
             WHERE state = 'live'
               AND (boot_identity IS NOT NULL OR start_identity IS NOT NULL OR pid IS NULL OR pid != ?1)
             ORDER BY rowid ASC LIMIT 1",
            [daemon_pid],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(live_proc.map(|(proc_id, pid_opt)| {
        format!("processus '{proc_id}' (pid {pid_opt:?}) toujours actif")
    }))
}

impl ExecutorNeutralizer for DaemonExecutorNeutralizer {
    fn inventory_and_neutralize(
        &self,
        _source_authority_generation: AuthorityGeneration,
    ) -> Result<Vec<ExecutorInventoryItem>, StoreError> {
        {
            let mut guard = self
                .state
                .terminal_children
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let mut active_pids = Vec::new();
            let mut retained = Vec::with_capacity(guard.len());
            for mut child in guard.drain(..) {
                if !matches!(child.try_wait(), Ok(Some(_))) {
                    active_pids.push(child.id());
                    retained.push(child);
                }
            }
            *guard = retained;
            if let Some(pid) = active_pids.first() {
                return Err(StoreError::RestorationBlocked(format!(
                    "exécuteur terminal actif (pid {pid}) non neutralisé"
                )));
            }
        }
        let drain_report =
            RendezvousExecutorController.drain_on_stop(&self.state.rendezvous_dir, Duration::ZERO);
        if !drain_report.retained_services.is_empty() || !drain_report.unknown_services.is_empty() {
            return Err(StoreError::RestorationBlocked(format!(
                "services ou exécuteurs non neutralisés : {:?}",
                drain_report
                    .retained_services
                    .iter()
                    .chain(drain_report.unknown_services.iter())
                    .collect::<Vec<_>>()
            )));
        }
        if self.check_sqlite_live
            && let Some(reason) = self.inspect_sqlite_live_executors()?
        {
            return Err(StoreError::RestorationBlocked(reason));
        }
        Ok(Vec::new())
    }
}

struct StaticBlockedNeutralizer {
    reason: String,
}

impl ExecutorNeutralizer for StaticBlockedNeutralizer {
    fn inventory_and_neutralize(
        &self,
        _source_authority_generation: AuthorityGeneration,
    ) -> Result<Vec<ExecutorInventoryItem>, StoreError> {
        Err(StoreError::RestorationBlocked(self.reason.clone()))
    }
}

static RESTORE_ASYNC_LOCK: OnceLock<AsyncMutex<()>> = OnceLock::new();

fn normalize_lexical_path(path: &Path) -> Option<PathBuf> {
    let mut normalized = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => normalized.push(p.as_os_str()),
            Component::RootDir => normalized.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::Normal(part) => normalized.push(part),
            Component::ParentDir => return None,
        }
    }
    Some(normalized)
}

fn check_backup_replay_or_lineage_conn(
    conn: &Connection,
    data_root: &Path,
    actor_id: &unleash_domain::ActorId,
    cmd: &CommandEnvelope,
    command_digest: Sha256Digest,
    check_blocked_restore: bool,
) -> Result<Option<CommandReceipt>, StoreError> {
    match preflight_wire_command_conn(conn, data_root, actor_id, cmd, command_digest, false)? {
        WireCommandPreflight::Proceed(_) | WireCommandPreflight::ProceedExistingReceipt(_) => {
            Ok(None)
        }
        WireCommandPreflight::Replay(replay) => {
            if check_blocked_restore {
                let req_row: Option<(String, Option<String>)> = conn
                    .query_row(
                        "SELECT state, blocked_reason FROM restore_requests
                         WHERE command_receipt_id = ?1
                         ORDER BY rowid DESC LIMIT 1",
                        [replay.receipt_id.to_string()],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                if let Some((state, reason)) = req_row {
                    if state == "blocked" {
                        return Err(StoreError::RestorationBlocked(
                            reason
                                .unwrap_or_else(|| "restauration précédemment bloquée".to_owned()),
                        ));
                    }
                    if state != "handed_over" {
                        return Err(StoreError::RecoveryInProgress(format!(
                            "restauration déjà engagée ({state}) ; inspecter son issue"
                        )));
                    }
                }
            }
            Ok(Some(replay))
        }
    }
}

fn resolve_authorized_backup_dir_conn(
    conn: &Connection,
    cid: CommandId,
    backup_id: BackupId,
    manifest_path: Option<&str>,
    backups_dir: &Path,
) -> Result<Result<PathBuf, IpcError>, StoreError> {
    let backup_id_s = backup_id.to_string();
    let stored_dest: Option<String> = conn
        .query_row(
            "SELECT COALESCE(
                (SELECT destination_path FROM backup_requests WHERE backup_id = ?1),
                (SELECT destination_path FROM backup_jobs WHERE backup_id = ?1)
             )",
            [&backup_id_s],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let base_dir = stored_dest.map_or_else(|| backups_dir.join(&backup_id_s), PathBuf::from);

    let Some(raw_manifest) = manifest_path else {
        return Ok(Ok(base_dir));
    };
    if raw_manifest.trim().is_empty() || raw_manifest.contains('\0') {
        return Ok(Err(invalid_command_arg(
            cid,
            "manifest_path invalide pour sauvegarde",
        )));
    }
    let Some(lex_raw) = normalize_lexical_path(Path::new(raw_manifest)) else {
        return Ok(Err(invalid_command_arg(
            cid,
            "manifest_path invalide : traversée '..' interdite",
        )));
    };
    let lex_base = normalize_lexical_path(&base_dir).unwrap_or_else(|| base_dir.clone());
    let lex_root = normalize_lexical_path(backups_dir).unwrap_or_else(|| backups_dir.to_path_buf());
    let lex_input = if lex_raw.is_absolute() {
        lex_raw
    } else {
        normalize_lexical_path(&lex_base.join(&lex_raw)).ok_or_else(|| {
            StoreError::InvalidArgument {
                reason: None,
                message: "manifest_path relatif invalide".to_owned(),
            }
        })?
    };

    // Contrôle lexical strict AVANT tout appel filesystem (`std::fs::canonicalize`/`is_file`)
    // afin d'éliminer tout oracle d'existence hors de `backups_dir`.
    let lex_manifest = lex_base.join("manifest.json");
    let lexically_allowed =
        lex_input == lex_base || lex_input == lex_manifest || lex_input.starts_with(&lex_root);
    if !lexically_allowed {
        return Ok(Err(access_denied_cmd(
            cid,
            "manifest_path hors de l'emplacement de sauvegarde autorisé",
        )));
    }

    let Ok(canon_backups_root) = std::fs::canonicalize(backups_dir) else {
        return Err(StoreError::RestoreIncomplete(format!(
            "répertoire de sauvegardes inaccessible pour {backup_id}"
        )));
    };
    let Ok(canon_input) = std::fs::canonicalize(&lex_input) else {
        return Err(StoreError::RestoreIncomplete(format!(
            "manifeste de sauvegarde inaccessible pour {backup_id}"
        )));
    };
    if !canon_input.starts_with(&canon_backups_root) {
        return Ok(Err(access_denied_cmd(
            cid,
            "manifest_path pointe hors du répertoire de sauvegardes autorisé",
        )));
    }
    if canon_input
        .file_name()
        .is_some_and(|n| n == "manifest.json")
        && let Some(parent) = canon_input.parent()
    {
        return Ok(Ok(parent.to_path_buf()));
    }
    if canon_input.is_dir() && canon_input.join("manifest.json").is_file() {
        return Ok(Ok(canon_input));
    }

    Err(StoreError::RestoreIncomplete(format!(
        "manifeste de sauvegarde manquant pour {backup_id}"
    )))
}

enum BackupPreflight {
    Replay(CommandReceipt),
    ValidateDir(PathBuf),
}

struct BackupRestoreEvent<'a> {
    event_id: Uuid,
    now_ms: TimestampMs,
    aggregate_type: AggregateKind,
    aggregate_id: &'a str,
    event_type: &'a str,
    actor_ref: &'a str,
    actor_id: &'a unleash_domain::ActorId,
    command_id: CommandId,
    receipt_id: ReceiptId,
    payload: Value,
}

fn append_backup_or_restore_event_conn(
    tx: &Transaction<'_>,
    daemon: &unleash_store::DaemonStateRow,
    ev: &BackupRestoreEvent<'_>,
) -> Result<(Sequence, String), StoreError> {
    let agg_type_str = ev.aggregate_type.as_str();
    let agg_uuid_str =
        unleash_store::events::deterministic_aggregate_uuid(ev.aggregate_id).to_string();
    let event_rev: i64 = tx.query_row(
        "SELECT COALESCE(MAX(aggregate_revision), 0) + 1
         FROM events
         WHERE aggregate_type = ?1 AND aggregate_id = ?2",
        params![agg_type_str, agg_uuid_str],
        |r| r.get(0),
    )?;
    let event_id = ev.event_id;
    let payload_json = serde_json::to_string(&ev.payload)?;
    let payload_hash = canonical_sha256(&ev.payload)?;
    let receipt_id_str = ev.receipt_id.to_string();
    let cmd_str = ev.command_id.to_string();
    tx.execute(
        "INSERT INTO events
         (event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision, event_ordinal,
          event_type, schema_version, project_id, actor_ref, actor_id, occurred_at_ms,
          recorded_at_ms, payload_json, payload_state, payload_hash, sensitivity,
          command_actor_id, command_id, causation_kind, causation_id, causation_receipt_id,
          correlation_id)
         VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, 1, NULL, ?7, ?8, ?9, ?9, ?10, 'full', ?11,
                 'restricted', ?8, ?12, 'command', ?13, ?13, ?4)",
        params![
            event_id.to_string(),
            daemon.stream_id.to_string(),
            agg_type_str,
            agg_uuid_str,
            event_rev,
            ev.event_type,
            ev.actor_ref,
            ev.actor_id.as_str(),
            ev.now_ms.as_i64(),
            payload_json,
            payload_hash.as_prefixed_str(),
            cmd_str,
            receipt_id_str,
        ],
    )?;
    let seq = tx.last_insert_rowid();
    Ok((
        Sequence::new(u64::try_from(seq).unwrap_or(0)),
        receipt_id_str,
    ))
}

fn validate_global_backup_command(
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    payload_backup_id: Option<BackupId>,
    op_name: &str,
) -> Result<BackupId, IpcError> {
    let cid = cmd.command_id;
    if session.allowed_projects.is_some() {
        return Err(access_denied_cmd(
            cid,
            &format!("{op_name} exige une portée administrative globale"),
        ));
    }
    if cmd.project_id.is_some() {
        return Err(invalid_command_arg(
            cid,
            &format!("{op_name} est une commande globale (project_id interdit)"),
        ));
    }
    if cmd.aggregate_id.is_nil() {
        return Err(invalid_command_arg(
            cid,
            &format!("{op_name} requiert aggregate_id non nul"),
        ));
    }
    let backup_id = payload_backup_id.unwrap_or_else(|| BackupId::from_uuid(cmd.aggregate_id));
    if backup_id.as_uuid().is_nil() || backup_id.as_uuid() != cmd.aggregate_id {
        return Err(invalid_command_arg(
            cid,
            &format!("{op_name} : backup_id invalide ou divergent de aggregate_id"),
        ));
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
    Ok(backup_id)
}

fn check_maintenance_files_eligible(maintenance_dir: &Path) -> Result<(), StoreError> {
    if let Some(barrier) = read_restore_barrier_manifest(maintenance_dir)? {
        return Err(StoreError::RecoveryInProgress(format!(
            "barrière de restauration '{}' déjà active ({})",
            barrier.restore_id,
            barrier.state.as_str()
        )));
    }
    if let Some(manifest) = read_maintenance_manifest(maintenance_dir)? {
        let active_state = !matches!(
            manifest.state,
            RestoreRequestState::Blocked | RestoreRequestState::Aborted
        );
        let active_history = manifest.history.iter().any(|entry| {
            matches!(
                entry.state,
                RestoreRequestState::Requested
                    | RestoreRequestState::Neutralizing
                    | RestoreRequestState::CapsuleReady
                    | RestoreRequestState::HandedOver
            )
        });
        if active_state || active_history {
            return Err(StoreError::RecoveryInProgress(format!(
                "restauration '{}' déjà engagée dans le manifeste maintenance",
                manifest.restore_id
            )));
        }
    }
    Ok(())
}

fn check_restore_eligible_conn(
    conn: &Connection,
    mode: DaemonMode,
    maintenance_dir: &Path,
) -> Result<(), StoreError> {
    if !matches!(
        mode,
        DaemonMode::Ready | DaemonMode::Degraded | DaemonMode::ReadOnlyRecovery
    ) {
        transition_daemon_mode(mode, DaemonMode::ReadOnlyRecovery)?;
    }
    let active_restore: Option<(String, String)> = conn
        .query_row(
            "SELECT restore_id, state FROM restore_requests
             WHERE state IN ('requested', 'neutralizing', 'capsule_ready', 'handed_over')
             ORDER BY rowid DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((restore_id, state)) = active_restore {
        return Err(StoreError::RecoveryInProgress(format!(
            "restauration '{restore_id}' déjà en état '{state}'"
        )));
    }
    check_maintenance_files_eligible(maintenance_dir)
}

struct BackupPreflightArgs<'a> {
    actor_id: &'a unleash_domain::ActorId,
    cmd: &'a CommandEnvelope,
    command_digest: Sha256Digest,
    backup_id: BackupId,
    manifest_path: Option<&'a str>,
    data_root: &'a Path,
    backups_dir: &'a Path,
    maintenance_dir: &'a Path,
    op_name: &'a str,
    check_blocked_restore: bool,
    require_restore_transition: bool,
}

fn check_backup_preflight_conn(
    conn: &Connection,
    args: &BackupPreflightArgs<'_>,
) -> Result<Result<BackupPreflight, IpcError>, StoreError> {
    let daemon = read_daemon_row_conn(conn)?;
    if let Some(replay) = check_backup_replay_or_lineage_conn(
        conn,
        args.data_root,
        args.actor_id,
        args.cmd,
        args.command_digest,
        args.check_blocked_restore,
    )? {
        return Ok(Ok(BackupPreflight::Replay(replay)));
    }
    if args.require_restore_transition {
        check_restore_eligible_conn(conn, daemon.mode, args.maintenance_dir)?;
    } else if !matches!(
        daemon.mode,
        DaemonMode::Ready | DaemonMode::Degraded | DaemonMode::ReadOnlyRecovery
    ) {
        return Err(StoreError::RecoveryInProgress(format!(
            "{} refusé en mode '{}'",
            args.op_name, daemon.mode
        )));
    }
    match resolve_authorized_backup_dir_conn(
        conn,
        args.cmd.command_id,
        args.backup_id,
        args.manifest_path,
        args.backups_dir,
    )? {
        Ok(dir) => Ok(Ok(BackupPreflight::ValidateDir(dir))),
        Err(ipc) => Ok(Err(ipc)),
    }
}

fn ensure_backup_terminal_args_redacted(backup_dir: &Path) -> Result<(), StoreError> {
    use zeroize::Zeroize as _;
    let db_path = backup_dir.join("db.sqlite");
    let conn = Connection::open_with_flags(
        &db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(StoreError::from_rusqlite)?;
    let mut stmt = conn
        .prepare("SELECT context_json FROM terminal_allocations")
        .map_err(StoreError::from_rusqlite)?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(StoreError::from_rusqlite)?;
    for row in rows {
        let mut raw = row.map_err(StoreError::from_rusqlite)?;
        let parsed: serde_json::Value = serde_json::from_str(&raw).map_err(|_| {
            raw.zeroize();
            StoreError::StorageCorrupt(
                "context_json illisible dans terminal_allocations de la sauvegarde".to_owned(),
            )
        })?;
        raw.zeroize();
        if let Some(arr) = parsed
            .get("preparation")
            .and_then(|p| p.get("process_spec"))
            .and_then(|s| s.get("arguments"))
            .and_then(serde_json::Value::as_array)
        {
            let args: Vec<String> = arr
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_owned)
                .collect();
            let redacted =
                unleash_store::terminal_allocations::redact_sensitive_cli_arguments_with_canaries(
                    &args,
                    &[],
                );
            if redacted != args {
                return Err(StoreError::StorageCorrupt(
                    "la sauvegarde contient des arguments de terminal non expurgés dans terminal_allocations"
                        .to_owned(),
                ));
            }
        }
    }
    Ok(())
}

fn validate_backup_dir_and_digest(
    cid: CommandId,
    backup_id: BackupId,
    backup_dir: &Path,
    cfg: &StoreConfig,
    expected_digest: Option<Sha256Digest>,
    check_fk: bool,
) -> Result<(ValidateBackupReport, Sha256Digest), IpcError> {
    let report = UnleashStore::validate_backup(backup_dir, cfg)
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
    ensure_backup_terminal_args_redacted(backup_dir)
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
    if report.backup_id != backup_id {
        return Err(store_error_to_ipc_error(
            &StoreError::RestoreIncomplete(format!(
                "manifeste backup_id '{}' différent de '{backup_id}'",
                report.backup_id
            )),
            Some(cid),
        ));
    }
    if check_fk && (!report.integrity_check_ok || report.foreign_key_violations > 0) {
        return Err(store_error_to_ipc_error(
            &StoreError::StorageCorrupt(
                "échec integrity_check ou foreign_key_check sur sauvegarde".to_owned(),
            ),
            Some(cid),
        ));
    }
    let manifest_val = serde_json::to_value(&report.manifest)
        .map_err(|_| internal_ipc_error("Sérialisation manifeste backup impossible", Some(cid)))?;
    let actual_digest = canonical_sha256(&manifest_val)
        .map_err(|_| internal_ipc_error("Digest manifeste backup impossible", Some(cid)))?;
    if let Some(expected) = expected_digest
        && expected != actual_digest
    {
        return Err(store_error_to_ipc_error(
            &StoreError::EvidenceUnavailable(
                "expected_manifest_digest divergent du manifeste de sauvegarde".to_owned(),
            ),
            Some(cid),
        ));
    }
    Ok((report, actual_digest))
}

struct ValidateBackupCommitArgs {
    backup_id: BackupId,
    cmd: CommandEnvelope,
    command_digest: Sha256Digest,
    actor_id: unleash_domain::ActorId,
    actor_ref: String,
    actual_digest: Sha256Digest,
    verified_object_count: u64,
    integrity_check_ok: bool,
    foreign_key_violations: u64,
    schema_version: u32,
}

fn commit_validate_backup_tx(
    store: &UnleashStore,
    args: ValidateBackupCommitArgs,
) -> Result<(CommandReceipt, bool), StoreError> {
    let retention_days = store.config().default_receipt_retention_days;
    let ids = Arc::clone(&store.config().id_generator);
    let data_root = store.config().data_root.clone();
    store.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now_ms| {
        let daemon = read_daemon_row_conn(tx)?;
        if let Some(replay) = check_backup_replay_or_lineage_conn(
            tx,
            &data_root,
            &args.actor_id,
            &args.cmd,
            args.command_digest,
            false,
        )? {
            return Ok((replay, false));
        }
        let receipt_id = ReceiptId::from_uuid(ids.new_uuid());
        let cid = args.cmd.command_id;
        let req_id = args.cmd.request_id;
        let backup_id_str = args.backup_id.to_string();
        let event_payload = json!({
            "backup_id": backup_id_str,
            "manifest_digest": args.actual_digest.as_prefixed_str(),
            "verified_object_count": args.verified_object_count,
            "integrity_check_ok": args.integrity_check_ok,
            "foreign_key_violations": args.foreign_key_violations,
            "schema_version": args.schema_version,
        });
        let (seq, receipt_id_str) = append_backup_or_restore_event_conn(
            tx,
            &daemon,
            &BackupRestoreEvent {
                event_id: ids.new_uuid(),
                now_ms,
                aggregate_type: AggregateKind::BackupJob,
                aggregate_id: &backup_id_str,
                event_type: "BackupValidated",
                actor_ref: &args.actor_ref,
                actor_id: &args.actor_id,
                command_id: cid,
                receipt_id,
                payload: event_payload,
            },
        )?;
        let accepted_at = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(now_ms.as_i64())
            .unwrap_or(chrono::DateTime::UNIX_EPOCH);
        let receipt = CommandReceipt {
            receipt_id,
            command_id: cid,
            accepted_at,
            aggregate_id: args.backup_id.as_uuid(),
            new_revision: Revision::new(1),
            operation_id: None,
            state: ReceiptState::Completed,
            event_cursor: EventCursor::new(daemon.stream_id, seq),
            result_ref: Some(format!("backup-validated:{backup_id_str}")),
        };
        let receipt_json = serde_json::to_string(&receipt)?;
        let retained_until_ms = now_ms
            .as_i64()
            .saturating_add(i64::from(retention_days).saturating_mul(86_400_000));
        let seq_i64 = i64::try_from(seq.as_u64()).unwrap_or(0);
        tx.execute(
            "INSERT INTO command_receipts
             (actor_id, command_id, authority_generation, receipt_id, request_id,
              command_type, command_digest, aggregate_id, state, response_state,
              response_json, response_retained_until_ms, first_event_seq, last_event_seq,
              committed_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, 'ValidateBackup', ?6, ?7, 'completed', 'full',
                     ?8, ?9, ?10, ?10, ?11)",
            params![
                args.actor_id.as_str(),
                cid.to_string(),
                daemon.authority_generation.to_string(),
                receipt_id_str,
                req_id.to_string(),
                args.command_digest.as_prefixed_str(),
                backup_id_str,
                receipt_json,
                retained_until_ms,
                seq_i64,
                now_ms.as_i64(),
            ],
        )?;
        Ok((receipt, true))
    })
}

async fn handle_validate_backup(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let payload: ValidateBackupPayload =
        decode_command_payload(cmd, "Payload ValidateBackup invalide")?;
    let command_digest =
        match preflight_wire_command_blocking(&state.store, &session.actor_id, cmd, false).await? {
            WireCommandPreflight::Replay(replay) => return Ok(replay),
            WireCommandPreflight::Proceed(d) | WireCommandPreflight::ProceedExistingReceipt(d) => d,
        };
    let backup_id =
        validate_global_backup_command(session, cmd, payload.backup_id, "ValidateBackup")?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let actor_ref = session.actor_ref.clone();
    let cmd_cloned = cmd.clone();
    let manifest_path = payload.manifest_path;
    let expected_digest = payload.expected_manifest_digest;

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        let cfg = store.config().clone();
        let pre_res = store
            .read_snapshot(|conn, _ctx| {
                check_backup_preflight_conn(
                    conn,
                    &BackupPreflightArgs {
                        actor_id: &actor_id,
                        cmd: &cmd_cloned,
                        command_digest,
                        backup_id,
                        manifest_path: manifest_path.as_deref(),
                        data_root: &cfg.data_root,
                        backups_dir: &cfg.backups_dir,
                        maintenance_dir: &cfg.maintenance_dir,
                        op_name: "ValidateBackup",
                        check_blocked_restore: false,
                        require_restore_transition: false,
                    },
                )
            })
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

        let backup_dir = match pre_res? {
            BackupPreflight::Replay(replay) => return Ok((replay, false)),
            BackupPreflight::ValidateDir(dir) => dir,
        };
        let (report, actual_digest) = validate_backup_dir_and_digest(
            cid,
            backup_id,
            &backup_dir,
            &cfg,
            expected_digest,
            true,
        )?;
        commit_validate_backup_tx(
            &store,
            ValidateBackupCommitArgs {
                backup_id,
                cmd: cmd_cloned,
                command_digest,
                actor_id,
                actor_ref,
                actual_digest,
                verified_object_count: u64::try_from(report.verified_object_count).unwrap_or(0),
                integrity_check_ok: report.integrity_check_ok,
                foreign_key_violations: u64::try_from(report.foreign_key_violations).unwrap_or(0),
                schema_version: u32::try_from(report.manifest.schema_version).unwrap_or(0),
            },
        )
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
    })
    .await
    .map_err(|_| internal_ipc_error("Exécution ValidateBackup interrompue", Some(cid)))??;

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

struct RestoreHandoverRowArgs<'a> {
    daemon: &'a unleash_store::DaemonStateRow,
    activation: &'a unleash_store::RestoreActivationResult,
    backup_id_str: &'a str,
    cmd_id: CommandId,
    request_id: unleash_domain::RequestId,
    command_digest: Sha256Digest,
    actor_id: &'a unleash_domain::ActorId,
    actor_ref: &'a str,
    event_id: Uuid,
    retention_days: u32,
    now_ms: TimestampMs,
}

fn persist_restore_handover_conn(
    tx: &Transaction<'_>,
    args: &RestoreHandoverRowArgs<'_>,
) -> Result<CommandReceipt, StoreError> {
    let next_mode = if matches!(
        args.daemon.mode,
        DaemonMode::Draining | DaemonMode::ReadOnlyRecovery
    ) {
        DaemonMode::ReadOnlyRecovery
    } else {
        transition_daemon_mode(args.daemon.mode, DaemonMode::ReadOnlyRecovery)?
    };
    let next_daemon_rev = args.daemon.revision.next();
    let restore_id_str = args.activation.restore_id.to_string();
    let src_auth_str = args.activation.source_authority_generation.to_string();
    let payload_json = json!({
        "restore_id": restore_id_str,
        "backup_id": args.backup_id_str,
        "source_authority_generation": src_auth_str,
        "target_authority_generation": args.activation.target_authority_generation.to_string(),
        "target_stream_id": args.activation.target_stream_id.to_string(),
        "target_daemon_epoch": args.activation.target_daemon_epoch.as_u64(),
        "coverage": args.activation.coverage.as_str(),
        "global_freeze_active": args.activation.global_freeze_active,
        "frozen_scopes": args.activation.frozen_scopes,
    });
    let (seq, rcpt_id_str) = append_backup_or_restore_event_conn(
        tx,
        args.daemon,
        &BackupRestoreEvent {
            event_id: args.event_id,
            now_ms: args.now_ms,
            aggregate_type: AggregateKind::RestoreRequest,
            aggregate_id: &restore_id_str,
            event_type: "RestoreActivated",
            actor_ref: args.actor_ref,
            actor_id: args.actor_id,
            command_id: args.cmd_id,
            receipt_id: args.activation.command_receipt_id,
            payload: payload_json,
        },
    )?;
    let accepted_at = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(args.now_ms.as_i64())
        .unwrap_or(chrono::DateTime::UNIX_EPOCH);
    let receipt = CommandReceipt {
        receipt_id: args.activation.command_receipt_id,
        command_id: args.cmd_id,
        accepted_at,
        aggregate_id: args.activation.restore_id.as_uuid(),
        new_revision: Revision::new(1),
        operation_id: None,
        state: ReceiptState::Accepted,
        event_cursor: EventCursor::new(args.daemon.stream_id, seq),
        result_ref: Some(format!(
            "restore:{}:{}",
            args.activation.restore_id, args.activation.target_authority_generation
        )),
    };
    let receipt_json = serde_json::to_string(&receipt)?;
    upsert_handover_receipt_and_request_conn(
        tx,
        args,
        &restore_id_str,
        &rcpt_id_str,
        &src_auth_str,
        &receipt_json,
        seq,
    )?;
    tx.execute(
        "UPDATE daemon_state SET mode = ?1, revision = ?2 WHERE singleton = 1",
        params![
            next_mode.to_string(),
            i64::try_from(next_daemon_rev.as_u64()).unwrap_or(1)
        ],
    )?;
    Ok(receipt)
}

fn upsert_handover_receipt_and_request_conn(
    tx: &Transaction<'_>,
    args: &RestoreHandoverRowArgs<'_>,
    restore_id_str: &str,
    rcpt_id_str: &str,
    src_auth_str: &str,
    receipt_json: &str,
    seq: Sequence,
) -> Result<(), StoreError> {
    let retained_until_ms = args
        .now_ms
        .as_i64()
        .saturating_add(i64::from(args.retention_days).saturating_mul(86_400_000));
    let seq_i64 = i64::try_from(seq.as_u64()).unwrap_or(0);
    let cmd_id_str = args.cmd_id.to_string();
    let updated_rcpt = tx.execute(
        "UPDATE command_receipts
         SET authority_generation = ?1, request_id = ?2, command_digest = ?3,
             aggregate_id = ?4, state = 'accepted', response_state = 'full',
             response_json = ?5,
             response_retained_until_ms = MAX(response_retained_until_ms, ?6),
             first_event_seq = ?7, last_event_seq = ?7, committed_at_ms = ?8
         WHERE actor_id = ?9 AND command_id = ?10",
        params![
            args.daemon.authority_generation.to_string(),
            args.request_id.to_string(),
            args.command_digest.as_prefixed_str(),
            restore_id_str,
            receipt_json,
            retained_until_ms,
            seq_i64,
            args.now_ms.as_i64(),
            args.actor_id.as_str(),
            cmd_id_str,
        ],
    )?;
    if updated_rcpt == 0 {
        tx.execute(
            "INSERT INTO command_receipts
             (actor_id, command_id, authority_generation, receipt_id, request_id,
              command_type, command_digest, aggregate_id, state, response_state,
              response_json, response_retained_until_ms, first_event_seq, last_event_seq,
              committed_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, 'RestoreBackup', ?6, ?7, 'accepted', 'full',
                     ?8, ?9, ?10, ?10, ?11)",
            params![
                args.actor_id.as_str(),
                cmd_id_str,
                args.daemon.authority_generation.to_string(),
                rcpt_id_str,
                args.request_id.to_string(),
                args.command_digest.as_prefixed_str(),
                restore_id_str,
                receipt_json,
                retained_until_ms,
                seq_i64,
                args.now_ms.as_i64(),
            ],
        )?;
    }
    let updated_req = tx.execute(
        "UPDATE restore_requests
         SET state = 'handed_over', blocked_reason = NULL, revision = revision + 1
         WHERE restore_id = ?1",
        [restore_id_str],
    )?;
    if updated_req == 0 {
        tx.execute(
            "INSERT INTO restore_requests
             (restore_id, command_receipt_id, backup_id, source_authority_generation,
              state, blocked_reason, capsule_object_hash, revision)
             VALUES (?1, ?2, ?3, ?4, 'handed_over', NULL, NULL, 1)",
            params![
                restore_id_str,
                rcpt_id_str,
                args.backup_id_str,
                src_auth_str
            ],
        )?;
    }
    Ok(())
}

fn commit_restore_activated_atomic_tx(
    store: &UnleashStore,
    activation: unleash_store::RestoreActivationResult,
    backup_id: BackupId,
    cmd: &CommandEnvelope,
    command_digest: Sha256Digest,
    actor_id: &unleash_domain::ActorId,
    actor_ref: &str,
) -> Result<CommandReceipt, StoreError> {
    let actor_owned = actor_id.clone();
    let actor_ref_owned = actor_ref.to_owned();
    let retention_days = store.config().default_receipt_retention_days;
    let ids = Arc::clone(&store.config().id_generator);
    let backup_id_str = backup_id.to_string();
    let cmd_id = cmd.command_id;
    let req_id = cmd.request_id;
    let cmd_auth = cmd.authority_generation;
    store.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now_ms| {
        let daemon = read_daemon_row_conn(tx)?;
        if daemon.authority_generation != cmd_auth {
            return Err(StoreError::StaleAuthorityGeneration {
                expected: daemon.authority_generation,
                actual: cmd_auth,
                command_id: Some(cmd_id),
            });
        }
        persist_restore_handover_conn(
            tx,
            &RestoreHandoverRowArgs {
                daemon: &daemon,
                activation: &activation,
                backup_id_str: &backup_id_str,
                cmd_id,
                request_id: req_id,
                command_digest,
                actor_id: &actor_owned,
                actor_ref: &actor_ref_owned,
                event_id: ids.new_uuid(),
                retention_days,
                now_ms,
            },
        )
    })
}

struct RestoreBlockingArgs {
    store: Arc<UnleashStore>,
    state: Arc<DaemonRuntimeState>,
    actor_id: unleash_domain::ActorId,
    actor_ref: String,
    cmd: CommandEnvelope,
    command_digest: Sha256Digest,
    backup_id: BackupId,
    manifest_path: Option<String>,
    expected_digest: Option<Sha256Digest>,
}

struct TempSnapshotDirGuard(PathBuf);

impl Drop for TempSnapshotDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
fn set_dir_0700(dir: &Path) -> Result<(), StoreError> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(StoreError::Io)
}

#[cfg(not(unix))]
fn set_dir_0700(_dir: &Path) -> Result<(), StoreError> {
    Ok(())
}

fn prepare_isolated_source_snapshot(
    store: &UnleashStore,
    base_cfg: &StoreConfig,
    cid: CommandId,
) -> Result<
    (
        bool,
        Option<PathBuf>,
        Option<PathBuf>,
        Option<TempSnapshotDirGuard>,
    ),
    StoreError,
> {
    let restored_root = base_cfg.data_root.join("restored");
    let snap_dir = restored_root.join(format!(".pre-source-delta-{cid}"));
    let snap_path = snap_dir.join(format!("pre-source-delta-{cid}.sqlite"));
    unleash_platform::assert_not_under_claude(&snap_path)
        .map_err(|e| StoreError::InvariantViolation(e.to_string()))?;
    std::fs::create_dir_all(&snap_dir).map_err(StoreError::Io)?;
    set_dir_0700(&restored_root)?;
    set_dir_0700(&snap_dir)?;
    let guard = TempSnapshotDirGuard(snap_dir);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&snap_path)
            .map_err(StoreError::Io)?;
    }

    let snap_path_clone = snap_path.clone();
    let snap_res = store.read_snapshot(move |conn, _ctx| {
        // Ouvre la vue lecture cohérente WAL puis copie instantanée sans écriture R/W concurrente.
        let _: i64 = conn.query_row(
            "SELECT revision FROM daemon_state WHERE singleton = 1",
            [],
            |r| r.get(0),
        )?;
        let mut snap_conn = Connection::open_with_flags(
            &snap_path_clone,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
                | rusqlite::OpenFlags::SQLITE_OPEN_CREATE
                | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(StoreError::from_rusqlite)?;
        {
            let bkp = rusqlite::backup::Backup::new(conn, &mut snap_conn)
                .map_err(StoreError::from_rusqlite)?;
            bkp.step(-1).map_err(StoreError::from_rusqlite)?;
        }
        let journal_mode: String = snap_conn
            .pragma_update_and_check(None, "journal_mode", "DELETE", |row| row.get(0))
            .map_err(StoreError::from_rusqlite)?;
        if !journal_mode.eq_ignore_ascii_case("delete") {
            return Err(StoreError::RestoreIncomplete(
                "snapshot source delta non autonome (journal_mode != DELETE)".to_owned(),
            ));
        }
        drop(snap_conn);
        std::fs::File::open(&snap_path_clone)
            .and_then(|f| f.sync_all())
            .map_err(StoreError::Io)?;
        Ok(())
    });

    match snap_res {
        Ok(()) => Ok((
            false,
            Some(snap_path),
            Some(base_cfg.artifacts_dir.clone()),
            Some(guard),
        )),
        Err(StoreError::StorageCorrupt(detail)) => {
            tracing::warn!(
                command_id = %cid,
                error = %detail,
                "Base active illisible/corrompue ; bascule RestoreBackup en mode manifeste de maintenance"
            );
            drop(guard);
            Ok((true, None, None, None))
        }
        Err(other) => {
            drop(guard);
            Err(other)
        }
    }
}

struct RestoreBlockedRowArgs<'a> {
    daemon: &'a unleash_store::DaemonStateRow,
    backup_id_str: &'a str,
    cmd_id: CommandId,
    request_id: unleash_domain::RequestId,
    command_digest: Sha256Digest,
    actor_id: &'a unleash_domain::ActorId,
    actor_ref: &'a str,
    reason: &'a str,
    ids: &'a dyn unleash_domain::IdGeneratorPort,
    retention_days: u32,
    now_ms: TimestampMs,
}

fn persist_restore_blocked_conn(
    tx: &Transaction<'_>,
    args: &RestoreBlockedRowArgs<'_>,
) -> Result<EventCursor, StoreError> {
    let restore_id = RestoreId::from_uuid(args.ids.new_uuid());
    let receipt_id = ReceiptId::from_uuid(args.ids.new_uuid());
    let restore_id_str = restore_id.to_string();
    let src_auth_str = args.daemon.authority_generation.to_string();
    let next_mode = if matches!(
        args.daemon.mode,
        DaemonMode::Draining | DaemonMode::ReadOnlyRecovery
    ) {
        DaemonMode::ReadOnlyRecovery
    } else {
        transition_daemon_mode(args.daemon.mode, DaemonMode::ReadOnlyRecovery)?
    };
    let next_daemon_rev = args.daemon.revision.next();

    let (seq, rcpt_id_str) = append_backup_or_restore_event_conn(
        tx,
        args.daemon,
        &BackupRestoreEvent {
            event_id: args.ids.new_uuid(),
            now_ms: args.now_ms,
            aggregate_type: AggregateKind::RestoreRequest,
            aggregate_id: &restore_id_str,
            event_type: "RestorationBlocked",
            actor_ref: args.actor_ref,
            actor_id: args.actor_id,
            command_id: args.cmd_id,
            receipt_id,
            payload: json!({
                "restore_id": restore_id_str,
                "backup_id": args.backup_id_str,
                "source_authority_generation": src_auth_str,
                "blocked_reason": args.reason,
            }),
        },
    )?;

    let accepted_at = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(args.now_ms.as_i64())
        .unwrap_or(chrono::DateTime::UNIX_EPOCH);
    let cursor = EventCursor::new(args.daemon.stream_id, seq);
    let receipt = CommandReceipt {
        receipt_id,
        command_id: args.cmd_id,
        accepted_at,
        aggregate_id: restore_id.as_uuid(),
        new_revision: Revision::new(1),
        operation_id: None,
        state: ReceiptState::Blocked,
        event_cursor: cursor,
        result_ref: Some(format!("restore:{restore_id_str}")),
    };
    let receipt_json = serde_json::to_string(&receipt)?;
    let retained_until_ms = args
        .now_ms
        .as_i64()
        .saturating_add(i64::from(args.retention_days).saturating_mul(86_400_000));
    let seq_i64 = i64::try_from(seq.as_u64()).unwrap_or(0);
    tx.execute(
        "INSERT INTO command_receipts
         (actor_id, command_id, authority_generation, receipt_id, request_id,
          command_type, command_digest, aggregate_id, state, response_state,
          response_json, response_retained_until_ms, first_event_seq, last_event_seq,
          committed_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, 'RestoreBackup', ?6, ?7, 'blocked', 'full',
                 ?8, ?9, ?10, ?10, ?11)",
        params![
            args.actor_id.as_str(),
            args.cmd_id.to_string(),
            src_auth_str,
            rcpt_id_str,
            args.request_id.to_string(),
            args.command_digest.as_prefixed_str(),
            restore_id_str,
            receipt_json,
            retained_until_ms,
            seq_i64,
            args.now_ms.as_i64(),
        ],
    )?;
    tx.execute(
        "INSERT INTO restore_requests
         (restore_id, command_receipt_id, backup_id, source_authority_generation,
          state, blocked_reason, capsule_object_hash, revision)
         VALUES (?1, ?2, ?3, ?4, 'blocked', ?5, NULL, 1)",
        params![
            restore_id_str,
            rcpt_id_str,
            args.backup_id_str,
            src_auth_str,
            args.reason
        ],
    )?;
    tx.execute(
        "UPDATE daemon_state SET mode = ?1, revision = ?2 WHERE singleton = 1",
        params![
            next_mode.to_string(),
            i64::try_from(next_daemon_rev.as_u64()).unwrap_or(1)
        ],
    )?;
    Ok(cursor)
}

fn commit_restore_blocked_tx(
    store: &UnleashStore,
    backup_id: BackupId,
    cmd: &CommandEnvelope,
    command_digest: Sha256Digest,
    actor_id: &unleash_domain::ActorId,
    actor_ref: &str,
    reason: &str,
) -> Result<Option<EventCursor>, StoreError> {
    let actor_owned = actor_id.clone();
    let actor_ref_owned = actor_ref.to_owned();
    let retention_days = store.config().default_receipt_retention_days;
    let ids = Arc::clone(&store.config().id_generator);
    let backup_id_str = backup_id.to_string();
    let reason_owned = reason.to_owned();
    let cmd_id = cmd.command_id;
    let req_id = cmd.request_id;
    let cmd_auth = cmd.authority_generation;
    store.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now_ms| {
        let daemon = read_daemon_row_conn(tx)?;
        if daemon.authority_generation != cmd_auth {
            return Err(StoreError::StaleAuthorityGeneration {
                expected: daemon.authority_generation,
                actual: cmd_auth,
                command_id: Some(cmd_id),
            });
        }
        let existing_rcpt: Option<String> = tx
            .query_row(
                "SELECT receipt_id FROM command_receipts WHERE actor_id = ?1 AND command_id = ?2",
                params![actor_owned.as_str(), cmd_id.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        if existing_rcpt.is_some() {
            if daemon.mode == DaemonMode::Draining {
                let next_rev = daemon.revision.next();
                tx.execute(
                    "UPDATE daemon_state SET mode = 'read_only_recovery', revision = ?1 WHERE singleton = 1",
                    [i64::try_from(next_rev.as_u64()).unwrap_or(1)],
                )?;
            }
            return Ok(None);
        }
        let row_args = RestoreBlockedRowArgs {
            daemon: &daemon,
            backup_id_str: &backup_id_str,
            cmd_id,
            request_id: req_id,
            command_digest,
            actor_id: &actor_owned,
            actor_ref: &actor_ref_owned,
            reason: &reason_owned,
            ids: ids.as_ref(),
            retention_days,
            now_ms,
        };
        persist_restore_blocked_conn(tx, &row_args).map(Some)
    })
}

fn record_restore_blocked_best_effort(
    args: &RestoreBlockingArgs,
    source_db_unreadable: bool,
    reason: &str,
) -> Option<EventCursor> {
    if source_db_unreadable {
        return None;
    }
    match commit_restore_blocked_tx(
        &args.store,
        args.backup_id,
        &args.cmd,
        args.command_digest,
        &args.actor_id,
        &args.actor_ref,
        reason,
    ) {
        Ok(cursor) => cursor,
        Err(persist_err) => {
            tracing::warn!(
                command_id = %args.cmd.command_id,
                error = %persist_err,
                "Impossible d'enregistrer restore_requests='blocked' dans la base source"
            );
            None
        }
    }
}

fn read_source_mode_and_clear_barrier(store: &UnleashStore, maintenance_dir: &Path) -> DaemonMode {
    match store.read_snapshot(|conn, _| Ok(read_daemon_row_conn(conn)?.mode)) {
        Ok(DaemonMode::Draining) => DaemonMode::Draining,
        Ok(mode) => {
            let _ = remove_restore_barrier_file(maintenance_dir);
            mode
        }
        Err(err) => {
            tracing::warn!(
                error = %err,
                "Conservation de restore-barrier.json : lecture du mode source impossible après blocage (`W1-R`)"
            );
            DaemonMode::ReadOnlyRecovery
        }
    }
}

fn finalize_blocked_or_failed_source_blocking(
    args: &RestoreBlockingArgs,
    base_cfg: &StoreConfig,
    backup_dir: Option<PathBuf>,
    source_db_unreadable: bool,
    reason: &str,
) -> (Option<EventCursor>, DaemonMode) {
    if source_db_unreadable {
        if let Some(bkp_dir) = backup_dir {
            let target_data_root = base_cfg
                .data_root
                .join("restored")
                .join(args.cmd.command_id.to_string());
            let target_config = StoreConfig::new(&target_data_root);
            if let Err(err) = UnleashStore::restore_backup(
                RestoreBackupRequest {
                    backup_dir: bkp_dir,
                    target_data_root,
                    command_id: args.cmd.command_id,
                    actor_id: args.actor_id.as_str().to_owned(),
                    command_digest: args.command_digest,
                    source_authority_generation: args.cmd.authority_generation,
                    source_db_unreadable: true,
                    source_db_path: None,
                    source_artifacts_dir: None,
                    neutralizer: Arc::new(StaticBlockedNeutralizer {
                        reason: reason.to_owned(),
                    }),
                },
                target_config,
            ) {
                tracing::warn!(
                    command_id = %args.cmd.command_id,
                    error = %err,
                    "Échec de la persistance de repli sur source illisible : restore-barrier.json conservé (`W1-R`)"
                );
            }
        }
        // W1-R : la base source étant illisible, on conserve `restore-barrier.json`
        // jusqu'à confirmation durable de la quarantaine ou de la remise.
        return (None, DaemonMode::ReadOnlyRecovery);
    }

    let cursor = record_restore_blocked_best_effort(args, false, reason);
    let actual_mode = read_source_mode_and_clear_barrier(&args.store, &base_cfg.maintenance_dir);
    (cursor, actual_mode)
}

struct RestoreBarrierGuard {
    state: Arc<DaemonRuntimeState>,
}

impl RestoreBarrierGuard {
    fn engage(state: &Arc<DaemonRuntimeState>) -> Self {
        state.access.set_restore_barrier(true);
        Self {
            state: Arc::clone(state),
        }
    }
}

impl Drop for RestoreBarrierGuard {
    fn drop(&mut self) {
        self.state.access.set_restore_barrier(false);
    }
}

enum EngageBarrierOutcome {
    Replay(CommandReceipt),
    Engaged {
        source_db_unreadable: bool,
        was_read_only_recovery: bool,
    },
}

fn build_barrier_manifest(
    actor_id: String,
    command_id: CommandId,
    command_digest: Sha256Digest,
    backup_id: BackupId,
    auth: AuthorityGeneration,
    ids: &dyn unleash_domain::IdGeneratorPort,
    now_ms: TimestampMs,
) -> MaintenanceRestoreManifest {
    MaintenanceRestoreManifest {
        restore_id: RestoreId::from_uuid(ids.new_uuid()),
        command_receipt_id: ReceiptId::from_uuid(ids.new_uuid()),
        actor_id,
        command_id,
        command_digest,
        backup_id,
        source_authority_generation: auth,
        state: RestoreRequestState::Neutralizing,
        blocked_reason: None,
        updated_at_ms: now_ms,
        history: Vec::new(),
    }
}

fn engage_unreadable_source_barrier(
    args: &RestoreBlockingArgs,
    base_cfg: &StoreConfig,
    detail: &str,
) -> Result<EngageBarrierOutcome, StoreError> {
    if args.cmd.authority_generation != args.state.authority_generation {
        return Err(StoreError::StaleAuthorityGeneration {
            expected: args.state.authority_generation,
            actual: args.cmd.authority_generation,
            command_id: Some(args.cmd.command_id),
        });
    }
    check_maintenance_files_eligible(&base_cfg.maintenance_dir)?;
    let now_ms = base_cfg.clock.now_ms();
    let manifest = build_barrier_manifest(
        args.actor_id.as_str().to_owned(),
        args.cmd.command_id,
        args.command_digest,
        args.backup_id,
        args.cmd.authority_generation,
        base_cfg.id_generator.as_ref(),
        now_ms,
    );
    write_restore_barrier_manifest(&base_cfg.maintenance_dir, &manifest)?;
    tracing::warn!(
        command_id = %args.cmd.command_id,
        error = %detail,
        "Base source illisible à l'engagement barrière ; bascule RestoreBackup en mode manifeste"
    );
    Ok(EngageBarrierOutcome::Engaged {
        source_db_unreadable: true,
        was_read_only_recovery: true,
    })
}

fn engage_restore_barrier_tx(
    args: &RestoreBlockingArgs,
) -> Result<EngageBarrierOutcome, StoreError> {
    let base_cfg = args.store.config().clone();
    let actor_owned = args.actor_id.clone();
    let cmd = args.cmd.clone();
    let backup_id = args.backup_id;
    let command_digest = args.command_digest;
    let ids = Arc::clone(&base_cfg.id_generator);
    let wrote_barrier = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let wrote_barrier_tx = Arc::clone(&wrote_barrier);
    let data_root_tx = base_cfg.data_root.clone();
    let maint_dir_tx = base_cfg.maintenance_dir.clone();

    let res = args
        .store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, now_ms| {
            let daemon = read_daemon_row_conn(tx)?;
            if daemon.authority_generation != cmd.authority_generation {
                return Err(StoreError::StaleAuthorityGeneration {
                    expected: daemon.authority_generation,
                    actual: cmd.authority_generation,
                    command_id: Some(cmd.command_id),
                });
            }
            if let Some(replay) = check_backup_replay_or_lineage_conn(
                tx,
                &data_root_tx,
                &actor_owned,
                &cmd,
                command_digest,
                true,
            )? {
                return Ok(EngageBarrierOutcome::Replay(replay));
            }
            check_restore_eligible_conn(tx, daemon.mode, &maint_dir_tx)?;
            let was_read_only_recovery = daemon.mode == DaemonMode::ReadOnlyRecovery;
            if !was_read_only_recovery {
                let next_rev = daemon.revision.next();
                tx.execute(
                    "UPDATE daemon_state SET mode = 'draining', revision = ?1 WHERE singleton = 1",
                    [i64::try_from(next_rev.as_u64()).unwrap_or(1)],
                )?;
            }
            let manifest = build_barrier_manifest(
                actor_owned.as_str().to_owned(),
                cmd.command_id,
                command_digest,
                backup_id,
                daemon.authority_generation,
                ids.as_ref(),
                now_ms,
            );
            write_restore_barrier_manifest(&maint_dir_tx, &manifest)?;
            wrote_barrier_tx.store(true, std::sync::atomic::Ordering::Release);
            Ok(EngageBarrierOutcome::Engaged {
                source_db_unreadable: false,
                was_read_only_recovery,
            })
        });

    match res {
        Ok(outcome) => Ok(outcome),
        Err(StoreError::StorageCorrupt(detail) | StoreError::StorageUnavailable(detail)) => {
            engage_unreadable_source_barrier(args, &base_cfg, &detail)
        }
        Err(other) => {
            if wrote_barrier.load(std::sync::atomic::Ordering::Acquire) {
                let _ = remove_restore_barrier_file(&base_cfg.maintenance_dir);
            }
            Err(other)
        }
    }
}

fn transition_live_source_to_read_only_recovery_tx(
    store: &UnleashStore,
    expected_auth: AuthorityGeneration,
    cid: CommandId,
) -> Result<bool, StoreError> {
    let res = store.execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
        let daemon = read_daemon_row_conn(tx)?;
        if daemon.authority_generation != expected_auth {
            return Err(StoreError::StaleAuthorityGeneration {
                expected: daemon.authority_generation,
                actual: expected_auth,
                command_id: Some(cid),
            });
        }
        if daemon.mode != DaemonMode::ReadOnlyRecovery {
            if daemon.mode != DaemonMode::Draining {
                transition_daemon_mode(daemon.mode, DaemonMode::ReadOnlyRecovery)?;
            }
            let next_rev = daemon.revision.next();
            tx.execute(
                "UPDATE daemon_state SET mode = 'read_only_recovery', revision = ?1 WHERE singleton = 1",
                [i64::try_from(next_rev.as_u64()).unwrap_or(1)],
            )?;
        }
        Ok(())
    });
    match res {
        Ok(()) => Ok(false),
        Err(StoreError::StorageCorrupt(detail) | StoreError::StorageUnavailable(detail)) => {
            tracing::warn!(
                command_id = %cid,
                error = %detail,
                "Base source illisible avant snapshot ; repli manifeste 0600"
            );
            Ok(true)
        }
        Err(other) => Err(other),
    }
}

fn run_daemon_executor_neutralizer(
    state: &Arc<DaemonRuntimeState>,
    authority_generation: AuthorityGeneration,
    check_sqlite_live: bool,
) -> Result<Option<String>, StoreError> {
    let neutralizer = DaemonExecutorNeutralizer {
        state: Arc::clone(state),
        check_sqlite_live,
    };
    match neutralizer.inventory_and_neutralize(authority_generation) {
        Ok(items) => Ok(items
            .into_iter()
            .find(|it| !it.neutralized || it.authority_generation != authority_generation)
            .map(|it| {
                format!(
                    "exécuteur '{}' non neutralisé ou lignée divergente",
                    it.executor_id
                )
            })),
        Err(StoreError::RestorationBlocked(reason)) => Ok(Some(reason)),
        Err(other) => Err(other),
    }
}

async fn drain_and_neutralize_executors(
    state: &Arc<DaemonRuntimeState>,
    authority_generation: AuthorityGeneration,
    source_db_unreadable: bool,
    drain_timeout: Duration,
) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + drain_timeout;
    if tokio::time::timeout_at(deadline, state.access.wait_non_restore_mutations_drained())
        .await
        .is_err()
    {
        return Err(String::from(
            "mutations IPC préalables à la barrière encore actives à l'expiration du délai de barrière",
        ));
    }
    if tokio::time::timeout_at(deadline, state.broker_activity.close_and_wait())
        .await
        .is_err()
    {
        return Err(String::from(
            "travaux broker ou dispatchs externes encore actifs à l'expiration du délai de barrière",
        ));
    }
    match tokio::time::timeout_at(deadline, state.invocation_workers.close_and_wait()).await {
        Err(_) => {
            return Err(String::from(
                "workers d'invocation toujours actifs à l'expiration du délai de barrière",
            ));
        }
        Ok(false) => {
            return Err(String::from(
                "neutralisation d'au moins un worker d'invocation non confirmée",
            ));
        }
        Ok(true) => {}
    }

    let state_clone = Arc::clone(state);
    let report = tokio::task::spawn_blocking(move || {
        run_daemon_executor_neutralizer(&state_clone, authority_generation, !source_db_unreadable)
    })
    .await
    .map_err(|_| String::from("inventaire des exécuteurs interrompu"))?;

    match report {
        Ok(Some(reason)) => Err(reason),
        Ok(None) => Ok(()),
        Err(err) => Err(err.to_string()),
    }
}

enum RestoreActivationStepOutcome {
    Activated(CommandReceipt),
    Blocked {
        reason: String,
        event_cursor: Option<EventCursor>,
    },
}

fn validate_restore_preflight_step0(
    args: &RestoreBlockingArgs,
    base_cfg: &StoreConfig,
) -> Result<Result<BackupPreflight, IpcError>, StoreError> {
    let pre_res = args.store.read_snapshot(|conn, _ctx| {
        check_backup_preflight_conn(
            conn,
            &BackupPreflightArgs {
                actor_id: &args.actor_id,
                cmd: &args.cmd,
                command_digest: args.command_digest,
                backup_id: args.backup_id,
                manifest_path: args.manifest_path.as_deref(),
                data_root: &base_cfg.data_root,
                backups_dir: &base_cfg.backups_dir,
                maintenance_dir: &base_cfg.maintenance_dir,
                op_name: "RestoreBackup",
                check_blocked_restore: true,
                require_restore_transition: true,
            },
        )
    })?;
    let pre = match pre_res {
        Ok(ok) => ok,
        Err(ipc) => return Ok(Err(ipc)),
    };
    if let BackupPreflight::ValidateDir(ref backup_dir) = pre
        && let Err(ipc) = validate_backup_dir_and_digest(
            args.cmd.command_id,
            args.backup_id,
            backup_dir,
            base_cfg,
            args.expected_digest,
            true,
        )
    {
        return Ok(Err(ipc));
    }
    Ok(Ok(pre))
}

fn execute_restore_after_drain_blocking(
    args: &RestoreBlockingArgs,
    base_cfg: &StoreConfig,
    backup_dir: PathBuf,
    source_unreadable_at_barrier: bool,
) -> Result<RestoreActivationStepOutcome, IpcError> {
    let cid = args.cmd.command_id;
    let source_unreadable_before_snap = if source_unreadable_at_barrier {
        true
    } else {
        transition_live_source_to_read_only_recovery_tx(
            &args.store,
            args.cmd.authority_generation,
            cid,
        )
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?
    };

    // Re-vérifier tous les exécuteurs/dispatchs SQLite après bascule en `read_only_recovery`
    // et juste avant le snapshot source (aucune mutation résiduelle tolérée).
    if let Some(reason) = run_daemon_executor_neutralizer(
        &args.state,
        args.cmd.authority_generation,
        !source_unreadable_before_snap,
    )
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?
    {
        let (cursor, _) = finalize_blocked_or_failed_source_blocking(
            args,
            base_cfg,
            Some(backup_dir),
            source_unreadable_before_snap,
            &reason,
        );
        return Ok(RestoreActivationStepOutcome::Blocked {
            reason,
            event_cursor: cursor,
        });
    }

    let (source_db_unreadable, source_db_path, source_artifacts_dir, snap_guard) =
        if source_unreadable_before_snap {
            (true, None, None, None)
        } else {
            prepare_isolated_source_snapshot(&args.store, base_cfg, cid)
                .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?
        };

    let target_data_root = base_cfg.data_root.join("restored").join(cid.to_string());
    let target_config = StoreConfig::new(&target_data_root);
    let neutralizer = Arc::new(DaemonExecutorNeutralizer {
        state: Arc::clone(&args.state),
        check_sqlite_live: false,
    });
    let activation_res = UnleashStore::restore_backup(
        RestoreBackupRequest {
            backup_dir: backup_dir.clone(),
            target_data_root,
            command_id: cid,
            actor_id: args.actor_id.as_str().to_owned(),
            command_digest: args.command_digest,
            source_authority_generation: args.cmd.authority_generation,
            source_db_unreadable,
            source_db_path,
            source_artifacts_dir,
            neutralizer,
        },
        target_config,
    );
    drop(snap_guard);

    finalize_step3_activation_result(
        args,
        base_cfg,
        backup_dir,
        source_db_unreadable,
        activation_res,
    )
}

fn finalize_step3_activation_result(
    args: &RestoreBlockingArgs,
    base_cfg: &StoreConfig,
    backup_dir: PathBuf,
    source_db_unreadable: bool,
    activation_res: Result<unleash_store::RestoreActivationResult, StoreError>,
) -> Result<RestoreActivationStepOutcome, IpcError> {
    let cid = args.cmd.command_id;
    match activation_res {
        Ok(activation) => {
            let receipt = commit_restore_activated_atomic_tx(
                &args.store,
                activation,
                args.backup_id,
                &args.cmd,
                args.command_digest,
                &args.actor_id,
                &args.actor_ref,
            )
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
            let _ = remove_restore_barrier_file(&base_cfg.maintenance_dir);
            Ok(RestoreActivationStepOutcome::Activated(receipt))
        }
        Err(StoreError::RestorationBlocked(reason)) => {
            let (cursor, _) = finalize_blocked_or_failed_source_blocking(
                args,
                base_cfg,
                Some(backup_dir),
                source_db_unreadable,
                &reason,
            );
            Ok(RestoreActivationStepOutcome::Blocked {
                reason,
                event_cursor: cursor,
            })
        }
        Err(err) => Err(store_error_to_ipc_error(&err, Some(cid))),
    }
}

async fn handle_restore_backup(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    handle_restore_backup_with_timeout(state, session, cmd, RESTORE_EXECUTOR_DRAIN_TIMEOUT).await
}

async fn decode_and_build_restore_args(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<Arc<RestoreBlockingArgs>, IpcError> {
    let cid = cmd.command_id;
    let payload: RestoreBackupPayload =
        decode_command_payload(cmd, "Payload RestoreBackup invalide")?;
    let command_digest =
        match preflight_wire_command_blocking(&state.store, &session.actor_id, cmd, false).await? {
            WireCommandPreflight::Proceed(d) | WireCommandPreflight::ProceedExistingReceipt(d) => d,
            WireCommandPreflight::Replay(_) => compute_command_digest_v2(cmd).map_err(|_| {
                internal_ipc_error("Digest filaire RestoreBackup impossible", Some(cid))
            })?,
        };
    let backup_id =
        validate_global_backup_command(session, cmd, payload.backup_id, "RestoreBackup")?;
    if !payload.confirm_exclusive_recovery {
        return Err(invalid_command_arg(
            cid,
            "RestoreBackup exige confirm_exclusive_recovery = true",
        ));
    }
    if payload
        .reason
        .as_deref()
        .is_some_and(|r| r.trim().is_empty())
    {
        return Err(invalid_command_arg(
            cid,
            "RestoreBackup : reason fourni ne peut pas être vide",
        ));
    }
    if !state.restore_activation_supported {
        return Err(IpcError::from_reason(
            ReasonCode::CapabilityUnavailable,
            "RestoreBackup indisponible sous --persist-sync-dir : la base restaurée ne serait ni publiée ni adoptée",
        )
        .with_command_id(cid));
    }
    Ok(Arc::new(RestoreBlockingArgs {
        store: Arc::clone(&state.store),
        state: Arc::clone(state),
        actor_id: session.actor_id.clone(),
        actor_ref: session.actor_ref.clone(),
        cmd: cmd.clone(),
        command_digest,
        backup_id,
        manifest_path: payload.manifest_path,
        expected_digest: payload.expected_manifest_digest,
    }))
}

async fn publish_blocked_restore_and_fail(
    state: &Arc<DaemonRuntimeState>,
    barrier_guard: RestoreBarrierGuard,
    args: &Arc<RestoreBlockingArgs>,
    base_cfg: &StoreConfig,
    backup_dir: PathBuf,
    source_db_unreadable: bool,
    reason: String,
) -> IpcError {
    let cid = args.cmd.command_id;
    let blk_args = Arc::clone(args);
    let blk_cfg = base_cfg.clone();
    let blk_reason = reason.clone();
    let (cursor, actual_mode) = tokio::task::spawn_blocking(move || {
        finalize_blocked_or_failed_source_blocking(
            &blk_args,
            &blk_cfg,
            Some(backup_dir),
            source_db_unreadable,
            &blk_reason,
        )
    })
    .await
    .unwrap_or((None, DaemonMode::ReadOnlyRecovery));
    state.set_mode(actual_mode);
    drop(barrier_guard);
    if let Some(ev) = cursor {
        publish_committed_events_ordered(state, ev.stream_id, ev.sequence.as_u64(), 1, &[]).await;
    }
    store_error_to_ipc_error(&StoreError::RestorationBlocked(reason), Some(cid))
}

async fn cleanup_step3_failure(
    state: &Arc<DaemonRuntimeState>,
    args: &Arc<RestoreBlockingArgs>,
    base_cfg: &StoreConfig,
    source_db_unreadable: bool,
    reason: &str,
) -> DaemonMode {
    let blk_args = Arc::clone(args);
    let blk_cfg = base_cfg.clone();
    let blk_reason = reason.to_owned();
    let (cursor, actual_mode) = tokio::task::spawn_blocking(move || {
        finalize_blocked_or_failed_source_blocking(
            &blk_args,
            &blk_cfg,
            None,
            source_db_unreadable,
            &blk_reason,
        )
    })
    .await
    .unwrap_or((None, DaemonMode::ReadOnlyRecovery));
    if let Some(ev) = cursor {
        publish_committed_events_ordered(state, ev.stream_id, ev.sequence.as_u64(), 1, &[]).await;
    }
    actual_mode
}

async fn run_step0_preflight(
    args: &Arc<RestoreBlockingArgs>,
    base_cfg: &StoreConfig,
) -> Result<BackupPreflight, IpcError> {
    let cid = args.cmd.command_id;
    let step0_args = Arc::clone(args);
    let step0_cfg = base_cfg.clone();
    tokio::task::spawn_blocking(move || validate_restore_preflight_step0(&step0_args, &step0_cfg))
        .await
        .map_err(|_| internal_ipc_error("Précontrôle RestoreBackup interrompu", Some(cid)))?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?
}

async fn handle_restore_backup_with_timeout(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    drain_timeout: Duration,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let args = decode_and_build_restore_args(state, session, cmd).await?;
    let _restore_guard = RESTORE_ASYNC_LOCK
        .get_or_init(|| AsyncMutex::new(()))
        .lock()
        .await;
    let base_cfg = state.store.config().clone();

    let backup_dir = match run_step0_preflight(&args, &base_cfg).await? {
        BackupPreflight::Replay(replay) => return Ok(replay),
        BackupPreflight::ValidateDir(dir) => dir,
    };

    let barrier_guard = RestoreBarrierGuard::engage(state);
    let barrier_args = Arc::clone(&args);
    let (source_db_unreadable, was_read_only_recovery) =
        match tokio::task::spawn_blocking(move || engage_restore_barrier_tx(&barrier_args))
            .await
            .map_err(|_| internal_ipc_error("Barrière RestoreBackup interrompue", Some(cid)))?
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?
        {
            EngageBarrierOutcome::Replay(replay) => {
                drop(barrier_guard);
                return Ok(replay);
            }
            EngageBarrierOutcome::Engaged {
                source_db_unreadable,
                was_read_only_recovery,
            } => (source_db_unreadable, was_read_only_recovery),
        };
    if was_read_only_recovery {
        state.set_mode(DaemonMode::ReadOnlyRecovery);
    } else {
        state.mark_draining();
    }

    if let Err(reason) = drain_and_neutralize_executors(
        state,
        cmd.authority_generation,
        source_db_unreadable,
        drain_timeout,
    )
    .await
    {
        return Err(publish_blocked_restore_and_fail(
            state,
            barrier_guard,
            &args,
            &base_cfg,
            backup_dir,
            source_db_unreadable,
            reason,
        )
        .await);
    }

    let step3_args = Arc::clone(&args);
    let step3_cfg = base_cfg.clone();
    let step3_flat: Result<RestoreActivationStepOutcome, IpcError> =
        tokio::task::spawn_blocking(move || {
            execute_restore_after_drain_blocking(
                &step3_args,
                &step3_cfg,
                backup_dir,
                source_db_unreadable,
            )
        })
        .await
        .map_err(|_| internal_ipc_error("Exécution RestoreBackup interrompue", Some(cid)))
        .and_then(|inner| inner);

    let (actual_mode, outcome_res) = match step3_flat {
        Ok(outcome) => (DaemonMode::ReadOnlyRecovery, Ok(outcome)),
        Err(ipc_err) => {
            let mode = cleanup_step3_failure(
                state,
                &args,
                &base_cfg,
                source_db_unreadable,
                &ipc_err.message,
            )
            .await;
            (mode, Err(ipc_err))
        }
    };
    state.set_mode(actual_mode);
    drop(barrier_guard);
    finalize_restore_step3_outcome(state, cid, outcome_res?).await
}

async fn finalize_restore_step3_outcome(
    state: &Arc<DaemonRuntimeState>,
    cid: CommandId,
    outcome: RestoreActivationStepOutcome,
) -> Result<CommandReceipt, IpcError> {
    match outcome {
        RestoreActivationStepOutcome::Activated(receipt) => {
            publish_committed_events_ordered(
                state,
                receipt.event_cursor.stream_id,
                receipt.event_cursor.sequence.as_u64(),
                1,
                &[],
            )
            .await;
            Ok(receipt)
        }
        RestoreActivationStepOutcome::Blocked {
            reason,
            event_cursor,
        } => {
            if let Some(ev) = event_cursor {
                publish_committed_events_ordered(state, ev.stream_id, ev.sequence.as_u64(), 1, &[])
                    .await;
            }
            Err(store_error_to_ipc_error(
                &StoreError::RestorationBlocked(reason),
                Some(cid),
            ))
        }
    }
}

// ---------------------------------------------------------------------------
// 7, 8 & 9. ResolveActionApproval, ReconcileAction & ResolveActionOutcome
// ---------------------------------------------------------------------------

fn resolve_action_project_conn(
    conn: &Connection,
    cid: CommandId,
    action_id: ActionId,
    cmd_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Result<Option<ProjectId>, IpcError>, StoreError> {
    let row: Option<Option<String>> = conn
        .query_row(
            "SELECT COALESCE(a.project_id, m.project_id)
             FROM actions a
             LEFT JOIN workflow_runs r ON r.run_id = a.run_id
             LEFT JOIN missions m ON m.mission_id = r.mission_id
             WHERE a.action_id = ?1",
            [action_id.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    let Some(proj_opt) = row else {
        return Ok(Err(
            not_found_projection("Action introuvable ou masquée").with_command_id(cid)
        ));
    };
    let entity_proj = parse_opt_project_id(proj_opt.as_deref())?;
    if let Some(allowed_set) = allowed
        && !entity_proj.is_some_and(|p| allowed_set.contains(&p))
    {
        return Ok(Err(
            not_found_projection("Action introuvable ou masquée").with_command_id(cid)
        ));
    }
    if let Some(pid) = cmd_project
        && entity_proj != Some(pid)
    {
        return Ok(Err(
            not_found_projection("Action introuvable ou masquée").with_command_id(cid)
        ));
    }
    Ok(Ok(entity_proj))
}

async fn cleanup_expired_terminal_approval_after_stale_epoch(
    state: &Arc<DaemonRuntimeState>,
    action_id: ActionId,
) {
    let store_alloc = Arc::clone(&state.store);
    if let Ok(Ok(Some(tid))) = tokio::task::spawn_blocking(move || {
        store_alloc.expire_terminal_approval_if_lease_expired(action_id)
    })
    .await
    {
        crate::guard_runtime::cleanup_terminal_session_secrets(state, tid);
    }

    let store_renewal = Arc::clone(&state.store);
    if let Ok(Ok(Some(cursor))) = tokio::task::spawn_blocking(move || {
        store_renewal.expire_terminal_renewal_if_lease_expired(action_id)
    })
    .await
    {
        crate::ipc::publish_committed_events_ordered(
            state,
            cursor.stream_id,
            cursor.sequence.as_u64(),
            1,
            &[],
        )
        .await;
    }
}

async fn prepare_denial_disposition_if_needed(
    state: &Arc<DaemonRuntimeState>,
    action_id: ActionId,
    decision: ApprovalDecision,
    cid: CommandId,
) -> Result<Option<unleash_store::PreparedObjectHandle>, IpcError> {
    if decision != ApprovalDecision::Deny {
        return Ok(None);
    }
    let store_prep = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || {
        store_prep.prepare_undispatched_terminal_disposition_for_denial(action_id)
    })
    .await
    .map_err(|_| internal_ipc_error("Préparation disposition terminal interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
}

async fn release_unused_denial_pin(
    state: &Arc<DaemonRuntimeState>,
    prep_disposition: Option<unleash_store::PreparedObjectHandle>,
) {
    if let Some(unused_pin) = prep_disposition {
        // No-op when `tx_resolve_action_approval(Deny)` consumed the pin; releases it on failure or replay.
        let store_rel = Arc::clone(&state.store);
        let _ = tokio::task::spawn_blocking(move || {
            store_rel.release_unused_disposition_pin(unused_pin)
        })
        .await;
    }
}

async fn handle_resolve_action_approval(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let payload: ResolveActionApprovalPayload =
        decode_command_payload(cmd, "Payload ResolveActionApproval invalide")?;
    if let WireCommandPreflight::Replay(replay) =
        preflight_wire_command_blocking(&state.store, &session.actor_id, cmd, false).await?
    {
        return Ok(replay);
    }
    if payload.action_id.as_uuid().is_nil() || payload.action_id.as_uuid() != cmd.aggregate_id {
        return Err(invalid_command_arg(
            cid,
            "ResolveActionApproval : action_id doit égaler aggregate_id",
        ));
    }
    if payload.approval_scope.trim().is_empty() || payload.reason.trim().is_empty() {
        return Err(invalid_command_arg(
            cid,
            "ResolveActionApproval : approval_scope et reason obligatoires",
        ));
    }

    let store = Arc::clone(&state.store);
    let aid = payload.action_id;
    let cmd_proj = cmd.project_id;
    let allowed = session.allowed_projects.clone();
    let scope_res = tokio::task::spawn_blocking(move || {
        store.read_snapshot(move |conn, _ctx| {
            resolve_action_project_conn(conn, cid, aid, cmd_proj, allowed.as_ref())
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture action interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
    let _entity_proj = scope_res?;

    let decision = match payload.decision {
        DtoApprovalDecision::Approve => ApprovalDecision::Approve,
        DtoApprovalDecision::Deny => ApprovalDecision::Deny,
        _ => {
            return Err(invalid_command_arg(
                cid,
                "decision ResolveActionApproval inconnue",
            ));
        }
    };

    // Pre-stage CAS proof handle only (no business state mutation before CAS/scope/digest check).
    let prep_disposition = prepare_denial_disposition_if_needed(state, aid, decision, cid).await?;

    let prepared = simple_prepared_command(
        session,
        cmd.clone(),
        AggregateKind::Action,
        ReceiptState::Completed,
        Some(format!("action:{}", payload.action_id)),
        CommandMutation::ResolveActionApproval {
            action_id: payload.action_id,
            caller: CallerAuthority {
                actor_id: session.actor_id.clone(),
                role: CallerRole::HumanOperator,
            },
            approval_scope: payload.approval_scope,
            payload_digest: payload.payload_digest,
            decision,
            reason: payload.reason,
        },
        Vec::new(),
    );
    let cmd_result = run_prepared_command(state, session, prepared).await;
    release_unused_denial_pin(state, prep_disposition).await;
    let receipt = match cmd_result {
        Ok(rcpt) => rcpt,
        Err(ipc_err) => {
            if decision == ApprovalDecision::Approve
                && ipc_err.reason_code == Some(ReasonCode::StaleEpoch)
            {
                cleanup_expired_terminal_approval_after_stale_epoch(state, aid).await;
            }
            return Err(ipc_err);
        }
    };
    if receipt.state == ReceiptState::Completed {
        match decision {
            ApprovalDecision::Approve => {
                crate::guard_runtime::spawn_resume_approved_action(state, payload.action_id);
            }
            ApprovalDecision::Deny => {
                crate::guard_runtime::cleanup_denied_action_secrets(state, payload.action_id).await;
                crate::guard_runtime::dispose_denied_action_intent(state, payload.action_id).await;
            }
        }
    }
    Ok(receipt)
}

fn check_evidence_project_ownership(
    ev_proj_opt: Option<&str>,
    expected_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(), StoreError> {
    let ev_proj = parse_opt_project_id(ev_proj_opt)?;
    if let Some(allowed_set) = allowed
        && !ev_proj.is_some_and(|p| allowed_set.contains(&p))
    {
        return Err(StoreError::EvidenceUnavailable(
            "preuve hors du périmètre projet autorisé".to_owned(),
        ));
    }
    if let Some(exp) = expected_project
        && ev_proj != Some(exp)
    {
        return Err(StoreError::EvidenceUnavailable(
            "preuve appartenant à un autre projet ou sans rattachement projet".to_owned(),
        ));
    }
    Ok(())
}

fn verify_evidence_digest_conn(
    conn: &Connection,
    evidence_id: EvidenceId,
    expected_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Sha256Digest, StoreError> {
    let row: Option<(String, String, Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT e.object_hash, e.availability, o.state,
                    COALESCE(a.project_id, am.project_id, rm.project_id, o.project_id)
             FROM evidence e
             LEFT JOIN actions a ON a.action_id = e.action_id
             LEFT JOIN workflow_runs ar ON ar.run_id = a.run_id
             LEFT JOIN missions am ON am.mission_id = ar.mission_id
             LEFT JOIN workflow_runs rr ON rr.run_id = e.run_id
             LEFT JOIN missions rm ON rm.mission_id = rr.mission_id
             LEFT JOIN object_records o ON o.object_hash = e.object_hash
             WHERE e.evidence_id = ?1",
            [evidence_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((object_hash, availability, obj_state, ev_proj_opt)) = row else {
        return Err(StoreError::EvidenceUnavailable(format!(
            "preuve {evidence_id} introuvable"
        )));
    };
    if availability != "available" || obj_state.as_deref() != Some("live") {
        return Err(StoreError::EvidenceUnavailable(format!(
            "preuve {evidence_id} non disponible (availability={availability}, obj_state={})",
            obj_state.as_deref().unwrap_or("missing")
        )));
    }
    check_evidence_project_ownership(ev_proj_opt.as_deref(), expected_project, allowed)?;
    Ok(object_hash.parse()?)
}

fn verify_available_evidence_by_digest_conn(
    conn: &Connection,
    digest: Sha256Digest,
    expected_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Sha256Digest, StoreError> {
    let digest_s = digest.as_prefixed_str();
    let mut stmt = conn.prepare(
        "SELECT COALESCE(a.project_id, am.project_id, rm.project_id, o.project_id)
         FROM evidence e
         JOIN object_records o ON o.object_hash = e.object_hash
         LEFT JOIN actions a ON a.action_id = e.action_id
         LEFT JOIN workflow_runs ar ON ar.run_id = a.run_id
         LEFT JOIN missions am ON am.mission_id = ar.mission_id
         LEFT JOIN workflow_runs rr ON rr.run_id = e.run_id
         LEFT JOIN missions rm ON rm.mission_id = rr.mission_id
         WHERE e.object_hash = ?1
           AND e.availability = 'available'
           AND o.state = 'live'",
    )?;
    let rows = stmt.query_map([&digest_s], |r| r.get::<_, Option<String>>(0))?;
    let mut matched = false;
    for item in rows {
        let ev_proj_opt = item?;
        if check_evidence_project_ownership(ev_proj_opt.as_deref(), expected_project, allowed)
            .is_ok()
        {
            matched = true;
            break;
        }
    }
    if !matched {
        return Err(StoreError::EvidenceUnavailable(format!(
            "aucune preuve disponible dans ce projet pour le digest {digest_s}"
        )));
    }
    Ok(digest)
}

fn resolve_reconcile_evidence_conn(
    conn: &Connection,
    outcome: ReconcileOutcome,
    expected_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    obs_ev: Option<EvidenceId>,
    ev_ref_str: Option<&str>,
) -> Result<Option<Sha256Digest>, StoreError> {
    let mut resolved_digest: Option<Sha256Digest> = None;
    if let Some(ev_id) = obs_ev {
        resolved_digest = Some(verify_evidence_digest_conn(
            conn,
            ev_id,
            expected_project,
            allowed,
        )?);
    }
    if let Some(er) = ev_ref_str {
        let verified = if let Ok(ev_id) = er.parse::<EvidenceId>() {
            Some(verify_evidence_digest_conn(
                conn,
                ev_id,
                expected_project,
                allowed,
            )?)
        } else if let Ok(d) = er.parse::<Sha256Digest>() {
            Some(verify_available_evidence_by_digest_conn(
                conn,
                d,
                expected_project,
                allowed,
            )?)
        } else if outcome == ReconcileOutcome::ConfirmedSuccess {
            return Err(StoreError::EvidenceUnavailable(
                "evidence_ref doit désigner un EvidenceId ou Sha256Digest de preuve disponible en base"
                    .to_owned(),
            ));
        } else {
            None
        };
        if let Some(d) = verified {
            if let Some(prev) = resolved_digest
                && prev != d
            {
                return Err(StoreError::InvalidArgument {
                    reason: None,
                    message: "evidence_ref diverge de observation_evidence_id".to_owned(),
                });
            }
            resolved_digest = Some(d);
        }
    }
    if outcome == ReconcileOutcome::ConfirmedSuccess && resolved_digest.is_none() {
        return Err(StoreError::EvidenceUnavailable(
            "ConfirmedSuccess exige une preuve disponible en base".to_owned(),
        ));
    }
    Ok(resolved_digest)
}

fn map_reconcile_outcome(outcome: Option<ReconcileActionOutcome>) -> ReconcileOutcome {
    match outcome {
        Some(ReconcileActionOutcome::ConfirmedSuccess) => ReconcileOutcome::ConfirmedSuccess,
        Some(ReconcileActionOutcome::ConfirmedFailureNoEffect) => {
            ReconcileOutcome::ConfirmedFailureNoEffect
        }
        Some(ReconcileActionOutcome::StillRunning) => ReconcileOutcome::StillRunning,
        Some(ReconcileActionOutcome::Conflict) => ReconcileOutcome::Conflict,
        // ObservationUnavailable ou absent demeure strictement Unknown (INV-035).
        _ => ReconcileOutcome::Unknown,
    }
}

async fn handle_reconcile_action(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let payload: ReconcileActionPayload =
        decode_command_payload(cmd, "Payload ReconcileAction invalide")?;
    if let WireCommandPreflight::Replay(replay) =
        preflight_wire_command_blocking(&state.store, &session.actor_id, cmd, false).await?
    {
        return Ok(replay);
    }
    if payload.action_id.as_uuid().is_nil() || payload.action_id.as_uuid() != cmd.aggregate_id {
        return Err(invalid_command_arg(
            cid,
            "ReconcileAction : action_id doit égaler aggregate_id",
        ));
    }
    if payload.reason.trim().is_empty() {
        return Err(invalid_command_arg(
            cid,
            "ReconcileAction : reason obligatoire",
        ));
    }

    let outcome = map_reconcile_outcome(payload.outcome);
    let store = Arc::clone(&state.store);
    let aid = payload.action_id;
    let cmd_proj = cmd.project_id;
    let allowed = session.allowed_projects.clone();
    let obs_ev = payload.observation_evidence_id;
    let ev_ref_str = payload.evidence_ref.clone();

    let precheck = tokio::task::spawn_blocking(move || {
        store.read_snapshot(move |conn, _ctx| {
            let entity_proj =
                match resolve_action_project_conn(conn, cid, aid, cmd_proj, allowed.as_ref())? {
                    Ok(p) => p,
                    Err(ipc) => return Ok(Err(ipc)),
                };
            Ok(Ok(resolve_reconcile_evidence_conn(
                conn,
                outcome,
                entity_proj,
                allowed.as_ref(),
                obs_ev,
                ev_ref_str.as_deref(),
            )?))
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Précontrôle ReconcileAction interrompu", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

    let evidence_digest = precheck?;
    let prepared = simple_prepared_command(
        session,
        cmd.clone(),
        AggregateKind::Action,
        ReceiptState::Completed,
        Some(format!("action:{}", payload.action_id)),
        CommandMutation::ReconcileAction {
            action_id: payload.action_id,
            caller: CallerAuthority {
                actor_id: session.actor_id.clone(),
                role: CallerRole::ReconcileCoordinator,
            },
            outcome,
            evidence_digest,
            receipt_hash: None,
            reason: payload.reason,
            expected_source_epoch: None,
            expected_source_fence: None,
        },
        Vec::new(),
    );
    let (receipt, newly_committed, _, _) =
        super::execute_prepared_command(state, session, prepared).await?;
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

fn parse_action_outcome_disposition(
    cid: CommandId,
    raw: &str,
) -> Result<ActionOutcomeDisposition, IpcError> {
    match raw.trim() {
        "accept_risk_retry" => Ok(ActionOutcomeDisposition::AcceptRiskRetry),
        "abandon_effect"
        | "abandon"
        | "acknowledge_unknown"
        | "confirmed_external_failure"
        | "compensated" => Ok(ActionOutcomeDisposition::AbandonEffect),
        "external_effect_confirmed_by_evidence" => {
            Ok(ActionOutcomeDisposition::ExternalEffectConfirmedByEvidence)
        }
        _ => Err(invalid_command_arg(
            cid,
            "disposition ResolveActionOutcome inconnue",
        )),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Validation portée action + vérification stricte des preuves disponibles en base"
)]
fn precheck_resolve_outcome_conn(
    conn: &Connection,
    cid: CommandId,
    aid: ActionId,
    cmd_proj: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    disposition: ActionOutcomeDisposition,
    evidence_ids: &[EvidenceId],
    ev_ref: Option<&str>,
) -> Result<Result<(), IpcError>, StoreError> {
    let entity_proj = match resolve_action_project_conn(conn, cid, aid, cmd_proj, allowed)? {
        Ok(p) => p,
        Err(ipc) => return Ok(Err(ipc)),
    };
    let mut verified_count = 0usize;
    for ev_id in evidence_ids {
        let _ = verify_evidence_digest_conn(conn, *ev_id, entity_proj, allowed)?;
        verified_count = verified_count.saturating_add(1);
    }
    if let Some(er) = ev_ref {
        if let Ok(ev_id) = er.parse::<EvidenceId>() {
            let _ = verify_evidence_digest_conn(conn, ev_id, entity_proj, allowed)?;
            verified_count = verified_count.saturating_add(1);
        } else if let Ok(digest) = er.parse::<Sha256Digest>() {
            let _ = verify_available_evidence_by_digest_conn(conn, digest, entity_proj, allowed)?;
            verified_count = verified_count.saturating_add(1);
        } else if disposition == ActionOutcomeDisposition::ExternalEffectConfirmedByEvidence {
            return Err(StoreError::EvidenceUnavailable(
                "external_effect_confirmed_by_evidence exige une preuve réelle existante en base"
                    .to_owned(),
            ));
        }
    }
    if disposition == ActionOutcomeDisposition::ExternalEffectConfirmedByEvidence
        && verified_count == 0
    {
        return Err(StoreError::EvidenceUnavailable(
            "external_effect_confirmed_by_evidence exige au moins une preuve disponible en base"
                .to_owned(),
        ));
    }
    Ok(Ok(()))
}

async fn handle_resolve_action_outcome(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let payload: ResolveActionOutcomePayload =
        decode_command_payload(cmd, "Payload ResolveActionOutcome invalide")?;
    if let WireCommandPreflight::Replay(replay) =
        preflight_wire_command_blocking(&state.store, &session.actor_id, cmd, false).await?
    {
        return Ok(replay);
    }
    if payload.action_id.as_uuid().is_nil() || payload.action_id.as_uuid() != cmd.aggregate_id {
        return Err(invalid_command_arg(
            cid,
            "ResolveActionOutcome : action_id doit égaler aggregate_id",
        ));
    }
    if payload.reason.trim().is_empty() {
        return Err(invalid_command_arg(
            cid,
            "ResolveActionOutcome : reason obligatoire",
        ));
    }
    let disposition = parse_action_outcome_disposition(cid, &payload.disposition)?;

    let store = Arc::clone(&state.store);
    let aid = payload.action_id;
    let cmd_proj = cmd.project_id;
    let allowed = session.allowed_projects.clone();
    let evidence_ids = payload.evidence_ids.clone();
    let ev_ref = payload.evidence_ref.clone();
    let scope_res = tokio::task::spawn_blocking(move || {
        store.read_snapshot(move |conn, _ctx| {
            precheck_resolve_outcome_conn(
                conn,
                cid,
                aid,
                cmd_proj,
                allowed.as_ref(),
                disposition,
                &evidence_ids,
                ev_ref.as_deref(),
            )
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Précontrôle ResolveActionOutcome interrompu", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
    scope_res?;

    let effective_evidence_ref = payload
        .evidence_ref
        .or_else(|| payload.evidence_ids.first().map(ToString::to_string));
    let prepared = simple_prepared_command(
        session,
        cmd.clone(),
        AggregateKind::Action,
        ReceiptState::Completed,
        Some(format!("action:{}", payload.action_id)),
        CommandMutation::ResolveActionOutcome {
            action_id: payload.action_id,
            caller: CallerAuthority {
                actor_id: session.actor_id.clone(),
                role: CallerRole::HumanOperator,
            },
            disposition,
            reason: payload.reason,
            evidence_ref: effective_evidence_ref,
        },
        Vec::new(),
    );
    let (receipt, newly_committed, _, _) =
        super::execute_prepared_command(state, session, prepared).await?;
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

// ---------------------------------------------------------------------------
// 10. ResumeRecoveredInvocation (command)
// ---------------------------------------------------------------------------

fn verify_invocation_budgets_conn(
    conn: &Connection,
    inv_id: unleash_domain::InvocationId,
    entity_proj: Option<ProjectId>,
) -> Result<(), StoreError> {
    let inv_s = inv_id.to_string();
    let unknown_account: Option<String> = conn
        .query_row(
            "SELECT r.account_id
             FROM budget_reservations r
             JOIN actions a ON a.action_id = r.action_id
             WHERE a.invocation_id = ?1 AND r.state = 'unknown'
             LIMIT 1",
            [&inv_s],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(account_id) = unknown_account {
        return Err(StoreError::BudgetExhausted { account_id });
    }

    let proj_s = entity_proj.map(|p| p.to_string());
    let mut stmt = conn.prepare(
        "SELECT account_id, limit_micros, spent_micros, reserved_micros
         FROM budget_accounts
         WHERE scope_type = 'global'
            OR (?1 IS NOT NULL AND scope_type = 'project' AND scope_id = ?1)
            OR account_id IN (
                SELECT r.account_id
                FROM budget_reservations r
                JOIN actions a ON a.action_id = r.action_id
                WHERE a.invocation_id = ?2
            )",
    )?;
    let rows = stmt.query_map(params![proj_s, inv_s], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, i64>(3)?,
        ))
    })?;
    for item in rows {
        let (account_id, limit_micros, spent_micros, reserved_micros) = item?;
        if spent_micros.saturating_add(reserved_micros) >= limit_micros {
            return Err(StoreError::BudgetExhausted { account_id });
        }
    }
    Ok(())
}

fn precheck_resume_invocation_conn(
    conn: &Connection,
    cid: CommandId,
    inv_id: unleash_domain::InvocationId,
    cmd_proj: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    ctx_man: Option<unleash_domain::ManifestId>,
    neut_ev: Option<EvidenceId>,
) -> Result<Result<(), IpcError>, StoreError> {
    let inv_row: Option<(Option<String>, String)> = conn
        .query_row(
            "SELECT a.project_id, i.context_manifest_id
             FROM invocations i
             JOIN agents a ON a.agent_id = i.agent_id
             WHERE i.invocation_id = ?1",
            [inv_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((proj_opt, stored_man_id)) = inv_row else {
        return Ok(Err(not_found_projection(
            "Invocation introuvable ou masquée",
        )
        .with_command_id(cid)));
    };
    let entity_proj = parse_opt_project_id(proj_opt.as_deref())?;
    if let Some(allowed_set) = allowed
        && !entity_proj.is_some_and(|p| allowed_set.contains(&p))
    {
        return Ok(Err(not_found_projection(
            "Invocation introuvable ou masquée",
        )
        .with_command_id(cid)));
    }
    if let Some(pid) = cmd_proj
        && entity_proj != Some(pid)
    {
        return Ok(Err(not_found_projection(
            "Invocation introuvable ou masquée",
        )
        .with_command_id(cid)));
    }

    if let Some(expected_man) = ctx_man
        && expected_man.to_string() != stored_man_id
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: "context_manifest_id divergent de l'invocation".to_owned(),
        });
    }
    // Vérifier inconditionnellement que l'objet CAS du manifeste effectif est live (`E6`),
    // même lorsque `payload.context_manifest_id` est omis (`None`).
    let obj_state: Option<String> = conn
        .query_row(
            "SELECT o.state
             FROM context_manifests m
             LEFT JOIN object_records o ON o.object_hash = m.content_hash
             WHERE m.manifest_id = ?1",
            [&stored_man_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    if obj_state.as_deref() != Some("live") {
        return Err(StoreError::EvidenceUnavailable(
            "objet du manifeste de contexte non disponible".to_owned(),
        ));
    }

    verify_invocation_budgets_conn(conn, inv_id, entity_proj)?;

    if let Some(ev_id) = neut_ev {
        let _ = verify_evidence_digest_conn(conn, ev_id, entity_proj, allowed)?;
    }
    Ok(Ok(()))
}

async fn handle_resume_recovered_invocation(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let _wire_guard = acquire_wire_command_lock(&session.actor_id, cid).await;
    let payload: ResumeRecoveredInvocationPayload =
        decode_command_payload(cmd, "Payload ResumeRecoveredInvocation invalide")?;
    let (wire_digest, existing_receipt) =
        match preflight_wire_command_blocking(&state.store, &session.actor_id, cmd, true).await? {
            WireCommandPreflight::Replay(replay) => return Ok(replay),
            WireCommandPreflight::Proceed(d) => (d, false),
            WireCommandPreflight::ProceedExistingReceipt(d) => (d, true),
        };
    if payload.invocation_id.as_uuid().is_nil()
        || payload.invocation_id.as_uuid() != cmd.aggregate_id
    {
        return Err(invalid_command_arg(
            cid,
            "ResumeRecoveredInvocation : invocation_id doit égaler aggregate_id",
        ));
    }
    if payload.reason.trim().is_empty() {
        return Err(invalid_command_arg(
            cid,
            "ResumeRecoveredInvocation : reason obligatoire",
        ));
    }
    if payload.budget_verified == Some(false) {
        return Err(store_error_to_ipc_error(
            &StoreError::BudgetExhausted {
                account_id: String::from("invocation_budget"),
            },
            Some(cid),
        ));
    }

    if !existing_receipt {
        let store_check = Arc::clone(&state.store);
        let inv_id = payload.invocation_id;
        let cmd_proj = cmd.project_id;
        let allowed = session.allowed_projects.clone();
        let neut_ev = payload.neutralization_evidence_id;
        let ctx_man = payload.context_manifest_id;

        let scope_res = tokio::task::spawn_blocking(move || {
            store_check.read_snapshot(move |conn, _ctx| {
                precheck_resume_invocation_conn(
                    conn,
                    cid,
                    inv_id,
                    cmd_proj,
                    allowed.as_ref(),
                    ctx_man,
                    neut_ev,
                )
            })
        })
        .await
        .map_err(|_| {
            internal_ipc_error(
                "Précontrôle ResumeRecoveredInvocation interrompu",
                Some(cid),
            )
        })?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
        scope_res?;
    }

    let req = ResumeRecoveredInvocationRequest {
        command_id: cmd.command_id,
        request_id: cmd.request_id,
        actor_id: session.actor_id.clone(),
        authority_generation: cmd.authority_generation,
        invocation_id: payload.invocation_id,
        expected_revision: cmd.expected_revision,
        reason: payload.reason,
    };

    let store = Arc::clone(&state.store);
    let commit = tokio::task::spawn_blocking(move || store.resume_recovered_invocation(req))
        .await
        .map_err(|_| {
            internal_ipc_error("Exécution ResumeRecoveredInvocation interrompue", Some(cid))
        })?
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

// ---------------------------------------------------------------------------
// 11, 12 & 13. SuspendSubject, ResumeSubject & RevokeSubject (commands)
// ---------------------------------------------------------------------------

fn parse_subject_kind(raw: &str, command_id: CommandId) -> Result<SubjectKind, IpcError> {
    match raw {
        "agent" => Ok(SubjectKind::Agent),
        "actor" | "principal" => Ok(SubjectKind::Actor),
        "provider_account" | "provider_profile" => Ok(SubjectKind::ProviderAccount),
        "connector_account" => Ok(SubjectKind::ConnectorAccount),
        "skill" => Ok(SubjectKind::Skill),
        "automation" => Ok(SubjectKind::Automation),
        "client" => Ok(SubjectKind::Client),
        "workflow" => Ok(SubjectKind::Workflow),
        _ => Err(invalid_command_arg(
            command_id,
            "subject_kind inconnu pour gouvernance de sujet",
        )),
    }
}

fn resolve_subject_scope(
    command_id: CommandId,
    cmd_project: Option<ProjectId>,
    scope_kind: Option<ScopeKind>,
    scope_id: Option<&str>,
) -> Result<(String, String), IpcError> {
    match (cmd_project, scope_kind) {
        (Some(pid), None | Some(ScopeKind::Project)) => {
            if let Some(sid) = scope_id
                && sid != pid.to_string()
            {
                return Err(invalid_command_arg(
                    command_id,
                    "scope_id divergent de project_id",
                ));
            }
            Ok((String::from("project"), pid.to_string()))
        }
        (None, None | Some(ScopeKind::Global)) => {
            if let Some(sid) = scope_id
                && sid != "global"
            {
                return Err(invalid_command_arg(
                    command_id,
                    "scope_id global doit valoir 'global'",
                ));
            }
            Ok((String::from("global"), String::from("global")))
        }
        _ => Err(invalid_command_arg(
            command_id,
            "Combinaison scope_kind / project_id invalide pour gouvernance de sujet",
        )),
    }
}

type SubjectTransitionArgs = (
    Option<String>,
    Option<String>,
    Option<ScopeKind>,
    Option<String>,
    String,
);

fn parse_subject_transition_args(cmd: &CommandEnvelope) -> Result<SubjectTransitionArgs, IpcError> {
    let cid = cmd.command_id;
    match cmd.command_type.as_str() {
        "SuspendSubject" => {
            let p: SuspendSubjectPayload =
                decode_command_payload(cmd, "Payload SuspendSubject invalide")?;
            Ok((
                p.subject_kind,
                p.subject_id,
                p.scope_kind,
                p.scope_id,
                p.reason,
            ))
        }
        "ResumeSubject" => {
            let p: ResumeSubjectPayload =
                decode_command_payload(cmd, "Payload ResumeSubject invalide")?;
            Ok((
                p.subject_kind,
                p.subject_id,
                p.scope_kind,
                p.scope_id,
                p.reason,
            ))
        }
        "RevokeSubject" => {
            let p: RevokeSubjectPayload =
                decode_command_payload(cmd, "Payload RevokeSubject invalide")?;
            Ok((
                p.subject_kind,
                p.subject_id,
                p.scope_kind,
                p.scope_id,
                p.reason,
            ))
        }
        _ => Err(internal_ipc_error("Commande sujet inattendue", Some(cid))),
    }
}

fn check_subject_entity_project_conn(
    conn: &Connection,
    kind: SubjectKind,
    subject_id: &str,
    eff_scope_kind: &str,
    eff_scope_id: &str,
) -> Result<bool, StoreError> {
    let expected_pid = if eff_scope_kind == "project" {
        Some(eff_scope_id.parse::<ProjectId>()?)
    } else {
        None
    };

    let entity_proj: Option<Option<String>> = match kind {
        SubjectKind::Agent => conn
            .query_row(
                "SELECT project_id FROM agents WHERE agent_id = ?1",
                [subject_id],
                |r| r.get(0),
            )
            .optional()?,
        SubjectKind::Workflow => conn
            .query_row(
                "SELECT publication_project_id FROM workflow_versions WHERE workflow_version_id = ?1",
                [subject_id],
                |r| r.get(0),
            )
            .optional()?,
        SubjectKind::Automation => conn
            .query_row(
                "SELECT project_id FROM automation_drafts WHERE draft_id = ?1",
                [subject_id],
                |r| r.get(0),
            )
            .optional()?
            .map(Some),
        SubjectKind::ConnectorAccount => conn
            .query_row(
                "SELECT owner_id FROM connector_assignments
                 WHERE connector_account_id = ?1 AND owner_type = 'project'
                 LIMIT 1",
                [subject_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .map(Some),
        _ => None,
    };

    if let Some(proj_opt) = entity_proj {
        let actual_pid = parse_opt_project_id(proj_opt.as_deref())?;
        if let Some(exp) = expected_pid
            && actual_pid != Some(exp)
        {
            return Ok(false);
        }
    }

    if expected_pid.is_some() {
        let has_in_scope: bool = conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM subject_suspensions
                WHERE subject_kind = ?1 AND subject_id = ?2
                  AND scope_kind = ?3 AND scope_id = ?4
            )",
            params![kind.as_str(), subject_id, eff_scope_kind, eff_scope_id],
            |r| r.get(0),
        )?;
        let has_foreign_only: bool = !has_in_scope
            && conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM subject_suspensions
                    WHERE subject_kind = ?1 AND subject_id = ?2
                      AND (scope_kind != ?3 OR scope_id != ?4)
                )",
                params![kind.as_str(), subject_id, eff_scope_kind, eff_scope_id],
                |r| r.get(0),
            )?;
        if has_foreign_only {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn resolve_subject_kind_and_ownership(
    state: &DaemonRuntimeState,
    cid: CommandId,
    raw_kind: Option<&str>,
    subject_id: &str,
    agg_id: Uuid,
    eff_scope_kind: &str,
    eff_scope_id: &str,
) -> Result<SubjectKind, IpcError> {
    let explicit_kind = raw_kind.map(|s| parse_subject_kind(s, cid)).transpose()?;
    let store = Arc::clone(&state.store);
    let sid_lookup = subject_id.to_owned();
    let agg_s = agg_id.to_string();
    let sk_c = eff_scope_kind.to_owned();
    let sid_c = eff_scope_id.to_owned();

    let (inferred_opt, owned_ok): (Option<String>, bool) = tokio::task::spawn_blocking(move || {
        store.read_snapshot(move |conn, _ctx| {
            let inferred: Option<String> = if explicit_kind.is_none() {
                conn.query_row(
                    "SELECT subject_kind FROM subject_suspensions
                     WHERE (subject_id = ?1 OR suspension_id = ?2)
                       AND scope_kind = ?3 AND scope_id = ?4
                     LIMIT 1",
                    params![sid_lookup, agg_s, sk_c, sid_c],
                    |r| r.get(0),
                )
                .optional()?
            } else {
                None
            };
            let effective = match explicit_kind {
                Some(k) => Some(k),
                None => inferred.as_deref().and_then(|raw| match raw {
                    "agent" => Some(SubjectKind::Agent),
                    "actor" => Some(SubjectKind::Actor),
                    "provider_account" => Some(SubjectKind::ProviderAccount),
                    "connector_account" => Some(SubjectKind::ConnectorAccount),
                    "skill" => Some(SubjectKind::Skill),
                    "automation" => Some(SubjectKind::Automation),
                    "client" => Some(SubjectKind::Client),
                    "workflow" => Some(SubjectKind::Workflow),
                    _ => None,
                }),
            };
            let ok = match effective {
                Some(k) => check_subject_entity_project_conn(conn, k, &sid_lookup, &sk_c, &sid_c)?,
                None => true,
            };
            Ok((inferred, ok))
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture subject_suspensions interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

    let kind = match (explicit_kind, inferred_opt) {
        (Some(k), _) => k,
        (None, Some(ref s)) => parse_subject_kind(s, cid)?,
        (None, None) => {
            return Err(invalid_command_arg(
                cid,
                "subject_kind obligatoire pour gouvernance de sujet",
            ));
        }
    };
    if !owned_ok {
        return Err(not_found_projection("Sujet introuvable ou masqué").with_command_id(cid));
    }
    Ok(kind)
}

async fn handle_subject_transition(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let (raw_kind, raw_subject_id, scope_kind, scope_id, reason) =
        parse_subject_transition_args(cmd)?;
    if let WireCommandPreflight::Replay(replay) =
        preflight_wire_command_blocking(&state.store, &session.actor_id, cmd, false).await?
    {
        return Ok(replay);
    }
    if reason.trim().is_empty() {
        return Err(invalid_command_arg(
            cid,
            "reason obligatoire pour gouvernance de sujet",
        ));
    }
    let subject_id = raw_subject_id.unwrap_or_else(|| cmd.aggregate_id.to_string());
    if subject_id.trim().is_empty() {
        return Err(invalid_command_arg(cid, "subject_id vide"));
    }
    let (eff_scope_kind, eff_scope_id) =
        resolve_subject_scope(cid, cmd.project_id, scope_kind, scope_id.as_deref())?;
    let subject_kind = resolve_subject_kind_and_ownership(
        state,
        cid,
        raw_kind.as_deref(),
        &subject_id,
        cmd.aggregate_id,
        &eff_scope_kind,
        &eff_scope_id,
    )
    .await?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let actor_ref = session.actor_ref.clone();
    let caller = tokio::task::spawn_blocking(move || {
        store.resolve_create_agent_caller(&actor_id, &actor_ref)
    })
    .await
    .map_err(|_| internal_ipc_error("Résolution de l’autorité du sujet interrompue", Some(cid)))?
    .map_err(|error| store_error_to_ipc_error(&error, Some(cid)))?;
    if caller.role != CallerRole::HumanOperator {
        return Err(store_error_to_ipc_error(
            &StoreError::CapabilityDenied {
                reason: ReasonCode::OperationNotAuthorized,
                message: "La gouvernance d’un sujet exige un opérateur humain authentifié".into(),
            },
            Some(cid),
        ));
    }
    let result_ref = Some(format!("subject:{}:{subject_id}", subject_kind.as_str()));

    let mutation = match cmd.command_type.as_str() {
        "SuspendSubject" => CommandMutation::SuspendSubject {
            subject_kind,
            subject_id,
            scope_kind: eff_scope_kind,
            scope_id: eff_scope_id,
            reason,
            caller,
            // Aucune négociation GuardPort active : ne jamais prétendre une propagation externe.
            guard_propagated: false,
        },
        "ResumeSubject" => CommandMutation::ResumeSubject {
            subject_kind,
            subject_id,
            scope_kind: eff_scope_kind,
            scope_id: eff_scope_id,
            reason,
            caller,
        },
        "RevokeSubject" => CommandMutation::RevokeSubject {
            subject_kind,
            subject_id,
            scope_kind: eff_scope_kind,
            scope_id: eff_scope_id,
            reason,
            caller,
            guard_propagated: false,
        },
        _ => {
            return Err(internal_ipc_error("Commande sujet inattendue", Some(cid)));
        }
    };

    let prepared = simple_prepared_command(
        session,
        cmd.clone(),
        AggregateKind::SubjectSuspension,
        ReceiptState::Completed,
        result_ref,
        mutation,
        Vec::new(),
    );
    run_prepared_command(state, session, prepared).await
}

// ---------------------------------------------------------------------------
// 14. RecordDeclassificationDecision (command)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum ResolvedDeclassRefProject {
    Scoped(ProjectId),
    Global,
}

fn check_resolved_ref_allowed(
    resolved: ResolvedDeclassRefProject,
    ref_label: &str,
    cmd_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    cid: CommandId,
    explicit_project_syntax: bool,
) -> Result<Option<ProjectId>, IpcError> {
    match resolved {
        ResolvedDeclassRefProject::Scoped(pid) => {
            if let Some(allowed_set) = allowed
                && !allowed_set.contains(&pid)
            {
                if explicit_project_syntax {
                    return Err(access_denied_cmd(
                        cid,
                        &format!("Référence '{ref_label}' hors du périmètre projet autorisé"),
                    ));
                }
                return Err(not_found_projection(
                    "Référence de déclassification introuvable ou masquée",
                )
                .with_command_id(cid));
            }
            if let Some(cp) = cmd_project
                && pid != cp
            {
                if explicit_project_syntax {
                    return Err(access_denied_cmd(
                        cid,
                        &format!("Référence '{ref_label}' divergente du projet de la commande"),
                    ));
                }
                return Err(not_found_projection(
                    "Référence de déclassification introuvable ou masquée",
                )
                .with_command_id(cid));
            }
            Ok(Some(pid))
        }
        ResolvedDeclassRefProject::Global => {
            if allowed.is_some() && cmd_project.is_none() {
                return Err(access_denied_cmd(
                    cid,
                    &format!(
                        "Référence globale '{ref_label}' interdite sans contexte projet autorisé"
                    ),
                ));
            }
            Ok(None)
        }
    }
}

fn lookup_single_project_col_conn(
    conn: &Connection,
    sql: &str,
    param: &str,
    cid: CommandId,
) -> Result<(ResolvedDeclassRefProject, bool), IpcError> {
    let map_store = |e: StoreError| store_error_to_ipc_error(&e, Some(cid));
    let row: Option<Option<String>> = conn
        .query_row(sql, [param], |r| r.get(0))
        .optional()
        .map_err(|e| map_store(StoreError::from_rusqlite(e)))?;
    let Some(proj_opt) = row else {
        return Err(
            not_found_projection("Référence de déclassification introuvable ou masquée")
                .with_command_id(cid),
        );
    };
    match parse_opt_project_id(proj_opt.as_deref()).map_err(map_store)? {
        Some(pid) => Ok((ResolvedDeclassRefProject::Scoped(pid), false)),
        None => Ok((ResolvedDeclassRefProject::Global, false)),
    }
}

fn check_object_record_ref_conn(
    conn: &Connection,
    object_hash: &str,
    ref_label: &str,
    cmd_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    cid: CommandId,
    require_row: bool,
) -> Result<Option<ProjectId>, IpcError> {
    let map_store = |e: StoreError| store_error_to_ipc_error(&e, Some(cid));
    let row: Option<(Option<String>, String)> = conn
        .query_row(
            "SELECT
                COALESCE(
                    o.project_id,
                    (SELECT COALESCE(a.project_id, am.project_id, rm.project_id)
                     FROM evidence e
                     LEFT JOIN actions a ON a.action_id = e.action_id
                     LEFT JOIN workflow_runs ar ON ar.run_id = a.run_id
                     LEFT JOIN missions am ON am.mission_id = ar.mission_id
                     LEFT JOIN workflow_runs rr ON rr.run_id = e.run_id
                     LEFT JOIN missions rm ON rm.mission_id = rr.mission_id
                     WHERE e.object_hash = o.object_hash
                     LIMIT 1),
                    (SELECT ag.project_id
                     FROM context_manifests m
                     JOIN sessions s ON s.session_id = m.session_id
                     JOIN agents ag ON ag.agent_id = s.agent_id
                     WHERE m.content_hash = o.object_hash
                     LIMIT 1),
                    (SELECT ss.project_id
                     FROM source_snapshots ss
                     WHERE ss.manifest_object_hash = o.object_hash
                     LIMIT 1)
                ),
                o.state
             FROM object_records o
             WHERE o.object_hash = ?1",
            [object_hash],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| map_store(StoreError::from_rusqlite(e)))?;

    let Some((proj_opt, obj_state)) = row else {
        if require_row {
            return Err(not_found_projection(
                "Référence de déclassification introuvable ou masquée",
            )
            .with_command_id(cid));
        }
        return Ok(None);
    };

    let resolved = match parse_opt_project_id(proj_opt.as_deref()).map_err(map_store)? {
        Some(pid) => ResolvedDeclassRefProject::Scoped(pid),
        None => ResolvedDeclassRefProject::Global,
    };
    let scoped_pid =
        check_resolved_ref_allowed(resolved, ref_label, cmd_project, allowed, cid, false)?;

    if obj_state != "live" {
        return Err(map_store(StoreError::EvidenceUnavailable(format!(
            "objet '{ref_label}' non disponible ({obj_state})"
        ))));
    }
    Ok(scoped_pid)
}

fn lookup_declass_ref_project_conn(
    conn: &Connection,
    raw_ref: &str,
    cmd_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    cid: CommandId,
) -> Result<Option<ProjectId>, IpcError> {
    if let Some(pid_raw) = raw_ref.strip_prefix("project:") {
        let pid: ProjectId = pid_raw.parse().map_err(|_| {
            invalid_command_arg(cid, &format!("project_id invalide dans '{raw_ref}'"))
        })?;
        return check_resolved_ref_allowed(
            ResolvedDeclassRefProject::Scoped(pid),
            raw_ref,
            cmd_project,
            allowed,
            cid,
            true,
        );
    }
    if let Some(obj_ref) = raw_ref
        .strip_prefix("artifact:")
        .or_else(|| raw_ref.strip_prefix("object:"))
    {
        return check_object_record_ref_conn(
            conn,
            obj_ref,
            raw_ref,
            cmd_project,
            allowed,
            cid,
            true,
        );
    }

    let (resolved, explicit_proj) = if let Some(sid) = raw_ref.strip_prefix("session:") {
        lookup_single_project_col_conn(
            conn,
            "SELECT a.project_id FROM sessions s JOIN agents a ON a.agent_id = s.agent_id WHERE s.session_id = ?1",
            sid,
            cid,
        )?
    } else if let Some(mid) = raw_ref.strip_prefix("manifest:") {
        lookup_single_project_col_conn(
            conn,
            "SELECT a.project_id FROM context_manifests m JOIN sessions s ON s.session_id = m.session_id JOIN agents a ON a.agent_id = s.agent_id WHERE m.manifest_id = ?1",
            mid,
            cid,
        )?
    } else if let Some(ws_id) = raw_ref.strip_prefix("workspace:") {
        lookup_single_project_col_conn(
            conn,
            "SELECT project_id FROM workspaces WHERE workspace_id = ?1",
            ws_id,
            cid,
        )?
    } else if let Some(wt_id) = raw_ref.strip_prefix("worktree:") {
        lookup_single_project_col_conn(
            conn,
            "SELECT project_id FROM worktrees WHERE worktree_id = ?1",
            wt_id,
            cid,
        )?
    } else if let Some(snap_id) = raw_ref.strip_prefix("snapshot:") {
        lookup_single_project_col_conn(
            conn,
            "SELECT project_id FROM source_snapshots WHERE snapshot_id = ?1",
            snap_id,
            cid,
        )?
    } else if let Some(profile_ref) = raw_ref.strip_prefix("profile:") {
        lookup_single_project_col_conn(
            conn,
            "SELECT CASE WHEN scope_kind = 'project' THEN scope_owner_key ELSE NULL END
             FROM provider_profiles
             WHERE profile_version_ref = ?1 OR profile_id = ?1
             ORDER BY profile_version DESC
             LIMIT 1",
            profile_ref,
            cid,
        )?
    } else {
        return Err(invalid_command_arg(
            cid,
            &format!("Préfixe de référence de déclassification non reconnu : '{raw_ref}'"),
        ));
    };

    check_resolved_ref_allowed(resolved, raw_ref, cmd_project, allowed, cid, explicit_proj)
}

fn verify_declassification_authorization_conn(
    conn: &Connection,
    cid: CommandId,
    cmd_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    sources: &[String],
    destination: &str,
    content_digest: Sha256Digest,
) -> Result<(bool, bool), IpcError> {
    let map_store = |e: StoreError| store_error_to_ipc_error(&e, Some(cid));
    let mut touched_projects = HashSet::new();
    if let Some(cp) = cmd_project {
        touched_projects.insert(cp);
    }

    if let Some(obj_pid) = check_object_record_ref_conn(
        conn,
        &content_digest.as_prefixed_str(),
        &content_digest.to_string(),
        cmd_project,
        allowed,
        cid,
        false,
    )? {
        touched_projects.insert(obj_pid);
    }

    let mut authorized_sources = true;
    for src in sources {
        if let Some(pid) = lookup_declass_ref_project_conn(conn, src, cmd_project, allowed, cid)? {
            touched_projects.insert(pid);
        }
    }
    if sources.is_empty() {
        authorized_sources = false;
    }

    let authorized_destination = true;
    if let Some(pid) =
        lookup_declass_ref_project_conn(conn, destination, cmd_project, allowed, cid)?
    {
        touched_projects.insert(pid);
    }

    let global_frozen: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM recovery_scope_freezes WHERE state = 'frozen' AND global_freeze = 1)",
            [],
            |r| r.get(0),
        )
        .map_err(|e| map_store(StoreError::from_rusqlite(e)))?;
    if global_frozen {
        return Err(map_store(StoreError::RecoveryInProgress(
            "déclassification refusée pendant un gel global de récupération".to_owned(),
        )));
    }
    for pid in &touched_projects {
        let frozen: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM recovery_scope_freezes WHERE state = 'frozen' AND scope_id = ?1)",
                [pid.to_string()],
                |r| r.get(0),
            )
            .map_err(|e| map_store(StoreError::from_rusqlite(e)))?;
        if frozen {
            return Err(map_store(StoreError::RecoveryInProgress(format!(
                "portée '{pid}' gelée par récupération"
            ))));
        }
    }

    Ok((authorized_sources, authorized_destination))
}

fn validate_declassification_sources(
    cid: CommandId,
    raw_sources: &[unleash_protocol::dto::DeclassificationSourceRef],
) -> Result<(Vec<String>, String, String), IpcError> {
    if raw_sources.is_empty() {
        return Err(invalid_command_arg(
            cid,
            "RecordDeclassificationDecision requiert au moins une source",
        ));
    }
    let mut before_policy: Option<String> = None;
    let mut after_policy: Option<String> = None;
    let mut sources = Vec::with_capacity(raw_sources.len());
    for src in raw_sources {
        if src.source_ref.trim().is_empty()
            || src.policy_before.trim().is_empty()
            || src.policy_after.trim().is_empty()
        {
            return Err(invalid_command_arg(
                cid,
                "RecordDeclassificationDecision : champs source incomplets",
            ));
        }
        match (&before_policy, &after_policy) {
            (Some(b), Some(a)) if b != &src.policy_before || a != &src.policy_after => {
                return Err(store_error_to_ipc_error(
                    &StoreError::ContractViolation {
                        reason: Some(ReasonCode::DataPolicyConflict),
                        message: "politiques avant/après divergentes entre sources".to_owned(),
                    },
                    Some(cid),
                ));
            }
            (None, None) => {
                before_policy = Some(src.policy_before.clone());
                after_policy = Some(src.policy_after.clone());
            }
            _ => {}
        }
        sources.push(src.source_ref.clone());
    }
    let (Some(before), Some(after)) = (before_policy, after_policy) else {
        return Err(invalid_command_arg(
            cid,
            "RecordDeclassificationDecision : politiques de source absentes",
        ));
    };
    Ok((sources, before, after))
}

async fn authorize_declassification_payload(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    payload: &RecordDeclassificationDecisionPayload,
) -> Result<(Vec<String>, String, String, TimestampMs, bool, bool), IpcError> {
    let cid = cmd.command_id;
    if cmd.aggregate_id.is_nil() {
        return Err(invalid_command_arg(
            cid,
            "RecordDeclassificationDecision requiert aggregate_id non nul",
        ));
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
    let Some(valid_until_raw) = payload.valid_until_ms else {
        return Err(store_error_to_ipc_error(
            &StoreError::ContractViolation {
                reason: Some(ReasonCode::DataPolicyConflict),
                message: "valid_until_ms futur obligatoire pour déclassifier".to_owned(),
            },
            Some(cid),
        ));
    };
    if payload.transformation.trim().is_empty()
        || payload.destination.trim().is_empty()
        || payload.scope.trim().is_empty()
        || payload.justification.trim().is_empty()
    {
        return Err(invalid_command_arg(
            cid,
            "RecordDeclassificationDecision : transformation, destination, scope et justification obligatoires",
        ));
    }
    let (sources, before_policy, after_policy) =
        validate_declassification_sources(cid, &payload.sources)?;

    let store_check = Arc::clone(&state.store);
    let cmd_proj = cmd.project_id;
    let allowed = session.allowed_projects.clone();
    let sources_check = sources.clone();
    let dest_check = payload.destination.clone();
    let digest_check = payload.content_digest;
    let (authorized_on_sources, authorized_on_destination) =
        tokio::task::spawn_blocking(move || {
            store_check
                .read_snapshot(move |conn, _ctx| {
                    Ok(verify_declassification_authorization_conn(
                        conn,
                        cid,
                        cmd_proj,
                        allowed.as_ref(),
                        &sources_check,
                        &dest_check,
                        digest_check,
                    ))
                })
                .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?
        })
        .await
        .map_err(|_| {
            internal_ipc_error(
                "Vérification autorisation RecordDeclassificationDecision interrompue",
                Some(cid),
            )
        })??;

    Ok((
        sources,
        before_policy,
        after_policy,
        TimestampMs::new(valid_until_raw),
        authorized_on_sources,
        authorized_on_destination,
    ))
}

async fn handle_record_declassification_decision(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let _wire_guard = acquire_wire_command_lock(&session.actor_id, cid).await;
    let payload: RecordDeclassificationDecisionPayload =
        decode_command_payload(cmd, "Payload RecordDeclassificationDecision invalide")?;
    let wire_digest =
        match preflight_wire_command_blocking(&state.store, &session.actor_id, cmd, true).await? {
            WireCommandPreflight::Replay(replay) => return Ok(replay),
            WireCommandPreflight::Proceed(d) | WireCommandPreflight::ProceedExistingReceipt(d) => d,
        };
    let (
        sources,
        before_policy,
        after_policy,
        valid_until_ms,
        authorized_on_sources,
        authorized_on_destination,
    ) = authorize_declassification_payload(state, session, cmd, &payload).await?;

    super::ensure_principal_registered(&state.store, session).await?;
    let req = RecordDeclassificationDecisionRequest {
        actor_id: session.actor_id.clone(),
        command_id: cmd.command_id,
        request_id: cmd.request_id,
        authority_generation: cmd.authority_generation,
        project_id: cmd.project_id,
        subject_kind: String::from("content_digest"),
        subject_id: cmd.aggregate_id.to_string(),
        reviewed_revision: cmd.expected_revision,
        sources,
        before_policy,
        after_policy,
        transformation: payload.transformation,
        destination: payload.destination,
        content_digest: payload.content_digest,
        scope: payload.scope,
        valid_until_ms,
        verdict: DeclassificationVerdict::Approved,
        decided_by_principal_id: session.actor_ref.clone(),
        authorized_on_sources,
        authorized_on_destination,
        reason: payload.justification,
    };

    let store = Arc::clone(&state.store);
    let result = tokio::task::spawn_blocking(move || store.record_declassification_decision(req))
        .await
        .map_err(|_| {
            internal_ipc_error(
                "Exécution RecordDeclassificationDecision interrompue",
                Some(cid),
            )
        })?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

    record_wire_sidecar_blocking(&state.store, &session.actor_id, cmd, wire_digest).await;

    if !result.replayed {
        publish_committed_events_ordered(
            state,
            result.receipt.event_cursor.stream_id,
            result.receipt.event_cursor.sequence.as_u64(),
            1,
            &[],
        )
        .await;
    }
    Ok(result.receipt)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::collections::HashSet;
    use std::path::Path;
    use std::sync::{Arc, Mutex, RwLock};
    use std::time::Duration;

    use serde_json::{Map, Value, json};
    use tokio::sync::{Mutex as AsyncMutex, Semaphore, mpsc, watch};
    use unleash_domain::{
        ActorId, AuthorityGeneration, BackupId, CommandId, DaemonMode, RequestId, Revision,
    };
    use unleash_protocol::{
        ClientKind, CommandEnvelope, ProtocolVersion, ReasonCode, ReceiptState,
    };
    use unleash_store::{BackupRetentionTier, PrepareBackupRequest, StoreConfig, UnleashStore};
    use unleash_testkit::local_test_dir;

    use super::{handle_restore_backup_with_timeout, looks_like_raw_secret};
    use crate::auth::{AuthenticatedSession, Capability};
    use crate::ipc::{DaemonRuntimeState, SocketAccess, validate_command_mode};

    fn test_admin_session() -> AuthenticatedSession {
        let mut capabilities = HashSet::new();
        capabilities.insert(Capability::Administer);
        capabilities.insert(Capability::ManageProjects);
        capabilities.insert(Capability::ManageMissions);
        capabilities.insert(Capability::QueryState);
        capabilities.insert(Capability::StopDaemon);
        AuthenticatedSession {
            peer_creds: unleash_platform::PeerCredentials {
                uid: 1000,
                gid: 1000,
                pid: Some(42),
            },
            client_kind: ClientKind::Cli,
            actor_ref: String::from("user:restore-unit"),
            actor_id: ActorId::new("user:restore-unit").unwrap(),
            capabilities,
            allowed_projects: None,
        }
    }

    fn build_restore_unit_runtime(
        data_root: &Path,
        rdv_root: &Path,
    ) -> (
        Arc<DaemonRuntimeState>,
        BackupId,
        AuthorityGeneration,
        AuthenticatedSession,
    ) {
        let store = Arc::new(UnleashStore::open(StoreConfig::new(data_root)).unwrap());
        let sess = test_admin_session();
        store
            .register_principal(&sess.actor_ref, "user", sess.actor_id.as_str())
            .unwrap();
        let daemon = store.daemon_state().unwrap();
        let bkp_dir = store.config().backups_dir.clone();
        let bkp = store
            .prepare_backup(PrepareBackupRequest {
                destination_dir: bkp_dir.join("unit-bkp"),
                retention_tier: BackupRetentionTier::Manual,
                coverage: String::from("db_and_objects"),
            })
            .unwrap();

        let config = crate::DaemonConfig::default();
        let (drain_started_tx, _) = watch::channel(false);
        let (stop_tx, _) = mpsc::channel(1);
        let subscriptions = crate::subscriptions::SubscriptionHub::new(32);
        let state = Arc::new(DaemonRuntimeState {
            rendezvous_dir: rdv_root.to_path_buf(),
            terminal_children: Mutex::new(Vec::new()),
            terminal_host_launcher: config.terminal_host_launcher,
            broker_activity: crate::broker_activity::BrokerActivity::new(),
            invocation_workers: crate::managed_workers::ManagedWorkers::default(),
            provider_service_hosts:
                crate::provider_service_evaluation::ManagedProviderServiceHosts::new(
                    rdv_root.to_path_buf(),
                ),
            provider_transport:
                crate::provider_probe_generation_service::RemoteProbeEnvironment::default(),
            store,
            worktree_inventories: crate::worktree_inventory::RetainedWorktreeInventories::default(),
            authority_generation: daemon.authority_generation,
            daemon_epoch: daemon.daemon_epoch,
            daemon_instance_id: daemon.daemon_instance_id,
            stream_id: daemon.stream_id,
            mode: Arc::new(RwLock::new(daemon.mode)),
            browser_search_paths: unleash_browser::LocalInventorySearchPaths::default(),
            access: SocketAccess::new(config.auth_verifier, 4),
            post_commit_hook: None,
            subscriptions,
            last_published_seq: Arc::new(AsyncMutex::new(None)),
            subscriber_write_timeout: config.subscriber_write_timeout,
            in_flight_mutations: Arc::new(Semaphore::new(4)),
            drain_started_tx,
            stop_tx,
            supported_execution_versions: crate::config::ExecutionVersionsAvailability::default(),
            restore_activation_supported: true,
        });
        (state, bkp.backup_id, daemon.authority_generation, sess)
    }

    fn make_restore_cmd(
        auth: AuthorityGeneration,
        backup_id: BackupId,
        seq: u128,
    ) -> CommandEnvelope {
        CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(seq),
            command_id: CommandId::from_u128(seq),
            authority_generation: auth,
            actor_ref: None,
            project_id: None,
            aggregate_id: backup_id.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: String::from("RestoreBackup"),
            payload: match json!({
                "backup_id": backup_id,
                "confirm_exclusive_recovery": true,
                "reason": "unit test restore barrier"
            }) {
                Value::Object(map) => map,
                _ => Map::new(),
            },
        }
    }

    #[test]
    fn fun001_restore_backup_drains_broker_activity_before_snapshot_and_blocks_new_mutations() {
        let dir = local_test_dir("fun001-unit-broker-drain").unwrap();
        let data = dir.path().join("data");
        let rdv = dir.path().join("rdv");
        std::fs::create_dir_all(&rdv).unwrap();

        let (state, bkp_id, auth, sess) = build_restore_unit_runtime(&data, &rdv);
        let cmd = make_restore_cmd(auth, bkp_id, 0x9001);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        runtime.block_on(async {
            let broker_guard = state.broker_activity.admit().unwrap();
            let st_clone = Arc::clone(&state);
            let sess_clone = sess.clone();
            let cmd_clone = cmd.clone();
            let task = tokio::spawn(async move {
                handle_restore_backup_with_timeout(
                    &st_clone,
                    &sess_clone,
                    &cmd_clone,
                    Duration::from_secs(10),
                )
                .await
            });

            // Wait until Step 1 engages the barrier and closes broker admission.
            tokio::time::timeout(Duration::from_secs(8), async {
                while !state.access.is_restore_barrier_active()
                    || state.broker_activity.admit().is_some()
                {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("barrier must engage and close broker admission while guard is held");

            // Concurrent IPC commands must fail with RecoveryInProgress while draining under barrier.
            let competing = make_restore_cmd(auth, bkp_id, 0x9002);
            let mode_err = validate_command_mode(
                state.access.is_restore_barrier_active(),
                state.current_mode(),
                &competing,
            )
            .unwrap_err();
            assert_eq!(mode_err.reason_code, Some(ReasonCode::RecoveryInProgress));

            // No snapshot or target DB may exist before broker finishes!
            assert!(
                !data
                    .join("restored")
                    .join(cmd.command_id.to_string())
                    .exists(),
                "target dir must not exist prior to broker drain completion"
            );
            assert!(
                !data
                    .join("restored")
                    .join(format!(".pre-source-delta-{}", cmd.command_id))
                    .exists(),
                "early source snapshot must not exist prior to broker drain completion"
            );

            // In-flight broker commits a post-backup durable record BEFORE releasing guard.
            let store_ref = Arc::clone(&state.store);
            tokio::task::spawn_blocking(move || {
                store_ref
                    .register_principal("user:post-drain-broker", "user", "user:post-drain-broker")
                    .unwrap();
            })
            .await
            .unwrap();
            drop(broker_guard);

            let receipt = task.await.unwrap().unwrap();
            assert_eq!(receipt.state, ReceiptState::Accepted);
            assert_eq!(state.current_mode(), DaemonMode::ReadOnlyRecovery);
            assert!(!state.access.is_restore_barrier_active());
        });

        // Verify restored target captured pre-restore delta containing the post-drain principal!
        let target_root = data.join("restored").join(cmd.command_id.to_string());
        let pre_restore_db = std::fs::read_dir(&target_root)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|s| s.starts_with("pre-restore-") && s.ends_with(".sqlite"))
            })
            .expect("pre-restore sqlite artifact missing");
        let ro = rusqlite::Connection::open_with_flags(
            pre_restore_db,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let cnt: i64 = ro
            .query_row(
                "SELECT COUNT(*) FROM principals WHERE actor_id = 'user:post-drain-broker'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            cnt, 1,
            "snapshot must reflect broker outcome committed before drain release"
        );
        drop(ro);
        drop(runtime);
        drop(state);
    }

    #[test]
    fn fun001_restore_backup_blocks_when_broker_activity_exceeds_drain_timeout_without_snapshot() {
        let dir = local_test_dir("fun001-unit-broker-timeout").unwrap();
        let data = dir.path().join("data");
        let rdv = dir.path().join("rdv");
        std::fs::create_dir_all(&rdv).unwrap();

        let (state, bkp_id, auth, sess) = build_restore_unit_runtime(&data, &rdv);
        let cmd = make_restore_cmd(auth, bkp_id, 0x9101);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        runtime.block_on(async {
            let held_broker = state.broker_activity.admit().unwrap();
            let err =
                handle_restore_backup_with_timeout(&state, &sess, &cmd, Duration::from_millis(80))
                    .await
                    .unwrap_err();
            assert_eq!(err.reason_code, Some(ReasonCode::RestorationBlocked));
            assert!(!state.access.is_restore_barrier_active());
            assert_eq!(state.current_mode(), DaemonMode::ReadOnlyRecovery);
            drop(held_broker);
        });

        assert!(
            !data
                .join("restored")
                .join(cmd.command_id.to_string())
                .join("unleash-authority.db")
                .exists(),
            "no target DB allowed on timeout RestorationBlocked"
        );
        assert!(
            !data
                .join("restored")
                .join(format!(".pre-source-delta-{}", cmd.command_id))
                .exists(),
            "no early snapshot allowed on timeout RestorationBlocked"
        );
        let (rr_state, db_mode): (String, String) = state
            .store
            .read_snapshot(|conn, _| {
                Ok((
                    conn.query_row(
                        "SELECT state FROM restore_requests ORDER BY rowid DESC LIMIT 1",
                        [],
                        |r| r.get(0),
                    )?,
                    conn.query_row(
                        "SELECT mode FROM daemon_state WHERE singleton = 1",
                        [],
                        |r| r.get(0),
                    )?,
                ))
            })
            .unwrap();
        assert_eq!(rr_state, "blocked");
        assert_eq!(db_mode, "read_only_recovery");
        let super::ReceiptInspectionOutcome::Full(ins) = state
            .store
            .inspect_command_receipt(&sess.actor_id, cmd.command_id)
            .unwrap()
        else {
            panic!("expected full blocked receipt");
        };
        assert_eq!(ins.receipt.state, ReceiptState::Blocked);
        assert!(
            super::read_restore_barrier_manifest(&state.store.config().maintenance_dir)
                .unwrap()
                .is_none()
        );
        drop(runtime);
        drop(state);
    }

    fn inspect_receipt_state(
        store: &UnleashStore,
        actor: &ActorId,
        cmd_id: CommandId,
    ) -> ReceiptState {
        let super::ReceiptInspectionOutcome::Full(ins) =
            store.inspect_command_receipt(actor, cmd_id).unwrap()
        else {
            panic!("expected full command receipt for {cmd_id}");
        };
        ins.receipt.state
    }

    #[test]
    fn fun001_restore_drains_pre_barrier_non_restore_mutation_before_snapshot_and_allows_ro_retry()
    {
        let dir = local_test_dir("fun001-unit-non-restore-drain").unwrap();
        let data = dir.path().join("data");
        let rdv = dir.path().join("rdv");
        std::fs::create_dir_all(&rdv).unwrap();

        let (state, bkp_id, auth, sess) = build_restore_unit_runtime(&data, &rdv);
        let cmd1 = make_restore_cmd(auth, bkp_id, 0x9201);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        // 1. Timeout on pre-barrier non-restore mutation -> RestorationBlocked + ReceiptState::Blocked
        runtime.block_on(async {
            let held_mut = state.access.begin_non_restore_mutation().unwrap();
            let err =
                handle_restore_backup_with_timeout(&state, &sess, &cmd1, Duration::from_millis(80))
                    .await
                    .unwrap_err();
            assert_eq!(err.reason_code, Some(ReasonCode::RestorationBlocked));
            assert_eq!(state.current_mode(), DaemonMode::ReadOnlyRecovery);
            drop(held_mut);
        });
        assert_eq!(
            inspect_receipt_state(&state.store, &sess.actor_id, cmd1.command_id),
            ReceiptState::Blocked
        );

        // 2. Retry from ReadOnlyRecovery while a pre-barrier mutation completes cleanly before snapshot
        let cmd2 = make_restore_cmd(auth, bkp_id, 0x9202);
        runtime.block_on(async {
            let mut_guard = state.access.begin_non_restore_mutation().unwrap();
            let st_c = Arc::clone(&state);
            let sess_c = sess.clone();
            let cmd_c = cmd2.clone();
            let task = tokio::spawn(async move {
                handle_restore_backup_with_timeout(&st_c, &sess_c, &cmd_c, Duration::from_secs(10))
                    .await
            });
            tokio::time::timeout(Duration::from_secs(15), async {
                while !state.access.is_restore_barrier_active() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("barrier must engage while non-restore guard is held");
            assert!(
                !data
                    .join("restored")
                    .join(format!(".pre-source-delta-{}", cmd2.command_id))
                    .exists(),
                "no early snapshot before pre-barrier non-restore mutation drains"
            );
            let store_c = Arc::clone(&state.store);
            tokio::task::spawn_blocking(move || {
                store_c
                    .register_principal("user:pre-barrier-mut", "user", "user:pre-barrier-mut")
                    .unwrap();
            })
            .await
            .unwrap();
            drop(mut_guard);
            let rcpt2 = task.await.unwrap().unwrap();
            assert_eq!(rcpt2.state, ReceiptState::Accepted);
        });

        // 3. Subsequent restore after handed_over in ReadOnlyRecovery is rejected
        let cmd3 = make_restore_cmd(auth, bkp_id, 0x9203);
        let third_err = runtime
            .block_on(handle_restore_backup_with_timeout(
                &state,
                &sess,
                &cmd3,
                Duration::from_secs(1),
            ))
            .unwrap_err();
        assert_eq!(third_err.reason_code, Some(ReasonCode::RecoveryInProgress));

        drop(runtime);
        drop(state);
    }

    #[test]
    fn opus_002_restore_backup_refused_before_barrier_when_persist_sync_publishes_root() {
        let dir = local_test_dir("opus-002-persist-sync-restore").unwrap();
        let data = dir.path().join("data");
        let rdv = dir.path().join("rdv");
        std::fs::create_dir_all(&rdv).unwrap();

        let (mut state, bkp_id, auth, sess) = build_restore_unit_runtime(&data, &rdv);
        // `unleashd --persist-sync-dir` : la racine active est republiée puis réhydratée à chaque pod.
        Arc::get_mut(&mut state)
            .expect("runtime de test non partagé")
            .restore_activation_supported = false;
        let cmd = make_restore_cmd(auth, bkp_id, 0x9401);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let err = runtime
            .block_on(handle_restore_backup_with_timeout(
                &state,
                &sess,
                &cmd,
                Duration::from_secs(10),
            ))
            .expect_err("RestoreBackup doit être refusé quand persist-sync republie la racine");
        assert_eq!(err.reason_code, Some(ReasonCode::CapabilityUnavailable));
        assert_eq!(state.current_mode(), DaemonMode::Ready);
        assert!(!state.access.is_restore_barrier_active());
        assert!(!data.join("restored").exists(), "aucune cible restaurée");
        let (db_mode, restore_rows): (String, i64) = state
            .store
            .read_snapshot(|conn, _| {
                Ok((
                    conn.query_row(
                        "SELECT mode FROM daemon_state WHERE singleton = 1",
                        [],
                        |r| r.get(0),
                    )?,
                    conn.query_row("SELECT COUNT(*) FROM restore_requests", [], |r| r.get(0))?,
                ))
            })
            .unwrap();
        assert_eq!(
            db_mode, "ready",
            "la base publiée sur le PVC ne doit pas être figée"
        );
        assert_eq!(restore_rows, 0);
        drop(runtime);
        drop(state);
    }

    #[test]
    fn fun001_restore_step3_failure_syncs_sqlite_mode_clears_barrier_and_allows_retry() {
        let dir = local_test_dir("fun001-unit-step3-failure").unwrap();
        let data = dir.path().join("data");
        let rdv = dir.path().join("rdv");
        std::fs::create_dir_all(&rdv).unwrap();

        let (state, bkp_id, auth, sess) = build_restore_unit_runtime(&data, &rdv);
        let cmd1 = make_restore_cmd(auth, bkp_id, 0x9301);
        let manifest_path = state
            .store
            .config()
            .backups_dir
            .join("unit-bkp")
            .join("manifest.json");
        let hidden_manifest = manifest_path.with_extension("json.hidden");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        runtime.block_on(async {
            let mut_guard = state.access.begin_non_restore_mutation().unwrap();
            let st_c = Arc::clone(&state);
            let sess_c = sess.clone();
            let cmd_c = cmd1.clone();
            let task = tokio::spawn(async move {
                handle_restore_backup_with_timeout(&st_c, &sess_c, &cmd_c, Duration::from_secs(10))
                    .await
            });
            tokio::time::timeout(Duration::from_secs(15), async {
                while !state.access.is_restore_barrier_active() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            // Step 0 already validated backup_dir; force Step 3 RestoreBackup failure after drain.
            std::fs::rename(&manifest_path, &hidden_manifest).unwrap();
            drop(mut_guard);
            let err = task.await.unwrap().unwrap_err();
            assert_eq!(err.reason_code, Some(ReasonCode::RestoreIncomplete));
        });

        assert_eq!(state.current_mode(), DaemonMode::ReadOnlyRecovery);
        assert!(!state.access.is_restore_barrier_active());
        assert!(
            super::read_restore_barrier_manifest(&state.store.config().maintenance_dir)
                .unwrap()
                .is_none()
        );
        let db_mode: String = state
            .store
            .read_snapshot(|conn, _| {
                Ok(conn.query_row(
                    "SELECT mode FROM daemon_state WHERE singleton = 1",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(db_mode, "read_only_recovery");
        assert_eq!(
            inspect_receipt_state(&state.store, &sess.actor_id, cmd1.command_id),
            ReceiptState::Blocked
        );

        // Restore manifest and retry from ReadOnlyRecovery -> must succeed cleanly!
        std::fs::rename(&hidden_manifest, &manifest_path).unwrap();
        let cmd2 = make_restore_cmd(auth, bkp_id, 0x9302);
        let rcpt2 = runtime
            .block_on(handle_restore_backup_with_timeout(
                &state,
                &sess,
                &cmd2,
                Duration::from_secs(3),
            ))
            .unwrap();
        assert_eq!(rcpt2.state, ReceiptState::Accepted);

        drop(runtime);
        drop(state);
    }

    fn assert_reopened_read_only_quarantine(
        data: &Path,
        sess: &AuthenticatedSession,
        cmd_id: unleash_domain::CommandId,
    ) {
        use unleash_store::{AggregateKind, CommandMutation, CommitCommandRequest, StoreError};

        let reopened = UnleashStore::open(StoreConfig::new(data)).unwrap();
        let (_, prev_mode, started_ev) = reopened
            .enter_daemon_recovery(
                "w1-r-boot",
                unleash_domain::DaemonInstanceId::from_u128(0xD099),
            )
            .unwrap();
        assert_eq!(prev_mode, DaemonMode::Draining);
        let (reopened_state, _recovery_events) = reopened
            .finish_daemon_recovery(prev_mode, started_ev.event_id, Vec::new())
            .unwrap();
        assert_eq!(reopened_state.mode, DaemonMode::ReadOnlyRecovery);
        assert_eq!(
            inspect_receipt_state(&reopened, &sess.actor_id, cmd_id),
            ReceiptState::Blocked
        );
        let admit_err = reopened
            .commit_command(CommitCommandRequest {
                actor_id: sess.actor_id.clone(),
                envelope: CommandEnvelope {
                    protocol_version: unleash_protocol::ProtocolVersion,
                    request_id: unleash_domain::RequestId::from_u128(0x9499),
                    command_id: unleash_domain::CommandId::from_u128(0x9499),
                    authority_generation: reopened_state.authority_generation,
                    actor_ref: Some(sess.actor_ref.clone()),
                    project_id: None,
                    aggregate_id: reopened_state.authority_generation.as_uuid(),
                    expected_revision: reopened_state.revision,
                    command_type: String::from("NoopCommand"),
                    payload: serde_json::Map::new(),
                },
                target_aggregate: AggregateKind::Daemon,
                operation_id: None,
                receipt_state: ReceiptState::Completed,
                result_ref: None,
                retention_days_override: None,
                fence_assertion: None,
                mutation: CommandMutation::NoopDaemonBump,
                events: Vec::new(),
                capacity_reservations: Vec::new(),
                budget_reservations: Vec::new(),
            })
            .unwrap_err();
        assert!(
            matches!(admit_err, StoreError::RecoveryInProgress(_)),
            "W1-R : aucune admission normale ne doit être permise en ReadOnlyRecovery, obtenu {admit_err:?}"
        );
    }

    #[test]
    fn w1_r_double_storage_error_and_unreadable_source_preserve_barrier_and_reopen_quarantined() {
        use super::{
            RestoreBlockingArgs, build_barrier_manifest,
            finalize_blocked_or_failed_source_blocking, read_restore_barrier_manifest,
            read_source_mode_and_clear_barrier, write_restore_barrier_manifest,
        };
        use unleash_protocol::compute_command_digest_v2;
        use unleash_store::WriteCriticality;

        let dir = local_test_dir("w1-r-preserve-barrier").unwrap();
        let data = dir.path().join("data");
        let rdv = dir.path().join("rdv");
        std::fs::create_dir_all(&rdv).unwrap();

        let (state, bkp_id, auth, sess) = build_restore_unit_runtime(&data, &rdv);
        let cmd = make_restore_cmd(auth, bkp_id, 0x9401);
        let digest = compute_command_digest_v2(&cmd).unwrap();
        let base_cfg = state.store.config().clone();
        let barrier_manifest = build_barrier_manifest(
            sess.actor_id.as_str().to_owned(),
            cmd.command_id,
            digest,
            bkp_id,
            auth,
            base_cfg.id_generator.as_ref(),
            base_cfg.clock.now_ms(),
        );
        write_restore_barrier_manifest(&base_cfg.maintenance_dir, &barrier_manifest).unwrap();
        assert!(
            read_restore_barrier_manifest(&base_cfg.maintenance_dir)
                .unwrap()
                .is_some()
        );

        let blocking_args = RestoreBlockingArgs {
            store: Arc::clone(&state.store),
            state: Arc::clone(&state),
            backup_id: bkp_id,
            cmd: cmd.clone(),
            command_digest: digest,
            actor_id: sess.actor_id.clone(),
            actor_ref: sess.actor_ref.clone(),
            manifest_path: None,
            expected_digest: None,
        };
        let (_cursor, mode) = finalize_blocked_or_failed_source_blocking(
            &blocking_args,
            &base_cfg,
            None,
            true,
            "source illisible",
        );
        assert_eq!(mode, DaemonMode::ReadOnlyRecovery);
        assert!(
            read_restore_barrier_manifest(&base_cfg.maintenance_dir)
                .unwrap()
                .is_some()
        );

        state
            .store
            .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
                tx.execute(
                    "UPDATE daemon_state SET mode = 'draining', revision = revision + 1 WHERE singleton = 1",
                    [],
                )?;
                Ok(())
            })
            .unwrap();

        let broken_dir = dir.path().join("broken-read-store");
        let broken_store = UnleashStore::open(StoreConfig::new(&broken_dir)).unwrap();
        let broken_db = broken_store.config().db_path.clone();
        std::fs::remove_file(&broken_db).unwrap();
        let _ = std::fs::remove_file(format!("{}-wal", broken_db.display()));
        let _ = std::fs::remove_file(format!("{}-shm", broken_db.display()));
        let mode_after_err =
            read_source_mode_and_clear_barrier(&broken_store, &base_cfg.maintenance_dir);
        assert_eq!(mode_after_err, DaemonMode::ReadOnlyRecovery);
        assert!(
            read_restore_barrier_manifest(&base_cfg.maintenance_dir)
                .unwrap()
                .is_some()
        );

        drop(broken_store);
        drop(state);
        assert_reopened_read_only_quarantine(&data, &sess, cmd.command_id);
    }

    #[test]
    fn canonical_opaque_secret_refs_and_labels_are_accepted() {
        for valid in [
            "os-secret:ovpt-unleash/openai/default",
            "vault://kv/secret:v1",
            "vault:kv/secret:v1",
            "keychain://ovpt/api_key:prod",
            "keychain:unleash:opaque-id-001",
            "env-ref:token:1",
            "Rotation api_key: ref mise à jour",
            r#"{"purpose":"api_key","access_token":null,"empty":""}"#,
        ] {
            assert!(
                !looks_like_raw_secret(valid),
                "La référence opaque ou le libellé légitime '{valid}' doit être accepté"
            );
        }
    }

    #[test]
    fn raw_secrets_userinfo_spaced_assignments_and_json_pairs_are_rejected() {
        for raw in [
            "access_token=canary",
            "access_token = canary",
            r#"{"access_token": "canary"}"#,
            "Authorization: Bearer tok-canary",
            "Authorization: Basic dXNlcjpwYXNz",
            "sk-live-canary-999",
            "https://tok@host/path",
            "https://u:p@host/path",
            "Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig",
            "-----BEGIN PRIVATE KEY-----",
            "os-secret:sk-live-canary",
            "vault://tok@host/kv/secret",
            "env-ref:token=canary",
        ] {
            assert!(
                looks_like_raw_secret(raw),
                "Le secret brut '{raw}' doit être rejeté"
            );
        }
    }
}

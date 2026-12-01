// SPDX-License-Identifier: Apache-2.0
//! Handlers IPC pour AI-Guard, approbations/autorisations, secrets, backups,
//! reprise (`recovery`), réconciliation, déclassification et isolation.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::Deserialize;
use serde_json::{Value, json};
use unleash_domain::states::daemon::transition_daemon_mode;
use unleash_domain::{
    ActionId, AuthorityGeneration, BackupId, CommandId, DaemonMode, EvidenceId, ProjectId,
    ReceiptId, Revision, Sequence, Sha256Digest, TimestampMs,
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
    ClientKind, CommandEnvelope, CommandReceipt, ErrorCode, EventCursor, IpcError, QueryEnvelope,
    QueryResponse, ReasonCode, ReceiptState, RetryClass, canonical_sha256,
    compute_command_digest_v2,
};
use unleash_store::decisions::{DeclassificationVerdict, RecordDeclassificationDecisionRequest};
use unleash_store::security_recovery_ext::{
    BeginSecretImportRequest, ResumeRecoveredInvocationRequest, SecretImportClientKind,
};
use unleash_store::{
    ActionOutcomeDisposition, AggregateKind, ApprovalDecision, CallerAuthority, CallerRole,
    CommandMutation, ExecutorInventoryItem, ExecutorNeutralizer, ReceiptInspectionOutcome,
    ReconcileOutcome, RestoreBackupRequest, SecretReferenceInput, SnapshotProjection, StoreConfig,
    StoreError, SubjectKind, UnleashStore, ValidateBackupReport, WriteCriticality,
};
use uuid::Uuid;

use crate::auth::AuthenticatedSession;
use crate::error::store_error_to_ipc_error;
use crate::executors::{ExecutorDrainPort, RendezvousExecutorController};

use super::core_admin::{
    finalize_page, invalid_command_arg, parse_opt_project_id, parse_page_params,
    read_daemon_row_conn, read_snapshot_projection,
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

fn looks_like_raw_secret(value: &str) -> bool {
    let trimmed = value.trim();
    trimmed.starts_with("sk-")
        || trimmed.starts_with("ghp_")
        || trimmed.starts_with("gho_")
        || trimmed.starts_with("github_pat_")
        || trimmed.starts_with("xoxb-")
        || trimmed.starts_with("xoxp-")
        || trimmed.starts_with("AIza")
        || trimmed.starts_with("AKIA")
        || trimmed.contains("-----BEGIN ")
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
    let payload: BeginSecretImportPayload =
        decode_command_payload(cmd, "Payload BeginSecretImport invalide")?;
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
    let cmd_proj = cmd.project_id;
    let meta = tokio::task::spawn_blocking(move || {
        store.read_snapshot(move |conn, _ctx| {
            resolve_secret_reference_metadata_conn(
                conn,
                &ref_lookup,
                &target_kind_c,
                &target_id_c,
                cmd_proj,
            )
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture secret_references interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

    let (namespace, purpose, secret_kind, backend_kind) = meta?;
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
    run_prepared_command(state, session, prepared).await
}

fn resolve_secret_reference_metadata_conn(
    conn: &Connection,
    secret_ref_id: &str,
    target_kind: &str,
    target_id: &str,
    cmd_project: Option<ProjectId>,
) -> Result<Result<(String, String, String, String), IpcError>, StoreError> {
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
        if let Some(pid) = cmd_project {
            if ex_sk != "project" || ex_sid != pid.to_string() {
                return Ok(Err(access_denied_projection()));
            }
        } else if ex_sk == "project" && ex_sid.parse::<ProjectId>().is_ok() {
            // Opérateur global autorisé ; conserver métadonnées existantes si scope concordant,
            // ou tx_set_secret_reference mettra à jour sous contrôle d'autorité globale.
        }
        return Ok(Ok((ns, purpose, skind, backend)));
    }

    let import_meta: Option<(String, String, String)> = conn
        .query_row(
            "SELECT namespace, purpose, secret_kind
             FROM secret_import_sessions
             WHERE target_kind = ?1 AND target_id = ?2
               AND state IN ('pending', 'awaiting_input')
             ORDER BY created_at_ms DESC
             LIMIT 1",
            params![target_kind, target_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    if let Some((ns, purpose, skind)) = import_meta {
        return Ok(Ok((ns, purpose, skind, String::from("os_keychain"))));
    }

    Ok(Ok((
        target_kind.to_owned(),
        String::from("credential"),
        String::from("opaque_ref"),
        String::from("os_keychain"),
    )))
}

// ---------------------------------------------------------------------------
// 4. RevokeSecretReference (command)
// ---------------------------------------------------------------------------

async fn handle_revoke_secret_reference(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let payload: RevokeSecretReferencePayload =
        decode_command_payload(cmd, "Payload RevokeSecretReference invalide")?;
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

    let store = Arc::clone(&state.store);
    let ref_lookup = secret_ref_id.clone();
    let cmd_proj = cmd.project_id;
    let scope_row: Option<(String, String)> = tokio::task::spawn_blocking(move || {
        store.read_snapshot(move |conn, _ctx| {
            conn.query_row(
                "SELECT scope_kind, scope_id FROM secret_references WHERE secret_ref_id = ?1",
                [&ref_lookup],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(StoreError::from_rusqlite)
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture secret_references interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

    if let Some((sk, sid)) = scope_row
        && let Some(pid) = cmd_proj
        && (sk != "project" || sid != pid.to_string())
    {
        return Err(access_denied_cmd(
            cid,
            "Référence secrète hors du périmètre projet autorisé",
        ));
    }

    let remote_revocation_supported =
        matches!(payload.revocation, Some(RevocationScope::LocalAndRemote));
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
    run_prepared_command(state, session, prepared).await
}

// ---------------------------------------------------------------------------
// 5 & 6. ValidateBackup & RestoreBackup (commands globales exclusives)
// ---------------------------------------------------------------------------

struct DaemonExecutorNeutralizer {
    state: Arc<DaemonRuntimeState>,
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
        Ok(Vec::new())
    }
}

fn check_replay_or_lineage_conn(
    conn: &Connection,
    daemon: &unleash_store::DaemonStateRow,
    actor_id: &unleash_domain::ActorId,
    command_id: CommandId,
    req_authority: AuthorityGeneration,
    digest: Sha256Digest,
) -> Result<Option<(ReceiptId, CommandReceipt)>, StoreError> {
    if req_authority != daemon.authority_generation {
        return Err(StoreError::StaleAuthorityGeneration {
            expected: daemon.authority_generation,
            actual: req_authority,
            command_id: Some(command_id),
        });
    }
    let row: Option<(String, String, String, String, Option<String>)> = conn
        .query_row(
            "SELECT receipt_id, authority_generation, command_digest, response_state, response_json
             FROM command_receipts
             WHERE actor_id = ?1 AND command_id = ?2",
            params![actor_id.as_str(), command_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((receipt_id_str, stored_auth, stored_digest, response_state, response_json)) = row
    else {
        return Ok(None);
    };
    if stored_auth != daemon.authority_generation.to_string()
        || stored_digest != digest.as_prefixed_str()
    {
        return Err(StoreError::IdempotencyConflict { command_id });
    }
    if response_state == "tombstone" {
        return Err(StoreError::IdempotencyWindowExpired {
            command_id,
            receipt_id: receipt_id_str.parse()?,
        });
    }
    let json_str = response_json
        .ok_or_else(|| StoreError::InvariantViolation("reçu full sans response_json".to_owned()))?;
    let receipt: CommandReceipt = serde_json::from_str(&json_str)?;
    Ok(Some((receipt_id_str.parse()?, receipt)))
}

fn resolve_authorized_backup_dir_conn(
    conn: &Connection,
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
    if raw_manifest.trim().is_empty()
        || raw_manifest.contains('\0')
        || Path::new(raw_manifest)
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return Ok(Err(IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "manifest_path invalide ou traversée interdite",
            RetryClass::Never,
        )));
    }
    let Ok(canon_input) = std::fs::canonicalize(raw_manifest) else {
        return Err(StoreError::RestoreIncomplete(format!(
            "manifeste de sauvegarde inaccessible pour {backup_id}"
        )));
    };
    let expected_manifest = base_dir.join("manifest.json");
    let matches_base = std::fs::canonicalize(&expected_manifest).is_ok_and(|p| p == canon_input)
        || std::fs::canonicalize(&base_dir).is_ok_and(|p| p == canon_input);
    if matches_base {
        return Ok(Ok(base_dir));
    }

    if let Ok(canon_backups_root) = std::fs::canonicalize(backups_dir)
        && canon_input.starts_with(&canon_backups_root)
    {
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
    }

    Ok(Err(IpcError::from_reason(
        ReasonCode::AccessDenied,
        "manifest_path hors de l'emplacement de sauvegarde autorisé",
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
    let event_rev: i64 = tx.query_row(
        "SELECT COALESCE(MAX(aggregate_revision), 0) + 1
         FROM events
         WHERE aggregate_type = ?1 AND aggregate_id = ?2",
        params![agg_type_str, ev.aggregate_id],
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
            ev.aggregate_id,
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

fn parse_global_backup_id(
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    payload_backup_id: Option<BackupId>,
    op_name: &str,
) -> Result<(BackupId, Sha256Digest), IpcError> {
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
    let backup_id = payload_backup_id.unwrap_or_else(|| BackupId::from_uuid(cmd.aggregate_id));
    if backup_id.as_uuid().is_nil()
        || (!cmd.aggregate_id.is_nil() && backup_id.as_uuid() != cmd.aggregate_id)
    {
        return Err(invalid_command_arg(
            cid,
            &format!("{op_name} : backup_id invalide ou divergent de aggregate_id"),
        ));
    }
    let command_digest = compute_command_digest_v2(cmd)
        .map_err(|_| internal_ipc_error(&format!("Digest {op_name} impossible"), Some(cid)))?;
    Ok((backup_id, command_digest))
}

struct BackupPreflightArgs<'a> {
    actor_id: &'a unleash_domain::ActorId,
    cmd_id: CommandId,
    req_authority: AuthorityGeneration,
    command_digest: Sha256Digest,
    backup_id: BackupId,
    manifest_path: Option<&'a str>,
    backups_dir: &'a Path,
    op_name: &'a str,
    check_blocked_restore: bool,
}

fn check_backup_preflight_conn(
    conn: &Connection,
    args: &BackupPreflightArgs<'_>,
) -> Result<Result<BackupPreflight, IpcError>, StoreError> {
    let daemon = read_daemon_row_conn(conn)?;
    if let Some((receipt_id, replay)) = check_replay_or_lineage_conn(
        conn,
        &daemon,
        args.actor_id,
        args.cmd_id,
        args.req_authority,
        args.command_digest,
    )? {
        if args.check_blocked_restore {
            let blocked: Option<String> = conn
                .query_row(
                    "SELECT blocked_reason FROM restore_requests
                     WHERE command_receipt_id = ?1 AND state = 'blocked'
                     ORDER BY rowid DESC LIMIT 1",
                    [receipt_id.to_string()],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            if let Some(reason) = blocked {
                return Err(StoreError::RestorationBlocked(reason));
            }
        }
        return Ok(Ok(BackupPreflight::Replay(replay)));
    }
    if !matches!(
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
        args.backup_id,
        args.manifest_path,
        args.backups_dir,
    )? {
        Ok(dir) => Ok(Ok(BackupPreflight::ValidateDir(dir))),
        Err(ipc) => Ok(Err(ipc)),
    }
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
    cid: CommandId,
    req_id: unleash_domain::RequestId,
    req_authority: AuthorityGeneration,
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
    store.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now_ms| {
        let daemon = read_daemon_row_conn(tx)?;
        if let Some((_rid, replay)) = check_replay_or_lineage_conn(
            tx,
            &daemon,
            &args.actor_id,
            args.cid,
            args.req_authority,
            args.command_digest,
        )? {
            return Ok((replay, false));
        }
        let receipt_id = ReceiptId::from_uuid(ids.new_uuid());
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
                command_id: args.cid,
                receipt_id,
                payload: event_payload,
            },
        )?;
        let accepted_at = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(now_ms.as_i64())
            .unwrap_or(chrono::DateTime::UNIX_EPOCH);
        let receipt = CommandReceipt {
            receipt_id,
            command_id: args.cid,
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
                args.cid.to_string(),
                daemon.authority_generation.to_string(),
                receipt_id_str,
                args.req_id.to_string(),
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
    let (backup_id, command_digest) =
        parse_global_backup_id(session, cmd, payload.backup_id, "ValidateBackup")?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let actor_ref = session.actor_ref.clone();
    let req_authority = cmd.authority_generation;
    let req_id = cmd.request_id;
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
                        cmd_id: cid,
                        req_authority,
                        command_digest,
                        backup_id,
                        manifest_path: manifest_path.as_deref(),
                        backups_dir: &cfg.backups_dir,
                        op_name: "ValidateBackup",
                        check_blocked_restore: false,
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
                cid,
                req_id,
                req_authority,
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

fn record_restore_activated_tx(
    store: &UnleashStore,
    activation: unleash_store::RestoreActivationResult,
    backup_id: BackupId,
    cid: CommandId,
    actor_id: &unleash_domain::ActorId,
    actor_ref: &str,
) -> Result<CommandReceipt, StoreError> {
    let actor_owned = actor_id.clone();
    let actor_ref_owned = actor_ref.to_owned();
    let ids = Arc::clone(&store.config().id_generator);
    store.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now_ms| {
        let daemon = read_daemon_row_conn(tx)?;
        let restore_id_str = activation.restore_id.to_string();
        let payload_json = json!({
            "restore_id": restore_id_str,
            "backup_id": backup_id.to_string(),
            "source_authority_generation": activation.source_authority_generation.to_string(),
            "target_authority_generation": activation.target_authority_generation.to_string(),
            "target_stream_id": activation.target_stream_id.to_string(),
            "target_daemon_epoch": activation.target_daemon_epoch.as_u64(),
            "coverage": activation.coverage.as_str(),
            "global_freeze_active": activation.global_freeze_active,
            "frozen_scopes": activation.frozen_scopes,
        });
        let (seq, _) = append_backup_or_restore_event_conn(
            tx,
            &daemon,
            &BackupRestoreEvent {
                event_id: ids.new_uuid(),
                now_ms,
                aggregate_type: AggregateKind::RestoreRequest,
                aggregate_id: &restore_id_str,
                event_type: "RestoreActivated",
                actor_ref: &actor_ref_owned,
                actor_id: &actor_owned,
                command_id: cid,
                receipt_id: activation.command_receipt_id,
                payload: payload_json,
            },
        )?;
        let accepted_at = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(now_ms.as_i64())
            .unwrap_or(chrono::DateTime::UNIX_EPOCH);
        let receipt = CommandReceipt {
            receipt_id: activation.command_receipt_id,
            command_id: cid,
            accepted_at,
            aggregate_id: activation.restore_id.as_uuid(),
            new_revision: Revision::new(1),
            operation_id: None,
            state: ReceiptState::Accepted,
            event_cursor: EventCursor::new(daemon.stream_id, seq),
            result_ref: Some(format!(
                "restore:{}:{}",
                activation.restore_id, activation.target_authority_generation
            )),
        };
        let receipt_json = serde_json::to_string(&receipt)?;
        let seq_i64 = i64::try_from(seq.as_u64()).unwrap_or(0);
        tx.execute(
            "UPDATE command_receipts
             SET response_json = ?1, first_event_seq = ?2, last_event_seq = ?2
             WHERE actor_id = ?3 AND command_id = ?4",
            params![receipt_json, seq_i64, actor_owned.as_str(), cid.to_string()],
        )?;
        Ok(receipt)
    })
}

struct RestoreBlockingArgs {
    store: Arc<UnleashStore>,
    state: Arc<DaemonRuntimeState>,
    actor_id: unleash_domain::ActorId,
    actor_ref: String,
    cid: CommandId,
    req_authority: AuthorityGeneration,
    command_digest: Sha256Digest,
    backup_id: BackupId,
    manifest_path: Option<String>,
    expected_digest: Option<Sha256Digest>,
}

fn execute_restore_backup_blocking(
    args: RestoreBlockingArgs,
) -> Result<(CommandReceipt, bool, bool), IpcError> {
    let base_cfg = args.store.config().clone();
    let pre_res = args
        .store
        .read_snapshot(|conn, _ctx| {
            check_backup_preflight_conn(
                conn,
                &BackupPreflightArgs {
                    actor_id: &args.actor_id,
                    cmd_id: args.cid,
                    req_authority: args.req_authority,
                    command_digest: args.command_digest,
                    backup_id: args.backup_id,
                    manifest_path: args.manifest_path.as_deref(),
                    backups_dir: &base_cfg.backups_dir,
                    op_name: "RestoreBackup",
                    check_blocked_restore: true,
                },
            )
        })
        .map_err(|e| store_error_to_ipc_error(&e, Some(args.cid)))?;

    let backup_dir = match pre_res? {
        BackupPreflight::Replay(replay) => return Ok((replay, false, false)),
        BackupPreflight::ValidateDir(dir) => dir,
    };
    let _ = validate_backup_dir_and_digest(
        args.cid,
        args.backup_id,
        &backup_dir,
        &base_cfg,
        args.expected_digest,
        false,
    )?;
    let target_data_root = base_cfg
        .data_root
        .join("restored")
        .join(args.cid.to_string());
    let target_config = StoreConfig::new(&target_data_root);
    let neutralizer = Arc::new(DaemonExecutorNeutralizer { state: args.state });
    let activation = UnleashStore::restore_backup(
        RestoreBackupRequest {
            backup_dir,
            target_data_root,
            command_id: args.cid,
            actor_id: args.actor_id.as_str().to_owned(),
            command_digest: args.command_digest,
            source_authority_generation: args.req_authority,
            source_db_unreadable: false,
            source_db_path: Some(base_cfg.db_path.clone()),
            source_artifacts_dir: Some(base_cfg.artifacts_dir.clone()),
            neutralizer,
        },
        target_config,
    )
    .map_err(|e| store_error_to_ipc_error(&e, Some(args.cid)))?;

    let receipt = record_restore_activated_tx(
        &args.store,
        activation,
        args.backup_id,
        args.cid,
        &args.actor_id,
        &args.actor_ref,
    )
    .map_err(|e| store_error_to_ipc_error(&e, Some(args.cid)))?;
    Ok((receipt, true, true))
}

async fn handle_restore_backup(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let payload: RestoreBackupPayload =
        decode_command_payload(cmd, "Payload RestoreBackup invalide")?;
    let (backup_id, command_digest) =
        parse_global_backup_id(session, cmd, payload.backup_id, "RestoreBackup")?;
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

    let args = RestoreBlockingArgs {
        store: Arc::clone(&state.store),
        state: Arc::clone(state),
        actor_id: session.actor_id.clone(),
        actor_ref: session.actor_ref.clone(),
        cid,
        req_authority: cmd.authority_generation,
        command_digest,
        backup_id,
        manifest_path: payload.manifest_path,
        expected_digest: payload.expected_manifest_digest,
    };
    let (receipt, newly_committed, enter_read_only_recovery) =
        tokio::task::spawn_blocking(move || execute_restore_backup_blocking(args))
            .await
            .map_err(|_| internal_ipc_error("Exécution RestoreBackup interrompue", Some(cid)))??;

    if enter_read_only_recovery {
        let cur = state.current_mode();
        if cur != DaemonMode::ReadOnlyRecovery {
            let _ = transition_daemon_mode(cur, DaemonMode::ReadOnlyRecovery);
            state.set_mode(DaemonMode::ReadOnlyRecovery);
        }
    }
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

// ---------------------------------------------------------------------------
// 7, 8 & 9. ResolveActionApproval, ReconcileAction & ResolveActionOutcome
// ---------------------------------------------------------------------------

fn check_action_project_scope_conn(
    conn: &Connection,
    action_id: ActionId,
    cmd_project: Option<ProjectId>,
) -> Result<Result<(), IpcError>, StoreError> {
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
        return Ok(Ok(()));
    };
    let entity_proj = parse_opt_project_id(proj_opt.as_deref())?;
    if let Some(pid) = cmd_project
        && entity_proj != Some(pid)
    {
        return Ok(Err(IpcError::from_reason(
            ReasonCode::AccessDenied,
            "Action hors du périmètre projet autorisé",
        )));
    }
    Ok(Ok(()))
}

fn check_command_already_recorded_conn(
    conn: &Connection,
    actor_id: &unleash_domain::ActorId,
    command_id: CommandId,
) -> Result<bool, StoreError> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM command_receipts WHERE actor_id = ?1 AND command_id = ?2)",
        params![actor_id.as_str(), command_id.to_string()],
        |r| r.get(0),
    )
    .map_err(StoreError::from_rusqlite)
}

async fn handle_resolve_action_approval(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let payload: ResolveActionApprovalPayload =
        decode_command_payload(cmd, "Payload ResolveActionApproval invalide")?;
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
    let actor = session.actor_id.clone();
    let aid = payload.action_id;
    let cmd_proj = cmd.project_id;
    let scope_res = tokio::task::spawn_blocking(move || {
        store.read_snapshot(move |conn, _ctx| {
            if check_command_already_recorded_conn(conn, &actor, cid)? {
                return Ok(Ok(()));
            }
            check_action_project_scope_conn(conn, aid, cmd_proj)
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture action interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
    scope_res.map_err(|e| e.with_command_id(cid))?;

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
    run_prepared_command(state, session, prepared).await
}

fn verify_evidence_digest_conn(
    conn: &Connection,
    evidence_id: EvidenceId,
) -> Result<Sha256Digest, StoreError> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT object_hash, availability FROM evidence WHERE evidence_id = ?1",
            [evidence_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((object_hash, availability)) = row else {
        return Err(StoreError::EvidenceUnavailable(format!(
            "preuve {evidence_id} introuvable"
        )));
    };
    if availability != "available" {
        return Err(StoreError::EvidenceUnavailable(format!(
            "preuve {evidence_id} non disponible ({availability})"
        )));
    }
    Ok(object_hash.parse()?)
}

fn resolve_reconcile_evidence_conn(
    conn: &Connection,
    obs_ev: Option<EvidenceId>,
    ev_ref_str: Option<&str>,
) -> Result<Option<Sha256Digest>, StoreError> {
    let mut resolved_digest: Option<Sha256Digest> = None;
    if let Some(ev_id) = obs_ev {
        resolved_digest = Some(verify_evidence_digest_conn(conn, ev_id)?);
    }
    if let Some(er) = ev_ref_str {
        let parsed_digest = if let Ok(d) = er.parse::<Sha256Digest>() {
            Some(d)
        } else if let Ok(ev_id) = er.parse::<EvidenceId>() {
            Some(verify_evidence_digest_conn(conn, ev_id)?)
        } else {
            None
        };
        if let Some(d) = parsed_digest {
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

    let store = Arc::clone(&state.store);
    let actor = session.actor_id.clone();
    let aid = payload.action_id;
    let cmd_proj = cmd.project_id;
    let obs_ev = payload.observation_evidence_id;
    let ev_ref_str = payload.evidence_ref.clone();

    let precheck = tokio::task::spawn_blocking(move || {
        store.read_snapshot(move |conn, _ctx| {
            if check_command_already_recorded_conn(conn, &actor, cid)? {
                return Ok(Ok(None));
            }
            if let Err(ipc) = check_action_project_scope_conn(conn, aid, cmd_proj)? {
                return Ok(Err(ipc));
            }
            Ok(Ok(resolve_reconcile_evidence_conn(
                conn,
                obs_ev,
                ev_ref_str.as_deref(),
            )?))
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Précontrôle ReconcileAction interrompu", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

    let evidence_digest = precheck.map_err(|e| e.with_command_id(cid))?;
    let outcome = map_reconcile_outcome(payload.outcome);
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

fn precheck_resolve_outcome_conn(
    conn: &Connection,
    actor: &unleash_domain::ActorId,
    cid: CommandId,
    aid: ActionId,
    cmd_proj: Option<ProjectId>,
    evidence_ids: &[EvidenceId],
    ev_ref: Option<&str>,
) -> Result<Result<(), IpcError>, StoreError> {
    if check_command_already_recorded_conn(conn, actor, cid)? {
        return Ok(Ok(()));
    }
    if let Err(ipc) = check_action_project_scope_conn(conn, aid, cmd_proj)? {
        return Ok(Err(ipc));
    }
    for ev_id in evidence_ids {
        let _ = verify_evidence_digest_conn(conn, *ev_id)?;
    }
    if let Some(er) = ev_ref
        && let Ok(ev_id) = er.parse::<EvidenceId>()
    {
        let _ = verify_evidence_digest_conn(conn, ev_id)?;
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
    if disposition == ActionOutcomeDisposition::ExternalEffectConfirmedByEvidence
        && payload.evidence_ids.is_empty()
        && payload
            .evidence_ref
            .as_deref()
            .is_none_or(|s| s.trim().is_empty())
    {
        return Err(store_error_to_ipc_error(
            &StoreError::EvidenceUnavailable(
                "external_effect_confirmed_by_evidence exige au moins une preuve disponible"
                    .to_owned(),
            ),
            Some(cid),
        ));
    }

    let store = Arc::clone(&state.store);
    let actor = session.actor_id.clone();
    let aid = payload.action_id;
    let cmd_proj = cmd.project_id;
    let evidence_ids = payload.evidence_ids.clone();
    let ev_ref = payload.evidence_ref.clone();
    let scope_res = tokio::task::spawn_blocking(move || {
        store.read_snapshot(move |conn, _ctx| {
            precheck_resolve_outcome_conn(
                conn,
                &actor,
                cid,
                aid,
                cmd_proj,
                &evidence_ids,
                ev_ref.as_deref(),
            )
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Précontrôle ResolveActionOutcome interrompu", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
    scope_res.map_err(|e| e.with_command_id(cid))?;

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

fn precheck_resume_invocation_conn(
    conn: &Connection,
    actor: &unleash_domain::ActorId,
    cid: CommandId,
    inv_id: unleash_domain::InvocationId,
    cmd_proj: Option<ProjectId>,
    ctx_man: Option<unleash_domain::ManifestId>,
    neut_ev: Option<EvidenceId>,
) -> Result<Result<(), IpcError>, StoreError> {
    if check_command_already_recorded_conn(conn, actor, cid)? {
        return Ok(Ok(()));
    }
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
    if let Some((proj_opt, stored_man_id)) = inv_row {
        let entity_proj = parse_opt_project_id(proj_opt.as_deref())?;
        if let Some(pid) = cmd_proj
            && entity_proj != Some(pid)
        {
            return Ok(Err(IpcError::from_reason(
                ReasonCode::AccessDenied,
                "Invocation hors du périmètre projet autorisé",
            )));
        }
        if let Some(expected_man) = ctx_man {
            if expected_man.to_string() != stored_man_id {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::ContractRejected),
                    message: "context_manifest_id divergent de l'invocation".to_owned(),
                });
            }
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
        }
    }
    if let Some(ev_id) = neut_ev {
        let _ = verify_evidence_digest_conn(conn, ev_id)?;
    }
    Ok(Ok(()))
}

async fn handle_resume_recovered_invocation(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let payload: ResumeRecoveredInvocationPayload =
        decode_command_payload(cmd, "Payload ResumeRecoveredInvocation invalide")?;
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

    let store_check = Arc::clone(&state.store);
    let actor = session.actor_id.clone();
    let inv_id = payload.invocation_id;
    let cmd_proj = cmd.project_id;
    let neut_ev = payload.neutralization_evidence_id;
    let ctx_man = payload.context_manifest_id;

    let scope_res = tokio::task::spawn_blocking(move || {
        store_check.read_snapshot(move |conn, _ctx| {
            precheck_resume_invocation_conn(conn, &actor, cid, inv_id, cmd_proj, ctx_man, neut_ev)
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
    scope_res.map_err(|e| e.with_command_id(cid))?;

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

async fn infer_or_parse_subject_kind(
    state: &DaemonRuntimeState,
    cid: CommandId,
    raw_kind: Option<&str>,
    subject_id: &str,
    agg_id: Uuid,
) -> Result<SubjectKind, IpcError> {
    if let Some(kind_str) = raw_kind {
        return parse_subject_kind(kind_str, cid);
    }
    let store = Arc::clone(&state.store);
    let sid_lookup = subject_id.to_owned();
    let agg_s = agg_id.to_string();
    let inferred: Option<String> = tokio::task::spawn_blocking(move || {
        store.read_snapshot(move |conn, _ctx| {
            conn.query_row(
                "SELECT subject_kind FROM subject_suspensions
                 WHERE subject_id = ?1 OR suspension_id = ?2
                 LIMIT 1",
                params![sid_lookup, agg_s],
                |r| r.get(0),
            )
            .optional()
            .map_err(StoreError::from_rusqlite)
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture subject_suspensions interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

    match inferred {
        Some(ref s) => parse_subject_kind(s, cid),
        None => Err(invalid_command_arg(
            cid,
            "subject_kind obligatoire pour gouvernance de sujet",
        )),
    }
}

async fn handle_subject_transition(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let (raw_kind, raw_subject_id, scope_kind, scope_id, reason) =
        parse_subject_transition_args(cmd)?;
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
    let subject_kind = infer_or_parse_subject_kind(
        state,
        cid,
        raw_kind.as_deref(),
        &subject_id,
        cmd.aggregate_id,
    )
    .await?;
    let (eff_scope_kind, eff_scope_id) =
        resolve_subject_scope(cid, cmd.project_id, scope_kind, scope_id.as_deref())?;
    let caller = CallerAuthority {
        actor_id: session.actor_id.clone(),
        role: CallerRole::PolicyAdmin,
    };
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

fn check_project_ref_in_allowed(
    raw_ref: &str,
    allowed: Option<&HashSet<ProjectId>>,
    command_id: CommandId,
) -> Result<(), IpcError> {
    let Some(allowed_set) = allowed else {
        return Ok(());
    };
    if let Some(pid_raw) = raw_ref.strip_prefix("project:")
        && let Ok(pid) = pid_raw.parse::<ProjectId>()
        && !allowed_set.contains(&pid)
    {
        return Err(access_denied_cmd(
            command_id,
            "Référence source ou destination hors du périmètre projet autorisé",
        ));
    }
    Ok(())
}

fn validate_declassification_sources(
    cid: CommandId,
    allowed: Option<&HashSet<ProjectId>>,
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
        check_project_ref_in_allowed(&src.source_ref, allowed, cid)?;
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

async fn handle_record_declassification_decision(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let payload: RecordDeclassificationDecisionPayload =
        decode_command_payload(cmd, "Payload RecordDeclassificationDecision invalide")?;
    if cmd.aggregate_id.is_nil() {
        return Err(invalid_command_arg(
            cid,
            "RecordDeclassificationDecision requiert aggregate_id non nul",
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
    let (sources, before_policy, after_policy) = validate_declassification_sources(
        cid,
        session.allowed_projects.as_ref(),
        &payload.sources,
    )?;
    check_project_ref_in_allowed(&payload.destination, session.allowed_projects.as_ref(), cid)?;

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
        valid_until_ms: TimestampMs::new(valid_until_raw),
        verdict: DeclassificationVerdict::Approved,
        decided_by_principal_id: session.actor_ref.clone(),
        authorized_on_sources: true,
        authorized_on_destination: true,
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

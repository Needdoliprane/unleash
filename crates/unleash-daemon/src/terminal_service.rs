// SPDX-License-Identifier: Apache-2.0
//! Authenticated terminal configuration and allocation orchestration.

use crate::ipc::DaemonRuntimeState;
use std::collections::{BTreeSet, VecDeque};
use std::os::unix::fs::PermissionsExt;
use std::sync::{Mutex, OnceLock};
use unleash_action_broker::{
    ActionBroker, ActionIntent, ActionProvenance, ActionSubject, AuthorityLayer,
    AuthorizationDecision, AuthorizationOutcome, EffectiveAuthority, EffectsClass,
    HostIsolationProbe, IsolationMode as BrokerIsolationMode, IsolationRequirements,
    NormalizedResourceRef, PlatformKeyringSecretStore, ScopeKind, compute_effective_authority,
};
use unleash_domain::{DataLocality, Fence, LineageFence, ModelPolicy, ReconcileStrategy};
use unleash_process_host::{
    CONTROL_SECRET_FILENAME, EnvironmentMode, HOST_MANIFEST_FILENAME, HOST_SOCKET_FILENAME,
    HostBootstrapSpec, HostClient, HostControlSecret, HostManifest, HostRequest, HostResponse,
    IsolationMode as HostIsolationMode, ProcessHostError, ResourceKind,
    effective_environment_digest_v1, explicit_environment_v1, load_control_secret,
    store_control_secret,
};
use unleash_store::{
    CallerAuthority, CallerRole, FenceAssertion, PrepareObjectRequest,
    PublishObjectReferenceRequest, ResolveTerminalLaunchRequest,
};

#[path = "terminal_metadata.rs"]
mod metadata;
pub(crate) use metadata::read_terminal_metadata;
#[path = "terminal_control.rs"]
mod control;
#[path = "terminal_input.rs"]
mod input;
#[path = "terminal_release.rs"]
mod release;
#[path = "terminal_renewal.rs"]
mod renewal;
pub(crate) use input::{decode as decode_input, prepare as prepare_input, start as start_input};
pub(crate) use renewal::{
    prepare_resize, resume_approved as resume_approved_renewal, start_resize,
};

pub(crate) use release::{
    prepare as prepare_release, reconcile as reconcile_release, start as start_release,
};

pub(crate) fn start_registered(
    state: &Arc<DaemonRuntimeState>,
    actor: unleash_domain::ActorId,
    command: unleash_domain::CommandId,
) {
    control::start(state, actor, command);
}

type ObservationSlot =
    Arc<std::sync::Mutex<Option<unleash_store::terminal_allocations::TerminalLaunchObservation>>>;

#[derive(Clone, Copy, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct LogQuery {
    terminal_id: unleash_domain::TerminalId,
    after_offset: u64,
    max_bytes: usize,
}

pub(crate) async fn read_log(
    state: &Arc<DaemonRuntimeState>,
    session: &crate::auth::AuthenticatedSession,
    query: unleash_protocol::QueryEnvelope,
) -> Result<unleash_protocol::QueryResponse, IpcError> {
    let hidden = || {
        IpcError::new(
            ErrorCode::NotFoundOrHidden,
            None,
            "Terminal observation is not available in this scope",
            RetryClass::Never,
        )
    };
    let raw: LogQuery =
        serde_json::from_value(serde_json::Value::Object(query.payload)).map_err(|_| hidden())?;
    if raw.max_bytes == 0 || raw.max_bytes > 65536 {
        return Err(hidden());
    }
    let store = state.store.clone();
    let actor = session.actor_id.clone();
    let project = query.project_id;
    let inspected = tokio::task::spawn_blocking(move || {
        let snapshot = store.inspect_terminal_allocation_snapshot(raw.terminal_id)?;
        let record = snapshot
            .value
            .ok_or_else(|| unleash_store::StoreError::NotFound("terminal missing".into()))?;
        let unleash_store::TerminalAllocationScope::ProjectConfiguration { project_id, .. } =
            record.context.preparation.scope;
        if record.context.actor_id != actor || project != Some(project_id) {
            return Err(unleash_store::StoreError::InvalidArgument {
                reason: None,
                message: "terminal scope differs".into(),
            });
        }
        let observed = store.read_snapshot(|conn, _| read_log_binding(conn, &record))?;
        Ok::<_, unleash_store::StoreError>((record, observed, snapshot.cursor))
    })
    .await
    .map_err(|_| hidden())?
    .map_err(|_| hidden())?;
    let (record, pid, cursor) = inspected;
    let Some(binding) = pid else {
        if record.action_state == Some(unleash_domain::ActionState::OutcomeUnknown) {
            return Err(IpcError::new(
                ErrorCode::OutcomeUnknown,
                None,
                "Terminal launch requires reconciliation",
                RetryClass::AfterReconciliation,
            ));
        }
        return Err(IpcError::new(
            ErrorCode::ResourceBusy,
            None,
            "Terminal launch observation is pending",
            RetryClass::AfterRefresh,
        ));
    };
    let pid = binding.pid;
    // A read does not acquire/renew a lease or write input. Output is released
    // only after the broker observation and actual process identity committed.
    if record.context.authority_generation != state.authority_generation
        || (!binding.retired && binding.epoch != state.daemon_epoch)
    {
        return Err(hidden());
    }
    let root = state.store.config().data_root.clone();
    let ids = state.store.config().id_generator.clone();
    let run = record.context.process_run_uuid;
    let outcome = tokio::task::spawn_blocking(move || {
        read_host_log(&root, ids.as_ref(), &record, &binding, &raw)
    })
    .await
    .map_err(|_| hidden())?
    .map_err(|_| hidden())?;
    let result = match outcome {
        HostLogRead::Page(result) => result,
        HostLogRead::CursorExpired => {
            return Err(IpcError::from_reason(
                ReasonCode::CursorExpired,
                "Le curseur de lecture du terminal a expiré",
            ));
        }
    };
    let text = result
        .segments
        .iter()
        .flat_map(|segment| segment.bytes.iter().copied())
        .collect::<Vec<_>>();
    Ok(unleash_protocol::QueryResponse {
        request_id: query.request_id,
        watermark: Some(cursor),
        result: serde_json::json!({"terminal_id":raw.terminal_id,"process_run_uuid":run,"pid":pid,"text":String::from_utf8_lossy(&text),"durable_log_seq":result.durable_watermark_seq,"log":result}),
    })
}

struct LogReadBinding {
    retired: bool,
    pid: u32,
    epoch: unleash_domain::DaemonEpoch,
    fence: unleash_domain::Fence,
}

fn sql_u64(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<u64> {
    let value: i64 = row.get(index)?;
    u64::try_from(value).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Integer,
            Box::new(error),
        )
    })
}

fn read_log_binding(
    conn: &rusqlite::Connection,
    record: &unleash_store::TerminalAllocationRecord,
) -> Result<Option<LogReadBinding>, unleash_store::StoreError> {
    use rusqlite::OptionalExtension;
    let c = &record.context;
    let invalid =
        || unleash_store::StoreError::InvariantViolation("terminal epoch or fence invalid".into());
    conn.query_row("SELECT p.pid,l.daemon_epoch,l.fence,(p.state='exited' AND EXISTS(SELECT 1 FROM terminal_allocations retired JOIN events ended ON ended.aggregate_type='terminal_allocation' AND ended.aggregate_id=retired.terminal_id AND ended.event_type='TerminalCapacityReleased' WHERE retired.terminal_id=s.terminal_id AND retired.state='retired' AND retired.context_digest=?8 AND json_extract(ended.payload_json,'$.context_digest')=retired.context_digest AND json_extract(ended.payload_json,'$.process_run_uuid')=p.process_run_uuid)) FROM processes p JOIN terminal_sessions s ON s.process_id=p.process_id JOIN actions a ON a.action_id=p.action_id JOIN resource_leases l ON l.lease_id=s.lease_id JOIN daemon_state d ON d.singleton=1 JOIN principals owner ON owner.principal_id=l.owner_id AND owner.principal_kind='user' AND owner.state='active' WHERE s.terminal_id=?1 AND p.process_run_uuid=?2 AND p.action_id=?3 AND a.state='observed_success' AND p.authority_generation=d.authority_generation AND l.authority_generation=d.authority_generation AND l.boot_identity=d.boot_identity AND l.resource_kind='terminal' AND l.owner_type='principal' AND l.owner_id=?4 AND (l.daemon_epoch=d.daemon_epoch OR (p.state='exited' AND EXISTS(SELECT 1 FROM terminal_allocations retired JOIN events ended ON ended.aggregate_type='terminal_allocation' AND ended.aggregate_id=retired.terminal_id AND ended.event_type='TerminalCapacityReleased' WHERE retired.terminal_id=s.terminal_id AND retired.state='retired' AND retired.context_digest=?8 AND json_extract(ended.payload_json,'$.context_digest')=retired.context_digest AND json_extract(ended.payload_json,'$.process_run_uuid')=p.process_run_uuid))) AND ((l.lease_id=?5 AND l.fence=?6 AND l.daemon_epoch=?7) OR EXISTS(SELECT 1 FROM terminal_control_intents control JOIN actions transfer ON transfer.action_id=control.action_id WHERE control.terminal_id=s.terminal_id AND control.next_lease_id=l.lease_id AND control.authority_generation=d.authority_generation AND control.daemon_epoch=l.daemon_epoch AND control.next_fence=l.fence AND control.state='observed' AND control.observation_object_hash IS NOT NULL AND transfer.state='observed_success' AND json_extract(control.context_json,'$.initial_context_digest')=?8))",rusqlite::params![c.terminal_id.to_string(),c.process_run_uuid.to_string(),c.action_id.to_string(),c.principal_id.as_str(),c.lease_id.to_string(),i64::try_from(c.resource_fence.as_u64()).map_err(|_|invalid())?,i64::try_from(c.daemon_epoch.as_u64()).map_err(|_|invalid())?,record.context_digest.to_string()],|row|Ok(LogReadBinding {retired:row.get(3)?,pid:row.get(0)?,epoch:unleash_domain::DaemonEpoch::new(sql_u64(row,1)?),fence:unleash_domain::Fence::new(sql_u64(row,2)?)})).optional().map_err(unleash_store::StoreError::from)
}

enum HostLogRead {
    Page(unleash_process_host::LogReadResult),
    CursorExpired,
}

fn read_host_log(
    root: &std::path::Path,
    ids: &dyn unleash_domain::IdGeneratorPort,
    record: &unleash_store::TerminalAllocationRecord,
    binding: &LogReadBinding,
    raw: &LogQuery,
) -> Result<HostLogRead, TerminalError> {
    let c = &record.context;
    let runtime = root.join("process-hosts").join(c.host_id.to_string());
    let manifest = HostManifest::load_private(&runtime.join(HOST_MANIFEST_FILENAME))?;
    if manifest.allocation_context_digest != record.context_digest
        || manifest.process_run_uuid != c.process_run_uuid
        || manifest.host_id != c.host_id
        || manifest.action_id != c.action_id
    {
        return Err("terminal manifest binding differs".into());
    }
    if binding.retired {
        if record.state != unleash_store::TerminalAllocationState::Retired
            || manifest.process_id != c.process_id
            || manifest.terminal_id != Some(c.terminal_id)
            || manifest.authority_generation != c.authority_generation
            || !matches!(
                manifest.launch_state,
                unleash_process_host::HostLaunchState::Exited { .. }
            )
            || manifest.spool_dir.canonicalize()? != runtime.join("spool").canonicalize()?
        {
            return Err("retired terminal output binding differs".into());
        }
        return match unleash_process_host::LogSpool::read_durable_log(
            runtime.join("spool"),
            raw.after_offset,
            raw.max_bytes,
            true,
        ) {
            Ok(page) => Ok(HostLogRead::Page(page)),
            Err(ProcessHostError::LogCursorExpired { .. }) => Ok(HostLogRead::CursorExpired),
            Err(error) => Err(error.into()),
        };
    }
    let secret = load_control_secret(&runtime.join(CONTROL_SECRET_FILENAME))?;
    let mut client = HostClient::connect(
        &runtime.join(HOST_SOCKET_FILENAME),
        c.process_run_uuid,
        c.authority_generation,
        binding.epoch,
        binding.fence,
    )?;
    let header = client.make_header(ids.new_command_id(), c.action_id, record.payload_digest());
    let HostResponse::HandshakeAck {
        os_identity,
        allocation_context_digest,
        effective_environment_digest,
        ..
    } = client.call(&HostRequest::Handshake {
        header,
        current_secret: secret.expose_secret().into(),
        rotate_to_secret: None,
        require_higher_epoch: false,
    })?
    else {
        return Err("terminal handshake refused".into());
    };
    if os_identity.pid != binding.pid
        || allocation_context_digest != record.context_digest
        || effective_environment_digest != manifest.effective_environment_digest
    {
        return Err("terminal live identity differs".into());
    }
    let header = client.make_header(ids.new_command_id(), c.action_id, record.payload_digest());
    match client.call(&HostRequest::ReadLog {
        header,
        secret: secret.expose_secret().into(),
        after_offset: raw.after_offset,
        max_bytes: raw.max_bytes,
        strict_cursor: true,
    })? {
        HostResponse::LogChunk { result } => Ok(HostLogRead::Page(result)),
        HostResponse::Error { error }
            if error.code == ErrorCode::ResyncRequired
                && error.reason_code == Some(ReasonCode::CursorExpired)
                && error.retry_class == RetryClass::AfterRefresh =>
        {
            Ok(HostLogRead::CursorExpired)
        }
        _ => Err("terminal log unavailable".into()),
    }
}

pub(crate) fn start(state: &Arc<DaemonRuntimeState>, terminal: unleash_domain::TerminalId) {
    start_with(state, terminal, Arc::new(SystemControlSecretSource));
}

/// Lance l'allocation avec la source de secret de contrôle donnée.
///
/// Seul [`start`] est appelé par l'IPC, avec la source d'aléa du système. Ce point d'entrée est la
/// couture d'injection des tests de la crate (REQ-TERM-003) : le module n'est pas exporté, rien
/// hors de la crate ne peut fournir une autre source, et aucun drapeau ni variable d'environnement
/// ne la sélectionne.
pub(crate) fn start_with(
    state: &Arc<DaemonRuntimeState>,
    terminal: unleash_domain::TerminalId,
    control_secrets: Arc<dyn ControlSecretSource>,
) {
    let Some(activity) = state.broker_activity.admit() else {
        return;
    };
    let state = state.clone();
    tokio::spawn(async move {
        let activity = Arc::new(activity);
        let store = state.store.clone();
        let record = tokio::task::spawn_blocking(move || {
            store.inspect_terminal_allocation_snapshot(terminal)
        })
        .await;
        let Ok(Ok(snapshot)) = record else {
            return;
        };
        let Some(record) = snapshot.value else {
            return;
        };
        if record.state != unleash_store::TerminalAllocationState::Allocated {
            return;
        }
        if run_allocation(state, record, activity, control_secrets)
            .await
            .is_err()
        {
            tracing::warn!("Terminal acquisition has no confirmed observation; inspect recovery");
        }
    });
}

async fn run_allocation(
    state: Arc<DaemonRuntimeState>,
    record: unleash_store::TerminalAllocationRecord,
    activity: Arc<crate::broker_activity::BrokerActivityGuard>,
    control_secrets: Arc<dyn ControlSecretSource>,
) -> Result<(), ()> {
    let terminal_id = record.context.terminal_id;
    let c = &record.context;
    let unleash_store::TerminalAllocationScope::ProjectConfiguration { project_id, .. } =
        c.preparation.scope;
    if c.authority_generation != state.authority_generation || c.daemon_epoch != state.daemon_epoch
    {
        crate::guard_runtime::cleanup_terminal_session_secrets(&state, terminal_id);
        return Err(());
    }
    let store = state.store.clone();
    let Ok(Ok(snap)) =
        tokio::task::spawn_blocking(move || store.read_policy_summary_snapshot(Some(project_id)))
            .await
    else {
        crate::guard_runtime::cleanup_terminal_session_secrets(&state, terminal_id);
        return Err(());
    };
    let policy = snap.value;
    if policy.effective_isolation_mode != unleash_store::PolicyIsolationMode::Standard {
        crate::guard_runtime::cleanup_terminal_session_secrets(&state, terminal_id);
        return Err(());
    }
    let Ok(AllocationAuthorization {
        authority,
        fence,
        intent,
    }) = allocation_authorization(&record)
    else {
        crate::guard_runtime::cleanup_terminal_session_secrets(&state, terminal_id);
        return Err(());
    };
    let slot: ObservationSlot = Arc::new(std::sync::Mutex::new(None));
    let Ok(broker) = allocation_broker(
        &state,
        &record,
        slot.clone(),
        fence,
        policy.guard_config.as_ref(),
    )
    .await
    else {
        dispose_undispatched_approved_terminal(
            &state,
            c.action_id,
            "terminal_guard_broker_unavailable",
            true,
        )
        .await;
        return Err(());
    };
    let decision = match broker
        .authorize_action(intent, &authority)
        .await
        .map_err(|error| {
            tracing::warn!(
                terminal_stage = "authorization",
                code = %error.error_code(),
                reason = ?error.reason_code()
            );
        }) {
        Ok(AuthorizationOutcome::Authorized(d)) => d,
        Ok(AuthorizationOutcome::ApprovalRequired { .. }) => {
            // Preserve raw volatile launch arguments while human approval is pending.
            return Err(());
        }
        Err(()) => {
            dispose_undispatched_approved_terminal(
                &state,
                c.action_id,
                "terminal_authorization_rejected",
                false,
            )
            .await;
            return Err(());
        }
    };
    let res = execute_allocation_authorized(
        Arc::clone(&state),
        record,
        activity,
        control_secrets,
        broker,
        authority,
        fence,
        decision,
        slot,
    )
    .await;
    if res.is_err() {
        // Consume/clear any unconsumed raw args; live spawned hosts clean up canaries on release/shutdown.
        let _ = crate::guard_runtime::take_raw_terminal_arguments(&state, terminal_id);
    }
    res
}

#[expect(
    clippy::too_many_arguments,
    reason = "Shared post-authorization execution path for direct allow and ResolveActionApproval resume"
)]
async fn execute_allocation_authorized(
    state: Arc<DaemonRuntimeState>,
    record: unleash_store::TerminalAllocationRecord,
    activity: Arc<crate::broker_activity::BrokerActivityGuard>,
    control_secrets: Arc<dyn ControlSecretSource>,
    broker: ActionBroker,
    authority: EffectiveAuthority,
    fence: LineageFence,
    decision: AuthorizationDecision,
    slot: ObservationSlot,
) -> Result<(), ()> {
    let action = record.context.action_id;
    let executor = TerminalExecutor {
        state: state.clone(),
        record,
        slot,
        activity,
        control_secrets,
    };
    let secrets = PlatformKeyringSecretStore::new(Arc::new(
        unleash_platform::UnavailableOsKeyring::new("No terminal secrets in this qualified path"),
    ));
    let receipt = broker
        .execute_authorized(
            action,
            &decision.decision_ref,
            fence,
            &authority,
            &executor,
            &secrets,
        )
        .await
        .map_err(|error| {
            tracing::warn!(
                terminal_stage = "execution_or_observation",
                code = %error.error_code(),
                reason = ?error.reason_code()
            );
        })?;
    if receipt.state != unleash_domain::ActionState::ObservedSuccess {
        return Err(());
    }
    Ok(())
}

async fn dispose_undispatched_approved_terminal(
    state: &Arc<DaemonRuntimeState>,
    action_id: unleash_domain::ActionId,
    reason: &'static str,
    cancel_if_active: bool,
) {
    let _ = dispose_undispatched_action_and_cleanup_secrets(
        Arc::clone(&state.store),
        state.daemon_instance_id,
        action_id,
        reason,
        cancel_if_active,
    )
    .await;
}

async fn dispose_undispatched_action_and_cleanup_secrets(
    store: Arc<unleash_store::UnleashStore>,
    daemon_id: unleash_domain::DaemonInstanceId,
    action_id: unleash_domain::ActionId,
    reason: &'static str,
    cancel_if_active: bool,
) -> Option<unleash_domain::TerminalId> {
    let disposed = tokio::task::spawn_blocking(move || {
        store.dispose_undispatched_terminal_allocation_by_action(
            action_id,
            cancel_if_active,
            reason,
        )
    })
    .await;
    // Never delete volatile secrets or `canaries.secret` if dispatch already occurred (`Ok(None)`).
    if let Ok(Ok(Some(disposed_tid))) = disposed {
        crate::guard_runtime::cleanup_terminal_session_secrets_for_daemon(daemon_id, disposed_tid);
        return Some(disposed_tid);
    }
    None
}

struct ApprovedResumeContext {
    record: unleash_store::TerminalAllocationRecord,
    broker: ActionBroker,
    authority: EffectiveAuthority,
    fence: LineageFence,
    decision: AuthorizationDecision,
    slot: ObservationSlot,
}

async fn prepare_approved_resume_context(
    state: &Arc<DaemonRuntimeState>,
    record: unleash_store::TerminalAllocationRecord,
    correlation: crate::guard_runtime::ApprovedActionCorrelation,
) -> Option<ApprovedResumeContext> {
    let action_id = record.context.action_id;
    let unleash_store::TerminalAllocationScope::ProjectConfiguration { project_id, .. } =
        record.context.preparation.scope;
    let store = Arc::clone(&state.store);
    let policy_snap =
        tokio::task::spawn_blocking(move || store.read_policy_summary_snapshot(Some(project_id)))
            .await
            .ok()
            .and_then(Result::ok);
    let Some(policy_snap) = policy_snap else {
        dispose_undispatched_approved_terminal(
            state,
            action_id,
            "approved_terminal_policy_unavailable",
            true,
        )
        .await;
        return None;
    };
    let policy = policy_snap.value;
    if policy.effective_isolation_mode != unleash_store::PolicyIsolationMode::Standard {
        dispose_undispatched_approved_terminal(
            state,
            action_id,
            "approved_terminal_isolation_changed",
            true,
        )
        .await;
        return None;
    }
    let Ok(AllocationAuthorization {
        authority,
        fence,
        intent,
    }) = allocation_authorization(&record)
    else {
        dispose_undispatched_approved_terminal(
            state,
            action_id,
            "approved_terminal_authority_invalid",
            true,
        )
        .await;
        return None;
    };
    let slot: ObservationSlot = Arc::new(std::sync::Mutex::new(None));
    let Ok(broker) = allocation_broker(
        state,
        &record,
        Arc::clone(&slot),
        fence,
        policy.guard_config.as_ref(),
    )
    .await
    else {
        dispose_undispatched_approved_terminal(
            state,
            action_id,
            "approved_terminal_guard_unavailable",
            true,
        )
        .await;
        return None;
    };
    let Ok(decision) = crate::guard_runtime::authorize_human_approved_action(
        state,
        &broker,
        &authority,
        intent,
        &correlation,
        policy.guard_config.as_ref(),
    )
    .await
    else {
        dispose_undispatched_approved_terminal(
            state,
            action_id,
            "approved_terminal_resume_rejected",
            true,
        )
        .await;
        return None;
    };
    Some(ApprovedResumeContext {
        record,
        broker,
        authority,
        fence,
        decision,
        slot,
    })
}

/// Resumes an awaiting terminal allocation once `ResolveActionApproval` commits approval.
pub(crate) async fn resume_approved(
    state: Arc<DaemonRuntimeState>,
    terminal: unleash_domain::TerminalId,
    correlation: crate::guard_runtime::ApprovedActionCorrelation,
    activity: Arc<crate::broker_activity::BrokerActivityGuard>,
) {
    let store = Arc::clone(&state.store);
    let read_activity = Arc::clone(&activity);
    let inspected = tokio::task::spawn_blocking(move || {
        let _activity = read_activity;
        store.inspect_terminal_allocation_snapshot(terminal)
    })
    .await;
    let Ok(Ok(snapshot)) = inspected else {
        return;
    };
    let Some(record) = snapshot.value else {
        return;
    };
    if record.state != unleash_store::TerminalAllocationState::Allocated
        || record.dispatch_id.is_some()
        || record.action_state != Some(unleash_domain::ActionState::Authorized)
    {
        return;
    }
    let action_id = record.context.action_id;
    let Some(ctx) = prepare_approved_resume_context(&state, record, correlation).await else {
        return;
    };
    if execute_allocation_authorized(
        Arc::clone(&state),
        ctx.record,
        activity,
        Arc::new(SystemControlSecretSource),
        ctx.broker,
        ctx.authority,
        ctx.fence,
        ctx.decision,
        ctx.slot,
    )
    .await
    .is_err()
    {
        dispose_undispatched_approved_terminal(
            &state,
            action_id,
            "approved_terminal_execution_rejected_before_dispatch",
            true,
        )
        .await;
        let _ = crate::guard_runtime::take_raw_terminal_arguments(&state, terminal);
        tracing::warn!("Approved terminal acquisition did not complete cleanly; inspect recovery");
    }
}

struct AllocationAuthorization {
    authority: EffectiveAuthority,
    fence: LineageFence,
    intent: ActionIntent,
}

fn allocation_authorization(
    record: &unleash_store::TerminalAllocationRecord,
) -> Result<AllocationAuthorization, ()> {
    let c = &record.context;
    let unleash_store::TerminalAllocationScope::ProjectConfiguration {
        project_id,
        revision,
    } = c.preparation.scope;
    let authority = compute_effective_authority(
        Some(project_id),
        c.policy_revision,
        revision,
        &[AuthorityLayer {
            layer_name: "authenticated_human_terminal".into(),
            allowed_effects: Some(BTreeSet::from([EffectsClass::ProcessExec])),
            denied_effects: BTreeSet::new(),
            allowed_verbs: Some(BTreeSet::from([
                unleash_store::TERMINAL_ALLOCATION_VERB.into()
            ])),
            denied_verbs: BTreeSet::new(),
            allowed_roots: Some(vec![std::path::PathBuf::from(
                &c.preparation.process_spec.cwd_canonical,
            )]),
            allowed_network_hosts: Some(BTreeSet::new()),
            allowed_secret_refs: Some(BTreeSet::new()),
            model_policy: ModelPolicy::Forbidden,
            data_locality: DataLocality::LocalOnly,
            isolation_mode: BrokerIsolationMode::Standard,
            require_action_isolation: false,
            max_scope_kind: ScopeKind::Project,
            allow_delegation: false,
            allow_cross_repository: false,
        }],
    );
    let fence = LineageFence::new(c.authority_generation, c.daemon_epoch, Fence::new(0));
    let intent = ActionIntent {
        action_id: c.action_id,
        subject: ActionSubject::new_control_plane(
            c.principal_id.clone(),
            format!("receipt:{}", c.receipt_id),
        )
        .map_err(|_| ())?,
        project_id: Some(project_id),
        verb: unleash_store::TERMINAL_ALLOCATION_VERB.into(),
        resource_refs: vec![NormalizedResourceRef::Terminal(c.terminal_id)],
        payload_digest: record.payload_digest(),
        reconcile_strategy: ReconcileStrategy::ObserveThenDecide,
        effects_class: EffectsClass::ProcessExec,
        scope_revision: revision,
        policy_revision: c.policy_revision,
        lineage_fence: fence,
        action_deadline: c.lease_expires_at,
        isolation_requirements: IsolationRequirements::from_authority(&authority),
        secret_refs: vec![],
        provenance: ActionProvenance::EngineInternal,
    };
    Ok(AllocationAuthorization {
        authority,
        fence,
        intent,
    })
}

async fn allocation_broker(
    state: &Arc<DaemonRuntimeState>,
    record: &unleash_store::TerminalAllocationRecord,
    slot: ObservationSlot,
    fence: LineageFence,
    guard_config: Option<&unleash_store::GuardConfigRecord>,
) -> Result<ActionBroker, ()> {
    let c = &record.context;
    let unleash_store::TerminalAllocationScope::ProjectConfiguration {
        project_id,
        revision,
    } = c.preparation.scope;
    crate::guard_runtime::build_action_broker_for_executor(
        crate::guard_runtime::ExecutorBrokerSpec {
            state,
            project_id: Some(project_id),
            policy_revision: c.policy_revision,
            scope_revision: revision,
            policy_digest: c.security_policy_digest,
            isolation_mode: BrokerIsolationMode::Standard,
            fence,
            guard_config,
            isolation_probe: Arc::new(HostIsolationProbe),
            journal: Arc::new(
                crate::broker_journal::SqliteBrokerJournal::with_terminal_observation(state, slot),
            ),
            canaries_to_redact: crate::guard_runtime::terminal_canary_secrets(state),
            allow_async_approval: true,
        },
    )
    .await
    .map_err(|_| ())
}

struct TerminalExecutor {
    state: Arc<DaemonRuntimeState>,
    record: unleash_store::TerminalAllocationRecord,
    slot: ObservationSlot,
    activity: Arc<crate::broker_activity::BrokerActivityGuard>,
    control_secrets: Arc<dyn ControlSecretSource>,
}
impl unleash_action_broker::ActionExecutorPort for TerminalExecutor {
    fn execute_action<'a>(
        &'a self,
        dispatch: unleash_domain::DispatchId,
        intent: &'a unleash_action_broker::ActionIntent,
        decision: &'a unleash_action_broker::AuthorizationDecision,
        secrets: &'a [unleash_action_broker::ResolvedSecret],
    ) -> unleash_action_broker::BoxFuture<
        'a,
        Result<
            unleash_action_broker::ActionExecutionResult,
            unleash_action_broker::ActionExecutionFailure,
        >,
    > {
        Box::pin(async move {
            let unknown = || unleash_action_broker::ActionExecutionFailure::OutcomeUnknown {
                dispatch_id: dispatch,
                reason: "Terminal launch requires reconciliation".into(),
            };
            if !secrets.is_empty()
                || intent.action_id != self.record.context.action_id
                || decision.action_id != intent.action_id
                || intent.payload_digest != self.record.payload_digest()
            {
                return Err(unknown());
            }
            let state = self.state.clone();
            let record = self.record.clone();
            let activity = self.activity.clone();
            let control_secrets = Arc::clone(&self.control_secrets);
            let observation = tokio::task::spawn_blocking(move || {
                let _activity = activity;
                spawn_and_observe(&state, &record, dispatch, control_secrets.as_ref())
            })
            .await
            .map_err(|_| unknown())?
            .map_err(|error| terminal_effect_failure(dispatch, "launch", error))?;
            let digest = unleash_protocol::canonical_sha256(&observation).map_err(|_| unknown())?;
            let observed_at_ms = observation.observed_at_ms;
            *self.slot.lock().map_err(|_| unknown())? = Some(observation);
            Ok(unleash_action_broker::ActionExecutionResult {
                dispatch_id: dispatch,
                provider_request_id: None,
                output_digest: digest,
                observed_at_ms,
            })
        })
    }
}

type TerminalError = Box<dyn std::error::Error + Send + Sync>;

/// Erreur d'un exécuteur de terminal, classée à la frontière des mutations durables de
/// l'intention et de l'envoi à l'hôte (REQ-TERM-003).
#[derive(Debug)]
pub(crate) enum TerminalEffectError {
    /// Survenue avant toute mutation durable de l'intention, c'est-à-dire avant la consommation
    /// de son permis : aucun effet n'a eu lieu. La cause typée est conservée telle quelle.
    BeforePermit(Box<dyn std::error::Error + Send + Sync>),
    /// Survenue après la consommation du permis : l'intention est mutée dans son registre. La
    /// cause n'est pas conservée : l'issue se résout par réconciliation, jamais par le motif.
    AfterPermit,
    /// Survenue à partir de l'envoi à l'hôte : l'effet ne peut être exclu. La cause n'est pas
    /// conservée : l'issue se résout par réconciliation, jamais par le motif.
    AfterSend,
}

/// Exécute un effet d'hôte en trois temps.
///
/// `prepare` ne modifie rien : son échec est un refus certain, sans effet résiduel. `consume`
/// résout le permis à usage unique et prépare ce qui s'ensuit : à partir de là, l'intention est
/// mutée et son échec laisse l'issue inconnue. À partir de `send`, l'effet ne peut plus être
/// exclu (REQ-TERM-003).
pub(super) fn host_effect<P, C, T>(
    prepare: impl FnOnce() -> Result<P, TerminalError>,
    consume: impl FnOnce(P) -> Result<C, TerminalError>,
    send: impl FnOnce(C) -> Result<T, TerminalError>,
) -> Result<T, TerminalEffectError> {
    let prepared = prepare().map_err(TerminalEffectError::BeforePermit)?;
    let consumed = consume(prepared).map_err(|_| TerminalEffectError::AfterPermit)?;
    send(consumed).map_err(|_| TerminalEffectError::AfterSend)
}

/// Échec rendu au courtier pour l'erreur d'un exécuteur de terminal (REQ-TERM-003).
///
/// Avant la consommation du permis, l'échec est établi sans effet résiduel : c'est un refus
/// certain, dont le motif conserve la cause. Après la consommation du permis comme à partir de
/// l'envoi, l'intention est mutée ou l'effet ne peut être exclu : l'issue reste inconnue et exige
/// une réconciliation ; ce n'est jamais un succès ni une relance automatique.
pub(crate) fn terminal_effect_failure(
    dispatch: unleash_domain::DispatchId,
    effect: &'static str,
    error: TerminalEffectError,
) -> unleash_action_broker::ActionExecutionFailure {
    match error {
        TerminalEffectError::BeforePermit(cause) => {
            unleash_action_broker::ActionExecutionFailure::ConfirmedFailureNoEffect {
                dispatch_id: dispatch,
                reason: format!("Terminal {effect} refused before host dispatch: {cause}"),
            }
        }
        TerminalEffectError::AfterPermit | TerminalEffectError::AfterSend => {
            unleash_action_broker::ActionExecutionFailure::OutcomeUnknown {
                dispatch_id: dispatch,
                reason: format!("Terminal {effect} requires reconciliation"),
            }
        }
    }
}

/// Source du secret de contrôle d'un hôte de processus (REQ-TERM-003).
///
/// Tirer un secret est une opération pure : aucune écriture. Chaque site du démon qui en tire un
/// le fait avant toute écriture durable, pour qu'une source indisponible ne laisse aucune mutation.
pub(crate) trait ControlSecretSource: Send + Sync {
    /// Génère un secret de contrôle neuf de 256 bits.
    ///
    /// # Errors
    /// [`ProcessHostError::RandomSourceUnavailable`] si la source d'aléa du système est
    /// indisponible : aucun repli déterministe n'est produit.
    fn generate(&self) -> Result<HostControlSecret, ProcessHostError>;
}

/// Source de production : la source d'aléa du système, par [`HostControlSecret::generate`].
pub(crate) struct SystemControlSecretSource;

impl ControlSecretSource for SystemControlSecretSource {
    fn generate(&self) -> Result<HostControlSecret, ProcessHostError> {
        HostControlSecret::generate()
    }
}

struct HostLaunch {
    spec: HostBootstrapSpec,
    secret: HostControlSecret,
    expected: unleash_domain::Sha256Digest,
}

fn validate_terminal_host_address(
    data_root: &std::path::Path,
    host: unleash_domain::HostId,
) -> Result<(), ProcessHostError> {
    let socket = data_root
        .join("process-hosts")
        .join(host.to_string())
        .join(HOST_SOCKET_FILENAME);
    unleash_platform::validate_unix_socket_path_len(&socket)?;
    Ok(())
}

fn spawn_and_observe(
    state: &Arc<DaemonRuntimeState>,
    record: &unleash_store::TerminalAllocationRecord,
    dispatch: unleash_domain::DispatchId,
    control_secrets: &dyn ControlSecretSource,
) -> Result<unleash_store::terminal_allocations::TerminalLaunchObservation, TerminalEffectError> {
    host_effect(
        || {
            validate_terminal_host_address(
                &state.store.config().data_root,
                record.context.host_id,
            )?;
            control_secrets.generate().map_err(Into::into)
        },
        |secret| prepare_launch(state, record, dispatch, secret),
        |launch| launch_host_and_observe(state, record, dispatch, &launch),
    )
}

/// Consomme le permis à usage unique puis prépare le lancement sans créer l'hôte : répertoires et
/// fichiers. Le secret a été tiré avant, sans aucune écriture (REQ-TERM-003).
fn prepare_launch(
    state: &Arc<DaemonRuntimeState>,
    record: &unleash_store::TerminalAllocationRecord,
    dispatch: unleash_domain::DispatchId,
    secret: HostControlSecret,
) -> Result<HostLaunch, TerminalError> {
    let profile = resolve_launch_permit(state, record, dispatch)?;
    prepare_host_launch(state, record, profile, secret)
}

/// Crée l'hôte puis l'observe. À partir de la création, l'effet ne peut plus être exclu.
fn launch_host_and_observe(
    state: &Arc<DaemonRuntimeState>,
    record: &unleash_store::TerminalAllocationRecord,
    dispatch: unleash_domain::DispatchId,
    launch: &HostLaunch,
) -> Result<unleash_store::terminal_allocations::TerminalLaunchObservation, TerminalError> {
    let bootstrap_path = launch.spec.runtime_dir.join("bootstrap.json");
    let expected_host = match spawn_registered_host(state, launch) {
        Ok(host) => host,
        Err(error) => {
            crate::guard_runtime::secure_remove_canary_file(&bootstrap_path);
            crate::guard_runtime::cleanup_terminal_session_secrets(
                state,
                record.context.terminal_id,
            );
            return Err(error);
        }
    };
    let observation = observe_spawned_host(state, record, dispatch, launch, &expected_host);
    // Zéroïse et supprime bootstrap.json même si l'hôte réel a échoué/crashé avant consommation (A02-001).
    crate::guard_runtime::secure_remove_canary_file(&bootstrap_path);
    let observation = observation?;
    publish_launch_observation(state, &observation)?;
    Ok(observation)
}

fn resolve_launch_permit(
    state: &Arc<DaemonRuntimeState>,
    record: &unleash_store::TerminalAllocationRecord,
    dispatch: unleash_domain::DispatchId,
) -> Result<unleash_store::terminal_allocations::TerminalEnvironmentProfile, TerminalError> {
    let c = &record.context;
    let profile = state
        .store
        .terminal_runtime_settings()?
        .profiles
        .into_iter()
        .find(|p| {
            p.profile_id == c.preparation.process_spec.environment.profile_id
                && p.version == c.preparation.process_spec.environment.version
        })
        .ok_or("terminal environment changed")?;
    if profile.digest()? != c.preparation.process_spec.environment.digest {
        return Err("terminal environment digest changed".into());
    }
    let process = &c.preparation.process_spec;
    if std::fs::canonicalize(&process.cwd_canonical)?
        != std::path::Path::new(&process.cwd_canonical)
    {
        return Err("terminal cwd changed".into());
    }
    // This ACK is a one-use permit. Any error or cancellation after it is inspected,
    // never followed by an automatic second resolution or another physical launch.
    state
        .store
        .resolve_terminal_launch(ResolveTerminalLaunchRequest {
            terminal_id: c.terminal_id,
            process_run_uuid: c.process_run_uuid,
            action_id: c.action_id,
            dispatch_id: dispatch,
            authority_generation: c.authority_generation,
            expected_revision: record.revision,
            context_digest: record.context_digest,
            payload_digest: record.payload_digest(),
            caller: CallerAuthority {
                actor_id: c.actor_id.clone(),
                role: CallerRole::PolicyAdmin,
            },
            lease: FenceAssertion {
                lease_id: c.lease_id,
                owner_id: c.principal_id.to_string(),
                authority_generation: c.authority_generation,
                daemon_epoch: c.daemon_epoch,
                fence: c.resource_fence,
            },
        })?;
    Ok(profile)
}

struct CanaryPreSpawnGuard<'a> {
    state: &'a DaemonRuntimeState,
    terminal_id: unleash_domain::TerminalId,
    armed: bool,
}

impl Drop for CanaryPreSpawnGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            crate::guard_runtime::cleanup_terminal_session_secrets(self.state, self.terminal_id);
        }
    }
}

fn store_terminal_canary_file(
    state: &Arc<DaemonRuntimeState>,
    terminal_id: unleash_domain::TerminalId,
    runtime: &std::path::Path,
    launch_arguments: &[String],
    env_variables: &std::collections::BTreeMap<String, String>,
) -> Result<Option<std::path::PathBuf>, TerminalError> {
    // Propagation production (PRIV-001 / A02-002) : canaris de config + secrets extraits des arguments CLI et de l'environnement explicite.
    let mut canary_set: BTreeSet<String> =
        crate::guard_runtime::active_terminal_canary_strings(state)
            .into_iter()
            .collect();
    canary_set.extend(
        unleash_store::terminal_allocations::extract_sensitive_cli_values(launch_arguments),
    );
    canary_set.extend(
        unleash_store::terminal_allocations::extract_sensitive_env_values(
            env_variables.iter().map(|(k, v)| (k.as_str(), v.as_str())),
        ),
    );
    let mut canary_strings: Vec<String> =
        canary_set.into_iter().filter(|s| !s.is_empty()).collect();
    if canary_strings.is_empty() {
        return Ok(None);
    }
    let path = runtime.join(unleash_process_host::CANARY_SECRETS_FILENAME);
    let refs: Vec<&str> = canary_strings.iter().map(String::as_str).collect();
    let store_res = unleash_process_host::store_canary_secrets(&path, &refs);
    for item in &mut canary_strings {
        zeroize::Zeroize::zeroize(item);
    }
    store_res?;
    crate::guard_runtime::register_canary_file(state, terminal_id, path.clone());
    Ok(Some(path))
}

fn prepare_host_launch(
    state: &Arc<DaemonRuntimeState>,
    record: &unleash_store::TerminalAllocationRecord,
    profile: unleash_store::terminal_allocations::TerminalEnvironmentProfile,
    secret: HostControlSecret,
) -> Result<HostLaunch, TerminalError> {
    let c = &record.context;
    let process = &c.preparation.process_spec;
    let mut pre_spawn_guard = CanaryPreSpawnGuard {
        state: state.as_ref(),
        terminal_id: c.terminal_id,
        armed: true,
    };
    let base = state.store.config().data_root.join("process-hosts");
    unleash_platform::ensure_private_rendezvous_dir(&base)?;
    let child_tmp_base = state.store.config().data_root.join("child-tmp");
    unleash_platform::ensure_private_rendezvous_dir(&child_tmp_base)?;
    let runtime = base.join(c.host_id.to_string());
    unleash_platform::ensure_private_rendezvous_dir(&runtime)?;
    let runtime = runtime.canonicalize()?;
    let child_tmp = unleash_process_host::isolated_child_tmp_dir(&runtime, &c.host_id);
    if let Some(tmp_parent) = child_tmp.parent() {
        unleash_platform::ensure_private_rendezvous_dir(tmp_parent)?;
    }
    let secret_path = runtime.join(CONTROL_SECRET_FILENAME);
    store_control_secret(&secret_path, &secret)?;
    let launch_arguments =
        match crate::guard_runtime::take_raw_terminal_arguments(state, c.terminal_id) {
            Some(args) => args,
            None if process
                .arguments
                .iter()
                .any(|arg| arg.contains("[REDACTED]")) =>
            {
                return Err(
                    "raw terminal arguments unavailable after CLI argument redaction (fail-closed)"
                        .into(),
                );
            }
            None => process.arguments.clone(),
        };
    let canaries_secret_path = store_terminal_canary_file(
        state,
        c.terminal_id,
        &runtime,
        &launch_arguments,
        &profile.variables,
    )?;
    let effective = explicit_environment_v1(&profile.variables, &child_tmp)?;
    let expected = effective_environment_digest_v1(&effective)?;
    let spec = HostBootstrapSpec {
        protocol_version: unleash_process_host::FencingGate::PROTOCOL_VERSION,
        environment_mode: EnvironmentMode::ExplicitV1,
        expected_effective_environment_digest: expected,
        allocation_context_digest: record.context_digest,
        runtime_dir: runtime.clone(),
        host_id: c.host_id,
        process_id: c.process_id,
        terminal_id: Some(c.terminal_id),
        process_run_uuid: c.process_run_uuid,
        authority_generation: c.authority_generation,
        daemon_epoch: c.daemon_epoch,
        resource_fence: c.resource_fence,
        action_id: c.action_id,
        mission_id: Some(c.preparation.mission_id),
        owner_agent_id: None,
        worktree_id: None,
        cwd: process.cwd_canonical.clone().into(),
        program: process.program.clone(),
        arguments: launch_arguments,
        explicit_env: profile.variables,
        resource_kind: ResourceKind::Pty {
            rows: process.rows,
            cols: process.cols,
        },
        isolation_mode: HostIsolationMode::Standard,
        strict_spec: None,
        isolation_profile_kind: None,
        control_secret_path: secret_path.clone(),
        canaries_secret_path,
        max_segment_bytes: 65536,
        max_total_log_bytes: 1_048_576,
        max_volatile_bytes: 65536,
    };
    let bootstrap = runtime.join("bootstrap.json");
    unleash_platform::write_private_file_atomic(&bootstrap, &serde_json::to_vec(&spec)?)?;
    pre_spawn_guard.armed = false;
    Ok(HostLaunch {
        spec,
        secret,
        expected,
    })
}

fn spawn_registered_host(
    state: &Arc<DaemonRuntimeState>,
    launch: &HostLaunch,
) -> Result<unleash_platform::OsProcessIdentity, TerminalError> {
    let spec = &launch.spec;
    let c = spec;
    let bootstrap = spec.runtime_dir.join("bootstrap.json");
    let executable = std::env::current_exe()?
        .parent()
        .ok_or("daemon executable has no directory")?
        .join("unleash-process-host");
    let mut child = state
        .terminal_host_launcher
        .spawn(&executable, &bootstrap)?;
    let host_identity = match unleash_platform::inspect_process_identity(child.id()) {
        Ok(identity) => identity,
        Err(error) => {
            if let Ok(Some(status)) = child.try_wait() {
                let first_line =
                    crate::terminal_host_launcher::read_host_stderr_first_line(&spec.runtime_dir);
                tracing::warn!(
                    host_id = %c.host_id,
                    pid = child.id(),
                    status = %status,
                    diagnostic = first_line.as_deref().unwrap_or(""),
                    "unleash-process-host exited before identity inspection"
                );
                return Err(host_early_exit_error(status, first_line.as_deref()));
            }
            return Err(error.into());
        }
    };
    {
        let mut children = state
            .terminal_children
            .lock()
            .map_err(|_| "terminal child registry poisoned")?;
        children.retain_mut(|child| child.try_wait().ok().flatten().is_none());
        children.push(child);
        crate::executors::RendezvousExecutorController::upsert_registration(
            &state.rendezvous_dir,
            crate::executors::ExecutorRegistration {
                executor_id: c.host_id.to_string(),
                data_root: state.store.config().data_root.clone(),
                pid: Some(host_identity.pid),
                boot_identity: Some(host_identity.boot_identity.as_str().into()),
                start_identity: Some(host_identity.start_identity.as_str().into()),
                os_identity: Some(host_identity.clone()),
                state: crate::executors::ExecutorState::Active,
            },
        )?;
    }
    Ok(host_identity)
}

const MAX_RETAINED_REAPED_TERMINAL_EXITS: usize = 64;

static REAPED_TERMINAL_EXITS: OnceLock<Mutex<VecDeque<(u32, std::process::ExitStatus)>>> =
    OnceLock::new();

fn reaped_terminal_exits() -> &'static Mutex<VecDeque<(u32, std::process::ExitStatus)>> {
    REAPED_TERMINAL_EXITS.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn record_reaped_terminal_exit(pid: u32, status: std::process::ExitStatus) {
    let mut ring = reaped_terminal_exits()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    ring.retain(|(existing_pid, _)| *existing_pid != pid);
    while ring.len() >= MAX_RETAINED_REAPED_TERMINAL_EXITS {
        let _ = ring.pop_front();
    }
    ring.push_back((pid, status));
}

fn take_reaped_terminal_exit(pid: u32) -> Option<std::process::ExitStatus> {
    let mut ring = reaped_terminal_exits()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let idx = ring
        .iter()
        .position(|(existing_pid, _)| *existing_pid == pid)?;
    ring.remove(idx).map(|(_, status)| status)
}

/// Moissonne sans bloquer tout enfant `unleash-process-host` déjà terminé afin d'éviter
/// tout processus `<defunct>` pendant la vie du daemon (`F-RES-03`), tout en conservant son
/// [`std::process::ExitStatus`] borné pour `try_wait_spawned_host`.
pub(crate) fn reap_exited_terminal_children(state: &DaemonRuntimeState) -> usize {
    let mut children = state
        .terminal_children
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut reaped = 0_usize;
    let mut i = 0_usize;
    while i < children.len() {
        let exited = children
            .get_mut(i)
            .and_then(|child| child.try_wait().ok().flatten());
        if let Some(status) = exited {
            let mut child = children.swap_remove(i);
            let pid = child.id();
            let _ = child.wait();
            record_reaped_terminal_exit(pid, status);
            tracing::debug!(pid, %status, "Processus hôte terminal moissonné");
            reaped = reaped.saturating_add(1);
        } else {
            i = i.saturating_add(1);
        }
    }
    reaped
}

pub(crate) fn try_wait_spawned_host(
    state: &DaemonRuntimeState,
    pid: u32,
) -> Result<Option<std::process::ExitStatus>, TerminalError> {
    let mut children = state
        .terminal_children
        .lock()
        .map_err(|_| "terminal child registry poisoned")?;
    if let Some(index) = children.iter().position(|child| child.id() == pid) {
        let Some(status) = children
            .get_mut(index)
            .and_then(|child| child.try_wait().ok().flatten())
        else {
            return Ok(None);
        };
        let _ = children.swap_remove(index).wait();
        return Ok(Some(status));
    }
    drop(children);
    Ok(take_reaped_terminal_exit(pid))
}

fn host_early_exit_error(
    status: std::process::ExitStatus,
    diagnostic: Option<&str>,
) -> TerminalError {
    match diagnostic {
        Some(line) => format!("unleash-process-host exited before ready ({status}): {line}").into(),
        None => format!("unleash-process-host exited before ready ({status})").into(),
    }
}

fn connect_spawned_host(
    state: &DaemonRuntimeState,
    record: &unleash_store::TerminalAllocationRecord,
    launch: &HostLaunch,
    expected_host: &unleash_platform::OsProcessIdentity,
) -> Result<HostClient, TerminalError> {
    let c = &record.context;
    let process = &c.preparation.process_spec;
    let runtime = &launch.spec.runtime_dir;
    let spec = &launch.spec;
    let expected = launch.expected;
    let deadline =
        std::time::Instant::now() + std::time::Duration::from_millis(process.readiness_timeout_ms);
    let client = loop {
        // A listener is reserved before child launch. Only the durable post-launch
        // manifest makes the control channel ready; short commands may already be Exited.
        let connected = HostManifest::load_private(&runtime.join(HOST_MANIFEST_FILENAME)).and_then(
            |manifest| {
                if !matches!(
                    manifest.launch_state,
                    unleash_process_host::HostLaunchState::Running
                        | unleash_process_host::HostLaunchState::Exited { .. }
                ) {
                    return Err(ProcessHostError::TerminalUnavailable {
                        reason: "process-host preparation is not complete".into(),
                    });
                }
                HostClient::connect(
                    &runtime.join(HOST_SOCKET_FILENAME),
                    c.process_run_uuid,
                    c.authority_generation,
                    c.daemon_epoch,
                    c.resource_fence,
                )
            },
        );
        match connected {
            Ok(client) => break client,
            Err(error) => {
                if let Some(status) = try_wait_spawned_host(state, expected_host.pid)? {
                    let first_line =
                        crate::terminal_host_launcher::read_host_stderr_first_line(runtime);
                    tracing::warn!(
                        host_id = %c.host_id,
                        pid = expected_host.pid,
                        status = %status,
                        diagnostic = first_line.as_deref().unwrap_or(""),
                        "unleash-process-host exited before control socket became ready"
                    );
                    return Err(host_early_exit_error(status, first_line.as_deref()));
                }
                if std::time::Instant::now() < deadline {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                } else {
                    return Err(error.into());
                }
            }
        }
    };
    client.verify_owned_peer(expected_host)?;
    let before = HostManifest::load_private(&runtime.join(HOST_MANIFEST_FILENAME))?;
    if before.allocation_context_digest != record.context_digest
        || before.effective_environment_digest != expected
        || before.action_id != c.action_id
        || before.host_id != c.host_id
        || before.process_id != c.process_id
        || before.process_run_uuid != c.process_run_uuid
        || before.command_digest != spec.compute_command_digest()?
    {
        return Err("host manifest does not match launch".into());
    }
    Ok(client)
}

fn acknowledge_spawned_host(
    state: &Arc<DaemonRuntimeState>,
    record: &unleash_store::TerminalAllocationRecord,
    launch: &HostLaunch,
    client: &mut HostClient,
) -> Result<unleash_platform::OsProcessIdentity, TerminalError> {
    let c = &record.context;
    let secret = &launch.secret;
    let expected = launch.expected;
    let header = client.make_header(
        state.store.config().id_generator.new_command_id(),
        c.action_id,
        record.payload_digest(),
    );
    let HostResponse::HandshakeAck {
        os_identity,
        effective_environment_digest,
        allocation_context_digest,
        ..
    } = client.call(&HostRequest::Handshake {
        header,
        current_secret: secret.expose_secret().into(),
        rotate_to_secret: None,
        require_higher_epoch: false,
    })?
    else {
        return Err("host did not acknowledge launch".into());
    };
    if effective_environment_digest != expected
        || allocation_context_digest != record.context_digest
        || os_identity.owner_uid != unleash_platform::effective_uid()
    {
        return Err("host applied proof differs".into());
    }
    Ok(os_identity)
}

fn observe_spawned_host(
    state: &Arc<DaemonRuntimeState>,
    record: &unleash_store::TerminalAllocationRecord,
    dispatch: unleash_domain::DispatchId,
    launch: &HostLaunch,
    expected_host: &unleash_platform::OsProcessIdentity,
) -> Result<unleash_store::terminal_allocations::TerminalLaunchObservation, TerminalError> {
    let c = &record.context;
    let runtime = &launch.spec.runtime_dir;
    let secret = &launch.secret;
    let expected = launch.expected;
    let mut client = connect_spawned_host(state, record, launch, expected_host)?;
    let os_identity = acknowledge_spawned_host(state, record, launch, &mut client)?;
    client.verify_owned_peer(expected_host)?;
    let header = client.make_header(
        state.store.config().id_generator.new_command_id(),
        c.action_id,
        record.payload_digest(),
    );
    let HostResponse::ReconcileState {
        exit_status,
        durable_log_seq,
        last_confirmed_input_seq,
        unknown_input_seqs,
        ..
    } = client.call(&HostRequest::Reconcile {
        header,
        secret: secret.expose_secret().into(),
    })?
    else {
        return Err("host launch observation unavailable".into());
    };
    let manifest = HostManifest::load_private(&runtime.join(HOST_MANIFEST_FILENAME))?;
    if last_confirmed_input_seq != 0
        || !unknown_input_seqs.is_empty()
        || manifest.last_confirmed_input_seq != last_confirmed_input_seq
        || manifest.in_flight_input_seq.is_some()
    {
        return Err("new terminal has no qualified initial native input state".into());
    }
    let observation = unleash_store::terminal_allocations::TerminalLaunchObservation {
        terminal_id: c.terminal_id,
        action_id: c.action_id,
        dispatch_id: dispatch,
        context_digest: record.context_digest,
        host_id: c.host_id,
        process_run_uuid: c.process_run_uuid,
        pid: os_identity.pid,
        pgid: os_identity.pgid,
        owner_uid: os_identity.owner_uid,
        boot_identity: os_identity.boot_identity.as_str().into(),
        start_identity: os_identity.start_identity.as_str().into(),
        identity_backend: match os_identity.backend {
            unleash_platform::IdentityBackend::MacosProcPidinfo => "macos_proc_pidinfo",
            unleash_platform::IdentityBackend::LinuxProcfs => "linux_procfs",
            _ => return Err("terminal OS identity backend is not qualified".into()),
        }
        .into(),
        manifest_digest: unleash_protocol::canonical_sha256(&manifest)?,
        effective_environment_digest: expected,
        durable_log_seq,
        input_state: Some(unleash_store::terminal_allocations::terminal_acquisition_query::TerminalObservedInputState {
            last_confirmed_input_seq,
            unknown_input_seqs,
        }),
        observed_at_ms: state.store.config().clock.now_ms(),
        exit_code: exit_status.and_then(|s| s.exit_code),
        exit_signal: exit_status.and_then(|s| s.exit_signal),
        exited: exit_status.is_some(),
    };
    Ok(observation)
}

fn publish_launch_observation(
    state: &Arc<DaemonRuntimeState>,
    observation: &unleash_store::terminal_allocations::TerminalLaunchObservation,
) -> Result<(), TerminalError> {
    let terminal = observation.terminal_id;
    let dispatch = observation.dispatch_id;
    let bytes = unleash_protocol::canonicalize_to_vec(observation)?;
    let digest = unleash_protocol::canonical_sha256(observation)?;
    let object = state.store.prepare_object(PrepareObjectRequest {
        object_hash: digest,
        byte_length: bytes.len() as u64,
        media_type: "application/json".into(),
        owner_kind: "terminal_launch_observation".into(),
        owner_id: terminal.to_string(),
    })?;
    state.store.write_prepared_object_bytes(&object, &bytes)?;
    state
        .store
        .publish_object_reference(PublishObjectReferenceRequest {
            pin_id: object.pin_id,
            object_hash: digest,
            object_generation: object.object_generation,
            owner_kind: "terminal_launch_observation".into(),
            owner_id: terminal.to_string(),
            source_field: dispatch.to_string(),
        })?;
    Ok(())
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PtyDimensions {
    rows: u16,
    cols: u16,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ProcessReadiness {
    kind: String,
    timeout_ms: u64,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct NewTerminalPayload {
    mission_id: unleash_domain::MissionId,
    invocation_id: Option<unleash_domain::InvocationId>,
    purpose_key: String,
    reuse_policy: String,
    scope_id: String,
    scope_revision: unleash_domain::Revision,
    worktree_id: Option<unleash_domain::WorktreeId>,
    cwd: String,
    program: String,
    arguments: Vec<String>,
    environment_profile_id: String,
    pty: PtyDimensions,
    readiness: ProcessReadiness,
}

fn resolve_terminal_cwd_and_program(
    primary_root_path: Option<String>,
    requested_cwd: &str,
    program_path: &str,
) -> Result<String, unleash_store::StoreError> {
    let invalid = || unleash_store::StoreError::InvalidArgument {
        reason: None,
        message: "Terminal request or configuration invalid".into(),
    };
    let root = std::path::PathBuf::from(primary_root_path.ok_or_else(invalid)?);
    let relative = std::path::Path::new(requested_cwd);
    if relative.as_os_str().is_empty()
        || relative.components().any(|c| {
            !matches!(
                c,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        })
    {
        return Err(invalid());
    }
    let canonical_root = root.canonicalize().map_err(|_| invalid())?;
    let cwd = root.join(relative).canonicalize().map_err(|_| invalid())?;
    if root != canonical_root
        || !cwd.starts_with(&canonical_root)
        || cwd != root.join(relative)
        || !cwd.is_dir()
    {
        return Err(invalid());
    }
    let program = std::path::Path::new(program_path);
    if program_path.is_empty()
        || program_path.contains('\0')
        || !program.is_absolute()
        || program
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(invalid());
    }
    let unavailable = || unleash_store::StoreError::CapabilityDenied {
        reason: unleash_protocol::ReasonCode::ToolUnavailable,
        message: "Requested terminal program is unavailable".into(),
    };
    let metadata = match std::fs::metadata(program) {
        Ok(metadata) => metadata,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
            ) =>
        {
            return Err(unavailable());
        }
        Err(_) => return Err(invalid()),
    };
    if !metadata.is_file() || metadata.permissions().mode() & 0o6000 != 0 {
        return Err(invalid());
    }
    if metadata.permissions().mode() & 0o111 == 0 {
        return Err(unavailable());
    }
    cwd.to_str().ok_or_else(invalid).map(str::to_owned)
}

fn ensure_daemon_ready_for_terminal(
    store: &unleash_store::UnleashStore,
) -> Result<(), unleash_store::StoreError> {
    let invalid = || unleash_store::StoreError::InvalidArgument {
        reason: None,
        message: "Terminal request or configuration invalid".into(),
    };
    if store
        .config()
        .clock_uncertain
        .load(std::sync::atomic::Ordering::Acquire)
    {
        return Err(invalid());
    }
    let daemon_ready = store.read_snapshot(|conn, _| {
        use rusqlite::OptionalExtension;
        let mode: Option<String> = conn
            .query_row(
                "SELECT mode FROM daemon_state WHERE singleton = 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        Ok(mode.as_deref() == Some("ready"))
    })?;
    if !daemon_ready {
        return Err(invalid());
    }
    Ok(())
}

fn prepare_new_terminal_allocation_blocking(
    store: &unleash_store::UnleashStore,
    terminal: unleash_domain::TerminalId,
    project: unleash_domain::ProjectId,
    actor: &unleash_domain::ActorId,
    envelope: &CommandEnvelope,
) -> Result<(bool, unleash_store::TerminalAllocationPreparation), unleash_store::StoreError> {
    use unleash_store::TerminalAllocationPreparation;
    use unleash_store::terminal_allocations::{
        NormalizedTerminalProcessSpec, TerminalAllocationScope, TerminalEnvironmentRef,
    };
    let invalid = || unleash_store::StoreError::InvalidArgument {
        reason: None,
        message: "Terminal request or configuration invalid".into(),
    };
    if store
        .inspect_command_receipt(actor, envelope.command_id)
        .is_ok()
    {
        return store
            .inspect_terminal_allocation_snapshot(terminal)?
            .value
            .map(|r| (true, r.context.preparation))
            .ok_or_else(invalid);
    }
    ensure_daemon_ready_for_terminal(store)?;
    let raw: NewTerminalPayload =
        serde_json::from_value(serde_json::Value::Object(envelope.payload.clone()))
            .map_err(|_| invalid())?;
    if raw.invocation_id.is_some()
        || raw.worktree_id.is_some()
        || raw.reuse_policy != "reuse_compatible"
        || raw.scope_id != project.to_string()
        || raw.readiness.kind != "process_started"
        || raw.arguments.len() > 128
        || raw.arguments.iter().map(String::len).sum::<usize>() > 65536
        || raw.arguments.iter().any(|a| a.contains('\0'))
    {
        return Err(invalid());
    }
    let configured = store.terminal_runtime_settings()?;
    let environment = configured
        .profiles
        .iter()
        .find(|p| p.profile_id == raw.environment_profile_id)
        .ok_or_else(invalid)?;
    let scope = store.get_project(project)?;
    if scope.revision != raw.scope_revision {
        return Err(invalid());
    }
    let mission_revision = store.read_snapshot(|conn, _| {
        use rusqlite::OptionalExtension;
        conn.query_row(
            "SELECT m.revision FROM missions m JOIN principals p ON p.principal_id=m.owner_user_id WHERE m.mission_id=?1 AND m.project_id=?2 AND m.owner_kind='user' AND m.state IN ('ready','active') AND p.actor_id=?3 AND p.principal_kind='user' AND p.state='active'",
            rusqlite::params![raw.mission_id.to_string(), project.to_string(), actor.as_str()],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
        .ok_or_else(invalid)
    })?;
    let cwd_canonical =
        resolve_terminal_cwd_and_program(scope.primary_root_path, &raw.cwd, &raw.program)?;
    Ok((
        false,
        TerminalAllocationPreparation {
            mission_id: raw.mission_id,
            mission_revision: unleash_domain::Revision::new(
                u64::try_from(mission_revision).map_err(|_| invalid())?,
            ),
            scope: TerminalAllocationScope::ProjectConfiguration {
                project_id: project,
                revision: scope.revision,
            },
            purpose_key: raw.purpose_key,
            process_spec: NormalizedTerminalProcessSpec {
                program: raw.program,
                arguments: raw.arguments,
                requested_cwd: raw.cwd,
                cwd_canonical,
                environment: TerminalEnvironmentRef {
                    profile_id: environment.profile_id.clone(),
                    version: environment.version,
                    digest: environment.digest()?,
                },
                rows: raw.pty.rows,
                cols: raw.pty.cols,
                readiness_timeout_ms: raw.readiness.timeout_ms,
            },
            auxiliary: configured.pools(),
            lease_ttl_ms: configured.lease_ttl_ms,
        },
    ))
}

pub(crate) async fn prepare_acquisition(
    state: &Arc<DaemonRuntimeState>,
    session: &crate::auth::AuthenticatedSession,
    command: CommandEnvelope,
) -> Result<unleash_store::CommitCommandRequest, IpcError> {
    use unleash_store::{CallerAuthority, CallerRole, CommandMutation};
    let bad = || {
        IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "Terminal request or configured scope is inadmissible",
            RetryClass::Never,
        )
        .with_command_id(command.command_id)
    };
    if !matches!(
        session.client_kind,
        unleash_protocol::ClientKind::Cli
            | unleash_protocol::ClientKind::Tui
            | unleash_protocol::ClientKind::Gui
    ) {
        return Err(bad());
    }
    let project = command.project_id.ok_or_else(bad)?;
    if ["terminal_id", "process_run_uuid", "control_mode"]
        .iter()
        .any(|key| command.payload.contains_key(*key))
    {
        return prepare_registered_acquisition(session, command);
    }
    let terminal = unleash_domain::TerminalId::from_uuid(command.aggregate_id);
    let store = state.store.clone();
    let actor = session.actor_id.clone();
    let envelope = command.clone();
    let (is_replay, preparation) = tokio::task::spawn_blocking(move || {
        prepare_new_terminal_allocation_blocking(&store, terminal, project, &actor, &envelope)
    })
    .await
    .map_err(|_| bad())?
    .map_err(|e| crate::error::store_error_to_ipc_error(&e, Some(command.command_id)))?;
    if !is_replay {
        // Store-generated host UUIDs have the same canonical width. Qualify the exact
        // address budget before any allocation, receipt, lease or launch is admitted,
        // without drawing or reserving another identifier.
        validate_terminal_host_address(
            &state.store.config().data_root,
            unleash_domain::HostId::from_u128(0),
        )
        .map_err(|error| error.to_ipc_error(Some(command.command_id)))?;
        let canaries = crate::guard_runtime::active_terminal_canary_strings(state);
        unleash_store::terminal_allocations::register_ephemeral_arg_redaction_canaries(
            terminal, canaries,
        );
        crate::guard_runtime::store_raw_terminal_arguments(
            state,
            terminal,
            preparation.process_spec.arguments.clone(),
        );
    }
    Ok(unleash_store::CommitCommandRequest {
        actor_id: session.actor_id.clone(),
        envelope: command,
        target_aggregate: unleash_store::AggregateKind::TerminalAllocation,
        operation_id: None,
        receipt_state: unleash_protocol::ReceiptState::Accepted,
        result_ref: None,
        retention_days_override: None,
        fence_assertion: None,
        mutation: CommandMutation::PrepareTerminalAllocation {
            terminal_id: terminal,
            caller: CallerAuthority {
                actor_id: session.actor_id.clone(),
                role: CallerRole::PolicyAdmin,
            },
            preparation,
        },
        events: vec![],
        capacity_reservations: vec![],
        budget_reservations: vec![],
    })
}

fn prepare_registered_acquisition(
    session: &crate::auth::AuthenticatedSession,
    command: CommandEnvelope,
) -> Result<unleash_store::CommitCommandRequest, IpcError> {
    use unleash_store::CommandMutation;
    let bad = || {
        IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "Terminal request or configured scope is inadmissible",
            RetryClass::Never,
        )
        .with_command_id(command.command_id)
    };
    let request: unleash_store::terminal_allocations::RegisteredTerminalControl =
        serde_json::from_value(serde_json::Value::Object(command.payload.clone()))
            .map_err(|_| bad())?;
    if request.terminal_id.as_uuid() != command.aggregate_id {
        return Err(bad());
    }
    Ok(unleash_store::CommitCommandRequest {
        actor_id: session.actor_id.clone(),
        envelope: command,
        target_aggregate: unleash_store::AggregateKind::TerminalControl,
        operation_id: None,
        receipt_state: unleash_protocol::ReceiptState::Accepted,
        result_ref: None,
        retention_days_override: None,
        fence_assertion: None,
        mutation: CommandMutation::PrepareTerminalControl {
            caller: CallerAuthority {
                actor_id: session.actor_id.clone(),
                role: CallerRole::PolicyAdmin,
            },
            request,
        },
        events: vec![],
        capacity_reservations: vec![],
        budget_reservations: vec![],
    })
}

use std::sync::Arc;
use unleash_protocol::{CommandEnvelope, ErrorCode, IpcError, ReasonCode, RetryClass};
use unleash_store::terminal_allocations::{PreparedTerminalEnvironment, TerminalRuntimeSettings};

fn invalid(command: &CommandEnvelope) -> IpcError {
    IpcError::new(
        ErrorCode::InvalidArgument,
        None,
        "Invalid terminal runtime configuration",
        RetryClass::Never,
    )
    .with_command_id(command.command_id)
}

pub(crate) async fn prepare_configuration_objects(
    state: &Arc<DaemonRuntimeState>,
    actor: &unleash_domain::ActorId,
    command: &CommandEnvelope,
) -> Result<Option<Vec<PreparedTerminalEnvironment>>, IpcError> {
    if command.command_type != "SetSettings" {
        return Ok(None);
    }
    let Some(raw) = command
        .payload
        .get("patch")
        .and_then(|v| v.get("terminal_runtime"))
    else {
        return Ok(None);
    };
    if command.project_id.is_some()
        || command.aggregate_id != state.authority_generation.as_uuid()
        || command
            .payload
            .get("scope_kind")
            .and_then(serde_json::Value::as_str)
            != Some("user")
        || command
            .payload
            .get("scope_id")
            .and_then(serde_json::Value::as_str)
            != Some("default")
    {
        return Err(invalid(command));
    }
    let config: TerminalRuntimeSettings =
        serde_json::from_value(raw.clone()).map_err(|_| invalid(command))?;
    config.validate().map_err(|_| invalid(command))?;
    let store = state.store.clone();
    let expected = command.expected_revision;
    let id = command.command_id;
    let actor = actor.clone();
    tokio::task::spawn_blocking(move || {
        // A known command is resolved by CommitCommand's exact digest/idempotence check.
        // Neither a stale CAS nor a changed payload may publish objects before that check.
        if store.inspect_command_receipt(&actor, id).is_ok() {
            return Ok(None);
        }
        let current = store.read_settings(unleash_store::SettingsScopeKind::User, "default")?;
        if current.revision != expected {
            return Err(unleash_store::StoreError::RevisionConflict {
                current_revision: current.revision,
                expected_revision: expected,
                command_id: Some(id),
            });
        }
        if let Some(old) = current.extra_typed.get("terminal_runtime") {
            let old: TerminalRuntimeSettings = serde_json::from_value(old.clone())?;
            for profile in &config.profiles {
                if let Some(prior) = old
                    .profiles
                    .iter()
                    .find(|p| p.profile_id == profile.profile_id)
                    && (profile.version < prior.version
                        || (profile.version == prior.version && profile != prior))
                {
                    return Err(unleash_store::StoreError::InvalidArgument {
                        reason: None,
                        message: "terminal profile version is immutable".into(),
                    });
                }
            }
        }
        let prepared = config
            .profiles
            .iter()
            .map(|profile| store.prepare_terminal_environment(profile, id))
            .collect::<Result<Vec<_>, _>>()?;
        Ok::<_, unleash_store::StoreError>(Some(prepared))
    })
    .await
    .map_err(|_| invalid(command))?
    .map_err(|e| crate::error::store_error_to_ipc_error(&e, Some(id)))
}

#[cfg(test)]
mod track_b_point4_tests {
    use super::*;
    use serde_json::json;
    use unleash_domain::{
        ActionId, ActorId, CommandId, DaemonInstanceId, MissionId, ProjectId, RequestId, Revision,
        TerminalId,
    };
    use unleash_protocol::{CommandEnvelope, ProtocolVersion, ReceiptState};
    use unleash_store::{
        AggregateKind, CommandMutation, CommitCommandRequest, ExecutionPoolParams,
        NormalizedTerminalProcessSpec, SettingsPatch, SettingsScopeKind, StoreConfig,
        TerminalAllocationPreparation, TerminalAllocationScope, TerminalEnvironmentRef,
        UnleashStore, WriteCriticality,
    };

    fn ensure_point4_runtime_settings(store: &UnleashStore) -> TerminalRuntimeSettings {
        let runtime: TerminalRuntimeSettings = serde_json::from_value(json!({
            "schema_version": 1,
            "profiles": [{"profile_id": "p4-prof", "version": 1, "variables": {"LANG": "C"}}],
            "max_hosts": 2,
            "max_processes": 2,
            "max_ptys": 2,
            "lease_ttl_ms": 60_000
        }))
        .unwrap();
        let actor = ActorId::new("uid:p4-alice").unwrap();
        let authority = store.active_authority_generation().unwrap();
        let cur_settings = store
            .read_settings(SettingsScopeKind::User, "default")
            .unwrap();
        if cur_settings.revision == Revision::INITIAL {
            let cmd_set = CommandId::from_u128(0x9040_fe01);
            let prepared = runtime
                .profiles
                .iter()
                .map(|p| store.prepare_terminal_environment(p, cmd_set).unwrap())
                .collect::<Vec<_>>();
            let patch = SettingsPatch {
                extra_typed: Some(
                    json!({"terminal_runtime": runtime, "__terminal_prepared": prepared})
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
                ..SettingsPatch::default()
            };
            store
                .commit_command(CommitCommandRequest {
                    actor_id: actor.clone(),
                    envelope: CommandEnvelope {
                        protocol_version: ProtocolVersion,
                        request_id: RequestId::from_u128(0x9040_fe01),
                        command_id: cmd_set,
                        authority_generation: authority,
                        actor_ref: None,
                        project_id: None,
                        aggregate_id: authority.as_uuid(),
                        expected_revision: Revision::INITIAL,
                        command_type: "SetSettings".into(),
                        payload: json!({
                            "scope_kind": "user",
                            "scope_id": "default",
                            "patch": {"terminal_runtime": runtime}
                        })
                        .as_object()
                        .unwrap()
                        .clone(),
                    },
                    target_aggregate: AggregateKind::Settings,
                    operation_id: None,
                    receipt_state: ReceiptState::Accepted,
                    result_ref: None,
                    retention_days_override: None,
                    fence_assertion: None,
                    mutation: CommandMutation::SetSettings {
                        scope_kind: SettingsScopeKind::User,
                        scope_id: "default".into(),
                        caller: CallerAuthority {
                            actor_id: actor,
                            role: CallerRole::PolicyAdmin,
                        },
                        patch,
                    },
                    events: vec![],
                    capacity_reservations: vec![],
                    budget_reservations: vec![],
                })
                .unwrap();
        }
        runtime
    }

    fn commit_authorizing_phase(
        store: &UnleashStore,
        record: &unleash_store::TerminalAllocationRecord,
    ) {
        let c = &record.context;
        let TerminalAllocationScope::ProjectConfiguration {
            project_id,
            revision,
        } = c.preparation.scope;
        let fence = unleash_domain::LineageFence::new(
            c.authority_generation,
            c.daemon_epoch,
            unleash_domain::Fence::new(0),
        );
        let manifest = json!({
            "action_id": c.action_id,
            "subject": {
                "kind": "control_plane",
                "principal_id": c.principal_id,
                "cause_ref": format!("receipt:{}", c.receipt_id),
                "invocation_id": null,
                "attempt_id": null,
                "replay_worker_id": null,
                "agent_id": null,
                "mission_id": null,
                "role_version": null
            },
            "project_id": project_id,
            "verb": unleash_store::TERMINAL_ALLOCATION_VERB,
            "resource_refs": record.resource_refs(),
            "payload_digest": record.payload_digest(),
            "reconcile_strategy": "observe_then_decide",
            "effects_class": "process_exec",
            "scope_revision": revision,
            "policy_revision": c.policy_revision,
            "lineage_fence": fence,
            "action_deadline": c.lease_expires_at,
            "isolation_requirements": {"mode": "standard", "require_process_confinement": false, "required_capabilities": []},
            "secret_refs": [],
            "provenance": {"origin": "engine_internal"}
        })
        .as_object()
        .unwrap()
        .clone();
        store
            .commit_broker_phase(unleash_store::BrokerPhaseRequest {
                authority_generation: c.authority_generation,
                expected_revision: Revision::INITIAL,
                evaluation: unleash_store::BrokerEvaluation {
                    evaluation_id: unleash_domain::AuthorizationEvaluationId::from_uuid(
                        c.action_id.as_uuid(),
                    ),
                    previous_evaluation_id: None,
                },
                phase: unleash_store::BrokerPhase::Authorizing {
                    intent: unleash_store::BrokerIntent {
                        action_id: c.action_id,
                        origin: unleash_domain::ActionOrigin::ControlPlane {
                            control_principal_id: c.principal_id.clone(),
                        },
                        principal_id: c.principal_id.clone(),
                        cause: unleash_store::BrokerCause::CommandReceipt {
                            receipt_id: c.receipt_id,
                        },
                        project_id: Some(project_id),
                        payload_digest: record.payload_digest(),
                        scope_revision: revision,
                        policy_revision: c.policy_revision,
                        lineage_fence: fence,
                        action_deadline: c.lease_expires_at,
                        reconcile_strategy: unleash_domain::ReconcileStrategy::ObserveThenDecide,
                        intent_digest: unleash_protocol::canonical_sha256(&manifest).unwrap(),
                        manifest,
                    },
                },
            })
            .unwrap();
    }

    fn prepare_fixture_allocation(
        store: &Arc<UnleashStore>,
        root: &std::path::Path,
        terminal_id: TerminalId,
        purpose: &str,
        cmd_seed: u128,
    ) -> ActionId {
        let project = ProjectId::from_u128(0x9040_0001);
        let mission = MissionId::from_u128(0x9040_0002);
        let runtime = ensure_point4_runtime_settings(store);
        let actor = ActorId::new("uid:p4-alice").unwrap();
        let authority = store.active_authority_generation().unwrap();
        let prof = runtime.profiles.first().unwrap();
        let prep = TerminalAllocationPreparation {
            mission_id: mission,
            mission_revision: Revision::new(1),
            scope: TerminalAllocationScope::ProjectConfiguration {
                project_id: project,
                revision: Revision::new(2),
            },
            purpose_key: purpose.to_owned(),
            process_spec: NormalizedTerminalProcessSpec {
                program: "/bin/true".to_owned(),
                arguments: vec!["--ok".to_owned()],
                requested_cwd: ".".to_owned(),
                cwd_canonical: root.canonicalize().unwrap().to_str().unwrap().to_owned(),
                environment: TerminalEnvironmentRef {
                    profile_id: prof.profile_id.clone(),
                    version: prof.version,
                    digest: prof.digest().unwrap(),
                },
                rows: 24,
                cols: 80,
                readiness_timeout_ms: 10_000,
            },
            auxiliary: runtime.pools(),
            lease_ttl_ms: runtime.lease_ttl_ms,
        };
        store
            .commit_command(CommitCommandRequest {
                actor_id: actor.clone(),
                envelope: CommandEnvelope {
                    protocol_version: ProtocolVersion,
                    request_id: RequestId::from_u128(cmd_seed),
                    command_id: CommandId::from_u128(cmd_seed),
                    authority_generation: authority,
                    actor_ref: Some(actor.to_string()),
                    project_id: Some(project),
                    aggregate_id: terminal_id.as_uuid(),
                    expected_revision: Revision::INITIAL,
                    command_type: "AcquireTerminal".to_owned(),
                    payload: prep.command_payload().as_object().unwrap().clone(),
                },
                target_aggregate: AggregateKind::TerminalAllocation,
                operation_id: None,
                receipt_state: ReceiptState::Completed,
                result_ref: None,
                retention_days_override: None,
                fence_assertion: None,
                mutation: CommandMutation::PrepareTerminalAllocation {
                    caller: CallerAuthority {
                        actor_id: actor,
                        role: CallerRole::PolicyAdmin,
                    },
                    terminal_id,
                    preparation: prep,
                },
                events: vec![],
                capacity_reservations: vec![],
                budget_reservations: vec![],
            })
            .unwrap();
        let record = store
            .inspect_terminal_allocation_snapshot(terminal_id)
            .unwrap()
            .value
            .unwrap();
        commit_authorizing_phase(store, &record);
        record.context.action_id
    }

    fn open_point4_bench() -> (
        tempfile::TempDir,
        std::path::PathBuf,
        Arc<UnleashStore>,
        DaemonInstanceId,
    ) {
        let dir = unleash_testkit::local_test_dir("p4-secret-cleanup").unwrap();
        let proj_root = dir.path().join("project");
        std::fs::create_dir_all(&proj_root).unwrap();
        let mut cfg = StoreConfig::new(dir.path());
        cfg.boot_identity = unleash_platform::current_boot_identity()
            .unwrap()
            .as_str()
            .into();
        cfg.owner_uid = unleash_platform::effective_uid();
        let store = Arc::new(UnleashStore::open(cfg).unwrap());
        let daemon_id = DaemonInstanceId::from_u128(0x9040_DAEC);
        let (_, prev, ev) = crate::recovery::enter_recovering_and_emit_event(
            &store,
            &store.config().boot_identity,
            daemon_id,
        )
        .unwrap();
        crate::recovery::classify_and_finish_recovery(&store, prev, ev.event_id).unwrap();
        store
            .register_principal("p4-alice", "user", "uid:p4-alice")
            .unwrap();
        store
            .configure_execution_pool(ExecutionPoolParams::default())
            .unwrap();
        let saved_root = proj_root
            .canonicalize()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        store
            .execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
                tx.execute(
                    "INSERT INTO projects(project_id,name,state,revision,created_at_ms,primary_root_path)
                     VALUES(?1,'p4','active',2,?2,?3)",
                    rusqlite::params![
                        ProjectId::from_u128(0x9040_0001).to_string(),
                        now.as_i64(),
                        saved_root
                    ],
                )?;
                tx.execute(
                    "INSERT INTO missions(mission_id,project_id,owner_kind,owner_user_id,completion_policy,state,revision)
                     VALUES(?1,?2,'user','p4-alice','human','active',1)",
                    rusqlite::params![
                        MissionId::from_u128(0x9040_0002).to_string(),
                        ProjectId::from_u128(0x9040_0001).to_string()
                    ],
                )?;
                Ok(())
            })
            .unwrap();
        crate::guard_runtime::register_daemon_options(
            daemon_id,
            false,
            None,
            Vec::new(),
            Arc::new(unleash_platform::UnavailableOsKeyring::new("test")),
        );
        (dir, proj_root, store, daemon_id)
    }

    #[test]
    fn dispose_undispatched_approved_terminal_only_cleans_secrets_when_actually_disposed() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (dir, proj_root, store, daemon_id) = open_point4_bench();

        // 1. Already-dispatched allocation: `dispose_undispatched_terminal_allocation_by_action` returns Ok(None)
        //    so `canaries.secret` MUST be preserved for the running process-host!
        let dispatched_terminal = TerminalId::from_u128(0x9040_0010);
        let dispatched_action =
            prepare_fixture_allocation(&store, &proj_root, dispatched_terminal, "p4-dispatched", 1);
        let dispatched_record = store
            .inspect_terminal_allocation_snapshot(dispatched_terminal)
            .unwrap()
            .value
            .unwrap();
        store
            .record_action_dispatch(unleash_store::ActionDispatchInput {
                dispatch_id: unleash_domain::DispatchId::from_u128(0x9040_d001).to_string(),
                action_id: dispatched_action,
                ordinal: 1,
                adapter_id: "owned-fixture".into(),
                request_hash: dispatched_record.context_digest,
                provider_request_id: None,
                transport_state: "dispatched".into(),
                receipt_hash: None,
            })
            .unwrap();
        let dispatched_canary = dir.path().join("dispatched-canaries.secret");
        std::fs::write(&dispatched_canary, b"CANARY\n").unwrap();
        crate::guard_runtime::register_canary_file_for_daemon(
            daemon_id,
            dispatched_terminal,
            dispatched_canary.clone(),
        );

        let res_dispatched = rt.block_on(dispose_undispatched_action_and_cleanup_secrets(
            Arc::clone(&store),
            daemon_id,
            dispatched_action,
            "approved_terminal_execution_rejected_before_dispatch",
            true,
        ));
        assert_eq!(res_dispatched, None);
        assert!(
            dispatched_canary.exists(),
            "canaries.secret must NOT be removed when process-host dispatch already existed"
        );
        assert!(crate::guard_runtime::has_canary_file_for_daemon(
            daemon_id,
            dispatched_terminal
        ));

        // 2. Truly undispatched allocation: returns Ok(Some(tid)) and DOES remove `canaries.secret`.
        let undispatched_terminal = TerminalId::from_u128(0x9040_0020);
        let undispatched_action = prepare_fixture_allocation(
            &store,
            &proj_root,
            undispatched_terminal,
            "p4-undispatched",
            2,
        );
        let undispatched_canary = dir.path().join("undispatched-canaries.secret");
        std::fs::write(&undispatched_canary, b"CANARY\n").unwrap();
        crate::guard_runtime::register_canary_file_for_daemon(
            daemon_id,
            undispatched_terminal,
            undispatched_canary.clone(),
        );

        let res_undispatched = rt.block_on(dispose_undispatched_action_and_cleanup_secrets(
            Arc::clone(&store),
            daemon_id,
            undispatched_action,
            "approved_terminal_resume_rejected",
            true,
        ));
        assert_eq!(res_undispatched, Some(undispatched_terminal));
        assert!(!undispatched_canary.exists());
        assert!(!crate::guard_runtime::has_canary_file_for_daemon(
            daemon_id,
            undispatched_terminal
        ));

        crate::guard_runtime::cleanup_daemon_state(daemon_id);
    }

    #[test]
    fn t_resilience_f_res_03_reap_exited_terminal_children_clears_zombie_and_preserves_exit_status()
    {
        let dir = unleash_testkit::local_test_dir("f-res-03-zombie-reap").unwrap();
        let data_root = dir.path().join("data");
        let rdv_root = dir.path().join("rdv");
        std::fs::create_dir_all(&data_root).unwrap();
        std::fs::create_dir_all(&rdv_root).unwrap();
        let store = std::sync::Arc::new(
            unleash_store::UnleashStore::open(unleash_store::StoreConfig::new(&data_root)).unwrap(),
        );
        let daemon = store.daemon_state().unwrap();
        let config = crate::DaemonConfig::default();
        let (drain_started_tx, _) = tokio::sync::watch::channel(false);
        let (stop_tx, _) = tokio::sync::mpsc::channel(1);
        let state = std::sync::Arc::new(DaemonRuntimeState {
            rendezvous_dir: rdv_root.clone(),
            terminal_children: Mutex::new(Vec::new()),
            terminal_host_launcher: config.terminal_host_launcher,
            broker_activity: crate::broker_activity::BrokerActivity::new(),
            invocation_workers: crate::managed_workers::ManagedWorkers::default(),
            provider_service_hosts:
                crate::provider_service_evaluation::ManagedProviderServiceHosts::new(rdv_root),
            provider_transport:
                crate::provider_probe_generation_service::RemoteProbeEnvironment::default(),
            store: std::sync::Arc::clone(&store),
            worktree_inventories: crate::worktree_inventory::RetainedWorktreeInventories::default(),
            authority_generation: daemon.authority_generation,
            daemon_epoch: daemon.daemon_epoch,
            daemon_instance_id: daemon.daemon_instance_id,
            stream_id: daemon.stream_id,
            mode: std::sync::Arc::new(std::sync::RwLock::new(unleash_domain::DaemonMode::Ready)),
            browser_search_paths: unleash_browser::LocalInventorySearchPaths::default(),
            access: crate::ipc::SocketAccess::new(config.auth_verifier, 1),
            post_commit_hook: None,
            subscriptions: crate::subscriptions::SubscriptionHub::new(8),
            last_published_seq: std::sync::Arc::new(tokio::sync::Mutex::new(None)),
            subscriber_write_timeout: std::time::Duration::from_secs(2),
            in_flight_mutations: std::sync::Arc::new(tokio::sync::Semaphore::new(4)),
            drain_started_tx,
            stop_tx,
            supported_execution_versions: crate::config::ExecutionVersionsAvailability::default(),
            restore_activation_supported: true,
        });

        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "sleep 30"])
            .spawn()
            .expect("spawn child");
        let pid = child.id();
        child.kill().expect("SIGKILL child");
        state.terminal_children.lock().unwrap().push(child);

        // Wait briefly for kernel to mark killed child waitable, then reap.
        let mut reaped = 0;
        for _ in 0..50 {
            reaped = reap_exited_terminal_children(&state);
            if reaped > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(reaped, 1, "crashed terminal host child must be reaped");
        assert!(state.terminal_children.lock().unwrap().is_empty());

        // Subsequent `try_wait_spawned_host` still receives the preserved ExitStatus once.
        let status = try_wait_spawned_host(&state, pid)
            .expect("try_wait_spawned_host")
            .expect("exit status preserved after background reap");
        assert!(!status.success());
        assert_eq!(try_wait_spawned_host(&state, pid).unwrap(), None);
        drop(state);
        if let Ok(owned) = std::sync::Arc::try_unwrap(store) {
            let _ = owned.shutdown();
        }
    }
}

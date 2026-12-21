// SPDX-License-Identifier: Apache-2.0
//! Internal `RequestBackup` producer; no client supplies an action or destination.

use std::collections::BTreeSet;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::{Mutex as AsyncMutex, Notify, oneshot, watch};
use unleash_action_broker::{
    ActionBroker, ActionBrokerError, ActionExecutionFailure, ActionExecutionResult,
    ActionExecutorPort, ActionIntent, ActionProvenance, ActionSubject, AuthorityLayer,
    AuthorizationDecision, AuthorizationOutcome, BoxFuture, EffectiveAuthority, EffectsClass,
    HostIsolationProbe, IsolationMode, IsolationRequirements, NormalizedResourceRef,
    PlatformKeyringSecretStore, ResolvedSecret, ScopeKind, compute_effective_authority,
};
use unleash_domain::{
    BackupId, DaemonMode, DataLocality, DispatchId, ModelPolicy, ReconcileStrategy, TimestampMs,
};
use unleash_platform::UnavailableOsKeyring;
use unleash_protocol::{EventEnvelope, canonical_sha256};
use unleash_store::store::ScheduledBackupDeferralReason;
use unleash_store::{
    BackupBlockReason, BackupRequestRecord, BackupRetentionTier, ExecuteReservedBackupRequest,
    PolicyIsolationMode, PrepareBackupRequest, REQUEST_BACKUP_VERB, StoreError,
    policies_secrets::engaged_policy_digest,
};

use crate::broker_activity::BrokerActivityGuard;
use crate::broker_journal::SqliteBrokerJournal;
use crate::ipc::{DaemonRuntimeState, publish_committed_events_ordered};

const MAX_IDLE_POLL_INTERVAL: Duration = Duration::from_secs(60);
const MIN_SCHEDULER_SLEEP: Duration = Duration::from_millis(50);
const DEFERRED_RETRY_INTERVAL: Duration = Duration::from_secs(30);
const RECOVERING_WAIT_INTERVAL: Duration = Duration::from_secs(1);

/// Issue d'une évaluation de sauvegarde automatique périodique (`Q-12`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScheduledBackupTickOutcome {
    /// Le daemon est encore en reprise ou en arrêt ; évaluation ignorée sans écriture.
    SkippedMode(DaemonMode),
    /// Aucune échéance quotidienne ou hebdomadaire n'est encore atteinte.
    NotDue {
        /// Prochaine échéance planifiée en millisecondes UTC.
        next_due_at_ms: i64,
    },
    /// Sauvegarde automatique produite, vérifiée et soumise à rotation Q-12.
    Executed {
        /// Identifiant de la sauvegarde complétée.
        backup_id: BackupId,
        /// Palier retenu (`Daily` ou `Weekly`).
        tier: BackupRetentionTier,
        /// Horodatage de création durable.
        created_at_ms: TimestampMs,
        /// Répertoire publié contenant `db.sqlite` et `manifest.json`.
        destination_dir: PathBuf,
    },
    /// Sauvegarde due différée avec raison durable enregistrée (alerte + événement).
    Deferred {
        /// Palier dû différé.
        tier: BackupRetentionTier,
        /// Horodatage d'échéance.
        due_at_ms: i64,
        /// Motif durable de report.
        reason: ScheduledBackupDeferralReason,
    },
}

pub(crate) fn compute_scheduler_sleep(
    state: &DaemonRuntimeState,
    outcome: &Result<ScheduledBackupTickOutcome, StoreError>,
) -> Option<Duration> {
    match outcome {
        Ok(ScheduledBackupTickOutcome::NotDue { next_due_at_ms }) => {
            let now_ms = state.store.config().clock.now_ms().as_i64();
            let rem_ms = next_due_at_ms.saturating_sub(now_ms);
            if rem_ms <= 0 {
                Some(MIN_SCHEDULER_SLEEP)
            } else {
                let clamped = u64::try_from(rem_ms).unwrap_or(u64::MAX);
                Some(
                    Duration::from_millis(clamped)
                        .clamp(MIN_SCHEDULER_SLEEP, MAX_IDLE_POLL_INTERVAL),
                )
            }
        }
        Ok(ScheduledBackupTickOutcome::Executed { .. }) => Some(MAX_IDLE_POLL_INTERVAL),
        Ok(ScheduledBackupTickOutcome::Deferred { .. }) => Some(DEFERRED_RETRY_INTERVAL),
        Ok(ScheduledBackupTickOutcome::SkippedMode(DaemonMode::Recovering)) => {
            Some(RECOVERING_WAIT_INTERVAL)
        }
        Ok(ScheduledBackupTickOutcome::SkippedMode(_)) => None,
        Err(error) => {
            tracing::warn!(%error, "Évaluation sauvegarde automatique périodique en échec");
            Some(DEFERRED_RETRY_INTERVAL)
        }
    }
}

pub(crate) fn spawn_periodic_scheduler(
    weak_state: Weak<DaemonRuntimeState>,
    wake: Arc<Notify>,
    eval_lock: Arc<AsyncMutex<()>>,
    mut stop_rx: watch::Receiver<bool>,
    start_rx: oneshot::Receiver<Option<Duration>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let initial_sleep = tokio::select! {
            biased;
            res = stop_rx.wait_for(|&stopped| stopped) => {
                let _ = res;
                return;
            }
            res = start_rx => match res {
                Ok(sleep_opt) => sleep_opt,
                Err(_) => return,
            },
        };
        let Some(first_sleep) = initial_sleep else {
            return;
        };
        if !first_sleep.is_zero() {
            tokio::select! {
                biased;
                res = stop_rx.wait_for(|&stopped| stopped) => {
                    let _ = res;
                    return;
                }
                () = wake.notified() => {}
                () = tokio::time::sleep(first_sleep) => {}
            }
        }
        loop {
            if *stop_rx.borrow() {
                break;
            }
            let Some(state) = weak_state.upgrade() else {
                break;
            };
            let outcome = evaluate_scheduled_backup_tick(&state, &eval_lock).await;
            let Some(sleep_dur) = compute_scheduler_sleep(&state, &outcome) else {
                break;
            };
            drop(state);

            tokio::select! {
                biased;
                res = stop_rx.wait_for(|&stopped| stopped) => {
                    let _ = res;
                    break;
                }
                () = wake.notified() => {}
                () = tokio::time::sleep(sleep_dur) => {}
            }
        }
    })
}

pub(crate) async fn evaluate_scheduled_backup_tick(
    state: &Arc<DaemonRuntimeState>,
    eval_lock: &AsyncMutex<()>,
) -> Result<ScheduledBackupTickOutcome, StoreError> {
    let _guard = eval_lock.lock().await;
    let mem_mode = state.current_mode();
    if matches!(
        mem_mode,
        DaemonMode::Recovering | DaemonMode::Draining | DaemonMode::Stopped
    ) {
        return Ok(ScheduledBackupTickOutcome::SkippedMode(mem_mode));
    }
    let Some(activity) = state.broker_activity.admit() else {
        return Ok(ScheduledBackupTickOutcome::SkippedMode(
            DaemonMode::Draining,
        ));
    };

    let store = Arc::clone(&state.store);
    let (result, activity) = tokio::task::spawn_blocking(move || {
        let outcome = run_scheduled_backup_blocking(&store);
        (outcome, activity)
    })
    .await
    .map_err(|err| {
        StoreError::StorageUnavailable(format!("Tâche sauvegarde planifiée interrompue : {err}"))
    })?;

    match result {
        Ok((outcome, maybe_event)) => {
            if let Some(ev) = maybe_event {
                let seq = ev.sequence.as_u64();
                let sid = ev.stream_id;
                publish_committed_events_ordered(state, sid, seq, 1, &[ev]).await;
            }
            drop(activity);
            Ok(outcome)
        }
        Err(err) => {
            drop(activity);
            Err(err)
        }
    }
}

fn ensure_scheduled_backups_dir(backups_dir: &std::path::Path) -> Result<(), StoreError> {
    match fs::symlink_metadata(backups_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(StoreError::InvalidArgument {
                    reason: None,
                    message: String::from("répertoire backups_dir non réel ou lien symbolique"),
                });
            }
            #[cfg(unix)]
            if meta.permissions().mode() & 0o077 != 0 {
                fs::set_permissions(backups_dir, PermissionsExt::from_mode(0o700))?;
            }
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            builder.mode(0o700);
            builder.create(backups_dir)?;
            #[cfg(unix)]
            fs::set_permissions(backups_dir, PermissionsExt::from_mode(0o700))?;
            Ok(())
        }
        Err(err) => Err(err.into()),
    }
}

fn classify_prepare_backup_error(err: StoreError) -> ScheduledBackupDeferralReason {
    match err {
        StoreError::StorageLowSpace {
            available_bytes,
            required_bytes,
        } => ScheduledBackupDeferralReason::StorageLowSpace {
            available_bytes,
            required_bytes,
        },
        StoreError::RestorationBlocked(_)
        | StoreError::RestoreIncomplete(_)
        | StoreError::BackupBarrierActive
        | StoreError::RecoveryInProgress(_) => ScheduledBackupDeferralReason::ActiveRestoreBarrier,
        StoreError::BackupStorageBudgetExceeded { detail, .. } => {
            ScheduledBackupDeferralReason::ExecutionFailed { detail }
        }
        other => ScheduledBackupDeferralReason::ExecutionFailed {
            detail: other.to_string(),
        },
    }
}

fn run_scheduled_backup_blocking(
    store: &unleash_store::UnleashStore,
) -> Result<(ScheduledBackupTickOutcome, Option<EventEnvelope>), StoreError> {
    let plan = store.evaluate_scheduled_backup_plan()?;
    if matches!(
        plan.daemon_mode,
        DaemonMode::Recovering | DaemonMode::Draining | DaemonMode::Stopped
    ) {
        return Ok((
            ScheduledBackupTickOutcome::SkippedMode(plan.daemon_mode),
            None,
        ));
    }
    if plan.daemon_mode == DaemonMode::Ready
        && let Err(err) = store.reconcile_pending_backup_cleanups()
    {
        tracing::warn!(
            error = %err,
            "Échec de la reprise des nettoyages de sauvegarde en attente (`W1-B`)"
        );
    }
    let Some(tier) = plan.due_tier else {
        return Ok((
            ScheduledBackupTickOutcome::NotDue {
                next_due_at_ms: plan.next_due_at_ms,
            },
            None,
        ));
    };

    if let Some(reason) = plan.deferral {
        let ev = store.record_scheduled_backup_deferred(tier, plan.due_at_ms, &reason)?;
        return Ok((
            ScheduledBackupTickOutcome::Deferred {
                tier,
                due_at_ms: plan.due_at_ms,
                reason,
            },
            ev,
        ));
    }

    ensure_scheduled_backups_dir(&store.config().backups_dir)?;
    let backup_uid = store.config().id_generator.new_uuid();
    let destination_dir = store
        .config()
        .backups_dir
        .join(format!("scheduled-{}-{backup_uid}", tier.as_str()));
    let dest_for_outcome = destination_dir.clone();

    match store.prepare_backup(PrepareBackupRequest {
        destination_dir,
        retention_tier: tier,
        coverage: String::from("db_and_objects"),
    }) {
        Ok(manifest) => {
            let ev = store.record_scheduled_backup_completed(&manifest)?;
            Ok((
                ScheduledBackupTickOutcome::Executed {
                    backup_id: manifest.backup_id,
                    tier: manifest.retention_tier,
                    created_at_ms: manifest.created_at_ms,
                    destination_dir: dest_for_outcome,
                },
                Some(ev),
            ))
        }
        Err(err) => {
            let reason = classify_prepare_backup_error(err);
            let ev = store.record_scheduled_backup_deferred(tier, plan.due_at_ms, &reason)?;
            Ok((
                ScheduledBackupTickOutcome::Deferred {
                    tier,
                    due_at_ms: plan.due_at_ms,
                    reason,
                },
                ev,
            ))
        }
    }
}

async fn block_before_dispatch(
    state: &Arc<DaemonRuntimeState>,
    record: &BackupRequestRecord,
    activity: &Arc<BrokerActivityGuard>,
    reason: BackupBlockReason,
) {
    let store = Arc::clone(&state.store);
    let backup_id = record.backup_id;
    let generation = record.authority_generation;
    let task_activity = Arc::clone(activity);
    let outcome = tokio::task::spawn_blocking(move || {
        let _activity = task_activity;
        store.block_claimed_backup(backup_id, generation, reason)
    })
    .await;
    let cursor = if let Ok(Ok(record)) = outcome {
        Some(record.last_event_cursor)
    } else {
        let store = Arc::clone(&state.store);
        let task_activity = Arc::clone(activity);
        tokio::task::spawn_blocking(move || {
            let _activity = task_activity;
            store
                .inspect_backup_request_snapshot(backup_id)
                .ok()?
                .value
                .map(|r| r.last_event_cursor)
        })
        .await
        .ok()
        .flatten()
    };
    if let Some(cursor) = cursor
        && cursor.stream_id == state.stream_id
    {
        publish_committed_events_ordered(state, cursor.stream_id, cursor.sequence.as_u64(), 1, &[])
            .await;
    }
}

/// Admit a detached orchestration only after the command receipt exists.
pub(crate) fn start(state: &Arc<DaemonRuntimeState>, backup_id: BackupId) {
    let Some(activity) = state.broker_activity.admit() else {
        return;
    };
    let activity = Arc::new(activity);
    let state = Arc::clone(state);
    tokio::spawn(async move {
        let store = Arc::clone(&state.store);
        let authority = state.authority_generation;
        let claim_activity = Arc::clone(&activity);
        let claimed = tokio::task::spawn_blocking(move || {
            let _activity = claim_activity;
            store.claim_backup_request(backup_id, authority)
        })
        .await;
        let Ok(Ok(record)) = claimed else {
            // A concurrent or uncertain claim is inspected, never reissued here.
            return;
        };
        if run(state, record, activity).await.is_err() {
            tracing::warn!("Sauvegarde non terminée ; consulter son état durable");
        }
    });
}

struct BackupExecutor {
    store: Arc<unleash_store::UnleashStore>,
    record: BackupRequestRecord,
    activity: Arc<BrokerActivityGuard>,
}

impl ActionExecutorPort for BackupExecutor {
    fn execute_action<'a>(
        &'a self,
        dispatch_id: DispatchId,
        intent: &'a ActionIntent,
        decision: &'a AuthorizationDecision,
        secrets: &'a [ResolvedSecret],
    ) -> BoxFuture<'a, Result<ActionExecutionResult, ActionExecutionFailure>> {
        Box::pin(async move {
            let unknown = || ActionExecutionFailure::OutcomeUnknown {
                dispatch_id,
                reason: "Issue de sauvegarde à réconcilier".into(),
            };
            if !secrets.is_empty()
                || intent.action_id != self.record.action_id
                || intent.payload_digest != self.record.payload_digest
                || decision.action_id != self.record.action_id
                || intent.verb != REQUEST_BACKUP_VERB
            {
                return Err(unknown());
            }
            let request = ExecuteReservedBackupRequest {
                backup_id: self.record.backup_id,
                action_id: self.record.action_id,
                dispatch_id,
                authority_generation: self.record.authority_generation,
            };
            let store = Arc::clone(&self.store);
            let activity = Arc::clone(&self.activity);
            let result = tokio::task::spawn_blocking(move || {
                let _activity = activity;
                let result = store.execute_reserved_backup(request)?;
                let observed_at_ms = store.config().clock.now_ms();
                Ok::<_, unleash_store::StoreError>((result, observed_at_ms))
            })
            .await
            .map_err(|_| unknown())?
            .map_err(|_| unknown())?;
            Ok(ActionExecutionResult {
                dispatch_id,
                provider_request_id: None,
                output_digest: result.0.output_digest,
                observed_at_ms: result.1,
            })
        })
    }
}

fn backup_authority_and_intent(
    state: &DaemonRuntimeState,
    record: &BackupRequestRecord,
) -> Result<(EffectiveAuthority, ActionIntent), ()> {
    if record.authority_generation != state.authority_generation
        || record.lineage_fence.epoch != state.daemon_epoch
        || record.destination_dir
            != state
                .store
                .config()
                .backups_dir
                .join(record.backup_id.to_string())
        || canonical_sha256(&record.action_payload()).map_err(|_| ())? != record.payload_digest
    {
        return Err(());
    }
    let authority = compute_effective_authority(
        None,
        record.policy_revision,
        record.scope_revision,
        &[AuthorityLayer {
            layer_name: "managed_backup".into(),
            allowed_effects: Some(BTreeSet::from([EffectsClass::LocalWrite])),
            denied_effects: BTreeSet::new(),
            allowed_verbs: Some(BTreeSet::from([REQUEST_BACKUP_VERB.into()])),
            denied_verbs: BTreeSet::new(),
            allowed_roots: Some(vec![state.store.config().backups_dir.clone()]),
            allowed_network_hosts: Some(BTreeSet::new()),
            allowed_secret_refs: Some(BTreeSet::new()),
            model_policy: ModelPolicy::Forbidden,
            data_locality: DataLocality::LocalOnly,
            isolation_mode: IsolationMode::Standard,
            require_action_isolation: false,
            max_scope_kind: ScopeKind::Global,
            allow_delegation: false,
            allow_cross_repository: false,
        }],
    );
    let intent = ActionIntent {
        action_id: record.action_id,
        subject: ActionSubject::new_control_plane(
            record.principal_id.clone(),
            format!("receipt:{}", record.receipt_id),
        )
        .map_err(|_| ())?,
        project_id: None,
        verb: REQUEST_BACKUP_VERB.into(),
        resource_refs: vec![NormalizedResourceRef::Path(record.destination_dir.clone())],
        payload_digest: record.payload_digest,
        reconcile_strategy: ReconcileStrategy::ObserveThenDecide,
        effects_class: EffectsClass::LocalWrite,
        scope_revision: record.scope_revision,
        policy_revision: record.policy_revision,
        lineage_fence: record.lineage_fence,
        action_deadline: TimestampMs::new(record.created_at_ms.as_i64().saturating_add(300_000)),
        isolation_requirements: IsolationRequirements::from_authority(&authority),
        secret_refs: Vec::new(),
        provenance: ActionProvenance::EngineInternal,
    };
    Ok((authority, intent))
}

async fn prepare_backup_broker(
    state: &Arc<DaemonRuntimeState>,
    record: &BackupRequestRecord,
    activity: &Arc<BrokerActivityGuard>,
) -> Result<
    (
        ActionBroker,
        EffectiveAuthority,
        ActionIntent,
        Option<unleash_store::GuardConfigRecord>,
    ),
    (),
> {
    let (authority, intent) = backup_authority_and_intent(state, record)?;
    let store = Arc::clone(&state.store);
    let read_activity = Arc::clone(activity);
    let policy = tokio::task::spawn_blocking(move || {
        let _activity = read_activity;
        store.read_policy_summary_snapshot(None)
    })
    .await
    .map_err(|_| ())?
    .map_err(|_| ())?
    .value;
    if policy.effective_isolation_mode != PolicyIsolationMode::Standard {
        block_before_dispatch(
            state,
            record,
            activity,
            BackupBlockReason::IsolationProfileUnavailable,
        )
        .await;
        return Err(());
    }
    if policy
        .global_policy
        .as_ref()
        .map_or(unleash_domain::Revision::INITIAL, |policy| policy.revision)
        != record.policy_revision
    {
        return Err(());
    }
    let policy_digest = engaged_policy_digest(&policy).map_err(|_| ())?;
    let broker = match crate::guard_runtime::build_action_broker_for_executor(
        crate::guard_runtime::ExecutorBrokerSpec {
            state,
            project_id: None,
            policy_revision: record.policy_revision,
            scope_revision: record.scope_revision,
            policy_digest,
            isolation_mode: IsolationMode::Standard,
            fence: record.lineage_fence,
            guard_config: policy.guard_config.as_ref(),
            isolation_probe: Arc::new(HostIsolationProbe),
            journal: Arc::new(SqliteBrokerJournal::new(state)),
            canaries_to_redact: Vec::new(),
            allow_async_approval: true,
        },
    )
    .await
    {
        Ok(broker) => broker,
        Err(
            ActionBrokerError::GuardUnavailable { .. }
            | ActionBrokerError::GuardProtocolUnsupported { .. },
        ) => {
            block_before_dispatch(
                state,
                record,
                activity,
                BackupBlockReason::GuardProfileUnavailable,
            )
            .await;
            return Err(());
        }
        Err(_) => return Err(()),
    };
    Ok((broker, authority, intent, policy.guard_config))
}

async fn execute_backup_authorized(
    state: Arc<DaemonRuntimeState>,
    record: BackupRequestRecord,
    activity: Arc<BrokerActivityGuard>,
    broker: ActionBroker,
    authority: EffectiveAuthority,
    decision: AuthorizationDecision,
) -> Result<(), ()> {
    let action_id = record.action_id;
    let fence = record.lineage_fence;
    let executor = BackupExecutor {
        store: Arc::clone(&state.store),
        record,
        activity,
    };
    let secrets = PlatformKeyringSecretStore::new(Arc::new(UnavailableOsKeyring::new(
        "Références secrètes interdites pour sauvegarde",
    )));
    broker
        .execute_authorized(
            action_id,
            &decision.decision_ref,
            fence,
            &authority,
            &executor,
            &secrets,
        )
        .await
        .map_err(|_| ())?;
    Ok(())
}

async fn run(
    state: Arc<DaemonRuntimeState>,
    record: BackupRequestRecord,
    activity: Arc<BrokerActivityGuard>,
) -> Result<(), ()> {
    let (broker, authority, intent, _) = prepare_backup_broker(&state, &record, &activity).await?;
    let decision = match broker.authorize_action(intent, &authority).await {
        Ok(AuthorizationOutcome::Authorized(decision)) => decision,
        Ok(AuthorizationOutcome::ApprovalRequired { .. }) => return Err(()),
        Err(
            ActionBrokerError::GuardUnavailable { .. }
            | ActionBrokerError::GuardProtocolUnsupported { .. },
        ) => {
            block_before_dispatch(
                &state,
                &record,
                &activity,
                BackupBlockReason::GuardProfileUnavailable,
            )
            .await;
            return Err(());
        }
        Err(_) => {
            // Le writer refuse ce blocage si aucun refus terminal n'est engagé,
            // notamment si l'issue de l'append est seulement incertaine.
            block_before_dispatch(
                &state,
                &record,
                &activity,
                BackupBlockReason::AuthorizationDenied,
            )
            .await;
            return Err(());
        }
    };
    execute_backup_authorized(state, record, activity, broker, authority, decision).await
}

/// Resumes a claimed backup request immediately after `ResolveActionApproval` commits approval.
pub(crate) async fn resume_approved(
    state: Arc<DaemonRuntimeState>,
    backup_id: BackupId,
    correlation: crate::guard_runtime::ApprovedActionCorrelation,
    activity: Arc<BrokerActivityGuard>,
) {
    let store = Arc::clone(&state.store);
    let read_activity = Arc::clone(&activity);
    let inspected = tokio::task::spawn_blocking(move || {
        let _activity = read_activity;
        store.inspect_backup_request_snapshot(backup_id)
    })
    .await;
    let Ok(Ok(snapshot)) = inspected else {
        return;
    };
    let Some(record) = snapshot.value else {
        return;
    };
    if record.state != unleash_store::BackupRequestState::Claimed
        || record.dispatch_id.is_some()
        || record.action_state != Some(unleash_domain::ActionState::Authorized)
    {
        return;
    }
    let Ok((broker, authority, intent, guard_config)) =
        prepare_backup_broker(&state, &record, &activity).await
    else {
        tracing::warn!(
            backup_id = %backup_id,
            "Préparation du courtier de sauvegarde approuvée échouée"
        );
        return;
    };
    let decision = match crate::guard_runtime::authorize_human_approved_action(
        &state,
        &broker,
        &authority,
        intent,
        &correlation,
        guard_config.as_ref(),
    )
    .await
    {
        Ok(decision) => decision,
        Err(
            ActionBrokerError::GuardUnavailable { .. }
            | ActionBrokerError::GuardProtocolUnsupported { .. },
        ) => {
            block_before_dispatch(
                &state,
                &record,
                &activity,
                BackupBlockReason::GuardProfileUnavailable,
            )
            .await;
            return;
        }
        Err(error) => {
            tracing::warn!(
                backup_id = %backup_id,
                %error,
                "Reprise d'autorisation humaine de sauvegarde refusée par le courtier"
            );
            block_before_dispatch(
                &state,
                &record,
                &activity,
                BackupBlockReason::AuthorizationDenied,
            )
            .await;
            return;
        }
    };
    if execute_backup_authorized(state, record, activity, broker, authority, decision)
        .await
        .is_err()
    {
        tracing::warn!(
            backup_id = %backup_id,
            "Exécution de la sauvegarde approuvée interrompue"
        );
    }
}

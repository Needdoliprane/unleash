// SPDX-License-Identifier: Apache-2.0
//! Pilote asynchrone du replay mécanique sans modèle (`AUTO-01`).
//!
//! Prend en charge tout run opérationnel `model_policy=forbidden` démarré via `StartRun`,
//! observe et fait admettre son worker de replay dans le pool global 5/50 sans appel modèle,
//! exécute l'AST v1.1/v1.2 (`for_each`, séquences, choix, actions) sur un `EffectBarrierRegistry`
//! réhydraté depuis `SQLite` et réagit aux pauses, annulations, redémarrages et drainages.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};
use std::time::Duration;

use rusqlite::OptionalExtension;
use serde_json::Value;
use tokio::sync::{Mutex as AsyncMutex, Notify, mpsc, watch};
use unleash_domain::{
    ActionId, CommittedParallelJoin, DaemonMode, Fence, GuardTruth, LeaseId, ProjectId,
    ReplayWorkerId, RunId, Sha256Digest, StepId, StoppedForEachLoop, StreamId, WaitReason,
};
use unleash_harness::ast::{self, ActionNode, Definition, NodeKind};
use unleash_harness::engine::automation::csv::import_csv_revision;
use unleash_harness::engine::automation::replay::{
    ActionInvocationOutcome, BatchSummary, EffectBarrierRegistry, EffectStatus,
    ForEachExecutionResult, ReplayActionPort, ReplayExecutionBudget, ReplayExecutionContext,
    TargetObservation, execute_mechanical_replay_with_context,
};
use unleash_harness::engine::automation::{
    AutomationError, ModelDispatchGate, NullModelPort, builtin_replay_capabilities,
};
use unleash_protocol::EventCursor;
use unleash_store::{
    BeginMechanicalActionOutcome, BeginMechanicalActionRequest, CompleteMechanicalReplayOptions,
    FinishMechanicalAfterBatchRequest, FinishMechanicalItemActionRequest, ItemCursorAdvance,
    MechanicalAutomationInputs, MechanicalReplayState, NeutralizeAdmittedReplayBeforeStartRequest,
    PauseAdmittedReplayBeforeStartRequest, StoreError, SuspendReplayForEvidenceRequest,
    UnleashStore,
};

use super::data::parse_profile_for_hash;
use crate::broker_activity::BrokerActivity;
use crate::execution_scheduler::schedule_replay_worker_with_wakeups;
use crate::ipc::{DaemonRuntimeState, publish_committed_events_ordered_with};
use crate::managed_workers::ManagedWorkers;
use crate::subscriptions::SubscriptionHub;
use unleash_scheduler::{Decision, ExecutionUnit};

const ADMISSION_POLL_INTERVAL: Duration = Duration::from_millis(200);
const ERROR_RETRY_INTERVAL: Duration = Duration::from_millis(25);
const MAX_LOCAL_PAYLOAD_BYTES: usize = 64;

#[path = "replay_reconcile.rs"]
mod reconcile;

static ACTIVE_DRIVERS: OnceLock<Mutex<HashMap<(StreamId, RunId), Arc<AtomicBool>>>> =
    OnceLock::new();
static STREAM_WAKE_NOTIFIES: OnceLock<Mutex<HashMap<StreamId, Arc<Notify>>>> = OnceLock::new();

fn active_drivers() -> &'static Mutex<HashMap<(StreamId, RunId), Arc<AtomicBool>>> {
    ACTIVE_DRIVERS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn stream_notify(stream_id: StreamId) -> Arc<Notify> {
    let map = STREAM_WAKE_NOTIFIES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(PoisonError::into_inner);
    Arc::clone(
        guard
            .entry(stream_id)
            .or_insert_with(|| Arc::new(Notify::new())),
    )
}

#[derive(Clone)]
struct MechanicalReplayRuntime {
    store: Arc<UnleashStore>,
    subscriptions: Arc<SubscriptionHub>,
    last_published_seq: Arc<AsyncMutex<Option<(StreamId, u64)>>>,
    activity: Arc<BrokerActivity>,
    workers: ManagedWorkers,
    drain_started_tx: watch::Sender<bool>,
    mode: Arc<RwLock<DaemonMode>>,
    stream_id: StreamId,
}

impl MechanicalReplayRuntime {
    fn from_daemon(state: &DaemonRuntimeState) -> Self {
        Self {
            store: Arc::clone(&state.store),
            subscriptions: Arc::clone(&state.subscriptions),
            last_published_seq: Arc::clone(&state.last_published_seq),
            activity: Arc::clone(&state.broker_activity),
            workers: state.invocation_workers.clone(),
            drain_started_tx: state.drain_started_tx.clone(),
            mode: Arc::clone(&state.mode),
            stream_id: state.stream_id,
        }
    }

    fn accepting(&self) -> bool {
        !*self.drain_started_tx.borrow()
            && *self.mode.read().unwrap_or_else(PoisonError::into_inner) == DaemonMode::Ready
    }

    fn wake_scheduler(&self) {
        if self.accepting()
            && let Some(sink) = self.workers.event_sink()
        {
            sink.wake_scheduler();
        }
    }

    async fn publish_cursor(&self, cursor: EventCursor, hint: usize) {
        publish_committed_events_ordered_with(
            &self.store,
            &self.subscriptions,
            &self.last_published_seq,
            cursor.stream_id,
            cursor.sequence.as_u64(),
            hint.max(1),
            &[],
        )
        .await;
    }

    async fn publish_wakeup_batch(
        &self,
        batch: &unleash_store::decisions::ManagerWakeupBatchSummary,
    ) {
        for cursor in &batch.emitted_event_cursors {
            self.publish_cursor(*cursor, 1).await;
        }
        if batch.emitted_event_cursors.is_empty()
            && let Some(cursor) = batch.latest_event_cursor
        {
            self.publish_cursor(cursor, 1).await;
        }
    }
}

struct DriverRegistration {
    key: (StreamId, RunId),
    reschedule: Arc<AtomicBool>,
}

impl DriverRegistration {
    fn try_acquire(stream_id: StreamId, run_id: RunId) -> Option<Self> {
        let key = (stream_id, run_id);
        let mut guard = active_drivers()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(flag) = guard.get(&key) {
            flag.store(true, Ordering::Release);
            return None;
        }
        let reschedule = Arc::new(AtomicBool::new(false));
        guard.insert(key, Arc::clone(&reschedule));
        Some(Self { key, reschedule })
    }

    fn take_reschedule_or_release(&self) -> bool {
        let mut guard = active_drivers()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if self.reschedule.swap(false, Ordering::AcqRel) {
            return true;
        }
        if guard
            .get(&self.key)
            .is_some_and(|entry| Arc::ptr_eq(entry, &self.reschedule))
        {
            let _ = guard.remove(&self.key);
        }
        false
    }
}

impl Drop for DriverRegistration {
    fn drop(&mut self) {
        let mut guard = active_drivers()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if guard
            .get(&self.key)
            .is_some_and(|entry| Arc::ptr_eq(entry, &self.reschedule))
        {
            let _ = guard.remove(&self.key);
        }
    }
}

/// Réveille le pilote de tous les runs mécaniques actifs (`queued`/`running`/`reconciling`)
/// de ce daemon et notifie ceux en attente d'une place dans le pool global.
pub(crate) fn wake_mechanical_replays(state: &DaemonRuntimeState) {
    if state.current_mode() != DaemonMode::Ready || *state.drain_started_tx.borrow() {
        return;
    }
    let Ok(runtime_handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let Some(activity) = state.broker_activity.admit() else {
        return;
    };
    let runtime = MechanicalReplayRuntime::from_daemon(state);
    stream_notify(runtime.stream_id).notify_waiters();
    drop(runtime_handle.spawn(async move {
        let _activity = activity;
        let store_timers = Arc::clone(&runtime.store);
        if let Ok(Ok(expired)) =
            tokio::task::spawn_blocking(move || store_timers.expire_due_workflow_timers()).await
        {
            for (_, cursor) in expired {
                runtime.publish_cursor(cursor, 2).await;
            }
        }
        let store = Arc::clone(&runtime.store);
        let runs = tokio::task::spawn_blocking(move || store.list_active_mechanical_replay_runs())
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        for run_id in runs {
            spawn_if_idle(&runtime, run_id);
        }
    }));
}

/// Lance immédiatement le pilote mécanique pour un `run_id` donné (ex. au retour de `StartRun`).
pub(crate) fn spawn_mechanical_replay_for_run(state: &DaemonRuntimeState, run_id: RunId) {
    if state.current_mode() != DaemonMode::Ready || *state.drain_started_tx.borrow() {
        return;
    }
    let runtime = MechanicalReplayRuntime::from_daemon(state);
    spawn_if_idle(&runtime, run_id);
}

fn spawn_if_idle(runtime: &MechanicalReplayRuntime, run_id: RunId) {
    let Some(reg) = DriverRegistration::try_acquire(runtime.stream_id, run_id) else {
        return;
    };
    let rt = runtime.clone();
    drop(tokio::spawn(async move {
        run_driver_loop(rt, run_id, reg).await;
    }));
}

async fn run_driver_loop(runtime: MechanicalReplayRuntime, run_id: RunId, reg: DriverRegistration) {
    loop {
        if !runtime.accepting() {
            break;
        }
        let Some(activity) = runtime.activity.admit() else {
            break;
        };
        drive_mechanical_run_once(&runtime, run_id).await;
        drop(activity);
        if !runtime.accepting() || !reg.take_reschedule_or_release() {
            return;
        }
    }
}

async fn drive_mechanical_run_once(runtime: &MechanicalReplayRuntime, run_id: RunId) {
    let store_timers = Arc::clone(&runtime.store);
    if let Ok(Ok(expired)) =
        tokio::task::spawn_blocking(move || store_timers.expire_due_workflow_timers()).await
    {
        for (_, cursor) in expired {
            runtime.publish_cursor(cursor, 2).await;
        }
    }
    let store = Arc::clone(&runtime.store);
    let rec_res =
        tokio::task::spawn_blocking(move || store.recover_or_requeue_mechanical_worker(run_id))
            .await;
    match rec_res {
        Ok(Ok(Some(_))) => {}
        Ok(Ok(None)) => {
            handle_non_running_admitted_worker_if_present(runtime, run_id, None).await;
            return;
        }
        Ok(Err(StoreError::ActionOutcomeUnknown { action_id, detail })) => {
            block_run_on_unknown(runtime, run_id, None, &action_id.to_string(), &detail).await;
            return;
        }
        Ok(Err(err)) => {
            tracing::warn!(%run_id, %err, "Préparation du worker mécanique impossible");
            return;
        }
        Err(err) => {
            tracing::warn!(%run_id, %err, "Tâche de récupération replay interrompue");
            return;
        }
    }

    let Some(mut state) = load_replay_state(runtime, run_id).await else {
        return;
    };
    if state.run_state != "running" {
        handle_non_running_checkpoint(runtime, &state).await;
        return;
    }

    if state.worker.state == "queued" {
        if !admit_and_start_worker(runtime, &mut state).await {
            return;
        }
    } else if state.worker.state == "admitted" {
        let Some(active) = state.active_reservation.clone() else {
            return;
        };
        if !start_admitted_worker(runtime, run_id, state.worker.replay_worker_id, &active).await {
            return;
        }
    } else if state.worker.state != "running" {
        return;
    }

    let Some(active) = state.active_reservation.clone() else {
        return;
    };
    execute_replay_body(runtime, state, active).await;
}

async fn load_replay_state(
    runtime: &MechanicalReplayRuntime,
    run_id: RunId,
) -> Option<MechanicalReplayState> {
    let store = Arc::clone(&runtime.store);
    match tokio::task::spawn_blocking(move || store.inspect_mechanical_replay_state(run_id)).await {
        Ok(Ok(state)) => Some(state),
        Ok(Err(err @ (StoreError::EvidenceUnavailable(_) | StoreError::StorageCorrupt(_)))) => {
            tracing::warn!(%run_id, %err, "Reprise du replay différée : état durable indisponible");
            None
        }
        Ok(Err(err)) => {
            tracing::debug!(%run_id, %err, "Lecture état mécanique impossible");
            None
        }
        Err(err) => {
            tracing::warn!(%run_id, %err, "Lecture état mécanique interrompue");
            None
        }
    }
}

async fn handle_non_running_checkpoint(
    runtime: &MechanicalReplayRuntime,
    state: &MechanicalReplayState,
) {
    if !matches!(state.run_state.as_str(), "blocked" | "cancelling") {
        return;
    }
    if state.worker.state == "admitted" {
        let active_hint = state
            .active_reservation
            .as_ref()
            .map(|res| (state.worker.replay_worker_id, res));
        if try_neutralize_or_pause_admitted_worker(runtime, state, active_hint).await
            == BeforeStartAttempt::RetryableRace
        {
            handle_non_running_admitted_worker_if_present(runtime, state.run_id, active_hint).await;
        }
        return;
    }
    let Some(ref res) = state.active_reservation else {
        return;
    };
    let pause_requested = state.run_state == "blocked";
    let store = Arc::clone(&runtime.store);
    let worker_id = state.worker.replay_worker_id;
    let res_id = res.reservation_id;
    let lease_id = res.lease_id;
    let fence = res.fence;
    if let Ok(Ok(cursor)) = tokio::task::spawn_blocking(move || {
        store.checkpoint_mechanical_replay_worker(
            worker_id,
            res_id,
            lease_id,
            fence,
            WaitReason::WaitingOwner,
            pause_requested,
        )
    })
    .await
    {
        runtime.publish_cursor(cursor, 2).await;
        stream_notify(runtime.stream_id).notify_waiters();
        runtime.wake_scheduler();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BeforeStartAttempt {
    Applied,
    RetryableRace,
    NotApplicable,
}

async fn handle_non_running_admitted_worker_if_present(
    runtime: &MechanicalReplayRuntime,
    run_id: RunId,
    active_hint: Option<(ReplayWorkerId, &unleash_store::ActiveMechanicalReservation)>,
) {
    for _attempt in 0..2 {
        let Some(fresh) = load_replay_state(runtime, run_id).await else {
            return;
        };
        if !matches!(fresh.run_state.as_str(), "blocked" | "cancelling")
            || fresh.worker.state != "admitted"
        {
            return;
        }
        if let Some((expected_worker_id, expected_active)) = active_hint {
            let matches_active = fresh.worker.replay_worker_id == expected_worker_id
                && fresh.active_reservation.as_ref().is_some_and(|cur| {
                    cur.reservation_id == expected_active.reservation_id
                        && cur.lease_id == expected_active.lease_id
                        && cur.fence == expected_active.fence
                });
            if !matches_active {
                return;
            }
        }
        match try_neutralize_or_pause_admitted_worker(runtime, &fresh, active_hint).await {
            BeforeStartAttempt::Applied | BeforeStartAttempt::NotApplicable => return,
            BeforeStartAttempt::RetryableRace => {}
        }
    }
}

async fn try_neutralize_or_pause_admitted_worker(
    runtime: &MechanicalReplayRuntime,
    state: &MechanicalReplayState,
    active_hint: Option<(ReplayWorkerId, &unleash_store::ActiveMechanicalReservation)>,
) -> BeforeStartAttempt {
    if state.worker.state != "admitted" {
        return BeforeStartAttempt::NotApplicable;
    }
    let (worker_id, active) = if let Some((wid, res)) = active_hint {
        if state.worker.replay_worker_id != wid {
            return BeforeStartAttempt::NotApplicable;
        }
        (wid, res.clone())
    } else {
        let Some(res) = state.active_reservation.clone() else {
            return BeforeStartAttempt::NotApplicable;
        };
        (state.worker.replay_worker_id, res)
    };
    let run_id = state.run_id;
    let run_rev = state.run_revision;
    let worker_rev = state.worker.revision;
    let run_state = state.run_state.clone();
    let store = Arc::clone(&runtime.store);
    let outcome = tokio::task::spawn_blocking(move || match run_state.as_str() {
        "cancelling" => store.neutralize_admitted_replay_before_start(
            NeutralizeAdmittedReplayBeforeStartRequest {
                run_id,
                replay_worker_id: worker_id,
                reservation_id: active.reservation_id,
                lease_id: active.lease_id,
                expected_fence: active.fence,
                expected_run_revision: run_rev,
                expected_worker_revision: worker_rev,
            },
        ),
        "blocked" => {
            store.pause_admitted_replay_before_start(PauseAdmittedReplayBeforeStartRequest {
                run_id,
                replay_worker_id: worker_id,
                reservation_id: active.reservation_id,
                lease_id: active.lease_id,
                expected_fence: active.fence,
                expected_run_revision: run_rev,
                expected_worker_revision: worker_rev,
            })
        }
        _ => Err(StoreError::InvalidArgument {
            reason: None,
            message: "état run non admissible avant démarrage".to_owned(),
        }),
    })
    .await;
    match outcome {
        Ok(Ok(cursor)) => {
            runtime.publish_cursor(cursor, 2).await;
            stream_notify(runtime.stream_id).notify_waiters();
            runtime.wake_scheduler();
            BeforeStartAttempt::Applied
        }
        Ok(Err(StoreError::RevisionConflict { .. } | StoreError::InvalidArgument { .. })) => {
            BeforeStartAttempt::RetryableRace
        }
        Ok(Err(err)) => {
            tracing::debug!(
                %run_id,
                %worker_id,
                %err,
                "Neutralisation ou pause avant démarrage replay différée"
            );
            BeforeStartAttempt::NotApplicable
        }
        Err(_) => BeforeStartAttempt::NotApplicable,
    }
}

async fn try_admit_replay_worker_once(
    store: Arc<UnleashStore>,
    worker_id: ReplayWorkerId,
    need_seed: bool,
) -> Result<
    Result<
        (
            Option<unleash_store::AdmissionCommit>,
            Decision,
            unleash_store::decisions::ManagerWakeupBatchSummary,
            bool,
        ),
        StoreError,
    >,
    tokio::task::JoinError,
> {
    tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
        if need_seed
            && store
                .observe_replay_worker_eligibility(worker_id)?
                .is_none()
        {
            return Ok((
                None,
                Decision::Idle,
                unleash_store::decisions::ManagerWakeupBatchSummary::default(),
                false,
            ));
        }
        let (admitted, decision, wakeups) = schedule_replay_worker_with_wakeups(&store, worker_id)?;
        Ok((admitted, decision, wakeups, true))
    })
    .await
}

fn is_peer_replay_progress_noise(run_id: RunId, ev: &unleash_protocol::EventEnvelope) -> bool {
    let other_run = ev
        .payload
        .get("run_id")
        .and_then(Value::as_str)
        .is_some_and(|rid| rid != run_id.to_string());
    let is_noise_type = matches!(
        ev.event_type.as_str(),
        "ActionDispatchStarted"
            | "ActionObservedSuccess"
            | "ActionObservedFailure"
            | "ForEachItemCompleted"
            | "ForEachBatchCompleted"
    );
    is_noise_type && other_run
}

fn should_wake_replay_admission(run_id: RunId, batch: &[unleash_protocol::EventEnvelope]) -> bool {
    batch
        .iter()
        .any(|ev| !is_peer_replay_progress_noise(run_id, ev))
}

fn should_wake_after_replay_decision(
    worker_id: ReplayWorkerId,
    decision: &Decision,
    wakeups: &unleash_store::decisions::ManagerWakeupBatchSummary,
) -> bool {
    !wakeups.queued_invocations.is_empty()
        || matches!(
            decision,
            Decision::Admit(plan) if plan.unit != ExecutionUnit::ReplayWorker(worker_id)
        )
        || matches!(
            decision,
            Decision::Wait {
                checkpoint: Some(_),
                ..
            }
        )
}

#[expect(
    clippy::too_many_lines,
    reason = "Boucle d'admission worker replay avec expiration des timers et veille réactive"
)]
async fn admit_and_start_worker(
    runtime: &MechanicalReplayRuntime,
    state: &mut MechanicalReplayState,
) -> bool {
    let worker_id = state.worker.replay_worker_id;
    let run_id = state.run_id;
    let notify = stream_notify(runtime.stream_id);
    let mut changes = runtime.subscriptions.observe_internal();
    let mut drain_rx = runtime.drain_started_tx.subscribe();
    let mut observed_rev = None;

    while runtime.accepting() {
        let store_timers = Arc::clone(&runtime.store);
        if let Ok(Ok(expired)) =
            tokio::task::spawn_blocking(move || store_timers.expire_due_workflow_timers()).await
            && !expired.is_empty()
        {
            for (_, cursor) in expired {
                runtime.publish_cursor(cursor, 2).await;
            }
            if let Some(fresh) = load_replay_state(runtime, run_id).await
                && fresh.run_state != "running"
            {
                *state = fresh;
                return false;
            }
        }
        let need_seed = observed_rev != Some(state.worker.revision);
        match try_admit_replay_worker_once(Arc::clone(&runtime.store), worker_id, need_seed).await {
            Ok(Ok((commit_opt, decision, wakeups, seeded))) => {
                if seeded {
                    observed_rev = Some(state.worker.revision);
                }
                runtime.publish_wakeup_batch(&wakeups).await;
                if let Some(commit) = commit_opt {
                    runtime.publish_cursor(commit.event_cursor, 2).await;
                    let active = unleash_store::ActiveMechanicalReservation {
                        reservation_id: commit.reservation_id,
                        lease_id: commit.lease.lease_id,
                        fence: commit.lease.fence,
                    };
                    if !start_admitted_worker(runtime, run_id, worker_id, &active).await {
                        return false;
                    }
                    state.active_reservation = Some(active);
                    return true;
                }
                if should_wake_after_replay_decision(worker_id, &decision, &wakeups) {
                    runtime.wake_scheduler();
                }
                let Some(fresh) = load_replay_state(runtime, run_id).await else {
                    return false;
                };
                if fresh.run_state == "failed" {
                    let store = Arc::clone(&runtime.store);
                    if let Ok(Ok(cursor)) =
                        tokio::task::spawn_blocking(move || store.latest_event_cursor()).await
                    {
                        runtime.publish_cursor(cursor, 4).await;
                    }
                }
                if fresh.worker.revision != state.worker.revision {
                    observed_rev = None;
                }
                if fresh.run_state != "running" || fresh.worker.state != "queued" {
                    *state = fresh;
                    if state.run_state == "running" && state.worker.state == "admitted" {
                        if let Some(active) = state.active_reservation.clone() {
                            return start_admitted_worker(runtime, run_id, worker_id, &active)
                                .await;
                        }
                        return false;
                    }
                    if matches!(state.run_state.as_str(), "cancelling" | "blocked")
                        && state.worker.state == "admitted"
                    {
                        handle_non_running_admitted_worker_if_present(runtime, run_id, None).await;
                        return false;
                    }
                    return state.run_state == "running" && state.worker.state == "running";
                }
                loop {
                    tokio::select! {
                        biased;
                        _ = drain_rx.changed() => return false,
                        () = notify.notified() => break,
                        notif = changes.next_batch() => {
                            if let Ok(batch) = notif {
                                if should_wake_replay_admission(run_id, &batch) {
                                    break;
                                }
                            } else {
                                if !runtime.accepting() {
                                    return false;
                                }
                                changes = runtime.subscriptions.observe_internal();
                                break;
                            }
                        }
                        () = tokio::time::sleep(ADMISSION_POLL_INTERVAL) => break,
                    }
                }
            }
            Ok(Err(err)) => {
                tracing::debug!(%run_id, %err, "Admission worker replay différée");
                tokio::select! {
                    biased;
                    _ = drain_rx.changed() => return false,
                    () = tokio::time::sleep(ERROR_RETRY_INTERVAL) => {}
                }
            }
            Err(_) => return false,
        }
    }
    false
}

async fn start_admitted_worker(
    runtime: &MechanicalReplayRuntime,
    run_id: RunId,
    worker_id: ReplayWorkerId,
    active: &unleash_store::ActiveMechanicalReservation,
) -> bool {
    let store = Arc::clone(&runtime.store);
    let res_id = active.reservation_id;
    let lease_id = active.lease_id;
    let fence = active.fence;
    match tokio::task::spawn_blocking(move || {
        store.start_mechanical_replay_worker(worker_id, res_id, lease_id, fence)
    })
    .await
    {
        Ok(Ok(cursor)) => {
            runtime.publish_cursor(cursor, 2).await;
            true
        }
        Ok(Err(StoreError::ReplayExpired { cursor })) => {
            runtime.publish_cursor(cursor, 4).await;
            runtime.wake_scheduler();
            false
        }
        Ok(Err(err)) => {
            tracing::warn!(%worker_id, %err, "Démarrage worker replay admis refusé");
            handle_non_running_admitted_worker_if_present(
                runtime,
                run_id,
                Some((worker_id, active)),
            )
            .await;
            false
        }
        Err(_) => false,
    }
}

async fn execute_replay_body(
    runtime: &MechanicalReplayRuntime,
    state: MechanicalReplayState,
    active: unleash_store::ActiveMechanicalReservation,
) {
    let run_id = state.run_id;
    let worker_id = state.worker.replay_worker_id;
    let (ev_tx, mut ev_rx) = mpsc::channel::<EventCursor>(256);
    let rt_pub = runtime.clone();
    let pub_handle = tokio::spawn(async move {
        while let Some(cur) = ev_rx.recv().await {
            rt_pub.publish_cursor(cur, 4).await;
        }
    });

    let rt_exec = runtime.clone();
    let active_exec = active.clone();
    let exec_res = tokio::task::spawn_blocking(move || {
        run_blocking_ast_replay(&rt_exec, &state, &active_exec, &ev_tx)
    })
    .await;
    let _ = pub_handle.await;

    let outcome = match exec_res {
        Ok(res) => res,
        Err(join_err) => {
            tracing::error!(%run_id, %join_err, "Exécuteur mécanique interrompu");
            return;
        }
    };

    match outcome {
        BlockingReplayOutcome::Expired(cursor) => {
            runtime.publish_cursor(cursor, 4).await;
            stream_notify(runtime.stream_id).notify_waiters();
            runtime.wake_scheduler();
        }
        BlockingReplayOutcome::Completed {
            done,
            detail,
            visited_loops,
            stopped_loops,
            body_results,
        } => {
            complete_run_and_notify(
                runtime,
                run_id,
                worker_id,
                &active,
                CompleteMechanicalReplayOptions {
                    done,
                    detail,
                    skipped_loop: false,
                    visited_loops: Some(visited_loops),
                    stopped_loops,
                    body_results,
                },
            )
            .await;
        }
        BlockingReplayOutcome::NeedEvidence {
            node_id,
            node_kind,
            activation_scope,
            reason,
        } => {
            suspend_run_for_evidence(
                runtime,
                run_id,
                worker_id,
                &active,
                node_id,
                node_kind,
                activation_scope,
                reason,
            )
            .await;
        }
        BlockingReplayOutcome::Interrupted { pause_requested } => {
            checkpoint_interrupted_run(runtime, worker_id, &active, pause_requested).await;
        }
        BlockingReplayOutcome::Unresolved { effect_key, detail } => {
            block_run_on_unknown(
                runtime,
                run_id,
                Some((worker_id, &active)),
                &effect_key,
                &detail,
            )
            .await;
        }
        BlockingReplayOutcome::Failed { code, message } => {
            fail_run_and_notify(runtime, run_id, worker_id, &active, &code, &message).await;
        }
    }
}

enum BlockingReplayOutcome {
    Expired(EventCursor),
    Completed {
        visited_loops: Vec<String>,
        stopped_loops: Vec<StoppedForEachLoop>,
        body_results: Option<serde_json::Map<String, Value>>,
        done: GuardTruth,
        detail: Option<String>,
    },
    NeedEvidence {
        node_id: String,
        node_kind: &'static str,
        activation_scope: String,
        reason: String,
    },
    Interrupted {
        pause_requested: bool,
    },
    Unresolved {
        effect_key: String,
        detail: String,
    },
    Failed {
        code: String,
        message: String,
    },
}

fn run_blocking_ast_replay(
    runtime: &MechanicalReplayRuntime,
    state: &MechanicalReplayState,
    active: &unleash_store::ActiveMechanicalReservation,
    ev_tx: &mpsc::Sender<EventCursor>,
) -> BlockingReplayOutcome {
    let Ok(def_bytes) = serde_json::to_vec(&state.workflow_json) else {
        return BlockingReplayOutcome::Failed {
            code: "CONTRACT_REJECTED".to_owned(),
            message: "sérialisation définition mécanique impossible".to_owned(),
        };
    };
    let definition = match ast::decode(&def_bytes) {
        Ok(def) => def,
        Err(err) => {
            return BlockingReplayOutcome::Failed {
                code: "CONTRACT_REJECTED".to_owned(),
                message: format!("définition AST mécanique invalide : {err}"),
            };
        }
    };
    let items = match build_items_for_replay(&runtime.store, state, &definition) {
        Ok(items) => items,
        Err(msg) => {
            return BlockingReplayOutcome::Failed {
                code: "AUTOMATION_INPUT_INVALID".to_owned(),
                message: msg,
            };
        }
    };
    let mut barrier = rebuild_effect_barrier(state, &definition);
    let mut port = DurableReplayPort::new(runtime, state, active, &definition, ev_tx);
    let mut null_port = NullModelPort;
    let mut gate = ModelDispatchGate::forbidden(&mut null_port);
    let budget = ReplayExecutionBudget {
        max_items: 10_000,
        max_bytes: 10 * 1024 * 1024,
        max_steps: definition.budget().max_step_activations().get(),
        max_concurrent_workers: definition
            .budget()
            .max_concurrent_action_executions()
            .map_or(1, |c| usize::try_from(c.get()).unwrap_or(1).max(1)),
    };
    let caps = builtin_replay_capabilities();

    let auto_rev_ref = state.automation.as_ref().map(|a| {
        format!(
            "data_revision:{}:{}",
            a.data_revision_id,
            a.data_content_hash.as_prefixed_str()
        )
    });
    let has_automation_rows = state.automation.is_some()
        && (!state
            .pinned_inputs
            .as_ref()
            .is_some_and(|m| m.contains_key("rows"))
            || state.cursors.iter().any(|c| {
                c.data_revision_ref
                    .as_deref()
                    .is_some_and(|r| r.starts_with("data_revision:"))
            }));
    let exec_ctx = ReplayExecutionContext {
        pinned_inputs: state.pinned_inputs.as_ref(),
        admitted_facts: (!state.admitted_facts.is_empty()).then_some(&state.admitted_facts),
        automation_data_revision_ref: auto_rev_ref.as_deref(),
        automation_data_digest: state.automation.as_ref().map(|a| a.data_content_hash),
        has_automation_rows,
    };

    let result = execute_mechanical_replay_with_context(
        &definition,
        &items,
        &exec_ctx,
        &budget,
        &mut port,
        &mut gate,
        &mut barrier,
        &caps,
    );
    map_replay_outcome(result, &port)
}

fn map_replay_outcome(
    result: Result<ForEachExecutionResult, AutomationError>,
    port: &DurableReplayPort<'_>,
) -> BlockingReplayOutcome {
    if let Some(cursor) = port.expiration {
        return BlockingReplayOutcome::Expired(cursor);
    }
    let visited_loops: Vec<String> = port.visited_loops.iter().cloned().collect();
    let stopped_loops = port.stopped_loops.clone();
    let body_results = port.body_results.clone();
    match result {
        Ok(ForEachExecutionResult { .. }) => BlockingReplayOutcome::Completed {
            visited_loops,
            stopped_loops,
            body_results,
            done: GuardTruth::True,
            detail: None,
        },
        Err(_) if port.interrupted => BlockingReplayOutcome::Interrupted {
            pause_requested: port.pause_requested,
        },
        Err(AutomationError::UnresolvedEffect { effect_key }) => {
            BlockingReplayOutcome::Unresolved {
                detail: format!("effet mécanique non résolu : {effect_key}"),
                effect_key,
            }
        }
        Err(AutomationError::IntermediateGuardUnknown {
            node_id,
            node_kind,
            activation_scope,
            reason,
        }) => BlockingReplayOutcome::NeedEvidence {
            node_id,
            node_kind,
            activation_scope,
            reason,
        },
        Err(AutomationError::DoneNotMet { reason }) => BlockingReplayOutcome::Completed {
            visited_loops,
            stopped_loops,
            body_results,
            done: GuardTruth::False,
            detail: Some(reason),
        },
        Err(AutomationError::GuardUnknown { reason }) => BlockingReplayOutcome::Completed {
            visited_loops,
            stopped_loops,
            body_results,
            done: GuardTruth::Unknown,
            detail: Some(reason),
        },
        Err(err) => BlockingReplayOutcome::Failed {
            code: err.reason_code().to_owned(),
            message: err.to_string(),
        },
    }
}

fn build_items_for_replay(
    store: &UnleashStore,
    state: &MechanicalReplayState,
    _definition: &Definition,
) -> Result<Vec<Value>, String> {
    if let Some(ref auto) = state.automation {
        let row_cap = usize::try_from(auto.row_count.max(1)).unwrap_or(10_000);
        let profile = parse_profile_for_hash(auto.parser_profile_hash, row_cap)
            .ok_or_else(|| "profil CSV de la révision de données inconnu".to_owned())?;
        let schema = super::data::retained_csv_schema(store, &auto.data_revision_id)
            .map_err(|e| e.to_string())?;
        let rev = import_csv_revision(&auto.data_bytes, &profile, schema.as_ref(), 1, None)
            .map_err(|err| err.to_string())?;
        return Ok(rev
            .rows
            .iter()
            .map(|r| serde_json::json!({ "row_id": r.row_id, "cells": r.raw_cells }))
            .collect());
    }
    if state.pinned_inputs.is_some() {
        // ASTRA-023 : chaque bloc for_each résout sa propre collection depuis pinned_inputs.
        return Ok(Vec::new());
    }
    let count = state
        .cursor
        .as_ref()
        .map_or(0, |c| usize::try_from(c.item_count).unwrap_or(0));
    Ok((0..count)
        .map(|idx| serde_json::json!({ "index": idx }))
        .collect())
}

fn rebuild_effect_barrier(
    state: &MechanicalReplayState,
    definition: &Definition,
) -> EffectBarrierRegistry {
    let mut barrier = EffectBarrierRegistry::default();
    let wf_prefix = format!("{}:", definition.workflow_id().as_str());
    for act in &state.actions {
        let Some(ref key) = act.provider_idempotency_key else {
            continue;
        };
        if !key.starts_with(&wf_prefix) {
            continue;
        }
        match (act.state.as_str(), act.disposition.as_deref()) {
            ("observed_success", _)
                if act.action_type == "demo.data.reconcile" && act.outputs.is_none() => {}
            ("observed_success", _)
            | ("outcome_unknown", Some("external_effect_confirmed_by_evidence")) => {
                barrier.mark_succeeded(key.as_str());
            }
            ("outcome_unknown", Some("abandon_effect")) => {
                barrier.mark_abandoned(key.as_str());
            }
            ("dispatching" | "in_flight" | "outcome_unknown" | "cancel_requested", None) => {
                barrier.mark_unknown_with_alias(key.as_str(), act.action_id.to_string());
            }
            // Inclut `outcome_unknown` résolu par `accept_risk_retry` (reprise autorisée) et les états résolus.
            _ => {}
        }
    }
    barrier
}

struct DurableReplayPort<'a> {
    runtime: &'a MechanicalReplayRuntime,
    run_id: RunId,
    step_id: StepId,
    worker_id: ReplayWorkerId,
    lease_id: LeaseId,
    fence: Fence,
    visited_loops: BTreeSet<String>,
    committed_parallel_joins: BTreeMap<String, CommittedParallelJoin>,
    stopped_loops: Vec<StoppedForEachLoop>,
    body_results: Option<serde_json::Map<String, Value>>,
    loop_next_index: HashMap<String, u64>,
    loop_batch_start: HashMap<String, u64>,
    loop_data_revision_refs: HashMap<String, String>,
    loop_results_by_item: HashMap<String, BTreeMap<u64, Option<String>>>,
    loop_expects_results_ref: HashSet<String>,
    project_id: ProjectId,
    reconciliation_inputs: Option<MechanicalAutomationInputs>,
    reconciliation_nodes: BTreeMap<String, ActionNode>,
    observed_outputs: HashMap<String, Value>,
    node_operations: BTreeMap<String, String>,
    node_timeouts: BTreeMap<String, u64>,
    node_scopes: BTreeMap<String, String>,
    confirmed_keys: HashSet<String>,
    abandoned_keys: HashSet<String>,
    ev_tx: &'a mpsc::Sender<EventCursor>,
    expiration: Option<EventCursor>,
    interrupted: bool,
    pause_requested: bool,
}

impl<'a> DurableReplayPort<'a> {
    fn new(
        runtime: &'a MechanicalReplayRuntime,
        state: &MechanicalReplayState,
        active: &unleash_store::ActiveMechanicalReservation,
        definition: &Definition,
        ev_tx: &'a mpsc::Sender<EventCursor>,
    ) -> Self {
        let mut node_operations = BTreeMap::new();
        let mut node_timeouts = BTreeMap::new();
        let mut reconciliation_nodes = BTreeMap::new();
        let mut node_scopes = BTreeMap::new();
        for node in definition.body().walk() {
            if let NodeKind::Action(action) = node.kind() {
                if action.operation().id.as_str() == "demo.data.reconcile" {
                    reconciliation_nodes.insert(node.id().as_str().to_owned(), action.clone());
                }
                node_timeouts.insert(
                    node.id().as_str().to_owned(),
                    action.timeout_seconds().get(),
                );
                node_operations.insert(
                    node.id().as_str().to_owned(),
                    action.operation().id.as_str().to_owned(),
                );
                node_scopes.insert(
                    node.id().as_str().to_owned(),
                    action.scope_key().as_str().to_owned(),
                );
            }
        }
        let mut loop_next_index = HashMap::new();
        let mut loop_batch_start = HashMap::new();
        let mut loop_data_revision_refs = HashMap::new();
        let loop_results_by_item = HashMap::new();
        let mut loop_expects_results_ref = HashSet::new();
        for c in &state.cursors {
            let _ =
                loop_next_index.insert(c.loop_id.clone(), u64::try_from(c.next_index).unwrap_or(0));
            let _ = loop_batch_start
                .insert(c.loop_id.clone(), u64::try_from(c.batch_start).unwrap_or(0));
            if let Some(ref rev_ref) = c.data_revision_ref {
                let _ = loop_data_revision_refs.insert(c.loop_id.clone(), rev_ref.clone());
            }
            if c.item_results_ref.is_some() {
                let _ = loop_expects_results_ref.insert(c.loop_id.clone());
            }
        }
        let mut confirmed_keys = HashSet::new();
        let mut abandoned_keys = HashSet::new();
        for act in &state.actions {
            let Some(key) = act.provider_idempotency_key.as_ref() else {
                continue;
            };
            match (act.state.as_str(), act.disposition.as_deref()) {
                ("observed_success", _)
                | ("outcome_unknown", Some("external_effect_confirmed_by_evidence")) => {
                    let _ = confirmed_keys.insert(key.clone());
                }
                ("outcome_unknown", Some("abandon_effect")) => {
                    let _ = abandoned_keys.insert(key.clone());
                }
                _ => {}
            }
        }
        Self {
            runtime,
            run_id: state.run_id,
            step_id: state.step_id,
            worker_id: state.worker.replay_worker_id,
            lease_id: active.lease_id,
            fence: active.fence,
            visited_loops: BTreeSet::new(),
            committed_parallel_joins: state.committed_parallel_joins.clone(),
            stopped_loops: Vec::new(),
            body_results: None,
            loop_next_index,
            loop_batch_start,
            loop_data_revision_refs,
            loop_results_by_item,
            loop_expects_results_ref,
            project_id: state.project_id,
            reconciliation_inputs: state.automation.clone(),
            reconciliation_nodes,
            observed_outputs: state
                .actions
                .iter()
                .filter_map(|action| {
                    Some((
                        action.provider_idempotency_key.clone()?,
                        action.outputs.clone()?,
                    ))
                })
                .collect(),
            node_operations,
            node_timeouts,
            node_scopes,
            confirmed_keys,
            abandoned_keys,
            ev_tx,
            expiration: None,
            interrupted: false,
            pause_requested: false,
        }
    }

    fn check_interrupted_on_err<T>(
        &mut self,
        res: Result<T, StoreError>,
    ) -> Result<T, AutomationError> {
        match res {
            Ok(v) => Ok(v),
            Err(err @ StoreError::ReplayExpired { cursor }) => {
                self.expiration = Some(cursor);
                Err(map_store_err_to_automation(err))
            }
            Err(err) => {
                self.checkpoint_poll()?;
                Err(map_store_err_to_automation(err))
            }
        }
    }

    fn handle_finish_action_result(
        &mut self,
        action_id: ActionId,
        res: Result<EventCursor, StoreError>,
    ) -> Result<EventCursor, AutomationError> {
        match res {
            Ok(cursor) => Ok(cursor),
            Err(StoreError::ReplayExpired { .. }) => self.check_interrupted_on_err(res),
            Err(err) => {
                tracing::error!(
                    run_id = %self.run_id,
                    %action_id,
                    error = %err,
                    "échec de clôture post-dispatch d'une action mécanique : bascule stricte en outcome_unknown"
                );
                match self.runtime.store.mark_mechanical_action_outcome_unknown(
                    action_id,
                    self.worker_id,
                    self.lease_id,
                    self.fence,
                ) {
                    Ok(cursor) => {
                        let _ = self.ev_tx.blocking_send(cursor);
                    }
                    Err(promote_err) => {
                        tracing::error!(
                            run_id = %self.run_id,
                            %action_id,
                            error = %promote_err,
                            "promotion directe outcome_unknown en échec ; le blocage du run bloquera la place"
                        );
                    }
                }
                Err(AutomationError::UnresolvedEffect {
                    effect_key: action_id.to_string(),
                })
            }
        }
    }

    fn begin_action(
        &mut self,
        leaf_id: &str,
        fallback_scope: &str,
        effect_key: &str,
    ) -> Result<BeginMechanicalActionOutcome, AutomationError> {
        self.checkpoint_poll()?;
        let action_type = self
            .node_operations
            .get(leaf_id)
            .cloned()
            .unwrap_or_else(|| format!("replay.{leaf_id}"));
        let scope_key = self
            .node_scopes
            .get(leaf_id)
            .map_or(fallback_scope, String::as_str)
            .to_owned();
        let payload_bytes = effect_key
            .as_bytes()
            .get(..MAX_LOCAL_PAYLOAD_BYTES)
            .unwrap_or(effect_key.as_bytes());
        let req = BeginMechanicalActionRequest {
            definition_node_id: Some(leaf_id.to_owned()),
            run_id: self.run_id,
            step_id: self.step_id,
            replay_worker_id: self.worker_id,
            lease_id: self.lease_id,
            fence: self.fence,
            action_type,
            scope_key,
            provider_idempotency_key: effect_key.to_owned(),
            payload_hash: Sha256Digest::from_bytes(payload_bytes),
        };
        let res = self
            .runtime
            .store
            .begin_timed_replay_action(req, self.node_timeouts.get(leaf_id).copied());
        self.check_interrupted_on_err(res)
    }
}

/// Reuse the dispatch implementation check for the descriptive editor catalogue.
pub(super) fn validate_builtin_replay_action_implementation(
    operation_id: &str,
) -> Result<(), AutomationError> {
    if operation_id == "demo.data.render" {
        return Err(AutomationError::ContractViolation {
            reason: "demo.data.render v1 : aucun producteur de rendu local disponible ; aucun artefact produit".to_owned(),
        });
    }
    Ok(())
}

impl ReplayActionPort for DurableReplayPort<'_> {
    fn on_block_entered(
        &mut self,
        node_id: &str,
        _node_kind: &'static str,
        iteration_vector: &[u32],
        step_attempt: u32,
    ) -> Result<(), AutomationError> {
        let res = self.runtime.store.record_mechanical_block_activation(
            unleash_store::RecordMechanicalBlockActivationRequest {
                run_id: self.run_id,
                replay_worker_id: self.worker_id,
                lease_id: self.lease_id,
                fence: self.fence,
                definition_node_id: node_id.to_owned(),
                iteration_vector: iteration_vector.to_vec(),
                step_attempt,
            },
        );
        self.check_interrupted_on_err(res)?;
        Ok(())
    }

    fn committed_parallel_join(
        &mut self,
        join_activation_key: &str,
    ) -> Option<CommittedParallelJoin> {
        let decision = self
            .committed_parallel_joins
            .get(join_activation_key)?
            .clone();
        for loop_id in &decision.visited_loops {
            let _ = self.visited_loops.insert(loop_id.clone());
        }
        for stopped in &decision.stopped_loops {
            if !self
                .stopped_loops
                .iter()
                .any(|existing| existing.loop_id == stopped.loop_id)
            {
                self.stopped_loops.push(stopped.clone());
            }
        }
        Some(decision)
    }

    fn on_parallel_join_committed(
        &mut self,
        decision: &CommittedParallelJoin,
    ) -> Result<(), AutomationError> {
        let res = self
            .runtime
            .store
            .record_mechanical_parallel_join_committed(
                self.run_id,
                self.worker_id,
                self.lease_id,
                self.fence,
                decision,
            );
        let _ = self.check_interrupted_on_err(res)?;
        let _ = self
            .committed_parallel_joins
            .insert(decision.join_activation_key.clone(), decision.clone());
        Ok(())
    }

    fn on_parallel_losing_branch_loops_stopped(
        &mut self,
        stopped: &[StoppedForEachLoop],
    ) -> Result<(), AutomationError> {
        for entry in stopped {
            if !self
                .stopped_loops
                .iter()
                .any(|existing| existing.loop_id == entry.loop_id)
            {
                self.stopped_loops.push(entry.clone());
            }
        }
        Ok(())
    }

    fn on_body_closed_results(&mut self, results: &BTreeMap<String, Value>) {
        let mut map = serde_json::Map::with_capacity(results.len());
        for (k, v) in results {
            let _ = map.insert(k.clone(), v.clone());
        }
        self.body_results = Some(map);
    }

    // FIAB-1433 : seule l’entrée de boucle fournit la clé exacte de son activation.

    fn on_for_each_loop_started(
        &mut self,
        loop_activation_key: &str,
        data_digest: &str,
        item_count: usize,
        data_revision_ref: &str,
    ) -> Result<(), AutomationError> {
        let _ = self.visited_loops.insert(loop_activation_key.to_owned());
        let _ = self
            .loop_data_revision_refs
            .insert(loop_activation_key.to_owned(), data_revision_ref.to_owned());
        let count_u64 = u64::try_from(item_count).unwrap_or(u64::MAX);
        let res = self.runtime.store.ensure_for_each_cursor(
            self.run_id,
            self.step_id,
            loop_activation_key,
            self.worker_id,
            self.lease_id,
            self.fence,
            data_digest,
            data_revision_ref,
            count_u64,
        );
        self.check_interrupted_on_err(res)?;
        self.loop_next_index
            .entry(loop_activation_key.to_owned())
            .or_insert(0);
        self.loop_batch_start
            .entry(loop_activation_key.to_owned())
            .or_insert(0);
        Ok(())
    }

    fn validate_action_implementation(&self, leaf_id: &str) -> Result<(), AutomationError> {
        if let Some(operation) = self.node_operations.get(leaf_id) {
            validate_builtin_replay_action_implementation(operation)?;
        }
        Ok(())
    }

    fn observed_outputs(&self, effect_key: &str) -> Option<Value> {
        self.observed_outputs.get(effect_key).cloned()
    }

    fn checkpoint_poll(&mut self) -> Result<(), AutomationError> {
        if !self.runtime.accepting() {
            self.interrupted = true;
            self.pause_requested = false;
            return Err(AutomationError::HumanStepRequired {
                reason: "daemon en cours de drainage".to_owned(),
            });
        }
        let run_str = self.run_id.to_string();
        let state = self
            .runtime
            .store
            .read_snapshot(|conn, _| {
                Ok(conn
                    .query_row(
                        "SELECT state FROM workflow_runs WHERE run_id = ?1",
                        [&run_str],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?)
            })
            .map_err(map_store_err_to_automation)?;
        if state.as_deref() != Some("running") {
            self.interrupted = true;
            self.pause_requested = state.as_deref() == Some("blocked");
            return Err(AutomationError::HumanStepRequired {
                reason: "interruption coopérative du run mécanique".to_owned(),
            });
        }
        Ok(())
    }

    fn execute_item(
        &mut self,
        step_id: &str,
        index: usize,
        item: &Value,
        scope_key: &str,
    ) -> Result<ActionInvocationOutcome, AutomationError> {
        let key = format!("{step_id}:item:{index}");
        self.execute_item_with_key(step_id, index, item, scope_key, &key)
    }

    fn execute_item_with_key(
        &mut self,
        leaf_id: &str,
        index: usize,
        _item: &Value,
        scope_key: &str,
        effect_key: &str,
    ) -> Result<ActionInvocationOutcome, AutomationError> {
        self.validate_action_implementation(leaf_id)?;
        let is_observation = self
            .node_operations
            .get(leaf_id)
            .is_some_and(|operation| operation == "demo.data.observe");
        let mutation_count = u64::from(!is_observation);
        if self.abandoned_keys.contains(effect_key) {
            return Err(AutomationError::PermissionDenied {
                reason: format!(
                    "effet `{effect_key}` abandonné par décision abandon_effect : re-dispatch interdit"
                ),
            });
        }
        if self.reconciliation_nodes.contains_key(leaf_id) {
            return self.execute_reconciliation(leaf_id, effect_key, None);
        }
        if self.confirmed_keys.contains(effect_key) {
            return Ok(ActionInvocationOutcome {
                target: TargetObservation::UniqueMatch {
                    target_id: format!("replay:{leaf_id}:{index}"),
                    business_identity: format!("row-{index}"),
                },
                effect: EffectStatus::Succeeded,
                mutation_count,
            });
        }
        let BeginMechanicalActionOutcome::Dispatched { action_id, .. } =
            self.begin_action(leaf_id, scope_key, effect_key)?
        else {
            let _ = self.confirmed_keys.insert(effect_key.to_owned());
            return Ok(ActionInvocationOutcome {
                target: TargetObservation::UniqueMatch {
                    target_id: format!("replay:{leaf_id}:{index}"),
                    business_identity: format!("row-{index}"),
                },
                effect: EffectStatus::Succeeded,
                mutation_count,
            });
        };

        let request = FinishMechanicalItemActionRequest {
            action_id,
            replay_worker_id: self.worker_id,
            lease_id: self.lease_id,
            fence: self.fence,
            outcome_state: "observed_success".to_owned(),
            advance_item: None,
        };
        let observed_outputs = is_observation.then(|| serde_json::json!({"mutation_count": 0}));
        let cursor_res = if let Some(outputs) = observed_outputs.as_ref() {
            self.runtime
                .store
                .finish_mechanical_item_action_with_outputs(request, outputs.clone())
        } else {
            self.runtime.store.finish_mechanical_item_action(request)
        };
        let cursor = self.handle_finish_action_result(action_id, cursor_res)?;
        let _ = self.ev_tx.blocking_send(cursor);
        let _ = self.confirmed_keys.insert(effect_key.to_owned());
        if let Some(outputs) = observed_outputs {
            self.observed_outputs.insert(effect_key.to_owned(), outputs);
        }
        Ok(ActionInvocationOutcome {
            target: TargetObservation::UniqueMatch {
                target_id: format!("replay:{leaf_id}:{index}"),
                business_identity: format!("row-{index}"),
            },
            effect: EffectStatus::Succeeded,
            mutation_count,
        })
    }

    fn on_for_each_item_completed(
        &mut self,
        loop_id: &str,
        item_index: usize,
        batch_size: usize,
        has_after_batch: bool,
    ) -> Result<(), AutomationError> {
        let idx_u64 = u64::try_from(item_index).unwrap_or(u64::MAX);
        let cur_next = self.loop_next_index.get(loop_id).copied().unwrap_or(0);
        if idx_u64 < cur_next {
            return Ok(());
        }
        let adv_res = self
            .runtime
            .store
            .advance_confirmed_for_each_cursor_for_loop(
                self.run_id,
                self.step_id,
                Some(loop_id),
                self.worker_id,
                self.lease_id,
                self.fence,
                ItemCursorAdvance {
                    item_index: idx_u64,
                    batch_size: u64::try_from(batch_size.max(1)).unwrap_or(1),
                    has_after_batch,
                    item_results_ref: None,
                },
            );
        if let Some(cursor) = self.check_interrupted_on_err(adv_res)? {
            let _ = self
                .loop_next_index
                .insert(loop_id.to_owned(), idx_u64.saturating_add(1));
            let _ = self.ev_tx.blocking_send(cursor);
        }
        Ok(())
    }

    fn on_for_each_item_completed_with_results(
        &mut self,
        loop_activation_key: &str,
        item_index: usize,
        batch_size: usize,
        has_after_batch: bool,
        batch_start: usize,
        batch_results: &[Value],
    ) -> Result<Option<String>, AutomationError> {
        let idx_u64 = u64::try_from(item_index).unwrap_or(u64::MAX);
        if let Some(&cur_next) = self.loop_next_index.get(loop_activation_key)
            && idx_u64 < cur_next
        {
            if !self.loop_results_by_item.contains_key(loop_activation_key) {
                let loaded = self.runtime.store.confirmed_item_ref_entries(
                    self.run_id,
                    self.step_id,
                    loop_activation_key,
                );
                let refs = self.check_interrupted_on_err(loaded)?;
                let _ = self
                    .loop_results_by_item
                    .insert(loop_activation_key.to_owned(), refs);
            }
            let Some(entries) = self.loop_results_by_item.get(loop_activation_key) else {
                return Err(AutomationError::ContractViolation {
                    reason: format!(
                        "Référence de résultat absente pour {loop_activation_key} à {idx_u64}"
                    ),
                });
            };
            return match entries.get(&idx_u64) {
                Some(Some(item_ref)) => Ok(Some(item_ref.clone())),
                Some(None)
                    if !self.loop_expects_results_ref.contains(loop_activation_key)
                        && !entries.values().any(Option::is_some) =>
                {
                    Ok(None)
                }
                _ => Err(AutomationError::ContractViolation {
                    reason: format!(
                        "Référence de résultat absente pour {loop_activation_key} à {idx_u64}"
                    ),
                }),
            };
        }
        let data_rev_ref = self
            .loop_data_revision_refs
            .get(loop_activation_key)
            .cloned()
            .unwrap_or_default();
        let pub_res = self
            .runtime
            .store
            .publish_for_each_item_results_and_advance(
                self.run_id,
                self.step_id,
                loop_activation_key,
                &data_rev_ref,
                self.worker_id,
                self.lease_id,
                self.fence,
                ItemCursorAdvance {
                    item_index: idx_u64,
                    batch_size: u64::try_from(batch_size.max(1)).unwrap_or(1),
                    has_after_batch,
                    item_results_ref: None,
                },
                batch_start,
                batch_results,
            );
        let (item_results_ref, cursor_opt) = self.check_interrupted_on_err(pub_res)?;
        if let Some(cursor) = cursor_opt {
            let _ = self
                .loop_next_index
                .insert(loop_activation_key.to_owned(), idx_u64.saturating_add(1));
            let _ = self.ev_tx.blocking_send(cursor);
        }
        Ok(Some(item_results_ref))
    }

    fn execute_batch_hook(
        &mut self,
        step_id: &str,
        batch: &BatchSummary,
    ) -> Result<(), AutomationError> {
        let key = format!("{step_id}:batch:{}", batch.start_index);
        self.execute_batch_hook_with_key(step_id, batch, &key)
    }

    fn execute_batch_hook_with_key(
        &mut self,
        leaf_id: &str,
        batch: &BatchSummary,
        effect_key: &str,
    ) -> Result<(), AutomationError> {
        self.validate_action_implementation(leaf_id)?;
        self.checkpoint_poll()?;
        if self.abandoned_keys.contains(effect_key) {
            return Err(AutomationError::PermissionDenied {
                reason: format!(
                    "effet `{effect_key}` abandonné par décision abandon_effect : re-dispatch interdit"
                ),
            });
        }
        if self.reconciliation_nodes.contains_key(leaf_id) {
            return self
                .execute_reconciliation(leaf_id, effect_key, Some(batch))
                .map(|_| ());
        }
        if self.confirmed_keys.contains(effect_key) {
            return Ok(());
        }
        let BeginMechanicalActionOutcome::Dispatched { action_id, .. } =
            self.begin_action(leaf_id, "selected.exports", effect_key)?
        else {
            let _ = self.confirmed_keys.insert(effect_key.to_owned());
            return Ok(());
        };
        if self
            .node_operations
            .get(leaf_id)
            .is_some_and(|id| id == "demo.data.observe")
        {
            let outputs = serde_json::json!({"mutation_count": 0});
            let observed = self
                .runtime
                .store
                .finish_mechanical_item_action_with_outputs(
                    FinishMechanicalItemActionRequest {
                        action_id,
                        replay_worker_id: self.worker_id,
                        lease_id: self.lease_id,
                        fence: self.fence,
                        outcome_state: "observed_success".to_owned(),
                        advance_item: None,
                    },
                    outputs.clone(),
                );
            let cursor = self.handle_finish_action_result(action_id, observed)?;
            let _ = self.ev_tx.blocking_send(cursor);
            let _ = self.confirmed_keys.insert(effect_key.to_owned());
            let _ = self.observed_outputs.insert(effect_key.to_owned(), outputs);
            return Ok(());
        }
        let end_exclusive = u64::try_from(batch.end_exclusive).unwrap_or(u64::MAX);
        let cursor_res = self.runtime.store.finish_mechanical_after_batch_action(
            FinishMechanicalAfterBatchRequest {
                action_id,
                step_id: self.step_id,
                replay_worker_id: self.worker_id,
                lease_id: self.lease_id,
                fence: self.fence,
                outcome_state: "observed_success".to_owned(),
                end_exclusive,
            },
        );
        let cursor = self.handle_finish_action_result(action_id, cursor_res)?;
        let _ = self.ev_tx.blocking_send(cursor);
        let _ = self.confirmed_keys.insert(effect_key.to_owned());
        Ok(())
    }

    fn on_for_each_batch_completed(
        &mut self,
        loop_id: &str,
        batch: &BatchSummary,
    ) -> Result<(), AutomationError> {
        let end_exclusive = u64::try_from(batch.end_exclusive).unwrap_or(u64::MAX);
        let cur_batch_start = self.loop_batch_start.get(loop_id).copied().unwrap_or(0);
        if end_exclusive <= cur_batch_start {
            return Ok(());
        }
        let close_res = self
            .runtime
            .store
            .close_confirmed_after_batch_cursor_for_loop(
                self.run_id,
                self.step_id,
                Some(loop_id),
                self.worker_id,
                self.lease_id,
                self.fence,
                end_exclusive,
            );
        if let Some(cursor) = self.check_interrupted_on_err(close_res)? {
            let _ = self
                .loop_batch_start
                .insert(loop_id.to_owned(), end_exclusive);
            let _ = self.ev_tx.blocking_send(cursor);
        }
        Ok(())
    }

    fn on_for_each_loop_completed(
        &mut self,
        loop_activation_key: &str,
        data_revision_ref: &str,
        all_item_results: &[Value],
    ) -> Result<Option<String>, AutomationError> {
        let res = self.runtime.store.publish_for_each_final_item_results(
            self.run_id,
            self.step_id,
            loop_activation_key,
            data_revision_ref,
            self.worker_id,
            self.lease_id,
            self.fence,
            all_item_results,
        );
        let final_ref = self.check_interrupted_on_err(res)?;
        Ok(Some(final_ref))
    }
}

fn map_store_err_to_automation(err: StoreError) -> AutomationError {
    match err {
        StoreError::ActionOutcomeUnknown { action_id, .. } => AutomationError::UnresolvedEffect {
            effect_key: action_id.to_string(),
        },
        StoreError::WorkflowActivationBudgetExhausted => {
            AutomationError::ActivationBudgetExhausted {
                reason: "budget d'activations d'étapes épuisé".to_owned(),
            }
        }
        other => AutomationError::ContractViolation {
            reason: other.to_string(),
        },
    }
}

async fn complete_run_and_notify(
    runtime: &MechanicalReplayRuntime,
    run_id: RunId,
    worker_id: ReplayWorkerId,
    active: &unleash_store::ActiveMechanicalReservation,
    options: CompleteMechanicalReplayOptions,
) {
    let store = Arc::clone(&runtime.store);
    let res_id = active.reservation_id;
    let lease_id = active.lease_id;
    let fence = active.fence;
    let res = tokio::task::spawn_blocking(move || {
        store.complete_mechanical_replay_run_with_options(
            run_id, worker_id, res_id, lease_id, fence, options,
        )
    })
    .await;
    match res {
        Ok(Ok(cursor) | Err(StoreError::ReplayExpired { cursor })) => {
            runtime.publish_cursor(cursor, 4).await;
            stream_notify(runtime.stream_id).notify_waiters();
            runtime.wake_scheduler();
        }
        Ok(Err(err)) => {
            tracing::error!(
                %run_id,
                %worker_id,
                %err,
                "Échec de clôture mécanique du run ; libération explicite du worker et de la réservation"
            );
            fail_run_and_notify(
                runtime,
                run_id,
                worker_id,
                active,
                "REPLAY_COMPLETION_FAILED",
                &err.to_string(),
            )
            .await;
        }
        Err(join_err) => {
            tracing::error!(%run_id, %worker_id, %join_err, "Tâche de clôture mécanique interrompue");
            fail_run_and_notify(
                runtime,
                run_id,
                worker_id,
                active,
                "REPLAY_COMPLETION_FAILED",
                &join_err.to_string(),
            )
            .await;
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Suspension atomique NeedEvidence avec identité de nœud et portée"
)]
async fn suspend_run_for_evidence(
    runtime: &MechanicalReplayRuntime,
    run_id: RunId,
    worker_id: ReplayWorkerId,
    active: &unleash_store::ActiveMechanicalReservation,
    node_id: String,
    node_kind: &'static str,
    activation_scope: String,
    reason: String,
) {
    let store = Arc::clone(&runtime.store);
    let res_id = active.reservation_id;
    let lease_id = active.lease_id;
    let fence = active.fence;
    let res = tokio::task::spawn_blocking(move || {
        store.suspend_mechanical_replay_for_evidence(SuspendReplayForEvidenceRequest {
            run_id,
            replay_worker_id: worker_id,
            reservation_id: res_id,
            lease_id,
            fence,
            node_id,
            node_kind: node_kind.to_owned(),
            activation_scope,
            reason,
        })
    })
    .await;
    match res {
        Ok(Ok(cursor) | Err(StoreError::ReplayExpired { cursor })) => {
            runtime.publish_cursor(cursor, 4).await;
            stream_notify(runtime.stream_id).notify_waiters();
            runtime.wake_scheduler();
        }
        Ok(Err(err)) => {
            tracing::error!(
                %run_id,
                %worker_id,
                %err,
                "Échec de suspension NeedEvidence du run mécanique"
            );
            fail_run_and_notify(
                runtime,
                run_id,
                worker_id,
                active,
                "NEED_EVIDENCE_SUSPEND_FAILED",
                &err.to_string(),
            )
            .await;
        }
        Err(join_err) => {
            tracing::error!(
                %run_id,
                %worker_id,
                %join_err,
                "Tâche de suspension NeedEvidence interrompue"
            );
        }
    }
}

async fn checkpoint_interrupted_run(
    runtime: &MechanicalReplayRuntime,
    worker_id: ReplayWorkerId,
    active: &unleash_store::ActiveMechanicalReservation,
    pause_requested: bool,
) {
    let store = Arc::clone(&runtime.store);
    let res_id = active.reservation_id;
    let lease_id = active.lease_id;
    let fence = active.fence;
    if let Ok(Ok(cursor)) = tokio::task::spawn_blocking(move || {
        store.checkpoint_mechanical_replay_worker(
            worker_id,
            res_id,
            lease_id,
            fence,
            WaitReason::WaitingOwner,
            pause_requested,
        )
    })
    .await
    {
        runtime.publish_cursor(cursor, 2).await;
        stream_notify(runtime.stream_id).notify_waiters();
        runtime.wake_scheduler();
    }
}

async fn block_run_on_unknown(
    runtime: &MechanicalReplayRuntime,
    run_id: RunId,
    worker_and_active: Option<(ReplayWorkerId, &unleash_store::ActiveMechanicalReservation)>,
    effect_key: &str,
    detail: &str,
) {
    let store = Arc::clone(&runtime.store);
    let effect_s = effect_key.to_owned();
    let detail_s = detail.to_owned();
    let (worker_id, res_lease) = match worker_and_active {
        Some((wid, active)) => (
            Some(wid),
            Some((active.reservation_id, active.lease_id, active.fence)),
        ),
        None => (None, None),
    };
    if let Ok(Ok(Some(cursor))) = tokio::task::spawn_blocking(move || {
        let wid = match worker_id {
            Some(w) => w,
            None => {
                store
                    .inspect_mechanical_replay_state(run_id)?
                    .worker
                    .replay_worker_id
            }
        };
        store
            .fail_or_block_mechanical_replay_run(
                run_id,
                wid,
                res_lease,
                &format!("ACTION_OUTCOME_UNKNOWN:{effect_s}"),
                &detail_s,
                true,
            )
            .map(Some)
    })
    .await
    {
        runtime.publish_cursor(cursor, 2).await;
        runtime.wake_scheduler();
    }
}

async fn fail_run_and_notify(
    runtime: &MechanicalReplayRuntime,
    run_id: RunId,
    worker_id: ReplayWorkerId,
    active: &unleash_store::ActiveMechanicalReservation,
    code: &str,
    message: &str,
) {
    let store = Arc::clone(&runtime.store);
    let res_lease = Some((active.reservation_id, active.lease_id, active.fence));
    let code_s = code.to_owned();
    let msg_s = message.to_owned();
    if let Ok(Ok(cursor)) = tokio::task::spawn_blocking(move || {
        store.fail_or_block_mechanical_replay_run(
            run_id, worker_id, res_lease, &code_s, &msg_s, false,
        )
    })
    .await
    {
        runtime.publish_cursor(cursor, 2).await;
        stream_notify(runtime.stream_id).notify_waiters();
        runtime.wake_scheduler();
    }
}

#[cfg(test)]
#[expect(
    clippy::too_many_lines,
    reason = "Tests déterministes du pilote replay avant démarrage"
)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeMap;
    use unleash_domain::{
        ActorId, CommandId, CompletionPolicy, DaemonInstanceId, MissionId, MissionState, PoolId,
        ProjectId, RequestId, Revision, RunState,
    };
    use unleash_protocol::{
        CommandEnvelope, EventEnvelope, ProtocolVersion, ReceiptState, canonicalize_to_vec,
    };
    use unleash_store::{
        AdmissionDecision, AdmissionOutcome, AdmissionUnit, AggregateKind, CallerAuthority,
        CallerRole, CommandMutation, CommitCommandRequest, ExecutionPoolParams,
        PrepareObjectRequest, PublishObjectReferenceRequest, StoreConfig, WriteCriticality,
        budgets::BudgetReservationRequest,
        ensure_global_execution_pool_tx,
        workflow_simulations::{CancelRunRequest, PauseRunRequest, ResumeRunRequest},
    };
    use unleash_testkit::local_test_dir;
    use uuid::Uuid;

    const DRIVER_WF_VERSION: &str = "wf.driver.test:v1";

    struct DriverTestBench {
        dir: tempfile::TempDir,
        caller: CallerAuthority,
        project: ProjectId,
        mission: MissionId,
        pool: PoolId,
        scope_hash: Sha256Digest,
        runtime: MechanicalReplayRuntime,
        next_seq: u128,
    }

    fn retain_test_object(
        store: &UnleashStore,
        bytes: &[u8],
        kind: &str,
        owner: &str,
        field: &str,
    ) -> Sha256Digest {
        let hash = Sha256Digest::from_bytes(bytes);
        let prepared = store
            .prepare_object(PrepareObjectRequest {
                object_hash: hash,
                byte_length: u64::try_from(bytes.len()).unwrap(),
                media_type: "application/json".to_owned(),
                owner_kind: kind.to_owned(),
                owner_id: owner.to_owned(),
            })
            .unwrap();
        store.write_prepared_object_bytes(&prepared, bytes).unwrap();
        store
            .publish_owned_object_reference(PublishObjectReferenceRequest {
                pin_id: prepared.pin_id,
                object_hash: prepared.object_hash,
                object_generation: prepared.object_generation,
                owner_kind: kind.to_owned(),
                owner_id: owner.to_owned(),
                source_field: field.to_owned(),
            })
            .unwrap();
        hash
    }

    impl DriverTestBench {
        fn new(prefix: &str) -> Self {
            let dir = local_test_dir(prefix).unwrap();
            let cfg = StoreConfig::new(dir.path());
            Self::new_with_dir_and_config(dir, cfg)
        }

        fn new_with_dir_and_config(dir: tempfile::TempDir, cfg: StoreConfig) -> Self {
            Self::new_with_definition(dir, cfg, None)
        }

        fn new_with_definition(
            dir: tempfile::TempDir,
            cfg: StoreConfig,
            definition: Option<Value>,
        ) -> Self {
            let has_reconciliation_scope = definition.is_some();
            let store = Arc::new(UnleashStore::open(cfg).unwrap());
            let (_, prev, ev) = store
                .enter_daemon_recovery("boot-driver-1", DaemonInstanceId::from_u128(0x00D0_0001))
                .unwrap();
            store
                .finish_daemon_recovery(prev, ev.event_id, Vec::new())
                .unwrap();

            let ids = Arc::clone(&store.config().id_generator);
            store
                .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
                    ensure_global_execution_pool_tx(tx, ids.as_ref())
                })
                .unwrap();
            let pool = store.global_execution_pool_id().unwrap();
            store
                .configure_execution_pool(ExecutionPoolParams {
                    pool_id: pool,
                    requested_limit: 1,
                    ..ExecutionPoolParams::default()
                })
                .unwrap();

            let actor = ActorId::new("user:replay-driver-test").unwrap();
            store
                .register_principal(actor.as_str(), "user", actor.as_str())
                .unwrap();
            let caller = CallerAuthority {
                actor_id: actor.clone(),
                role: CallerRole::HumanOperator,
            };
            let project = ProjectId::from_u128(0xD500_0001);
            let mission = MissionId::from_u128(0xD500_0002);
            let daemon = store.daemon_state().unwrap();
            let (drain_started_tx, _) = watch::channel(false);
            let runtime = MechanicalReplayRuntime {
                store: Arc::clone(&store),
                subscriptions: SubscriptionHub::new(64),
                last_published_seq: Arc::new(AsyncMutex::new(None)),
                activity: BrokerActivity::new(),
                workers: ManagedWorkers::default(),
                drain_started_tx,
                mode: Arc::new(RwLock::new(DaemonMode::Ready)),
                stream_id: daemon.stream_id,
            };

            let workflow = definition.unwrap_or_else(|| {
                json!({
                    "schema_version": "unleash.workflow.v1.2",
                    "workflow_id": "wf.driver.test",
                    "version": 1,
                    "name": "Driver pre-start test",
                    "description": "Synthetic local observation workflow; no model.",
                    "model_policy": "forbidden",
                    "bindings": {},
                    "budget": {
                        "max_duration_seconds": 60,
                        "max_step_activations": 10,
                        "max_llm_calls": 0,
                        "max_output_tokens": 0,
                        "max_cost_microusd": 0,
                        "max_agent_executions": 0,
                        "max_concurrent_action_executions": 1
                    },
                    "body": {
                        "id": "journey",
                        "kind": "sequence",
                        "steps": [{
                            "id": "observe_0",
                            "kind": "action",
                            "operation": {"id": "demo.data.observe", "version": 1},
                            "contract_profile": {"id": "demo.contract.observe", "version": 1},
                            "scope_key": "implementation",
                            "inputs": {},
                            "timeout_seconds": 5,
                            "max_attempts": 1,
                            "retry_policy": "never"
                        }]
                    },
                    "completion": {
                        "success_when": {
                            "op": "eq",
                            "path": "/results/journey/status",
                            "value": "succeeded"
                        }
                    }
                })
            });
            let wf_bytes = canonicalize_to_vec(&workflow).unwrap();
            let wf_hash = retain_test_object(
                &store,
                &wf_bytes,
                "workflow_version",
                DRIVER_WF_VERSION,
                "content_hash",
            );

            let scope_key = if has_reconciliation_scope {
                "selected.exports"
            } else {
                "implementation"
            };
            let scope_doc = json!({
                "schema_version": 1,
                "mission_id": mission,
                "mission_revision": 1,
                "scopes": {(scope_key): {"scope_id": project, "scope_revision": 1}},
            });
            let scope_bytes = canonicalize_to_vec(&scope_doc).unwrap();
            let scope_hash = retain_test_object(
                &store,
                &scope_bytes,
                "mission",
                &mission.to_string(),
                "scope_manifest:1",
            );

            let bench = Self {
                dir,
                caller: caller.clone(),
                project,
                mission,
                pool,
                scope_hash,
                runtime,
                next_seq: 100,
            };
            store
                .commit_command(CommitCommandRequest {
                    actor_id: actor.clone(),
                    envelope: bench.make_env(
                        1,
                        project.as_uuid(),
                        Revision::INITIAL,
                        "CreateProject",
                        json!({}),
                    ),
                    target_aggregate: AggregateKind::Project,
                    operation_id: None,
                    receipt_state: ReceiptState::Completed,
                    result_ref: None,
                    retention_days_override: None,
                    fence_assertion: None,
                    mutation: CommandMutation::CreateProject {
                        project_id: project,
                        name: "driver fixture".to_owned(),
                        weight: 1,
                    },
                    events: vec![],
                    capacity_reservations: vec![],
                    budget_reservations: vec![],
                })
                .unwrap();
            store
                .commit_command(CommitCommandRequest {
                    actor_id: actor.clone(),
                    envelope: bench.make_env(
                        2,
                        mission.as_uuid(),
                        Revision::INITIAL,
                        "CreateMission",
                        json!({}),
                    ),
                    target_aggregate: AggregateKind::Mission,
                    operation_id: None,
                    receipt_state: ReceiptState::Completed,
                    result_ref: None,
                    retention_days_override: None,
                    fence_assertion: None,
                    mutation: CommandMutation::CreateMission {
                        mission_id: mission,
                        goal_id: None,
                        project_id: project,
                        owner_principal_id: Some(actor.as_str().to_owned()),
                        owner_agent_id: None,
                        completion_policy: CompletionPolicy::Mechanical,
                        state: MissionState::Active,
                    },
                    events: vec![],
                    capacity_reservations: vec![],
                    budget_reservations: vec![],
                })
                .unwrap();
            store
                .register_workflow_version(DRIVER_WF_VERSION, "published", wf_hash)
                .unwrap();
            bench
        }

        fn alloc_seq(&mut self) -> u128 {
            self.next_seq += 1;
            self.next_seq
        }

        fn make_env(
            &self,
            seq: u128,
            aggregate_id: Uuid,
            expected_revision: Revision,
            command_type: &str,
            payload: Value,
        ) -> CommandEnvelope {
            CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(seq),
                command_id: CommandId::from_u128(seq),
                authority_generation: self.runtime.store.active_authority_generation().unwrap(),
                actor_ref: Some(self.caller.actor_id.to_string()),
                project_id: Some(self.project),
                aggregate_id,
                expected_revision,
                command_type: command_type.to_owned(),
                payload: serde_json::from_value(payload).unwrap(),
            }
        }

        fn create_and_start_run(&mut self, run_id: RunId) -> Revision {
            self.create_and_start_run_with_inputs(run_id, None)
        }

        fn create_and_start_run_with_inputs(
            &mut self,
            run_id: RunId,
            inputs: Option<serde_json::Map<String, Value>>,
        ) -> Revision {
            self.prepare_run(run_id, inputs);
            self.start_prepared(run_id)
        }

        fn prepare_run(&mut self, run_id: RunId, inputs: Option<serde_json::Map<String, Value>>) {
            let create_seq = self.alloc_seq();
            let mut create_body = json!({
                "mission_id": self.mission,
                "mission_revision": 1,
                "workflow_version_id": DRIVER_WF_VERSION,
                "scope_manifest_hash": self.scope_hash,
                "predecessor_run_id": null,
                "selection_reason": "driver unit test run",
            });
            if let Some(inp) = inputs {
                create_body
                    .as_object_mut()
                    .unwrap()
                    .insert("inputs".to_owned(), Value::Object(inp));
            }
            let create_env = self.make_env(
                create_seq,
                run_id.as_uuid(),
                Revision::INITIAL,
                "CreateRun",
                create_body,
            );
            super::super::prepare_run_with_sources(
                &self.runtime.store,
                create_env,
                self.caller.clone(),
            )
            .unwrap();
        }

        fn start_prepared(&mut self, run_id: RunId) -> Revision {
            let start_seq = self.alloc_seq();
            let start_env = self.make_env(
                start_seq,
                run_id.as_uuid(),
                Revision::new(1),
                "StartRun",
                json!({}),
            );
            self.runtime
                .store
                .start_prepared_workflow_run(start_env, self.caller.clone())
                .unwrap()
                .receipt()
                .new_revision
        }

        fn admit_worker(
            &self,
            run_id: RunId,
        ) -> (ReplayWorkerId, unleash_store::ActiveMechanicalReservation) {
            let worker_id = self
                .runtime
                .store
                .inspect_mechanical_replay_state(run_id)
                .unwrap()
                .worker
                .replay_worker_id;
            assert!(
                self.runtime
                    .store
                    .observe_replay_worker_eligibility(worker_id)
                    .unwrap()
                    .is_some()
            );
            let snap = self
                .runtime
                .store
                .execution_admission_snapshot(self.pool)
                .unwrap();
            let unit = AdmissionUnit::Replay(worker_id);
            let cand = snap.queued.iter().find(|c| c.unit == unit).unwrap();
            let mut deltas = BTreeMap::new();
            deltas.insert(cand.project_id, 0);
            let (AdmissionOutcome::Admitted(commit), ()) = self
                .runtime
                .store
                .commit_execution_admission_with_report(self.pool, snap.token, move |_| {
                    Ok((
                        AdmissionDecision::Admit {
                            unit,
                            deficit_deltas: deltas,
                            consecutive_controls: 0,
                            budgets: Vec::<BudgetReservationRequest>::new(),
                        },
                        (),
                    ))
                })
                .unwrap()
            else {
                panic!("expected admitted commit");
            };
            let active = unleash_store::ActiveMechanicalReservation {
                reservation_id: commit.reservation_id,
                lease_id: commit.lease.lease_id,
                fence: commit.lease.fence,
            };
            (worker_id, active)
        }
    }

    async fn drain_published(
        sub: &mut crate::subscriptions::InternalEventSubscription,
    ) -> Vec<EventEnvelope> {
        let mut out = Vec::new();
        while let Ok(Some(batch)) =
            tokio::time::timeout(Duration::from_millis(20), sub.next_events()).await
        {
            out.extend(batch);
        }
        out
    }

    #[test]
    fn t_journey_001_daemon_driver_handles_cancel_and_pause_between_admission_and_start() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut bench = DriverTestBench::new("j001-driver-unit");

        let mut sub = bench.runtime.subscriptions.observe_internal();

        // 1) StartRun(A) -> Admit -> CancelRun(A) -> start_admitted_worker neutralise + libère la place.
        let run_a = RunId::from_u128(0xD001_0001);
        let run_b = RunId::from_u128(0xD001_0002);
        let rev_a = bench.create_and_start_run(run_a);
        let _rev_b = bench.create_and_start_run(run_b);
        let (worker_a, active_a) = bench.admit_worker(run_a);

        let cancel_seq = bench.alloc_seq();
        let cancel_commit = bench
            .runtime
            .store
            .cancel_run(CancelRunRequest {
                command_id: CommandId::from_u128(cancel_seq),
                request_id: RequestId::from_u128(cancel_seq),
                actor_id: bench.caller.actor_id.clone(),
                authority_generation: bench.runtime.store.active_authority_generation().unwrap(),
                run_id: run_a,
                expected_revision: rev_a,
                reconcile_immediately: true,
                reason: "driver barrier cancel".to_owned(),
            })
            .unwrap();
        assert_eq!(cancel_commit.state, RunState::Cancelling);

        let started = rt.block_on(start_admitted_worker(
            &bench.runtime,
            run_a,
            worker_a,
            &active_a,
        ));
        assert!(!started, "start_admitted_worker must refuse and neutralize");

        let st_a = bench
            .runtime
            .store
            .inspect_mechanical_replay_state(run_a)
            .unwrap();
        assert_eq!(st_a.run_state, "cancelled");
        assert_eq!(st_a.worker.state, "ended");
        assert!(st_a.active_reservation.is_none());

        let evs = rt.block_on(drain_published(&mut sub));
        let term = evs
            .iter()
            .find(|e| e.aggregate_id == run_a.as_uuid() && e.event_type == "RunTerminated")
            .expect("RunTerminated must be published to subscriptions");
        assert_eq!(
            term.payload.get("neutralized_before_start"),
            Some(&json!(true))
        );
        assert!(term.payload.get("recovered_across_epoch").is_none());

        // Pool 1 place est libéré : Run B peut immédiatement s'exécuter jusqu'à succeeded.
        rt.block_on(drive_mechanical_run_once(&bench.runtime, run_b));
        let st_b = bench
            .runtime
            .store
            .inspect_mechanical_replay_state(run_b)
            .unwrap();
        assert_eq!(st_b.run_state, "succeeded");

        // 2) StartRun(P) -> Admit -> PauseRun(P) -> drive_mechanical_run_once -> paused -> ResumeRun -> succeeded.
        let run_p = RunId::from_u128(0xD001_0003);
        let rev_p = bench.create_and_start_run(run_p);
        let _admitted_p = bench.admit_worker(run_p);

        let pause_seq = bench.alloc_seq();
        let pause_commit = bench
            .runtime
            .store
            .pause_run(PauseRunRequest {
                command_id: CommandId::from_u128(pause_seq),
                request_id: RequestId::from_u128(pause_seq),
                actor_id: bench.caller.actor_id.clone(),
                authority_generation: bench.runtime.store.active_authority_generation().unwrap(),
                run_id: run_p,
                expected_revision: rev_p,
                activities_reconciled: true,
                reason: "driver barrier pause".to_owned(),
            })
            .unwrap();
        assert_eq!(pause_commit.state, RunState::Blocked);

        // Au réveil (`recover_or_requeue_mechanical_worker` -> None), le driver met proprement en pause.
        rt.block_on(drive_mechanical_run_once(&bench.runtime, run_p));
        let paused_p = bench
            .runtime
            .store
            .inspect_mechanical_replay_state(run_p)
            .unwrap();
        assert_eq!(paused_p.run_state, "paused");
        assert_eq!(paused_p.worker.state, "waiting_durable");
        assert!(paused_p.active_reservation.is_none());
        assert!(
            bench
                .runtime
                .store
                .execution_admission_snapshot(bench.pool)
                .unwrap()
                .active
                .is_empty()
        );
        let evs_p = rt.block_on(drain_published(&mut sub));
        assert!(evs_p.iter().any(|e| {
            e.aggregate_id == run_p.as_uuid()
                && e.event_type == "RunPaused"
                && e.payload.get("neutralized_before_start") == Some(&json!(true))
                && e.payload.get("recovered_across_epoch").is_none()
        }));

        let resume_seq = bench.alloc_seq();
        bench
            .runtime
            .store
            .resume_run(ResumeRunRequest {
                command_id: CommandId::from_u128(resume_seq),
                request_id: RequestId::from_u128(resume_seq),
                actor_id: bench.caller.actor_id.clone(),
                authority_generation: bench.runtime.store.active_authority_generation().unwrap(),
                run_id: run_p,
                expected_revision: paused_p.run_revision,
                reason: "resume after pre-start pause".to_owned(),
            })
            .unwrap();
        rt.block_on(drive_mechanical_run_once(&bench.runtime, run_p));
        let done_p = bench
            .runtime
            .store
            .inspect_mechanical_replay_state(run_p)
            .unwrap();
        assert_eq!(done_p.run_state, "succeeded");
    }

    #[test]
    fn t_f005_m16_stale_preview_requires_refresh() {
        let mut bench = DriverTestBench::new("m16-preview");
        let run = RunId::from_u128(0xD005_8002);
        bench.prepare_run(run, None);
        let seq = bench.alloc_seq();
        let cmd = bench.make_env(
            seq,
            run.as_uuid(),
            Revision::new(1),
            "StartRun",
            json!({"expected_preview_digest":Sha256Digest::from_bytes(b"stale")}),
        );
        let err = bench
            .runtime
            .store
            .start_prepared_workflow_run(cmd, bench.caller.clone())
            .err()
            .unwrap();
        assert_eq!(
            err.reason_code(),
            Some(unleash_protocol::ReasonCode::StaleEvidence)
        );
        assert_eq!(
            err.retry_class(),
            unleash_protocol::RetryClass::AfterRefresh
        );
        bench.start_prepared(run);
    }

    #[test]
    fn t_f005_008_replay_action_projects_observed_ast_leaf_without_inference() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut bench = DriverTestBench::new("f005-action-node-projection");
        let run = RunId::from_u128(0xD005_8001);
        bench.create_and_start_run(run);
        rt.block_on(drive_mechanical_run_once(&bench.runtime, run));
        let snapshot = bench
            .runtime
            .store
            .get_run_snapshot(run, bench.project, None)
            .unwrap();
        let wire = serde_json::to_value(&snapshot.value).unwrap();
        assert_eq!(wire.pointer("/state").unwrap(), "succeeded");
        assert_eq!(
            wire.pointer("/steps/0/definition_node_id").unwrap(),
            "journey"
        );
        assert_eq!(
            wire.pointer("/replay_actions")
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            wire.pointer("/replay_actions/0/definition_node_id")
                .unwrap(),
            "observe_0"
        );
        assert_eq!(
            wire.pointer("/replay_actions/0/state").unwrap(),
            "observed_success"
        );
        let DriverTestBench {
            dir,
            project,
            runtime,
            ..
        } = bench;
        drop(runtime);
        let reopened = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
        let retained = reopened.get_run_snapshot(run, project, None).unwrap();
        assert_eq!(serde_json::to_value(&retained.value).unwrap(), wire);
        // Rétention : une identité effacée n'est jamais reconstruite depuis la clé fournisseur.
        reopened
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
                tx.execute(
                    "UPDATE events SET payload_state='tombstone',payload_json='{}'
                 WHERE aggregate_type='action' AND event_type='ActionDispatchStarted'
                   AND json_extract(payload_json,'$.run_id')=?1",
                    [run.to_string()],
                )?;
                Ok(())
            })
            .unwrap();
        let after = reopened.get_run_snapshot(run, project, None).unwrap();
        let after_wire = serde_json::to_value(&after.value).unwrap();
        assert!(
            after_wire
                .pointer("/replay_actions/0")
                .unwrap()
                .get("definition_node_id")
                .is_none()
        );
        assert_eq!(
            after_wire.pointer("/replay_actions/0/state").unwrap(),
            "observed_success"
        );
    }

    #[test]
    fn t_q15_should_wake_replay_admission_ignores_peer_item_noise() {
        let target_run = RunId::from_u128(0xD015_AAA1);
        let peer_run = RunId::from_u128(0xD015_AAA2);
        let stream = StreamId::from_u128(1);
        let mk_ev = |ev_type: &str, run: RunId| {
            let mut payload = serde_json::Map::new();
            payload.insert("run_id".to_owned(), json!(run));
            let payload_hash = unleash_protocol::canonical_sha256(&payload).unwrap();
            EventEnvelope {
                event_id: Uuid::from_u128(1),
                stream_id: stream,
                sequence: unleash_domain::Sequence::new(1),
                event_type: ev_type.to_owned(),
                schema_version: 1,
                occurred_at: chrono::Utc::now(),
                recorded_at: chrono::Utc::now(),
                project_id: None,
                aggregate_id: Uuid::from_u128(2),
                aggregate_revision: Revision::new(1),
                actor_ref: "daemon".to_owned(),
                correlation_id: Uuid::from_u128(3),
                causation: unleash_protocol::EventCausation {
                    kind: unleash_protocol::EventCausationKind::Action,
                    id: Uuid::from_u128(4).to_string(),
                },
                command_id: None,
                payload_hash,
                payload,
                sensitivity: unleash_protocol::Sensitivity::Project,
            }
        };
        let peer_noise = vec![
            mk_ev("ActionDispatchStarted", peer_run),
            mk_ev("ActionObservedSuccess", peer_run),
            mk_ev("ForEachItemCompleted", peer_run),
            mk_ev("ForEachBatchCompleted", peer_run),
        ];
        assert!(!should_wake_replay_admission(target_run, &peer_noise));

        let own_ev = vec![mk_ev("ActionObservedSuccess", target_run)];
        assert!(should_wake_replay_admission(target_run, &own_ev));

        let pool_free = vec![mk_ev("RunTerminated", peer_run)];
        assert!(should_wake_replay_admission(target_run, &pool_free));
    }

    #[test]
    fn t_q15_post_dispatch_finish_failure_promotes_to_outcome_unknown_and_retains_slot() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = local_test_dir("q15-post-dispatch-finish-fail").unwrap();
        let mut cfg = StoreConfig::new(dir.path());
        cfg.wal_pressure_bytes = 64 * 1024;
        cfg.wal_stop_bytes = 96 * 1024;
        let mut bench = DriverTestBench::new_with_dir_and_config(dir, cfg);

        let run_id = RunId::from_u128(0xD015_9001);
        bench.create_and_start_run(run_id);
        let (worker_id, active) = bench.admit_worker(run_id);
        bench
            .runtime
            .store
            .start_mechanical_replay_worker(
                worker_id,
                active.reservation_id,
                active.lease_id,
                active.fence,
            )
            .unwrap();

        let state = bench
            .runtime
            .store
            .inspect_mechanical_replay_state(run_id)
            .unwrap();
        let action_id =
            match bench
                .runtime
                .store
                .begin_mechanical_replay_action(BeginMechanicalActionRequest {
                    definition_node_id: None,
                    run_id,
                    step_id: state.step_id,
                    replay_worker_id: worker_id,
                    lease_id: active.lease_id,
                    fence: active.fence,
                    action_type: "fixture.observe-row".to_owned(),
                    scope_key: "implementation".to_owned(),
                    provider_idempotency_key: "wf.q15.driver:a1:0".to_owned(),
                    payload_hash: Sha256Digest::from_bytes(b"item-0"),
                }) {
                Ok(BeginMechanicalActionOutcome::Dispatched { action_id, .. }) => action_id,
                other => panic!("unexpected begin_mechanical_replay_action: {other:?}"),
            };

        // Bloque un lecteur et gonfle le WAL au-delà de wal_stop_bytes (96 KiB) pour que
        // `finish_mechanical_item_action` échoue sur `WalPressureStop`.
        let held_reader = bench.runtime.store.begin_held_reader().unwrap();
        let blob = "Z".repeat(120 * 1024);
        bench
            .runtime
            .store
            .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
                tx.execute_batch("CREATE TABLE IF NOT EXISTS _q15_wal (v TEXT);")?;
                tx.execute("INSERT INTO _q15_wal(v) VALUES (?1)", [blob])?;
                Ok(())
            })
            .unwrap();

        let state_with_dispatch = bench
            .runtime
            .store
            .inspect_mechanical_replay_state(run_id)
            .unwrap();
        let definition =
            ast::decode(&serde_json::to_vec(&state_with_dispatch.workflow_json).unwrap()).unwrap();
        let (ev_tx, mut ev_rx) = mpsc::channel::<EventCursor>(16);
        let outcome = {
            let mut port = DurableReplayPort::new(
                &bench.runtime,
                &state_with_dispatch,
                &active,
                &definition,
                &ev_tx,
            );
            let finish_res = bench.runtime.store.finish_mechanical_item_action(
                FinishMechanicalItemActionRequest {
                    action_id,
                    replay_worker_id: worker_id,
                    lease_id: active.lease_id,
                    fence: active.fence,
                    outcome_state: "observed_success".to_owned(),
                    advance_item: None,
                },
            );
            assert!(
                matches!(finish_res, Err(StoreError::WalPressureStop { .. })),
                "finish_mechanical_item_action must hit WalPressureStop in this fixture, got {finish_res:?}"
            );
            port.handle_finish_action_result(action_id, finish_res)
        };
        drop(ev_tx);
        while ev_rx.try_recv().is_ok() {}

        assert!(
            matches!(outcome, Err(AutomationError::UnresolvedEffect { ref effect_key }) if effect_key == &action_id.to_string()),
            "Q15: post-dispatch finish failure must return AutomationError::UnresolvedEffect, got {outcome:?}"
        );

        rt.block_on(block_run_on_unknown(
            &bench.runtime,
            run_id,
            Some((worker_id, &active)),
            &action_id.to_string(),
            "post-dispatch WalPressureStop",
        ));
        held_reader.release().unwrap();

        let final_st = bench
            .runtime
            .store
            .inspect_mechanical_replay_state(run_id)
            .unwrap();
        assert_eq!(final_st.run_state, "blocked");
        assert_eq!(final_st.worker.state, "reconciling");
        assert!(final_st.active_reservation.is_some());
        let action = final_st
            .actions
            .first()
            .expect("action outcome_unknown attendue");
        assert_eq!(action.state, "outcome_unknown");
        assert!(action.disposition.is_none());
    }
    include!("replay_reconcile_tests.rs");
    include!("m241_r6_fiab1266_tests.rs");
    include!("m250_r7_replay_tests.rs");
    include!("m265_r8_replay_tests.rs");
}

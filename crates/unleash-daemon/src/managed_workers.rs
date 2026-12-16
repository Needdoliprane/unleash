// SPDX-License-Identifier: Apache-2.0
//! Owns invocation workers admitted by the daemon until their controller is closed.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
#[cfg(test)]
use std::time::Duration;

use tokio::sync::{Mutex, oneshot, watch};
use tokio::task::{JoinError, JoinSet};
use unleash_domain::{InvocationId, PoolId};
use unleash_platform::OsProcessIdentity;
use unleash_protocol::EventCursor;
use unleash_store::{
    AdmissionCommit, AdmissionOutcome, AdmissionSnapshotToken, AdmissionUnit, StoreError,
    UnleashStore,
};

use crate::config::ExecutionVersionsAvailability;
use crate::execution_scheduler::{
    DefaultCheckpointExecutorPort, ExecutionSchedulingInputs, ObservedSafeBoundary,
    schedule_invocation_execution,
};
use crate::scheduler_wakeup::SchedulerWakeup;
use crate::worker_launch::{
    InvocationWorkerStep, OutputCollection, WorkerEventSink, WorkerLaunchError,
    prepare_invocation_worker,
};
use unleash_scheduler::{CheckpointEligibility, Decision};

/// Contrôleur des workers d'invocation d'une incarnation du daemon.
///
/// Le clone partage le même propriétaire : la tâche du tour automatique retient
/// le contrôleur pour confier ses admissions aux mêmes tâches suivies.
#[derive(Clone, Default)]
pub(crate) struct ManagedWorkers(Arc<WorkerSet>);

#[derive(Default)]
struct WorkerSet {
    tasks: Mutex<WorkerTasks>,
    wakeup: SchedulerWakeup,
    checkpoint_port: Arc<DefaultCheckpointExecutorPort>,
    event_sink: OnceLock<WorkerEventSink>,
    supported_execution_versions: OnceLock<ExecutionVersionsAvailability>,
}

#[derive(Default)]
struct WorkerTasks {
    closed: bool,
    cleanup_unconfirmed: bool,
    tasks: JoinSet<Result<(), WorkerLaunchError>>,
}

impl WorkerTasks {
    fn record(&mut self, result: Result<Result<(), WorkerLaunchError>, JoinError>) {
        match result {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                self.cleanup_unconfirmed = true;
                tracing::warn!(%error, "Failed to close a daemon-owned worker");
            }
            Err(error) => {
                self.cleanup_unconfirmed = true;
                tracing::warn!(%error, "Daemon-owned worker task did not finish normally");
            }
        }
    }
}

type Started = (EventCursor, OsProcessIdentity);

/// Un tour d'ordonnancement : politique sous le writer puis engagement d'au plus une unité.
pub(crate) type SchedulingTurn = fn(
    &UnleashStore,
    PoolId,
    AdmissionSnapshotToken,
    ExecutionSchedulingInputs,
) -> Result<(AdmissionOutcome, Decision), StoreError>;

/// Demande d'un tour : fonction de tour, pool, jeton courant et entrées exactes.
pub(crate) struct ScheduledTurn {
    pub(crate) turn: SchedulingTurn,
    pub(crate) pool: PoolId,
    pub(crate) token: AdmissionSnapshotToken,
    pub(crate) inputs: ExecutionSchedulingInputs,
}

impl ManagedWorkers {
    /// État du réveil automatique du tour d'ordonnancement.
    pub(crate) fn wakeup(&self) -> &SchedulerWakeup {
        &self.0.wakeup
    }

    /// Port monotone de frontières sûres et de demandes de checkpoint partagé par l'incarnation (`ASTRA-033`).
    pub(crate) fn checkpoint_port(&self) -> Arc<DefaultCheckpointExecutorPort> {
        Arc::clone(&self.0.checkpoint_port)
    }

    /// Lie le puits de publication d'événements et de réveil ordonnanceur.
    pub(crate) fn bind_event_sink(&self, sink: WorkerEventSink) {
        crate::scheduler_wakeup::ensure_harness_progress_policy_registered();
        let _ = self.0.event_sink.set(sink);
    }

    pub(crate) fn event_sink(&self) -> Option<WorkerEventSink> {
        self.0.event_sink.get().cloned()
    }

    pub(crate) fn bind_supported_execution_versions(
        &self,
        availability: ExecutionVersionsAvailability,
    ) {
        let _ = self.0.supported_execution_versions.set(availability);
    }

    pub(crate) fn supported_execution_versions(&self) -> ExecutionVersionsAvailability {
        self.0
            .supported_execution_versions
            .get()
            .cloned()
            .unwrap_or_default()
    }

    pub(crate) async fn start(
        &self,
        store: Arc<UnleashStore>,
        admission: AdmissionCommit,
        executable: &Path,
        draining: watch::Receiver<bool>,
    ) -> Result<Started, WorkerLaunchError> {
        crate::scheduler_wakeup::ensure_harness_progress_policy_registered();
        let gate = draining.clone();
        let executable = executable.to_path_buf();
        let event_sink = self.event_sink();
        let versions = self.supported_execution_versions();
        let checkpoint_port = self.checkpoint_port();
        self.track(&gate, move |reply| {
            run_worker(
                store,
                admission,
                executable,
                draining,
                event_sink,
                versions,
                checkpoint_port,
                move |start| {
                    let _ = reply.send(start);
                },
            )
        })
        .await?
    }

    pub(crate) async fn schedule(
        &self,
        store: Arc<UnleashStore>,
        pool: PoolId,
        token: AdmissionSnapshotToken,
        inputs: ExecutionSchedulingInputs,
        executable: &Path,
        draining: watch::Receiver<bool>,
    ) -> Result<InvocationWorkerStep, WorkerLaunchError> {
        crate::scheduler_wakeup::ensure_harness_progress_policy_registered();
        self.schedule_with(
            ScheduledTurn {
                turn: schedule_invocation_execution,
                pool,
                token,
                inputs,
            },
            store,
            executable,
            draining,
        )
        .await
    }

    /// Lance le tour demandé sous le writer, puis démarre le worker de l'invocation qu'il admet.
    pub(crate) async fn schedule_with(
        &self,
        request: ScheduledTurn,
        store: Arc<UnleashStore>,
        executable: &Path,
        draining: watch::Receiver<bool>,
    ) -> Result<InvocationWorkerStep, WorkerLaunchError> {
        crate::scheduler_wakeup::ensure_harness_progress_policy_registered();
        let ScheduledTurn {
            turn,
            pool,
            token,
            inputs,
        } = request;
        let gate = draining.clone();
        let executable = executable.to_path_buf();
        let event_sink = self.event_sink();
        let versions = self.supported_execution_versions();
        let checkpoint_port = self.checkpoint_port();
        self.track(&gate, move |reply| async move {
            if *draining.borrow() {
                let _ = reply.send(Err(WorkerLaunchError::Draining));
                return Ok(());
            }
            let scheduler_store = Arc::clone(&store);
            let scheduled =
                tokio::task::spawn_blocking(move || turn(&scheduler_store, pool, token, inputs))
                    .await;
            let admission = match scheduled {
                Ok(Ok((AdmissionOutcome::Admitted(admission), _))) => admission,
                Ok(Ok((AdmissionOutcome::Unchanged, decision))) => {
                    let _ = reply.send(Ok(InvocationWorkerStep::Deferred(decision)));
                    return Ok(());
                }
                Ok(Err(error)) => {
                    let _ = reply.send(Err(error.into()));
                    return Ok(());
                }
                Err(_) => {
                    let _ = reply.send(Err(WorkerLaunchError::NativeProcess));
                    return Ok(());
                }
            };
            Box::pin(run_worker(
                store,
                (*admission).clone(),
                executable,
                draining,
                event_sink,
                versions,
                checkpoint_port,
                move |start| {
                    let _ = reply.send(Ok(InvocationWorkerStep::Admitted { admission, start }));
                },
            ))
            .await
        })
        .await?
    }

    async fn track<T, F>(
        &self,
        draining: &watch::Receiver<bool>,
        task: impl FnOnce(oneshot::Sender<T>) -> F,
    ) -> Result<T, WorkerLaunchError>
    where
        F: Future<Output = Result<(), WorkerLaunchError>> + Send + 'static,
        T: Send + 'static,
    {
        let mut workers = self.0.tasks.lock().await;
        if workers.closed || *draining.borrow() {
            return Err(WorkerLaunchError::Draining);
        }
        while let Some(result) = workers.tasks.try_join_next() {
            workers.record(result);
        }
        if workers.cleanup_unconfirmed {
            return Err(WorkerLaunchError::ProcessExitUnconfirmed);
        }
        let (reply, started) = oneshot::channel();
        workers.tasks.spawn(task(reply));
        drop(workers);
        started.await.map_err(|_| WorkerLaunchError::NativeProcess)
    }

    /// The coordinator can time this out and then continue waiting on the same tasks.
    pub(crate) async fn close_and_wait(&self) -> bool {
        let mut workers = self.0.tasks.lock().await;
        workers.closed = true;
        while let Some(result) = workers.tasks.join_next().await {
            workers.record(result);
        }
        !workers.cleanup_unconfirmed
    }
}

struct ActiveSafeBoundaryGuard {
    port: Arc<DefaultCheckpointExecutorPort>,
    reservation_id: unleash_domain::ReservationId,
}

impl ActiveSafeBoundaryGuard {
    fn register(port: Arc<DefaultCheckpointExecutorPort>, boundary: ObservedSafeBoundary) -> Self {
        let reservation_id = boundary.reservation_id;
        port.report_safe_boundary(boundary);
        Self {
            port,
            reservation_id,
        }
    }
}

impl Drop for ActiveSafeBoundaryGuard {
    fn drop(&mut self) {
        self.port.clear_safe_boundary(self.reservation_id);
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Cycle de vie complet d'un worker d'invocation avec observation de frontière sûre"
)]
async fn run_worker(
    store: Arc<UnleashStore>,
    admission: AdmissionCommit,
    executable: PathBuf,
    mut draining: watch::Receiver<bool>,
    event_sink: Option<WorkerEventSink>,
    supported_execution_versions: ExecutionVersionsAvailability,
    checkpoint_port: Arc<DefaultCheckpointExecutorPort>,
    report: impl FnOnce(Result<Started, WorkerLaunchError>),
) -> Result<(), WorkerLaunchError> {
    if *draining.borrow() {
        report(Err(WorkerLaunchError::Draining));
        return Ok(());
    }
    let observed_boundary = ObservedSafeBoundary {
        reservation_id: admission.reservation_id,
        authority_generation: admission.lease.authority_generation,
        daemon_epoch: admission.lease.daemon_epoch,
        fence: admission.lease.fence,
        eligibility: CheckpointEligibility::SafeBoundary,
    };
    let invocation_id = match admission.unit {
        AdmissionUnit::Invocation(inv_id) => Some(inv_id),
        _ => None,
    };
    let sink_for_settlement = event_sink.clone();
    let admission_cursor = admission.event_cursor;
    let pending = match prepare_invocation_worker(Arc::clone(&store), admission, &executable).await
    {
        Ok(pending) => pending,
        Err(error) => {
            settle_if_pre_activation_error(
                &store,
                invocation_id,
                &draining,
                &error,
                sink_for_settlement.as_ref(),
            )
            .await;
            return report_start_error(report, error);
        }
    };
    if *draining.borrow() {
        report(Err(WorkerLaunchError::Draining));
        return pending.close().await;
    }
    let identity = pending.identity().clone();
    let mut worker = match pending
        .activate_until_shutdown_with_versions(
            Arc::clone(&store),
            supported_execution_versions,
            wait_for_drain(&mut draining),
        )
        .await
    {
        Ok(worker) => worker,
        Err(error) => {
            if let Some(sink) = sink_for_settlement.as_ref()
                && matches!(
                    error,
                    WorkerLaunchError::ContinuationUnknown { .. }
                        | WorkerLaunchError::ContinuationNotRecorded { .. }
                        | WorkerLaunchError::ProcessExitUnconfirmed
                )
            {
                sink.publish_admitted_step(&store, admission_cursor, Err(&error))
                    .await;
            }
            settle_if_pre_activation_error(
                &store,
                invocation_id,
                &draining,
                &error,
                sink_for_settlement.as_ref(),
            )
            .await;
            return report_start_error(report, error);
        }
    };
    let _safe_boundary_guard =
        ActiveSafeBoundaryGuard::register(checkpoint_port, observed_boundary);
    let start_cursor = worker.start_cursor();
    if let Some(sink) = sink_for_settlement.as_ref() {
        sink.publish_admitted_step(&store, admission_cursor, Ok(start_cursor))
            .await;
    }
    worker.attach_event_sink(event_sink);
    report(Ok((start_cursor, identity)));
    collect_and_close_worker(
        store,
        worker,
        &mut draining,
        invocation_id,
        sink_for_settlement,
    )
    .await
}

async fn collect_and_close_worker(
    store: Arc<UnleashStore>,
    mut worker: crate::worker_launch::RunningInvocationWorker,
    draining: &mut watch::Receiver<bool>,
    invocation_id: Option<InvocationId>,
    sink_for_settlement: Option<WorkerEventSink>,
) -> Result<(), WorkerLaunchError> {
    let mut output_failed = false;
    let outcome = match worker
        .collect_output_outcome_until_shutdown(wait_for_drain(draining))
        .await
    {
        Ok(outcome) => outcome,
        Err(error) => {
            output_failed = true;
            tracing::warn!(%error, "Collecting worker output candidate failed");
            OutputCollection::ChannelClosed
        }
    };
    let closed_res = worker.close_with_outcome_signal(outcome).await;
    match closed_res {
        Ok(exit_signal) => {
            handle_worker_close_outcome(
                &store,
                outcome,
                draining,
                invocation_id,
                output_failed,
                exit_signal,
                sink_for_settlement.as_ref(),
            )
            .await;
            drop(store);
            Ok(())
        }
        Err(error) => {
            drop(store);
            Err(error)
        }
    }
}

async fn handle_worker_close_outcome(
    store: &Arc<UnleashStore>,
    outcome: OutputCollection,
    draining: &watch::Receiver<bool>,
    invocation_id: Option<InvocationId>,
    output_failed: bool,
    exit_signal: Option<i32>,
    event_sink: Option<&WorkerEventSink>,
) {
    if matches!(outcome, OutputCollection::Shutdown) || *draining.borrow() {
        return;
    }
    let Some(inv_id) = invocation_id else {
        return;
    };
    let channel_closed = matches!(outcome, OutputCollection::ChannelClosed);
    let ctrl_settled =
        settle_control_wakeup_turn(store, inv_id, output_failed, channel_closed, event_sink).await;
    if !ctrl_settled && exit_signal.is_some() {
        neutralize_signaled_worker_checkpoint(store, inv_id, exit_signal, event_sink).await;
    }
}

async fn neutralize_signaled_worker_checkpoint(
    store: &Arc<UnleashStore>,
    invocation_id: InvocationId,
    exit_signal: Option<i32>,
    event_sink: Option<&WorkerEventSink>,
) {
    let store_ref = Arc::clone(store);
    let res = tokio::task::spawn_blocking(move || {
        crate::recovery::neutralize_single_reconciling_invocation_blocking(
            &store_ref,
            invocation_id,
            exit_signal,
            "worker killed by OS signal; OS exit and local model quiescence verified",
        )
    })
    .await;
    match res {
        Ok(Ok(Some(cursor))) => {
            if let Some(sink) = event_sink {
                sink.publish_cursor(store, cursor, 1).await;
                sink.wake_scheduler();
            }
        }
        Ok(Ok(None)) => {}
        Ok(Err(err)) => tracing::warn!(
            %invocation_id,
            code = %err.error_code(),
            "Checkpoint automatique après signal du worker refusé"
        ),
        Err(err) => tracing::warn!(
            %invocation_id,
            %err,
            "Tâche de checkpoint après signal interrompue"
        ),
    }
}

async fn settle_if_pre_activation_error(
    store: &Arc<UnleashStore>,
    invocation_id: Option<InvocationId>,
    draining: &watch::Receiver<bool>,
    error: &WorkerLaunchError,
    event_sink: Option<&WorkerEventSink>,
) {
    if !*draining.borrow()
        && !matches!(
            error,
            WorkerLaunchError::Draining
                | WorkerLaunchError::Admission(_)
                | WorkerLaunchError::ProcessExitUnconfirmed
                | WorkerLaunchError::ContinuationNotRecorded { .. }
        )
        && let Some(inv_id) = invocation_id
    {
        settle_control_wakeup_turn(store, inv_id, true, false, event_sink).await;
    }
}

async fn settle_control_wakeup_turn(
    store: &Arc<UnleashStore>,
    invocation_id: InvocationId,
    failed: bool,
    channel_closed: bool,
    event_sink: Option<&WorkerEventSink>,
) -> bool {
    let settle_store = Arc::clone(store);
    let settled = tokio::task::spawn_blocking(move || {
        if channel_closed {
            settle_store.settle_control_wakeup_on_channel_closed_with(
                invocation_id,
                failed,
                &crate::scheduler_wakeup::HARNESS_PROGRESS_POLICY,
            )
        } else if failed {
            settle_store.settle_failed_control_wakeup_invocation_with(
                invocation_id,
                &crate::scheduler_wakeup::HARNESS_PROGRESS_POLICY,
            )
        } else {
            settle_store.settle_completed_control_wakeup_invocation_with(
                invocation_id,
                &crate::scheduler_wakeup::HARNESS_PROGRESS_POLICY,
            )
        }
    })
    .await;
    match settled {
        Ok(Ok(Some((cursor, hint)))) => {
            if let Some(sink) = event_sink {
                sink.publish_cursor(store, cursor, hint).await;
                sink.wake_scheduler();
            }
            true
        }
        Ok(Ok(None)) => false,
        Ok(Err(error)) => {
            tracing::warn!(
                %invocation_id,
                code = %error.error_code(),
                reason = ?error.reason_code(),
                "Règlement automatique du tour contrôle refusé"
            );
            false
        }
        Err(error) => {
            tracing::warn!(
                %invocation_id,
                %error,
                "Tâche de règlement du tour contrôle interrompue"
            );
            false
        }
    }
}

async fn wait_for_drain(draining: &mut watch::Receiver<bool>) {
    let _ = draining.wait_for(|&started| started).await;
}

fn report_start_error(
    report: impl FnOnce(Result<Started, WorkerLaunchError>),
    error: WorkerLaunchError,
) -> Result<(), WorkerLaunchError> {
    let incomplete = match error {
        WorkerLaunchError::ProcessExitUnconfirmed => {
            Some(WorkerLaunchError::ProcessExitUnconfirmed)
        }
        WorkerLaunchError::ContinuationNotRecorded { start_cursor } => {
            Some(WorkerLaunchError::ContinuationNotRecorded { start_cursor })
        }
        _ => None,
    };
    report(Err(error));
    incomplete.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::admission_fixture::POOL;
    use crate::worker_launch::prepare_native_sequence_admission;
    use crate::worker_shutdown_tests::worker_admission_fixture::{
        admit_worker_fixture, worker_test_executable,
    };
    use unleash_domain::{AttemptId, Sha256Digest, StepId};
    use unleash_platform::{ProcessVerification, verify_process_identity};
    use unleash_store::WriteCriticality;
    use unleash_testkit::local_test_dir;

    #[test]
    #[ignore = "requires the packaged Rust worker via UNLEASH_TEST_AGENT_WORKER_BIN"]
    fn t_f008_006_reconciled_completion_keeps_an_independent_worker_available() {
        let directory = local_test_dir("native-sequence-reconciled").unwrap();
        let executable = worker_test_executable();
        let (fixture, first) = prepare_native_sequence_admission(directory.path());
        let store = Arc::new(fixture.store);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let pending = runtime
            .block_on(prepare_invocation_worker(
                Arc::clone(&store),
                first.clone(),
                &executable,
            ))
            .unwrap();
        let identity = pending.identity().clone();
        let step = pending.preparation().workflow_task().unwrap().step_id();
        let attempt = first.attempt_id.unwrap();
        let mut worker = runtime
            .block_on(pending.activate(Arc::clone(&store)))
            .unwrap();
        let start = worker.start_cursor();
        let completion = runtime
            .block_on(worker.collect_output_until_shutdown(std::future::pending()))
            .unwrap()
            .expect("pinned completion verdict for the native sequence");
        advance_step_after_pass(&store, step, attempt, completion);

        let workers = ManagedWorkers::default();
        let first_close = runtime.block_on(async {
            let mut tasks = workers.0.tasks.lock().await;
            tasks
                .tasks
                .spawn(worker.close_with_completion(Some(completion)));
            let joined = tasks.tasks.join_next().await.unwrap();
            let first_close = format!("{joined:?}");
            tasks.record(joined);
            first_close
        });
        assert_eq!(
            verify_process_identity(&identity).unwrap(),
            ProcessVerification::Exited
        );
        assert_reconciled_native_attempt(&store, &first, start);
        let (second, _) = admit_worker_fixture(&store);
        assert_ne!(first.unit, second.unit);
        assert_ne!(first.reservation_id, second.reservation_id);
        assert_eq!(
            store.execution_pool_state(POOL).unwrap().current_occupation,
            2
        );
        let (drain, draining) = watch::channel(false);
        let started =
            runtime.block_on(workers.start(Arc::clone(&store), second, &executable, draining));
        drain.send_replace(true);
        let clean = runtime.block_on(workers.close_and_wait());
        Arc::into_inner(store).unwrap().shutdown().unwrap();
        assert!(
            started.is_ok(),
            "independent worker start {started:?} after first worker closure {first_close}"
        );
        assert!(clean, "both local workers must have confirmed cleanup");
    }

    fn advance_step_after_pass(
        store: &UnleashStore,
        step: StepId,
        attempt: AttemptId,
        (verdict, output): (EventCursor, Sha256Digest),
    ) {
        let (steps, tasks) = store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
                let steps = tx.execute(
                    "UPDATE step_instances SET state='waiting_evidence',revision=revision+1
                     WHERE step_id=?1 AND state='running' AND EXISTS(
                       SELECT 1 FROM events v WHERE v.stream_id=?2 AND v.sequence=?3
                       AND v.aggregate_id=step_instances.run_id AND v.event_type='ContractEvaluated'
                       AND json_extract(v.payload_json,'$.phase')='completion'
                       AND json_extract(v.payload_json,'$.verdict')='pass'
                       AND json_extract(v.payload_json,'$.attempt_id')=?4
                       AND json_extract(v.payload_json,'$.output_sha256')=?5)",
                    rusqlite::params![
                        step.to_string(),
                        verdict.stream_id.to_string(),
                        i64::try_from(verdict.sequence.as_u64()).unwrap(),
                        attempt.to_string(),
                        output.to_string(),
                    ],
                )?;
                let tasks = tx.execute(
                    "UPDATE tasks SET state='waiting_evidence',revision=revision+1
                     WHERE step_id=?1 AND state='running'",
                    [step.to_string()],
                )?;
                Ok((steps, tasks))
            })
            .unwrap();
        assert_eq!(
            (steps, tasks),
            (1, 1),
            "advance the step and its task after their own passing verdict"
        );
    }

    fn assert_reconciled_native_attempt(
        store: &UnleashStore,
        first: &AdmissionCommit,
        start: EventCursor,
    ) {
        let held = store
            .read_snapshot(|db, _| {
                Ok(db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM invocations i
                     JOIN invocation_attempts a USING(invocation_id)
                     JOIN execution_reservation_owners o USING(invocation_id,attempt_id)
                     JOIN capacity_reservations c USING(reservation_id)
                     JOIN step_instances s ON s.step_id=i.step_id AND s.state='waiting_evidence'
                     JOIN tasks t ON t.task_id=i.task_id AND t.state='waiting_evidence'
                     JOIN events e ON e.aggregate_id=i.invocation_id AND e.stream_id=?5
                     JOIN resource_leases l ON l.lease_id=json_extract(e.payload_json,'$.lease_id')
                     WHERE i.invocation_id=?1 AND a.attempt_id=?2 AND c.reservation_id=?3 AND l.lease_id=?4
                     AND i.state='reconciling' AND a.state='reconciling' AND c.state='held' AND l.state='held'
                     AND e.event_type='InvocationReconciling' AND json_extract(e.payload_json,'$.attempt_id')=a.attempt_id
                     AND json_extract(e.payload_json,'$.reservation_id')=c.reservation_id
                     AND json_extract(e.payload_json,'$.start_sequence')=?6
                     AND json_extract(e.payload_json,'$.process_exit_observed')=1)",
                    rusqlite::params![
                        first.unit.id().to_string(),
                        first.attempt_id.unwrap().to_string(),
                        first.reservation_id.to_string(),
                        first.lease.lease_id.to_string(),
                        start.stream_id.to_string(),
                        i64::try_from(start.sequence.as_u64()).unwrap(),
                    ],
                    |row| row.get::<_, bool>(0),
                )?)
            })
            .unwrap();
        assert!(
            held,
            "the reconciled attempt must retain its lease and slot after its observed exit"
        );
    }

    #[tokio::test]
    async fn timing_out_drain_does_not_discard_an_owned_task() {
        let workers = ManagedWorkers::default();
        let (release, wait) = oneshot::channel();
        workers.0.tasks.lock().await.tasks.spawn(async move {
            wait.await.unwrap();
            Ok(())
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(10), workers.close_and_wait())
                .await
                .is_err()
        );
        {
            let state = workers.0.tasks.lock().await;
            assert!(state.closed);
            assert_eq!(state.tasks.len(), 1);
        }
        release.send(()).unwrap();
        assert!(workers.close_and_wait().await);
    }

    #[tokio::test]
    async fn unconfirmed_worker_closure_is_retained_on_repeat_drain() {
        let workers = ManagedWorkers::default();
        workers
            .0
            .tasks
            .lock()
            .await
            .tasks
            .spawn(async { Err(WorkerLaunchError::ProcessExitUnconfirmed) });
        assert!(!workers.close_and_wait().await);
        assert!(!workers.close_and_wait().await);
    }

    fn write_eof_worker_script(directory: &Path) -> Option<std::path::PathBuf> {
        use std::os::unix::fs::PermissionsExt as _;

        let python = ["/usr/bin/python3", "/usr/local/bin/python3", "python3"]
            .into_iter()
            .find_map(|cand| {
                let p = Path::new(cand);
                if p.is_absolute() {
                    p.exists().then(|| p.to_path_buf())
                } else {
                    std::env::var_os("PATH").and_then(|paths| {
                        std::env::split_paths(&paths)
                            .map(|dir| dir.join(p))
                            .find(|full| full.is_file())
                    })
                }
            })?;
        let script = directory.join("eof_worker.py");
        std::fs::write(
            &script,
            format!(
                r#"#!{py}
import hashlib, json, os, struct, sys

def read_frame():
    hdr = sys.stdin.buffer.read(4)
    if not hdr or len(hdr) < 4:
        return None
    (n,) = struct.unpack(">I", hdr)
    return json.loads(sys.stdin.buffer.read(n).decode("utf-8"))

def write_frame(obj):
    b = json.dumps(obj, separators=(",", ":")).encode("utf-8")
    sys.stdout.buffer.write(struct.pack(">I", len(b)) + b)
    sys.stdout.buffer.flush()

def canon(obj):
    return "sha256:" + hashlib.sha256(json.dumps(obj, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode("utf-8")).hexdigest()

boot = read_frame()
wv, binding, pid = boot["wire_version"], boot["binding"], os.getpid()
write_frame({{"wire_version": wv, "kind": "ready", "pid": pid, "binding": binding}})
permit = read_frame()
ack = {{"wire_version": wv, "kind": "activated", "pid": pid, "binding": binding}}
if "workflow_task" in permit:
    ack["workflow_task_digest"] = canon(permit["workflow_task"])
if "entry_skill" in permit:
    ack["entry_skill_pin_digest"] = canon(permit["entry_skill"]["pin"])
write_frame(ack)
sys.stdout.buffer.close()
sys.exit(0)
"#,
                py = python.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        Some(script)
    }

    #[test]
    fn fun007_channel_eof_without_drain_immediately_reconciles_and_keeps_slot_held() {
        let directory = local_test_dir("fun007-managed-eof").unwrap();
        let Some(script) = write_eof_worker_script(directory.path()) else {
            return;
        };

        let (fixture, admission) = prepare_native_sequence_admission(directory.path());
        let store = Arc::new(fixture.store);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let workers = ManagedWorkers::default();
        let (drain, mut draining) = watch::channel(false);

        runtime.block_on(async {
            let (_start_cursor, _ident) = workers
                .start(
                    Arc::clone(&store),
                    admission.clone(),
                    &script,
                    draining.clone(),
                )
                .await
                .unwrap();

            // Drain has NOT been signaled (`*draining.borrow_and_update() == false`), yet EOF must immediately reconcile!
            assert!(!*draining.borrow_and_update());
            let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
            let unit_id = admission.unit.id().to_string();
            loop {
                let store_ref = Arc::clone(&store);
                let unit_str = unit_id.clone();
                let state: String = tokio::task::spawn_blocking(move || {
                    store_ref
                        .read_snapshot(|db, _| {
                            Ok(db.query_row(
                                "SELECT state FROM invocations WHERE invocation_id = ?1",
                                [unit_str],
                                |r| r.get(0),
                            )?)
                        })
                        .unwrap()
                })
                .await
                .unwrap();
                if state == "reconciling" {
                    break;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "invocation stayed in state='{state}' waiting for global drain on channel EOF!"
                );
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            drain.send_replace(true);
            assert!(workers.close_and_wait().await);
        });

        assert_eq!(
            store.execution_pool_state(POOL).unwrap().current_occupation,
            1,
            "admission slot must stay held while reconciling until checkpoints complete"
        );
        drop(runtime);
        Arc::into_inner(store).unwrap().shutdown().unwrap();
    }
}

//! Owns invocation workers admitted by the daemon until their controller is closed.

use std::future::Future;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Mutex, Notify, oneshot, watch};
use tokio::task::{JoinError, JoinHandle, JoinSet};
use unleash_domain::{DaemonMode, PoolId};
use unleash_platform::OsProcessIdentity;
use unleash_protocol::EventCursor;
use unleash_store::{
    AdmissionCommit, AdmissionOutcome, AdmissionSnapshotToken, StoreError, UnleashStore,
};

use crate::execution_scheduler::{
    InvocationScheduling, NativeInvocationTurn, schedule_invocation_execution,
    schedule_native_invocation_execution,
};
use crate::ipc::{DaemonRuntimeState, publish_committed_events_ordered};
use crate::worker_launch::{InvocationWorkerStep, WorkerLaunchError, prepare_invocation_worker};

const MAX_NATIVE_TURN_READS: usize = 4;
const NATIVE_TURN_RETRY_DELAY: Duration = Duration::from_millis(50);

#[derive(Default)]
pub(crate) struct ManagedWorkers(Mutex<WorkerTasks>);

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

impl ManagedWorkers {
    pub(crate) async fn start(
        &self,
        store: Arc<UnleashStore>,
        admission: AdmissionCommit,
        executable: &Path,
        draining: watch::Receiver<bool>,
    ) -> Result<Started, WorkerLaunchError> {
        let gate = draining.clone();
        let executable = executable.to_path_buf();
        self.track(&gate, move |reply| {
            run_worker(store, admission, executable, draining, move |start| {
                let _ = reply.send(start);
            })
        })
        .await?
    }

    pub(crate) async fn schedule(
        &self,
        store: Arc<UnleashStore>,
        pool: PoolId,
        token: AdmissionSnapshotToken,
        scheduling: InvocationScheduling,
        executable: &Path,
        draining: watch::Receiver<bool>,
    ) -> Result<InvocationWorkerStep, WorkerLaunchError> {
        let gate = draining.clone();
        let executable = executable.to_path_buf();
        self.track(&gate, move |reply| async move {
            if *draining.borrow() {
                let _ = reply.send(Err(WorkerLaunchError::Draining));
                return Ok(());
            }
            let scheduler_store = Arc::clone(&store);
            let scheduled = tokio::task::spawn_blocking(move || match scheduling {
                InvocationScheduling::Explicit(inputs) => {
                    schedule_invocation_execution(&scheduler_store, pool, token, inputs)
                }
                InvocationScheduling::Native(plans) => {
                    schedule_native_invocation_execution(&scheduler_store, pool, token, plans)
                }
            })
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
            run_worker(
                store,
                (*admission).clone(),
                executable,
                draining,
                move |start| {
                    let _ = reply.send(Ok(InvocationWorkerStep::Admitted { admission, start }));
                },
            )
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
        let mut workers = self.0.lock().await;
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
        let mut workers = self.0.lock().await;
        workers.closed = true;
        while let Some(result) = workers.tasks.join_next().await {
            workers.record(result);
        }
        !workers.cleanup_unconfirmed
    }
}

struct NativeSchedulingRetry {
    deferred: Option<AdmissionSnapshotToken>,
}

pub(crate) fn spawn_native_scheduler(
    state: Arc<DaemonRuntimeState>,
    executable: PathBuf,
    wake: Arc<Notify>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut draining = state.subscribe_drain_started();
        let mut journal = state.subscriptions.observe_internal();
        let mut retry: Option<NativeSchedulingRetry> = None;
        loop {
            tokio::select! {
                biased;
                () = wait_for_drain(&mut draining) => return,
                () = wake.notified() => {},
                change = journal.changed() => {
                    if change.is_err() {
                        // A full notification channel is recoverable from the next snapshot.
                        journal = state.subscriptions.observe_internal();
                    }
                }
                () = tokio::time::sleep(NATIVE_TURN_RETRY_DELAY), if retry.is_some() => {},
            }
            let deferred = retry.take().and_then(|retry| retry.deferred);
            if state.current_mode() == DaemonMode::Ready {
                retry = drive_native_scheduler(&state, &executable, &draining, deferred).await;
            }
        }
    })
}

async fn drive_native_scheduler(
    state: &DaemonRuntimeState,
    executable: &Path,
    draining: &watch::Receiver<bool>,
    mut deferred: Option<AdmissionSnapshotToken>,
) -> Option<NativeSchedulingRetry> {
    for _ in 0..MAX_NATIVE_TURN_READS {
        if *draining.borrow() {
            return None;
        }
        let store = Arc::clone(&state.store);
        let prepared = tokio::task::spawn_blocking(move || NativeInvocationTurn::prepare(&store));
        let (pool, token, plans, may_refresh_evidence) = match prepared.await {
            Ok(Ok(NativeInvocationTurn::Prepared {
                pool,
                token,
                plans,
                may_refresh_evidence,
            })) if Some(token) != deferred => (pool, token, plans, may_refresh_evidence),
            Ok(
                Ok(NativeInvocationTurn::SnapshotExpired)
                | Err(StoreError::RevisionConflict { .. }),
            ) => continue,
            Ok(Ok(_)) => return None,
            Ok(Err(error)) => {
                tracing::warn!(code = %error.error_code(), "Native scheduling snapshot unavailable");
                return None;
            }
            Err(error) => {
                tracing::warn!(%error, "Native scheduling snapshot task failed");
                return None;
            }
        };
        if !tokio::fs::metadata(executable)
            .await
            .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        {
            tracing::warn!("Packaged invocation worker is unavailable");
            return None;
        }
        let result = state
            .invocation_workers
            .schedule(
                Arc::clone(&state.store),
                pool,
                token,
                InvocationScheduling::Native(plans),
                executable,
                draining.clone(),
            )
            .await;
        match result {
            Ok(InvocationWorkerStep::Admitted { admission, start }) => {
                publish_worker_start(state, &admission, start).await;
                return None;
            }
            Ok(InvocationWorkerStep::Deferred(_)) if may_refresh_evidence => {
                // The scheduling writer may have refreshed queued observations.
                // Re-elect only if the next snapshot actually changed.
                deferred = Some(token);
            }
            Ok(InvocationWorkerStep::Deferred(_)) | Err(WorkerLaunchError::Draining) => {
                return None;
            }
            Err(WorkerLaunchError::Admission(StoreError::RevisionConflict { .. })) => {}
            Err(error) => {
                tracing::debug!(%error, "Native scheduling turn deferred");
                return None;
            }
        }
    }
    // Publishing assignment observations can change the snapshot without a journal wakeup.
    Some(NativeSchedulingRetry { deferred })
}

async fn publish_worker_start(
    state: &DaemonRuntimeState,
    admission: &AdmissionCommit,
    start: Result<Started, WorkerLaunchError>,
) {
    let cursor = match start {
        Ok((cursor, _)) => cursor,
        Err(error) => {
            tracing::warn!(unit = %admission.unit.id(), %error, "Native worker start unconfirmed");
            match error {
                WorkerLaunchError::ContinuationUnknown { start_cursor }
                | WorkerLaunchError::ContinuationNotRecorded { start_cursor } => start_cursor,
                _ => admission.event_cursor,
            }
        }
    };
    publish_committed_events_ordered(state, cursor.stream_id, cursor.sequence.as_u64(), 1, &[])
        .await;
}

async fn run_worker(
    store: Arc<UnleashStore>,
    admission: AdmissionCommit,
    executable: PathBuf,
    mut draining: watch::Receiver<bool>,
    report: impl FnOnce(Result<Started, WorkerLaunchError>),
) -> Result<(), WorkerLaunchError> {
    if *draining.borrow() {
        report(Err(WorkerLaunchError::Draining));
        return Ok(());
    }
    let pending = match prepare_invocation_worker(Arc::clone(&store), admission, &executable).await
    {
        Ok(pending) => pending,
        Err(error) => return report_start_error(report, error),
    };
    if *draining.borrow() {
        report(Err(WorkerLaunchError::Draining));
        return pending.close().await;
    }
    let identity = pending.identity().clone();
    let mut worker = match pending
        .activate_until_shutdown(Arc::clone(&store), wait_for_drain(&mut draining))
        .await
    {
        Ok(worker) => worker,
        Err(error) => return report_start_error(report, error),
    };
    report(Ok((worker.start_cursor(), identity)));
    let completion = match worker
        .collect_output_until_shutdown(wait_for_drain(&mut draining))
        .await
    {
        Ok(completion) => completion,
        Err(error) => {
            tracing::warn!(%error, "Collecting worker output candidate failed");
            None
        }
    };
    if completion.is_none() {
        wait_for_drain(&mut draining).await;
    }
    let closed = worker.close_with_completion(completion).await;
    drop(store);
    closed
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
    use crate::worker_launch::prepare_native_sequence_admission;
    use crate::worker_shutdown_tests::{
        admission_fixture::POOL,
        worker_admission_fixture::{admit_worker_fixture, worker_test_executable},
    };
    use unleash_domain::{AttemptId, DaemonInstanceId, Sha256Digest, StepId};
    use unleash_platform::{
        ProcessVerification, current_boot_identity, effective_uid, verify_process_identity,
    };
    use unleash_store::{StoreConfig, WriteCriticality};
    use unleash_testkit::local_test_dir;

    #[test]
    #[ignore = "requires the packaged Rust worker via UNLEASH_TEST_AGENT_WORKER_BIN"]
    fn t_f008_006_reconciled_completion_keeps_an_independent_worker_available() {
        let directory = local_test_dir("native-sequence-reconciled").unwrap();
        let executable = worker_test_executable();
        let boot = current_boot_identity().unwrap();
        let mut config = StoreConfig::new(directory.path());
        config.owner_uid = effective_uid();
        boot.as_str().clone_into(&mut config.boot_identity);
        config.min_free_space_bytes = 64 * 1024 * 1024;
        // The daemon installs the observed boot during recovery, before granting a lease.
        let fresh = UnleashStore::open(config.clone()).unwrap();
        fresh.initialize_daemon_principals().unwrap();
        let instance = DaemonInstanceId::from_uuid(config.id_generator.new_uuid());
        let (_, previous, started) = fresh
            .enter_daemon_recovery(boot.as_str(), instance)
            .unwrap();
        crate::recovery::classify_and_finish_recovery(&fresh, previous, started.event_id).unwrap();
        fresh.shutdown().unwrap();
        let (store, first) = prepare_native_sequence_admission(config);
        assert_eq!(first.lease.boot_identity, boot.as_str());
        let store = Arc::new(store);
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
            let mut tasks = workers.0.lock().await;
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
        workers.0.lock().await.tasks.spawn(async move {
            wait.await.unwrap();
            Ok(())
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(10), workers.close_and_wait())
                .await
                .is_err()
        );
        {
            let state = workers.0.lock().await;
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
            .lock()
            .await
            .tasks
            .spawn(async { Err(WorkerLaunchError::ProcessExitUnconfirmed) });
        assert!(!workers.close_and_wait().await);
        assert!(!workers.close_and_wait().await);
    }
}

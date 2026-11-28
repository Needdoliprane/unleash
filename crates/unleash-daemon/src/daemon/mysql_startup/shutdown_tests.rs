// SPDX-License-Identifier: Apache-2.0
//! T-F002-001 / REQ-PERSIST-001. Shutdown deadlines and ownership of admitted connections.

use std::future::{Future, poll_fn};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::Duration;

use sqlx::{Connection, MySqlConnection};
use tokio::net::UnixListener;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Instant, timeout};
use unleash_client::{ClientConfig, EventStreamReader};
use unleash_domain::{Sequence, StopOutcome};
use unleash_platform::{ADMIN_PROOF_FILENAME, AuthorityLock, PlatformError};
use unleash_protocol::{ClientKind, SubscribeEventsRequest};
use unleash_store::NoopCutpointObserver;
use unleash_store::mysql::MySqlProjectStore;
use unleash_testkit::local_test_dir;

use super::{FixtureAuthority, RunningFixture, recover};
use crate::daemon::mysql_recovery_entry_tests::open_fixture;
use crate::executors::{DrainReport, ExecutorDrainPort, RendezvousExecutorController};
use crate::ipc::{MySqlSocketState, SocketBackend, StopRequest, spawn_accept_loop};
use crate::{DaemonConfig, DaemonError, StorageBackend};

const BUDGET: Duration = Duration::from_millis(40);
const WATCHDOG: Duration = Duration::from_secs(5);

#[derive(Default)]
struct ObservedDrain {
    budgets: Mutex<Vec<(Instant, Duration)>>,
}

impl ExecutorDrainPort for ObservedDrain {
    fn active_hosts_for_other_root(
        &self,
        directory: &Path,
        data: &Path,
    ) -> Result<Option<(PathBuf, Vec<String>)>, DaemonError> {
        RendezvousExecutorController.active_hosts_for_other_root(directory, data)
    }

    fn drain_on_stop(&self, directory: &Path, remaining: Duration) -> DrainReport {
        self.budgets
            .lock()
            .unwrap()
            .push((Instant::now(), remaining));
        RendezvousExecutorController.drain_on_stop(directory, remaining)
    }
}

async fn fixture_owner(config: DaemonConfig, mut store: MySqlProjectStore) -> RunningFixture {
    let authority = FixtureAuthority::acquire(&config).await.unwrap();
    let (mut reply, _receiver) = oneshot::channel();
    let ready = recover(&mut store, &authority.boot, &config, &mut reply)
        .await
        .unwrap();
    let (listener, socket, proof) = authority.publish().await.unwrap();
    let state = Arc::new(MySqlSocketState::new(&config, &proof, ready, store));
    let mode = Arc::clone(&state.mode);
    let connections = Arc::new(Mutex::new(Vec::new()));
    let accept = spawn_accept_loop(
        UnixListener::from_std(listener).unwrap(),
        SocketBackend::MySql(Arc::clone(&state)),
        Arc::clone(&connections),
    );
    RunningFixture {
        authority,
        state,
        mode,
        endpoint: (socket, proof),
        connections,
        accept,
        controller: config.executor_controller,
    }
}

async fn queue_project_list(owner: &RunningFixture) -> oneshot::Sender<()> {
    let (held, acquired) = oneshot::channel();
    let (release, gate) = oneshot::channel();
    let holder = Arc::clone(&owner.state);
    let blocker = tokio::spawn(async move {
        let guard = holder.store.lock().await;
        held.send(()).unwrap();
        let _ = gate.await;
        drop(guard);
    });
    timeout(WATCHDOG, acquired).await.unwrap().unwrap();
    let (queued, queued_rx) = oneshot::channel();
    let reader = Arc::clone(&owner.state);
    let list = tokio::spawn(async move {
        let mut read = std::pin::pin!(async {
            reader
                .store
                .lock()
                .await
                .list_projects_snapshot()
                .await
                .unwrap()
        });
        let waiting = poll_fn(|cx| Poll::Ready(read.as_mut().poll(cx).is_pending())).await;
        assert!(
            waiting,
            "the fixture must hold the Store before the list can run"
        );
        queued.send(()).unwrap();
        assert!(read.await.value.is_empty());
    });
    owner.connections.lock().unwrap().extend([list, blocker]);
    timeout(WATCHDOG, queued_rx).await.unwrap().unwrap();
    release
}

async fn mysql_lock_owner(observer: &mut MySqlConnection) -> Option<i64> {
    sqlx::query_scalar("SELECT CAST(IS_USED_LOCK(DATABASE()) AS SIGNED)")
        .fetch_one(observer)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires a fresh, disposable TLS-enabled MySQL 8.4 fixture"]
async fn t_f002_mysql_shutdown_bounds_queued_list_and_retains_authority() {
    let directory = local_test_dir("f002-mysql-stop").unwrap();
    let data = directory.path().join("data");
    let rendezvous = directory.path().join("rdv");
    let drain = Arc::new(ObservedDrain::default());
    let config = DaemonConfig {
        data_root: Some(data.clone()),
        rendezvous_dir: Some(rendezvous.clone()),
        storage_backend: StorageBackend::MySql,
        executor_controller: drain.clone(),
        shutdown_drain_timeout: BUDGET,
        ..DaemonConfig::default()
    };
    let (options, store, mut observer) = open_fixture().await;
    let initial_writer = mysql_lock_owner(&mut observer).await.unwrap();
    let owner = fixture_owner(config, store).await;
    let socket = owner.endpoint.0.clone();
    let release = queue_project_list(&owner).await;
    let (requests, receiver) = mpsc::channel(4);
    let (stopped, report) = watch::channel(None);
    let coordinator = tokio::spawn(owner.wait_for_stop(receiver, stopped, BUDGET));
    let (ack, first) = oneshot::channel();
    requests
        .send(StopRequest {
            reason: "queued ListProjects".into(),
            drain_timeout_override: None,
            ack: Some(ack),
        })
        .await
        .unwrap();
    drop(requests);

    let bounded = timeout(Duration::from_millis(500), first).await;
    let os_held = matches!(
        AuthorityLock::acquire_in(&rendezvous, &data),
        Err(PlatformError::DaemonAlreadyRunning { .. }
            | PlatformError::AuthorityAlreadyActive { .. })
    );
    let writer_while_queued = mysql_lock_owner(&mut observer).await;
    let reported_early = report.borrow().is_some();
    tokio::time::sleep(BUDGET).await;
    let released_at = Instant::now();
    release.send(()).unwrap();
    timeout(WATCHDOG, coordinator).await.unwrap().unwrap();
    assert_eq!(
        report.borrow().as_ref().unwrap().outcome,
        StopOutcome::Complete
    );
    assert!(!socket.exists());
    assert_eq!(mysql_lock_owner(&mut observer).await, None);
    let mut next = AuthorityLock::acquire_in(&rendezvous, &data).unwrap();
    let successor = MySqlProjectStore::connect(options, Arc::new(NoopCutpointObserver))
        .await
        .unwrap();
    successor.shutdown().await.unwrap();
    next.release().unwrap();
    observer.close().await.unwrap();

    assert!(
        matches!(bounded, Ok(Ok(Err(DaemonError::InvalidConfiguration(_))))),
        "shutdown did not report its deadline while ListProjects was queued"
    );
    assert!(
        os_held,
        "shutdown released the OS lock while the list was queued"
    );
    assert_eq!(writer_while_queued, Some(initial_writer));
    assert!(
        !reported_early,
        "shutdown reported completion before the queued list finished"
    );
    let calls = drain.budgets.lock().unwrap();
    assert_eq!(calls.len(), 1);
    let (called, remaining) = calls.first().unwrap();
    assert!(*remaining <= BUDGET);
    if *called >= released_at {
        assert!(
            remaining.is_zero(),
            "executor drain received a fresh budget after expiry"
        );
    }
}

#[tokio::test]
#[ignore = "requires a fresh, disposable TLS-enabled MySQL 8.4 fixture"]
async fn t_f002_mysql_shutdown_cancels_queued_subscription_page() {
    let directory = local_test_dir("f002-mysql-page").unwrap();
    let data = directory.path().join("data");
    let rendezvous = directory.path().join("rdv");
    let config = DaemonConfig {
        data_root: Some(data.clone()),
        rendezvous_dir: Some(rendezvous.clone()),
        storage_backend: StorageBackend::MySql,
        ..DaemonConfig::default()
    };
    let (_, store, mut observer) = open_fixture().await;
    let initial_writer = mysql_lock_owner(&mut observer).await.unwrap();
    let owner = fixture_owner(config, store).await;
    let socket = owner.endpoint.0.clone();
    let proof = rendezvous.join(ADMIN_PROOF_FILENAME);
    let release = queue_project_list(&owner).await;
    let mut reader = EventStreamReader::subscribe(
        &ClientConfig::new(socket.clone(), ClientKind::Cli, "f002-mysql-fixture"),
        &SubscribeEventsRequest {
            stream_id: owner.state.ready.stream_id,
            after_sequence: Sequence::new(0),
            project_id: None,
            aggregate_id: None,
            batch_limit: 1,
        },
    )
    .await
    .unwrap();
    // On this current-thread runtime the server registers, then polls the first
    // page against the held Store before yielding back to the fixture.
    timeout(WATCHDOG, async {
        while !owner.state.subscriptions.has_subscribers() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();

    let (requests, receiver) = mpsc::channel(1);
    let (ack, reply) = oneshot::channel();
    let (stopped, report) = watch::channel(None);
    requests
        .send(StopRequest {
            reason: "queued subscription page".into(),
            drain_timeout_override: None,
            ack: Some(ack),
        })
        .await
        .unwrap();
    drop(requests);
    let coordinator = tokio::spawn(owner.wait_for_stop(receiver, stopped, BUDGET));
    let mut read = std::pin::pin!(reader.next_frame());
    let early = timeout(Duration::from_millis(500), &mut read).await;
    let shutdown = timeout(WATCHDOG, reply).await.unwrap().unwrap();
    let reported_early = report.borrow().is_some();
    let endpoint_held = socket.exists() && proof.exists();
    let os_held = matches!(
        AuthorityLock::acquire_in(&rendezvous, &data),
        Err(PlatformError::DaemonAlreadyRunning { .. }
            | PlatformError::AuthorityAlreadyActive { .. })
    );
    let writer_while_held = mysql_lock_owner(&mut observer).await;

    release.send(()).unwrap();
    let (finished_while_held, frame) = match early {
        Ok(frame) => (true, frame),
        Err(_) => (false, timeout(WATCHDOG, read).await.unwrap()),
    };
    timeout(WATCHDOG, coordinator).await.unwrap().unwrap();
    let writer_after_cleanup = mysql_lock_owner(&mut observer).await;
    observer.close().await.unwrap();

    assert!(
        finished_while_held,
        "queued subscription page outlived shutdown while the Store mutex was held"
    );
    assert!(matches!(frame, Ok(None)), "queued page produced {frame:?}");
    assert!(matches!(
        shutdown,
        Err(DaemonError::InvalidConfiguration(_))
    ));
    assert!(!reported_early);
    assert!(endpoint_held);
    assert!(os_held);
    assert_eq!(writer_while_held, Some(initial_writer));
    assert_eq!(
        report.borrow().as_ref().unwrap().outcome,
        StopOutcome::Complete
    );
    assert!(!socket.exists() && !proof.exists());
    assert_eq!(writer_after_cleanup, None);
    let mut next = AuthorityLock::acquire_in(&rendezvous, &data).unwrap();
    next.release().unwrap();
}

async fn queue_interrupted_and_held(
    owner: &RunningFixture,
) -> (oneshot::Sender<()>, oneshot::Receiver<()>) {
    let interrupted = tokio::spawn(std::future::pending::<()>());
    let cancellation = interrupted.abort_handle();
    let (release, gate) = oneshot::channel();
    let (entered, waiting) = oneshot::channel();
    let (finished, done) = oneshot::channel();
    let held = tokio::spawn(async move {
        entered.send(()).unwrap();
        gate.await.unwrap();
        finished.send(()).unwrap();
    });
    owner
        .connections
        .lock()
        .unwrap()
        .extend([interrupted, held]);
    timeout(WATCHDOG, waiting).await.unwrap().unwrap();

    // Finish acceptance and cancellation before the first poll of the coordinator.
    cancellation.abort();
    owner.state.access.stop_accepting();
    timeout(WATCHDOG, async {
        while !cancellation.is_finished() || !owner.accept.is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    (release, done)
}

#[tokio::test]
#[ignore = "requires a fresh, disposable TLS-enabled MySQL 8.4 fixture"]
async fn t_f002_mysql_shutdown_joins_remaining_connection_after_join_error() {
    let directory = local_test_dir("f002-mysql-join").unwrap();
    let data = directory.path().join("data");
    let rendezvous = directory.path().join("rdv");
    let config = DaemonConfig {
        data_root: Some(data.clone()),
        rendezvous_dir: Some(rendezvous.clone()),
        storage_backend: StorageBackend::MySql,
        ..DaemonConfig::default()
    };
    let (options, store, mut observer) = open_fixture().await;
    let initial_writer = mysql_lock_owner(&mut observer).await.unwrap();
    let owner = fixture_owner(config, store).await;
    let socket = owner.endpoint.0.clone();
    let proof = rendezvous.join(ADMIN_PROOF_FILENAME);
    let (release, done) = queue_interrupted_and_held(&owner).await;
    let (requests, receiver) = mpsc::channel(1);
    let (ack, mut reply) = oneshot::channel();
    let (stopped, report) = watch::channel(None);
    requests
        .send(StopRequest {
            reason: "interrupted IPC connection".into(),
            drain_timeout_override: None,
            ack: Some(ack),
        })
        .await
        .unwrap();
    drop(requests);
    let mut coordinator =
        std::pin::pin!(owner.wait_for_stop(receiver, stopped, Duration::from_secs(30)));
    let returned_early = poll_fn(|cx| Poll::Ready(coordinator.as_mut().poll(cx).is_ready())).await;
    let early_reply = reply.try_recv().ok();
    let reported_early = report.borrow().is_some();
    let os_held = matches!(
        AuthorityLock::acquire_in(&rendezvous, &data),
        Err(PlatformError::DaemonAlreadyRunning { .. }
            | PlatformError::AuthorityAlreadyActive { .. })
    );
    let writer_while_held = mysql_lock_owner(&mut observer).await;
    let endpoint_while_held = socket.exists() && proof.exists();

    release.send(()).unwrap();
    timeout(WATCHDOG, done).await.unwrap().unwrap();
    if !returned_early {
        timeout(WATCHDOG, coordinator).await.unwrap();
    }
    let acknowledged_early = early_reply.is_some();
    let result = match early_reply {
        Some(result) => result,
        None => timeout(WATCHDOG, reply).await.unwrap().unwrap(),
    };
    let writer_after_cleanup = mysql_lock_owner(&mut observer).await;
    observer.close().await.unwrap();

    assert!(
        !returned_early && !acknowledged_early && !reported_early,
        "shutdown returned after a failed join while another IPC connection was still active"
    );
    assert!(os_held, "the OS authority must stay held during the join");
    assert!(
        endpoint_while_held,
        "the socket and proof must stay published during the join"
    );
    assert_eq!(writer_while_held, Some(initial_writer));
    assert!(matches!(
        result,
        Err(DaemonError::InvalidConfiguration(message))
            if message.starts_with("Terminaison d'une connexion IPC interrompue")
    ));
    assert!(!socket.exists());
    assert!(!proof.exists());
    assert_eq!(writer_after_cleanup, None);
    let mut next = AuthorityLock::acquire_in(&rendezvous, &data).unwrap();
    let successor = MySqlProjectStore::connect(options, Arc::new(NoopCutpointObserver))
        .await
        .unwrap();
    successor.shutdown().await.unwrap();
    next.release().unwrap();
}

// SPDX-License-Identifier: Apache-2.0
//! T-F002-001 / REQ-PERSIST-001. The shutdown deadline includes an admitted project list.
#![expect(clippy::unwrap_used, reason = "Fixture setup and assertions")]

use std::future::{Future, poll_fn};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::task::Poll;
use std::time::Duration;

use sqlx::{Connection, MySqlConnection};
use tokio::net::UnixListener;
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot, watch};
use tokio::time::{Instant, timeout};
use unleash_domain::StopOutcome;
use unleash_platform::{AuthorityLock, PlatformError};
use unleash_store::NoopCutpointObserver;
use unleash_store::mysql::MySqlProjectStore;
use unleash_testkit::local_test_dir;

use super::{FixtureAuthority, RunningFixture, recover};
use crate::auth::AdministrativeAuthVerifier;
use crate::daemon::mysql_recovery_entry_tests::open_fixture;
use crate::executors::{DrainReport, ExecutorDrainPort, RendezvousExecutorController};
use crate::ipc::{MySqlSocketState, SocketAccess, SocketBackend, StopRequest, spawn_accept_loop};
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
    let mode = Arc::new(RwLock::new(ready.mode));
    let (listener, socket, proof) = authority.publish().await.unwrap();
    let verifier = Arc::new(AdministrativeAuthVerifier {
        inner: config.auth_verifier,
        expected: proof.clone(),
    });
    let state = Arc::new(MySqlSocketState {
        access: SocketAccess::new(verifier, config.max_connections),
        ready,
        store: AsyncMutex::new(store),
    });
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
        Err(
            PlatformError::DaemonAlreadyRunning { .. } | PlatformError::AuthorityAlreadyActive { .. }
        )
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

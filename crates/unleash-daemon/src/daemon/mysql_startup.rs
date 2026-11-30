// SPDX-License-Identifier: Apache-2.0
//! Private startup for the qualified `MySQL` fixture. The session stays with its socket owner.

#[cfg(test)]
mod shutdown_tests;

use std::mem::ManuallyDrop;
use std::os::unix::net::UnixListener as StdListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use sqlx::mysql::MySqlConnectOptions;
use tokio::net::UnixListener;
use tokio::sync::{Mutex as AsyncMutex, Semaphore, mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use unleash_domain::{DaemonInstanceId, DaemonMode, IdGeneratorPort, Sequence};
use unleash_platform::{AuthorityLock, current_boot_identity, effective_uid};
use unleash_protocol::{AdminProof, IpcError};
use unleash_store::mysql::MySqlProjectStore;
use unleash_store::{
    CommitCommandRequest, CommitOutcome, DaemonStateRow, NoopCutpointObserver, ReadEventsOutcome,
    SequentialUuidGenerator, StoreError,
};

use super::recovery_entry::{RecoveryEntryStore, prepare_daemon_recovery};
use super::{
    DaemonHandle, DaemonStartOutcome, PendingAdminProof, ShutdownCleanupError, UnleashDaemon,
    WorkerRuntime, drain_connection_tasks, install_admin_proof, prepare_socket_listener_blocking,
    remove_socket_and_proof, resolve_paths_and_acquire_lock_blocking,
};
use crate::auth::AdministrativeAuthVerifier;
use crate::error::store_error_to_ipc_error;
use crate::executors::{DrainReport, ExecutorDrainPort};
use crate::ipc::{MySqlSocketState, SocketAccess, SocketBackend, StopRequest, spawn_accept_loop};
use crate::{DaemonConfig, DaemonError, StorageBackend, SubscriptionHub};

type StartupReply = oneshot::Sender<Result<DaemonStartOutcome, DaemonError>>;

impl MySqlSocketState {
    fn new(
        config: &DaemonConfig,
        proof: &AdminProof,
        ready: DaemonStateRow,
        store: MySqlProjectStore,
    ) -> Self {
        let verifier = Arc::new(AdministrativeAuthVerifier {
            inner: Arc::clone(&config.auth_verifier),
            expected: proof.clone(),
        });
        Self {
            access: SocketAccess::new(verifier, config.max_connections),
            mode: Arc::new(RwLock::new(ready.mode)),
            ready,
            store: AsyncMutex::new(store),
            post_commit_hook: config.post_commit_hook.clone(),
            in_flight_mutations: Semaphore::new(config.max_in_flight_mutations.max(1)),
            subscriptions: SubscriptionHub::new(config.subscriber_queue_capacity),
            subscriber_write_timeout: config.subscriber_write_timeout,
        }
    }

    /// Commits a creation and publishes its retained event to active subscribers.
    ///
    /// # Cancellation
    /// The socket owner drains this task before releasing the session. A client
    /// that loses its reply can inspect the receipt with the original command ID.
    pub(crate) async fn commit_project(
        &self,
        request: CommitCommandRequest,
    ) -> Result<CommitOutcome, IpcError> {
        let command = request.envelope.command_id;
        // Keep commits and notifications ordered on the single writer. A subscriber
        // registering after publication reads the same event during catch-up.
        let mut store = self
            .store_for_request()
            .await
            .map_err(|error| error.with_command_id(command))?;
        let outcome = store
            .commit_command(request)
            .await
            .map_err(|error| store_error_to_ipc_error(&error, Some(command)))?;
        if let CommitOutcome::Committed(receipt) = &outcome
            && self.subscriptions.has_subscribers()
            && self.access.is_accepting()
        {
            let target = receipt.event_cursor;
            let after = Sequence::new(target.sequence.as_u64().saturating_sub(1));
            if let Ok(ReadEventsOutcome::Events { events, cursor }) =
                store.read_events(target.stream_id, after, 1, None).await
                && cursor == target
                && let [event] = events.as_slice()
                && event.command_id == Some(receipt.command_id)
                && event.aggregate_id == receipt.aggregate_id
            {
                self.subscriptions.publish_events(&events);
            } else {
                // The receipt is committed. Subscribers can resume from their last cursor.
                tracing::warn!(
                    command_id = %receipt.command_id,
                    "Relecture de l'événement MySQL indisponible pour les abonnés"
                );
                self.subscriptions.close_all();
            }
        }
        Ok(outcome)
    }
}

impl UnleashDaemon {
    /// Starts the private socket only after the fixture Store has committed recovery.
    ///
    /// # Cancellation
    /// The owner completes or closes the session under its lock if the caller disappears.
    pub(super) async fn start_mysql_fixture(
        config: DaemonConfig,
        options: MySqlConnectOptions,
    ) -> Result<DaemonStartOutcome, DaemonError> {
        let (mut reply, result) = oneshot::channel();
        tokio::spawn(async move {
            let outcome = start_owned(config, options, &mut reply).await;
            // A returned handle whose receiver is gone requests shutdown on drop.
            let _ = reply.send(outcome);
        });
        result.await.map_err(|_| {
            DaemonError::InvalidConfiguration("Démarrage du socket MySQL interrompu".into())
        })?
    }
}

struct FixtureAuthority {
    // Once acquired, only a confirmed close may release this lock, including on cancellation.
    lock: ManuallyDrop<Arc<Mutex<AuthorityLock>>>,
    data_root: PathBuf,
    directory: PathBuf,
    boot: String,
}

impl FixtureAuthority {
    async fn acquire(config: &DaemonConfig) -> Result<Self, DaemonError> {
        let data = config.data_root.clone();
        let rendezvous = config.rendezvous_dir.clone();
        // Même résolution du rendez-vous canonique que le démarrage ordinaire (REQ-CORE-001).
        let runtime_root = config.runtime_root.clone();
        let controller = Arc::clone(&config.executor_controller);
        tokio::task::spawn_blocking(move || {
            let (_, data_root, directory, lock) =
                resolve_paths_and_acquire_lock_blocking(data, rendezvous, runtime_root)?;
            let lock = lock?;
            if let Some((active_data_root, active_hosts)) =
                controller.active_hosts_for_other_root(&directory, &data_root)?
            {
                return Err(DaemonError::AuthoritySwitchBlocked {
                    active_data_root,
                    requested_data_root: data_root,
                    active_hosts,
                });
            }
            let boot = current_boot_identity()?.as_str().to_owned();
            Ok(Self {
                lock: ManuallyDrop::new(Arc::new(Mutex::new(lock))),
                data_root,
                directory,
                boot,
            })
        })
        .await
        .map_err(|error| DaemonError::InvalidConfiguration(format!("Verrou MySQL : {error}")))?
    }

    async fn publish(&self) -> Result<(StdListener, PathBuf, AdminProof), DaemonError> {
        let lock = Arc::clone(&self.lock);
        let directory = self.directory.clone();
        tokio::task::spawn_blocking(move || {
            let held = lock.lock().unwrap_or_else(PoisonError::into_inner);
            let mut proof = PendingAdminProof {
                dir: &directory,
                proof: install_admin_proof(&directory)?,
                armed: true,
            };
            let (listener, path) = prepare_socket_listener_blocking(&held)?;
            proof.armed = false;
            Ok((listener, path, proof.proof.clone()))
        })
        .await
        .map_err(|error| DaemonError::InvalidConfiguration(format!("Socket MySQL : {error}")))?
    }

    async fn close_session(
        self,
        store: MySqlProjectStore,
        endpoint: Option<(PathBuf, AdminProof)>,
    ) -> Result<(), DaemonError> {
        // The live session owns MySQL's writer lock. An uncertain unlink must
        // retain it alongside the OS authority until the process exits.
        let store = ManuallyDrop::new(store);
        if let Some(endpoint) = endpoint {
            self.remove_endpoint(endpoint).await?;
        }
        ManuallyDrop::into_inner(store).shutdown().await?;
        self.release().await
    }

    async fn remove_endpoint(
        &self,
        (socket, proof): (PathBuf, AdminProof),
    ) -> Result<(), DaemonError> {
        let directory = self.directory.clone();
        tokio::task::spawn_blocking(move || remove_socket_and_proof(&socket, &directory, &proof))
            .await
            .map_err(|error| {
                DaemonError::InvalidConfiguration(format!("Retrait du socket MySQL : {error}"))
            })?
    }

    async fn release(self) -> Result<(), DaemonError> {
        tokio::task::spawn_blocking(move || {
            self.lock
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .release()?;
            drop(ManuallyDrop::into_inner(self.lock));
            Ok(())
        })
        .await
        .map_err(|error| DaemonError::InvalidConfiguration(format!("Libération MySQL : {error}")))?
    }
}

async fn recover(
    store: &mut MySqlProjectStore,
    boot: &str,
    config: &DaemonConfig,
    reply: &mut StartupReply,
) -> Result<DaemonStateRow, DaemonError> {
    if store.daemon_state().await?.owner_uid != effective_uid() {
        return Err(
            StoreError::InvariantViolation("UID de l'autorité MySQL divergent".into()).into(),
        );
    }
    let uuid = config.store_overrides.id_generator.as_deref().map_or_else(
        || SequentialUuidGenerator::default().new_uuid(),
        IdGeneratorPort::new_uuid,
    );
    let instance = DaemonInstanceId::from_uuid(uuid);
    let (_, _, started) =
        prepare_daemon_recovery(RecoveryEntryStore::MySql { store, instance }, boot).await?;
    if let Some(gate) = &config.recovery_gate {
        tokio::select! {
            () = gate.enter_and_wait() => {},
            () = reply.closed() => {
                return Err(DaemonError::InvalidConfiguration("Démarrage MySQL abandonné".into()));
            }
        }
    }
    let (ready, _) = store.finish_daemon_recovery(started.event_id).await?;
    if ready.mode != DaemonMode::Ready {
        return Err(StoreError::InvariantViolation("Reprise MySQL non finalisée".into()).into());
    }
    Ok(ready)
}

async fn start_owned(
    config: DaemonConfig,
    options: MySqlConnectOptions,
    reply: &mut StartupReply,
) -> Result<DaemonStartOutcome, DaemonError> {
    if config.storage_backend != StorageBackend::MySql {
        return Err(DaemonError::InvalidConfiguration(
            "Fixture MySQL attendue".into(),
        ));
    }
    let authority = FixtureAuthority::acquire(&config).await?;
    let cutpoints = config
        .store_overrides
        .cutpoints
        .clone()
        .unwrap_or_else(|| Arc::new(NoopCutpointObserver));
    let mut store = match MySqlProjectStore::connect(options, cutpoints).await {
        Ok(store) => store,
        Err(error) => {
            authority.release().await?;
            return Err(error.into());
        }
    };
    let preparing = async {
        let ready = recover(&mut store, &authority.boot, &config, reply).await?;
        let endpoint = authority.publish().await?;
        Ok::<_, DaemonError>((ready, endpoint))
    }
    .await;
    let (ready, (listener, socket_path, proof)) = match preparing {
        Ok(prepared) => prepared,
        Err(error) => {
            authority.close_session(store, None).await?;
            return Err(error);
        }
    };
    let listener = match UnixListener::from_std(listener) {
        Ok(listener) => listener,
        Err(error) => {
            authority
                .close_session(store, Some((socket_path, proof)))
                .await?;
            return Err(error.into());
        }
    };
    let state = Arc::new(MySqlSocketState::new(&config, &proof, ready, store));
    let mode = Arc::clone(&state.mode);
    let (_ready_tx, ready_rx) = watch::channel(Some(Ok(())));
    let (stopped_tx, stopped_rx) = watch::channel(None);
    let (stop_tx, stop_rx) = mpsc::channel(4);
    let handle = DaemonHandle {
        runtime: WorkerRuntime::MySql,
        socket_path: socket_path.clone(),
        data_root: authority.data_root.clone(),
        rendezvous_dir: authority.directory.clone(),
        authority_generation: state.ready.authority_generation,
        daemon_epoch: state.ready.daemon_epoch,
        daemon_instance_id: state.ready.daemon_instance_id,
        stream_id: state.ready.stream_id,
        mode: Arc::clone(&mode),
        ready_rx,
        stopped_rx,
        stop_tx,
    };
    let connections = Arc::new(Mutex::new(Vec::new()));
    let accept = spawn_accept_loop(
        listener,
        SocketBackend::MySql(Arc::clone(&state)),
        Arc::clone(&connections),
    );
    let owner = RunningFixture {
        authority,
        state,
        mode,
        endpoint: (socket_path, proof),
        connections,
        accept,
        controller: config.executor_controller,
    };
    tokio::spawn(owner.wait_for_stop(stop_rx, stopped_tx, config.shutdown_drain_timeout));
    Ok(DaemonStartOutcome::Started(handle))
}

struct RunningFixture {
    authority: FixtureAuthority,
    state: Arc<MySqlSocketState>,
    mode: Arc<RwLock<DaemonMode>>,
    endpoint: (PathBuf, AdminProof),
    connections: Arc<Mutex<Vec<JoinHandle<()>>>>,
    accept: JoinHandle<()>,
    controller: Arc<dyn ExecutorDrainPort>,
}

struct ShutdownFailure {
    error: DaemonError,
    owner: Option<Box<RunningFixture>>,
}

impl From<DaemonError> for ShutdownFailure {
    fn from(error: DaemonError) -> Self {
        Self { error, owner: None }
    }
}

impl ShutdownFailure {
    async fn notify_waiters(
        self,
        mut requests: mpsc::Receiver<StopRequest>,
        ack: Option<oneshot::Sender<Result<DrainReport, DaemonError>>>,
    ) {
        tracing::error!(error = %self.error, "Erreur à l'arrêt du socket MySQL");
        let message = match &self.error {
            DaemonError::InvalidConfiguration(message) => message.clone(),
            error => error.to_string(),
        };
        let retained = self.owner.map(ManuallyDrop::new);
        if let Some(ack) = ack {
            let _ = ack.send(Err(self.error));
        }
        while let Some(request) = requests.recv().await {
            if let Some(ack) = request.ack {
                let _ = ack.send(Err(DaemonError::InvalidConfiguration(message.clone())));
            }
        }
        if let Some(owner) = retained {
            // The last caller leaving cannot resolve an unknown controller or unlink outcome.
            std::future::pending::<()>().await;
            drop(ManuallyDrop::into_inner(owner));
        }
    }
}

impl RunningFixture {
    async fn wait_for_stop(
        self,
        mut requests: mpsc::Receiver<StopRequest>,
        stopped: watch::Sender<Option<DrainReport>>,
        timeout: Duration,
    ) {
        let request = requests.recv().await;
        let budget = request
            .as_ref()
            .and_then(|request| request.drain_timeout_override)
            .unwrap_or(timeout);
        let timer = tokio::time::sleep(budget);
        let mut cleanup = std::pin::pin!(self.shutdown(timer.deadline()));
        let mut ack = request.and_then(|request| request.ack);
        // Expiry bounds the reply. The coordinator still owns the same cleanup
        // future and all the connections it is joining, even after the caller leaves.
        let result = tokio::select! {
            biased;
            result = &mut cleanup => result,
            () = timer => loop {
                if let Some(reply) = ack.take() {
                    let _ = reply.send(Err(DaemonError::InvalidConfiguration(
                        "Délai d'arrêt MySQL atteint, nettoyage en cours".into(),
                    )));
                }
                tokio::select! {
                    biased;
                    result = &mut cleanup => break result,
                    next = requests.recv() => match next {
                        Some(request) => ack = request.ack,
                        None => break cleanup.await,
                    },
                }
            },
        };
        match result {
            Ok(report) => {
                let _ = stopped.send_replace(Some(report.clone()));
                if let Some(ack) = ack {
                    let _ = ack.send(Ok(report));
                }
            }
            Err(failure) => {
                drop(stopped);
                failure.notify_waiters(requests, ack).await;
            }
        }
    }

    async fn drain(
        &mut self,
        deadline: Instant,
    ) -> Result<(DrainReport, Option<DaemonError>), DaemonError> {
        self.state.access.stop_accepting();
        *self.mode.write().unwrap_or_else(PoisonError::into_inner) = DaemonMode::Draining;
        self.state.subscriptions.close_all();
        let mut join_error = (&mut self.accept).await.err().map(|error| {
            DaemonError::InvalidConfiguration(format!("Arrêt acceptation MySQL : {error}"))
        });
        loop {
            // A failed join consumes that terminal task and restores every remaining handle.
            match drain_connection_tasks(&self.connections, None).await {
                Ok(()) => break,
                Err(ShutdownCleanupError::Failed(error)) => {
                    tracing::warn!(%error, "Connexion IPC MySQL interrompue");
                    let _ = join_error.get_or_insert(error);
                }
                Err(ShutdownCleanupError::Pending(_)) => tokio::task::yield_now().await,
            }
        }
        let directory = self.authority.directory.clone();
        let controller = Arc::clone(&self.controller);
        let report = tokio::task::spawn_blocking(move || {
            let remaining = deadline.saturating_duration_since(Instant::now());
            controller.drain_on_stop(&directory, remaining)
        })
        .await
        .map_err(|error| DaemonError::InvalidConfiguration(format!("Drain MySQL : {error}")))?;
        Ok((report, join_error))
    }

    async fn shutdown(self, deadline: Instant) -> Result<DrainReport, ShutdownFailure> {
        // Cancellation while the controller is outstanding keeps both writer locks.
        let mut owner = ManuallyDrop::new(self);
        let drained = owner.drain(deadline).await;
        let mut owner = ManuallyDrop::into_inner(owner);
        let (report, join_error) = match drained {
            Ok(drained) => drained,
            Err(error) => return Err(owner.retained_failure(error)),
        };
        let state = match Arc::try_unwrap(owner.state) {
            Ok(state) => state,
            Err(state) => {
                owner.state = state;
                return Err(owner.retained_failure(DaemonError::InvalidConfiguration(
                    "Session MySQL encore détenue à l'arrêt".into(),
                )));
            }
        };
        // Keep the exclusive Store alive until removal is confirmed, including on cancellation.
        let state = ManuallyDrop::new(state);
        if let Err(error) = owner
            .authority
            .remove_endpoint(owner.endpoint.clone())
            .await
        {
            owner.state = Arc::new(ManuallyDrop::into_inner(state));
            return Err(owner.retained_failure(error));
        }
        let store = ManuallyDrop::into_inner(state).store.into_inner();
        owner.authority.close_session(store, None).await?;
        *owner.mode.write().unwrap_or_else(PoisonError::into_inner) = DaemonMode::Stopped;
        join_error.map_or(Ok(report), |error| Err(error.into()))
    }

    fn retained_failure(self, error: DaemonError) -> ShutdownFailure {
        ShutdownFailure {
            error,
            owner: Some(Box::new(self)),
        }
    }
}

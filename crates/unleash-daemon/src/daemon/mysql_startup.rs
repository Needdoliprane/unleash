// SPDX-License-Identifier: Apache-2.0
//! Private startup for the qualified MySQL fixture. The session stays with its socket owner.

#[cfg(test)]
mod shutdown_tests;

use std::mem::ManuallyDrop;
use std::os::unix::net::UnixListener as StdListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use sqlx::mysql::MySqlConnectOptions;
use tokio::net::UnixListener;
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use unleash_domain::{DaemonInstanceId, DaemonMode, IdGeneratorPort};
use unleash_platform::{AuthorityLock, current_boot_identity, effective_uid};
use unleash_protocol::AdminProof;
use unleash_store::mysql::MySqlProjectStore;
use unleash_store::{DaemonStateRow, NoopCutpointObserver, SequentialUuidGenerator, StoreError};

use super::recovery_entry::{RecoveryEntryStore, prepare_daemon_recovery};
use super::{
    DaemonHandle, DaemonStartOutcome, PendingAdminProof, ShutdownCleanupError, UnleashDaemon,
    WorkerRuntime, drain_connection_tasks, install_admin_proof, prepare_socket_listener_blocking,
    remove_socket_and_proof, resolve_paths_and_acquire_lock_blocking,
};
use crate::auth::AdministrativeAuthVerifier;
use crate::executors::{DrainReport, ExecutorDrainPort};
use crate::ipc::{MySqlSocketState, SocketAccess, SocketBackend, StopRequest, spawn_accept_loop};
use crate::{DaemonConfig, DaemonError, StorageBackend};

type StartupReply = oneshot::Sender<Result<DaemonStartOutcome, DaemonError>>;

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
        let controller = Arc::clone(&config.executor_controller);
        tokio::task::spawn_blocking(move || {
            let (_, data_root, directory, lock) =
                resolve_paths_and_acquire_lock_blocking(data, rendezvous)?;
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
        if let Some((socket, proof)) = endpoint {
            let directory = self.directory.clone();
            tokio::task::spawn_blocking(move || {
                remove_socket_and_proof(&socket, &directory, &proof)
            })
            .await
            .map_err(|error| {
                DaemonError::InvalidConfiguration(format!("Retrait du socket MySQL : {error}"))
            })??;
        }
        ManuallyDrop::into_inner(store).shutdown().await?;
        self.release().await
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
    let uuid = config
        .store_overrides
        .id_generator
        .as_deref()
        .map_or_else(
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
    let verifier = Arc::new(AdministrativeAuthVerifier {
        inner: config.auth_verifier,
        expected: proof.clone(),
    });
    let mode = Arc::new(RwLock::new(ready.mode));
    let (_ready_tx, ready_rx) = watch::channel(Some(Ok(())));
    let (stopped_tx, stopped_rx) = watch::channel(None);
    let (stop_tx, stop_rx) = mpsc::channel(4);
    let handle = DaemonHandle {
        runtime: WorkerRuntime::MySql,
        socket_path: socket_path.clone(),
        data_root: authority.data_root.clone(),
        rendezvous_dir: authority.directory.clone(),
        authority_generation: ready.authority_generation,
        daemon_epoch: ready.daemon_epoch,
        daemon_instance_id: ready.daemon_instance_id,
        stream_id: ready.stream_id,
        mode: Arc::clone(&mode),
        ready_rx,
        stopped_rx,
        stop_tx,
    };
    let state = Arc::new(MySqlSocketState {
        access: SocketAccess::new(verifier, config.max_connections),
        ready,
        store: AsyncMutex::new(store),
    });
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
        match &result {
            Ok(report) => {
                let _ = stopped.send_replace(Some(report.clone()));
            }
            Err(error) => tracing::error!(%error, "Nettoyage du socket MySQL incomplet"),
        }
        if let Some(ack) = ack {
            let _ = ack.send(result);
        }
    }

    async fn shutdown(self, deadline: Instant) -> Result<DrainReport, DaemonError> {
        *self.mode.write().unwrap_or_else(PoisonError::into_inner) = DaemonMode::Draining;
        self.state.access.stop_accepting();
        self.accept.await.map_err(|error| {
            DaemonError::InvalidConfiguration(format!("Arrêt acceptation MySQL : {error}"))
        })?;
        drain_connection_tasks(&self.connections, None)
            .await
            .map_err(|error| match error {
                ShutdownCleanupError::Failed(error) => error,
                ShutdownCleanupError::Pending(message) => {
                    DaemonError::InvalidConfiguration(message.into())
                }
            })?;
        let directory = self.authority.directory.clone();
        let controller = self.controller;
        let report = tokio::task::spawn_blocking(move || {
            let remaining = deadline.saturating_duration_since(Instant::now());
            controller.drain_on_stop(&directory, remaining)
        })
        .await
        .map_err(|error| DaemonError::InvalidConfiguration(format!("Drain MySQL : {error}")))?;
        let state = Arc::try_unwrap(self.state).map_err(|_| {
            DaemonError::InvalidConfiguration("Session MySQL encore détenue à l'arrêt".into())
        })?;
        self.authority
            .close_session(state.store.into_inner(), Some(self.endpoint))
            .await?;
        *self.mode.write().unwrap_or_else(PoisonError::into_inner) = DaemonMode::Stopped;
        Ok(report)
    }
}

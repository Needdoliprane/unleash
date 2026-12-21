// SPDX-License-Identifier: Apache-2.0
//! Point d'entrée de composition et cycle de vie complet du daemon Unleash (`unleashd`).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::sync::{Mutex as AsyncMutex, Semaphore, mpsc, watch};
use unleash_browser::LocalInventorySearchPaths;
use unleash_domain::{
    AuthorityGeneration, DaemonEpoch, DaemonInstanceId, DaemonMode, InvocationId, StreamId,
};
use unleash_platform::{
    ADMIN_PROOF_FILENAME, AuthorityLock, FilesystemQualifier, OsFilesystemQualifier, PlatformError,
    PlatformPaths, assert_not_under_claude, bind_private_unix_listener, current_boot_identity,
    effective_uid, prepare_canonical_rendezvous_dir, prepare_rendezvous_dir_in_runtime_root,
    qualify_local_filesystem_with, read_admin_credential, validate_rendezvous_dir,
    validate_socket_file, verify_same_uid_peer, write_private_file_atomic,
};
use unleash_protocol::{
    AdminProof, ClientKind, EventEnvelope, HelloRequest, HelloResponse, MAX_FRAME_BYTES,
    ProtocolVersion, from_json_str_strict,
};
use unleash_store::store::{StoreMountInfo, StoreMountQualifier};
use unleash_store::{
    DaemonShutdownPhase, DaemonStateRow, StoreConfig, StoreError, StoreOpenFailure, UnleashStore,
};

use crate::auth::AdministrativeAuthVerifier;
pub use crate::backup_service::ScheduledBackupTickOutcome;
use crate::config::{DaemonConfig, StorageBackend};
use crate::error::DaemonError;
use crate::executors::{DrainReport, ExecutorDrainPort};
use crate::ipc::{
    DaemonRuntimeState, SocketAccess, SocketBackend, StopRequest, publish_committed_events_ordered,
    spawn_accept_loop, write_json_frame_timeout,
};
use crate::recovery::classify_and_finish_recovery;
use crate::subscriptions::SubscriptionHub;

#[cfg(all(test, feature = "mysql"))]
mod mysql_recovery_entry_tests;
#[cfg(all(test, feature = "mysql"))]
mod mysql_startup;
mod recovery_entry;
#[cfg(test)]
mod startup_ownership_tests;

use recovery_entry::{RecoveryEntryStore, prepare_daemon_recovery};

const PROBE_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

pub(crate) fn install_admin_proof(dir: &Path) -> Result<AdminProof, DaemonError> {
    install_admin_proof_with(dir, || Ok(()))
}

struct PendingAdminProof<'a> {
    dir: &'a Path,
    proof: AdminProof,
    armed: bool,
}

impl Drop for PendingAdminProof<'_> {
    fn drop(&mut self) {
        if self.armed {
            remove_owned_admin_proof(self.dir, &self.proof);
        }
    }
}

fn install_admin_proof_with(
    dir: &Path,
    after_publish: impl FnOnce() -> Result<(), DaemonError>,
) -> Result<AdminProof, DaemonError> {
    validate_rendezvous_dir(dir)?;
    let mut bytes = zeroize::Zeroizing::new([0_u8; 32]);
    getrandom::fill(&mut *bytes).map_err(|_| {
        DaemonError::InvalidConfiguration(String::from("Génération du credential impossible"))
    })?;
    let mut pending = PendingAdminProof {
        dir,
        proof: AdminProof::from_bytes(*bytes),
        armed: true,
    };
    write_private_file_atomic(
        &dir.join(ADMIN_PROOF_FILENAME),
        pending.proof.to_hex().as_bytes(),
    )?;
    after_publish()?;
    let verified = read_admin_credential(dir)?.and_then(|value| AdminProof::from_hex(&value));
    if !verified.is_some_and(|candidate| candidate.matches(&pending.proof)) {
        return Err(DaemonError::InvalidConfiguration(String::from(
            "Credential local invalide après création",
        )));
    }
    pending.armed = false;
    Ok(pending.proof.clone())
}

pub(crate) fn remove_owned_admin_proof(dir: &Path, expected: &AdminProof) {
    match read_admin_credential(dir) {
        Ok(None) => {}
        Ok(Some(value)) if AdminProof::from_hex(&value).is_some_and(|p| p.matches(expected)) => {
            if std::fs::remove_file(dir.join(ADMIN_PROOF_FILENAME)).is_err() {
                tracing::warn!("Suppression du credential local impossible à l'arrêt");
            }
        }
        _ => tracing::warn!("Credential local modifié ou inaccessible ; retrait non effectué"),
    }
}

/// Résultat d'une tentative de démarrage du daemon.
#[derive(Debug)]
#[non_exhaustive]
pub enum DaemonStartOutcome {
    /// Nouvelle instance démarrée et prête (ou en cours de reprise si `RecoveryGate` est actif).
    Started(DaemonHandle),
    /// Autorité diagnostique en lecture seule lorsque le store est corrompu.
    Diagnostic(crate::diagnostic::DiagnosticHandle),
    /// Une instance active sur la même racine a répondu au handshake `Hello` (`attach_if_running=true`).
    AlreadyRunning {
        /// Réponse `HelloResponse` de l'instance rejointe.
        hello: HelloResponse,
        /// Chemin du socket Unix actif.
        socket_path: PathBuf,
    },
}

/// Handle de contrôle sur une instance [`UnleashDaemon`] active.
#[derive(Debug)]
pub struct DaemonHandle {
    runtime: WorkerRuntime,
    socket_path: PathBuf,
    data_root: PathBuf,
    rendezvous_dir: PathBuf,
    authority_generation: AuthorityGeneration,
    daemon_epoch: DaemonEpoch,
    daemon_instance_id: DaemonInstanceId,
    stream_id: StreamId,
    mode: Arc<RwLock<DaemonMode>>,
    ready_rx: watch::Receiver<Option<Result<(), String>>>,
    stopped_rx: watch::Receiver<Option<DrainReport>>,
    stop_tx: mpsc::Sender<StopRequest>,
}

#[derive(Debug)]
enum WorkerRuntime {
    Sqlite(std::sync::Weak<DaemonRuntimeState>, Arc<AsyncMutex<()>>),
    #[cfg(all(test, feature = "mysql"))]
    MySql,
}

const MAX_ASSIGNMENT_OBSERVATION_ATTEMPTS: u8 = 4;

fn observation_retry_backoff(attempt: u8) -> Duration {
    Duration::from_millis(20 * u64::from(attempt))
}

async fn wait_or_drain(drain_started: &mut watch::Receiver<bool>, delay: Duration) -> bool {
    if *drain_started.borrow() {
        return true;
    }
    tokio::select! {
        biased;
        changed = drain_started.changed() => {
            let _ = changed;
            true
        }
        () = tokio::time::sleep(delay) => *drain_started.borrow(),
    }
}

enum ObservationNext {
    RetryNow(crate::broker_activity::BrokerActivityGuard),
    RetryAfterBackoff(crate::broker_activity::BrokerActivityGuard),
    Finish { wake: bool },
}

fn finish_or_coalesce(
    attempt: u8,
    activity: crate::broker_activity::BrokerActivityGuard,
    wake_on_exhausted: bool,
) -> ObservationNext {
    if attempt < MAX_ASSIGNMENT_OBSERVATION_ATTEMPTS {
        if let Some(next_activity) = activity.release_or_continue() {
            return ObservationNext::RetryNow(next_activity);
        }
        return ObservationNext::Finish { wake: false };
    }
    let wake = wake_on_exhausted || activity.take_coalesced_retry();
    drop(activity);
    ObservationNext::Finish { wake }
}

fn next_observation_step(
    invocation: InvocationId,
    attempt: u8,
    observation: Result<
        Result<Option<uuid::Uuid>, unleash_store::StoreError>,
        tokio::task::JoinError,
    >,
    activity: crate::broker_activity::BrokerActivityGuard,
) -> ObservationNext {
    match observation {
        Ok(Ok(Some(_))) => ObservationNext::Finish { wake: true },
        Ok(Ok(None)) => finish_or_coalesce(attempt, activity, false),
        Ok(Err(error)) => {
            tracing::warn!(
                %invocation,
                attempt,
                reason = ?error.reason_code(),
                "Observation d'éligibilité impossible après affectation"
            );
            let retryable = crate::scheduler_wakeup::is_retryable_observation_error(&error);
            if retryable && attempt < MAX_ASSIGNMENT_OBSERVATION_ATTEMPTS {
                if activity.take_coalesced_retry() {
                    return ObservationNext::RetryNow(activity);
                }
                return ObservationNext::RetryAfterBackoff(activity);
            }
            finish_or_coalesce(attempt, activity, retryable)
        }
        Err(error) => {
            tracing::warn!(
                %error,
                %invocation,
                attempt,
                "Observation d'éligibilité interrompue"
            );
            ObservationNext::Finish { wake: true }
        }
    }
}

async fn run_assignment_eligibility_observation(
    state: std::sync::Weak<DaemonRuntimeState>,
    invocation: InvocationId,
    mut activity: crate::broker_activity::BrokerActivityGuard,
    mut drain_started: watch::Receiver<bool>,
) {
    let mut attempt = 0_u8;
    let mut wake_after_release = false;
    loop {
        if *drain_started.borrow() {
            drop(activity);
            break;
        }
        let Some(runtime) = state.upgrade() else {
            drop(activity);
            break;
        };
        let store = Arc::clone(&runtime.store);
        // Release the Store and runtime handle before the activity guard wakes shutdown.
        drop(runtime);
        attempt += 1;
        let observation = tokio::task::spawn_blocking(move || {
            let result = store.observe_invocation_admission_eligibility(invocation);
            drop(store);
            result
        })
        .await;
        match next_observation_step(invocation, attempt, observation, activity) {
            ObservationNext::RetryNow(guard) => activity = guard,
            ObservationNext::RetryAfterBackoff(guard) => {
                activity = guard;
                if wait_or_drain(&mut drain_started, observation_retry_backoff(attempt)).await {
                    drop(activity);
                    break;
                }
            }
            ObservationNext::Finish { wake } => {
                wake_after_release = wake;
                break;
            }
        }
    }
    if wake_after_release
        && !*drain_started.borrow()
        && let Some(runtime) = state.upgrade()
    {
        runtime.wake_scheduler();
    }
}

impl DaemonRuntimeState {
    /// Observe l'éligibilité d'une affectation mise en file, puis réveille le tour
    /// automatique dès que son attestation est publiée ([`crate::scheduler_wakeup`]).
    ///
    /// L'inscription de l'observation précède tout appel asynchrone : elle est déjà
    /// en cours quand le daemon publie la mise en file de cette affectation, et le tour
    /// que réveille cette publication laisse l'invocation à son observateur. En cas de
    /// rejeu coalescé ou d'erreur transitoire, un nouvel essai borné ré-observe avant de
    /// rendre la main au tour automatique.
    pub(crate) fn start_invocation_eligibility_observation(
        self: &Arc<Self>,
        invocation: InvocationId,
    ) {
        if self.current_mode() != DaemonMode::Ready {
            return;
        }
        let Some(activity) = self
            .broker_activity
            .admit_assignment_observation(invocation)
        else {
            return;
        };
        let state = Arc::downgrade(self);
        let drain_started = self.subscribe_drain_started();
        drop(tokio::spawn(run_assignment_eligibility_observation(
            state,
            invocation,
            activity,
            drain_started,
        )));
    }
}

impl DaemonHandle {
    /// Hand a prepared service dispatch to the daemon's owned process controller.
    ///
    /// A durable unknown disposition is returned as such. The controller retains the
    /// process-host after a spawn even if observation or publication fails.
    ///
    /// # Errors
    /// The daemon stopped accepting work or could not durably record the disposition.
    ///
    /// # Cancellation safety
    /// Once queued, the owned launch and its durable disposition continue under the drain guard.
    pub async fn launch_prepared_provider_service(
        &self,
        envelope: unleash_protocol::CommandEnvelope,
        caller: unleash_store::CallerAuthority,
        bootstrap: unleash_process_host::HostBootstrapSpec,
        permit: unleash_store::ProviderServiceLaunchPermit,
    ) -> Result<
        crate::provider_service_evaluation::ManagedProviderServiceLaunch,
        crate::provider_service_evaluation::ProviderServiceLaunchError,
    > {
        use crate::provider_service_evaluation::ProviderServiceLaunchError;
        // Le runtime est sélectionné au démarrage (`WorkerRuntime`) : sans autorité SQLite
        // disponible, le lancement est refusé comme un drain.
        let state = self
            .worker_runtime()
            .map_err(|_| ProviderServiceLaunchError::Draining)?;
        let activity = state
            .broker_activity
            .admit()
            .ok_or(ProviderServiceLaunchError::Draining)?;
        tokio::spawn(async move {
            let writer_state = Arc::clone(&state);
            let outcome = tokio::task::spawn_blocking(move || {
                let result = writer_state.provider_service_hosts.launch(
                    &writer_state.store,
                    &envelope,
                    &caller,
                    bootstrap,
                    permit,
                );
                (result, activity)
            })
            .await?;
            let (result, _activity) = outcome;
            let result = result?;
            let cursor = result.commit.event_cursor;
            crate::ipc::publish_committed_events_ordered(
                &state,
                cursor.stream_id,
                cursor.sequence.as_u64(),
                1,
                &[],
            )
            .await;
            Ok(result)
        })
        .await?
    }

    fn worker_runtime(
        &self,
    ) -> Result<Arc<DaemonRuntimeState>, crate::worker_launch::WorkerLaunchError> {
        match &self.runtime {
            WorkerRuntime::Sqlite(runtime, _) => runtime
                .upgrade()
                .ok_or(crate::worker_launch::WorkerLaunchError::Draining),
            #[cfg(all(test, feature = "mysql"))]
            WorkerRuntime::MySql => Err(unleash_store::StoreError::StorageUnavailable(
                "Workers indisponibles sur le Store MySQL expérimental".into(),
            )
            .into()),
        }
    }

    #[cfg(test)]
    pub(crate) fn test_runtime_state(&self) -> Arc<DaemonRuntimeState> {
        self.worker_runtime().expect("daemon test runtime")
    }
    /// Chemin du socket Unix servi par le daemon.
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Racine de données gérée par cette autorité.
    #[must_use]
    pub fn data_root(&self) -> &Path {
        &self.data_root
    }

    /// Répertoire de rendez-vous privé.
    #[must_use]
    pub fn rendezvous_dir(&self) -> &Path {
        &self.rendezvous_dir
    }

    /// Lignée d'autorité active.
    #[must_use]
    pub const fn authority_generation(&self) -> AuthorityGeneration {
        self.authority_generation
    }

    /// Époque d'incarnation du daemon.
    #[must_use]
    pub const fn daemon_epoch(&self) -> DaemonEpoch {
        self.daemon_epoch
    }

    /// Identifiant d'instance unique de ce daemon.
    #[must_use]
    pub const fn daemon_instance_id(&self) -> DaemonInstanceId {
        self.daemon_instance_id
    }

    /// Identifiant du flux d'événements.
    #[must_use]
    pub const fn stream_id(&self) -> StreamId {
        self.stream_id
    }

    /// Mode courant observé en mémoire.
    #[must_use]
    pub fn mode(&self) -> DaemonMode {
        *self.mode.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Attend la fin de la phase `recovering -> ready` (utile avec `RecoveryGate`).
    ///
    /// # Errors
    /// Retourne [`DaemonError`] si le démarrage ou la reprise a échoué.
    pub async fn wait_ready(&self) -> Result<(), DaemonError> {
        let mut rx = self.ready_rx.clone();
        loop {
            if let Some(status) = rx.borrow().clone() {
                return status.map_err(DaemonError::InvalidConfiguration);
            }
            if rx.changed().await.is_err() {
                return Err(DaemonError::InvalidConfiguration(String::from(
                    "Tâche de récupération terminée avant d'annoncer ready",
                )));
            }
        }
    }

    /// Start an admitted invocation under the daemon's lifetime.
    ///
    /// This in-process port takes a committed admission and the packaged worker
    /// selected by the embedding runtime. It returns the durable start cursor
    /// and the native identity. The daemon keeps the child's controller.
    ///
    /// # Errors
    /// Returns an error if shutdown has begun or the exact admission cannot start.
    pub async fn start_invocation_worker(
        &self,
        admission: unleash_store::AdmissionCommit,
        packaged_worker: &Path,
    ) -> Result<
        (
            unleash_protocol::EventCursor,
            unleash_platform::OsProcessIdentity,
        ),
        crate::worker_launch::WorkerLaunchError,
    > {
        let runtime = self.worker_runtime()?;
        runtime
            .invocation_workers
            .start(
                Arc::clone(&runtime.store),
                admission,
                packaged_worker,
                runtime.subscribe_drain_started(),
            )
            .await
    }

    /// Run one trusted scheduling turn and give an admitted invocation to the
    /// daemon-owned worker controller.
    ///
    /// The scheduler still considers the whole pool. If its selected unit
    /// belongs to another executor, the writer leaves it queued. An invocation
    /// that was admitted and could not start remains available for reconciliation.
    ///
    /// # Errors
    /// Returns an error if the daemon is draining or the writer refuses the turn.
    pub async fn schedule_invocation_worker(
        &self,
        pool: unleash_domain::PoolId,
        token: unleash_store::AdmissionSnapshotToken,
        inputs: crate::execution_scheduler::ExecutionSchedulingInputs,
        packaged_worker: &Path,
    ) -> Result<crate::worker_launch::InvocationWorkerStep, crate::worker_launch::WorkerLaunchError>
    {
        let runtime = self.worker_runtime()?;
        runtime
            .invocation_workers
            .schedule(
                Arc::clone(&runtime.store),
                pool,
                token,
                inputs,
                packaged_worker,
                runtime.subscribe_drain_started(),
            )
            .await
    }

    /// Sélectionne le worker d'invocation empaqueté de cette incarnation.
    ///
    /// La bibliothèque n'en choisit aucun : le runtime hôte qui embarque le
    /// daemon le désigne en Rust, sans chemin piloté par l'IPC ou
    /// l'environnement. Tant qu'aucun worker n'est sélectionné, le daemon
    /// n'engage aucune admission automatique. La sélection réveille le tour
    /// automatique : une file en attente est reprise sans nouvelle commande.
    /// Un worker absent ou non exécutable est journalisé à la sélection : le daemon
    /// reste sans exécuteur, ce qui se distingue d'un ordonnanceur oisif.
    ///
    /// Retourne `false` si le daemon est déjà arrêté.
    pub fn select_packaged_worker(&self, executable: PathBuf) -> bool {
        let Ok(runtime) = self.worker_runtime() else {
            return false;
        };
        if !crate::scheduler_wakeup::launchable(&executable) {
            tracing::warn!(
                worker = %executable.display(),
                "Worker d'invocation empaqueté absent ou non exécutable ; aucune admission automatique ne sera engagée"
            );
        }
        runtime
            .invocation_workers
            .wakeup()
            .select_packaged_worker(executable);
        runtime.wake_scheduler();
        true
    }

    /// Termine le checkpoint d'un exécuteur actif et publie l'événement engagé (`B8-WORKER-CHECKPOINT`,
    /// `A01-001`).
    ///
    /// Port interne en processus du contrôleur d'un exécuteur. Le writer n'agit qu'avec
    /// les preuves de neutralisation déjà persistées : il rend la place, termine la
    /// tentative et journalise le checkpoint dans la même transaction. Le daemon publie
    /// ensuite l'événement par son circuit commun : cette publication réveille le tour
    /// automatique, qui attribue la place rendue au candidat suivant.
    ///
    /// # Errors
    ///
    /// Refuse un daemon qui ferme ses travaux, un checkpoint sans preuve et une
    /// réservation qui n'est plus active.
    pub async fn complete_execution_checkpoint(
        &self,
        reservation: unleash_domain::ReservationId,
        reason: unleash_domain::WaitReason,
    ) -> Result<unleash_protocol::EventCursor, unleash_store::StoreError> {
        use unleash_store::StoreError;

        let runtime = self
            .worker_runtime()
            .map_err(|_| StoreError::StorageBusy("daemon arrêté".to_owned()))?;
        let activity = runtime.broker_activity.admit().ok_or_else(|| {
            StoreError::StorageBusy("travaux du daemon fermés pour l'arrêt".to_owned())
        })?;
        let store = Arc::clone(&runtime.store);
        let cursor = tokio::task::spawn_blocking(move || {
            let _activity = activity;
            store.complete_execution_checkpoint(reservation, reason)
        })
        .await
        .map_err(|_| StoreError::StorageBusy("fin de checkpoint interrompue".to_owned()))??;
        publish_committed_events_ordered(
            &runtime,
            cursor.stream_id,
            cursor.sequence.as_u64(),
            1,
            &[],
        )
        .await;
        Ok(cursor)
    }

    /// Déclenche un arrêt contrôlé et attend le rapport final de drainage.
    ///
    /// # Errors
    /// Retourne [`DaemonError`] en cas d'échec de drainage ou de persistance.
    pub async fn shutdown_graceful(&self, reason: &str) -> Result<DrainReport, DaemonError> {
        if let Some(report) = self.stopped_rx.borrow().clone() {
            return Ok(report);
        }
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        let req = StopRequest {
            reason: reason.to_owned(),
            drain_timeout_override: None,
            ack: Some(ack_tx),
        };
        if self.stop_tx.send(req).await.is_err() {
            return self.wait_stopped().await.ok_or_else(|| {
                DaemonError::InvalidConfiguration(String::from(
                    "Coordinateur d'arrêt déjà arrêté sans rapport disponible",
                ))
            });
        }
        match ack_rx.await {
            Ok(res) => res,
            Err(_) => self.wait_stopped().await.ok_or_else(|| {
                DaemonError::InvalidConfiguration(String::from(
                    "Canal de confirmation d'arrêt fermé prématurément",
                ))
            }),
        }
    }

    /// Évalue immédiatement la planification périodique des sauvegardes automatiques (`Q-12`).
    ///
    /// # Errors
    /// Retourne [`DaemonError`] si le daemon est en arrêt ou si l'inspection/écriture échoue.
    ///
    /// # Cancellation
    /// Le garde d'activité broker est déplacé dans `spawn_blocking` tant que le travail `SQLite`
    /// s'exécute : si cet appel est annulé ou expire avant la fin du thread bloquant, l'arrêt
    /// ordonné attend la fin effective du garde avant de libérer le verrou d'autorité.
    pub async fn evaluate_scheduled_backup(
        &self,
    ) -> Result<ScheduledBackupTickOutcome, DaemonError> {
        let (runtime, eval_lock) = match &self.runtime {
            WorkerRuntime::Sqlite(weak, lock) => (
                weak.upgrade().ok_or_else(|| {
                    DaemonError::InvalidConfiguration(String::from(
                        "Daemon arrêté ou en cours d'arrêt : évaluation de sauvegarde refusée",
                    ))
                })?,
                Arc::clone(lock),
            ),
            #[cfg(all(test, feature = "mysql"))]
            WorkerRuntime::MySql => {
                return Err(DaemonError::InvalidConfiguration(String::from(
                    "Ordonnanceur de sauvegarde planifiée non actif sur le mode MySQL",
                )));
            }
        };
        crate::backup_service::evaluate_scheduled_backup_tick(&runtime, &eval_lock)
            .await
            .map_err(DaemonError::from)
    }

    /// Attend que le daemon s'arrête (suite à `StopDaemon` IPC ou signal).
    pub async fn wait_stopped(&self) -> Option<DrainReport> {
        let mut rx = self.stopped_rx.clone();
        loop {
            if let Some(report) = rx.borrow().clone() {
                return Some(report);
            }
            if rx.changed().await.is_err() {
                return rx.borrow().clone();
            }
        }
    }
}

impl Drop for DaemonHandle {
    fn drop(&mut self) {
        let _ = self.stop_tx.try_send(StopRequest {
            reason: String::from("handle_dropped"),
            drain_timeout_override: None,
            ack: None,
        });
    }
}

struct PlatformStoreMountQualifier(Arc<dyn FilesystemQualifier>);

impl StoreMountQualifier for PlatformStoreMountQualifier {
    fn inspect_mount(&self, path: &Path) -> Result<StoreMountInfo, StoreError> {
        let info = self
            .0
            .inspect_mount(path)
            .map_err(|err| StoreError::InvalidArgument {
                reason: None,
                message: err.to_string(),
            })?;
        Ok(StoreMountInfo {
            filesystem_type: info.filesystem_type,
            mount_point: info.mount_point,
            is_local: info.is_local,
            detail: info.detail,
        })
    }
}

#[cfg(all(test, feature = "mysql"))]
fn resolve_paths_and_acquire_lock_blocking(
    explicit_data_root: Option<PathBuf>,
    explicit_rdv_dir: Option<PathBuf>,
    runtime_root: Option<PathBuf>,
) -> Result<
    (
        PlatformPaths,
        PathBuf,
        PathBuf,
        Result<AuthorityLock, PlatformError>,
    ),
    DaemonError,
> {
    resolve_paths_and_acquire_lock_with_qualifier(
        explicit_data_root,
        explicit_rdv_dir,
        runtime_root,
        &OsFilesystemQualifier,
    )
}

fn resolve_paths_and_acquire_lock_with_qualifier(
    explicit_data_root: Option<PathBuf>,
    explicit_rdv_dir: Option<PathBuf>,
    runtime_root: Option<PathBuf>,
    fs_qualifier: &dyn FilesystemQualifier,
) -> Result<
    (
        PlatformPaths,
        PathBuf,
        PathBuf,
        Result<AuthorityLock, PlatformError>,
    ),
    DaemonError,
> {
    let platform_paths = PlatformPaths::resolve()?;
    let data_root = explicit_data_root.unwrap_or_else(|| platform_paths.data_dir.clone());
    assert_not_under_claude(&data_root)?;
    qualify_local_filesystem_with(&data_root, fs_qualifier)?;

    let rdv_dir = match explicit_rdv_dir {
        // Chemin explicite (`--rendezvous-dir`, tests et isolement) : créateur, inchangé.
        Some(p) => p,
        // Chemin canonique par défaut : un seul candidat par OS, dérivé de l'UID effectif sans
        // lire l'état du disque. Sous Linux, la racine runtime doit préexister et être qualifiée,
        // sinon refus avant toute création (`REQ-CORE-001`).
        None => match runtime_root {
            Some(root) => prepare_rendezvous_dir_in_runtime_root(&root, effective_uid())?,
            None => prepare_canonical_rendezvous_dir()?,
        },
    };
    assert_not_under_claude(&rdv_dir)?;

    let lock_res = AuthorityLock::acquire_in(&rdv_dir, &data_root);
    Ok((platform_paths, data_root, rdv_dir, lock_res))
}

pub(crate) fn prepare_socket_listener_blocking(
    lock: &AuthorityLock,
) -> Result<(std::os::unix::net::UnixListener, PathBuf), DaemonError> {
    lock.remove_stale_socket()?;
    let socket_path = lock.socket_path().to_path_buf();
    let std_listener = bind_private_unix_listener(&socket_path)?;
    std_listener.set_nonblocking(true)?;
    Ok((std_listener, socket_path))
}

/// Orchestrateur principal du daemon utilisateur Unleash.
#[derive(Debug)]
pub struct UnleashDaemon;

impl UnleashDaemon {
    /// Démarre l'autorité daemon selon `config`.
    ///
    /// # Errors
    /// Retourne [`DaemonError`] si le moteur est indisponible, si `data_root` est sur un montage
    /// réseau ou sous `.claude/`, si le verrou OS échoue, si la racine runtime du rendez-vous
    /// canonique par défaut est inutilisable (`failed_start`) ou si le store échoue.
    ///
    /// # Cancellation
    ///
    /// La tâche d'ouverture `SQLite` possède le verrou dès son lancement. Si
    /// l'appelant abandonne l'ouverture ou la préparation de la reprise, le garde
    /// attend la fin des emprunts du Store puis ferme son writer sur un thread
    /// bloquant. Il libère le verrou une fois la fermeture confirmée.
    pub async fn start(config: DaemonConfig) -> Result<DaemonStartOutcome, DaemonError> {
        Self::start_with_filesystem_qualifier(config, Arc::new(OsFilesystemQualifier)).await
    }

    /// Variante de [`Self::start`] acceptant un port [`FilesystemQualifier`] injectable.
    ///
    /// # Errors
    /// Identique à [`Self::start`] ; refuse tout montage non local avant la création du verrou ou de `SQLite`.
    #[expect(
        clippy::too_many_lines,
        reason = "Séquence ordonnée de démarrage : qualification montage, verrou OS, store SQLite, recovery, socket IPC"
    )]
    pub async fn start_with_filesystem_qualifier(
        config: DaemonConfig,
        fs_qualifier: Arc<dyn FilesystemQualifier>,
    ) -> Result<DaemonStartOutcome, DaemonError> {
        // Valider ce choix avant de pouvoir rejoindre une autorité locale déjà active.
        if config.storage_backend != StorageBackend::Sqlite {
            return Err(DaemonError::StorageBackendUnavailable {
                backend: config.storage_backend,
            });
        }
        if config
            .invocation_worker_executable
            .as_ref()
            .is_some_and(|path| !path.is_absolute())
        {
            return Err(DaemonError::InvalidConfiguration(
                "Le chemin du worker d'invocation doit être absolu".to_owned(),
            ));
        }

        let cfg_data_root = config.data_root.clone();
        let cfg_rdv_dir = config.rendezvous_dir.clone();
        let cfg_runtime_root = config.runtime_root.clone();
        let qualifier_for_lock = Arc::clone(&fs_qualifier);
        let (platform_paths, data_root, rdv_dir, lock_res) =
            tokio::task::spawn_blocking(move || {
                resolve_paths_and_acquire_lock_with_qualifier(
                    cfg_data_root,
                    cfg_rdv_dir,
                    cfg_runtime_root,
                    qualifier_for_lock.as_ref(),
                )
            })
            .await
            .map_err(|e| {
                DaemonError::InvalidConfiguration(format!("Join error lock acquire: {e}"))
            })??;

        // 1. Verrou OS exclusif d'autorité par UID effectif
        let lock = match lock_res {
            Ok(l) => l,
            Err(PlatformError::AuthorityAlreadyActive {
                active_data_root,
                requested_data_root,
                socket_path,
            }) => {
                return Err(DaemonError::AuthorityAlreadyActive {
                    active_data_root,
                    requested_data_root,
                    socket_path,
                });
            }
            Err(PlatformError::DaemonAlreadyRunning {
                active_data_root,
                socket_path,
            }) => {
                let probe_res = probe_live_daemon_hello(&socket_path).await;
                if let Ok(hello) = probe_res
                    && config.attach_if_running
                {
                    return Ok(DaemonStartOutcome::AlreadyRunning { hello, socket_path });
                }
                return Err(DaemonError::DaemonAlreadyRunning {
                    active_data_root,
                    socket_path,
                });
            }
            Err(other) => return Err(DaemonError::Platform(other)),
        };

        // 2. Bloquer tout basculement de racine tant qu'un exécuteur/host de l'ancienne racine vit
        let controller = Arc::clone(&config.executor_controller);
        let rdv_check = rdv_dir.clone();
        let data_check = data_root.clone();
        let blocking = tokio::task::spawn_blocking(move || {
            controller.active_hosts_for_other_root(&rdv_check, &data_check)
        })
        .await
        .map_err(|e| DaemonError::InvalidConfiguration(format!("Join error hosts check: {e}")))?;
        let blocking = match blocking {
            Ok(b) => b,
            Err(err) => {
                let _ = tokio::task::spawn_blocking(move || drop(lock)).await;
                return Err(err);
            }
        };

        if let Some((active_data_root, active_hosts)) = blocking {
            let _ = tokio::task::spawn_blocking(move || drop(lock)).await;
            return Err(DaemonError::AuthoritySwitchBlocked {
                active_data_root,
                requested_data_root: data_root,
                active_hosts,
            });
        }

        // 3. Ouvrir et qualifier UnleashStore AVANT de lier le socket IPC (`T-F001-006`)
        let mut store_cfg = StoreConfig::new(&data_root);
        store_cfg.consumer_version = config.consumer_version.clone();
        if let Some(ws_uuid) = std::env::var("AIFM_DATA_WORKSPACE_ID")
            .ok()
            .or_else(|| std::env::var("AIGUARD_DATA_WORKSPACE_ID").ok())
            .and_then(|raw| uuid::Uuid::parse_str(raw.trim()).ok())
            .filter(|id| !id.is_nil())
        {
            store_cfg = store_cfg.with_data_workspace_id(ws_uuid);
        }
        apply_store_overrides(&mut store_cfg, &config);

        let diagnostic_config = store_cfg.clone();
        let store_mount_qualifier = PlatformStoreMountQualifier(fs_qualifier);
        let opened = open_local_store(lock, store_cfg, move |cfg| {
            UnleashStore::open_classified_with_mount_qualifier(cfg, &store_mount_qualifier)
                .map(Arc::new)
        })
        .await?;
        let (opened, boot_id) = match opened {
            LocalStoreOpen::Writable(opened, boot_id) => (opened, boot_id),
            LocalStoreOpen::Diagnostic(lock) => {
                let handle = crate::diagnostic::start(
                    lock,
                    rdv_dir,
                    diagnostic_config,
                    Arc::clone(&config.auth_verifier),
                )
                .await?;
                return Ok(DaemonStartOutcome::Diagnostic(handle));
            }
        };

        let LocalStartup {
            store,
            lock,
            recovery: (recovery_row, prev_mode, started_ev),
            admin_proof,
            listener: tokio_listener,
            socket_path,
        } = prepare_local_recovery(opened, boot_id, rdv_dir.clone()).await?;
        let auth_verifier: Arc<dyn crate::auth::AuthVerifierPort> =
            Arc::new(AdministrativeAuthVerifier {
                inner: Arc::clone(&config.auth_verifier),
                expected: admin_proof.clone(),
            });

        let browser_search_paths =
            config
                .browser_search_paths
                .clone()
                .unwrap_or_else(|| LocalInventorySearchPaths {
                    unleash_runtimes_dir: Some(platform_paths.browser_runtimes_dir),
                    ..LocalInventorySearchPaths::default()
                });

        let subscriptions = SubscriptionHub::new(config.subscriber_queue_capacity);
        let (stop_tx, stop_rx) = mpsc::channel::<StopRequest>(4);
        let (ready_tx, ready_rx) = watch::channel(None::<Result<(), String>>);
        let (stopped_tx, stopped_rx) = watch::channel(None::<DrainReport>);
        let (drain_started_tx, _drain_started_rx) = watch::channel(false);
        let shared_mode = Arc::new(RwLock::new(DaemonMode::Recovering));
        let provider_transport =
            crate::provider_probe_generation_service::RemoteProbeEnvironment::from_config(
                &config.provider_fixture_tls_roots,
                Arc::clone(&config.provider_keyring),
            )?;
        crate::guard_runtime::register_daemon_options(
            recovery_row.daemon_instance_id,
            config.allow_loopback_http_guard,
            config.pinned_guard_endpoint.clone(),
            config.terminal_canary_secrets.clone(),
            Arc::clone(&config.provider_keyring),
        );
        crate::guard_runtime::register_pinned_guard_mtls_dir(
            recovery_row.daemon_instance_id,
            config.pinned_guard_mtls_dir.clone(),
        );

        let state = Arc::new(DaemonRuntimeState {
            rendezvous_dir: rdv_dir.clone(),
            terminal_children: Mutex::new(Vec::new()),
            terminal_host_launcher: Arc::clone(&config.terminal_host_launcher),
            broker_activity: crate::broker_activity::BrokerActivity::new(),
            invocation_workers: crate::managed_workers::ManagedWorkers::default(),
            provider_service_hosts:
                crate::provider_service_evaluation::ManagedProviderServiceHosts::new(
                    rdv_dir.clone(),
                ),
            provider_transport,
            store: Arc::clone(&store),
            worktree_inventories: crate::worktree_inventory::RetainedWorktreeInventories::default(),
            authority_generation: recovery_row.authority_generation,
            daemon_epoch: recovery_row.daemon_epoch,
            daemon_instance_id: recovery_row.daemon_instance_id,
            stream_id: recovery_row.stream_id,
            mode: Arc::clone(&shared_mode),
            browser_search_paths,
            access: SocketAccess::new(auth_verifier, config.max_connections),
            post_commit_hook: config.post_commit_hook.clone(),
            subscriptions: Arc::clone(&subscriptions),
            last_published_seq: Arc::new(AsyncMutex::new(Some((
                recovery_row.stream_id,
                started_ev.sequence.as_u64(),
            )))),
            subscriber_write_timeout: config.subscriber_write_timeout,
            in_flight_mutations: Arc::new(Semaphore::new(config.max_in_flight_mutations.max(1))),
            drain_started_tx,
            stop_tx: stop_tx.clone(),
            supported_execution_versions: config.supported_execution_versions.clone(),
            restore_activation_supported: config.restore_activation_supported,
        });
        state
            .invocation_workers
            .bind_supported_execution_versions(config.supported_execution_versions.clone());
        let weak_state = Arc::downgrade(&state);
        state
            .invocation_workers
            .bind_event_sink(crate::worker_launch::WorkerEventSink::new(
                Arc::clone(&subscriptions),
                Arc::clone(&state.last_published_seq),
                move || {
                    if let Some(state) = weak_state.upgrade() {
                        state.wake_scheduler();
                    }
                },
            ));
        // REQ-SEC-003 : nature du coffre fournisseur et validation TLS des sondes distantes ;
        // aucune valeur secrète n'est lue ici.
        tracing::debug!(
            keyring = ?state.provider_transport.keyring.backend_kind(),
            tls_pinned = state.provider_transport.tls_roots.is_pinned(),
            "Adaptateurs des sondes de génération distantes"
        );
        crate::connector_runtime::register_runtime(&state, &config.connector_runtime);

        if let Some(executable) = config.invocation_worker_executable {
            if !crate::scheduler_wakeup::launchable(&executable) {
                tracing::warn!(
                    worker = %executable.display(),
                    "Worker d'invocation empaqueté absent ou non exécutable ; aucune admission automatique ne sera engagée"
                );
            }
            state
                .invocation_workers
                .wakeup()
                .select_packaged_worker(executable);
        }
        let active_conns = Arc::new(Mutex::new(Vec::new()));
        let accept_handle = spawn_accept_loop(
            tokio_listener,
            SocketBackend::Sqlite(Arc::clone(&state)),
            Arc::clone(&active_conns),
        );

        let backup_wake = Arc::new(tokio::sync::Notify::new());
        let backup_eval_lock = Arc::new(AsyncMutex::new(()));
        let (backup_stop_tx, backup_stop_rx) = watch::channel(false);
        let (backup_start_tx, backup_start_rx) = tokio::sync::oneshot::channel();
        let backup_scheduler_handle = crate::backup_service::spawn_periodic_scheduler(
            Arc::downgrade(&state),
            Arc::clone(&backup_wake),
            Arc::clone(&backup_eval_lock),
            backup_stop_rx,
            backup_start_rx,
        );

        let (wal_stop_tx, wal_stop_rx) = watch::channel(false);
        let wal_maintenance_handle =
            spawn_wal_maintenance_scheduler(Arc::downgrade(&state), wal_stop_rx);

        let (connector_watch_stop_tx, connector_watch_stop_rx) = watch::channel(false);
        let connector_watch_handle =
            crate::connector_runtime::ConnectorWatchRunner::spawn_watch_scheduler(
                Arc::downgrade(&state),
                connector_watch_stop_rx,
            );

        let started_event_id = started_ev.event_id;
        let has_recovery_gate = config.recovery_gate.is_some();
        let mut backup_start_tx = Some(backup_start_tx);
        let recovery_handle = config.recovery_gate.map(|gate| {
            let state_for_rec = Arc::clone(&state);
            let ready_tx_gate = ready_tx.clone();
            let start_tx_gate = backup_start_tx.take();
            tokio::spawn(async move {
                let mut drain_rx = state_for_rec.subscribe_drain_started();
                let cancelled_early = tokio::select! {
                    biased;
                    _ = drain_rx.wait_for(|&started| started) => true,
                    () = gate.enter_and_wait() => false,
                };
                let cancelled = cancelled_early || *drain_rx.borrow();
                if cancelled || !matches!(state_for_rec.current_mode(), DaemonMode::Recovering) {
                    drop(state_for_rec);
                    let _ = ready_tx_gate
                        .send(Some(Err(String::from("arrêt demandé pendant recovering"))));
                    return;
                }
                let res = finish_recovery_step(&state_for_rec, prev_mode, started_event_id).await;
                if res.is_ok()
                    && let Some(tx) = start_tx_gate
                {
                    let _ = tx.send(Some(Duration::ZERO));
                }
                drop(state_for_rec);
                let _ = ready_tx_gate.send(Some(res.map_err(|e| e.to_string())));
            })
        });

        // 6. Coordinateur d'arrêt propriétaire du Store, du Verrou OS et des tâches actives
        spawn_drain_coordinator(DrainCoordinatorParams {
            stop_rx,
            stopped_tx,
            state: Arc::clone(&state),
            store,
            lock,
            socket_path: socket_path.clone(),
            rdv_dir: rdv_dir.clone(),
            admin_proof,
            controller: Arc::clone(&config.executor_controller),
            drain_timeout: config.shutdown_drain_timeout,
            accept_handle,
            active_conns,
            recovery_handle,
            backup_stop_tx,
            backup_scheduler_handle: Some(backup_scheduler_handle),
            wal_stop_tx,
            wal_maintenance_handle: Some(wal_maintenance_handle),
            connector_watch_stop_tx,
            connector_watch_handle: Some(connector_watch_handle),
        });

        let handle = DaemonHandle {
            runtime: WorkerRuntime::Sqlite(Arc::downgrade(&state), Arc::clone(&backup_eval_lock)),
            socket_path,
            data_root,
            rendezvous_dir: rdv_dir,
            authority_generation: recovery_row.authority_generation,
            daemon_epoch: recovery_row.daemon_epoch,
            daemon_instance_id: recovery_row.daemon_instance_id,
            stream_id: recovery_row.stream_id,
            mode: shared_mode,
            ready_rx,
            stopped_rx,
            stop_tx,
        };

        if has_recovery_gate {
            Ok(DaemonStartOutcome::Started(handle))
        } else {
            let res = finish_recovery_step(&state, prev_mode, started_event_id).await;
            match res {
                Ok(()) => {
                    let initial_outcome = crate::backup_service::evaluate_scheduled_backup_tick(
                        &state,
                        &backup_eval_lock,
                    )
                    .await;
                    let initial_sleep =
                        crate::backup_service::compute_scheduler_sleep(&state, &initial_outcome);
                    if let Err(err) = initial_outcome {
                        tracing::warn!(%err, "Vérification initiale sauvegarde planifiée en échec");
                    }
                    if let Some(tx) = backup_start_tx {
                        let _ = tx.send(initial_sleep);
                    }
                    let _ = ready_tx.send(Some(Ok(())));
                    Ok(DaemonStartOutcome::Started(handle))
                }
                Err(err) => {
                    let _ = handle.shutdown_graceful("recovery_failed").await;
                    crate::guard_runtime::cleanup_daemon_state(recovery_row.daemon_instance_id);
                    Err(err)
                }
            }
        }
    }
}

enum LocalStoreOpen {
    Writable(OpenedLocalStore, String),
    Diagnostic(AuthorityLock),
}

struct OpenedLocalStore {
    store: Arc<UnleashStore>,
    lock: Arc<Mutex<AuthorityLock>>,
    // Dropped after both references above if the blocking opener's result is abandoned.
    owner: StoreShutdownJob,
}

impl OpenedLocalStore {
    fn new(store: Arc<UnleashStore>, lock: AuthorityLock) -> Self {
        let lock = Arc::new(Mutex::new(lock));
        let owner = StoreShutdownJob {
            store: Some(Arc::clone(&store)),
            lock: Some(Arc::clone(&lock)),
        };
        Self { store, lock, owner }
    }

    fn close(self) -> Result<(), unleash_store::StoreError> {
        drop(self.store);
        drop(self.lock);
        self.owner.run()
    }
}

async fn open_local_store<F>(
    lock: AuthorityLock,
    mut config: StoreConfig,
    open: F,
) -> Result<LocalStoreOpen, DaemonError>
where
    F: FnOnce(StoreConfig) -> Result<Arc<UnleashStore>, StoreOpenFailure> + Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        let boot_id = current_boot_identity()?.as_str().to_owned();
        config.owner_uid = effective_uid();
        config.boot_identity.clone_from(&boot_id);
        match open(config) {
            Ok(store) => {
                let opened = OpenedLocalStore::new(store, lock);
                Ok(LocalStoreOpen::Writable(opened, boot_id))
            }
            Err(StoreOpenFailure {
                stage: unleash_store::StoreOpenStage::ReadOnlyPreflight,
                error: unleash_store::StoreError::StorageCorrupt(_),
            }) => Ok(LocalStoreOpen::Diagnostic(lock)),
            Err(failure) => Err(DaemonError::Store(failure.error)),
        }
    })
    .await
    .map_err(|e| DaemonError::InvalidConfiguration(format!("Join error store open: {e}")))?
}

struct LocalStartup {
    store: Arc<UnleashStore>,
    lock: Arc<Mutex<AuthorityLock>>,
    recovery: (DaemonStateRow, DaemonMode, EventEnvelope),
    admin_proof: AdminProof,
    listener: tokio::net::UnixListener,
    socket_path: PathBuf,
}

async fn prepare_local_recovery(
    mut opened: OpenedLocalStore,
    boot_id: String,
    rdv_dir: PathBuf,
) -> Result<LocalStartup, DaemonError> {
    let result = async {
        let preparing = Arc::clone(&opened.store);
        let recovery = tokio::spawn(async move {
            prepare_daemon_recovery(RecoveryEntryStore::Sqlite(&preparing), &boot_id).await
        })
        .await
        .map_err(|error| recovery_entry::join_error(&error))??;

        let proof_lock = Arc::clone(&opened.lock);
        let admin_proof = tokio::task::spawn_blocking(move || {
            let _held = proof_lock.lock().unwrap_or_else(PoisonError::into_inner);
            install_admin_proof(&rdv_dir)
        })
        .await
        .map_err(|_| {
            DaemonError::InvalidConfiguration("Génération du credential interrompue".into())
        })??;

        let socket_lock = Arc::clone(&opened.lock);
        let (listener, socket_path) = tokio::task::spawn_blocking(move || {
            let held = socket_lock.lock().unwrap_or_else(PoisonError::into_inner);
            prepare_socket_listener_blocking(&held)
        })
        .await
        .map_err(|error| {
            DaemonError::InvalidConfiguration(format!("Join error socket bind: {error}"))
        })??;
        let listener = tokio::net::UnixListener::from_std(listener)?;
        Ok((recovery, admin_proof, listener, socket_path))
    }
    .await;

    match result {
        Ok((recovery, admin_proof, listener, socket_path)) => {
            // La préparation du socket est acquise ; le coordinateur reprend le Store et son verrou.
            drop(opened.owner.store.take());
            Ok(LocalStartup {
                store: opened.store,
                lock: opened.lock,
                recovery,
                admin_proof,
                listener,
                socket_path,
            })
        }
        Err(error) => {
            tokio::task::spawn_blocking(move || opened.close())
                .await
                .map_err(|join| {
                    DaemonError::InvalidConfiguration(format!(
                        "Join error startup store cleanup: {join}"
                    ))
                })??;
            Err(error)
        }
    }
}

async fn finish_recovery_step(
    state: &Arc<DaemonRuntimeState>,
    prev_mode: DaemonMode,
    started_event_id: uuid::Uuid,
) -> Result<(), DaemonError> {
    let store = Arc::clone(&state.store);
    let (row, emitted) = tokio::task::spawn_blocking(move || {
        classify_and_finish_recovery(&store, prev_mode, started_event_id)
    })
    .await
    .map_err(|e| DaemonError::InvalidConfiguration(format!("Join error recovery finish: {e}")))??;

    state.set_mode(row.mode);
    if let Some(last_ev) = emitted.last() {
        publish_committed_events_ordered(
            state,
            last_ev.stream_id,
            last_ev.sequence.as_u64(),
            emitted.len(),
            &emitted,
        )
        .await;
    }

    if row.mode == DaemonMode::Ready {
        let store_rec = Arc::clone(&state.store);
        let checkpoint_cursors = tokio::task::spawn_blocking(move || {
            crate::recovery::neutralize_reconciling_invocations_blocking(
                &store_rec,
                true,
                None,
                "prior-epoch worker neutralized during daemon recovery",
            )
        })
        .await
        .map_err(|e| {
            DaemonError::InvalidConfiguration(format!("Join error worker recovery checkpoint: {e}"))
        })??;
        for cursor in checkpoint_cursors {
            publish_committed_events_ordered(
                state,
                cursor.stream_id,
                cursor.sequence.as_u64(),
                1,
                &[],
            )
            .await;
        }
        crate::terminal_lifecycle::retire_stopped_process(state, None).await;
        crate::connector_runtime::retry_pending_secret_purges(state).await;
    }
    Ok(())
}

struct DrainCoordinatorParams {
    stop_rx: mpsc::Receiver<StopRequest>,
    stopped_tx: watch::Sender<Option<DrainReport>>,
    state: Arc<DaemonRuntimeState>,
    store: Arc<UnleashStore>,
    lock: Arc<Mutex<AuthorityLock>>,
    socket_path: PathBuf,
    rdv_dir: PathBuf,
    admin_proof: AdminProof,
    controller: Arc<dyn ExecutorDrainPort>,
    drain_timeout: Duration,
    accept_handle: tokio::task::JoinHandle<()>,
    active_conns: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
    recovery_handle: Option<tokio::task::JoinHandle<()>>,
    backup_stop_tx: watch::Sender<bool>,
    backup_scheduler_handle: Option<tokio::task::JoinHandle<()>>,
    wal_stop_tx: watch::Sender<bool>,
    wal_maintenance_handle: Option<tokio::task::JoinHandle<()>>,
    connector_watch_stop_tx: watch::Sender<bool>,
    connector_watch_handle: Option<tokio::task::JoinHandle<()>>,
}

#[derive(Debug)]
enum ShutdownCleanupError {
    Pending(&'static str),
    Failed(DaemonError),
}

impl From<DaemonError> for ShutdownCleanupError {
    fn from(error: DaemonError) -> Self {
        Self::Failed(error)
    }
}

struct ShutdownResources {
    state: Option<Arc<DaemonRuntimeState>>,
    store: Option<Arc<UnleashStore>>,
    // The coordinator retains this owner while a blocking release borrows it.
    // An I/O error or panic cannot drop the only authority guard in that job.
    lock: Option<Arc<Mutex<AuthorityLock>>>,
    accept: Option<tokio::task::JoinHandle<()>>,
}

// Until blocking cleanup proves success, a failed or panicking owner must
// not allow a successor to start on the same resources.
fn cleanup_with_authority<T, E>(
    lock: Option<Arc<Mutex<AuthorityLock>>>,
    cleanup: impl FnOnce() -> Result<T, E>,
) -> Result<T, E> {
    let lock = std::mem::ManuallyDrop::new(lock);
    let result = cleanup()?;
    drop(std::mem::ManuallyDrop::into_inner(lock));
    Ok(result)
}

struct StoreShutdownJob {
    store: Option<Arc<UnleashStore>>,
    lock: Option<Arc<Mutex<AuthorityLock>>>,
}

impl StoreShutdownJob {
    fn run(mut self) -> Result<(), unleash_store::StoreError> {
        let Some(mut store) = self.store.take() else {
            return Ok(());
        };
        cleanup_with_authority(self.lock.take(), || {
            loop {
                match Arc::try_unwrap(store) {
                    Ok(owned) => {
                        if let Err(err) = owned.checkpoint_truncate() {
                            tracing::warn!(%err, "Checkpoint WAL TRUNCATE final à l'arrêt incomplet");
                        }
                        return owned.shutdown();
                    }
                    Err(shared) => {
                        store = shared;
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
            }
        })
    }
}

impl Drop for StoreShutdownJob {
    fn drop(&mut self) {
        let Some(store) = self.store.take() else {
            return;
        };
        // A queued blocking job can be dropped before it starts. Move both
        // owners to a native thread independent of the runtime in that case.
        let pending = Arc::new(Mutex::new(Some((store, self.lock.take()))));
        let job = Arc::clone(&pending);
        let spawn = std::thread::Builder::new()
            .name("unleash-shutdown-cleanup".into())
            .spawn(move || {
                let Some((store, lock)) = job.lock().unwrap_or_else(PoisonError::into_inner).take()
                else {
                    return;
                };
                let job = StoreShutdownJob {
                    store: Some(store),
                    lock,
                };
                if let Err(error) = job.run() {
                    tracing::error!(%error, "Fermeture de secours du Store incomplète");
                }
            });
        if let Err(error) = spawn {
            tracing::error!(%error, "Propriétaire de fermeture indisponible ; autorité conservée");
            // Keep both owners alive if the thread could not be created.
            std::mem::forget(pending);
        }
    }
}

impl Drop for ShutdownResources {
    fn drop(&mut self) {
        let mut store = self.store.take();
        if let Some(state) = self.state.take() {
            state.set_mode(DaemonMode::Stopped);
            state.subscriptions.close_all();
            state.stop_accepting();
            if store.is_none() {
                store = Some(Arc::clone(&state.store));
            }
        }
        if let Some(accept) = self.accept.take() {
            accept.abort();
        }
        if store.is_some() {
            drop(StoreShutdownJob {
                store,
                lock: self.lock.take(),
            });
        }
    }
}

impl ShutdownResources {
    async fn release_authority_with<F>(&mut self, release: F) -> Result<(), ShutdownCleanupError>
    where
        F: FnOnce(&mut AuthorityLock) -> Result<(), PlatformError> + Send + 'static,
    {
        if let Some(lock) = self.lock.as_ref().map(Arc::clone) {
            let retained = Arc::clone(&lock);
            tokio::task::spawn_blocking(move || {
                cleanup_with_authority(Some(retained), || {
                    let mut authority = lock.lock().unwrap_or_else(PoisonError::into_inner);
                    release(&mut authority)
                })
            })
            .await
            .map_err(|error| {
                DaemonError::InvalidConfiguration(format!(
                    "Libération d'autorité interrompue : {error}",
                ))
            })?
            .map_err(DaemonError::Platform)?;
            self.lock.take();
        }
        Ok(())
    }

    async fn take_exclusive_store(
        &mut self,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Option<UnleashStore>, ShutdownCleanupError> {
        loop {
            if let Some(state) = self.state.take() {
                match Arc::try_unwrap(state) {
                    Ok(state) => drop(state),
                    Err(state) => self.state = Some(state),
                }
            }
            if self.state.is_none() {
                let Some(store) = self.store.take() else {
                    return Ok(None);
                };
                match Arc::try_unwrap(store) {
                    Ok(store) => return Ok(Some(store)),
                    Err(store) => self.store = Some(store),
                }
            }
            if deadline.is_some_and(|end| tokio::time::Instant::now() >= end) {
                return Err(ShutdownCleanupError::Pending(
                    "Propriétaires du Store encore actifs ; verrou d'autorité conservé",
                ));
            }
            // The timeout only bounds waiting. Exclusive ownership, rather than
            // elapsed time or a cancelled async caller, proves the Store is idle.
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn finish(
        &mut self,
        connections: &Mutex<Vec<tokio::task::JoinHandle<()>>>,
        socket_path: &Path,
        rendezvous_dir: &Path,
        proof: &AdminProof,
        timeout: Option<Duration>,
    ) -> Result<(), ShutdownCleanupError> {
        // One wait budget for this cleanup attempt, not a fresh window per stage.
        // This bounds waiting, never establishes completion of a blocking job.
        let deadline = timeout.map(|duration| tokio::time::Instant::now() + duration);
        if let Some(state) = &self.state {
            let _ = crate::terminal_service::reap_exited_terminal_children(state);
            state.set_mode(DaemonMode::Stopped);
            state.subscriptions.close_all();
            state.stop_accepting();
        }
        if let Some(accept) = self.accept.as_mut() {
            let result = if let Some(deadline) = deadline {
                tokio::time::timeout_at(deadline, &mut *accept)
                    .await
                    .map_err(|_| {
                        ShutdownCleanupError::Pending(
                            "Acceptation IPC encore active ; verrou d'autorité conservé",
                        )
                    })?
            } else {
                accept.await
            };
            self.accept.take();
            result.map_err(|error| {
                ShutdownCleanupError::Failed(DaemonError::InvalidConfiguration(format!(
                    "Arrêt acceptation IPC : {error}"
                )))
            })?;
        }
        drain_connection_tasks(connections, deadline).await?;
        if let Some(store) = self.take_exclusive_store(deadline).await? {
            // The job owns the lock even if its async waiter is canceled.
            let job = StoreShutdownJob {
                store: Some(Arc::new(store)),
                lock: self.lock.clone(),
            };
            tokio::task::spawn_blocking(move || job.run())
                .await
                .map_err(|error| {
                    DaemonError::InvalidConfiguration(format!(
                        "Fermeture du Store interrompue : {error}",
                    ))
                })?
                .map_err(DaemonError::Store)?;
        }
        let socket = socket_path.to_path_buf();
        let directory = rendezvous_dir.to_path_buf();
        let expected = proof.clone();
        let lock = self.lock.clone();
        tokio::task::spawn_blocking(move || {
            cleanup_with_authority(lock, || {
                remove_socket_and_proof(&socket, &directory, &expected)
            })
        })
        .await
        .map_err(|error| {
            DaemonError::InvalidConfiguration(format!("Nettoyage d'autorité interrompu : {error}",))
        })??;
        self.release_authority_with(AuthorityLock::release).await
    }
}

fn remove_socket_and_proof(
    socket: &Path,
    directory: &Path,
    expected: &AdminProof,
) -> Result<(), DaemonError> {
    match std::fs::remove_file(socket) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(DaemonError::Io(error)),
    }
    if let Some(value) = read_admin_credential(directory)? {
        if !AdminProof::from_hex(&value).is_some_and(|actual| actual.matches(expected)) {
            return Err(DaemonError::InvalidConfiguration(String::from(
                "Credential local modifié ; verrou d'autorité conservé",
            )));
        }
        std::fs::remove_file(directory.join(ADMIN_PROOF_FILENAME))?;
    }
    Ok(())
}

struct DaemonGuardCleanupGuard(DaemonInstanceId);

impl Drop for DaemonGuardCleanupGuard {
    fn drop(&mut self) {
        crate::guard_runtime::cleanup_daemon_state(self.0);
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "Drain, retries et libération ordonnée de l'autorité"
)]
fn spawn_drain_coordinator(params: DrainCoordinatorParams) {
    tokio::spawn(async move {
        let daemon_instance_id = params.state.daemon_instance_id;
        let _guard_cleanup = DaemonGuardCleanupGuard(daemon_instance_id);
        let mut stop_rx = params.stop_rx;
        let mut resources = ShutdownResources {
            state: Some(params.state),
            store: Some(params.store),
            lock: Some(params.lock),
            accept: Some(params.accept_handle),
        };
        let mut recovery_opt = params.recovery_handle;
        let mut backup_scheduler_opt = params.backup_scheduler_handle;
        let mut wal_maintenance_opt = params.wal_maintenance_handle;
        let mut connector_watch_opt = params.connector_watch_handle;
        let mut stopped_report = None;
        let mut cleanup_failure: Option<String> = None;

        while let Some(mut req) = stop_rx.recv().await {
            if let Some(message) = &cleanup_failure {
                if let Some(ack) = req.ack.take() {
                    let _ = ack.send(Err(DaemonError::InvalidConfiguration(message.clone())));
                }
                // A failed close/join must never become success on another call.
                // Keep any remaining authority until the process itself ends.
                continue;
            }
            if stopped_report.is_none() {
                let (Some(state), Some(store)) = (
                    resources.state.as_ref().map(Arc::clone),
                    resources.store.as_ref().map(Arc::clone),
                ) else {
                    break;
                };
                state.mark_draining();
                crate::connector_runtime::shutdown_runtime(
                    state.daemon_instance_id,
                    state.authority_generation,
                )
                .await;
                let _ = params.backup_stop_tx.send(true);
                let _ = params.wal_stop_tx.send(true);
                let _ = params.connector_watch_stop_tx.send(true);
                if let Some(wal_handle) = wal_maintenance_opt.take() {
                    let _ = tokio::time::timeout(Duration::from_secs(2), wal_handle).await;
                }
                if let Some(watch_handle) = connector_watch_opt.take() {
                    let _ = tokio::time::timeout(Duration::from_secs(2), watch_handle).await;
                }
                if let Some(recovery_handle) = recovery_opt.take()
                    && let Err(error) = recovery_handle.await
                {
                    let message = format!("Tâche de reprise interrompue à l'arrêt : {error}");
                    cleanup_failure = Some(message.clone());
                    if let Some(ack) = req.ack.take() {
                        let _ = ack.send(Err(DaemonError::InvalidConfiguration(message)));
                    }
                    continue;
                }
                let effective_drain_timeout =
                    req.drain_timeout_override.unwrap_or(params.drain_timeout);
                let drain_started_at = tokio::time::Instant::now();
                if let Some(mut backup_handle) = backup_scheduler_opt.take() {
                    if req.ack.is_some() {
                        match tokio::time::timeout(effective_drain_timeout, &mut backup_handle)
                            .await
                        {
                            Ok(Ok(())) => {}
                            Ok(Err(error)) => {
                                let message = format!(
                                    "Ordonnanceur de sauvegarde interrompu à l'arrêt : {error}"
                                );
                                cleanup_failure = Some(message.clone());
                                if let Some(ack) = req.ack.take() {
                                    let _ =
                                        ack.send(Err(DaemonError::InvalidConfiguration(message)));
                                }
                                continue;
                            }
                            Err(_) => {
                                backup_scheduler_opt = Some(backup_handle);
                                if let Some(ack) = req.ack.take() {
                                    let _ = ack.send(Err(DaemonError::InvalidConfiguration(
                                        String::from(
                                            "Ordonnanceur de sauvegarde encore actif ; verrou d'autorité conservé",
                                        ),
                                    )));
                                    continue;
                                }
                            }
                        }
                    } else if let Err(error) = backup_handle.await {
                        cleanup_failure = Some(format!(
                            "Ordonnanceur de sauvegarde interrompu à l'arrêt : {error}"
                        ));
                        continue;
                    }
                }
                let remaining_after_backup =
                    effective_drain_timeout.saturating_sub(drain_started_at.elapsed());
                if tokio::time::timeout(
                    remaining_after_backup,
                    state.broker_activity.close_and_wait(),
                )
                .await
                .is_err()
                {
                    if let Some(ack) = req.ack.take() {
                        let _ = ack.send(Err(DaemonError::InvalidConfiguration(String::from(
                            "Travaux broker encore actifs ; verrou d'autorité conservé",
                        ))));
                        continue;
                    }
                    // Sans demandeur vivant, poursuivre l'arrêt dès que le travail
                    // se termine tout en conservant le verrou entre-temps.
                    state.broker_activity.close_and_wait().await;
                }
                let remaining = effective_drain_timeout.saturating_sub(drain_started_at.elapsed());
                let workers_closed = if let Ok(closed) =
                    tokio::time::timeout(remaining, state.invocation_workers.close_and_wait()).await
                {
                    closed
                } else {
                    if let Some(ack) = req.ack.take() {
                        let _ = ack.send(Err(DaemonError::InvalidConfiguration(String::from(
                            "Workers d'invocation encore actifs ; verrou d'autorité conservé",
                        ))));
                        continue;
                    }
                    state.invocation_workers.close_and_wait().await
                };
                if !workers_closed {
                    let message = String::from(
                        "Fermeture des workers d'invocation incertaine ; verrou d'autorité conservé",
                    );
                    if let Some(ack) = req.ack.take() {
                        let _ = ack.send(Err(DaemonError::InvalidConfiguration(message.clone())));
                    }
                    cleanup_failure = Some(message);
                    continue;
                }
                let result = execute_drain_and_stop(
                    &state,
                    &store,
                    &params.rdv_dir,
                    &params.controller,
                    effective_drain_timeout,
                    &req.reason,
                )
                .await;
                match result {
                    Ok(report) => stopped_report = Some(report),
                    Err(error) => {
                        if let Some(ack) = req.ack.take() {
                            let _ = ack.send(Err(error));
                        }
                        continue;
                    }
                }
            }
            let timeout = req
                .ack
                .as_ref()
                .map(|_| req.drain_timeout_override.unwrap_or(params.drain_timeout));
            match resources
                .finish(
                    &params.active_conns,
                    &params.socket_path,
                    &params.rdv_dir,
                    &params.admin_proof,
                    timeout,
                )
                .await
            {
                Ok(()) => {
                    crate::guard_runtime::cleanup_daemon_state(daemon_instance_id);
                    let Some(report) = stopped_report.clone() else {
                        break;
                    };
                    let _ = params.stopped_tx.send(Some(report.clone()));
                    if let Some(ack) = req.ack {
                        let _ = ack.send(Ok(report.clone()));
                    }
                    stop_rx.close();
                    while let Some(rem) = stop_rx.recv().await {
                        if let Some(ack) = rem.ack {
                            let _ = ack.send(Ok(report.clone()));
                        }
                    }
                    break;
                }
                Err(ShutdownCleanupError::Pending(message)) => {
                    if let Some(ack) = req.ack {
                        let _ = ack.send(Err(DaemonError::InvalidConfiguration(message.into())));
                    }
                }
                Err(ShutdownCleanupError::Failed(error)) => {
                    crate::guard_runtime::cleanup_daemon_state(daemon_instance_id);
                    cleanup_failure = Some(error.to_string());
                    tracing::error!(error = %error, "Arrêt incomplet ; autorité non acquittée");
                    if let Some(ack) = req.ack {
                        let _ = ack.send(Err(error));
                    }
                }
            }
        }
        if cleanup_failure.is_some() {
            // A close/join failure is not proof that a detached mutator ended.
            // Retain the remaining authority even after its requesters disappear.
            std::future::pending::<()>().await;
        }
        if let Some(recovery_handle) = recovery_opt.take() {
            recovery_handle.abort();
        }
        if let Some(backup_handle) = backup_scheduler_opt.take() {
            backup_handle.abort();
        }
        if let Some(wal_handle) = wal_maintenance_opt.take() {
            wal_handle.abort();
        }
        if let Some(watch_handle) = connector_watch_opt.take() {
            watch_handle.abort();
        }
        if let Some(state) = &resources.state {
            state.mark_draining();
            crate::connector_runtime::shutdown_runtime(
                state.daemon_instance_id,
                state.authority_generation,
            )
            .await;
            state.broker_activity.close_and_wait().await;
            if !state.invocation_workers.close_and_wait().await {
                std::future::pending::<()>().await;
            }
        }
    });
}

async fn drain_connection_tasks(
    active_conns: &Mutex<Vec<tokio::task::JoinHandle<()>>>,
    deadline: Option<tokio::time::Instant>,
) -> Result<(), ShutdownCleanupError> {
    let tasks = {
        let mut guard = active_conns.lock().unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut *guard)
    };
    let mut pending = std::collections::VecDeque::from(tasks);
    while let Some(mut task) = pending.pop_front() {
        let result = if let Some(deadline) = deadline {
            if let Ok(result) = tokio::time::timeout_at(deadline, &mut task).await {
                result
            } else {
                pending.push_front(task);
                active_conns
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .extend(pending);
                return Err(ShutdownCleanupError::Pending(
                    "Connexions IPC encore actives ; verrou d'autorité conservé",
                ));
            }
        } else {
            task.await
        };
        if let Err(error) = result {
            active_conns
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend(pending);
            return Err(ShutdownCleanupError::Failed(
                DaemonError::InvalidConfiguration(format!(
                    "Terminaison d'une connexion IPC interrompue : {error}"
                )),
            ));
        }
    }
    Ok(())
}

async fn execute_drain_and_stop(
    state: &Arc<DaemonRuntimeState>,
    store: &Arc<UnleashStore>,
    rdv_dir: &Path,
    controller: &Arc<dyn ExecutorDrainPort>,
    drain_timeout: Duration,
    reason: &str,
) -> Result<DrainReport, DaemonError> {
    let mut req_payload = serde_json::Map::new();
    req_payload.insert(
        String::from("reason"),
        serde_json::Value::String(reason.to_owned()),
    );
    if let Some(ev) =
        persist_daemon_shutdown_phase(store, DaemonShutdownPhase::Draining, req_payload).await?
    {
        let end_seq = ev.sequence.as_u64();
        let sid = ev.stream_id;
        publish_committed_events_ordered(state, sid, end_seq, 1, &[ev]).await;
    }

    let ctrl_ref = Arc::clone(controller);
    let rdv_owned = rdv_dir.to_path_buf();
    let report =
        tokio::task::spawn_blocking(move || ctrl_ref.drain_on_stop(&rdv_owned, drain_timeout))
            .await
            .map_err(|e| {
                DaemonError::InvalidConfiguration(format!("Join error drain_on_stop: {e}"))
            })?;

    let mut stop_payload = serde_json::Map::new();
    stop_payload.insert(
        String::from("stop_outcome"),
        serde_json::Value::String(report.outcome.to_string()),
    );
    stop_payload.insert(
        String::from("retained_services"),
        serde_json::to_value(&report.retained_services)?,
    );
    stop_payload.insert(
        String::from("unknown_services"),
        serde_json::to_value(&report.unknown_services)?,
    );
    stop_payload.insert(
        String::from("reason"),
        serde_json::Value::String(reason.to_owned()),
    );
    if let Some(ev) =
        persist_daemon_shutdown_phase(store, DaemonShutdownPhase::Stopped, stop_payload).await?
    {
        let end_seq = ev.sequence.as_u64();
        let sid = ev.stream_id;
        publish_committed_events_ordered(state, sid, end_seq, 1, &[ev]).await;
    }

    let store_ref = Arc::clone(store);
    match tokio::task::spawn_blocking(move || store_ref.checkpoint_truncate()).await {
        Ok(Ok(wal)) => {
            tracing::debug!(
                wal_bytes = wal.wal_bytes,
                truncate_checkpoints = wal.truncate_checkpoints,
                "Checkpoint WAL TRUNCATE exécuté à l'arrêt propre"
            );
        }
        Ok(Err(err)) => {
            tracing::warn!(%err, "Checkpoint WAL TRUNCATE différé pendant execute_drain_and_stop");
        }
        Err(err) => {
            tracing::warn!(%err, "Tâche checkpoint WAL TRUNCATE interrompue");
        }
    }

    Ok(report)
}

const WAL_MAINTENANCE_INTERVAL: Duration = Duration::from_millis(1500);

/// Lance une tâche périodique bornée qui réape les lecteurs expirés et exécute
/// `run_wal_maintenance_tick()` lorsque du journal WAL ou des lecteurs sont actifs (`Q15`).
fn spawn_wal_maintenance_scheduler(
    state: std::sync::Weak<DaemonRuntimeState>,
    mut stop_rx: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut wal_due = tokio::time::Instant::now() + WAL_MAINTENANCE_INTERVAL;
        let mut reap_interval = tokio::time::interval(Duration::from_millis(500));
        reap_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        #[cfg(unix)]
        let mut sigchld =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::child()).ok();
        loop {
            if *stop_rx.borrow() {
                return;
            }
            #[cfg(unix)]
            let do_wal = tokio::select! {
                biased;
                _ = stop_rx.changed() => return,
                _ = async {
                    if let Some(sig) = sigchld.as_mut() {
                        sig.recv().await
                    } else {
                        std::future::pending::<Option<()>>().await
                    }
                } => false,
                _ = reap_interval.tick() => false,
                () = tokio::time::sleep_until(wal_due) => true,
            };
            #[cfg(not(unix))]
            let do_wal = tokio::select! {
                biased;
                _ = stop_rx.changed() => return,
                _ = reap_interval.tick() => false,
                () = tokio::time::sleep_until(wal_due) => true,
            };
            let Some(strong) = state.upgrade() else {
                return;
            };
            let _ = crate::terminal_service::reap_exited_terminal_children(&strong);
            if !do_wal {
                continue;
            }
            wal_due = tokio::time::Instant::now() + WAL_MAINTENANCE_INTERVAL;
            let store = Arc::clone(&strong.store);
            let telem = store.wal_telemetry();
            if telem.wal_bytes > 0 || telem.active_readers > 0 {
                let wal_store = Arc::clone(&store);
                match tokio::task::spawn_blocking(move || wal_store.run_wal_maintenance_tick())
                    .await
                {
                    Ok(Ok(_)) => {}
                    Ok(Err(err)) => {
                        tracing::debug!(%err, "Maintenance périodique WAL différée");
                    }
                    Err(_) => return,
                }
            }
            let probe_store = Arc::clone(&store);
            match tokio::task::spawn_blocking(move || probe_store.expire_overdue_provider_probes())
                .await
            {
                Ok(Ok(cursors)) => {
                    for cursor in cursors {
                        publish_committed_events_ordered(
                            &strong,
                            cursor.stream_id,
                            cursor.sequence.as_u64(),
                            1,
                            &[],
                        )
                        .await;
                    }
                }
                Ok(Err(err)) => {
                    tracing::debug!(%err, "Balayage d'expiration des sondes différé");
                }
                Err(_) => return,
            }
            let wf_timer_store = Arc::clone(&store);
            match tokio::task::spawn_blocking(move || wf_timer_store.expire_due_workflow_timers())
                .await
            {
                Ok(Ok(expired)) => {
                    for (_, cursor) in expired {
                        publish_committed_events_ordered(
                            &strong,
                            cursor.stream_id,
                            cursor.sequence.as_u64(),
                            1,
                            &[],
                        )
                        .await;
                    }
                }
                Ok(Err(err)) => {
                    tracing::debug!(%err, "Balayage d'expiration workflow_timers différé");
                }
                Err(_) => return,
            }
        }
    })
}

async fn persist_daemon_shutdown_phase(
    store: &Arc<UnleashStore>,
    phase: DaemonShutdownPhase,
    payload: serde_json::Map<String, serde_json::Value>,
) -> Result<Option<EventEnvelope>, DaemonError> {
    let store_ref = Arc::clone(store);
    let event_type = phase.event_type();
    tokio::task::spawn_blocking(move || store_ref.persist_daemon_shutdown_phase(phase, payload))
        .await
        .map_err(|e| DaemonError::InvalidConfiguration(format!("Join error {event_type}: {e}")))?
        .map_err(DaemonError::from)
}

fn apply_store_overrides(cfg: &mut StoreConfig, daemon_cfg: &DaemonConfig) {
    let ov = &daemon_cfg.store_overrides;
    if let Some(ref bp) = ov.build_policy {
        cfg.build_policy = bp.clone();
    }
    if let Some(cap) = ov.writer_queue_capacity {
        cfg.writer_queue_capacity = cap.max(1);
    }
    if let Some(ref clock) = ov.clock {
        cfg.clock = Arc::clone(clock);
    }
    if let Some(ref mono) = ov.monotonic_clock {
        cfg.monotonic_clock = Arc::clone(mono);
    }
    if let Some(ref id_gen) = ov.id_generator {
        cfg.id_generator = Arc::clone(id_gen);
    }
    if let Some(ref cutpoints) = ov.cutpoints {
        cfg.cutpoints = Arc::clone(cutpoints);
    }
    if let Some(ref fault) = ov.fault_injector {
        cfg.fault_injector = Arc::clone(fault);
    }
    if let Some(ref probe) = ov.disk_space_probe {
        cfg.disk_space_probe = Arc::clone(probe);
    }
    if let Some(ref backups_dir) = ov.backups_dir {
        cfg.backups_dir.clone_from(backups_dir);
    }
    if let Some(max_count) = ov.manual_backup_max_count {
        cfg.manual_backup_max_count = max_count;
    }
    if let Some(max_bytes) = ov.manual_backup_max_total_bytes {
        cfg.manual_backup_max_total_bytes = max_bytes;
    }
    if let Some(auto_prune) = ov.manual_backup_auto_prune {
        cfg.manual_backup_auto_prune = auto_prune;
    }
}

async fn probe_live_daemon_hello(socket_path: &Path) -> Result<HelloResponse, DaemonError> {
    let sock_for_val = socket_path.to_path_buf();
    tokio::task::spawn_blocking(move || validate_socket_file(&sock_for_val))
        .await
        .map_err(|e| {
            DaemonError::InvalidConfiguration(format!("Join error validate socket: {e}"))
        })??;
    let mut stream = tokio::time::timeout(PROBE_CONNECT_TIMEOUT, UnixStream::connect(socket_path))
        .await
        .map_err(|_| {
            DaemonError::Io(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "connect timeout",
            ))
        })??;
    verify_same_uid_peer(&stream)?;

    let req = HelloRequest {
        protocol_version: ProtocolVersion,
        client_kind: ClientKind::Probe,
        client_version: env!("CARGO_PKG_VERSION").to_owned(),
        capabilities: Vec::new(),
        admin_proof: None,
    };
    write_json_frame_timeout(&mut stream, &req, PROBE_CONNECT_TIMEOUT).await?;

    let mut header = [0u8; 4];
    tokio::time::timeout(PROBE_CONNECT_TIMEOUT, stream.read_exact(&mut header))
        .await
        .map_err(|_| {
            DaemonError::Io(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "read header timeout",
            ))
        })??;
    let len = u32::from_be_bytes(header);
    let len_usize = usize::try_from(len).unwrap_or(usize::MAX);
    if len_usize > MAX_FRAME_BYTES {
        return Err(DaemonError::InvalidConfiguration(format!(
            "Réponse Hello trop volumineuse ({len} > {MAX_FRAME_BYTES})"
        )));
    }
    let mut body = vec![0u8; len_usize];
    tokio::time::timeout(PROBE_CONNECT_TIMEOUT, stream.read_exact(&mut body))
        .await
        .map_err(|_| {
            DaemonError::Io(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "read body timeout",
            ))
        })??;
    let text = std::str::from_utf8(&body).map_err(|e| {
        DaemonError::InvalidConfiguration(format!("HelloResponse UTF-8 invalide : {e}"))
    })?;
    let _ = stream.shutdown().await;
    from_json_str_strict::<HelloResponse>(text).map_err(DaemonError::from)
}

#[cfg(test)]
mod proof_cleanup_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use unleash_testkit::local_test_dir;

    #[test]
    fn failed_after_proof_publication_cleans_owned_credential_before_unlock() {
        let data = local_test_dir("m1-proof-cleanup-data").unwrap();
        let rdv = local_test_dir("m1-proof-cleanup-rdv").unwrap();
        std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let lock = AuthorityLock::acquire_in(rdv.path(), data.path()).unwrap();
        let result = install_admin_proof_with(rdv.path(), || {
            Err(DaemonError::InvalidConfiguration("injected".into()))
        });
        assert!(result.is_err());
        assert!(!rdv.path().join(ADMIN_PROOF_FILENAME).exists());
        drop(lock);
        assert!(AuthorityLock::acquire_in(rdv.path(), data.path()).is_ok());
    }

    #[test]
    fn failed_install_preserves_credential_replaced_by_another_value() {
        let data = local_test_dir("m1-proof-replaced-data").unwrap();
        let rdv = local_test_dir("m1-proof-replaced-rdv").unwrap();
        std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let _lock = AuthorityLock::acquire_in(rdv.path(), data.path()).unwrap();
        let path = rdv.path().join(ADMIN_PROOF_FILENAME);
        let replacement = "1".repeat(64);
        let result = install_admin_proof_with(rdv.path(), || {
            write_private_file_atomic(&path, replacement.as_bytes())?;
            Err(DaemonError::InvalidConfiguration("injected".into()))
        });
        assert!(result.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), replacement.as_bytes());
        std::fs::remove_file(path).unwrap();
    }
}

#[cfg(test)]
mod shutdown_ownership_tests {
    use super::*;
    use unleash_testkit::local_test_dir;

    #[tokio::test]
    async fn draining_is_visible_to_a_late_subscriber() {
        let directory = local_test_dir("shutdown-late-subscriber").unwrap();
        let configuration = DaemonConfig {
            data_root: Some(directory.path().join("data")),
            rendezvous_dir: Some(directory.path().join("rdv")),
            shutdown_drain_timeout: Duration::from_secs(5),
            ..DaemonConfig::default()
        };
        let DaemonStartOutcome::Started(handle) =
            UnleashDaemon::start(configuration).await.unwrap()
        else {
            panic!("fixture requires a fresh daemon");
        };
        handle.wait_ready().await.unwrap();
        let state = handle.test_runtime_state();
        let active = state.broker_activity.admit().unwrap();
        assert_eq!(state.drain_started_tx.receiver_count(), 0);
        let stop = tokio::spawn(async move { handle.shutdown_graceful("fixture complete").await });

        let signal = tokio::time::timeout(Duration::from_secs(5), async {
            // The coordinator closes admission after publishing the drain signal.
            while state.broker_activity.admit().is_some() {
                tokio::task::yield_now().await;
            }
            (
                state.current_mode(),
                *state.subscribe_drain_started().borrow(),
            )
        })
        .await;
        drop(state);
        drop(active);
        stop.await.unwrap().unwrap();
        assert_eq!(
            signal.unwrap(),
            (DaemonMode::Draining, true),
            "the drain signal must outlive its subscribers"
        );
    }

    async fn failed_release_keeps_coordinator_authority(panics: bool) {
        let directory = local_test_dir("shutdown-release-failure").unwrap();
        let rendezvous = directory.path().join("rdv");
        let data = directory.path().join("data");
        let mut resources = ShutdownResources {
            state: None,
            store: None,
            lock: Some(Arc::new(Mutex::new(
                AuthorityLock::acquire_in(&rendezvous, &data).unwrap(),
            ))),
            accept: None,
        };
        let result = resources
            .release_authority_with(move |_lock| {
                assert!(!panics, "injected blocking release panic");
                Err(PlatformError::Io(std::io::Error::other(
                    "injected blocking release failure",
                )))
            })
            .await;
        assert!(matches!(result, Err(ShutdownCleanupError::Failed(_))));
        assert!(
            matches!(
                AuthorityLock::acquire_in(&rendezvous, &data),
                Err(PlatformError::DaemonAlreadyRunning { .. }
                    | PlatformError::AuthorityAlreadyActive { .. })
            ),
            "release error abandoned the live coordinator's authority"
        );
        assert!(resources.lock.is_some());
        resources
            .release_authority_with(AuthorityLock::release)
            .await
            .unwrap();
        assert!(resources.lock.is_none());
        assert!(AuthorityLock::acquire_in(&rendezvous, &data).is_ok());
    }

    #[tokio::test]
    async fn release_error_keeps_coordinator_authority() {
        failed_release_keeps_coordinator_authority(false).await;
    }

    #[tokio::test]
    async fn release_join_error_keeps_coordinator_authority() {
        failed_release_keeps_coordinator_authority(true).await;
    }

    #[tokio::test]
    async fn dropping_owner_after_release_error_keeps_authority() {
        let directory = local_test_dir("shutdown-release-error-drop").unwrap();
        let rendezvous = directory.path().join("rdv");
        let data = directory.path().join("data");
        let lock = Arc::new(Mutex::new(
            AuthorityLock::acquire_in(&rendezvous, &data).unwrap(),
        ));
        let retained = Arc::downgrade(&lock);
        let mut resources = ShutdownResources {
            state: None,
            store: None,
            lock: Some(lock),
            accept: None,
        };
        let result = resources
            .release_authority_with(|_| {
                Err(PlatformError::Io(std::io::Error::other(
                    "injected release error",
                )))
            })
            .await;
        drop(resources);
        let protected = matches!(
            AuthorityLock::acquire_in(&rendezvous, &data),
            Err(PlatformError::DaemonAlreadyRunning { .. }
                | PlatformError::AuthorityAlreadyActive { .. })
        );
        // Clean up the fixture after observing the lock with no extra owner.
        if let Some(lock) = retained.upgrade() {
            lock.lock().unwrap().release().unwrap();
        }
        assert!(matches!(result, Err(ShutdownCleanupError::Failed(_))));
        assert!(
            protected,
            "failed release abandoned authority when the owner was dropped"
        );
    }

    // REQ-CORE-001 / REQ-CORE-007: a connection timeout must keep ownership
    // of an admitted blocking writer until its real completion.
    #[tokio::test]
    async fn timed_out_connection_keeps_its_blocking_store_mutator_tracked() {
        let directory = local_test_dir("shutdown-blocking-owner").unwrap();
        let root = directory.path().to_path_buf();
        let store = Arc::new(
            tokio::task::spawn_blocking(move || UnleashStore::open(StoreConfig::new(root)))
                .await
                .unwrap()
                .unwrap(),
        );
        let writer = Arc::clone(&store);
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            tokio::task::spawn_blocking(move || {
                let _ = started_tx.send(());
                release_rx.recv().unwrap();
                writer
                    .register_principal("late-mutator", "system", "fixture:late-mutator")
                    .unwrap();
                drop(writer);
                let _ = done_tx.send(());
            })
            .await
            .unwrap();
        });
        let connections = Mutex::new(vec![task]);
        started_rx.await.unwrap();
        let _ = drain_connection_tasks(&connections, Some(tokio::time::Instant::now())).await;
        let retained = connections
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        let owners = Arc::strong_count(&store);
        release_tx.send(()).unwrap();
        done_rx.await.unwrap();
        let _ = drain_connection_tasks(
            &connections,
            Some(tokio::time::Instant::now() + Duration::from_secs(5)),
        )
        .await;
        tokio::task::spawn_blocking(move || drop(store))
            .await
            .unwrap();
        assert!(owners > 1, "the blocking mutator must still own the Store");
        assert_eq!(retained, 1, "timeout detached an admitted connection");
    }

    #[tokio::test]
    async fn shutdown_keeps_authority_until_a_detached_store_owner_really_finishes() {
        let directory = local_test_dir("shutdown-retained-store").unwrap();
        let data = directory.path().join("data");
        let rendezvous = directory.path().join("rdv");
        let configuration = DaemonConfig {
            data_root: Some(data.clone()),
            rendezvous_dir: Some(rendezvous.clone()),
            shutdown_drain_timeout: Duration::from_millis(10),
            ..DaemonConfig::default()
        };
        let DaemonStartOutcome::Started(handle) =
            UnleashDaemon::start(configuration.clone()).await.unwrap()
        else {
            panic!("a new fixture authority is required");
        };
        let retained_store = Arc::clone(&handle.test_runtime_state().store);
        let error = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match handle.shutdown_graceful("retained Store owner").await {
                    Err(DaemonError::InvalidConfiguration(message))
                        if message.starts_with("Propriétaires du Store encore actifs") =>
                    {
                        break;
                    }
                    Err(DaemonError::InvalidConfiguration(_)) => tokio::task::yield_now().await,
                    result => panic!("shutdown cannot finish with a retained Store: {result:?}"),
                }
            }
        })
        .await;
        assert!(error.is_ok(), "shutdown never reported the retained owner");
        assert!(matches!(
            AuthorityLock::acquire_in(&rendezvous, &data),
            Err(PlatformError::DaemonAlreadyRunning { .. })
        ));
        tokio::task::spawn_blocking(move || drop(retained_store))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if handle.shutdown_graceful("owner finished").await.is_ok() {
                    break;
                }
            }
        })
        .await
        .unwrap();
        let DaemonStartOutcome::Started(restarted) =
            UnleashDaemon::start(configuration).await.unwrap()
        else {
            panic!("authority must be immediately reusable after shutdown Ok");
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if restarted
                    .shutdown_graceful("fixture complete")
                    .await
                    .is_ok()
                {
                    break;
                }
            }
        })
        .await
        .unwrap();
    }

    // REQ-CORE-001 / REQ-CORE-007: cancellation must retain the authority
    // until a transaction on the dedicated writer has actually ended.
    #[tokio::test]
    async fn canceling_shutdown_owner_keeps_authority_while_writer_can_mutate() {
        let directory = local_test_dir("shutdown-aborted-owner").unwrap();
        let data = directory.path().join("data");
        let rendezvous = directory.path().join("rdv");
        let root = data.clone();
        let store = Arc::new(
            tokio::task::spawn_blocking(move || UnleashStore::open(StoreConfig::new(root)))
                .await
                .unwrap()
                .unwrap(),
        );
        let lock = AuthorityLock::acquire_in(&rendezvous, &data).unwrap();
        let writer = Arc::clone(&store);
        let resources = ShutdownResources {
            state: None,
            store: Some(store),
            lock: Some(Arc::new(Mutex::new(lock))),
            accept: None,
        };
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let mutation = tokio::task::spawn_blocking(move || {
            writer.execute_in_writer_tx(unleash_store::WriteCriticality::Normal, move |tx, now| {
                let _ = entered_tx.send(());
                // The dedicated writer owns this deadline even if a broken Drop blocks Tokio.
                release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                tx.execute(
                    "INSERT INTO principals(principal_id,principal_kind,actor_id,created_at_ms)
                     VALUES('late-owner','system','fixture:late-owner',?1)",
                    [now.as_i64()],
                )?;
                Ok(())
            })
        });
        tokio::time::timeout(Duration::from_secs(5), entered_rx)
            .await
            .unwrap()
            .unwrap();
        let (owner_started_tx, owner_started_rx) = tokio::sync::oneshot::channel();
        let owner = tokio::spawn(async move {
            let _ = owner_started_tx.send(());
            std::future::pending::<()>().await;
            drop(resources);
        });
        owner_started_rx.await.unwrap();
        owner.abort();
        let cancellation = owner.await.unwrap_err();

        let protected = matches!(
            AuthorityLock::acquire_in(&rendezvous, &data),
            Err(PlatformError::DaemonAlreadyRunning { .. }
                | PlatformError::AuthorityAlreadyActive { .. })
        );
        release_tx.send(()).unwrap();
        mutation.await.unwrap().unwrap();
        assert!(cancellation.is_cancelled());
        assert!(
            protected,
            "cancellation released authority while a transaction was still open"
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match AuthorityLock::acquire_in(&rendezvous, &data) {
                    Ok(_) => break,
                    Err(
                        PlatformError::DaemonAlreadyRunning { .. }
                        | PlatformError::AuthorityAlreadyActive { .. },
                    ) => {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    other => panic!("unexpected authority result: {other:?}"),
                }
            }
        })
        .await
        .unwrap();
    }

    struct CommitPause {
        entered: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl unleash_store::CutpointObserver for CommitPause {
        fn hit(
            &self,
            point: unleash_store::StoreCutpoint,
        ) -> Result<(), unleash_store::StoreError> {
            if point == unleash_store::StoreCutpoint::C1BeforeCommandCommit
                && let Some(entered) = self.entered.lock().unwrap().take()
            {
                entered.send(()).unwrap();
                // The dedicated writer must time out even if cleanup blocks Tokio.
                self.release
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap();
            }
            Ok(())
        }
    }

    fn pending_project_command(
        project: unleash_domain::ProjectId,
        lineage: unleash_domain::AuthorityGeneration,
    ) -> unleash_store::CommitCommandRequest {
        use unleash_domain::{ActorId, CommandId, RequestId, Revision};
        use unleash_protocol::{CommandEnvelope, ProtocolVersion, ReceiptState};
        use unleash_store::{AggregateKind, CommandMutation, CommitCommandRequest};

        CommitCommandRequest {
            actor_id: ActorId::new("user:fixture").unwrap(),
            envelope: CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(2),
                command_id: CommandId::from_u128(3),
                authority_generation: lineage,
                actor_ref: None,
                project_id: Some(project),
                aggregate_id: project.as_uuid(),
                expected_revision: Revision::INITIAL,
                command_type: "CreateProject".to_owned(),
                payload: serde_json::Map::new(),
            },
            target_aggregate: AggregateKind::Project,
            operation_id: None,
            receipt_state: ReceiptState::Completed,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::CreateProject {
                project_id: project,
                name: "queued write before cancellation".to_owned(),
                weight: 1,
            },
            events: Vec::new(),
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        }
    }

    fn project_is_committed(db_path: PathBuf, project: unleash_domain::ProjectId) -> bool {
        let db = rusqlite::Connection::open_with_flags(
            db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let found: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM projects WHERE project_id = ?1)",
                    [project.to_string()],
                    |row| row.get(0),
                )
                .unwrap();
            if found || std::time::Instant::now() >= deadline {
                return found;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    // REQ-CORE-001 / REQ-CORE-007: once exclusive ownership of the Store has moved to
    // the blocking cleanup job, canceling the async continuation still cannot release authority.
    #[tokio::test]
    async fn canceling_shutdown_after_store_handoff_keeps_authority_until_writer_joins() {
        let directory = local_test_dir("shutdown-aborted-blocking-handoff").unwrap();
        let data = directory.path().join("data");
        let rendezvous = directory.path().join("rdv");
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let mut config = StoreConfig::new(&data);
        let db_path = config.db_path.clone();
        config.cutpoints = Arc::new(CommitPause {
            entered: Mutex::new(Some(entered_tx)),
            release: Mutex::new(release_rx),
        });
        let store = Arc::new(
            tokio::task::spawn_blocking(move || UnleashStore::open(config))
                .await
                .unwrap()
                .unwrap(),
        );
        let lock = AuthorityLock::acquire_in(&rendezvous, &data).unwrap();
        let socket_path = lock.socket_path().to_path_buf();
        let project = unleash_domain::ProjectId::from_u128(1);
        let weak_store = Arc::downgrade(&store);
        let lineage = store.active_authority_generation().unwrap();
        let mut submitted =
            Box::pin(store.commit_command_async(pending_project_command(project, lineage)));
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::select! {
                result = &mut submitted => panic!("command did not pause at C1: {result:?}"),
                entered = entered_rx => entered.unwrap(),
            }
        })
        .await
        .unwrap();
        drop(submitted);
        assert_eq!(weak_store.strong_count(), 1);

        let mut resources = ShutdownResources {
            state: None,
            store: Some(store),
            lock: Some(Arc::new(Mutex::new(lock))),
            accept: None,
        };
        let cleanup_dir = rendezvous.clone();
        let owner = tokio::spawn(async move {
            resources
                .finish(
                    &Mutex::new(Vec::new()),
                    &socket_path,
                    &cleanup_dir,
                    &AdminProof::from_hex(&"0".repeat(64)).unwrap(),
                    None,
                )
                .await
        });
        // Once the Arc is unwrapped, this current-thread runtime cannot resume the
        // test until finish has submitted the blocking shutdown and yielded on its join.
        let handoff = tokio::time::timeout(Duration::from_secs(3), async {
            while weak_store.strong_count() != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await;
        owner.abort();
        let cancellation = owner.await;
        let protected = matches!(
            AuthorityLock::acquire_in(&rendezvous, &data),
            Err(PlatformError::DaemonAlreadyRunning { .. }
                | PlatformError::AuthorityAlreadyActive { .. })
        );
        release_tx.send(()).unwrap();
        let _lock = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match AuthorityLock::acquire_in(&rendezvous, &data) {
                    Ok(lock) => break lock,
                    Err(
                        PlatformError::DaemonAlreadyRunning { .. }
                        | PlatformError::AuthorityAlreadyActive { .. },
                    ) => {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    other => panic!("unexpected authority result: {other:?}"),
                }
            }
        })
        .await
        .unwrap();
        let persisted = tokio::task::spawn_blocking(move || project_is_committed(db_path, project))
            .await
            .unwrap();
        assert!(handoff.is_ok(), "the Store never moved to the blocking job");
        assert!(cancellation.unwrap_err().is_cancelled());
        assert!(
            protected,
            "authority released while the transferred writer was open"
        );
        assert!(
            persisted,
            "the admitted command must finish before re-acquisition"
        );
    }

    #[tokio::test]
    async fn q15_daemon_shutdown_truncates_wal_to_zero() {
        let directory = local_test_dir("q15-daemon-shutdown-truncate").unwrap();
        let data = directory.path().join("data");
        let rdv = directory.path().join("rdv");
        let db_path = data.join("unleash.sqlite3");
        let configuration = DaemonConfig {
            data_root: Some(data),
            rendezvous_dir: Some(rdv),
            shutdown_drain_timeout: Duration::from_secs(5),
            ..DaemonConfig::default()
        };
        let DaemonStartOutcome::Started(handle) =
            UnleashDaemon::start(configuration).await.unwrap()
        else {
            panic!("fixture requires a fresh daemon");
        };
        handle.wait_ready().await.unwrap();
        let state = handle.test_runtime_state();
        let wal_before_stop = state.store.wal_telemetry().wal_bytes;
        assert!(
            wal_before_stop > 0,
            "daemon boot/ready writes must leave non-zero WAL before clean shutdown"
        );
        drop(state);
        handle.shutdown_graceful("q15 clean stop").await.unwrap();

        let mut wal_os = db_path.as_os_str().to_os_string();
        wal_os.push("-wal");
        let wal_path = PathBuf::from(wal_os);
        let wal_after_stop = std::fs::metadata(&wal_path).map_or(0, |m| m.len());
        assert_eq!(
            wal_after_stop, 0,
            "Q15: clean daemon shutdown must checkpoint_truncate WAL to 0 bytes"
        );
    }
}

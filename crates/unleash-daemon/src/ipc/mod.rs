// SPDX-License-Identifier: Apache-2.0
//! Boucle serveur Unix IPC (`unleash.ipc.v2`), handshake `Hello`, barrière de récupération,
//! dispatch commandes/requêtes/abonnements et rétro-pression bornée.

mod connectors;
mod core_admin;
mod missions_conv;
mod security_recovery;
mod skills_reports;
mod workflows_auto;
pub(crate) use workflows_auto::wake_mechanical_replays;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
#[cfg(all(test, feature = "mysql"))]
use tokio::sync::MutexGuard;
use tokio::sync::{Mutex as AsyncMutex, Notify, Semaphore, mpsc, oneshot, watch};
use tracing::Instrument as _;
use unleash_browser::LocalInventorySearchPaths;
use unleash_domain::{
    ActorId, AuthorityGeneration, CommandId, DaemonEpoch, DaemonInstanceId, DaemonMode, ProjectId,
    RequestId, Sequence, Sha256Digest, StreamId,
};
use unleash_platform::logging::{TraceContext, current_trace_context, scope_trace_context};
use unleash_platform::verify_same_uid_peer;
use unleash_protocol::{
    ClientKind, ClientUploadSegment, CommandEnvelope, CommandReceipt, ErrorCode, EventCursor,
    EventEnvelope, HelloRequest, HelloResponse, IpcError, IpcTraceContextFrame,
    MAX_CLIENT_UPLOAD_BYTES, MAX_FRAME_BYTES, PROTOCOL_VERSION_V1, ProtocolError, ProtocolVersion,
    QueryEnvelope, QueryResponse, ReasonCode, ReceiptState, RetryClass, SubscribeEventsRequest,
    TRACE_CONTEXT_CAPABILITY, TRACE_CONTEXT_WORKSPACE_CAPABILITY, from_json_str_strict,
    parse_json_value_strict,
};
#[cfg(all(test, feature = "mysql"))]
use unleash_store::mysql::MySqlProjectStore;
use unleash_store::{
    AggregateKind, AlertSeverity, CommandMutation, CommitCommandRequest, CommitOutcome,
    EventAppendSpec, NewAlertSpec, ReadEventsOutcome, SnapshotProjection, StoreError, UnleashStore,
};

use crate::auth::{
    AuthVerifierPort, AuthenticatedSession, Capability, authorize_command, authorize_query,
    authorize_subscription,
};
use crate::config::{PostCommitAction, PostCommitHook};
use crate::error::{DaemonError, platform_error_to_ipc_error, store_error_to_ipc_error};
use crate::executors::DrainReport;
use crate::subscriptions::{SubscriptionHub, run_subscription_stream};

const SUGGESTED_SEGMENT_BYTES: u32 = 1_048_576;
const IDEMPOTENCY_RETENTION_SECONDS: u64 = 7 * 86_400;
const HANDSHAKE_IO_TIMEOUT: Duration = Duration::from_secs(5);
const RESPONSE_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_ACTIVE_UPLOADS_PER_CONNECTION: usize = 1;
const MAX_CLIENT_UPLOAD_BYTES_USIZE: usize = 10 * 1024 * 1024;
const MAX_GLOBAL_UPLOAD_BUFFER_BYTES: usize = 32 * 1024 * 1024;
const CLIENT_UPLOAD_TTL: Duration = Duration::from_secs(60);

tokio::task_local! {
    static PENDING_COMMAND_UPLOAD: Mutex<Option<ConnectionUploadSlot>>;
}

/// Plafond mémoire RAM global partagé pour les octets bruts assemblés des téléversements
/// `client_upload` (`assembled_upload_bytes_reserved`).
///
/// La réservation est acquise dès la réception des segments sur la connexion IPC, reste attachée
/// en RAII à [`AssembledUpload`] pendant l'assemblage, le décodage/parsing CSV et la persistance
/// SQLite/CAS dans `ImportAutomationData`, puis n'est libérée qu'à la consommation/destruction des
/// octets (succès comme échec). Ce compteur borne uniquement la charge utile brute assemblée, et
/// non les allocations transitoires produites par le parseur CSV.
#[derive(Clone, Debug)]
struct UploadMemoryBudget {
    assembled_upload_bytes_reserved: Arc<AtomicUsize>,
    max_bytes: usize,
}

impl UploadMemoryBudget {
    fn new(max_bytes: usize) -> Self {
        Self {
            assembled_upload_bytes_reserved: Arc::new(AtomicUsize::new(0)),
            max_bytes,
        }
    }

    fn try_reserve(&self, additional: usize) -> Option<UploadMemoryReservation> {
        if additional == 0 {
            return Some(UploadMemoryReservation {
                budget: self.clone(),
                reserved_bytes: 0,
            });
        }
        self.assembled_upload_bytes_reserved
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                let next = current.checked_add(additional)?;
                (next <= self.max_bytes).then_some(next)
            })
            .ok()?;
        Some(UploadMemoryReservation {
            budget: self.clone(),
            reserved_bytes: additional,
        })
    }

    fn try_grow(&self, reservation: &mut UploadMemoryReservation, additional: usize) -> bool {
        if additional == 0 {
            return true;
        }
        let ok = self
            .assembled_upload_bytes_reserved
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                let next = current.checked_add(additional)?;
                (next <= self.max_bytes).then_some(next)
            })
            .is_ok();
        if ok {
            reservation.reserved_bytes = reservation.reserved_bytes.saturating_add(additional);
        }
        ok
    }

    /// Nombre d'octets de charge utile `client_upload` assemblés actuellement réservés en RAM.
    #[cfg(test)]
    pub(crate) fn assembled_upload_bytes_reserved(&self) -> usize {
        self.assembled_upload_bytes_reserved.load(Ordering::Acquire)
    }
}

/// Jeton RAII garantissant la comptabilisation d'un upload brut assemblé jusqu'à sa destruction.
#[must_use = "maintenir la réservation jusqu'à la fin de consommation du payload"]
#[derive(Debug)]
pub(super) struct UploadMemoryReservation {
    budget: UploadMemoryBudget,
    reserved_bytes: usize,
}

impl Drop for UploadMemoryReservation {
    fn drop(&mut self) {
        if self.reserved_bytes > 0 {
            // Chaque octet réservé a été préalablement ajouté atomiquement par try_reserve/try_grow.
            self.budget
                .assembled_upload_bytes_reserved
                .fetch_sub(self.reserved_bytes, Ordering::AcqRel);
        }
    }
}

/// Charge utile brute assemblée d'un téléversement `client_upload` couplée à sa garde mémoire RAII.
#[derive(Debug)]
pub(super) struct AssembledUpload {
    bytes: Vec<u8>,
    sha256: Sha256Digest,
    reservation: UploadMemoryReservation,
}

impl AssembledUpload {
    #[cfg(test)]
    pub(super) fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    #[cfg(test)]
    pub(super) const fn sha256(&self) -> Sha256Digest {
        self.sha256
    }

    pub(super) fn into_parts(self) -> (Vec<u8>, Sha256Digest, UploadMemoryReservation) {
        (self.bytes, self.sha256, self.reservation)
    }
}

/// Charge utile `client_upload` éphémère assemblée sur la connexion courante pour `(actor_id, command_id)`.
#[derive(Debug)]
pub(super) enum ConnectionUploadSlot {
    Complete {
        actor_id: ActorId,
        command_id: CommandId,
        upload: AssembledUpload,
    },
    Incomplete {
        actor_id: ActorId,
        command_id: CommandId,
    },
}

/// Retire l'upload éphémère de connexion lié à `(actor_id, command_id)` pour la commande en cours.
pub(super) fn take_pending_connection_upload(
    actor_id: &ActorId,
    command_id: CommandId,
) -> Option<ConnectionUploadSlot> {
    PENDING_COMMAND_UPLOAD
        .try_with(|cell| {
            let mut guard = cell.lock().unwrap_or_else(PoisonError::into_inner);
            let matches = match guard.as_ref() {
                Some(
                    ConnectionUploadSlot::Complete {
                        actor_id: slot_actor,
                        command_id: slot_cmd,
                        ..
                    }
                    | ConnectionUploadSlot::Incomplete {
                        actor_id: slot_actor,
                        command_id: slot_cmd,
                    },
                ) => slot_actor == actor_id && *slot_cmd == command_id,
                None => false,
            };
            if matches { guard.take() } else { None }
        })
        .ok()
        .flatten()
}

struct ActiveClientUpload {
    total_segments: u32,
    next_segment_index: u32,
    bytes: Vec<u8>,
    final_sha256: Option<Sha256Digest>,
    created_at: Instant,
    reservation: UploadMemoryReservation,
}

struct ConnectionUploads {
    actor_id: ActorId,
    budget: UploadMemoryBudget,
    ttl: Duration,
    entries: HashMap<(ActorId, CommandId), ActiveClientUpload>,
}

impl ConnectionUploads {
    fn new(actor_id: ActorId, budget: UploadMemoryBudget, ttl: Duration) -> Self {
        Self {
            actor_id,
            budget,
            ttl,
            entries: HashMap::new(),
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
    }

    fn purge_expired(&mut self, now: Instant) {
        let ttl = self.ttl;
        self.entries
            .retain(|_, entry| now.saturating_duration_since(entry.created_at) < ttl);
    }

    fn next_expiry_delay(&self, now: Instant) -> Option<Duration> {
        let ttl = self.ttl;
        self.entries
            .values()
            .map(|entry| ttl.saturating_sub(now.saturating_duration_since(entry.created_at)))
            .min()
    }

    fn push_segment(
        &mut self,
        session: &AuthenticatedSession,
        seg: &ClientUploadSegment,
        now: Instant,
    ) -> Result<(), IpcError> {
        self.purge_expired(now);
        if session.actor_id != self.actor_id {
            return Err(IpcError::new(
                ErrorCode::AuthenticationFailed,
                None,
                "Identité de session divergente sur la connexion d'upload",
                RetryClass::Never,
            )
            .with_command_id(seg.command_id));
        }
        let key = (session.actor_id.clone(), seg.command_id);
        if !self.entries.contains_key(&key)
            && self.entries.len() >= MAX_ACTIVE_UPLOADS_PER_CONNECTION
        {
            return Err(IpcError::from_reason(
                ReasonCode::Backpressure,
                "Un seul téléversement client_upload actif autorisé par connexion",
            )
            .with_command_id(seg.command_id));
        }
        let decoded = match seg.decode_and_validate() {
            Ok(bytes) => bytes,
            Err(err) => {
                self.entries.remove(&key);
                return Err(IpcError::from_reason(
                    ReasonCode::ClientUploadMismatch,
                    format!("Segment client_upload invalide : {err}"),
                )
                .with_command_id(seg.command_id));
            }
        };

        if let Some(entry) = self.entries.get_mut(&key) {
            if let Err(err) = validate_continuation_segment(entry, seg, &decoded) {
                self.entries.remove(&key);
                return Err(err);
            }
            if !self.budget.try_grow(&mut entry.reservation, decoded.len()) {
                self.entries.remove(&key);
                return Err(IpcError::from_reason(
                    ReasonCode::Backpressure,
                    "Plafond mémoire global des téléversements client_upload atteint",
                )
                .with_command_id(seg.command_id));
            }
            entry.bytes.extend_from_slice(&decoded);
            entry.next_segment_index = entry.next_segment_index.saturating_add(1);
            if entry.next_segment_index == entry.total_segments {
                entry.final_sha256 = Some(Sha256Digest::from_bytes(&entry.bytes));
            }
            return Ok(());
        }

        if seg.segment_index != 0 || seg.byte_offset != 0 {
            return Err(IpcError::from_reason(
                ReasonCode::ClientUploadMismatch,
                "Le premier segment client_upload doit avoir segment_index=0 et byte_offset=0",
            )
            .with_command_id(seg.command_id));
        }
        if seg.total_segments > 1 && decoded.is_empty() {
            return Err(IpcError::from_reason(
                ReasonCode::ClientUploadMismatch,
                "Segment initial vide interdit pour un téléversement multi-segments",
            )
            .with_command_id(seg.command_id));
        }
        let len_u64 = u64::try_from(decoded.len()).unwrap_or(u64::MAX);
        if decoded.len() > MAX_CLIENT_UPLOAD_BYTES_USIZE || len_u64 > MAX_CLIENT_UPLOAD_BYTES {
            return Err(IpcError::from_reason(
                ReasonCode::ClientUploadMismatch,
                "Segment client_upload dépasse la limite de 10 MiB",
            )
            .with_command_id(seg.command_id));
        }
        let Some(reservation) = self.budget.try_reserve(decoded.len()) else {
            return Err(IpcError::from_reason(
                ReasonCode::Backpressure,
                "Plafond mémoire global des téléversements client_upload atteint",
            )
            .with_command_id(seg.command_id));
        };

        let is_final = seg.total_segments == 1;
        let final_sha256 = is_final.then(|| Sha256Digest::from_bytes(&decoded));
        self.entries.insert(
            key,
            ActiveClientUpload {
                total_segments: seg.total_segments,
                next_segment_index: 1,
                bytes: decoded,
                final_sha256,
                created_at: now,
                reservation,
            },
        );
        Ok(())
    }

    fn take_for_command(
        &mut self,
        actor_id: &ActorId,
        command_id: CommandId,
        now: Instant,
    ) -> Option<ConnectionUploadSlot> {
        self.purge_expired(now);
        if actor_id != &self.actor_id {
            return None;
        }
        let entry = self.entries.remove(&(actor_id.clone(), command_id))?;
        Some(match entry.final_sha256 {
            Some(sha256) => ConnectionUploadSlot::Complete {
                actor_id: actor_id.clone(),
                command_id,
                upload: AssembledUpload {
                    bytes: entry.bytes,
                    sha256,
                    reservation: entry.reservation,
                },
            },
            None => ConnectionUploadSlot::Incomplete {
                actor_id: actor_id.clone(),
                command_id,
            },
        })
    }
}

fn validate_continuation_segment(
    entry: &ActiveClientUpload,
    seg: &ClientUploadSegment,
    decoded: &[u8],
) -> Result<(), IpcError> {
    if entry.final_sha256.is_some() {
        return Err(IpcError::from_reason(
            ReasonCode::ClientUploadMismatch,
            "Segment supplémentaire reçu après complétion du téléversement",
        )
        .with_command_id(seg.command_id));
    }
    if seg.total_segments != entry.total_segments {
        return Err(IpcError::from_reason(
            ReasonCode::ClientUploadMismatch,
            "total_segments diverge du premier segment reçu",
        )
        .with_command_id(seg.command_id));
    }
    if seg.segment_index != entry.next_segment_index {
        return Err(IpcError::from_reason(
            ReasonCode::ClientUploadMismatch,
            "Ordre ou continuité de segment_index invalide",
        )
        .with_command_id(seg.command_id));
    }
    let expected_offset = u64::try_from(entry.bytes.len()).unwrap_or(u64::MAX);
    if seg.byte_offset != expected_offset {
        return Err(IpcError::from_reason(
            ReasonCode::ClientUploadMismatch,
            "Continuité byte_offset invalide pour ce segment",
        )
        .with_command_id(seg.command_id));
    }
    if decoded.is_empty() {
        return Err(IpcError::from_reason(
            ReasonCode::ClientUploadMismatch,
            "Segment vide interdit dans un téléversement multi-segments",
        )
        .with_command_id(seg.command_id));
    }
    let Some(new_total) = entry.bytes.len().checked_add(decoded.len()) else {
        return Err(IpcError::from_reason(
            ReasonCode::ClientUploadMismatch,
            "Dépassement arithmétique de taille d'upload client",
        )
        .with_command_id(seg.command_id));
    };
    let new_total_u64 = u64::try_from(new_total).unwrap_or(u64::MAX);
    if new_total > MAX_CLIENT_UPLOAD_BYTES_USIZE || new_total_u64 > MAX_CLIENT_UPLOAD_BYTES {
        return Err(IpcError::from_reason(
            ReasonCode::ClientUploadMismatch,
            "Téléversement client_upload dépasse la borne de 10 MiB",
        )
        .with_command_id(seg.command_id));
    }
    Ok(())
}

/// Requête asynchrone adressée au coordinateur de drainage et d'arrêt.
#[derive(Debug)]
pub(crate) struct StopRequest {
    pub(crate) reason: String,
    pub(crate) drain_timeout_override: Option<Duration>,
    pub(crate) ack: Option<oneshot::Sender<Result<DrainReport, DaemonError>>>,
}

pub(crate) struct SocketAccess {
    verifier: Arc<dyn AuthVerifierPort>,
    permits: Arc<Semaphore>,
    accepting: AtomicBool,
    restore_barrier: AtomicBool,
    non_restore_active: AtomicUsize,
    non_restore_drained: Notify,
    shutdown: Notify,
    upload_budget: UploadMemoryBudget,
}

pub(crate) struct NonRestoreMutationGuard<'a> {
    access: &'a SocketAccess,
}

impl Drop for NonRestoreMutationGuard<'_> {
    fn drop(&mut self) {
        if self
            .access
            .non_restore_active
            .fetch_sub(1, Ordering::SeqCst)
            == 1
        {
            self.access.non_restore_drained.notify_waiters();
        }
    }
}

impl SocketAccess {
    pub(crate) fn new(verifier: Arc<dyn AuthVerifierPort>, max_connections: usize) -> Self {
        Self {
            verifier,
            permits: Arc::new(Semaphore::new(max_connections.max(1))),
            accepting: AtomicBool::new(true),
            restore_barrier: AtomicBool::new(false),
            non_restore_active: AtomicUsize::new(0),
            non_restore_drained: Notify::new(),
            shutdown: Notify::new(),
            upload_budget: UploadMemoryBudget::new(MAX_GLOBAL_UPLOAD_BUFFER_BYTES),
        }
    }

    pub(crate) fn is_restore_barrier_active(&self) -> bool {
        self.restore_barrier.load(Ordering::SeqCst)
    }

    pub(crate) fn set_restore_barrier(&self, active: bool) {
        self.restore_barrier.store(active, Ordering::SeqCst);
    }

    pub(crate) fn begin_non_restore_mutation(&self) -> Option<NonRestoreMutationGuard<'_>> {
        self.non_restore_active.fetch_add(1, Ordering::SeqCst);
        let guard = NonRestoreMutationGuard { access: self };
        if self.restore_barrier.load(Ordering::SeqCst) {
            drop(guard);
            return None;
        }
        Some(guard)
    }

    pub(crate) async fn wait_non_restore_mutations_drained(&self) {
        loop {
            let notified = self.non_restore_drained.notified();
            if self.non_restore_active.load(Ordering::SeqCst) == 0 {
                return;
            }
            notified.await;
        }
    }

    pub(crate) fn is_accepting(&self) -> bool {
        self.accepting.load(Ordering::Acquire)
    }

    pub(crate) fn stop_accepting(&self) {
        self.accepting.store(false, Ordering::Release);
        self.shutdown.notify_waiters();
    }
}

#[cfg(all(test, feature = "mysql"))]
pub(crate) struct MySqlSocketState {
    pub(crate) access: SocketAccess,
    pub(crate) ready: unleash_store::DaemonStateRow,
    pub(crate) mode: Arc<RwLock<DaemonMode>>,
    pub(crate) store: AsyncMutex<MySqlProjectStore>,
    pub(crate) post_commit_hook: Option<Arc<dyn PostCommitHook>>,
    pub(crate) in_flight_mutations: Semaphore,
    pub(crate) subscriptions: Arc<SubscriptionHub>,
    pub(crate) subscriber_write_timeout: Duration,
}

#[cfg(all(test, feature = "mysql"))]
impl MySqlSocketState {
    /// A closed socket ends the queue wait. The deadline bounds contention before admission.
    ///
    /// # Errors
    /// Returns `BACKPRESSURE` when waiting for the writer exceeds the Store timeout.
    ///
    /// # Cancellation
    /// Dropping this future leaves the queue. The returned guard belongs to the admitted task.
    pub(crate) async fn wait_for_store(
        &self,
    ) -> Result<Option<MutexGuard<'_, MySqlProjectStore>>, IpcError> {
        let result = tokio::select! {
            biased;
            () = wait_for_shutdown(&self.access.accepting, &self.access.shutdown) => return Ok(None),
            () = tokio::time::sleep(unleash_store::DEFAULT_READ_TIMEOUT) => Err(IpcError::from_reason(
                ReasonCode::Backpressure,
                "Délai d'attente d'accès au Store MySQL dépassé",
            )),
            guard = self.store.lock() => Ok(guard),
        };
        // Closure can race with a ready mutex. The last check is the admission point.
        if self.access.is_accepting() {
            result.map(Some)
        } else {
            Ok(None)
        }
    }

    pub(crate) async fn store_for_request(
        &self,
    ) -> Result<MutexGuard<'_, MySqlProjectStore>, IpcError> {
        self.wait_for_store().await?.ok_or_else(|| {
            IpcError::new(
                ErrorCode::ResourceBusy,
                None,
                "Arrêt du daemon en cours",
                RetryClass::Never,
            )
        })
    }
}

#[derive(Clone)]
pub(crate) enum SocketBackend {
    Sqlite(Arc<DaemonRuntimeState>),
    #[cfg(all(test, feature = "mysql"))]
    MySql(Arc<MySqlSocketState>),
}

impl SocketBackend {
    fn access(&self) -> &SocketAccess {
        match self {
            Self::Sqlite(state) => &state.access,
            #[cfg(all(test, feature = "mysql"))]
            Self::MySql(state) => &state.access,
        }
    }

    fn identity(&self) -> (AuthorityGeneration, DaemonEpoch, DaemonInstanceId, StreamId) {
        match self {
            Self::Sqlite(state) => (
                state.authority_generation,
                state.daemon_epoch,
                state.daemon_instance_id,
                state.stream_id,
            ),
            #[cfg(all(test, feature = "mysql"))]
            Self::MySql(state) => (
                state.ready.authority_generation,
                state.ready.daemon_epoch,
                state.ready.daemon_instance_id,
                state.ready.stream_id,
            ),
        }
    }
}

/// État d'exécution partagé entre la boucle d'acceptation IPC et les connexions clientes.
pub(crate) struct DaemonRuntimeState {
    pub(crate) rendezvous_dir: std::path::PathBuf,
    pub(crate) terminal_children: Mutex<Vec<std::process::Child>>,
    pub(crate) terminal_host_launcher: Arc<dyn crate::terminal_host_launcher::TerminalHostLauncher>,
    pub(crate) broker_activity: Arc<crate::broker_activity::BrokerActivity>,
    pub(crate) invocation_workers: crate::managed_workers::ManagedWorkers,
    pub(crate) provider_service_hosts:
        crate::provider_service_evaluation::ManagedProviderServiceHosts,
    /// Validation TLS et coffre des secrets des sondes de génération distantes.
    pub(crate) provider_transport: crate::provider_probe_generation_service::RemoteProbeEnvironment,
    pub(crate) store: Arc<UnleashStore>,
    pub(crate) worktree_inventories: crate::worktree_inventory::RetainedWorktreeInventories,
    pub(crate) authority_generation: AuthorityGeneration,
    pub(crate) daemon_epoch: DaemonEpoch,
    pub(crate) daemon_instance_id: DaemonInstanceId,
    pub(crate) stream_id: StreamId,
    pub(crate) mode: Arc<RwLock<DaemonMode>>,
    pub(crate) browser_search_paths: LocalInventorySearchPaths,
    pub(crate) access: SocketAccess,
    pub(crate) post_commit_hook: Option<Arc<dyn PostCommitHook>>,
    pub(crate) subscriptions: Arc<SubscriptionHub>,
    pub(crate) last_published_seq: Arc<AsyncMutex<Option<(StreamId, u64)>>>,
    pub(crate) subscriber_write_timeout: Duration,
    pub(crate) in_flight_mutations: Arc<Semaphore>,
    pub(crate) drain_started_tx: watch::Sender<bool>,
    pub(crate) stop_tx: mpsc::Sender<StopRequest>,
    pub(crate) supported_execution_versions: crate::config::ExecutionVersionsAvailability,
    /// Copie de `DaemonConfig::restore_activation_supported`, lue avant toute barrière de restauration.
    pub(crate) restore_activation_supported: bool,
}

impl DaemonRuntimeState {
    pub(crate) fn current_mode(&self) -> DaemonMode {
        *self.mode.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Applique un mode observé en mémoire.
    ///
    /// Le passage en `ready` clôt la reprise : il réveille le tour automatique,
    /// qui reprend la file en attente sans nouvelle commande (`REQ-AGENT-005`).
    pub(crate) fn set_mode(&self, next: DaemonMode) {
        let mut guard = self.mode.write().unwrap_or_else(PoisonError::into_inner);
        let previous = *guard;
        *guard = next;
        drop(guard);
        if matches!(next, DaemonMode::Draining | DaemonMode::ReadOnlyRecovery) {
            self.drain_started_tx.send_replace(true);
        }
        if previous != DaemonMode::Ready && next == DaemonMode::Ready {
            self.wake_scheduler();
        }
    }

    pub(crate) fn mark_draining(&self) {
        self.set_mode(DaemonMode::Draining);
        // Retain the drain signal even if the next observer has not subscribed.
        self.drain_started_tx.send_replace(true);
    }

    pub(crate) fn subscribe_drain_started(&self) -> watch::Receiver<bool> {
        self.drain_started_tx.subscribe()
    }

    pub(crate) fn is_accepting(&self) -> bool {
        self.access.is_accepting()
    }

    pub(crate) fn stop_accepting(&self) {
        self.access.stop_accepting();
    }
}

/// Opération IPC authentifiée routée vers les sous-modules thématiques.
#[derive(Clone, Copy)]
pub(super) enum DispatchRequest<'a> {
    Query(&'a QueryEnvelope),
    Command { cmd: &'a CommandEnvelope },
}

/// Réponse produite par un sous-module thématique pour une requête ou commande.
pub(super) enum DispatchResponse {
    Query(QueryResponse),
    Command(CommandReceipt),
}

pub(super) struct PreparedCommand {
    pub(super) req: CommitCommandRequest,
    pub(super) stop_reason: Option<String>,
    pub(super) stop_drain_timeout: Option<Duration>,
}

pub(super) enum StoreCommitError {
    Store(StoreError),
    Ipc(IpcError),
}

/// Construit un [`PreparedCommand`] sans motif d'arrêt ni métadonnées optionnelles.
pub(super) fn simple_prepared_command(
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
    target_aggregate: AggregateKind,
    receipt_state: ReceiptState,
    result_ref: Option<String>,
    mutation: CommandMutation,
    events: Vec<EventAppendSpec>,
) -> PreparedCommand {
    PreparedCommand {
        req: CommitCommandRequest {
            actor_id: session.actor_id.clone(),
            envelope: cmd,
            target_aggregate,
            operation_id: None,
            receipt_state,
            result_ref,
            retention_days_override: None,
            fence_assertion: None,
            mutation,
            events,
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        },
        stop_reason: None,
        stop_drain_timeout: None,
    }
}

/// Lance la boucle d'acceptation sur `listener` jusqu'au signal d'arrêt et retourne les handles des tâches.
pub(crate) fn spawn_accept_loop(
    listener: UnixListener,
    backend: SocketBackend,
    active_conns: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let access = backend.access();
        loop {
            if !access.is_accepting() {
                break;
            }
            tokio::select! {
                biased;
                () = wait_for_shutdown(&access.accepting, &access.shutdown) => {
                    if !access.is_accepting() {
                        break;
                    }
                }
                accept_res = listener.accept() => {
                    match accept_res {
                        Ok((stream, _addr)) => {
                            if !access.is_accepting() {
                                drop(stream);
                                break;
                            }
                            let Ok(permit) = Arc::clone(&access.permits).try_acquire_owned() else {
                                let mut s = stream;
                                let busy = IpcError::from_reason(
                                    ReasonCode::Backpressure,
                                    "Nombre maximal de connexions IPC simultanées atteint",
                                );
                                let _ = write_json_frame_timeout(&mut s, &busy, RESPONSE_WRITE_TIMEOUT).await;
                                continue;
                            };
                            let client_backend = backend.clone();
                            let task = tokio::spawn(async move {
                                let _permit = permit;
                                Box::pin(handle_client_connection(stream, client_backend)).await;
                            });
                            prune_and_push_handle(&active_conns, task);
                        }
                        Err(err) => {
                            if !access.is_accepting() {
                                break;
                            }
                            tracing::warn!(
                                error_code = "IPC_ACCEPT_FAILED",
                                error = %err,
                                "Erreur accept() IPC Unix"
                            );
                        }
                    }
                }
            }
        }
    })
}

fn prune_and_push_handle(
    handles: &Mutex<Vec<tokio::task::JoinHandle<()>>>,
    task: tokio::task::JoinHandle<()>,
) {
    let mut guard = handles.lock().unwrap_or_else(PoisonError::into_inner);
    guard.retain(|h| !h.is_finished());
    guard.push(task);
}

async fn handle_client_connection(mut stream: UnixStream, backend: SocketBackend) {
    let Some(session) = perform_hello_handshake(&mut stream, &backend).await else {
        return;
    };

    let access = backend.access();
    let mut uploads = ConnectionUploads::new(
        session.actor_id.clone(),
        access.upload_budget.clone(),
        CLIENT_UPLOAD_TTL,
    );
    let mut pending_trace: Option<TraceContext> = None;
    loop {
        let now = Instant::now();
        uploads.purge_expired(now);
        let frame = if let Some(ttl_remaining) = uploads.next_expiry_delay(now) {
            let mut frame_started = false;
            let read_res = tokio::time::timeout(
                ttl_remaining,
                read_frame_until_shutdown_tracked(
                    &mut stream,
                    &access.accepting,
                    &access.shutdown,
                    &mut frame_started,
                ),
            )
            .await;
            match read_res {
                Ok(Ok(Some(bytes))) => bytes,
                Ok(Ok(None)) => break,
                Ok(Err(ipc_err)) => {
                    uploads.clear();
                    let _ = write_json_frame_timeout(&mut stream, &ipc_err, RESPONSE_WRITE_TIMEOUT)
                        .await;
                    break;
                }
                Err(_) => {
                    uploads.purge_expired(Instant::now());
                    if frame_started {
                        uploads.clear();
                        let timeout_err = IpcError::new(
                            ErrorCode::InvalidArgument,
                            None,
                            "Délai TTL client_upload expiré en cours de trame",
                            RetryClass::AfterBackoff,
                        );
                        let _ = write_json_frame_timeout(
                            &mut stream,
                            &timeout_err,
                            RESPONSE_WRITE_TIMEOUT,
                        )
                        .await;
                        break;
                    }
                    continue;
                }
            }
        } else {
            match read_frame_until_shutdown(&mut stream, &access.accepting, &access.shutdown).await
            {
                Ok(Some(bytes)) => bytes,
                Ok(None) => break,
                Err(ipc_err) => {
                    uploads.clear();
                    let _ = write_json_frame_timeout(&mut stream, &ipc_err, RESPONSE_WRITE_TIMEOUT)
                        .await;
                    break;
                }
            }
        };

        if !Box::pin(dispatch_incoming_frame(
            &mut stream,
            &backend,
            &session,
            &mut uploads,
            &mut pending_trace,
            &frame,
        ))
        .await
        {
            uploads.clear();
            return;
        }
    }
    uploads.clear();
}

async fn read_frame_until_shutdown(
    stream: &mut UnixStream,
    accepting: &AtomicBool,
    shutdown: &Notify,
) -> Result<Option<Vec<u8>>, IpcError> {
    let mut frame_started = false;
    read_frame_until_shutdown_tracked(stream, accepting, shutdown, &mut frame_started).await
}

async fn read_frame_until_shutdown_tracked(
    stream: &mut UnixStream,
    accepting: &AtomicBool,
    shutdown: &Notify,
    frame_started: &mut bool,
) -> Result<Option<Vec<u8>>, IpcError> {
    tokio::select! {
        biased;
        () = wait_for_shutdown(accepting, shutdown) => Ok(None),
        result = read_raw_frame_no_timeout_tracked(stream, MAX_FRAME_BYTES, frame_started) => result,
    }
}

async fn wait_for_shutdown(accepting: &AtomicBool, shutdown: &Notify) {
    loop {
        let notified = shutdown.notified();
        tokio::pin!(notified);
        // Register before checking: notify_waiters does not store a permit for
        // a future waiter. Both a stop before this check and one after it wake us.
        notified.as_mut().enable();
        if !accepting.load(Ordering::Acquire) {
            return;
        }
        notified.await;
    }
}

async fn perform_hello_handshake(
    stream: &mut UnixStream,
    backend: &SocketBackend,
) -> Option<AuthenticatedSession> {
    let peer_creds = match verify_same_uid_peer(&*stream) {
        Ok(creds) => creds,
        Err(err) => {
            let ipc = platform_error_to_ipc_error(&err);
            let _ = write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
            return None;
        }
    };

    let hello_raw = zeroize::Zeroizing::new(
        match read_raw_frame_timeout(stream, MAX_FRAME_BYTES, HANDSHAKE_IO_TIMEOUT).await {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return None,
            Err(ipc_err) => {
                let _ = write_json_frame_timeout(stream, &ipc_err, RESPONSE_WRITE_TIMEOUT).await;
                return None;
            }
        },
    );

    let hello_req = match decode_strict_with_v1_check::<HelloRequest>(&hello_raw) {
        Ok(req) => req,
        Err(mut ipc_err) => {
            ipc_err.message = String::from("Handshake Hello invalide");
            let _ = write_json_frame_timeout(stream, &ipc_err, RESPONSE_WRITE_TIMEOUT).await;
            return None;
        }
    };

    let session = match backend
        .access()
        .verifier
        .authenticate_peer(peer_creds, &hello_req)
    {
        Ok(s) => s,
        Err(ipc_err) => {
            let _ = write_json_frame_timeout(stream, &ipc_err, RESPONSE_WRITE_TIMEOUT).await;
            return None;
        }
    };

    let (authority_generation, daemon_epoch, daemon_instance_id, stream_id) = backend.identity();
    let mut capabilities = match backend {
        SocketBackend::Sqlite(_) => session_capability_labels(&session),
        #[cfg(all(test, feature = "mysql"))]
        SocketBackend::MySql(_) => {
            let mut granted = session_capability_labels(&session);
            granted.retain(|cap| {
                matches!(
                    cap.as_str(),
                    "administer" | "manage_projects" | "query_state"
                )
            });
            granted
        }
    };
    for capability in [TRACE_CONTEXT_CAPABILITY, TRACE_CONTEXT_WORKSPACE_CAPABILITY] {
        if !capabilities.iter().any(|cap| cap == capability) {
            capabilities.push(capability.to_owned());
        }
    }
    capabilities.sort();
    let resp = HelloResponse {
        protocol_version: ProtocolVersion,
        authority_generation,
        daemon_epoch,
        daemon_instance_id,
        stream_id,
        max_frame_bytes: u32::try_from(MAX_FRAME_BYTES).unwrap_or(u32::MAX),
        suggested_segment_bytes: SUGGESTED_SEGMENT_BYTES,
        idempotency_retention_seconds: IDEMPOTENCY_RETENTION_SECONDS,
        capabilities,
    };
    if write_json_frame_timeout(stream, &resp, HANDSHAKE_IO_TIMEOUT)
        .await
        .is_err()
    {
        return None;
    }

    Some(session)
}

/// Retourne `true` si la connexion reste ouverte après traitement de la trame.
async fn dispatch_incoming_frame(
    stream: &mut UnixStream,
    backend: &SocketBackend,
    session: &AuthenticatedSession,
    uploads: &mut ConnectionUploads,
    pending_trace: &mut Option<TraceContext>,
    frame: &[u8],
) -> bool {
    let text = match std::str::from_utf8(frame) {
        Ok(s) => s,
        Err(err) => {
            let ipc = IpcError::new(
                ErrorCode::InvalidArgument,
                None,
                format!("Trame UTF-8 invalide : {err}"),
                RetryClass::Never,
            );
            return write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT)
                .await
                .is_ok();
        }
    };

    if let Some(v1_err) = detect_v1_protocol_error(text) {
        return write_json_frame_timeout(stream, &v1_err, RESPONSE_WRITE_TIMEOUT)
            .await
            .is_ok();
    }

    let value = match parse_json_value_strict(text) {
        Ok(v) => v,
        Err(err) => {
            let ipc = protocol_error_to_ipc_error(&err);
            return write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT)
                .await
                .is_ok();
        }
    };

    let Some(obj) = value.as_object() else {
        let ipc = IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "Chaque trame IPC doit être un objet JSON",
            RetryClass::Never,
        );
        return write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT)
            .await
            .is_ok();
    };

    let now = Instant::now();
    uploads.purge_expired(now);

    if obj.contains_key("trace_context") {
        *pending_trace = decode_trace_context_frame(frame);
        // Trame pipelined sans accusé : la requête/commande/souscription suivante la consomme.
        return true;
    }

    if obj.contains_key("command_type") {
        let incoming_trace = pending_trace.take();
        return run_with_ipc_trace(
            incoming_trace,
            Box::pin(dispatch_command_frame(
                stream, backend, session, uploads, frame, obj, now,
            )),
        )
        .await;
    }

    if obj.contains_key("query_type") {
        let incoming_trace = pending_trace.take();
        return run_with_ipc_trace(
            incoming_trace,
            Box::pin(dispatch_query_frame(stream, backend, session, frame)),
        )
        .await;
    }

    if obj.contains_key("after_sequence") && obj.contains_key("stream_id") {
        let incoming_trace = pending_trace.take();
        uploads.clear();
        run_with_ipc_trace(
            incoming_trace,
            Box::pin(handle_subscribe_frame(stream, backend, session, text)),
        )
        .await;
        return false;
    }

    if obj.contains_key("segment_index")
        || obj.contains_key("total_segments")
        || obj.contains_key("data_base64")
    {
        return handle_upload_segment_frame(stream, backend, session, uploads, text, obj).await;
    }

    *pending_trace = None;
    let ipc = IpcError::new(
        ErrorCode::InvalidArgument,
        None,
        "Enveloppe IPC non reconnue (attendu command_type, query_type, ClientUploadSegment ou SubscribeEventsRequest)",
        RetryClass::Never,
    );
    write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT)
        .await
        .is_ok()
}

fn decode_trace_context_frame(frame: &[u8]) -> Option<TraceContext> {
    decode_strict_with_v1_check::<IpcTraceContextFrame>(frame)
        .ok()
        .and_then(|decoded| {
            TraceContext {
                request_id: decoded.trace_context.request_id,
                trace_id: decoded.trace_context.trace_id,
                span_id: decoded.trace_context.span_id,
                parent_span_id: decoded.trace_context.parent_span_id,
                tenant_id: decoded.trace_context.tenant_id,
                workspace_id: decoded.trace_context.workspace_id,
            }
            .validated()
        })
}

async fn dispatch_query_frame(
    stream: &mut UnixStream,
    backend: &SocketBackend,
    session: &AuthenticatedSession,
    frame: &[u8],
) -> bool {
    match decode_strict_with_v1_check::<QueryEnvelope>(frame) {
        Ok(query) => handle_query_frame(stream, backend, session, query)
            .await
            .is_ok(),
        Err(ipc_err) => write_json_frame_timeout(stream, &ipc_err, RESPONSE_WRITE_TIMEOUT)
            .await
            .is_ok(),
    }
}

async fn dispatch_command_frame(
    stream: &mut UnixStream,
    backend: &SocketBackend,
    session: &AuthenticatedSession,
    uploads: &mut ConnectionUploads,
    frame: &[u8],
    obj: &Map<String, Value>,
    now: Instant,
) -> bool {
    match decode_strict_with_v1_check::<CommandEnvelope>(frame) {
        Ok(cmd) => {
            let upload_slot = uploads.take_for_command(&session.actor_id, cmd.command_id, now);
            match backend {
                SocketBackend::Sqlite(state) => {
                    !handle_command_frame(stream, state, session, cmd, upload_slot).await
                }
                #[cfg(all(test, feature = "mysql"))]
                SocketBackend::MySql(state) => {
                    drop(upload_slot);
                    handle_mysql_command(stream, state, session, &cmd).await
                }
            }
        }
        Err(ipc_err) => {
            if let Some(cid) = extract_command_id_hint(obj) {
                let _ = uploads.take_for_command(&session.actor_id, cid, now);
            }
            write_json_frame_timeout(stream, &ipc_err, RESPONSE_WRITE_TIMEOUT)
                .await
                .is_ok()
        }
    }
}

async fn run_with_ipc_trace<F>(incoming: Option<TraceContext>, fut: F) -> F::Output
where
    F: std::future::Future,
{
    let Some(parent) = incoming else {
        return fut.await;
    };
    let child = parent.for_child_hop();
    let span = tracing::info_span!(
        "ipc.request",
        request_id = child.request_id.as_str(),
        trace_id = child.trace_id.as_str(),
        span_id = child.span_id.as_str(),
        parent_span_id = tracing::field::Empty,
        tenant_id = tracing::field::Empty,
        workspace_id = tracing::field::Empty,
    );
    if let Some(ref parent_span) = child.parent_span_id {
        span.record("parent_span_id", parent_span.as_str());
    }
    if let Some(ref tenant_id) = child.tenant_id {
        span.record("tenant_id", tenant_id.as_str());
    }
    if let Some(ref workspace_id) = child.workspace_id {
        span.record("workspace_id", workspace_id.as_str());
    }
    scope_trace_context(child, fut).instrument(span).await
}

const fn actor_type_for_session(session: &AuthenticatedSession) -> &'static str {
    match session.client_kind {
        ClientKind::Cli | ClientKind::Tui | ClientKind::Gui => "user",
        ClientKind::Worker => "worker",
        ClientKind::Probe => "service",
        _ => "system",
    }
}

const fn ipc_error_code_label(code: ErrorCode) -> &'static str {
    code.as_screaming_snake_case()
}

fn extract_command_id_hint(obj: &Map<String, Value>) -> Option<CommandId> {
    obj.get("command_id")
        .and_then(Value::as_str)
        .and_then(|raw| raw.parse::<CommandId>().ok())
}

fn authorize_upload(
    session: &AuthenticatedSession,
    command_id: Option<CommandId>,
) -> Result<(), IpcError> {
    if !matches!(
        session.client_kind,
        ClientKind::Cli | ClientKind::Tui | ClientKind::Gui
    ) || !session.capabilities.contains(&Capability::Administer)
        || !session.capabilities.contains(&Capability::ManageProjects)
    {
        let mut err = IpcError::from_reason(
            ReasonCode::OperationNotAuthorized,
            "Téléversement client_upload refusé : client interactif avec privilèges d'administration projet requis",
        );
        if let Some(cid) = command_id {
            err = err.with_command_id(cid);
        }
        return Err(err);
    }
    Ok(())
}

fn validate_upload_mode(
    backend: &SocketBackend,
    command_id: Option<CommandId>,
) -> Result<(), IpcError> {
    let mut err = match backend {
        SocketBackend::Sqlite(state) => {
            if state.access.is_restore_barrier_active() {
                IpcError::from_reason(
                    ReasonCode::RecoveryInProgress,
                    "Téléversement refusé : barrière de restauration active",
                )
            } else {
                let mode = state.current_mode();
                if matches!(mode, DaemonMode::Starting | DaemonMode::Recovering) {
                    IpcError::from_reason(
                        ReasonCode::RecoveryInProgress,
                        format!("Téléversement refusé tant que le daemon est en mode '{mode}'"),
                    )
                } else if matches!(mode, DaemonMode::Draining | DaemonMode::Stopped) {
                    IpcError::new(
                        ErrorCode::ResourceBusy,
                        None,
                        format!("Téléversement refusé : arrêt du daemon en cours ({mode})"),
                        RetryClass::Never,
                    )
                } else {
                    return Ok(());
                }
            }
        }
        #[cfg(all(test, feature = "mysql"))]
        SocketBackend::MySql(_) => mysql_operation_unavailable(),
    };
    if let Some(cid) = command_id {
        err = err.with_command_id(cid);
    }
    Err(err)
}

async fn handle_upload_segment_frame(
    stream: &mut UnixStream,
    backend: &SocketBackend,
    session: &AuthenticatedSession,
    uploads: &mut ConnectionUploads,
    text: &str,
    obj: &Map<String, Value>,
) -> bool {
    let cmd_id_hint = extract_command_id_hint(obj);
    if let Err(mut ipc) = authorize_upload(session, cmd_id_hint) {
        uploads.clear();
        match backend {
            SocketBackend::Sqlite(state) => {
                if !audit_security_denial_op(
                    state,
                    session,
                    "ImportAutomationData",
                    cmd_id_hint.unwrap_or_else(|| CommandId::from_u128(0)),
                    &ipc,
                )
                .await
                {
                    ipc.message =
                        String::from("Téléversement refusé ; audit indisponible ou indéterminé");
                    tracing::warn!(
                        error_code = "SECURITY_AUDIT_UNAVAILABLE",
                        "Échec ou délai dépassé lors de l'audit du refus de client_upload"
                    );
                }
            }
            #[cfg(all(test, feature = "mysql"))]
            SocketBackend::MySql(_) => {}
        }
        let _ = write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
        return false;
    }
    if let Err(ipc) = validate_upload_mode(backend, cmd_id_hint) {
        uploads.clear();
        let _ = write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
        return false;
    }

    let seg = match from_json_str_strict::<ClientUploadSegment>(text) {
        Ok(seg) => seg,
        Err(err) => {
            uploads.clear();
            let mut ipc = protocol_error_to_ipc_error(&err);
            if let Some(cid) = cmd_id_hint {
                ipc = ipc.with_command_id(cid);
            }
            let _ = write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
            return false;
        }
    };

    if let Err(ipc) = uploads.push_segment(session, &seg, Instant::now()) {
        uploads.clear();
        let _ = write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
        return false;
    }

    // unleash-client envoie les segments en flux continu sans accusé par segment
    // avant de transmettre CommandEnvelope(ImportAutomationData).
    true
}

async fn handle_subscribe_frame(
    stream: &mut UnixStream,
    backend: &SocketBackend,
    session: &AuthenticatedSession,
    text: &str,
) {
    let sub_req = match from_json_str_strict::<SubscribeEventsRequest>(text) {
        Ok(req) => req,
        Err(err) => {
            let ipc = protocol_error_to_ipc_error(&err);
            let _ = write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
            return;
        }
    };

    if let Err(ipc) = authorize_subscription(session, &sub_req) {
        let error_code = ipc_error_code_label(ipc.code);
        tracing::warn!(
            operation = "SubscribeEvents",
            actor_type = actor_type_for_session(session),
            error_code,
            "ipc.subscribe.denied"
        );
        let _ = write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
        return;
    }

    if current_trace_context().is_some() {
        tracing::info!(
            operation = "SubscribeEvents",
            actor_type = actor_type_for_session(session),
            after_sequence = sub_req.after_sequence.as_u64(),
            "ipc.subscribe.started"
        );
    } else {
        tracing::debug!(
            operation = "SubscribeEvents",
            actor_type = actor_type_for_session(session),
            after_sequence = sub_req.after_sequence.as_u64(),
            "ipc.subscribe.started"
        );
    }

    match backend {
        SocketBackend::Sqlite(state) => {
            let mode = state.current_mode();
            if matches!(mode, DaemonMode::Starting | DaemonMode::Recovering) {
                let ipc = IpcError::from_reason(
                    ReasonCode::RecoveryInProgress,
                    "Abonnement SubscribeEvents refusé tant que la récupération est en cours",
                );
                let _ = write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
                return;
            }
            run_subscription_stream(
                stream,
                sub_req,
                session.allowed_projects.clone(),
                Arc::clone(&state.store),
                Arc::clone(&state.subscriptions),
                state.subscriber_write_timeout,
            )
            .await;
        }
        #[cfg(all(test, feature = "mysql"))]
        SocketBackend::MySql(state) => {
            crate::subscriptions::run_journal_subscription(
                stream,
                &sub_req,
                session.allowed_projects.as_ref(),
                &crate::subscriptions::SubscriptionJournal::MySql(state),
                &state.subscriptions,
                state.subscriber_write_timeout,
            )
            .await;
        }
    }
}

fn session_capability_labels(session: &AuthenticatedSession) -> Vec<String> {
    let mut labels = Vec::new();
    for cap in &session.capabilities {
        let name = match cap {
            Capability::Administer => "administer",
            Capability::QueryDaemonDiagnostic => "query_daemon_diagnostic",
            Capability::QueryState => "query_state",
            Capability::ManageProjects => "manage_projects",
            Capability::ManageMissions => "manage_missions",
            Capability::StopDaemon => "stop_daemon",
            Capability::WorkerReport => "worker_report",
        };
        labels.push(String::from(name));
    }
    labels.sort();
    labels
}

async fn handle_query_frame(
    stream: &mut UnixStream,
    backend: &SocketBackend,
    session: &AuthenticatedSession,
    query: QueryEnvelope,
) -> Result<(), std::io::Error> {
    let started = Instant::now();
    let actor_type = actor_type_for_session(session);
    if let Err(ipc) = authorize_query(session, &query) {
        let error_code = ipc_error_code_label(ipc.code);
        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        tracing::warn!(
            operation = query.query_type.as_str(),
            actor_type,
            duration_ms,
            error_code,
            "ipc.query.completed"
        );
        return write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
    }

    let reply = match backend {
        SocketBackend::Sqlite(state) => {
            let mode = state.current_mode();
            if matches!(mode, DaemonMode::Starting | DaemonMode::Recovering)
                && query.query_type != "GetDaemonStatus"
            {
                Err(IpcError::from_reason(
                    ReasonCode::RecoveryInProgress,
                    format!(
                        "Requête '{}' refusée en mode '{mode}' : seul GetDaemonStatus est autorisé avant ready",
                        query.query_type
                    ),
                ))
            } else {
                dispatch_query(state, session, &query).await
            }
        }
        #[cfg(all(test, feature = "mysql"))]
        SocketBackend::MySql(state) => query_mysql_projects(state, session, query.clone()).await,
    };
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    match reply {
        Ok(resp) => {
            if current_trace_context().is_some() {
                tracing::info!(
                    operation = query.query_type.as_str(),
                    actor_type,
                    duration_ms,
                    "ipc.query.completed"
                );
            } else {
                tracing::debug!(
                    operation = query.query_type.as_str(),
                    actor_type,
                    duration_ms,
                    "ipc.query.completed"
                );
            }
            write_json_frame_timeout(stream, &resp, RESPONSE_WRITE_TIMEOUT).await
        }
        Err(ipc) => {
            let error_code = ipc_error_code_label(ipc.code);
            if matches!(ipc.code, ErrorCode::InternalFailure) {
                tracing::error!(
                    operation = query.query_type.as_str(),
                    actor_type,
                    duration_ms,
                    error_code,
                    "ipc.query.completed"
                );
            } else {
                tracing::warn!(
                    operation = query.query_type.as_str(),
                    actor_type,
                    duration_ms,
                    error_code,
                    "ipc.query.completed"
                );
            }
            write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await
        }
    }
}

async fn dispatch_query(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    match dispatch_operation(state, session, DispatchRequest::Query(query)).await? {
        DispatchResponse::Query(resp) => Ok(resp),
        DispatchResponse::Command(_) => Err(internal_ipc_error(
            "Réponse de commande inattendue pour une requête",
            None,
        )),
    }
}

/// Délègue chaque opération authentifiée aux sous-modules thématiques et applique le fallback.
async fn dispatch_operation(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    req: DispatchRequest<'_>,
) -> Result<DispatchResponse, IpcError> {
    if let Some(res) = core_admin::try_dispatch(state, session, req).await {
        return res;
    }
    if let Some(res) = missions_conv::try_dispatch(state, session, req).await {
        return res;
    }
    if let Some(res) = workflows_auto::try_dispatch(state, session, req).await {
        return res;
    }
    if let Some(res) = skills_reports::try_dispatch(state, session, req).await {
        return res;
    }
    if let Some(res) = connectors::try_dispatch(state, session, req).await {
        return res;
    }
    if let Some(res) = security_recovery::try_dispatch(state, session, req).await {
        return res;
    }
    Err(unsupported_operation_error(req))
}

fn unsupported_operation_error(req: DispatchRequest<'_>) -> IpcError {
    match req {
        DispatchRequest::Query(query) => IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            format!("Type de requête non supporté : '{}'", query.query_type),
            RetryClass::Never,
        ),
        DispatchRequest::Command { cmd, .. } => IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            format!(
                "Commande non supportée dans ce jalon : '{}'",
                cmd.command_type
            ),
            RetryClass::Never,
        )
        .with_command_id(cmd.command_id),
    }
}

/// Décode un payload JSON typé à partir de la carte clé/valeur de l'enveloppe.
pub(super) fn decode_payload<T: serde::de::DeserializeOwned>(
    payload: &Map<String, Value>,
) -> Result<T, serde_json::Error> {
    serde_json::from_value(Value::Object(payload.clone()))
}

/// Décode le payload d'une requête en mappant toute erreur vers `invalid_projection`.
pub(super) fn decode_query_payload<T: serde::de::DeserializeOwned>(
    query: &QueryEnvelope,
) -> Result<T, IpcError> {
    decode_payload(&query.payload).map_err(|_| invalid_projection())
}

/// Décode le payload d'une commande avec `ErrorCode::InvalidArgument` et `command_id`.
pub(super) fn decode_command_payload<T: serde::de::DeserializeOwned>(
    cmd: &CommandEnvelope,
    message: &str,
) -> Result<T, IpcError> {
    decode_payload(&cmd.payload).map_err(|_| {
        IpcError::new(ErrorCode::InvalidArgument, None, message, RetryClass::Never)
            .with_command_id(cmd.command_id)
    })
}

pub(super) fn projection_response<T: Serialize>(
    projection: SnapshotProjection<T>,
) -> Result<(Value, EventCursor), IpcError> {
    let value = serde_json::to_value(projection.value)
        .map_err(|_| internal_ipc_error("Sérialisation de projection impossible", None))?;
    Ok((value, projection.cursor))
}

pub(super) fn query_projection_response<T: Serialize>(
    request_id: RequestId,
    projection: SnapshotProjection<T>,
) -> Result<QueryResponse, IpcError> {
    let (result, cursor) = projection_response(projection)?;
    Ok(QueryResponse {
        request_id,
        watermark: Some(cursor),
        result,
    })
}

pub(super) fn project_list_response(
    mut snapshot: SnapshotProjection<Vec<unleash_store::ProjectRecord>>,
    project_id: Option<ProjectId>,
    allowed: Option<&std::collections::HashSet<ProjectId>>,
) -> Result<(Value, EventCursor), IpcError> {
    snapshot.value.retain(|project| {
        project_id.is_none_or(|id| id == project.project_id)
            && allowed.is_none_or(|ids| ids.contains(&project.project_id))
    });
    projection_response(snapshot)
}

#[cfg(all(test, feature = "mysql"))]
fn mysql_operation_unavailable() -> IpcError {
    IpcError::from_reason(
        ReasonCode::StorageUnavailable,
        "Opération indisponible sur le Store MySQL expérimental",
    )
}

#[cfg(all(test, feature = "mysql"))]
async fn handle_mysql_command(
    stream: &mut UnixStream,
    state: &MySqlSocketState,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> bool {
    let commit = async {
        authorize_command(session, cmd)?;
        if cmd.command_type != "CreateProject" {
            return Err(mysql_operation_unavailable().with_command_id(cmd.command_id));
        }
        let mode = *state.mode.read().unwrap_or_else(PoisonError::into_inner);
        validate_command_mode(state.access.is_restore_barrier_active(), mode, cmd)?;
        let _permit = state
            .in_flight_mutations
            .try_acquire()
            .map_err(|_| mutation_backpressure(cmd.command_id))?;
        let prepared = core_admin::prepare_create_project(session, cmd.clone())?;
        state.commit_project(prepared.req).await
    }
    .await;
    match commit {
        Ok(outcome) => {
            if matches!(outcome, CommitOutcome::Committed(_))
                && let Some(hook) = &state.post_commit_hook
                && hook.after_commit(cmd) == PostCommitAction::DropConnection
            {
                return false;
            }
            write_json_frame_timeout(stream, outcome.receipt(), RESPONSE_WRITE_TIMEOUT)
                .await
                .is_ok()
        }
        Err(error) => write_json_frame_timeout(stream, &error, RESPONSE_WRITE_TIMEOUT)
            .await
            .is_ok(),
    }
}

#[cfg(all(test, feature = "mysql"))]
async fn query_mysql_projects(
    state: &MySqlSocketState,
    session: &AuthenticatedSession,
    query: QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    if query.query_type == "GetCommandReceipt" {
        let (payload, discovery) = core_admin::parse_receipt_query(session, query.payload)?;
        if discovery && session.allowed_projects.is_some() {
            return Err(IpcError::from_reason(
                ReasonCode::AccessDenied,
                "Provenance du reçu non vérifiée pour cette portée",
            ));
        }
        let command = payload.command_id;
        if payload.result_ref.is_some() {
            return Err(mysql_operation_unavailable().with_command_id(command));
        }
        let outcome = state
            .store_for_request()
            .await
            .map_err(|error| error.with_command_id(command))?
            .inspect_command_receipt(&session.actor_id, command)
            .await
            .map_err(|error| store_error_to_ipc_error(&error, Some(command)))?;
        return core_admin::receipt_inspection_response(query.request_id, command, outcome);
    }
    let map_error = |error: StoreError| store_error_to_ipc_error(&error, None);
    let (result, cursor) = match query.query_type.as_str() {
        "ListProjects" | "GetProject" if !query.payload.is_empty() => {
            return Err(invalid_projection());
        }
        "ListProjects" => project_list_response(
            state
                .store_for_request()
                .await?
                .list_projects_snapshot()
                .await
                .map_err(map_error)?,
            query.project_id,
            session.allowed_projects.as_ref(),
        )?,
        "GetProject" => {
            let id = query.project_id.ok_or_else(invalid_projection)?;
            projection_response(
                state
                    .store_for_request()
                    .await?
                    .get_project_snapshot(id)
                    .await
                    .map_err(map_error)?,
            )?
        }
        _ => return Err(mysql_operation_unavailable()),
    };
    Ok(QueryResponse {
        request_id: query.request_id,
        watermark: Some(cursor),
        result,
    })
}

pub(super) fn invalid_projection() -> IpcError {
    IpcError::new(
        ErrorCode::InvalidArgument,
        None,
        "Paramètres de projection invalides",
        RetryClass::Never,
    )
}

pub(super) fn access_denied_projection() -> IpcError {
    IpcError::from_reason(
        ReasonCode::AccessDenied,
        "Projection hors du périmètre autorisé",
    )
}

pub(super) fn has_only_keys(value: &Value, keys: &[&str]) -> bool {
    value
        .as_object()
        .is_some_and(|object| object.keys().all(|key| keys.contains(&key.as_str())))
}

fn restore_barrier_rejected_error(cmd: &CommandEnvelope) -> IpcError {
    IpcError::from_reason(
        ReasonCode::RecoveryInProgress,
        format!(
            "Commande '{}' refusée : barrière de restauration active",
            cmd.command_type
        ),
    )
    .with_command_id(cmd.command_id)
}

fn validate_command_mode(
    restore_barrier: bool,
    mode: DaemonMode,
    cmd: &CommandEnvelope,
) -> Result<(), IpcError> {
    if restore_barrier {
        return Err(restore_barrier_rejected_error(cmd));
    }
    if mode == DaemonMode::Starting
        || (mode == DaemonMode::Recovering && cmd.command_type != "StopDaemon")
    {
        return Err(IpcError::from_reason(
            ReasonCode::RecoveryInProgress,
            format!(
                "Commande '{}' refusée tant que le daemon est en mode '{mode}'",
                cmd.command_type
            ),
        )
        .with_command_id(cmd.command_id));
    }
    if matches!(mode, DaemonMode::Draining | DaemonMode::Stopped) {
        return Err(IpcError::new(
            ErrorCode::ResourceBusy,
            None,
            format!(
                "Commande '{}' refusée : arrêt du daemon en cours ({mode})",
                cmd.command_type
            ),
            RetryClass::Never,
        )
        .with_command_id(cmd.command_id));
    }
    Ok(())
}

fn mutation_backpressure(command: CommandId) -> IpcError {
    IpcError::from_reason(
        ReasonCode::Backpressure,
        "Nombre maximal de mutations IPC en vol atteint",
    )
    .with_command_id(command)
}

async fn execute_guarded_command(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    upload_slot: Option<ConnectionUploadSlot>,
) -> Result<DispatchResponse, IpcError> {
    let scoped_upload = (cmd.command_type == "ImportAutomationData")
        .then_some(upload_slot)
        .flatten();
    if scoped_upload.is_some() {
        PENDING_COMMAND_UPLOAD
            .scope(
                Mutex::new(scoped_upload),
                dispatch_operation(state, session, DispatchRequest::Command { cmd }),
            )
            .await
    } else {
        dispatch_operation(state, session, DispatchRequest::Command { cmd }).await
    }
}

fn log_ipc_command_error(
    operation: &str,
    actor_type: &'static str,
    started: Instant,
    code: ErrorCode,
) {
    let error_code = ipc_error_code_label(code);
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    if matches!(code, ErrorCode::InternalFailure) {
        tracing::error!(
            operation,
            actor_type,
            duration_ms,
            error_code,
            "ipc.command.completed"
        );
    } else {
        tracing::warn!(
            operation,
            actor_type,
            duration_ms,
            error_code,
            "ipc.command.completed"
        );
    }
}

/// Retourne `true` si le hook `PostCommitAction::DropConnection` demande de couper la connexion sans réponse.
async fn handle_command_frame(
    stream: &mut UnixStream,
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
    upload_slot: Option<ConnectionUploadSlot>,
) -> bool {
    let started = Instant::now();
    let actor_type = actor_type_for_session(session);
    if let Err(mut ipc) = authorize_command(session, &cmd) {
        if !audit_security_denial(state, session, &cmd, &ipc).await {
            ipc.message = String::from("Commande refusée ; audit indisponible ou indéterminé");
            tracing::warn!(
                error_code = "SECURITY_AUDIT_UNAVAILABLE",
                "Échec ou délai dépassé lors de l'audit du refus de commande"
            );
        }
        log_ipc_command_error(&cmd.command_type, actor_type, started, ipc.code);
        let _ = write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
        return false;
    }

    if let Err(ipc) = validate_command_mode(
        state.access.is_restore_barrier_active(),
        state.current_mode(),
        &cmd,
    ) {
        log_ipc_command_error(&cmd.command_type, actor_type, started, ipc.code);
        let _ = write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
        return false;
    }

    if session.client_kind == ClientKind::Gui
        && !session.actor_ref.starts_with("uid:")
        && let Err(ipc) = ensure_principal_registered(&state.store, session).await
    {
        log_ipc_command_error(&cmd.command_type, actor_type, started, ipc.code);
        let _ = write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
        return false;
    }

    // Backpressure immédiate côté serveur IPC avant attente
    let Ok(_in_flight_permit) = Arc::clone(&state.in_flight_mutations).try_acquire_owned() else {
        let ipc = mutation_backpressure(cmd.command_id);
        log_ipc_command_error(&cmd.command_type, actor_type, started, ipc.code);
        let _ = write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
        return false;
    };
    let non_restore_guard = if cmd.command_type == "RestoreBackup" {
        None
    } else {
        let Some(guard) = state.access.begin_non_restore_mutation() else {
            let ipc = restore_barrier_rejected_error(&cmd);
            log_ipc_command_error(&cmd.command_type, actor_type, started, ipc.code);
            let _ = write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
            return false;
        };
        Some(guard)
    };

    let dispatch_res = execute_guarded_command(state, session, &cmd, upload_slot).await;
    drop(non_restore_guard);
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    let receipt = match dispatch_res {
        Ok(DispatchResponse::Command(receipt)) => receipt,
        Ok(DispatchResponse::Query(_)) => {
            let ipc = internal_ipc_error(
                "Réponse de requête inattendue pour une commande",
                Some(cmd.command_id),
            );
            log_ipc_command_error(&cmd.command_type, actor_type, started, ipc.code);
            let _ = write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
            return false;
        }
        Err(ipc) => {
            log_ipc_command_error(&cmd.command_type, actor_type, started, ipc.code);
            let _ = write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
            return false;
        }
    };

    tracing::info!(
        operation = cmd.command_type.as_str(),
        actor_type,
        duration_ms,
        receipt_state = ?receipt.state,
        "ipc.command.completed"
    );

    if let Some(ref hook) = state.post_commit_hook
        && hook.after_commit(&cmd) == PostCommitAction::DropConnection
    {
        return true;
    }

    let _ = write_json_frame_timeout(stream, &receipt, RESPONSE_WRITE_TIMEOUT).await;
    false
}

pub(super) fn split_commit_outcome(outcome: CommitOutcome) -> (CommandReceipt, bool) {
    match outcome {
        CommitOutcome::Committed(receipt) => (receipt, true),
        CommitOutcome::IdempotentReplay(receipt) => (receipt, false),
    }
}

pub(super) fn is_indeterminate_storage_error(err: &StoreError) -> bool {
    matches!(
        err,
        StoreError::StorageBusy(_)
            | StoreError::StorageFull(_)
            | StoreError::StorageUnavailable(_)
            | StoreError::StorageCorrupt(_)
            | StoreError::Io(_)
            | StoreError::CutpointInjected { .. }
    )
}

pub(super) async fn commit_prepared_raw(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    req: CommitCommandRequest,
) -> Result<CommitOutcome, StoreCommitError> {
    let cid = req.envelope.command_id;
    if (session.client_kind == ClientKind::Gui && !session.actor_ref.starts_with("uid:"))
        || matches!(
            req.mutation,
            CommandMutation::CreateMission { .. }
                | CommandMutation::DeclareWorkIntent(_)
                | CommandMutation::RequestBackup { .. }
                | CommandMutation::PrepareTerminalAllocation { .. }
                | CommandMutation::PrepareTerminalControl { .. }
                | CommandMutation::PrepareTerminalRelease { .. }
        )
    {
        ensure_principal_registered(&state.store, session)
            .await
            .map_err(StoreCommitError::Ipc)?;
    }

    let store_ref = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || {
        if req.envelope.command_type == "AssignMission"
            && req
                .envelope
                .payload
                .get("scopes")
                .is_some_and(|value| !value.is_null())
        {
            store_ref.commit_scoped_mission(req)
        } else {
            store_ref.commit_command(req)
        }
    })
    .await
    .map_err(|join_err| {
        StoreCommitError::Ipc(internal_ipc_error(
            &format!("Join error commit_command: {join_err}"),
            Some(cid),
        ))
    })?
    .map_err(StoreCommitError::Store)
}

pub(super) async fn execute_prepared_command(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    mut prepared: PreparedCommand,
) -> Result<(CommandReceipt, bool, Option<String>, Option<Duration>), IpcError> {
    let cid = prepared.req.envelope.command_id;
    let num_events = prepared.req.events.len();
    let outcome = commit_prepared_raw(state, session, prepared.req)
        .await
        .map_err(|err| match err {
            StoreCommitError::Store(store_err) => store_error_to_ipc_error(&store_err, Some(cid)),
            StoreCommitError::Ipc(ipc_err) => ipc_err,
        })?;
    let (receipt, newly_committed) = split_commit_outcome(outcome);
    publish_command_events(state, &receipt, num_events, newly_committed, false).await;
    Ok((
        receipt,
        newly_committed,
        prepared.stop_reason.take(),
        prepared.stop_drain_timeout.take(),
    ))
}

pub(super) async fn run_prepared_command(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    prepared: PreparedCommand,
) -> Result<CommandReceipt, IpcError> {
    let (receipt, _, _, _) = execute_prepared_command(state, session, prepared).await?;
    Ok(receipt)
}

pub(super) async fn finish_direct_command(
    state: &Arc<DaemonRuntimeState>,
    outcome: CommitOutcome,
    num_events: usize,
    force_publish: bool,
) -> CommandReceipt {
    let (receipt, newly_committed) = split_commit_outcome(outcome);
    publish_command_events(state, &receipt, num_events, newly_committed, force_publish).await;
    receipt
}

pub(super) async fn publish_command_events(
    state: &Arc<DaemonRuntimeState>,
    receipt: &CommandReceipt,
    num_events: usize,
    newly_committed: bool,
    force_publish: bool,
) {
    if newly_committed || force_publish {
        publish_committed_events_for_command(state, receipt, num_events).await;
    }
}

pub(super) async fn publish_existing_receipt_cursor(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    command_id: CommandId,
) {
    let store = Arc::clone(&state.store);
    let actor = session.actor_id.clone();
    if let Ok(Ok(unleash_store::ReceiptInspectionOutcome::Full(inspection))) =
        tokio::task::spawn_blocking(move || store.inspect_command_receipt(&actor, command_id)).await
        && inspection.lineage_status == unleash_protocol::LineageStatus::Current
        && inspection.receipt.event_cursor.stream_id == state.stream_id
    {
        publish_committed_events_for_command(state, &inspection.receipt, 1).await;
    }
}

async fn audit_security_denial(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    error: &IpcError,
) -> bool {
    audit_security_denial_op(state, session, &cmd.command_type, cmd.command_id, error).await
}

async fn audit_security_denial_op(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    operation_name: &str,
    command_id: CommandId,
    error: &IpcError,
) -> bool {
    let reason = match error.code {
        ErrorCode::AuthenticationFailed => "AUTHENTICATION_FAILED",
        ErrorCode::CapabilityDenied => "OPERATION_NOT_AUTHORIZED",
        ErrorCode::ScopeDenied => "ACCESS_DENIED",
        _ => return true,
    };
    let Ok(operation) = operation_name.parse::<unleash_protocol::OperationName>() else {
        return true;
    };
    if operation.kind() != unleash_protocol::OperationKind::Command {
        return true;
    }
    let Ok(digest) = unleash_protocol::canonical_sha256(&json!({
        "actor": session.actor_id.as_str(), "operation": operation.as_str(),
        "command_id": command_id, "reason": reason,
    })) else {
        return false;
    };
    let digest = digest.to_string();
    let spec = NewAlertSpec {
        alert_id: format!("security-denial:{digest}"),
        kind: String::from("security_denial"),
        severity: AlertSeverity::Warning,
        blocking: false,
        project_id: None,
        subject_kind: operation.as_str().to_owned(),
        subject_id: digest,
        title: String::from("Commande refusée"),
        summary: String::from("Une commande a été refusée par le contrôle d'autorité local."),
        reason_code: Some(reason.to_owned()),
        evidence_ref: None,
        allowed_operations: Vec::new(),
    };
    let store = Arc::clone(&state.store);
    matches!(
        tokio::time::timeout(
            Duration::from_secs(2),
            tokio::task::spawn_blocking(move || store.record_alert(spec))
        )
        .await,
        Ok(Ok(Ok(_)))
    )
}

pub(crate) async fn ensure_principal_registered(
    store: &Arc<UnleashStore>,
    session: &AuthenticatedSession,
) -> Result<(), IpcError> {
    let store_ref = Arc::clone(store);
    let actor_ref = session.actor_ref.clone();
    let actor_id_str = session.actor_id.as_str().to_owned();
    tokio::task::spawn_blocking(move || {
        let already = store_ref.read_snapshot(|conn, _ctx| {
            let count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM principals WHERE principal_id = ?1",
                    [&actor_ref],
                    |r| r.get(0),
                )
                .map_err(StoreError::from_rusqlite)?;
            Ok(count > 0)
        })?;
        if !already {
            store_ref.register_principal(&actor_ref, "user", &actor_id_str)?;
        }
        Ok::<_, StoreError>(())
    })
    .await
    .map_err(|e| internal_ipc_error(&format!("Join error principal registration: {e}"), None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;
    Ok(())
}

pub(super) async fn publish_committed_events_for_command(
    state: &Arc<DaemonRuntimeState>,
    receipt: &CommandReceipt,
    num_events: usize,
) {
    publish_committed_events_ordered(
        state,
        receipt.event_cursor.stream_id,
        receipt.event_cursor.sequence.as_u64(),
        num_events,
        &[],
    )
    .await;
}

fn is_contiguous_direct_batch(
    batch: &[EventEnvelope],
    prev_opt: Option<u64>,
    target_end_seq: u64,
) -> bool {
    let Some(prev) = prev_opt else {
        return false;
    };
    let mut iter = batch.iter();
    let Some(first) = iter.next() else {
        return false;
    };
    let mut expected = prev.saturating_add(1);
    if first.sequence.as_u64() != expected {
        return false;
    }
    for ev in iter {
        expected = expected.saturating_add(1);
        if ev.sequence.as_u64() != expected {
            return false;
        }
    }
    expected >= target_end_seq
}

/// Publie les événements engagés jusqu'à `target_end_seq` dans l'ordre strict de `sequence`
/// afin qu'aucun commit concurrent ne soit perdu par avance prématurée de curseur.
///
/// Une publication est un fait durable nouveau pour l'ordonnanceur : elle réveille son
/// tour automatique, qui relit l'état sans tenir le réveil pour une autorisation.
pub(crate) async fn publish_committed_events_ordered(
    state: &DaemonRuntimeState,
    stream_id: StreamId,
    target_end_seq: u64,
    num_events_hint: usize,
    direct_fallback: &[EventEnvelope],
) {
    publish_committed_events_ordered_with(
        &state.store,
        &state.subscriptions,
        &state.last_published_seq,
        stream_id,
        target_end_seq,
        num_events_hint,
        direct_fallback,
    )
    .await;
    state.wake_scheduler();
}

pub(crate) async fn publish_committed_events_ordered_with(
    store: &Arc<UnleashStore>,
    subscriptions: &Arc<SubscriptionHub>,
    last_published_seq: &AsyncMutex<Option<(StreamId, u64)>>,
    stream_id: StreamId,
    target_end_seq: u64,
    num_events_hint: usize,
    direct_fallback: &[EventEnvelope],
) {
    let mut guard = last_published_seq.lock().await;
    let prev_opt = match *guard {
        Some((sid, s)) if sid == stream_id => Some(s),
        _ => None,
    };
    if prev_opt.is_some_and(|p| target_end_seq <= p) {
        return;
    }

    if is_contiguous_direct_batch(direct_fallback, prev_opt, target_end_seq) {
        let max_seq = direct_fallback
            .last()
            .map_or(target_end_seq, |ev| ev.sequence.as_u64());
        subscriptions.publish_events(direct_fallback);
        *guard = Some((stream_id, max_seq));
        return;
    }

    let after_seq = prev_opt.unwrap_or_else(|| {
        target_end_seq.saturating_sub(u64::try_from(num_events_hint.max(1)).unwrap_or(1))
    });
    let store = Arc::clone(store);
    let read_res =
        tokio::task::spawn_blocking(move || -> Result<Option<Vec<EventEnvelope>>, StoreError> {
            let mut cursor_seq = after_seq;
            let mut collected = Vec::new();
            while cursor_seq < target_end_seq {
                match store.read_events(stream_id, Sequence::new(cursor_seq), 256, None)? {
                    ReadEventsOutcome::ResyncRequired { .. } => return Ok(None),
                    ReadEventsOutcome::Events { events, .. } => {
                        if events.is_empty() {
                            break;
                        }
                        let mut advanced = false;
                        for ev in events {
                            let s = ev.sequence.as_u64();
                            if s > cursor_seq {
                                cursor_seq = s;
                                advanced = true;
                                collected.push(ev);
                            }
                        }
                        if !advanced {
                            break;
                        }
                    }
                }
            }
            Ok(Some(collected))
        })
        .await;

    match read_res {
        Ok(Ok(Some(mut collected))) if !collected.is_empty() => {
            collected.sort_by_key(|ev| ev.sequence.as_u64());
            let max_seq = collected
                .last()
                .map_or(target_end_seq, |ev| ev.sequence.as_u64());
            subscriptions.publish_events(&collected);
            *guard = Some((stream_id, max_seq));
        }
        _ => {
            let mut fallback: Vec<EventEnvelope> = direct_fallback
                .iter()
                .filter(|ev| prev_opt.is_none_or(|p| ev.sequence.as_u64() > p))
                .cloned()
                .collect();
            fallback.sort_by_key(|ev| ev.sequence.as_u64());
            if !fallback.is_empty() {
                let max_seq = fallback
                    .last()
                    .map_or(target_end_seq, |ev| ev.sequence.as_u64());
                subscriptions.publish_events(&fallback);
                *guard = Some((stream_id, max_seq));
            }
        }
    }
}

fn detect_v1_protocol_error(text: &str) -> Option<IpcError> {
    if text.contains(&format!("\"{PROTOCOL_VERSION_V1}\""))
        && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(text)
        && map.get("protocol_version").and_then(Value::as_str) == Some(PROTOCOL_VERSION_V1)
    {
        return Some(IpcError::new(
            ErrorCode::ProtocolIncompatible,
            None,
            "Version de protocole 'unleash.ipc.v1' refusée : mise à niveau vers unleash.ipc.v2 requise",
            RetryClass::Never,
        ));
    }
    None
}

fn decode_strict_with_v1_check<T: serde::de::DeserializeOwned>(
    bytes: &[u8],
) -> Result<T, IpcError> {
    let text = std::str::from_utf8(bytes).map_err(|err| {
        IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            format!("Trame JSON UTF-8 invalide : {err}"),
            RetryClass::Never,
        )
    })?;
    if let Some(v1_err) = detect_v1_protocol_error(text) {
        return Err(v1_err);
    }
    from_json_str_strict::<T>(text).map_err(|err| protocol_error_to_ipc_error(&err))
}

fn protocol_error_to_ipc_error(err: &ProtocolError) -> IpcError {
    match err {
        ProtocolError::ProtocolIncompatible { version } => IpcError::new(
            ErrorCode::ProtocolIncompatible,
            None,
            format!("Version de protocole incompatible : '{version}'"),
            RetryClass::Never,
        ),
        ProtocolError::Json(serde_err) => {
            let msg = serde_err.to_string();
            if msg.contains("[protocol_incompatible:") || msg.contains(PROTOCOL_VERSION_V1) {
                IpcError::new(
                    ErrorCode::ProtocolIncompatible,
                    None,
                    msg,
                    RetryClass::Never,
                )
            } else {
                IpcError::new(ErrorCode::InvalidArgument, None, msg, RetryClass::Never)
            }
        }
        other => IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            other.to_string(),
            RetryClass::Never,
        ),
    }
}

pub(super) fn internal_ipc_error(msg: &str, command_id: Option<CommandId>) -> IpcError {
    let mut ipc = IpcError::new(ErrorCode::InternalFailure, None, msg, RetryClass::Never);
    if let Some(cid) = command_id {
        ipc = ipc.with_command_id(cid);
    }
    ipc
}

/// Écrit une trame JSON préfixée par sa longueur `u32` big-endian avec un délai maximal.
pub(crate) async fn write_json_frame_timeout<T: Serialize + Sync>(
    stream: &mut UnixStream,
    value: &T,
    timeout: Duration,
) -> Result<(), std::io::Error> {
    let encoded = serde_json::to_vec(value)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
    if encoded.len() > MAX_FRAME_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "Trame de réponse trop grande ({} > {MAX_FRAME_BYTES})",
                encoded.len()
            ),
        ));
    }
    let len_u32 = u32::try_from(encoded.len()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Taille trame u32 dépassée",
        )
    })?;
    let header = len_u32.to_be_bytes();

    match tokio::time::timeout(timeout, async {
        stream.write_all(&header).await?;
        stream.write_all(&encoded).await?;
        stream.flush().await
    })
    .await
    {
        Ok(res) => res,
        Err(_) => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "Délai dépassé lors de l'écriture sur socket Unix",
        )),
    }
}

pub(crate) async fn read_raw_frame_timeout(
    stream: &mut UnixStream,
    max_bytes: usize,
    timeout: Duration,
) -> Result<Option<Vec<u8>>, IpcError> {
    let mut frame_started = false;
    match tokio::time::timeout(
        timeout,
        read_raw_frame_no_timeout_tracked(stream, max_bytes, &mut frame_started),
    )
    .await
    {
        Ok(res) => res,
        Err(_) => Err(IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "Délai expiré lors de la lecture d'une trame IPC",
            RetryClass::AfterBackoff,
        )),
    }
}

async fn read_raw_frame_no_timeout_tracked(
    stream: &mut UnixStream,
    max_bytes: usize,
    frame_started: &mut bool,
) -> Result<Option<Vec<u8>>, IpcError> {
    let mut header = [0u8; 4];
    let mut header_read = 0_usize;
    while let Some(buf) = header.get_mut(header_read..) {
        if buf.is_empty() {
            break;
        }
        match stream.read(buf).await {
            Ok(0) => {
                if header_read == 0 {
                    return Ok(None);
                }
                return Err(IpcError::new(
                    ErrorCode::InvalidArgument,
                    None,
                    "EOF inattendu dans l'en-tête de trame IPC",
                    RetryClass::Never,
                ));
            }
            Ok(n) => {
                *frame_started = true;
                header_read += n;
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err) => {
                return Err(IpcError::new(
                    ErrorCode::InternalFailure,
                    None,
                    format!("Erreur de lecture socket IPC : {err}"),
                    RetryClass::Never,
                ));
            }
        }
    }

    let length = u32::from_be_bytes(header);
    let length_usize = usize::try_from(length).unwrap_or(usize::MAX);
    if length_usize > max_bytes || length_usize > MAX_FRAME_BYTES {
        return Err(IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            format!("Trame IPC trop volumineuse : {length} > {MAX_FRAME_BYTES} octets"),
            RetryClass::Never,
        ));
    }

    let mut payload = vec![0u8; length_usize];
    if let Err(err) = stream.read_exact(&mut payload).await {
        return Err(IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            format!("Corps de trame IPC tronqué : {err}"),
            RetryClass::Never,
        ));
    }
    Ok(Some(payload))
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod tests {
    use unleash_domain::Revision;

    use super::*;

    #[test]
    fn astra_137_daemon_records_validated_workspace_from_optional_trace_frame() {
        use unleash_platform::logging::{EnvLogFilter, LogLevel, StderrTracingSubscriber};
        let tokio = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let workspace = "00000000-0000-4000-8000-000000000137";
        for (incoming, expected) in [
            (None, None),
            (Some(workspace), Some(workspace)),
            (Some("invalid workspace"), None),
        ] {
            let mut trace = serde_json::json!({"protocol_version":ProtocolVersion,
                "trace_context":{"request_id":"astra-137","trace_id":"4bf92f3577b34da6a3ce929d0e0e4736",
                "span_id":"00f067aa0ba902b7","tenant_id":"tenant-test"}});
            if let Some(value) = incoming {
                trace
                    .pointer_mut("/trace_context")
                    .unwrap()
                    .as_object_mut()
                    .unwrap()
                    .insert("workspace_id".to_owned(), serde_json::json!(value));
            }
            let context = decode_trace_context_frame(&serde_json::to_vec(&trace).unwrap())
                .expect("a trace frame with optional workspace should decode");
            assert_eq!(context.workspace_id.as_deref(), expected);

            let buffer = Arc::new(std::sync::Mutex::new(Vec::new()));
            let filter = EnvLogFilter::parse(LogLevel::Info, None);
            let subscriber =
                StderrTracingSubscriber::with_json_buffer("unleashd", filter, Arc::clone(&buffer));
            tracing::subscriber::with_default(subscriber, || {
                tokio.block_on(run_with_ipc_trace(Some(context), async {
                    tracing::info!("ipc.fixture");
                }));
            });
            let event: serde_json::Value = serde_json::from_slice(&buffer.lock().unwrap()).unwrap();
            assert_eq!(event.get("tenant_id").unwrap(), "tenant-test");
            assert_eq!(
                event
                    .get("workspace_id")
                    .and_then(serde_json::Value::as_str),
                expected
            );
        }
    }

    fn validate_known_command_payload(cmd: &CommandEnvelope) -> Result<(), IpcError> {
        match cmd.command_type.as_str() {
            "AssignMission" | "PauseMission" | "ResumeMission" | "CancelMission" => {
                missions_conv::validate_mission_command_payload(cmd)
            }
            "StopDaemon" => core_admin::validate_stop_daemon_payload(cmd),
            _ => Ok(()),
        }
    }

    // REQ-CORE-007 / T-F001-007: establish an already-pending real UDS read
    // before stopping; neither a frozen select guard nor a lost wake may hang it.
    #[tokio::test]
    async fn already_idle_connection_closes_when_shutdown_is_notified() {
        let (_client, mut server) = UnixStream::pair().unwrap();
        let accepting = AtomicBool::new(true);
        let shutdown = Notify::new();
        {
            let read = read_frame_until_shutdown(&mut server, &accepting, &shutdown);
            tokio::pin!(read);
            let mut context = std::task::Context::from_waker(std::task::Waker::noop());
            assert!(std::future::Future::poll(read.as_mut(), &mut context).is_pending());
            accepting.store(false, Ordering::Release);
            shutdown.notify_waiters();
            assert!(matches!(
                tokio::time::timeout(Duration::from_secs(1), read).await,
                Ok(Ok(None))
            ));
        }
        // A notification before the future is armed must also be harmless.
        shutdown.notify_waiters();
        assert!(matches!(
            tokio::time::timeout(
                Duration::from_secs(1),
                read_frame_until_shutdown(&mut server, &accepting, &shutdown)
            )
            .await,
            Ok(Ok(None))
        ));
    }

    #[test]
    fn detect_v1_protocol_error_rejects_v1_and_allows_v2() {
        let v1 = r#"{"protocol_version":"unleash.ipc.v1","query_type":"GetDaemonStatus"}"#;
        let err = detect_v1_protocol_error(v1).expect("v1 doit être rejeté");
        assert_eq!(err.code, ErrorCode::ProtocolIncompatible);

        let v2 = r#"{"protocol_version":"unleash.ipc.v2","query_type":"GetDaemonStatus"}"#;
        assert!(detect_v1_protocol_error(v2).is_none());
    }

    #[test]
    fn validate_stop_drain_timeout_ms_enforces_types_and_bounds() {
        let cid = CommandId::from_u128(0x501);
        let mut p = Map::new();
        assert_eq!(
            core_admin::validate_stop_drain_timeout_ms(&p, cid).unwrap(),
            None
        );

        p.insert(String::from("drain_timeout_ms"), Value::Null);
        assert_eq!(
            core_admin::validate_stop_drain_timeout_ms(&p, cid).unwrap(),
            None
        );

        p.insert(String::from("drain_timeout_ms"), Value::from(450));
        assert_eq!(
            core_admin::validate_stop_drain_timeout_ms(&p, cid).unwrap(),
            Some(Duration::from_millis(450))
        );

        p.insert(String::from("drain_timeout_ms"), Value::from(-5));
        assert_eq!(
            core_admin::validate_stop_drain_timeout_ms(&p, cid)
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );

        p.insert(String::from("drain_timeout_ms"), Value::from(4_000_000));
        assert_eq!(
            core_admin::validate_stop_drain_timeout_ms(&p, cid)
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );
    }

    #[test]
    fn parse_assign_mission_fields_validates_payload() {
        let pid = ProjectId::from_u128(0x11);
        let mut payload = Map::new();
        payload.insert(String::from("completion_policy"), Value::from("human"));
        payload.insert(String::from("state"), Value::from("ready"));
        let cmd = CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(1),
            command_id: CommandId::from_u128(2),
            authority_generation: AuthorityGeneration::from_u128(3),
            actor_ref: None,
            project_id: Some(pid),
            aggregate_id: uuid::Uuid::from_u128(4),
            expected_revision: Revision::INITIAL,
            command_type: String::from("AssignMission"),
            payload,
        };
        let fields = missions_conv::parse_assign_mission_fields(&cmd).unwrap();
        assert_eq!(
            fields.completion_policy,
            unleash_domain::CompletionPolicy::Human
        );
        assert_eq!(fields.initial_state, unleash_domain::MissionState::Ready);

        let mut bad = cmd;
        bad.payload
            .insert(String::from("state"), Value::from("unknown_state"));
        assert_eq!(
            missions_conv::parse_assign_mission_fields(&bad)
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );
        bad.payload
            .insert(String::from("state"), Value::from("DO_NOT_ECHO"));
        assert!(
            !missions_conv::parse_assign_mission_fields(&bad)
                .unwrap_err()
                .message
                .contains("DO_NOT_ECHO")
        );
        for kind in [
            "AssignMission",
            "PauseMission",
            "ResumeMission",
            "CancelMission",
            "StopDaemon",
        ] {
            bad.command_type = kind.into();
            bad.payload = serde_json::from_value(json!({"unexpected":"DO_NOT_ECHO"})).unwrap();
            let err = validate_known_command_payload(&bad).unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidArgument);
            assert!(!err.message.contains("DO_NOT_ECHO"));
        }
        bad.command_type = "AssignMission".into();
        bad.payload = serde_json::from_value(json!({"state":123})).unwrap();
        assert_eq!(
            validate_known_command_payload(&bad).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
    }

    fn test_session_for_upload(actor_ref: &str) -> AuthenticatedSession {
        let mut capabilities = std::collections::HashSet::new();
        capabilities.insert(Capability::Administer);
        capabilities.insert(Capability::ManageProjects);
        AuthenticatedSession {
            peer_creds: unleash_platform::PeerCredentials {
                uid: 1000,
                gid: 1000,
                pid: Some(42),
            },
            client_kind: ClientKind::Cli,
            actor_ref: actor_ref.to_owned(),
            actor_id: ActorId::new(actor_ref).unwrap(),
            capabilities,
            allowed_projects: None,
        }
    }

    #[test]
    fn connection_uploads_enforces_order_bounds_slot_limit_and_raii_memory() {
        let sess = test_session_for_upload("uid:1000");
        let budget = UploadMemoryBudget::new(MAX_GLOBAL_UPLOAD_BUFFER_BYTES);
        let mut uploads =
            ConnectionUploads::new(sess.actor_id.clone(), budget.clone(), CLIENT_UPLOAD_TTL);
        let t0 = Instant::now();

        let cmd1 = CommandId::from_u128(0xAA01);
        let s0 = ClientUploadSegment::from_bytes(cmd1, 0, 2, 0, b"hello ").unwrap();
        let s1 = ClientUploadSegment::from_bytes(cmd1, 1, 2, 6, b"world").unwrap();
        uploads.push_segment(&sess, &s0, t0).unwrap();
        assert_eq!(budget.assembled_upload_bytes_reserved(), 6);

        // S3 + E2 : MAX_ACTIVE_UPLOADS_PER_CONNECTION = 1 et rejet AVANT decode base64
        let cmd_concurrent = CommandId::from_u128(0xAA99);
        let bad_b64_seg = ClientUploadSegment {
            command_id: cmd_concurrent,
            segment_index: 0,
            total_segments: 1,
            byte_offset: 0,
            byte_length: 4,
            data_base64: String::from("not!valid!base64"),
            sha256: Sha256Digest::from_bytes(b"test"),
        };
        let err_slot = uploads.push_segment(&sess, &bad_b64_seg, t0).unwrap_err();
        assert_eq!(err_slot.code, ErrorCode::ResourceBusy);
        assert_eq!(err_slot.reason_code, Some(ReasonCode::Backpressure));

        uploads.push_segment(&sess, &s1, t0).unwrap();
        assert_eq!(budget.assembled_upload_bytes_reserved(), 11);

        // Consommer cmd1 garde la réservation RAM tant que le slot vit, puis libère à la destruction
        let slot1 = uploads.take_for_command(&sess.actor_id, cmd1, t0).unwrap();
        assert_eq!(budget.assembled_upload_bytes_reserved(), 11);
        match slot1 {
            ConnectionUploadSlot::Complete { upload, .. } => {
                assert_eq!(upload.as_bytes(), b"hello world");
                assert_eq!(upload.sha256(), Sha256Digest::from_bytes(b"hello world"));
                assert_eq!(budget.assembled_upload_bytes_reserved(), 11);
            }
            ConnectionUploadSlot::Incomplete { .. } => panic!("attendu complet"),
        }
        assert_eq!(budget.assembled_upload_bytes_reserved(), 0);

        // Un upload 1-segment vide est permis
        let cmd2 = CommandId::from_u128(0xAA02);
        let empty = ClientUploadSegment::from_bytes(cmd2, 0, 1, 0, b"").unwrap();
        uploads.push_segment(&sess, &empty, t0).unwrap();
        let _ = uploads.take_for_command(&sess.actor_id, cmd2, t0);

        // Segment final vide interdit si total_segments > 1
        let cmd_empty_final = CommandId::from_u128(0xAA03);
        let ef0 = ClientUploadSegment::from_bytes(cmd_empty_final, 0, 2, 0, b"ok").unwrap();
        let ef1 = ClientUploadSegment::from_bytes(cmd_empty_final, 1, 2, 2, b"").unwrap();
        uploads.push_segment(&sess, &ef0, t0).unwrap();
        assert_eq!(
            uploads
                .push_segment(&sess, &ef1, t0)
                .unwrap_err()
                .reason_code,
            Some(ReasonCode::ClientUploadMismatch)
        );
        assert_eq!(budget.assembled_upload_bytes_reserved(), 0);

        // Désordre & trou d'offset nettoyés proprement
        let cmd4 = CommandId::from_u128(0xAA04);
        let bad_first = ClientUploadSegment::from_bytes(cmd4, 1, 2, 0, b"a").unwrap();
        assert_eq!(
            uploads
                .push_segment(&sess, &bad_first, t0)
                .unwrap_err()
                .reason_code,
            Some(ReasonCode::ClientUploadMismatch)
        );

        let gap_0 = ClientUploadSegment::from_bytes(cmd4, 0, 2, 0, b"ab").unwrap();
        let gap_1 = ClientUploadSegment::from_bytes(cmd4, 1, 2, 99, b"cd").unwrap();
        uploads.push_segment(&sess, &gap_0, t0).unwrap();
        assert_eq!(
            uploads
                .push_segment(&sess, &gap_1, t0)
                .unwrap_err()
                .reason_code,
            Some(ReasonCode::ClientUploadMismatch)
        );
        assert!(uploads.take_for_command(&sess.actor_id, cmd4, t0).is_none());
        assert_eq!(budget.assembled_upload_bytes_reserved(), 0);
    }

    #[test]
    fn connection_uploads_enforces_ttl_and_global_ram_budget_with_drop_release() {
        let sess = test_session_for_upload("uid:1000");
        let budget = UploadMemoryBudget::new(16);
        let ttl = Duration::from_secs(5);
        let t0 = Instant::now();

        let mut conn1 = ConnectionUploads::new(sess.actor_id.clone(), budget.clone(), ttl);
        let mut conn2 = ConnectionUploads::new(sess.actor_id.clone(), budget.clone(), ttl);

        let c1 = CommandId::from_u128(0xBB01);
        let c2 = CommandId::from_u128(0xBB02);
        let s1 = ClientUploadSegment::from_bytes(c1, 0, 2, 0, b"1234567890").unwrap();
        let s2 = ClientUploadSegment::from_bytes(c2, 0, 1, 0, b"abcdefg").unwrap();

        conn1.push_segment(&sess, &s1, t0).unwrap();
        assert_eq!(budget.assembled_upload_bytes_reserved(), 10);
        assert_eq!(
            conn1.next_expiry_delay(t0 + Duration::from_secs(2)),
            Some(Duration::from_secs(3))
        );

        // 10 + 7 > 16 : refusé par le plafond RAM global inter-connexions
        let err_global = conn2.push_segment(&sess, &s2, t0).unwrap_err();
        assert_eq!(err_global.code, ErrorCode::ResourceBusy);
        assert_eq!(err_global.reason_code, Some(ReasonCode::Backpressure));

        // Expiration TTL libère slot et budget global
        conn1.purge_expired(t0 + Duration::from_secs(6));
        assert!(
            conn1
                .next_expiry_delay(t0 + Duration::from_secs(6))
                .is_none()
        );
        assert_eq!(budget.assembled_upload_bytes_reserved(), 0);

        // conn2 peut désormais réserver, et la perte de conn2 libère automatiquement (RAII Drop)
        conn2.push_segment(&sess, &s2, t0).unwrap();
        assert_eq!(budget.assembled_upload_bytes_reserved(), 7);
        drop(conn2);
        assert_eq!(budget.assembled_upload_bytes_reserved(), 0);
    }

    #[test]
    fn authorize_upload_rejects_worker_and_probe_even_with_admin_caps() {
        let mut sess = test_session_for_upload("uid:1000");
        assert!(authorize_upload(&sess, None).is_ok());

        for kind in [ClientKind::Cli, ClientKind::Tui, ClientKind::Gui] {
            sess.client_kind = kind;
            assert!(authorize_upload(&sess, None).is_ok());
        }
        for denied_kind in [ClientKind::Worker, ClientKind::Probe] {
            sess.client_kind = denied_kind;
            let err = authorize_upload(&sess, None).unwrap_err();
            assert_eq!(err.code, ErrorCode::CapabilityDenied);
            assert_eq!(err.reason_code, Some(ReasonCode::OperationNotAuthorized));
        }
    }

    #[tokio::test]
    async fn socket_access_drains_pre_barrier_non_restore_mutations_and_blocks_post_barrier() {
        let access = Arc::new(SocketAccess::new(
            crate::DaemonConfig::default().auth_verifier,
            4,
        ));
        let pre_guard = access.begin_non_restore_mutation().unwrap();
        access.set_restore_barrier(true);
        assert!(access.begin_non_restore_mutation().is_none());

        let waiter = tokio::spawn({
            let access = Arc::clone(&access);
            async move {
                access.wait_non_restore_mutations_drained().await;
            }
        });
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished());

        drop(pre_guard);
        tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .expect("drain waiter must wake when final pre-barrier guard drops")
            .unwrap();

        access.set_restore_barrier(false);
        assert!(access.begin_non_restore_mutation().is_some());
    }
}

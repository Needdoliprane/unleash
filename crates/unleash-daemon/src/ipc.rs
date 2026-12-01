// SPDX-License-Identifier: Apache-2.0
//! Boucle serveur Unix IPC (`unleash.ipc.v2`), handshake `Hello`, barrière de récupération,
//! dispatch commandes/requêtes/abonnements et rétro-pression bornée.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
#[cfg(all(test, feature = "mysql"))]
use tokio::sync::MutexGuard;
use tokio::sync::{Mutex as AsyncMutex, Notify, Semaphore, mpsc, oneshot, watch};
use unleash_browser::LocalInventorySearchPaths;
use unleash_domain::{
    AuthorityGeneration, CommandId, CompletionPolicy, DaemonEpoch, DaemonInstanceId, DaemonMode,
    MissionId, MissionState, OperationId, ProjectId, Revision, Sequence, StreamId, TimestampMs,
    transition_mission_state,
};
use unleash_harness::contract::{
    SchemaCheck, SchemaRuleError, SchemaVerdict, evaluate_schema_rule,
};
use unleash_platform::verify_same_uid_peer;
use unleash_protocol::{
    CommandEnvelope, ErrorCode, EventCausationKind, EventCursor, EventEnvelope, HelloRequest,
    HelloResponse, IpcError, MAX_FRAME_BYTES, PROTOCOL_VERSION_V1, ProtocolError, ProtocolVersion,
    QueryEnvelope, QueryResponse, ReasonCode, ReceiptState, RetryClass, Sensitivity,
    SubscribeEventsRequest, canonical_sha256, from_json_str_strict, parse_json_value_strict,
};
#[cfg(all(test, feature = "mysql"))]
use unleash_store::mysql::MySqlProjectStore;
use unleash_store::{
    AggregateKind, AlertSeverity, CallerAuthority, CallerRole, CommandMutation,
    CommitCommandRequest, CommitOutcome, EventAppendSpec, NewAlertSpec, ReadEventsOutcome,
    ReceiptInspectionOutcome, StoreError, UnleashStore, WorkflowEntryContract,
    WorkflowEntryRulePass,
};
use uuid::Uuid;

use crate::auth::{
    AuthVerifierPort, AuthenticatedSession, Capability, authorize_command, authorize_query,
    authorize_subscription,
};
use crate::config::PostCommitAction;
use crate::config::PostCommitHook;
use crate::error::{
    DaemonError, domain_error_to_ipc_error, platform_error_to_ipc_error, store_error_to_ipc_error,
};
use crate::executors::DrainReport;
use crate::subscriptions::{SubscriptionHub, run_subscription_stream};
use crate::workflow_validation_catalogue::{local_contract_rules, matches_local_contract_profile};

const SUGGESTED_SEGMENT_BYTES: u32 = 1_048_576;
const IDEMPOTENCY_RETENTION_SECONDS: u64 = 7 * 86_400;
const HANDSHAKE_IO_TIMEOUT: Duration = Duration::from_secs(5);
const RESPONSE_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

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
    shutdown: Notify,
}

impl SocketAccess {
    pub(crate) fn new(verifier: Arc<dyn AuthVerifierPort>, max_connections: usize) -> Self {
        Self {
            verifier,
            permits: Arc::new(Semaphore::new(max_connections.max(1))),
            accepting: AtomicBool::new(true),
            shutdown: Notify::new(),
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
                                handle_client_connection(stream, client_backend).await;
                            });
                            prune_and_push_handle(&active_conns, task);
                        }
                        Err(err) => {
                            if !access.is_accepting() {
                                break;
                            }
                            tracing::warn!(error = %err, "Erreur accept() IPC Unix");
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
    loop {
        let frame =
            match read_frame_until_shutdown(&mut stream, &access.accepting, &access.shutdown).await
            {
                Ok(Some(bytes)) => bytes,
                Ok(None) => break,
                Err(ipc_err) => {
                    let _ = write_json_frame_timeout(&mut stream, &ipc_err, RESPONSE_WRITE_TIMEOUT)
                        .await;
                    break;
                }
            };

        if !dispatch_incoming_frame(&mut stream, &backend, &session, &frame).await {
            return;
        }
    }
}

async fn read_frame_until_shutdown(
    stream: &mut UnixStream,
    accepting: &AtomicBool,
    shutdown: &Notify,
) -> Result<Option<Vec<u8>>, IpcError> {
    tokio::select! {
        biased;
        () = wait_for_shutdown(accepting, shutdown) => Ok(None),
        result = read_raw_frame_no_timeout(stream, MAX_FRAME_BYTES) => result,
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
    let capabilities = match backend {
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

    if obj.contains_key("command_type") {
        return match decode_strict_with_v1_check::<CommandEnvelope>(frame) {
            Ok(cmd) => match backend {
                SocketBackend::Sqlite(state) => {
                    !handle_command_frame(stream, state, session, cmd).await
                }
                #[cfg(all(test, feature = "mysql"))]
                SocketBackend::MySql(state) => {
                    handle_mysql_command(stream, state, session, &cmd).await
                }
            },
            Err(ipc_err) => write_json_frame_timeout(stream, &ipc_err, RESPONSE_WRITE_TIMEOUT)
                .await
                .is_ok(),
        };
    }

    if obj.contains_key("query_type") {
        return match decode_strict_with_v1_check::<QueryEnvelope>(frame) {
            Ok(query) => handle_query_frame(stream, backend, session, query)
                .await
                .is_ok(),
            Err(ipc_err) => write_json_frame_timeout(stream, &ipc_err, RESPONSE_WRITE_TIMEOUT)
                .await
                .is_ok(),
        };
    }

    if obj.contains_key("after_sequence") && obj.contains_key("stream_id") {
        handle_subscribe_frame(stream, backend, session, text).await;
        return false;
    }

    let ipc = IpcError::new(
        ErrorCode::InvalidArgument,
        None,
        "Enveloppe IPC non reconnue (attendu command_type, query_type ou SubscribeEventsRequest)",
        RetryClass::Never,
    );
    write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT)
        .await
        .is_ok()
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
        let _ = write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
        return;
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
    if let Err(ipc) = authorize_query(session, &query) {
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
                dispatch_query(state, session, query).await
            }
        }
        #[cfg(all(test, feature = "mysql"))]
        SocketBackend::MySql(state) => query_mysql_projects(state, session, query).await,
    };
    match reply {
        Ok(resp) => write_json_frame_timeout(stream, &resp, RESPONSE_WRITE_TIMEOUT).await,
        Err(ipc) => write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await,
    }
}

async fn dispatch_query(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    if !query.payload.is_empty()
        && matches!(
            query.query_type.as_str(),
            "GetDaemonStatus" | "GetHealth" | "GetStateSnapshot"
        )
    {
        return Err(IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "Payload de requête invalide",
            RetryClass::Never,
        ));
    }
    match query.query_type.as_str() {
        "GetDaemonStatus" => query_daemon_status(state, session, query.request_id).await,
        "GetHealth" => query_health(state, query.request_id).await,
        "GetStateSnapshot" => query_state_snapshot(state, session, query).await,
        "GetCommandReceipt" => query_command_receipt(state, session, query).await,
        "GetDiscoveryReceipt" => {
            crate::discovery_receipt_service::get(Arc::clone(&state.store), session, query).await
        }
        "ReadArtifact" => {
            crate::discovery_receipt_service::read(Arc::clone(&state.store), session, query).await
        }
        "GetAgent" => query_agent(state, session, query).await,
        "GetInvocation" => query_invocation(state, session, query).await,
        "GetRun" => query_workflow_run(state, session, query).await,
        "ListRuns" => query_run_list(state, session, query).await,
        "GetWorkflowDraft" => query_workflow_draft(state, session, query).await,
        "GetWorkflowValidation" => query_workflow_validation(state, session, query).await,
        "GetBackupManifest" => query_backup_manifest(state, session, query).await,
        "ReadTerminalLog" => crate::terminal_service::read_log(state, session, query).await,
        "GetProviderProfile" => {
            crate::provider_profile_validation_service::query(
                Arc::clone(&state.store),
                session.clone(),
                query,
            )
            .await
        }
        "ListProviderProfiles" => {
            crate::provider_profile_validation_service::list(
                Arc::clone(&state.store),
                session,
                query,
            )
            .await
        }
        "ListProjects" | "GetProject" | "ReadSettings" | "ReadPolicySummary"
        | "ReadGuardHealth" | "InspectRecovery" => query_m1_projection(state, session, query).await,
        "ListWorktrees" => crate::worktree_inventory::query(state, session, query).await,
        other => Err(IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            format!("Type de requête non supporté : '{other}'"),
            RetryClass::Never,
        )),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentQuery {
    agent_id: unleash_domain::AgentId,
}

async fn query_agent(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let payload: AgentQuery =
        serde_json::from_value(Value::Object(query.payload)).map_err(|_| invalid_projection())?;
    let store = Arc::clone(&state.store);
    let project_id = query.project_id;
    let allowed = session.allowed_projects.clone();
    let projection = tokio::task::spawn_blocking(move || {
        store.get_agent_snapshot(payload.agent_id, project_id, allowed.as_ref())
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture de l’agent interrompue", None))?
    .map_err(|error| store_error_to_ipc_error(&error, None))?;
    let (result, cursor) = projection_response(projection)?;
    Ok(QueryResponse {
        request_id: query.request_id,
        watermark: Some(cursor),
        result,
    })
}

async fn query_workflow_run(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let project = query.project_id.ok_or_else(invalid_projection)?;
    let payload: unleash_protocol::GetRunPayload =
        serde_json::from_value(Value::Object(query.payload)).map_err(|_| invalid_projection())?;
    let store = Arc::clone(&state.store);
    let allowed = session.allowed_projects.clone();
    let projection = tokio::task::spawn_blocking(move || {
        store.get_run_snapshot(payload.run_id, project, allowed.as_ref())
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture du run interrompue", None))?
    .map_err(|error| store_error_to_ipc_error(&error, None))?;
    let (result, cursor) = projection_response(projection)?;
    Ok(QueryResponse {
        request_id: query.request_id,
        watermark: Some(cursor),
        result,
    })
}

async fn query_run_list(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    // Le contrat exige l'UUID non nul du projet : une liste n'a jamais de portée implicite.
    let project = query.project_id.ok_or_else(invalid_projection)?;
    if project.as_uuid().is_nil() {
        return Err(invalid_projection());
    }
    let payload: unleash_protocol::ListRunsPayload =
        serde_json::from_value(Value::Object(query.payload)).map_err(|_| invalid_projection())?;
    let store = Arc::clone(&state.store);
    let allowed = session.allowed_projects.clone();
    let projection = tokio::task::spawn_blocking(move || {
        store.list_runs_snapshot(&payload, project, allowed.as_ref())
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture de la liste des runs interrompue", None))?
    .map_err(|error| store_error_to_ipc_error(&error, None))?;
    let (result, cursor) = projection_response(projection)?;
    Ok(QueryResponse {
        request_id: query.request_id,
        watermark: Some(cursor),
        result,
    })
}

async fn query_workflow_draft(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    // Le brouillon est propre au projet : il n'est lu que dans le projet de l'enveloppe.
    let project = query.project_id.ok_or_else(invalid_projection)?;
    let payload: unleash_protocol::GetWorkflowDraftPayload =
        serde_json::from_value(Value::Object(query.payload)).map_err(|_| invalid_projection())?;
    let store = Arc::clone(&state.store);
    let allowed = session.allowed_projects.clone();
    let projection = tokio::task::spawn_blocking(move || {
        store.get_workflow_draft_snapshot(payload.draft_id, project, allowed.as_ref())
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture du brouillon interrompue", None))?
    .map_err(|error| store_error_to_ipc_error(&error, None))?;
    let (result, cursor) = projection_response(projection)?;
    Ok(QueryResponse {
        request_id: query.request_id,
        watermark: Some(cursor),
        result,
    })
}

async fn query_workflow_validation(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let project = query.project_id.ok_or_else(invalid_projection)?;
    let payload: unleash_protocol::GetWorkflowValidationPayload =
        serde_json::from_value(Value::Object(query.payload)).map_err(|_| invalid_projection())?;
    let store = Arc::clone(&state.store);
    let allowed = session.allowed_projects.clone();
    let projection = tokio::task::spawn_blocking(move || {
        store.get_workflow_validation_snapshot(
            payload.validation_report_id,
            project,
            allowed.as_ref(),
        )
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture du rapport de validation interrompue", None))?
    .map_err(|error| store_error_to_ipc_error(&error, None))?;
    let (result, cursor) = projection_response(projection)?;
    Ok(QueryResponse {
        request_id: query.request_id,
        watermark: Some(cursor),
        result,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InvocationQuery {
    invocation_id: unleash_domain::InvocationId,
    #[serde(default)]
    after_attempt_ordinal: i64,
    #[serde(default = "default_invocation_attempt_limit")]
    limit: u16,
}

const fn default_invocation_attempt_limit() -> u16 {
    50
}

async fn query_invocation(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let args: InvocationQuery =
        serde_json::from_value(Value::Object(query.payload)).map_err(|_| invalid_projection())?;
    let store = Arc::clone(&state.store);
    let project_id = query.project_id;
    let allowed = session.allowed_projects.clone();
    let projection = tokio::task::spawn_blocking(move || {
        store.get_invocation_snapshot(
            args.invocation_id,
            project_id,
            allowed.as_ref(),
            args.after_attempt_ordinal,
            args.limit,
        )
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture de l’invocation interrompue", None))?
    .map_err(|error| store_error_to_ipc_error(&error, None))?;
    let (result, cursor) = projection_response(projection)?;
    Ok(QueryResponse {
        request_id: query.request_id,
        watermark: Some(cursor),
        result,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BackupManifestQuery {
    backup_id: unleash_domain::BackupId,
}

async fn query_backup_manifest(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    if session.allowed_projects.is_some() {
        return Err(IpcError::from_reason(
            ReasonCode::AccessDenied,
            "Projection globale hors du périmètre autorisé",
        ));
    }
    let input: BackupManifestQuery =
        serde_json::from_value(Value::Object(query.payload)).map_err(|_| invalid_projection())?;
    if query.project_id.is_some() || input.backup_id.as_uuid().is_nil() {
        return Err(invalid_projection());
    }
    let store = Arc::clone(&state.store);
    let snapshot =
        tokio::task::spawn_blocking(move || store.inspect_backup_request_snapshot(input.backup_id))
            .await
            .map_err(|_| internal_ipc_error("Lecture de sauvegarde interrompue", None))?
            .map_err(|error| store_error_to_ipc_error(&error, None))?;
    let record = snapshot.value.ok_or_else(|| {
        IpcError::new(
            ErrorCode::NotFoundOrHidden,
            None,
            "Sauvegarde introuvable ou masquée",
            RetryClass::Never,
        )
    })?;
    Ok(QueryResponse {
        request_id: query.request_id,
        watermark: Some(snapshot.cursor),
        result: json!({
            "backup_id": record.backup_id,
            "authority_generation": record.authority_generation,
            "lineage_status": if record.authority_generation == state.authority_generation { "current" } else { "historical" },
            "state": record.state,
            "action_state": record.action_state,
            "blocked_reason": record.block_reason,
            "manifest": record.manifest,
            "manifest_digest": record.manifest_digest,
        }),
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsQueryPayload {
    scope_kind: unleash_store::SettingsScopeKind,
    scope_id: String,
}

fn projection_response<T: Serialize>(
    projection: unleash_store::SnapshotProjection<T>,
) -> Result<(Value, EventCursor), IpcError> {
    let value = serde_json::to_value(projection.value)
        .map_err(|_| internal_ipc_error("Sérialisation de projection impossible", None))?;
    Ok((value, projection.cursor))
}

fn project_list_response(
    mut snapshot: unleash_store::SnapshotProjection<Vec<unleash_store::ProjectRecord>>,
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
        validate_command_mode(mode, cmd)?;
        let _permit = state
            .in_flight_mutations
            .try_acquire()
            .map_err(|_| mutation_backpressure(cmd.command_id))?;
        let prepared = prepare_create_project(session, cmd.clone())?;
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
        let (payload, discovery) = parse_receipt_query(session, query.payload)?;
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
        return receipt_inspection_response(query.request_id, command, outcome);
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

fn invalid_projection() -> IpcError {
    IpcError::new(
        ErrorCode::InvalidArgument,
        None,
        "Paramètres de projection invalides",
        RetryClass::Never,
    )
}

fn retain_unverified_guard_health(guard: &mut unleash_store::GuardConfigRecord) {
    guard.health_status = unleash_store::GuardHealthStatus::Unknown;
    guard.negotiated_version = None;
    guard.capabilities.clear();
    guard.last_health_check_ms = None;
    if guard.guard_mapping_profile != "none_accepted" {
        guard.guard_mapping_profile = String::from("unverified");
    }
}

fn read_guard_health(store: &UnleashStore) -> Result<(Value, EventCursor), IpcError> {
    let snapshot = store
        .read_policy_summary_snapshot(None)
        .map_err(|e| store_error_to_ipc_error(&e, None))?;
    let value = snapshot.value.guard_config.map(|mut guard| {
        retain_unverified_guard_health(&mut guard);
        json!({
            "guard_mode": guard.guard_mode, "guard_mapping_profile": guard.guard_mapping_profile,
            "health_status": "unknown", "negotiated_version": null,
            "capabilities": [], "last_health_check_ms": null,
        })
    });
    projection_response(unleash_store::SnapshotProjection {
        value,
        cursor: snapshot.cursor,
    })
}

fn parse_settings_query(
    query: &QueryEnvelope,
    restricted: bool,
) -> Result<SettingsQueryPayload, IpcError> {
    let parsed: SettingsQueryPayload = serde_json::from_value(Value::Object(query.payload.clone()))
        .map_err(|_| invalid_projection())?;
    match parsed.scope_kind {
        unleash_store::SettingsScopeKind::Project
            if query
                .project_id
                .is_some_and(|p| p.to_string() == parsed.scope_id) => {}
        unleash_store::SettingsScopeKind::User
            if query.project_id.is_none() && parsed.scope_id == "default" =>
        {
            if restricted {
                return Err(IpcError::from_reason(
                    ReasonCode::AccessDenied,
                    "Projection hors du périmètre autorisé",
                ));
            }
        }
        _ => return Err(invalid_projection()),
    }
    Ok(parsed)
}

async fn query_m1_projection(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let invalid = invalid_projection;
    let denied = || {
        IpcError::from_reason(
            ReasonCode::AccessDenied,
            "Projection hors du périmètre autorisé",
        )
    };
    let name = query.query_type.clone();
    let project_id = query.project_id;
    let allowed = session.allowed_projects.clone();
    let settings = if name == "ReadSettings" {
        Some(parse_settings_query(&query, allowed.is_some())?)
    } else {
        if !query.payload.is_empty() {
            return Err(invalid());
        }
        if name == "GetProject" && project_id.is_none() {
            return Err(invalid());
        }
        if matches!(name.as_str(), "InspectRecovery" | "ReadGuardHealth") && project_id.is_some() {
            return Err(invalid());
        }
        // Ces rapports contiennent des données globales non filtrables par projet.
        if allowed.is_some()
            && matches!(
                name.as_str(),
                "ReadPolicySummary" | "ReadGuardHealth" | "InspectRecovery"
            )
        {
            return Err(denied());
        }
        None
    };
    let store = Arc::clone(&state.store);
    let (value, cursor) =
        tokio::task::spawn_blocking(move || -> Result<(Value, EventCursor), IpcError> {
            let map_error = |e: StoreError| store_error_to_ipc_error(&e, None);
            match name.as_str() {
                "ListProjects" => project_list_response(
                    store.list_projects_snapshot().map_err(map_error)?,
                    project_id,
                    allowed.as_ref(),
                ),
                "GetProject" => projection_response(
                    store
                        .get_project_snapshot(project_id.ok_or_else(invalid)?)
                        .map_err(map_error)?,
                ),
                "ReadSettings" => {
                    let settings = settings.ok_or_else(invalid)?;
                    projection_response(
                        store
                            .read_settings_snapshot(settings.scope_kind, &settings.scope_id)
                            .map_err(map_error)?,
                    )
                }
                "ReadPolicySummary" => {
                    let mut snapshot = store
                        .read_policy_summary_snapshot(project_id)
                        .map_err(map_error)?;
                    if let Some(guard) = &mut snapshot.value.guard_config {
                        retain_unverified_guard_health(guard);
                    }
                    projection_response(snapshot)
                }
                "ReadGuardHealth" => read_guard_health(&store),
                "InspectRecovery" => {
                    projection_response(store.inspect_recovery_snapshot().map_err(map_error)?)
                }
                _ => Err(invalid()),
            }
        })
        .await
        .map_err(|_| internal_ipc_error("Lecture de projection interrompue", None))??;
    Ok(QueryResponse {
        request_id: query.request_id,
        watermark: Some(cursor),
        result: value,
    })
}

async fn query_daemon_status(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    request_id: unleash_domain::RequestId,
) -> Result<QueryResponse, IpcError> {
    if !session.capabilities.contains(&Capability::Administer) {
        return Ok(QueryResponse {
            request_id,
            watermark: None,
            result: json!({"mode": state.current_mode().to_string()}),
        });
    }
    let store = Arc::clone(&state.store);
    let mode_mem = state.current_mode();
    let (daemon_row, watermark, dead_letters) = tokio::task::spawn_blocking(move || {
        let dl = store.list_dead_letters()?;
        let snap = store.read_snapshot(|conn, _ctx| {
            let row = read_daemon_row_conn(conn)?;
            let wm = read_watermark_conn(conn, row.stream_id)?;
            Ok((row, wm))
        })?;
        Ok::<_, StoreError>((snap.0, snap.1, dl))
    })
    .await
    .map_err(|e| internal_ipc_error(&format!("Join error GetDaemonStatus: {e}"), None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    let result = json!({
        "mode": mode_mem.to_string(),
        "persisted_mode": daemon_row.mode.to_string(),
        "authority_generation": daemon_row.authority_generation,
        "daemon_epoch": daemon_row.daemon_epoch.as_u64(),
        "daemon_instance_id": daemon_row.daemon_instance_id,
        "stream_id": daemon_row.stream_id,
        "revision": daemon_row.revision.as_u64(),
        "owner_uid": daemon_row.owner_uid,
        "started_at_ms": daemon_row.started_at_ms.as_i64(),
        "dead_letter": dead_letters,
        "dead_letter_count": dead_letters.len(),
        "watermark": watermark,
    });
    Ok(QueryResponse {
        request_id,
        watermark: Some(watermark),
        result,
    })
}

async fn query_health(
    state: &Arc<DaemonRuntimeState>,
    request_id: unleash_domain::RequestId,
) -> Result<QueryResponse, IpcError> {
    let store = Arc::clone(&state.store);
    let search_paths = state.browser_search_paths.clone();
    let mode_mem = state.current_mode();
    let (daemon_row, watermark, dead_letters, wal, sqlite_manifest, browser_runtimes) =
        tokio::task::spawn_blocking(move || {
            let dl = store.list_dead_letters()?;
            let wal = store.wal_telemetry();
            let manifest = store.runtime_manifest().clone();
            let snap = store.read_snapshot(|conn, _ctx| {
                let row = read_daemon_row_conn(conn)?;
                let wm = read_watermark_conn(conn, row.stream_id)?;
                Ok((row, wm))
            })?;
            let inventory = unleash_browser::inventory_local_runtimes(&search_paths);
            Ok::<_, StoreError>((snap.0, snap.1, dl, wal, manifest, inventory))
        })
        .await
        .map_err(|e| internal_ipc_error(&format!("Join error GetHealth: {e}"), None))?
        .map_err(|e| store_error_to_ipc_error(&e, None))?;

    let health_status = if matches!(
        mode_mem,
        DaemonMode::Degraded | DaemonMode::ReadOnlyRecovery
    ) || !dead_letters.is_empty()
    {
        "degraded"
    } else {
        "healthy"
    };
    let result = json!({
        "status": health_status,
        "mode": mode_mem.to_string(),
        "authority_generation": daemon_row.authority_generation,
        "daemon_epoch": daemon_row.daemon_epoch.as_u64(),
        "revision": daemon_row.revision.as_u64(),
        "dead_letter": dead_letters,
        "dead_letter_count": dead_letters.len(),
        "browser_runtimes": browser_runtimes,
        "sqlite_runtime": sqlite_manifest,
        "wal_telemetry": {
            "queue_depth": wal.queue_depth,
            "max_queue_depth_observed": wal.max_queue_depth_observed,
            "total_submitted": wal.total_submitted,
            "total_rejected_backpressure": wal.total_rejected_backpressure,
            "total_rejected_wal_stop": wal.total_rejected_wal_stop,
            "wal_bytes": wal.wal_bytes,
            "max_wal_bytes_observed": wal.max_wal_bytes_observed,
            "passive_checkpoints": wal.passive_checkpoints,
            "truncate_checkpoints": wal.truncate_checkpoints,
            "last_checkpoint_frames": wal.last_checkpoint_frames,
            "active_readers": wal.active_readers,
            "oldest_reader_age_ms": wal.oldest_reader_age_ms,
            "expired_readers_terminated": wal.expired_readers_terminated,
            "reader_neutralization_blocked": wal.reader_neutralization_blocked,
        },
        "watermark": watermark,
    });
    Ok(QueryResponse {
        request_id,
        watermark: Some(watermark),
        result,
    })
}

async fn query_state_snapshot(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let store = Arc::clone(&state.store);
    let proj_filter = query.project_id;
    let allowed_projects = session.allowed_projects.clone();
    let terminal_actor = session.actor_id.clone();
    let (snapshot_val, watermark) = tokio::task::spawn_blocking(move || {
        store.read_snapshot(|conn, _ctx| {
            let daemon_row = read_daemon_row_conn(conn)?;
            let wm = read_watermark_conn(conn, daemon_row.stream_id)?;
            let projects = read_projects_conn(conn, proj_filter, allowed_projects.as_ref())?;
            let missions = read_missions_conn(conn, proj_filter, allowed_projects.as_ref())?;
            let terminals = crate::terminal_service::read_terminal_metadata(
                conn,
                &terminal_actor,
                proj_filter,
                allowed_projects.as_ref(),
            )?;
            let val = json!({
                "daemon": {
                    "authority_generation": daemon_row.authority_generation,
                    "daemon_epoch": daemon_row.daemon_epoch.as_u64(),
                    "daemon_instance_id": daemon_row.daemon_instance_id,
                    "stream_id": daemon_row.stream_id,
                    "mode": daemon_row.mode.to_string(),
                    "revision": daemon_row.revision.as_u64(),
                },
                "projects": projects,
                "missions": missions,
                "terminals": terminals,
            });
            Ok((val, wm))
        })
    })
    .await
    .map_err(|e| internal_ipc_error(&format!("Join error GetStateSnapshot: {e}"), None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    Ok(QueryResponse {
        request_id: query.request_id,
        watermark: Some(watermark),
        result: snapshot_val,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReceiptQueryPayload {
    command_id: CommandId,
    #[serde(default, deserialize_with = "deserialize_result_reference")]
    result_ref: Option<String>,
}

fn deserialize_result_reference<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let reference = String::deserialize(deserializer)?;
    if reference.is_empty() || reference.len() > 128 || reference.chars().any(char::is_control) {
        return Err(serde::de::Error::custom("invalid result reference"));
    }
    Ok(Some(reference))
}

const DISCOVERY_QUERY_PREFIX: &str = "discovery-query:";

async fn query_discovery_page(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    request_id: unleash_domain::RequestId,
    project_id: Option<ProjectId>,
    command: CommandId,
    reference: &str,
) -> Result<QueryResponse, IpcError> {
    let invalid = || {
        IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "La page de découverte requiert son projet et sa référence exacte",
            RetryClass::Never,
        )
        .with_command_id(command)
    };
    let project = project_id
        .filter(|project| !project.as_uuid().is_nil())
        .ok_or_else(invalid)?;
    let query_id = reference
        .strip_prefix(DISCOVERY_QUERY_PREFIX)
        .and_then(|suffix| Uuid::parse_str(suffix).ok())
        .filter(|id| !id.is_nil() && unleash_protocol::discovery_query_result_ref(*id) == reference)
        .ok_or_else(invalid)?;

    let store = Arc::clone(&state.store);
    let actor = session.actor_id.clone();
    let snapshot = tokio::task::spawn_blocking(move || {
        store.inspect_discovery_query_result(&actor, command, query_id, project)
    })
    .await
    .map_err(|_| {
        internal_ipc_error(
            "Lecture de la page de découverte interrompue",
            Some(command),
        )
    })?
    .map_err(|error| store_error_to_ipc_error(&error, Some(command)))?;
    Ok(QueryResponse {
        request_id,
        watermark: Some(snapshot.cursor),
        result: snapshot.value,
    })
}

async fn query_terminal_acquisition_result(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    request_id: unleash_domain::RequestId,
    project_id: Option<unleash_domain::ProjectId>,
    command: CommandId,
    reference: String,
) -> Result<QueryResponse, IpcError> {
    let project = project_id.ok_or_else(|| {
        IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "Acquisition result requires its exact project",
            RetryClass::Never,
        )
    })?;
    let store = Arc::clone(&state.store);
    let actor = session.actor_id.clone();
    let snapshot = tokio::task::spawn_blocking(move || {
        store.inspect_terminal_acquisition_result(&actor, command, &reference, project)
    })
    .await
    .map_err(|_| internal_ipc_error("Acquisition result inspection task failed", Some(command)))?
    .map_err(|error| store_error_to_ipc_error(&error, Some(command)))?;
    let result = serde_json::to_value(snapshot.value).map_err(|_| {
        internal_ipc_error("Acquisition result serialization failed", Some(command))
    })?;
    Ok(QueryResponse {
        request_id,
        watermark: Some(snapshot.cursor),
        result,
    })
}

fn parse_receipt_query(
    session: &AuthenticatedSession,
    payload: Map<String, Value>,
) -> Result<(ReceiptQueryPayload, bool), IpcError> {
    let discovery = payload
        .get("result_ref")
        .and_then(Value::as_str)
        .is_some_and(|reference| reference.starts_with(DISCOVERY_QUERY_PREFIX));
    // Le project_id de la requête est déclaré par le client, pas la provenance du reçu.
    // Seule la lecture de découverte vérifie ici cette provenance et la portée du projet.
    if session.allowed_projects.is_some() && !discovery {
        return Err(IpcError::from_reason(
            ReasonCode::AccessDenied,
            "Provenance du reçu non vérifiée pour cette portée",
        ));
    }
    let parsed = serde_json::from_value(Value::Object(payload)).map_err(|_| {
        IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "Payload GetCommandReceipt invalide",
            RetryClass::Never,
        )
    })?;
    Ok((parsed, discovery))
}

async fn query_command_receipt(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let (payload, discovery) = parse_receipt_query(session, query.payload)?;
    let cmd_id = payload.command_id;
    if let Some(reference) = payload.result_ref {
        if discovery {
            return query_discovery_page(
                state,
                session,
                query.request_id,
                query.project_id,
                cmd_id,
                &reference,
            )
            .await;
        }
        if reference.starts_with(
            unleash_store::terminal_allocations::terminal_release_history::TERMINAL_RELEASE_HISTORY_PREFIX
        ) {
            let project = query.project_id.ok_or_else(|| {
                IpcError::new(ErrorCode::InvalidArgument, None,
                    "Historical release result requires its exact project", RetryClass::Never)
                    .with_command_id(cmd_id)
            })?;
            let store = Arc::clone(&state.store);
            let caller = unleash_store::CallerAuthority {
                actor_id: session.actor_id.clone(),
                role: unleash_store::CallerRole::PolicyAdmin,
            };
            let snapshot = tokio::task::spawn_blocking(move || {
                store.inspect_terminal_release_reconciliation_result(&caller, cmd_id, &reference, project)
            }).await
            .map_err(|_| internal_ipc_error("Historical release result inspection task failed", Some(cmd_id)))?
            .map_err(|error| store_error_to_ipc_error(&error, Some(cmd_id)))?;
            let result = serde_json::to_value(snapshot.value).map_err(|_| {
                internal_ipc_error("Historical release result serialization failed", Some(cmd_id))
            })?;
            return Ok(QueryResponse { request_id: query.request_id, watermark: Some(snapshot.cursor), result });
        }
        return query_terminal_acquisition_result(
            state,
            session,
            query.request_id,
            query.project_id,
            cmd_id,
            reference,
        )
        .await;
    }
    query_receipt_body(state, session, query.request_id, cmd_id).await
}

async fn query_receipt_body(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    request_id: unleash_domain::RequestId,
    cmd_id: CommandId,
) -> Result<QueryResponse, IpcError> {
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();

    let outcome =
        tokio::task::spawn_blocking(move || store.inspect_command_receipt(&actor_id, cmd_id))
            .await
            .map_err(|e| {
                internal_ipc_error(&format!("Join error GetCommandReceipt: {e}"), Some(cmd_id))
            })?
            .map_err(|e| store_error_to_ipc_error(&e, Some(cmd_id)))?;

    receipt_inspection_response(request_id, cmd_id, outcome)
}

fn receipt_inspection_response(
    request_id: unleash_domain::RequestId,
    cmd_id: CommandId,
    outcome: ReceiptInspectionOutcome,
) -> Result<QueryResponse, IpcError> {
    match outcome {
        ReceiptInspectionOutcome::Full(inspection) => {
            let result = serde_json::to_value(inspection).map_err(|e| {
                internal_ipc_error(
                    &format!("Sérialisation CommandReceiptInspection échouée : {e}"),
                    Some(cmd_id),
                )
            })?;
            Ok(QueryResponse {
                request_id,
                watermark: None,
                result,
            })
        }
        ReceiptInspectionOutcome::Tombstone {
            receipt_id,
            command_id,
            ..
        } => Err(IpcError::from_reason(
            ReasonCode::IdempotencyWindowExpired,
            format!("Réponse complète expirée et purgée en tombstone (reçu {receipt_id})"),
        )
        .with_command_id(command_id)),
    }
}

fn validate_command_mode(mode: DaemonMode, cmd: &CommandEnvelope) -> Result<(), IpcError> {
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

fn is_provider_profile_command(command: &CommandEnvelope) -> bool {
    matches!(
        command.command_type.as_str(),
        "SetProviderProfile" | "TestProviderProfile"
    )
}

fn mutation_backpressure(command: CommandId) -> IpcError {
    IpcError::from_reason(
        ReasonCode::Backpressure,
        "Nombre maximal de mutations IPC en vol atteint",
    )
    .with_command_id(command)
}

/// Retourne `true` si le hook `PostCommitAction::DropConnection` demande de couper la connexion sans réponse.
#[expect(
    clippy::too_many_lines,
    reason = "Admission, commit, réconciliation et réponse IPC ordonnés"
)]
async fn handle_command_frame(
    stream: &mut UnixStream,
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
) -> bool {
    if let Err(mut ipc) = authorize_command(session, &cmd) {
        if !audit_security_denial(state, session, &cmd, &ipc).await {
            ipc.message = String::from("Commande refusée ; audit indisponible ou indéterminé");
            tracing::warn!("Échec ou délai dépassé lors de l'audit du refus de commande");
        }
        let _ = write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
        return false;
    }

    if let Err(ipc) = validate_command_mode(state.current_mode(), &cmd) {
        let _ = write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
        return false;
    }

    // Backpressure immédiate côté serveur IPC avant attente
    let Ok(in_flight_permit) = Arc::clone(&state.in_flight_mutations).try_acquire_owned() else {
        let ipc = mutation_backpressure(cmd.command_id);
        let _ = write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
        return false;
    };

    let (outcome, num_events, mut stop_reason, mut stop_drain_timeout) = if cmd.command_type
        == "ReconcileProcess"
    {
        match crate::terminal_service::reconcile_release(state, session, cmd.clone()).await {
            Ok(outcome) => (outcome, 2, None, None),
            Err(error) => {
                let _ = write_json_frame_timeout(stream, &error, RESPONSE_WRITE_TIMEOUT).await;
                return false;
            }
        }
    } else if matches!(cmd.command_type.as_str(), "CreateAgent" | "AssignTask") {
        let event_count = if cmd.command_type == "CreateAgent" {
            1
        } else {
            2
        };
        match commit_agent_task_command(Arc::clone(&state.store), session, cmd.clone()).await {
            Ok(outcome) => (outcome, event_count, None, None),
            Err(ipc) => {
                let _ = write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
                return false;
            }
        }
    } else if matches!(cmd.command_type.as_str(), "CreateRun" | "StartRun") {
        match commit_workflow_run(Arc::clone(&state.store), session, cmd.clone()).await {
            Ok((outcome, event_count)) => (outcome, event_count, None, None),
            Err(ipc) => {
                let _ = write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
                return false;
            }
        }
    } else if cmd.command_type == "CreateWorkflowDraft"
        && cmd
            .payload
            .get("source")
            .and_then(|source| source.get("kind"))
            .and_then(Value::as_str)
            == Some("workflow_version")
    {
        match commit_workflow_draft_from_version(Arc::clone(&state.store), session, cmd.clone())
            .await
        {
            Ok(outcome) => (outcome, 0, None, None),
            Err(ipc) => {
                let _ = write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
                return false;
            }
        }
    } else if cmd.command_type == "PublishWorkflowVersion" {
        match commit_workflow_publication(Arc::clone(&state.store), session, cmd.clone()).await {
            Ok(outcome) => (outcome, 1, None, None),
            Err(ipc) => {
                let _ = write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
                return false;
            }
        }
    } else if cmd.command_type == "ValidateWorkflowDraft" {
        match crate::workflow_validation_service::commit(
            Arc::clone(&state.store),
            session.clone(),
            cmd.clone(),
        )
        .await
        {
            Ok(outcome) => (outcome, 0, None, None),
            Err(ipc) => {
                let _ = write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
                return false;
            }
        }
    } else if cmd.command_type == "RecordDiscoveryDecision" {
        match commit_discovery_decision(Arc::clone(&state.store), session, cmd.clone()).await {
            Ok(outcome) => (outcome, 1, None, None),
            Err(ipc) => {
                let _ = write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
                return false;
            }
        }
    } else if cmd.command_type == "PrepareIntegration" {
        match crate::prepare_integration_service::commit(state, session, cmd.clone()).await {
            Ok(outcome) => (outcome, 1, None, None),
            Err(ipc) => {
                let _ = write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
                return false;
            }
        }
    } else if is_provider_profile_command(&cmd) {
        let committed = if cmd.command_type == "SetProviderProfile" {
            crate::provider_profile_service::commit(
                Arc::clone(&state.store),
                session.clone(),
                cmd.clone(),
            )
            .await
        } else if matches!(
            cmd.payload.get("phase").and_then(serde_json::Value::as_str),
            Some("connect" | "inventory")
        ) {
            crate::provider_probe_connect_service::commit(state, session.clone(), cmd.clone()).await
        } else {
            crate::provider_profile_validation_service::commit(
                Arc::clone(&state.store),
                session.clone(),
                cmd.clone(),
            )
            .await
        };
        let outcome = match committed {
            Ok(outcome) => outcome,
            Err(error) => {
                let _ = write_json_frame_timeout(stream, &error, RESPONSE_WRITE_TIMEOUT).await;
                return false;
            }
        };
        (outcome, 1, None, None)
    } else {
        let mut prepared = match prepare_command_request(state, session, cmd.clone()).await {
            Ok(p) => p,
            Err(ipc) => {
                let _ = write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
                return false;
            }
        };

        if matches!(
            prepared.req.mutation,
            CommandMutation::CreateMission { .. }
                | CommandMutation::DeclareWorkIntent(_)
                | CommandMutation::RequestBackup { .. }
                | CommandMutation::PrepareTerminalAllocation { .. }
                | CommandMutation::PrepareTerminalControl { .. }
                | CommandMutation::PrepareTerminalRelease { .. }
        ) && let Err(ipc) = ensure_principal_registered(&state.store, session).await
        {
            let _ = write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
            return false;
        }

        let num_events = prepared.req.events.len();
        let store_ref = Arc::clone(&state.store);
        let req_to_commit = prepared.req;
        let outcome = match tokio::task::spawn_blocking(move || {
            if req_to_commit.envelope.command_type == "AssignMission"
                && req_to_commit
                    .envelope
                    .payload
                    .get("scopes")
                    .is_some_and(|value| !value.is_null())
            {
                store_ref.commit_scoped_mission(req_to_commit)
            } else {
                store_ref.commit_command(req_to_commit)
            }
        })
        .await
        {
            Ok(Ok(o)) => o,
            Ok(Err(err)) => {
                let mut ipc = store_error_to_ipc_error(&err, Some(cmd.command_id));
                if matches!(cmd.command_type.as_str(), "PurgeHistory" | "RequestBackup")
                    && matches!(
                        err,
                        StoreError::StorageBusy(_)
                            | StoreError::StorageFull(_)
                            | StoreError::StorageUnavailable(_)
                            | StoreError::StorageCorrupt(_)
                            | StoreError::Io(_)
                            | StoreError::CutpointInjected { .. }
                    )
                {
                    // Le Store peut avoir committé avant une erreur de finalisation physique.
                    // La recherche ci-dessous ne change pas la réponse en succès.
                    publish_existing_receipt_cursor(state, session, cmd.command_id).await;
                    if cmd.command_type == "RequestBackup" {
                        reconcile_accepted_backup(state, session, &cmd).await;
                    }
                    ipc.retry_class = RetryClass::AfterReconciliation;
                    ipc.message = String::from(
                        "Issue de commande indéterminée ; inspecter le reçu et la récupération",
                    );
                }
                let _ = write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
                return false;
            }
            Err(join_err) => {
                let ipc = internal_ipc_error(
                    &format!("Join error commit_command: {join_err}"),
                    Some(cmd.command_id),
                );
                let _ = write_json_frame_timeout(stream, &ipc, RESPONSE_WRITE_TIMEOUT).await;
                return false;
            }
        };
        (
            outcome,
            num_events,
            prepared.stop_reason.take(),
            prepared.stop_drain_timeout.take(),
        )
    };

    let (receipt, newly_committed) = match outcome {
        CommitOutcome::Committed(r) => (r, true),
        CommitOutcome::IdempotentReplay(r) => (r, false),
    };

    // A replay can renew an expired or interrupted observation of the same queued invocation.
    // The observation is registered before publication: the scheduler turn woken by
    // `InvocationQueued` then leaves this invocation to its own observer.
    let observes_assignment =
        cmd.command_type == "AssignTask" && receipt.state == ReceiptState::Accepted;
    let permit = Arc::new(in_flight_permit);
    let mut background_reply_permit = None;
    if observes_assignment {
        background_reply_permit = Some(Arc::clone(&permit));
        let invocation = receipt
            .result_ref
            .as_deref()
            .and_then(|reference| reference.strip_prefix("invocation:"))
            .and_then(|id| id.parse().ok());
        if invocation.is_none() {
            tracing::warn!(
                command_id = %receipt.command_id,
                "Référence d'invocation absente du reçu d'affectation"
            );
        }
        if let Some(invocation) = invocation {
            state.start_invocation_eligibility_observation(invocation, Arc::clone(&permit));
        }
    }

    if newly_committed || is_provider_profile_command(&cmd) {
        publish_committed_events_for_command(state, &receipt, num_events).await;
    }

    // On a replay the Store checks whether this generation is still waiting for placement.
    let starts_generation = cmd.command_type == "TestProviderProfile"
        && cmd.payload.get("phase").and_then(Value::as_str) == Some("generation_probe")
        && receipt.state == ReceiptState::Accepted;
    if starts_generation {
        crate::provider_probe_generation_service::start(state, session, &cmd, Arc::clone(&permit));
        background_reply_permit = Some(Arc::clone(&permit));
    }
    let _background_reply_permit = background_reply_permit;

    if cmd.command_type == "RequestBackup" {
        crate::backup_service::start(state, unleash_domain::BackupId::from_uuid(cmd.aggregate_id));
    }
    if cmd.command_type == "AcquireTerminal" {
        if cmd.payload.contains_key("terminal_id") {
            if newly_committed {
                crate::terminal_service::start_registered(
                    state,
                    session.actor_id.clone(),
                    cmd.command_id,
                );
            }
        } else {
            crate::terminal_service::start(
                state,
                unleash_domain::TerminalId::from_uuid(cmd.aggregate_id),
            );
        }
    }

    if newly_committed && cmd.command_type == "ReleaseTerminal" {
        crate::terminal_service::start_release(state, session.actor_id.clone(), cmd.command_id);
    }

    if newly_committed
        && cmd.command_type == "SendTerminalInput"
        && let Ok(input) = crate::terminal_service::decode_input(&cmd)
    {
        crate::terminal_service::start_input(
            state,
            session.actor_id.clone(),
            cmd.command_id,
            input,
        );
    }

    if newly_committed && cmd.command_type == "ResizeTerminal" {
        crate::terminal_service::start_resize(state, session.actor_id.clone(), cmd.command_id);
    }

    if newly_committed && let Some(stop_reason) = stop_reason.take() {
        state.mark_draining();
        let _ = state.stop_tx.try_send(StopRequest {
            reason: stop_reason,
            drain_timeout_override: stop_drain_timeout.take(),
            ack: None,
        });
    }

    if let Some(ref hook) = state.post_commit_hook
        && hook.after_commit(&cmd) == PostCommitAction::DropConnection
    {
        return true;
    }

    let _ = write_json_frame_timeout(stream, &receipt, RESPONSE_WRITE_TIMEOUT).await;
    false
}

async fn commit_agent_task_command(
    store: Arc<UnleashStore>,
    session: &AuthenticatedSession,
    command: CommandEnvelope,
) -> Result<CommitOutcome, IpcError> {
    let id = command.command_id;
    let authority = CallerAuthority {
        actor_id: session.actor_id.clone(),
        role: CallerRole::HumanOperator,
    };
    tokio::task::spawn_blocking(move || {
        if command.command_type == "CreateAgent" {
            store.create_agent_from_task(command, authority)
        } else {
            store.assign_published_task(command, authority)
        }
    })
    .await
    .map_err(|error| {
        internal_ipc_error(&format!("Join error agent task command: {error}"), Some(id))
    })?
    .map_err(|error| store_error_to_ipc_error(&error, Some(id)))
}

async fn commit_workflow_run(
    store: Arc<UnleashStore>,
    session: &AuthenticatedSession,
    command: CommandEnvelope,
) -> Result<(CommitOutcome, usize), IpcError> {
    let id = command.command_id;
    let creating = command.command_type == "CreateRun";
    if creating {
        serde_json::from_value::<unleash_protocol::CreateRunPayload>(Value::Object(
            command.payload.clone(),
        ))
        .map_err(|_| {
            IpcError::new(
                ErrorCode::InvalidArgument,
                None,
                "Payload de préparation de run invalide",
                RetryClass::Never,
            )
            .with_command_id(id)
        })?;
    }
    let caller = CallerAuthority {
        actor_id: session.actor_id.clone(),
        role: CallerRole::HumanOperator,
    };
    tokio::task::spawn_blocking(move || {
        if creating {
            store
                .create_prepared_workflow_run(command, caller)
                .map(|outcome| (outcome, 1))
        } else {
            store.start_prepared_workflow_run_with_contract(
                command,
                caller,
                evaluate_workflow_entry_contract,
            )
        }
    })
    .await
    .map_err(|error| {
        internal_ipc_error(
            &format!("Join error workflow run command: {error}"),
            Some(id),
        )
    })?
    .map_err(|error| store_error_to_ipc_error(&error, Some(id)))
}

fn evaluate_workflow_entry_contract(
    evidence: WorkflowEntryContract<'_>,
) -> Result<Vec<WorkflowEntryRulePass>, StoreError> {
    let unavailable =
        || StoreError::EvidenceUnavailable("pinned input contract unavailable".into());
    let contract_id = evidence.contract.entry_id.as_str();
    let version = evidence.contract.version;
    let rules =
        local_contract_rules(evidence.skill, contract_id, version).ok_or_else(unavailable)?;
    if !matches_local_contract_profile(
        evidence.profile,
        contract_id,
        version,
        evidence.skill,
        rules,
    )? {
        return Err(unavailable());
    }
    let input = SchemaCheck {
        schema: evidence.skill.get("input_schema").ok_or_else(unavailable)?,
        instance: evidence.inputs,
    };
    let output = SchemaCheck {
        schema: &Value::Null,
        instance: &Value::Null,
    };
    rules
        .iter()
        .filter(|rule| rule.get("phase").and_then(Value::as_str) == Some("input"))
        .map(|rule| {
            let rule_id = rule
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(unavailable)?;
            let validator = rule
                .get("validator")
                .and_then(Value::as_str)
                .ok_or_else(unavailable)?;
            let parameters = rule.get("parameters").ok_or_else(unavailable)?;
            let verdict =
                evaluate_schema_rule(validator, parameters, input, output).map_err(|error| {
                    StoreError::ContractViolation {
                        reason: match error {
                            SchemaRuleError::UnknownValidator => Some(ReasonCode::UnknownValidator),
                            SchemaRuleError::InvalidRuleParameters => {
                                Some(ReasonCode::InvalidRuleParameters)
                            }
                            SchemaRuleError::SchemaLimitExceeded => {
                                Some(ReasonCode::SchemaLimitExceeded)
                            }
                            _ => None,
                        },
                        message: format!("input rule {rule_id}: {error}"),
                    }
                })?;
            if verdict != SchemaVerdict::Pass {
                return Err(StoreError::ContractViolation {
                    reason: None,
                    message: format!("pinned input rule {rule_id} failed"),
                });
            }
            Ok(WorkflowEntryRulePass {
                rule_id: rule_id.to_owned(),
                rule_sha256: canonical_sha256(rule)?,
                validator: validator.to_owned(),
            })
        })
        .collect()
}

async fn commit_workflow_draft_from_version(
    store: Arc<UnleashStore>,
    session: &AuthenticatedSession,
    command: CommandEnvelope,
) -> Result<CommitOutcome, IpcError> {
    let id = command.command_id;
    let caller = CallerAuthority {
        actor_id: session.actor_id.clone(),
        role: CallerRole::HumanOperator,
    };
    let allowed_projects = session.allowed_projects.clone();
    tokio::task::spawn_blocking(move || {
        store.create_workflow_draft_from_version(command, caller, allowed_projects.as_ref())
    })
    .await
    .map_err(|error| {
        internal_ipc_error(
            &format!("Join error workflow draft command: {error}"),
            Some(id),
        )
    })?
    .map_err(|error| store_error_to_ipc_error(&error, Some(id)))
}

async fn commit_workflow_publication(
    store: Arc<UnleashStore>,
    session: &AuthenticatedSession,
    command: CommandEnvelope,
) -> Result<CommitOutcome, IpcError> {
    let id = command.command_id;
    let caller = CallerAuthority {
        actor_id: session.actor_id.clone(),
        role: CallerRole::HumanOperator,
    };
    let allowed_projects = session.allowed_projects.clone();
    tokio::task::spawn_blocking(move || {
        store.publish_workflow_version(command, caller, allowed_projects.as_ref())
    })
    .await
    .map_err(|error| {
        internal_ipc_error(
            &format!("Join error workflow publication: {error}"),
            Some(id),
        )
    })?
    .map_err(|error| store_error_to_ipc_error(&error, Some(id)))
}

async fn reconcile_accepted_backup(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) {
    let store = Arc::clone(&state.store);
    let actor = session.actor_id.clone();
    let command_id = cmd.command_id;
    let backup_id = unleash_domain::BackupId::from_uuid(cmd.aggregate_id);
    let generation = state.authority_generation;
    let attested = tokio::task::spawn_blocking(move || {
        let ReceiptInspectionOutcome::Full(receipt) =
            store.inspect_command_receipt(&actor, command_id).ok()?
        else {
            return None;
        };
        let record = store
            .inspect_backup_request_snapshot(backup_id)
            .ok()?
            .value?;
        Some(
            receipt.lineage_status == unleash_protocol::LineageStatus::Current
                && receipt.authority_generation == generation
                && receipt.receipt.command_id == command_id
                && receipt.receipt.aggregate_id == backup_id.as_uuid()
                && receipt.receipt.state == ReceiptState::Accepted
                && record.receipt_id == receipt.receipt.receipt_id
                && record.actor_id == actor
                && record.authority_generation == generation
                && record.state == unleash_store::BackupRequestState::Reserved,
        )
    })
    .await;
    if matches!(attested, Ok(Some(true))) {
        crate::backup_service::start(state, backup_id);
    }
}

async fn publish_existing_receipt_cursor(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    command_id: CommandId,
) {
    let store = Arc::clone(&state.store);
    let actor = session.actor_id.clone();
    if let Ok(Ok(ReceiptInspectionOutcome::Full(inspection))) =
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
    let reason = match error.code {
        ErrorCode::AuthenticationFailed => "AUTHENTICATION_FAILED",
        ErrorCode::CapabilityDenied => "OPERATION_NOT_AUTHORIZED",
        ErrorCode::ScopeDenied => "ACCESS_DENIED",
        _ => return true,
    };
    let Ok(operation) = cmd.command_type.parse::<unleash_protocol::OperationName>() else {
        return true;
    };
    if operation.kind() != unleash_protocol::OperationKind::Command {
        return true;
    }
    let Ok(digest) = unleash_protocol::canonical_sha256(&json!({
        "actor": session.actor_id.as_str(), "operation": operation.as_str(),
        "command_id": cmd.command_id, "reason": reason,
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

struct PreparedCommand {
    req: CommitCommandRequest,
    stop_reason: Option<String>,
    stop_drain_timeout: Option<Duration>,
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

async fn prepare_command_request(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
) -> Result<PreparedCommand, IpcError> {
    let cid = cmd.command_id;
    validate_known_command_payload(&cmd)?;
    match cmd.command_type.as_str() {
        "CreateProject" => prepare_create_project(session, cmd),
        "CreateWorkflowDraft" | "SaveWorkflowDraft" => prepare_manual_workflow_draft(session, cmd),
        "DeclareWorkIntent" => prepare_declare_work_intent(session, cmd),
        "DiscoverResources" => prepare_discover_resources(session, cmd),
        "ReviseProject" => prepare_revise_project(session, cmd),
        "PurgeHistory" => prepare_purge_history(session, cmd),
        "RequestBackup" => prepare_request_backup(session, cmd),
        "AcquireTerminal" => Ok(PreparedCommand {
            req: crate::terminal_service::prepare_acquisition(state, session, cmd).await?,
            stop_reason: None,
            stop_drain_timeout: None,
        }),
        "SendTerminalInput" => Ok(PreparedCommand {
            req: crate::terminal_service::prepare_input(session, cmd)?,
            stop_reason: None,
            stop_drain_timeout: None,
        }),
        "ReleaseTerminal" => Ok(PreparedCommand {
            req: crate::terminal_service::prepare_release(session, cmd)?,
            stop_reason: None,
            stop_drain_timeout: None,
        }),
        "ResizeTerminal" => Ok(PreparedCommand {
            req: crate::terminal_service::prepare_resize(session, cmd)?,
            stop_reason: None,
            stop_drain_timeout: None,
        }),
        "SetSettings" | "SetPolicy" | "ConfigureGuard" => {
            let mut prepared = prepare_admin_command(state, session, cmd.clone())?;
            if let Some(pins) = crate::terminal_service::prepare_configuration_objects(
                state,
                &session.actor_id,
                &cmd,
            )
            .await?
                && let CommandMutation::SetSettings { patch, .. }
                | CommandMutation::SetSettingsWithModelSelectionBinding { patch, .. }
                | CommandMutation::SetSettingsWithModelConfiguration { patch, .. } =
                    &mut prepared.req.mutation
            {
                patch.extra_typed.get_or_insert_with(Map::new).insert(
                    "__terminal_prepared".into(),
                    serde_json::to_value(pins).map_err(|_| {
                        internal_ipc_error("Terminal preparation serialization", Some(cid))
                    })?,
                );
            }
            Ok(prepared)
        }
        "AssignMission" => prepare_assign_mission(session, cmd),
        "PauseMission" | "ResumeMission" | "CancelMission" => {
            prepare_mission_transition_command(state, session, cmd).await
        }
        "StopDaemon" => prepare_stop_daemon(state, session, cmd),
        other => Err(IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            format!("Commande non supportée dans ce jalon : '{other}'"),
            RetryClass::Never,
        )
        .with_command_id(cid)),
    }
}

fn prepare_request_backup(
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
) -> Result<PreparedCommand, IpcError> {
    validate_request_backup_command(&cmd)?;
    let backup_id = unleash_domain::BackupId::from_uuid(cmd.aggregate_id);
    Ok(PreparedCommand {
        req: CommitCommandRequest {
            actor_id: session.actor_id.clone(),
            envelope: cmd,
            target_aggregate: AggregateKind::BackupJob,
            operation_id: None,
            receipt_state: ReceiptState::Accepted,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::RequestBackup { backup_id },
            events: Vec::new(),
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        },
        stop_reason: None,
        stop_drain_timeout: None,
    })
}

fn validate_request_backup_command(cmd: &CommandEnvelope) -> Result<(), IpcError> {
    if !cmd.payload.is_empty() || cmd.project_id.is_some() || cmd.aggregate_id.is_nil() {
        return Err(IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "Paramètres de sauvegarde invalides",
            RetryClass::Never,
        )
        .with_command_id(cmd.command_id));
    }
    if cmd.expected_revision != Revision::INITIAL {
        return Err(store_error_to_ipc_error(
            &StoreError::RevisionConflict {
                current_revision: Revision::INITIAL,
                expected_revision: cmd.expected_revision,
                command_id: Some(cmd.command_id),
            },
            Some(cmd.command_id),
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AssignMissionPayload {
    #[serde(rename = "completion_policy")]
    _completion_policy: Option<String>,
    #[serde(rename = "state")]
    _state: Option<String>,
    #[serde(rename = "goal_id")]
    _goal_id: Option<Uuid>,
    #[serde(rename = "scopes")]
    _scopes: Option<std::collections::BTreeMap<String, unleash_protocol::MissionScopeSelector>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MissionTransitionPayload {
    #[serde(rename = "reason")]
    _reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StopDaemonPayload {
    #[serde(rename = "reason")]
    _reason: Option<String>,
    #[serde(rename = "drain_timeout_ms")]
    _drain_timeout_ms: Option<u64>,
}

fn validate_known_command_payload(cmd: &CommandEnvelope) -> Result<(), IpcError> {
    let payload = Value::Object(cmd.payload.clone());
    let valid = match cmd.command_type.as_str() {
        "AssignMission" => serde_json::from_value::<AssignMissionPayload>(payload).is_ok(),
        "PauseMission" | "ResumeMission" | "CancelMission" => {
            serde_json::from_value::<MissionTransitionPayload>(payload).is_ok()
        }
        "StopDaemon" => serde_json::from_value::<StopDaemonPayload>(payload).is_ok(),
        _ => true,
    };
    if valid {
        Ok(())
    } else {
        Err(IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "Payload de commande invalide",
            RetryClass::Never,
        )
        .with_command_id(cmd.command_id))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PurgeHistoryPayload {
    scope_kind: String,
    scope_id: String,
    reason: String,
    older_than_override_ms: Option<TimestampMs>,
}

fn prepare_purge_history(
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
) -> Result<PreparedCommand, IpcError> {
    let cid = cmd.command_id;
    let invalid = || {
        IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "Périmètre ou paramètres de purge invalides",
            RetryClass::Never,
        )
        .with_command_id(cid)
    };
    let payload: PurgeHistoryPayload =
        serde_json::from_value(Value::Object(cmd.payload.clone())).map_err(|_| invalid())?;
    // Le Store courant sélectionne globalement ; ne pas présenter cette opération comme limitée à un projet.
    if payload.scope_kind != "user"
        || payload.scope_id != "default"
        || cmd.project_id.is_some()
        || cmd.aggregate_id.is_nil()
        || payload.reason.trim().is_empty()
        || payload.reason.len() > 1024
    {
        return Err(invalid());
    }
    if cmd.expected_revision != Revision::INITIAL {
        return Err(store_error_to_ipc_error(
            &StoreError::RevisionConflict {
                current_revision: Revision::INITIAL,
                expected_revision: cmd.expected_revision,
                command_id: Some(cid),
            },
            Some(cid),
        ));
    }
    let request = unleash_store::RetentionPurgeRequest {
        scope_kind: payload.scope_kind,
        scope_id: payload.scope_id,
        requested_by_actor: session.actor_id.as_str().to_owned(),
        reason: payload.reason,
        older_than_override_ms: payload.older_than_override_ms,
        is_automatic_sweep: false,
    };
    Ok(PreparedCommand {
        req: CommitCommandRequest {
            actor_id: session.actor_id.clone(),
            envelope: cmd,
            target_aggregate: AggregateKind::RetentionPurge,
            operation_id: None,
            receipt_state: ReceiptState::Accepted,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::PurgeHistory { request },
            events: Vec::new(),
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        },
        stop_reason: None,
        stop_drain_timeout: None,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetSettingsPayload {
    scope_kind: unleash_store::SettingsScopeKind,
    scope_id: String,
    patch: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetPolicyPayload {
    scope_kind: unleash_store::PolicyScopeKind,
    scope_id: String,
    isolation_mode: unleash_store::PolicyIsolationMode,
    policy_version: String,
    reason: String,
    #[serde(default)]
    provider_probe_mandate: Option<unleash_store::ProviderProbeMandateChange>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigureGuardPayload {
    config: Value,
}

fn has_only_keys(value: &Value, keys: &[&str]) -> bool {
    value
        .as_object()
        .is_some_and(|object| object.keys().all(|key| keys.contains(&key.as_str())))
}

fn strict_settings_patch(mut value: Value) -> Option<unleash_store::SettingsPatch> {
    if !has_only_keys(
        &value,
        &[
            "execution_pool",
            "retention_policy",
            "confirm_retention_shortening",
            "analyzer_paths",
            "terminal_runtime",
        ],
    ) {
        return None;
    }
    let object = value.as_object()?;
    if let Some(pool) = object.get("execution_pool").filter(|v| !v.is_null())
        && !has_only_keys(
            pool,
            &[
                "max_active_executions",
                "control_reserve_mode",
                "control_reserved_units",
                "control_burst_limit",
                "checkpoint_escalation_s",
                "project_weight",
            ],
        )
    {
        return None;
    }
    if let Some(policy) = object.get("retention_policy").filter(|v| !v.is_null())
        && !has_only_keys(
            policy,
            &[
                "policy_version",
                "command_receipts_min_days",
                "events_min_days",
                "model_payloads_days",
                "tool_terminal_logs_days",
                "browser_artifacts_days",
                "dirty_captures_days",
                "automation_data_days",
                "document_copies_days",
                "export_artifacts_days",
                "logs_telemetry_days",
                "local_backups_daily",
                "local_backups_weekly",
                "max_backup_rotation_days",
            ],
        )
    {
        return None;
    }
    // Les chemins d'analyseurs ne sont pas encore validés jusqu'au binaire/source effectif.
    if let Some(paths) = object.get("analyzer_paths").filter(|v| !v.is_null())
        && !paths.as_array().is_some_and(Vec::is_empty)
    {
        return None;
    }
    let terminal = value.as_object_mut()?.remove("terminal_runtime");
    if terminal.is_some() {
        value
            .as_object_mut()?
            .entry("confirm_retention_shortening")
            .or_insert(Value::Bool(false));
    }
    let mut patch: unleash_store::SettingsPatch = serde_json::from_value(value).ok()?;
    if let Some(raw) = terminal {
        let typed: unleash_store::terminal_allocations::TerminalRuntimeSettings =
            serde_json::from_value(raw).ok()?;
        typed.validate().ok()?;
        patch.extra_typed = Some(Map::from_iter([(
            "terminal_runtime".into(),
            serde_json::to_value(typed).ok()?,
        )]));
    }
    Some(patch)
}

fn prepare_guard_mutation(
    state: &DaemonRuntimeState,
    cmd: &CommandEnvelope,
    raw: Value,
    caller: unleash_store::CallerAuthority,
) -> Result<(AggregateKind, CommandMutation), IpcError> {
    let invalid = || {
        IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "Commande administrative invalide ou non prise en charge",
            RetryClass::Never,
        )
        .with_command_id(cmd.command_id)
    };
    let payload: ConfigureGuardPayload = serde_json::from_value(raw).map_err(|_| invalid())?;
    if cmd.project_id.is_some()
        || cmd.aggregate_id != state.authority_generation.as_uuid()
        || !has_only_keys(
            &payload.config,
            &[
                "config_id",
                "guard_mode",
                "endpoint",
                "transport",
                "secret_ref_id",
                "evaluate_timeout_ms",
                "health_check_interval_s",
                "decision_cache_max_age_s",
                "fallback_policy_ref",
                "guard_mapping_profile",
                "reason",
            ],
        )
    {
        return Err(invalid());
    }
    let config: unleash_store::GuardConfigInput =
        serde_json::from_value(payload.config).map_err(|_| invalid())?;
    if config.config_id != "default"
        || config.guard_mode != unleash_store::GuardPolicyMode::BrokerOnly
        || config.endpoint.is_some()
        || config.transport != unleash_store::GuardTransport::None
        || config.secret_ref_id.is_some()
        || config.fallback_policy_ref.is_some()
        || config.guard_mapping_profile != "none_accepted"
        || config.reason.len() > 1024
    {
        return Err(invalid());
    }
    Ok((
        AggregateKind::GuardConfig,
        CommandMutation::ConfigureGuard { config, caller },
    ))
}

fn invalid_admin_command(command_id: CommandId) -> IpcError {
    IpcError::new(
        ErrorCode::InvalidArgument,
        None,
        "Commande administrative invalide ou non prise en charge",
        RetryClass::Never,
    )
    .with_command_id(command_id)
}

fn prepare_policy_mutation(
    cmd: &CommandEnvelope,
    raw: Value,
    caller: unleash_store::CallerAuthority,
    generation: unleash_domain::AuthorityGeneration,
) -> Result<(AggregateKind, CommandMutation), IpcError> {
    let invalid = || invalid_admin_command(cmd.command_id);
    if raw
        .get("provider_probe_mandate")
        .is_some_and(Value::is_null)
    {
        return Err(invalid());
    }
    let payload: SetPolicyPayload = serde_json::from_value(raw).map_err(|_| invalid())?;
    match payload.scope_kind {
        unleash_store::PolicyScopeKind::Global
            if payload.scope_id == "global"
                && cmd.project_id.is_none()
                && cmd.aggregate_id == generation.as_uuid() => {}
        unleash_store::PolicyScopeKind::Project
            if cmd.project_id.is_some_and(|id| {
                id.to_string() == payload.scope_id && id.as_uuid() == cmd.aggregate_id
            }) => {}
        _ => return Err(invalid()),
    }
    if payload.reason.len() > 1024 || payload.policy_version.len() > 128 {
        return Err(invalid());
    }
    let mutation = if let Some(mandate) = payload.provider_probe_mandate {
        CommandMutation::SetPolicyWithProviderProbeMandate {
            scope_kind: payload.scope_kind,
            scope_id: payload.scope_id,
            isolation_mode: payload.isolation_mode,
            policy_version: payload.policy_version,
            reason: payload.reason,
            caller,
            mandate,
        }
    } else {
        CommandMutation::SetPolicy {
            scope_kind: payload.scope_kind,
            scope_id: payload.scope_id,
            isolation_mode: payload.isolation_mode,
            policy_version: payload.policy_version,
            reason: payload.reason,
            caller,
        }
    };
    Ok((AggregateKind::SecurityPolicy, mutation))
}

fn prepare_admin_command(
    state: &DaemonRuntimeState,
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
) -> Result<PreparedCommand, IpcError> {
    let invalid = || invalid_admin_command(cmd.command_id);
    let caller = unleash_store::CallerAuthority {
        actor_id: session.actor_id.clone(),
        role: unleash_store::CallerRole::PolicyAdmin,
    };
    let raw = Value::Object(cmd.payload.clone());
    let (kind, mutation) = match cmd.command_type.as_str() {
        "SetSettings" => {
            let payload: SetSettingsPayload = serde_json::from_value(raw).map_err(|_| invalid())?;
            match payload.scope_kind {
                unleash_store::SettingsScopeKind::User
                    if payload.scope_id == "default"
                        && cmd.project_id.is_none()
                        && cmd.aggregate_id == state.authority_generation.as_uuid() => {}
                unleash_store::SettingsScopeKind::Project
                    if cmd.project_id.is_some_and(|id| {
                        id.to_string() == payload.scope_id && id.as_uuid() == cmd.aggregate_id
                    }) => {}
                _ => return Err(invalid()),
            }
            let mut patch = payload.patch;
            let fields = patch.as_object_mut().ok_or_else(invalid)?;
            let binding: Option<unleash_store::ModelSelectionBindingChange> = fields
                .remove("model_selection_binding")
                .map(serde_json::from_value)
                .transpose()
                .map_err(|_| invalid())?;
            // Patch fermé (REQ-MODEL-002) : version, auteur et reçu ne viennent jamais du client.
            let policy: Option<unleash_store::ModelPolicyVersionChange> = fields
                .remove("model_policy_version")
                .map(serde_json::from_value)
                .transpose()
                .map_err(|_| invalid())?;
            if binding.is_some() || policy.is_some() {
                fields
                    .entry("confirm_retention_shortening")
                    .or_insert(Value::Bool(false));
            }
            let patch = strict_settings_patch(patch).ok_or_else(invalid)?;
            let mutation = match (binding, policy) {
                (None, None) => CommandMutation::SetSettings {
                    scope_kind: payload.scope_kind,
                    scope_id: payload.scope_id,
                    caller,
                    patch,
                },
                (binding, policy) => CommandMutation::SetSettingsWithModelConfiguration {
                    scope_kind: payload.scope_kind,
                    scope_id: payload.scope_id,
                    caller,
                    patch,
                    binding: binding.map(Box::new),
                    policy: policy.map(Box::new),
                },
            };
            (AggregateKind::Settings, mutation)
        }
        "SetPolicy" => prepare_policy_mutation(&cmd, raw, caller, state.authority_generation)?,
        "ConfigureGuard" => prepare_guard_mutation(state, &cmd, raw, caller)?,
        _ => return Err(invalid()),
    };
    Ok(PreparedCommand {
        req: CommitCommandRequest {
            actor_id: session.actor_id.clone(),
            envelope: cmd,
            target_aggregate: kind,
            operation_id: None,
            receipt_state: ReceiptState::Accepted,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation,
            events: Vec::new(),
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        },
        stop_reason: None,
        stop_drain_timeout: None,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviseProjectPayload {
    name: String,
    description: String,
    weight: i64,
    primary_root_path: Option<String>,
    sources: Vec<StrictProjectSource>,
    repositories: Vec<StrictProjectRepository>,
    settings_json: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StrictProjectSource {
    kind: String,
    path_or_uri: String,
    label: String,
    read_only: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StrictProjectRepository {
    repo_id: String,
    root_path: String,
    default_branch: Option<String>,
}

fn prepare_revise_project(
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
) -> Result<PreparedCommand, IpcError> {
    let cid = cmd.command_id;
    let invalid = || {
        IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "ReviseProject : payload ou cible invalide",
            RetryClass::Never,
        )
        .with_command_id(cid)
    };
    let project_id = cmd.project_id.ok_or_else(invalid)?;
    if project_id.as_uuid() != cmd.aggregate_id {
        return Err(invalid());
    }
    let payload: ReviseProjectPayload =
        serde_json::from_value(Value::Object(cmd.payload.clone())).map_err(|_| invalid())?;
    // Sans schéma de paramètres versionné ni validation des URI distantes, refuser ces entrées.
    if !payload.settings_json.is_empty()
        || payload
            .sources
            .iter()
            .any(|s| !matches!(s.kind.as_str(), "directory" | "git" | "local"))
    {
        return Err(invalid());
    }
    let sources = payload
        .sources
        .into_iter()
        .map(|s| unleash_store::ProjectSourceSpec {
            kind: s.kind,
            path_or_uri: s.path_or_uri,
            label: s.label,
            read_only: s.read_only,
        })
        .collect();
    let repositories = payload
        .repositories
        .into_iter()
        .map(|r| unleash_store::ProjectRepositorySpec {
            repo_id: r.repo_id,
            root_path: r.root_path,
            default_branch: r.default_branch,
        })
        .collect();
    Ok(PreparedCommand {
        req: CommitCommandRequest {
            actor_id: session.actor_id.clone(),
            envelope: cmd,
            target_aggregate: AggregateKind::Project,
            operation_id: None,
            receipt_state: ReceiptState::Accepted,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::ReviseProject {
                project_id,
                name: payload.name,
                description: payload.description,
                weight: payload.weight,
                primary_root_path: payload.primary_root_path,
                sources,
                repositories,
                settings_json: Value::Object(payload.settings_json),
            },
            events: Vec::new(),
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        },
        stop_reason: None,
        stop_drain_timeout: None,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateProjectPayload {
    name: Option<String>,
    weight: Option<i64>,
}

fn prepare_create_project(
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
) -> Result<PreparedCommand, IpcError> {
    let cid = cmd.command_id;
    let correlation_id = cmd.request_id.as_uuid();
    let project_id = match cmd.project_id {
        Some(pid) => {
            if pid.as_uuid() != cmd.aggregate_id {
                return Err(IpcError::new(
                    ErrorCode::InvalidArgument,
                    None,
                    "CreateProject : aggregate_id doit correspondre à project_id",
                    RetryClass::Never,
                )
                .with_command_id(cid));
            }
            pid
        }
        None => ProjectId::from_uuid(cmd.aggregate_id),
    };
    let payload: CreateProjectPayload = serde_json::from_value(Value::Object(cmd.payload.clone()))
        .map_err(|_| {
            IpcError::new(
                ErrorCode::InvalidArgument,
                None,
                "Payload CreateProject invalide",
                RetryClass::Never,
            )
            .with_command_id(cid)
        })?;
    let name = payload
        .name
        .unwrap_or_else(|| format!("project-{project_id}"));
    if name.trim().is_empty() {
        return Err(IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "CreateProject : name ne peut pas être vide",
            RetryClass::Never,
        )
        .with_command_id(cid));
    }
    let weight = payload.weight.unwrap_or(1);
    if !(1..=10).contains(&weight) {
        return Err(IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "CreateProject : weight doit être compris entre 1 et 10",
            RetryClass::Never,
        )
        .with_command_id(cid));
    }

    let mut ev_payload = Map::new();
    ev_payload.insert(String::from("name"), Value::String(name.clone()));
    ev_payload.insert(String::from("weight"), Value::from(weight));

    Ok(PreparedCommand {
        req: CommitCommandRequest {
            actor_id: session.actor_id.clone(),
            envelope: cmd,
            target_aggregate: AggregateKind::Project,
            operation_id: None,
            receipt_state: ReceiptState::Completed,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::CreateProject {
                project_id,
                name,
                weight,
            },
            events: vec![EventAppendSpec {
                event_type: String::from("ProjectCreated"),
                aggregate_type: AggregateKind::Project,
                aggregate_id: project_id.as_uuid(),
                aggregate_revision: Revision::new(1),
                project_id: Some(project_id),
                correlation_id,
                causation_kind: EventCausationKind::Command,
                causation_id: None,
                payload: ev_payload,
                sensitivity: Sensitivity::Project,
                outbox_destinations: Vec::new(),
            }],
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        },
        stop_reason: None,
        stop_drain_timeout: None,
    })
}

/// Retient un brouillon manuel : le texte est engagé tel quel, sans analyse ni normalisation.
fn prepare_manual_workflow_draft(
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
) -> Result<PreparedCommand, IpcError> {
    let cid = cmd.command_id;
    let invalid = |message: String| {
        IpcError::new(ErrorCode::InvalidArgument, None, message, RetryClass::Never)
            .with_command_id(cid)
    };
    let draft = unleash_domain::DraftId::from_uuid(cmd.aggregate_id);
    let project = cmd
        .project_id
        .ok_or_else(|| invalid(format!("{} requiert project_id", cmd.command_type)))?;
    if draft.as_uuid().is_nil() {
        return Err(invalid(format!(
            "{} : aggregate_id doit être l'UUID non nul du brouillon",
            cmd.command_type
        )));
    }
    let creating = cmd.command_type == "CreateWorkflowDraft";
    let payload = Value::Object(cmd.payload.clone());
    let invalid_payload = |_| invalid(format!("Payload {} invalide", cmd.command_type));
    let text = if creating {
        let payload: unleash_protocol::CreateWorkflowDraftPayload =
            serde_json::from_value(payload).map_err(invalid_payload)?;
        let unleash_protocol::WorkflowDraftSource::Text { text } = payload.source;
        text
    } else {
        if !(1..=unleash_protocol::MAX_WIRE_REVISION).contains(&cmd.expected_revision.as_u64()) {
            return Err(invalid(
                "SaveWorkflowDraft exige une révision positive dans la plage du protocole"
                    .to_owned(),
            ));
        }
        let payload: unleash_protocol::SaveWorkflowDraftPayload =
            serde_json::from_value(payload).map_err(invalid_payload)?;
        payload.text
    };
    // REQ-COMP-010 : la borne compte les octets UTF-8 du texte décodé, pas les caractères.
    if text.len() > unleash_protocol::MAX_WORKFLOW_DRAFT_BYTES {
        return Err(invalid(
            "Texte du brouillon au-delà de 1 048 576 octets UTF-8".to_owned(),
        ));
    }
    let text_utf8 = text.into_bytes();
    let mutation = if creating {
        CommandMutation::CreateWorkflowDraft {
            draft_id: draft,
            project_id: project,
            text_utf8,
        }
    } else {
        CommandMutation::SaveWorkflowDraft {
            draft_id: draft,
            project_id: project,
            text_utf8,
        }
    };
    Ok(PreparedCommand {
        req: CommitCommandRequest {
            actor_id: session.actor_id.clone(),
            envelope: cmd,
            target_aggregate: AggregateKind::WorkflowDraft,
            operation_id: None,
            receipt_state: ReceiptState::Completed,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation,
            events: Vec::new(),
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        },
        stop_reason: None,
        stop_drain_timeout: None,
    })
}

fn prepare_declare_work_intent(
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
) -> Result<PreparedCommand, IpcError> {
    let command_id = cmd.command_id;
    let invalid = || {
        IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "DeclareWorkIntent requiert un projet, un agrégat et une proposition valides",
            RetryClass::Never,
        )
        .with_command_id(command_id)
    };
    if cmd
        .project_id
        .is_none_or(|project| project.as_uuid().is_nil())
        || cmd.aggregate_id.is_nil()
    {
        return Err(invalid());
    }
    let payload: unleash_protocol::DeclareWorkIntentPayload =
        serde_json::from_value(Value::Object(cmd.payload.clone())).map_err(|_| invalid())?;
    Ok(PreparedCommand {
        req: CommitCommandRequest {
            actor_id: session.actor_id.clone(),
            envelope: cmd,
            target_aggregate: AggregateKind::DiscoveryIntent,
            operation_id: None,
            receipt_state: ReceiptState::Completed,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::DeclareWorkIntent(Box::new(payload)),
            events: Vec::new(),
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        },
        stop_reason: None,
        stop_drain_timeout: None,
    })
}

async fn commit_discovery_decision(
    store: Arc<UnleashStore>,
    session: &AuthenticatedSession,
    command: CommandEnvelope,
) -> Result<CommitOutcome, IpcError> {
    let command_id = command.command_id;
    let actor = session.actor_id.clone();
    tokio::task::spawn_blocking(move || store.record_discovery_decision(command, actor))
        .await
        .map_err(|_| {
            IpcError::new(
                ErrorCode::InternalFailure,
                None,
                "Engagement interrompu, inspecter le reçu de décision de découverte",
                RetryClass::AfterReconciliation,
            )
            .with_command_id(command_id)
        })?
        .map_err(|error| store_error_to_ipc_error(&error, Some(command_id)))
}

fn prepare_discover_resources(
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
) -> Result<PreparedCommand, IpcError> {
    let command_id = cmd.command_id;
    let invalid = || {
        IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "DiscoverResources requiert un agrégat distinct et la portée du projet de la commande",
            RetryClass::Never,
        )
        .with_command_id(command_id)
    };
    let payload: unleash_protocol::DiscoverResourcesPayload =
        serde_json::from_value(Value::Object(cmd.payload.clone())).map_err(|_| invalid())?;
    if cmd.project_id != Some(payload.scope.project_id)
        || cmd.aggregate_id.is_nil()
        || cmd.aggregate_id == payload.intent_id
    {
        return Err(invalid());
    }
    // Aucune collecte n'est conservée pour servir une page suivante : un curseur bien formé, dont
    // la forme est garantie par la charge utile fermée, désigne une collecte qui n'est plus
    // servie (REQ-KNOW-005, interfaces.md « DiscoverResources »). Le refus précède tout
    // engagement et la reprise passe par une nouvelle première page.
    if payload.opaque_cursor.is_some() {
        return Err(IpcError::from_reason(
            ReasonCode::DiscoveryCursorExpired,
            "La collecte du curseur de découverte n'est plus servie",
        )
        .with_command_id(command_id));
    }
    let result_ref = unleash_protocol::discovery_query_result_ref(cmd.aggregate_id);
    Ok(PreparedCommand {
        req: CommitCommandRequest {
            actor_id: session.actor_id.clone(),
            envelope: cmd,
            target_aggregate: AggregateKind::DiscoveryQuery,
            operation_id: None,
            receipt_state: ReceiptState::Completed,
            result_ref: Some(result_ref),
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::DiscoverResources(Box::new(payload)),
            events: Vec::new(),
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        },
        stop_reason: None,
        stop_drain_timeout: None,
    })
}

#[derive(Debug)]
struct AssignMissionFields {
    project_id: ProjectId,
    mission_id: MissionId,
    goal_id: Option<unleash_domain::GoalId>,
    completion_policy: CompletionPolicy,
    initial_state: MissionState,
}

fn parse_assign_mission_fields(cmd: &CommandEnvelope) -> Result<AssignMissionFields, IpcError> {
    let cid = cmd.command_id;
    let project_id = cmd.project_id.ok_or_else(|| {
        IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "AssignMission requiert project_id",
            RetryClass::Never,
        )
        .with_command_id(cid)
    })?;
    let completion_policy = match cmd.payload.get("completion_policy").and_then(Value::as_str) {
        None | Some("mechanical") => CompletionPolicy::Mechanical,
        Some("human") => CompletionPolicy::Human,
        Some("owner_agent") => CompletionPolicy::OwnerAgent,
        Some(_) => {
            return Err(IpcError::new(
                ErrorCode::InvalidArgument,
                None,
                "completion_policy inconnue",
                RetryClass::Never,
            )
            .with_command_id(cid));
        }
    };
    let initial_state = match cmd.payload.get("state").and_then(Value::as_str) {
        None | Some("active") => MissionState::Active,
        Some("proposed") => MissionState::Proposed,
        Some("ready") => MissionState::Ready,
        Some(_) => {
            return Err(IpcError::new(
                ErrorCode::InvalidArgument,
                None,
                "État initial de mission invalide pour AssignMission",
                RetryClass::Never,
            )
            .with_command_id(cid));
        }
    };
    let goal_id = cmd
        .payload
        .get("goal_id")
        .and_then(Value::as_str)
        .map(|s| Uuid::parse_str(s).map(unleash_domain::GoalId::from_uuid))
        .transpose()
        .map_err(|err| {
            IpcError::new(
                ErrorCode::InvalidArgument,
                None,
                format!("goal_id invalide : {err}"),
                RetryClass::Never,
            )
            .with_command_id(cid)
        })?;
    Ok(AssignMissionFields {
        project_id,
        mission_id: MissionId::from_uuid(cmd.aggregate_id),
        goal_id,
        completion_policy,
        initial_state,
    })
}

fn prepare_assign_mission(
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
) -> Result<PreparedCommand, IpcError> {
    let correlation_id = cmd.request_id.as_uuid();
    let fields = parse_assign_mission_fields(&cmd)?;
    let project_id = fields.project_id;
    let mission_id = fields.mission_id;
    let goal_id = fields.goal_id;
    let completion_policy = fields.completion_policy;
    let initial_state = fields.initial_state;

    let mut ev_payload = Map::new();
    ev_payload.insert(
        String::from("completion_policy"),
        Value::String(completion_policy.to_string()),
    );
    ev_payload.insert(
        String::from("state"),
        Value::String(initial_state.to_string()),
    );

    Ok(PreparedCommand {
        req: CommitCommandRequest {
            actor_id: session.actor_id.clone(),
            envelope: cmd,
            target_aggregate: AggregateKind::Mission,
            operation_id: None,
            receipt_state: ReceiptState::Accepted,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::CreateMission {
                mission_id,
                goal_id,
                project_id,
                owner_principal_id: Some(session.actor_ref.clone()),
                owner_agent_id: None,
                completion_policy,
                state: initial_state,
            },
            events: vec![EventAppendSpec {
                event_type: String::from("MissionAssigned"),
                aggregate_type: AggregateKind::Mission,
                aggregate_id: mission_id.as_uuid(),
                aggregate_revision: Revision::new(1),
                project_id: Some(project_id),
                correlation_id,
                causation_kind: EventCausationKind::Command,
                causation_id: None,
                payload: ev_payload,
                sensitivity: Sensitivity::Project,
                outbox_destinations: Vec::new(),
            }],
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        },
        stop_reason: None,
        stop_drain_timeout: None,
    })
}

pub(crate) fn validate_stop_drain_timeout_ms(
    payload: &Map<String, Value>,
    cid: CommandId,
) -> Result<Option<Duration>, IpcError> {
    let Some(val) = payload.get("drain_timeout_ms") else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let Some(ms) = val.as_u64() else {
        return Err(IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "StopDaemon : drain_timeout_ms doit être un entier positif ou nul en millisecondes",
            RetryClass::Never,
        )
        .with_command_id(cid));
    };
    if ms > 3_600_000 {
        return Err(IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "StopDaemon : drain_timeout_ms dépasse la borne maximale de 3600000 ms",
            RetryClass::Never,
        )
        .with_command_id(cid));
    }
    Ok(Some(Duration::from_millis(ms)))
}

fn prepare_stop_daemon(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
) -> Result<PreparedCommand, IpcError> {
    let cid = cmd.command_id;
    let correlation_id = cmd.request_id.as_uuid();
    if cmd.aggregate_id != state.authority_generation.as_uuid() {
        return Err(IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "StopDaemon requiert aggregate_id = authority_generation",
            RetryClass::Never,
        )
        .with_command_id(cid));
    }
    let drain_timeout_override = validate_stop_drain_timeout_ms(&cmd.payload, cid)?;
    let reason = cmd
        .payload
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("arrêt demandé via IPC")
        .to_owned();
    let op_id = OperationId::from_uuid(state.store.config().id_generator.new_uuid());
    let next_rev = cmd.expected_revision.next();
    let mut ev_payload = Map::new();
    ev_payload.insert(String::from("reason"), Value::String(reason.clone()));
    ev_payload.insert(
        String::from("operation_id"),
        Value::String(op_id.to_string()),
    );
    if let Some(dur) = drain_timeout_override {
        let ms = u64::try_from(dur.as_millis()).unwrap_or(u64::MAX);
        ev_payload.insert(String::from("drain_timeout_ms"), Value::from(ms));
    }

    Ok(PreparedCommand {
        req: CommitCommandRequest {
            actor_id: session.actor_id.clone(),
            envelope: cmd,
            target_aggregate: AggregateKind::Daemon,
            operation_id: Some(op_id),
            receipt_state: ReceiptState::Accepted,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::TransitionDaemonMode {
                target_mode: DaemonMode::Draining,
            },
            events: vec![EventAppendSpec {
                event_type: String::from("DaemonStopRequested"),
                aggregate_type: AggregateKind::Daemon,
                aggregate_id: state.authority_generation.as_uuid(),
                aggregate_revision: next_rev,
                project_id: None,
                correlation_id,
                causation_kind: EventCausationKind::Command,
                causation_id: None,
                payload: ev_payload,
                sensitivity: Sensitivity::Public,
                outbox_destinations: Vec::new(),
            }],
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        },
        stop_reason: Some(reason),
        stop_drain_timeout: drain_timeout_override,
    })
}

async fn prepare_mission_transition_command(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
) -> Result<PreparedCommand, IpcError> {
    let cid = cmd.command_id;
    let mission_id = MissionId::from_uuid(cmd.aggregate_id);
    let correlation_id = cmd.request_id.as_uuid();
    let (target_state, event_type) = match cmd.command_type.as_str() {
        "PauseMission" => (MissionState::Paused, "MissionPaused"),
        "ResumeMission" => (MissionState::Active, "MissionResumed"),
        "CancelMission" => (MissionState::Cancelled, "MissionCancelled"),
        other => {
            return Err(IpcError::new(
                ErrorCode::InvalidArgument,
                None,
                format!("Transition mission inconnue : '{other}'"),
                RetryClass::Never,
            )
            .with_command_id(cid));
        }
    };

    let event_project_id =
        check_mission_transition_preconditions(state, session, &cmd, mission_id, target_state)
            .await?;

    let next_rev = cmd.expected_revision.next();
    let mut ev_payload = Map::new();
    ev_payload.insert(
        String::from("target_state"),
        Value::String(target_state.to_string()),
    );
    if let Some(reason) = cmd.payload.get("reason") {
        ev_payload.insert(String::from("reason"), reason.clone());
    }

    Ok(PreparedCommand {
        req: CommitCommandRequest {
            actor_id: session.actor_id.clone(),
            envelope: cmd,
            target_aggregate: AggregateKind::Mission,
            operation_id: None,
            receipt_state: ReceiptState::Accepted,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::TransitionMission {
                mission_id,
                target_state,
            },
            events: vec![EventAppendSpec {
                event_type: String::from(event_type),
                aggregate_type: AggregateKind::Mission,
                aggregate_id: mission_id.as_uuid(),
                aggregate_revision: next_rev,
                project_id: event_project_id,
                correlation_id,
                causation_kind: EventCausationKind::Command,
                causation_id: None,
                payload: ev_payload,
                sensitivity: Sensitivity::Project,
                outbox_destinations: Vec::new(),
            }],
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        },
        stop_reason: None,
        stop_drain_timeout: None,
    })
}

async fn check_mission_transition_preconditions(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    mission_id: MissionId,
    target_state: MissionState,
) -> Result<Option<ProjectId>, IpcError> {
    // Important (`T-F001-005`) : la vérification d'authority_generation et la détection d'idempotence
    // (ou de conflit d'idempotence) doivent passer AVANT toute pré-vérification d'état mission
    // qui rejetterait un retry valide post-coupure.
    let cid = cmd.command_id;
    let store_ref = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let env_auth = cmd.authority_generation;
    let env_proj = cmd.project_id;
    let expected_rev = cmd.expected_revision;

    tokio::task::spawn_blocking(move || {
        let daemon = store_ref
            .daemon_state()
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
        if env_auth != daemon.authority_generation {
            return Ok(env_proj);
        }
        if store_ref.inspect_command_receipt(&actor_id, cid).is_ok() {
            return Ok(env_proj);
        }

        let found: Option<(String, String, i64)> = store_ref
            .read_snapshot(|conn, _ctx| {
                rusqlite::OptionalExtension::optional(conn.query_row(
                    "SELECT state, project_id, revision FROM missions WHERE mission_id = ?1",
                    [mission_id.to_string()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                ))
                .map_err(StoreError::from_rusqlite)
            })
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

        let Some((m_state_str, m_proj_str, m_rev)) = found else {
            return Err(store_error_to_ipc_error(
                &StoreError::NotFound(format!("mission {mission_id}")),
                Some(cid),
            ));
        };

        let cur_rev = Revision::new(u64::try_from(m_rev).unwrap_or(0));
        if cur_rev != expected_rev {
            return Err(store_error_to_ipc_error(
                &StoreError::RevisionConflict {
                    current_revision: cur_rev,
                    expected_revision: expected_rev,
                    command_id: Some(cid),
                },
                Some(cid),
            ));
        }

        let m_proj_uuid = Uuid::parse_str(&m_proj_str).map_err(|e| {
            internal_ipc_error(
                &format!("project_id mission invalide '{m_proj_str}': {e}"),
                Some(cid),
            )
        })?;
        let mission_project_id = ProjectId::from_uuid(m_proj_uuid);
        if let Some(pid) = env_proj
            && pid != mission_project_id
        {
            return Err(IpcError::new(
                ErrorCode::InvalidArgument,
                None,
                format!("project_id {pid} incompatible avec la mission {mission_id}"),
                RetryClass::Never,
            )
            .with_command_id(cid));
        }

        let cur_state = parse_mission_state(&m_state_str)
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
        let _ = transition_mission_state(cur_state, target_state)
            .map_err(|e| domain_error_to_ipc_error(&e, Some(cid)))?;

        Ok(Some(mission_project_id))
    })
    .await
    .map_err(|e| internal_ipc_error(&format!("Join error mission precheck: {e}"), Some(cid)))?
}

async fn publish_committed_events_for_command(
    state: &Arc<DaemonRuntimeState>,
    receipt: &unleash_protocol::CommandReceipt,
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

fn parse_mission_state(s: &str) -> Result<MissionState, StoreError> {
    match s {
        "proposed" => Ok(MissionState::Proposed),
        "ready" => Ok(MissionState::Ready),
        "active" => Ok(MissionState::Active),
        "paused" => Ok(MissionState::Paused),
        "blocked" => Ok(MissionState::Blocked),
        "succeeded" => Ok(MissionState::Succeeded),
        "failed" => Ok(MissionState::Failed),
        "cancelled" => Ok(MissionState::Cancelled),
        other => Err(StoreError::InvariantViolation(format!(
            "état de mission inconnu en base : '{other}'"
        ))),
    }
}

fn read_daemon_row_conn(conn: &Connection) -> Result<unleash_store::DaemonStateRow, StoreError> {
    use unleash_domain::{DaemonMode as Dm, Revision as Rev};
    let row = conn
        .query_row(
            "SELECT owner_uid, authority_generation, daemon_epoch, daemon_instance_id, boot_identity,
                    stream_id, schema_version, mode, revision, started_at_ms
             FROM daemon_state WHERE singleton = 1",
            [],
            |r| {
                let owner_uid_i64: i64 = r.get(0)?;
                let auth_str: String = r.get(1)?;
                let epoch_i64: i64 = r.get(2)?;
                let inst_str: String = r.get(3)?;
                let boot_identity: String = r.get(4)?;
                let stream_str: String = r.get(5)?;
                let schema_version: i64 = r.get(6)?;
                let mode_str: String = r.get(7)?;
                let rev_i64: i64 = r.get(8)?;
                let started_i64: i64 = r.get(9)?;
                Ok((
                    owner_uid_i64,
                    auth_str,
                    epoch_i64,
                    inst_str,
                    boot_identity,
                    stream_str,
                    schema_version,
                    mode_str,
                    rev_i64,
                    started_i64,
                ))
            },
        )
        .map_err(StoreError::from_rusqlite)?;

    let owner_uid = u32::try_from(row.0)
        .map_err(|_| StoreError::InvariantViolation(String::from("owner_uid négatif")))?;
    let authority_generation = row.1.parse::<AuthorityGeneration>().map_err(|e| {
        StoreError::InvariantViolation(format!("authority_generation invalide : {e}"))
    })?;
    let daemon_epoch = DaemonEpoch::new(
        u64::try_from(row.2)
            .map_err(|_| StoreError::InvariantViolation(String::from("daemon_epoch invalide")))?,
    );
    let daemon_instance_id = row.3.parse::<DaemonInstanceId>().map_err(|e| {
        StoreError::InvariantViolation(format!("daemon_instance_id invalide : {e}"))
    })?;
    let stream_id = row
        .5
        .parse::<StreamId>()
        .map_err(|e| StoreError::InvariantViolation(format!("stream_id invalide : {e}")))?;
    let mode = match row.7.as_str() {
        "starting" => Dm::Starting,
        "recovering" => Dm::Recovering,
        "ready" => Dm::Ready,
        "degraded" => Dm::Degraded,
        "read_only_recovery" => Dm::ReadOnlyRecovery,
        "draining" => Dm::Draining,
        "stopped" => Dm::Stopped,
        other => {
            return Err(StoreError::InvariantViolation(format!(
                "mode daemon inconnu : '{other}'"
            )));
        }
    };
    let revision = Rev::new(u64::try_from(row.8).unwrap_or(0));
    let started_at_ms = TimestampMs::new(row.9);

    Ok(unleash_store::DaemonStateRow {
        owner_uid,
        authority_generation,
        daemon_epoch,
        daemon_instance_id,
        boot_identity: row.4,
        stream_id,
        schema_version: row.6,
        mode,
        revision,
        started_at_ms,
    })
}

fn read_watermark_conn(conn: &Connection, stream_id: StreamId) -> Result<EventCursor, StoreError> {
    let max_seq_i64: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(sequence), 0) FROM events WHERE stream_id = ?1",
            [stream_id.to_string()],
            |r| r.get(0),
        )
        .map_err(StoreError::from_rusqlite)?;
    Ok(EventCursor::new(
        stream_id,
        Sequence::new(u64::try_from(max_seq_i64).unwrap_or(0)),
    ))
}

fn read_projects_conn(
    conn: &Connection,
    project_filter: Option<ProjectId>,
    allowed_projects: Option<&std::collections::HashSet<ProjectId>>,
) -> Result<Vec<Value>, StoreError> {
    let mut stmt = conn
        .prepare(
            "SELECT project_id, name, weight, state, revision, created_at_ms
             FROM projects
             ORDER BY created_at_ms ASC, project_id ASC",
        )
        .map_err(StoreError::from_rusqlite)?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
            ))
        })
        .map_err(StoreError::from_rusqlite)?;
    let mut out = Vec::new();
    for item in rows {
        let (pid_str, name, weight, state, rev, created_at_ms) =
            item.map_err(StoreError::from_rusqlite)?;
        let pid_opt = Uuid::parse_str(&pid_str).ok().map(ProjectId::from_uuid);
        if let Some(filter) = project_filter
            && pid_opt != Some(filter)
        {
            continue;
        }
        if let Some(allowed) = allowed_projects
            && pid_opt.is_none_or(|p| !allowed.contains(&p))
        {
            continue;
        }
        out.push(json!({
            "project_id": pid_str,
            "name": name,
            "weight": weight,
            "state": state,
            "revision": rev,
            "created_at_ms": created_at_ms,
        }));
    }
    Ok(out)
}

fn read_missions_conn(
    conn: &Connection,
    project_filter: Option<ProjectId>,
    allowed_projects: Option<&std::collections::HashSet<ProjectId>>,
) -> Result<Vec<Value>, StoreError> {
    let mut stmt = conn
        .prepare(
            "SELECT mission_id, goal_id, project_id, owner_kind, completion_policy, state, revision
             FROM missions
             ORDER BY project_id ASC, mission_id ASC",
        )
        .map_err(StoreError::from_rusqlite)?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, i64>(6)?,
            ))
        })
        .map_err(StoreError::from_rusqlite)?;
    let mut out = Vec::new();
    for item in rows {
        let (mid_str, goal_id, pid_str, owner_kind, policy, state, rev) =
            item.map_err(StoreError::from_rusqlite)?;
        let pid_opt = Uuid::parse_str(&pid_str).ok().map(ProjectId::from_uuid);
        if let Some(filter) = project_filter
            && pid_opt != Some(filter)
        {
            continue;
        }
        if let Some(allowed) = allowed_projects
            && pid_opt.is_none_or(|p| !allowed.contains(&p))
        {
            continue;
        }
        out.push(json!({
            "mission_id": mid_str,
            "goal_id": goal_id,
            "project_id": pid_str,
            "owner_kind": owner_kind,
            "completion_policy": policy,
            "state": state,
            "revision": rev,
        }));
    }
    Ok(out)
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

fn internal_ipc_error(msg: &str, command_id: Option<CommandId>) -> IpcError {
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
    match tokio::time::timeout(timeout, read_raw_frame_no_timeout(stream, max_bytes)).await {
        Ok(res) => res,
        Err(_) => Err(IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "Délai expiré lors de la lecture d'une trame IPC",
            RetryClass::AfterBackoff,
        )),
    }
}

async fn read_raw_frame_no_timeout(
    stream: &mut UnixStream,
    max_bytes: usize,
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
            Ok(n) => header_read += n,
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
    use unleash_domain::RequestId;

    use super::*;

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
        assert_eq!(validate_stop_drain_timeout_ms(&p, cid).unwrap(), None);

        p.insert(String::from("drain_timeout_ms"), Value::Null);
        assert_eq!(validate_stop_drain_timeout_ms(&p, cid).unwrap(), None);

        p.insert(String::from("drain_timeout_ms"), Value::from(450));
        assert_eq!(
            validate_stop_drain_timeout_ms(&p, cid).unwrap(),
            Some(Duration::from_millis(450))
        );

        p.insert(String::from("drain_timeout_ms"), Value::from(-5));
        assert_eq!(
            validate_stop_drain_timeout_ms(&p, cid).unwrap_err().code,
            ErrorCode::InvalidArgument
        );

        p.insert(String::from("drain_timeout_ms"), Value::from(4_000_000));
        assert_eq!(
            validate_stop_drain_timeout_ms(&p, cid).unwrap_err().code,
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
            aggregate_id: Uuid::from_u128(4),
            expected_revision: Revision::INITIAL,
            command_type: String::from("AssignMission"),
            payload,
        };
        let fields = parse_assign_mission_fields(&cmd).unwrap();
        assert_eq!(fields.completion_policy, CompletionPolicy::Human);
        assert_eq!(fields.initial_state, MissionState::Ready);

        let mut bad = cmd;
        bad.payload
            .insert(String::from("state"), Value::from("unknown_state"));
        assert_eq!(
            parse_assign_mission_fields(&bad).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        bad.payload
            .insert(String::from("state"), Value::from("DO_NOT_ECHO"));
        assert!(
            !parse_assign_mission_fields(&bad)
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
}

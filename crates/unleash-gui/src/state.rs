// SPDX-License-Identifier: Apache-2.0
//! État de présentation et adaptateur IPC de l'hôte Tauri `unleash-gui`.
//!
//! `GuiAppState` ne contient aucune règle métier ni connexion `SQLite` : il adapte uniquement
//! les commandes `WebView` validées vers `unleash_client::UnleashClient`.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{Map, Value};
use tauri::ipc::Channel;
use tokio::sync::{Mutex, RwLock};
use tokio::task::JoinHandle;
use ts_rs::TS;
use unleash_client::{
    ClientConfig, ClientError, CommandCorrelationQueue, EventFollowerConfig, EventStreamReader,
    EventSyncUpdate, EventSynchronizer, IpcConnection, UnleashClient,
};
use unleash_domain::{RequestId, Revision, Sha256Digest};
use unleash_platform::KeyringPort;
use unleash_platform::keyring::OsNativeKeyring;
use unleash_protocol::{
    CommandEnvelope, CommandReceipt, ErrorCode, EventCursor, EventEnvelope,
    MAX_CLIENT_UPLOAD_BYTES, OperationKind, OperationName, ProtocolVersion, QueryEnvelope,
    QueryResponse,
};

use crate::commands::{
    GuiCommandInput, GuiQueryInput, GuiSubscribeInput, validate_webview_payload,
};
use crate::errors::GuiError;
use crate::registry::{ensure_operation_kind, validate_exposed_operation};
use crate::secret_bridge::{
    NativeSecretReader, PlatformSecretPromptReader, SecretImportSessionRegistry,
};
use crate::update_bridge::GuiUpdaterPolicy;

const MAX_CONCURRENT_EVENT_STREAMS: usize = 16;

fn should_reset_client_connection(err: &ClientError) -> bool {
    !matches!(
        err,
        ClientError::Remote(_)
            | ClientError::StaleLineageLocked { .. }
            | ClientError::AlreadyTerminal { .. }
            | ClientError::LocalIdempotencyConflict { .. }
            | ClientError::UnknownCommand { .. }
            | ClientError::UploadTooLarge { .. }
    )
}

fn is_post_dispatch_unknown_error(err: &ClientError) -> bool {
    matches!(
        err,
        ClientError::Timeout { .. }
            | ClientError::Disconnected { .. }
            | ClientError::CorrelationMismatch { .. }
            | ClientError::UnexpectedResponse { .. }
            | ClientError::Protocol(_)
            | ClientError::Io(_)
    )
}

fn prepare_command_payload(
    verified: OperationName,
    payload: &Map<String, Value>,
) -> Result<(Map<String, Value>, Option<Vec<u8>>), GuiError> {
    if payload.contains_key("actor_ref") {
        return Err(GuiError::InvalidInput {
            detail: String::from("Le champ actor_ref est interdit depuis la WebView"),
        });
    }

    let mut effective_payload = payload.clone();
    let inline_bytes = if let Some(source_val) = payload.get("source")
        && let Some(source_obj) = source_val.as_object()
        && source_obj.get("kind").and_then(Value::as_str) == Some("client_upload_inline")
    {
        if verified != OperationName::ImportAutomationData {
            return Err(GuiError::InvalidInput {
                detail: String::from(
                    "source.kind='client_upload_inline' n'est autorisé que pour ImportAutomationData",
                ),
            });
        }
        if !source_obj.keys().all(|k| k == "kind" || k == "csv_utf8") {
            return Err(GuiError::InvalidInput {
                detail: String::from(
                    "source client_upload_inline n'accepte que les champs 'kind' et 'csv_utf8'",
                ),
            });
        }
        let csv_utf8 = source_obj
            .get("csv_utf8")
            .and_then(Value::as_str)
            .ok_or_else(|| GuiError::InvalidInput {
                detail: String::from(
                    "source.csv_utf8 requis sous forme de chaîne UTF-8 pour client_upload_inline",
                ),
            })?;
        let bytes = csv_utf8.as_bytes().to_vec();
        let byte_len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if byte_len > MAX_CLIENT_UPLOAD_BYTES {
            return Err(GuiError::InvalidInput {
                detail: format!(
                    "Données CSV inline trop volumineuses ({byte_len} octets > {MAX_CLIENT_UPLOAD_BYTES})"
                ),
            });
        }
        let digest = Sha256Digest::from_bytes(&bytes);
        effective_payload.insert(
            String::from("source"),
            serde_json::json!({
                "kind": "client_upload",
                "byte_length": byte_len,
                "sha256": digest,
            }),
        );
        Some(bytes)
    } else {
        None
    };

    validate_webview_payload(&effective_payload)?;
    Ok((effective_payload, inline_bytes))
}

/// Lot borné poussé vers la `WebView` via [`tauri::ipc::Channel`].
#[derive(Debug, Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GuiStreamNotification {
    /// Snapshot initial ou consécutif à `ResyncRequired`.
    SnapshotLoaded {
        /// Watermark transactionnel du snapshot.
        watermark: EventCursor,
        /// Projection JSON retournée par le daemon.
        #[ts(type = "unknown")]
        snapshot: Value,
        /// Motif optionnel de resynchronisation.
        resync_reason: Option<String>,
    },
    /// Lot ordonné et dédupliqué d'événements.
    Events {
        /// Événements du lot.
        events: Vec<EventEnvelope>,
        /// Curseur atteint.
        cursor: EventCursor,
    },
    /// Fermeture ou perte de flux vers le daemon (sans arrêter l'application ni les brouillons).
    Disconnected {
        /// Motif borné de déconnexion du flux.
        reason: String,
    },
}

fn allocate_request_id(seq_counter: &AtomicU64) -> RequestId {
    let seq = seq_counter.fetch_add(1, Ordering::Relaxed);
    RequestId::from_u128(0x6100_0000_0000_0000_0000_0000_0000_0000_u128 | u128::from(seq))
}

fn map_sync_update(update: EventSyncUpdate) -> Result<GuiStreamNotification, GuiError> {
    match update {
        EventSyncUpdate::SnapshotLoaded {
            watermark,
            snapshot,
            resync_reason,
        } => Ok(GuiStreamNotification::SnapshotLoaded {
            watermark,
            snapshot,
            resync_reason,
        }),
        EventSyncUpdate::Events { events, cursor } => {
            Ok(GuiStreamNotification::Events { events, cursor })
        }
        _ => Err(GuiError::Tauri(String::from(
            "Variante EventSyncUpdate inattendue",
        ))),
    }
}

/// État partagé de l'hôte Tauri `unleash-gui` (présentation et adaptateur IPC uniquement).
pub struct GuiAppState {
    client_config: RwLock<Option<ClientConfig>>,
    client: Mutex<Option<UnleashClient>>,
    correlation_queue: Mutex<CommandCorrelationQueue>,
    stream_tasks: std::sync::Mutex<Vec<JoinHandle<()>>>,
    next_seq: Arc<AtomicU64>,
    secret_reader: Arc<dyn NativeSecretReader>,
    secret_keyring: Arc<dyn KeyringPort>,
    secret_prompt_lock: Arc<std::sync::Mutex<()>>,
    secret_import_sessions: Arc<std::sync::Mutex<SecretImportSessionRegistry>>,
    updater_policy: Option<GuiUpdaterPolicy>,
}

impl core::fmt::Debug for GuiAppState {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("GuiAppState")
            .field("client_config", &self.client_config)
            .field("next_seq", &self.next_seq)
            .field("secret_reader", &"[REDACTED_NATIVE_READER]")
            .field("secret_keyring", &"[REDACTED_KEYRING]")
            .field("updater_configured", &self.updater_policy.is_some())
            .finish_non_exhaustive()
    }
}

impl Drop for GuiAppState {
    fn drop(&mut self) {
        self.stop_all_streams();
    }
}

impl GuiAppState {
    /// Crée un état de présentation vierge avec ou sans configuration IPC daemon initiale.
    #[must_use]
    pub fn new(client_config: Option<ClientConfig>) -> Self {
        Self::with_correlation_queue(client_config, CommandCorrelationQueue::in_memory())
    }

    /// Crée un état de présentation avec une file de corrélation persistable injectée.
    #[must_use]
    pub fn with_correlation_queue(
        client_config: Option<ClientConfig>,
        correlation_queue: CommandCorrelationQueue,
    ) -> Self {
        let seed = current_unix_ms_nonneg();
        Self {
            client_config: RwLock::new(client_config),
            client: Mutex::new(None),
            correlation_queue: Mutex::new(correlation_queue),
            stream_tasks: std::sync::Mutex::new(Vec::new()),
            next_seq: Arc::new(AtomicU64::new(seed.saturating_mul(1024).saturating_add(1))),
            secret_reader: Arc::new(PlatformSecretPromptReader::default()),
            secret_keyring: OsNativeKeyring::detect_default(),
            secret_prompt_lock: Arc::new(std::sync::Mutex::new(())),
            secret_import_sessions: Arc::new(std::sync::Mutex::new(
                SecretImportSessionRegistry::default(),
            )),
            updater_policy: GuiUpdaterPolicy::from_compile_time_env(),
        }
    }

    /// Remplace le lecteur natif de secrets (utilisé par les tests d'intégration `BeginSecretImport`).
    #[must_use]
    pub fn with_secret_reader(mut self, reader: Arc<dyn NativeSecretReader>) -> Self {
        self.secret_reader = reader;
        self
    }

    /// Injecte le backend [`KeyringPort`] utilisé pour persister réellement les secrets importés.
    #[must_use]
    pub fn with_secret_keyring(mut self, keyring: Arc<dyn KeyringPort>) -> Self {
        self.secret_keyring = keyring;
        self
    }

    /// Épingle la politique hôte de mise à jour [`GuiUpdaterPolicy`] (`ADR-14`, `Q-16`, `EXT-DIST`).
    #[must_use]
    pub fn with_updater_policy(mut self, policy: GuiUpdaterPolicy) -> Self {
        self.updater_policy = Some(policy);
        self
    }

    /// Retourne le lecteur natif de secrets actif pour l'hôte desktop.
    #[must_use]
    pub fn secret_reader(&self) -> Arc<dyn NativeSecretReader> {
        Arc::clone(&self.secret_reader)
    }

    /// Retourne le coffre [`KeyringPort`] actif pour la persistance des secrets importés.
    #[must_use]
    pub fn secret_keyring(&self) -> Arc<dyn KeyringPort> {
        Arc::clone(&self.secret_keyring)
    }

    /// Retourne le verrou sérialisant les captures natives concurrentes sur le terminal/dialogue.
    #[must_use]
    pub fn secret_prompt_lock(&self) -> Arc<std::sync::Mutex<()>> {
        Arc::clone(&self.secret_prompt_lock)
    }

    pub(crate) fn secret_import_sessions(
        &self,
    ) -> Arc<std::sync::Mutex<SecretImportSessionRegistry>> {
        Arc::clone(&self.secret_import_sessions)
    }

    /// Lie explicitement un `import_session_id` (issu de `BeginSecretImport`) à son `secret_ref_id`
    /// et à un `purpose` attendu afin d'empêcher tout détournement ou réattribution côté `WebView`.
    ///
    /// # Errors
    /// Retourne [`GuiError::InvalidInput`] si un identifiant est invalide, si la capacité est atteinte
    /// ou si l'appel contredit une liaison existante.
    pub fn register_secret_import_binding(
        &self,
        import_session_id: impl AsRef<str>,
        secret_ref_id: impl AsRef<str>,
    ) -> Result<(), GuiError> {
        let mut guard = self
            .secret_import_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.register_binding(import_session_id.as_ref(), secret_ref_id.as_ref())
    }

    /// Lie explicitement un `import_session_id` à `secret_ref_id` et `expected_purpose`.
    ///
    /// # Errors
    /// Retourne [`GuiError::InvalidInput`] si un champ est invalide ou contredit une liaison existante.
    pub fn register_secret_import_session(
        &self,
        import_session_id: impl AsRef<str>,
        secret_ref_id: impl AsRef<str>,
        expected_purpose: impl AsRef<str>,
    ) -> Result<(), GuiError> {
        let mut guard = self
            .secret_import_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.register_begin_session(
            import_session_id.as_ref(),
            secret_ref_id.as_ref(),
            expected_purpose.as_ref(),
        )
    }

    /// Retourne la politique hôte de mise à jour épinglée si configurée (`None` = *fail-closed*).
    #[must_use]
    pub fn updater_policy(&self) -> Option<&GuiUpdaterPolicy> {
        self.updater_policy.as_ref()
    }

    fn stop_all_streams(&self) {
        if let Ok(mut guard) = self.stream_tasks.lock() {
            for handle in guard.drain(..) {
                handle.abort();
            }
        }
    }

    /// Configure (ou remplace) la configuration IPC du daemon cible.
    pub async fn set_client_config(&self, config: ClientConfig) {
        self.stop_all_streams();
        {
            let mut cfg_guard = self.client_config.write().await;
            *cfg_guard = Some(config);
        }
        let mut client_guard = self.client.lock().await;
        *client_guard = None;
    }

    fn next_request_id(&self) -> RequestId {
        allocate_request_id(&self.next_seq)
    }

    async fn ensure_connected_client<'a>(
        &'a self,
        client_guard: &'a mut Option<UnleashClient>,
    ) -> Result<&'a mut UnleashClient, GuiError> {
        if client_guard.is_none() {
            let cfg = {
                let guard = self.client_config.read().await;
                guard.clone().ok_or(GuiError::ClientNotConnected)?
            };
            let connected = UnleashClient::connect(cfg).await?;
            *client_guard = Some(connected);
        }
        client_guard.as_mut().ok_or(GuiError::ClientNotConnected)
    }

    /// Exécute une opération de lecture du catalogue exposée à la GUI via `unleash-client`.
    ///
    /// # Sûreté à l'annulation
    /// Lecture pure sans effet durable côté daemon.
    ///
    /// # Errors
    /// Retourne [`GuiError`] si l'opération est interdite, invalide ou si le client IPC échoue.
    pub async fn execute_query(
        &self,
        op: OperationName,
        input: GuiQueryInput,
    ) -> Result<QueryResponse, GuiError> {
        let verified = validate_exposed_operation(op.as_str())?;
        ensure_operation_kind(verified, OperationKind::Query)?;
        validate_webview_payload(&input.payload)?;

        let envelope = QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: self.next_request_id(),
            query_type: verified.as_str().to_owned(),
            project_id: input.project_id,
            payload: input.payload,
        };

        let mut client_guard = self.client.lock().await;
        let client = self.ensure_connected_client(&mut client_guard).await?;
        let res = client.query(&envelope).await;
        if let Err(err) = &res
            && should_reset_client_connection(err)
        {
            tracing::warn!(
                operation = verified.as_str(),
                error = %err,
                "Connexion IPC GUI réinitialisée après erreur lecture"
            );
            *client_guard = None;
        } else {
            tracing::debug!(operation = verified.as_str(), "Lecture GUI exécutée");
        }
        res.map_err(GuiError::from)
    }

    /// Soumet une commande mutante exposée via la file de corrélation de `unleash-client`.
    ///
    /// L'identité `actor_ref` est toujours laissée à `None` afin que le daemon l'extraie du pair OS.
    ///
    /// # Sûreté à l'annulation
    /// En cas d'interruption après enregistrement dans `correlation_queue`, `command_id` et
    /// `authority_generation` restent épinglés pour réconciliation.
    ///
    /// # Errors
    /// Retourne [`GuiError`] en cas de rejet de frontière, de lignée obsolète ou d'issue inconnue IPC.
    pub async fn submit_command(
        &self,
        op: OperationName,
        input: GuiCommandInput,
    ) -> Result<CommandReceipt, GuiError> {
        let verified = validate_exposed_operation(op.as_str())?;
        ensure_operation_kind(verified, OperationKind::Command)?;
        let (effective_payload, inline_upload_bytes) =
            prepare_command_payload(verified, &input.payload)?;
        let begin_import_meta =
            extract_begin_secret_import_meta(verified, &effective_payload, input.aggregate_id);

        let now_ms = i64::try_from(current_unix_ms_nonneg()).unwrap_or(i64::MAX);
        let fresh_request_id = self.next_request_id();
        let command_id = input.command_id;

        let mut client_guard = self.client.lock().await;
        let client = self.ensure_connected_client(&mut client_guard).await?;
        let envelope = CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: fresh_request_id,
            command_id,
            authority_generation: client.hello().authority_generation,
            actor_ref: None,
            project_id: input.project_id,
            aggregate_id: input.aggregate_id,
            expected_revision: Revision::new(input.expected_revision),
            command_type: verified.as_str().to_owned(),
            payload: effective_payload,
        };

        let mut queue_guard = self.correlation_queue.lock().await;
        queue_guard.enqueue(envelope, now_ms)?;
        let res = if let Some(upload_bytes) = inline_upload_bytes {
            client
                .upload_and_submit(
                    &mut queue_guard,
                    command_id,
                    fresh_request_id,
                    &upload_bytes,
                    now_ms,
                )
                .await
                .map(|(_summary, receipt)| receipt)
        } else {
            client
                .submit_correlated(&mut queue_guard, command_id, fresh_request_id, now_ms)
                .await
        };
        drop(queue_guard);

        let receipt = map_command_submit_result(verified, command_id, &mut client_guard, res)?;
        drop(client_guard);

        if let Some((session_id, target_ref, purpose_opt)) = begin_import_meta {
            self.register_begin_import_session(&session_id, &target_ref, purpose_opt)?;
        }
        Ok(receipt)
    }

    fn register_begin_import_session(
        &self,
        session_id: &str,
        target_ref: &str,
        purpose_opt: Option<String>,
    ) -> Result<(), GuiError> {
        let purpose = purpose_opt.ok_or_else(|| GuiError::InvalidInput {
            detail: String::from("BeginSecretImport : purpose manquant dans la charge utile"),
        })?;
        let mut reg = self
            .secret_import_sessions
            .lock()
            .map_err(|_| GuiError::SecretImport {
                detail: String::from("Registre des sessions d'import secrètes corrompu"),
            })?;
        reg.register_begin_session(session_id, target_ref, &purpose)
    }

    fn ensure_stream_capacity(&self) -> Result<(), GuiError> {
        let mut guard = self
            .stream_tasks
            .lock()
            .map_err(|_| GuiError::Tauri(String::from("Verrou stream_tasks corrompu")))?;
        guard.retain(|h| !h.is_finished());
        if guard.len() >= MAX_CONCURRENT_EVENT_STREAMS {
            return Err(GuiError::InvalidInput {
                detail: format!(
                    "Nombre maximal d'abonnements SubscribeEvents simultanés atteint ({MAX_CONCURRENT_EVENT_STREAMS})"
                ),
            });
        }
        Ok(())
    }

    fn record_stream_handle(&self, handle: JoinHandle<()>) {
        if let Ok(mut guard) = self.stream_tasks.lock() {
            guard.retain(|h| !h.is_finished());
            guard.push(handle);
        } else {
            handle.abort();
        }
    }

    /// Synchronise un snapshot initial + watermark puis lance une tâche continue consommant
    /// le flux `SubscribeEvents` (y compris resynchronisations `ResyncRequired`) vers le
    /// [`tauri::ipc::Channel`] jusqu'à fermeture du canal ou déconnexion.
    ///
    /// Plusieurs abonnements simultanés restent actifs indépendamment jusqu'à fermeture de leur
    /// canal ou déconnexion, et toutes les tâches sont annulées lors du [`Drop`] de [`GuiAppState`].
    ///
    /// # Sûreté à l'annulation
    /// Chaque tâche spawnée est bornée à `MAX_CONCURRENT_EVENT_STREAMS` et annulée automatiquement
    /// lors du [`Drop`] de [`GuiAppState`] ou d'un appel à [`Self::set_client_config`].
    ///
    /// # Errors
    /// Retourne [`GuiError`] si le plafond d'abonnements simultanés est atteint, si la connexion IPC
    /// ou l'envoi initial sur le canal Tauri échoue.
    pub async fn subscribe_events(
        &self,
        input: GuiSubscribeInput,
        channel: Channel<GuiStreamNotification>,
    ) -> Result<EventCursor, GuiError> {
        self.ensure_stream_capacity()?;
        let cfg = {
            let guard = self.client_config.read().await;
            guard.clone().ok_or(GuiError::ClientNotConnected)?
        };

        let follower = EventFollowerConfig {
            project_id: input.project_id,
            aggregate_id: input.aggregate_id,
            batch_limit: input.batch_limit.unwrap_or(128).clamp(1, 200),
            snapshot_query_payload: Map::new(),
        };
        let mut sync = EventSynchronizer::new(cfg.clone(), follower);
        let req_id = self.next_request_id();
        let (initial, reader, cursor) = {
            let mut client_guard = self.client.lock().await;
            let client = self.ensure_connected_client(&mut client_guard).await?;
            match sync.sync_initial(client.connection_mut(), req_id).await {
                Ok((initial, reader)) => {
                    let cursor = sync.current_cursor().ok_or(GuiError::ClientNotConnected)?;
                    (initial, reader, cursor)
                }
                Err(err) => {
                    if should_reset_client_connection(&err) {
                        *client_guard = None;
                    }
                    return Err(GuiError::from(err));
                }
            }
        };

        channel
            .send(map_sync_update(initial)?)
            .map_err(|e| GuiError::Tauri(e.to_string()))?;
        tracing::info!(
            stream_id = %cursor.stream_id,
            sequence = cursor.sequence.as_u64(),
            "Abonnement continu SubscribeEvents GUI initialisé"
        );

        let handle =
            spawn_event_stream_task(cfg, sync, reader, Arc::clone(&self.next_seq), channel);
        self.record_stream_handle(handle);
        Ok(cursor)
    }
}

fn extract_begin_secret_import_meta(
    verified: OperationName,
    effective_payload: &Map<String, Value>,
    aggregate_id: uuid::Uuid,
) -> Option<(String, String, Option<String>)> {
    if verified != OperationName::BeginSecretImport {
        return None;
    }
    let session_id = aggregate_id.to_string();
    let purpose = effective_payload
        .get("purpose")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let target_ref = effective_payload
        .get("target_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| session_id.clone(), str::to_owned);
    Some((session_id, target_ref, purpose))
}

fn map_command_submit_result(
    verified: OperationName,
    command_id: unleash_domain::CommandId,
    client_guard: &mut Option<UnleashClient>,
    res: Result<CommandReceipt, ClientError>,
) -> Result<CommandReceipt, GuiError> {
    match res {
        Ok(receipt) => {
            tracing::debug!(
                operation = verified.as_str(),
                command_id = %command_id,
                "Commande GUI transmise via file de corrélation"
            );
            Ok(receipt)
        }
        Err(err) => {
            if should_reset_client_connection(&err) {
                tracing::warn!(
                    operation = verified.as_str(),
                    command_id = %command_id,
                    error = %err,
                    "Connexion IPC GUI réinitialisée après interruption soumission"
                );
                *client_guard = None;
            }
            if is_post_dispatch_unknown_error(&err) {
                return Err(GuiError::CommandOutcomeUnknown {
                    command_id,
                    detail: err.to_string(),
                });
            }
            Err(GuiError::from(err))
        }
    }
}

fn spawn_event_stream_task(
    cfg: ClientConfig,
    mut sync: EventSynchronizer,
    mut reader: EventStreamReader,
    seq_counter: Arc<AtomicU64>,
    channel: Channel<GuiStreamNotification>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut resync_conn: Option<IpcConnection> = None;
        loop {
            if resync_conn.is_none() {
                match IpcConnection::connect(&cfg).await {
                    Ok(conn) => resync_conn = Some(conn),
                    Err(err) => {
                        tracing::warn!(error = %err, "Échec reconnexion canal resync GUI");
                        let _ = channel.send(GuiStreamNotification::Disconnected {
                            reason: err.to_string(),
                        });
                        break;
                    }
                }
            }
            let Some(q_conn) = resync_conn.as_mut() else {
                break;
            };
            match sync
                .poll_next(&mut reader, q_conn, || allocate_request_id(&seq_counter))
                .await
            {
                Ok((update, maybe_new_reader)) => {
                    if let Some(new_reader) = maybe_new_reader {
                        reader = new_reader;
                    }
                    match map_sync_update(update) {
                        Ok(notif) => {
                            if channel.send(notif).is_err() {
                                break;
                            }
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "Erreur mapping lot SubscribeEvents GUI");
                            let _ = channel.send(GuiStreamNotification::Disconnected {
                                reason: err.to_string(),
                            });
                            break;
                        }
                    }
                }
                Err(ClientError::Remote(ipc)) if ipc.code == ErrorCode::ResyncRequired => {
                    tracing::info!("ResyncRequired reçu sur le flux GUI, réouverture canal");
                    resync_conn = None;
                }
                Err(err) => {
                    tracing::warn!(error = %err, "Flux SubscribeEvents GUI interrompu");
                    let _ = channel.send(GuiStreamNotification::Disconnected {
                        reason: err.to_string(),
                    });
                    break;
                }
            }
        }
    })
}

pub(crate) fn current_unix_ms_nonneg() -> u64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    u64::try_from(millis).unwrap_or(u64::MAX)
}

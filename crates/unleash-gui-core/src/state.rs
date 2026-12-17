// SPDX-License-Identifier: Apache-2.0
//! Cœur d'état de présentation agnostique (`PresentationCore`, `ADR-27`).
//!
//! `PresentationCore` n'exécute aucune règle métier ni aucun accès `SQLite` : il adapte
//! exclusivement les requêtes, commandes corrélées et flux d'événements validés vers
//! `unleash_client::UnleashClient` et [`EventStreamSink`].

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Map;
use tokio::sync::{Mutex, RwLock, watch};
use unleash_client::{
    ClientConfig, ClientError, CommandCorrelationQueue, EventFollowerConfig, EventStreamReader,
    EventSyncUpdate, EventSynchronizer, UnleashClient,
};
use unleash_domain::{CommandId, RequestId, Revision};
use unleash_protocol::{
    CommandEnvelope, CommandReceipt, ErrorCode, EventCursor, OperationKind, OperationName,
    ProtocolVersion, QueryEnvelope, QueryResponse,
};

use crate::errors::PresentationError;
use crate::inputs::{
    BeginSecretImportMeta, GuiCommandInput, GuiQueryInput, GuiSubscribeInput,
    extract_begin_secret_import_meta, prepare_command_payload, validate_webview_payload,
};
use crate::registry::{ensure_operation_kind, validate_exposed_operation};
use crate::stream::{
    EventStreamSink, GuiStreamNotification, StreamLease, StreamLimits, StreamRegistry,
    TaskCleanupGuard,
};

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

fn allocate_request_id(seq_counter: &AtomicU64) -> RequestId {
    let seq = seq_counter.fetch_add(1, Ordering::Relaxed);
    RequestId::from_u128(0x6100_0000_0000_0000_0000_0000_0000_0000_u128 | u128::from(seq))
}

fn map_sync_update(update: EventSyncUpdate) -> Result<GuiStreamNotification, PresentationError> {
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
        _ => Err(PresentationError::Host(String::from(
            "Variante EventSyncUpdate inattendue",
        ))),
    }
}

/// Retourne l'horodatage UNIX courant en millisecondes non négatives.
#[must_use]
pub fn current_unix_ms_nonneg() -> u64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    u64::try_from(millis).unwrap_or(u64::MAX)
}

/// Cœur de présentation partagé entre l'hôte desktop `unleash-gui` et l'hôte web distant `unleash-web`.
///
/// Gère exclusivement :
/// - la validation de frontière (liste blanche des 200 opérations, absence d'`actor_ref`, 1 MiB) ;
/// - la connexion paresseuse et la réinitialisation sûre du client IPC `unleash-client` ;
/// - la file de corrélation idempotente et la remontée `CommandOutcomeUnknown` (`INV-026`) ;
/// - les abonnements multi-sessions `SubscribeEvents` bornés avec reprise `EventCursor` et `ResyncRequired`.
pub struct PresentationCore {
    client_config: RwLock<Option<ClientConfig>>,
    client: Mutex<Option<UnleashClient>>,
    operator_clients: Mutex<Vec<(String, UnleashClient)>>,
    correlation_queue: Mutex<CommandCorrelationQueue>,
    streams: StreamRegistry,
    limits: StreamLimits,
    next_seq: Arc<AtomicU64>,
}

const MAX_CACHED_OPERATOR_CLIENTS: usize = 64;

fn normalize_operator_actor(operator_actor: Option<&str>) -> Option<&str> {
    let actor = operator_actor?.trim();
    if actor.is_empty()
        || actor.len() > 108
        || actor.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let suffix = actor
        .strip_prefix("oidc:")
        .or_else(|| actor.strip_prefix("password:"))
        .or_else(|| actor.strip_prefix("otp:"))
        .or_else(|| actor.strip_prefix("proxy:"))
        .or_else(|| actor.strip_prefix("aiguard:"))?;
    (!suffix.is_empty()).then_some(actor)
}

impl core::fmt::Debug for PresentationCore {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("PresentationCore")
            .field("client_config", &self.client_config)
            .field("limits", &self.limits)
            .field("streams", &self.streams)
            .field("next_seq", &self.next_seq)
            .finish_non_exhaustive()
    }
}

impl Drop for PresentationCore {
    fn drop(&mut self) {
        self.stop_all_streams();
    }
}

impl PresentationCore {
    /// Crée un cœur de présentation configuré avec sa file de corrélation et ses plafonds de flux.
    #[must_use]
    pub fn new(
        client_config: Option<ClientConfig>,
        correlation_queue: CommandCorrelationQueue,
        limits: StreamLimits,
    ) -> Self {
        let seed = current_unix_ms_nonneg();
        Self {
            client_config: RwLock::new(client_config),
            client: Mutex::new(None),
            operator_clients: Mutex::new(Vec::new()),
            correlation_queue: Mutex::new(correlation_queue),
            streams: StreamRegistry::default(),
            limits,
            next_seq: Arc::new(AtomicU64::new(seed.saturating_mul(1024).saturating_add(1))),
        }
    }

    /// Retourne les plafonds d'abonnements simultanés configurés sur ce cœur.
    #[must_use]
    pub const fn stream_limits(&self) -> StreamLimits {
        self.limits
    }

    /// Remplace la configuration IPC du daemon cible et ferme les connexions et flux actifs.
    ///
    /// # Sûreté à l'annulation
    /// Arrête immédiatement tous les abonnements avant de mettre à jour la configuration.
    pub async fn set_client_config(&self, config: ClientConfig) {
        self.stop_all_streams();
        {
            let mut cfg_guard = self.client_config.write().await;
            *cfg_guard = Some(config);
        }
        {
            let mut client_guard = self.client.lock().await;
            *client_guard = None;
        }
        let mut op_guard = self.operator_clients.lock().await;
        op_guard.clear();
    }

    fn next_request_id(&self) -> RequestId {
        allocate_request_id(&self.next_seq)
    }

    async fn take_or_connect_operator_client(
        &self,
        operator_actor: &str,
    ) -> Result<UnleashClient, PresentationError> {
        let cached = {
            let mut guard = self.operator_clients.lock().await;
            guard
                .iter()
                .position(|(actor, _)| actor == operator_actor)
                .map(|idx| guard.remove(idx).1)
        };
        if let Some(existing) = cached {
            if !existing.is_peer_closed() {
                return Ok(existing);
            }
            tracing::info!(
                actor = %operator_actor,
                "Connexion IPC opérateur en cache fermée par le pair ; ouverture d'une connexion fraîche"
            );
        }
        let cfg = {
            let guard = self.client_config.read().await;
            guard
                .clone()
                .ok_or(PresentationError::ClientNotConnected)?
                .with_operator_actor(operator_actor)
        };
        UnleashClient::connect(cfg)
            .await
            .map_err(PresentationError::from)
    }

    async fn store_operator_client(&self, operator_actor: String, client: UnleashClient) {
        let mut guard = self.operator_clients.lock().await;
        guard.retain(|(actor, _)| actor != &operator_actor);
        if guard.len() >= MAX_CACHED_OPERATOR_CLIENTS {
            guard.remove(0);
        }
        guard.push((operator_actor, client));
    }

    async fn take_or_connect_client(
        &self,
        client_guard: &mut Option<UnleashClient>,
    ) -> Result<(UnleashClient, bool), PresentationError> {
        if let Some(existing) = client_guard.take() {
            if !existing.is_peer_closed() {
                return Ok((existing, true));
            }
            tracing::info!(
                "Connexion IPC présentation en cache fermée par le pair ; ouverture d'une connexion fraîche"
            );
        }
        let cfg = {
            let guard = self.client_config.read().await;
            guard.clone().ok_or(PresentationError::ClientNotConnected)?
        };
        let fresh = UnleashClient::connect(cfg)
            .await
            .map_err(PresentationError::from)?;
        Ok((fresh, false))
    }

    /// Exécute une opération de lecture exposée du catalogue via `unleash-client`.
    ///
    /// # Sûreté à l'annulation
    /// Lecture pure sans effet durable côté daemon. Si la future est annulée en vol, la connexion
    /// UDS potentiellement désynchronisée est immédiatement fermée (`take()`) et la requête
    /// suivante ouvre une connexion fraîche.
    ///
    /// # Errors
    /// Retourne [`PresentationError`] si l'opération est interdite, invalide ou si l'IPC échoue.
    pub async fn execute_query(
        &self,
        op: OperationName,
        input: GuiQueryInput,
    ) -> Result<QueryResponse, PresentationError> {
        self.execute_query_as_operator(op, input, None).await
    }

    /// Exécute une opération de lecture exposée en attestant optionnellement l'identité
    /// opérateur vérifiée côté serveur (`unleash-web`, `BUG-M86-01`).
    ///
    /// # Sûreté à l'annulation
    /// Identique à [`Self::execute_query`] : la connexion par opérateur est retirée du cache
    /// pendant le vol afin qu'une future annulée ferme immédiatement son socket sans corruption.
    ///
    /// # Errors
    /// Retourne [`PresentationError`] si l'opération est interdite, invalide ou si l'IPC échoue.
    pub async fn execute_query_as_operator(
        &self,
        op: OperationName,
        input: GuiQueryInput,
        operator_actor: Option<&str>,
    ) -> Result<QueryResponse, PresentationError> {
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

        if let Some(op_actor) = normalize_operator_actor(operator_actor) {
            let mut client = self.take_or_connect_operator_client(op_actor).await?;
            let mut res = client.query(&envelope).await;
            if let Err(ref err) = res
                && should_reset_client_connection(err)
            {
                tracing::info!(
                    operation = verified.as_str(),
                    actor = %op_actor,
                    error = %err,
                    "Reconnexion IPC opérateur sur lecture pure après coupure de connexion en cache"
                );
                drop(client);
                let mut fresh_client = self.take_or_connect_operator_client(op_actor).await?;
                res = fresh_client.query(&envelope).await;
                client = fresh_client;
            }
            if !res.as_ref().is_err_and(should_reset_client_connection) {
                self.store_operator_client(op_actor.to_owned(), client)
                    .await;
            }
            return res.map_err(PresentationError::from);
        }

        let mut client_guard = self.client.lock().await;
        let (mut client, was_cached) = self.take_or_connect_client(&mut client_guard).await?;
        let mut res = client.query(&envelope).await;
        if was_cached
            && let Err(ref err) = res
            && should_reset_client_connection(err)
        {
            tracing::info!(
                operation = verified.as_str(),
                error = %err,
                "Reconnexion IPC transparente sur lecture pure après coupure de connexion en cache"
            );
            drop(client);
            let (mut fresh_client, _) = self.take_or_connect_client(&mut client_guard).await?;
            res = fresh_client.query(&envelope).await;
            client = fresh_client;
        }
        match &res {
            Err(err) if should_reset_client_connection(err) => {
                tracing::warn!(
                    operation = verified.as_str(),
                    error = %err,
                    "Connexion IPC présentation réinitialisée après erreur lecture"
                );
            }
            _ => {
                *client_guard = Some(client);
                tracing::debug!(
                    operation = verified.as_str(),
                    "Lecture présentation exécutée"
                );
            }
        }
        res.map_err(PresentationError::from)
    }

    /// Exécute une sonde de santé IPC bornée (`Hello` + `GetDaemonStatus`) sur une connexion dédiée
    /// sans bloquer ni consommer la connexion principale (`AUD-UNL-020`).
    ///
    /// # Errors
    /// Retourne [`PresentationError`] si la configuration client est absente, si le daemon est
    /// injoignable, ou s'il ne répond pas avant `timeout`.
    pub async fn probe_daemon_health(&self, timeout: Duration) -> Result<(), PresentationError> {
        let mut cfg = {
            let guard = self.client_config.read().await;
            guard.clone().ok_or(PresentationError::ClientNotConnected)?
        };
        cfg.connect_timeout = timeout;
        cfg.request_timeout = timeout;
        let envelope = QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: self.next_request_id(),
            query_type: String::from("GetDaemonStatus"),
            project_id: None,
            payload: Map::new(),
        };
        let fut = async move {
            let mut client = UnleashClient::connect(cfg)
                .await
                .map_err(PresentationError::from)?;
            client
                .query(&envelope)
                .await
                .map_err(PresentationError::from)?;
            Ok(())
        };
        match tokio::time::timeout(timeout, fut).await {
            Ok(result) => result,
            Err(_) => Err(PresentationError::Host(String::from(
                "Sonde de santé daemon expirée",
            ))),
        }
    }

    /// Soumet une commande mutante exposée via la file de corrélation de `unleash-client`.
    ///
    /// L'identité `actor_ref` est toujours laissée à `None` afin que le daemon l'extraie du pair OS.
    /// Pour `BeginSecretImport`, retourne également [`BeginSecretImportMeta`] afin que l'hôte
    /// enregistre la liaison de session correspondante.
    ///
    /// # Sûreté à l'annulation
    /// En cas d'interruption après enregistrement dans `correlation_queue`, `command_id` et
    /// `authority_generation` restent épinglés pour réconciliation, et la connexion UDS en vol
    /// est fermée automatiquement (`take()`) pour éviter toute désynchronisation de trame.
    ///
    /// # Errors
    /// Retourne [`PresentationError`] en cas de rejet de frontière, de lignée obsolète ou
    /// d'issue inconnue IPC ([`PresentationError::CommandOutcomeUnknown`]).
    pub async fn submit_command(
        &self,
        op: OperationName,
        input: GuiCommandInput,
    ) -> Result<(CommandReceipt, Option<BeginSecretImportMeta>), PresentationError> {
        self.submit_command_as_operator(op, input, None).await
    }

    /// Soumet une commande mutante en attestant optionnellement l'identité opérateur vérifiée
    /// côté serveur (utilisé par `unleash-web` pour attribuer les décisions OIDC/mot de passe/OTP/proxy).
    ///
    /// # Sûreté à l'annulation
    /// Identique à [`Self::submit_command`] : les connexions par opérateur sont retirées du cache
    /// pendant le vol afin qu'une future annulée ferme immédiatement son socket sans corruption de trame.
    ///
    /// # Errors
    /// Retourne [`PresentationError`] en cas de rejet de frontière, de lignée obsolète ou
    /// d'issue inconnue IPC ([`PresentationError::CommandOutcomeUnknown`]).
    pub async fn submit_command_as_operator(
        &self,
        op: OperationName,
        input: GuiCommandInput,
        operator_actor: Option<&str>,
    ) -> Result<(CommandReceipt, Option<BeginSecretImportMeta>), PresentationError> {
        let verified = validate_exposed_operation(op.as_str())?;
        ensure_operation_kind(verified, OperationKind::Command)?;
        let (effective_payload, inline_upload_bytes) =
            prepare_command_payload(verified, &input.payload)?;
        let begin_import_meta =
            extract_begin_secret_import_meta(verified, &effective_payload, input.aggregate_id);

        let now_ms = i64::try_from(current_unix_ms_nonneg()).unwrap_or(i64::MAX);
        let fresh_request_id = self.next_request_id();
        let command_id = input.command_id;

        if let Some(op_actor) = normalize_operator_actor(operator_actor) {
            let mut client = self.take_or_connect_operator_client(op_actor).await?;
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
            if let Err(err) = queue_guard.enqueue(envelope, now_ms) {
                drop(queue_guard);
                self.store_operator_client(op_actor.to_owned(), client)
                    .await;
                return Err(PresentationError::from(err));
            }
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

            let mut slot = None;
            let receipt_res =
                map_command_submit_result(verified, command_id, &mut slot, client, res);
            if let Some(healthy) = slot.take() {
                self.store_operator_client(op_actor.to_owned(), healthy)
                    .await;
            }
            let receipt = receipt_res?;
            return Ok((receipt, begin_import_meta));
        }

        let mut client_guard = self.client.lock().await;
        let (mut client, _) = self.take_or_connect_client(&mut client_guard).await?;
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
        if let Err(err) = queue_guard.enqueue(envelope, now_ms) {
            *client_guard = Some(client);
            return Err(PresentationError::from(err));
        }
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

        let receipt =
            map_command_submit_result(verified, command_id, &mut client_guard, client, res)?;
        drop(client_guard);

        Ok((receipt, begin_import_meta))
    }

    /// Ouvre un abonnement continu `SubscribeEvents` borné par session et globalement, et pousse
    /// les notifications vers `sink`.
    ///
    /// - Si `resume_cursor` est `Some(cursor)`, utilise [`EventSynchronizer::resume_from_cursor`]
    ///   sans émettre de `GetStateSnapshot` initial redondant (si le daemon répond `ResyncRequired`,
    ///   la boucle de suivi exécute automatiquement la resynchronisation atomique et émet
    ///   `GuiStreamNotification::SnapshotLoaded { resync_reason: Some(...), .. }` dans `sink`).
    /// - Si `resume_cursor` est `None`, utilise [`EventSynchronizer::sync_initial`] et pousse le
    ///   `SnapshotLoaded` initial dans `sink` avant de démarrer la tâche de suivi.
    ///
    /// # Sûreté à l'annulation
    /// Une place est réservée avant les opérations IPC puis libérée automatiquement si la future
    /// est annulée ou échoue avant le démarrage de la tâche. Le [`StreamLease`] retourné annule
    /// proprement la tâche et libère la place sur `Drop` sans affecter les autres sessions ni le
    /// daemon (`INV-032`).
    ///
    /// # Errors
    /// Retourne [`PresentationError::StreamCapacityExceeded`] si le plafond par session ou global
    /// est atteint, [`PresentationError::ClientNotConnected`] si aucun daemon n'est configuré,
    /// ou toute erreur IPC / sink.
    pub async fn subscribe_events_with_sink(
        &self,
        session_key: impl Into<String>,
        input: GuiSubscribeInput,
        resume_cursor: Option<EventCursor>,
        sink: Arc<dyn EventStreamSink>,
    ) -> Result<(EventCursor, StreamLease), PresentationError> {
        if sink.is_closed() {
            return Err(PresentationError::Host(String::from(
                "Sink d'événements déjà fermé",
            )));
        }
        let session_key = session_key.into();
        let pending = self
            .streams
            .reserve_slot(session_key, Arc::clone(&sink), self.limits)?;

        let cfg = {
            let guard = self.client_config.read().await;
            guard.clone().ok_or(PresentationError::ClientNotConnected)?
        };

        let follower = EventFollowerConfig {
            project_id: input.project_id,
            aggregate_id: input.aggregate_id,
            batch_limit: input.batch_limit.unwrap_or(128).clamp(1, 200),
            snapshot_query_payload: Map::new(),
        };
        let mut sync = EventSynchronizer::new(cfg, follower);

        let (reader, cursor) = if let Some(resume) = resume_cursor {
            let reader = sync.resume_from_cursor(resume).await?;
            let cursor = sync.current_cursor().unwrap_or(resume);
            tracing::info!(
                stream_id = %cursor.stream_id,
                sequence = cursor.sequence.as_u64(),
                "Abonnement SubscribeEvents repris sur curseur"
            );
            (reader, cursor)
        } else {
            let req_id = self.next_request_id();
            let (initial, reader, cursor) = {
                let mut client_guard = self.client.lock().await;
                let (mut client, was_cached) =
                    self.take_or_connect_client(&mut client_guard).await?;
                let mut init_res = sync.sync_initial(client.connection_mut(), req_id).await;
                if was_cached
                    && let Err(ref err) = init_res
                    && should_reset_client_connection(err)
                {
                    tracing::info!(
                        error = %err,
                        "Reconnexion IPC transparente pour sync_initial après coupure de socket en cache"
                    );
                    drop(client);
                    let (mut fresh_client, _) =
                        self.take_or_connect_client(&mut client_guard).await?;
                    init_res = sync
                        .sync_initial(fresh_client.connection_mut(), req_id)
                        .await;
                    client = fresh_client;
                }
                match init_res {
                    Ok((initial, reader)) => {
                        *client_guard = Some(client);
                        let cursor = sync
                            .current_cursor()
                            .ok_or(PresentationError::ClientNotConnected)?;
                        (initial, reader, cursor)
                    }
                    Err(err) => {
                        if !should_reset_client_connection(&err) {
                            *client_guard = Some(client);
                        }
                        return Err(PresentationError::from(err));
                    }
                }
            };
            sink.send(map_sync_update(initial)?)
                .map_err(PresentationError::Host)?;
            tracing::info!(
                stream_id = %cursor.stream_id,
                sequence = cursor.sequence.as_u64(),
                "Abonnement continu SubscribeEvents initialisé avec snapshot"
            );
            (reader, cursor)
        };

        let seq_counter = Arc::clone(&self.next_seq);
        let lease = self
            .streams
            .commit_and_spawn(pending, |cancel_rx, cleanup| {
                spawn_event_stream_task(sync, reader, seq_counter, sink, cancel_rx, cleanup)
            })?;
        Ok((cursor, lease))
    }

    /// Annule proprement tous les abonnements rattachés à `session_key` sans impacter les autres
    /// sessions ni le daemon (`INV-032`), et retourne le nombre de flux arrêtés.
    pub fn cancel_session_streams(&self, session_key: &str) -> usize {
        self.streams.cancel_session(session_key)
    }

    /// Retourne `(total_actif, actifs_par_session)` après purge immédiate des tâches terminées ou
    /// des sinks fermés.
    #[must_use]
    pub fn active_stream_counts(&self) -> (usize, BTreeMap<String, usize>) {
        self.streams.active_counts()
    }

    /// Arrête immédiatement tous les abonnements actifs sur cet hôte (sans arrêter `unleashd`).
    pub fn stop_all_streams(&self) {
        self.streams.stop_all();
    }
}

fn map_command_submit_result(
    verified: OperationName,
    command_id: CommandId,
    client_guard: &mut Option<UnleashClient>,
    client: UnleashClient,
    res: Result<CommandReceipt, ClientError>,
) -> Result<CommandReceipt, PresentationError> {
    match res {
        Ok(receipt) => {
            *client_guard = Some(client);
            tracing::debug!(
                operation = verified.as_str(),
                command_id = %command_id,
                "Commande présentation transmise via file de corrélation"
            );
            Ok(receipt)
        }
        Err(err) => {
            if should_reset_client_connection(&err) {
                tracing::warn!(
                    operation = verified.as_str(),
                    command_id = %command_id,
                    error = %err,
                    "Connexion IPC présentation réinitialisée après interruption soumission"
                );
            } else {
                *client_guard = Some(client);
            }
            if is_post_dispatch_unknown_error(&err) {
                return Err(PresentationError::CommandOutcomeUnknown {
                    command_id,
                    detail: err.to_string(),
                });
            }
            Err(PresentationError::from(err))
        }
    }
}

async fn wait_cancelled(cancel_rx: &mut watch::Receiver<bool>) {
    if *cancel_rx.borrow() {
        return;
    }
    while cancel_rx.changed().await.is_ok() {
        if *cancel_rx.borrow() {
            return;
        }
    }
}

fn spawn_event_stream_task(
    mut sync: EventSynchronizer,
    mut reader: EventStreamReader,
    seq_counter: Arc<AtomicU64>,
    sink: Arc<dyn EventStreamSink>,
    mut cancel_rx: watch::Receiver<bool>,
    cleanup: TaskCleanupGuard,
) -> tokio::task::AbortHandle {
    let handle = tokio::spawn(async move {
        let _cleanup = cleanup;
        loop {
            if *cancel_rx.borrow() || sink.is_closed() {
                break;
            }
            let poll_res = tokio::select! {
                biased;
                () = wait_cancelled(&mut cancel_rx) => break,
                res = sync.poll_next_lazy_resync(&mut reader, || allocate_request_id(&seq_counter)) => res,
            };
            match poll_res {
                Ok((update, maybe_new_reader)) => {
                    if let Some(new_reader) = maybe_new_reader {
                        reader = new_reader;
                    }
                    match map_sync_update(update) {
                        Ok(notif) => {
                            if sink.send(notif).is_err() {
                                break;
                            }
                        }
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                "Erreur mapping lot SubscribeEvents présentation"
                            );
                            let _ = sink.send(GuiStreamNotification::Disconnected {
                                reason: err.to_string(),
                            });
                            break;
                        }
                    }
                }
                Err(ClientError::Remote(ipc)) if ipc.code == ErrorCode::ResyncRequired => {
                    tracing::info!(
                        "ResyncRequired reçu sur le flux présentation, nouvelle tentative"
                    );
                }
                Err(err) => {
                    tracing::warn!(error = %err, "Flux SubscribeEvents présentation interrompu");
                    let _ = sink.send(GuiStreamNotification::Disconnected {
                        reason: err.to_string(),
                    });
                    break;
                }
            }
        }
    });
    handle.abort_handle()
}

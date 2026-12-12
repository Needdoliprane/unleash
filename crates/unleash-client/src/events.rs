// SPDX-License-Identifier: Apache-2.0
//! Abonnement aux événements `SubscribeEvents` avec reprise `(stream_id, sequence)`,
//! déduplication at-least-once bornée et rechargement atomique snapshot+watermark sur `ResyncRequired`
//! (`REQ-CORE-010`, `AC-F001-010`, `ipc-and-apis.md`).

use std::collections::{HashSet, VecDeque};

use serde_json::{Map, Value};
use unleash_domain::{ProjectId, RequestId, StreamId};
use unleash_protocol::{
    ErrorCode, EventCursor, EventEnvelope, ProtocolVersion, QueryEnvelope, QueryResponse,
    SubscribeEventsFrame, SubscribeEventsRequest,
};
use uuid::Uuid;

use crate::errors::ClientError;
use crate::transport::{ClientConfig, IpcConnection};

const DEFAULT_BATCH_LIMIT: u32 = 128;
const MAX_DEDUP_WINDOW: usize = 4096;

/// Lecteur dédié d'un flux d'abonnement `SubscribeEvents`.
#[derive(Debug)]
pub struct EventStreamReader {
    conn: IpcConnection,
}

impl EventStreamReader {
    /// Ouvre une nouvelle connexion authentifiée `Hello` puis émet `SubscribeEventsRequest`.
    ///
    /// # Sûreté à l'annulation
    /// Annuler cette future ferme la socket de souscription sans impacter d'autres connexions.
    ///
    /// # Errors
    /// Retourne [`ClientError`] si la connexion, le handshake ou l'envoi de la requête échoue.
    pub async fn subscribe(
        config: &ClientConfig,
        request: &SubscribeEventsRequest,
    ) -> Result<Self, ClientError> {
        let mut conn = IpcConnection::connect(config).await?;
        conn.send_active_trace_context().await?;
        conn.send_json_frame(request, "SubscribeEventsRequest")
            .await?;
        Ok(Self { conn })
    }

    /// Lit la trame suivante du flux d'événements (`Events` ou `ResyncRequired`).
    ///
    /// Retourne `Ok(None)` lorsque le serveur ferme proprement le flux.
    ///
    /// # Sûreté à l'annulation
    /// Si annulée pendant la réception partielle d'une trame, la connexion sous-jacente doit
    /// être recréée via une nouvelle souscription depuis le dernier curseur durable.
    ///
    /// # Errors
    /// Retourne [`ClientError::Remote`] si le serveur émet un [`unleash_protocol::IpcError`]
    /// (par exemple `ResyncRequired`), ou [`ClientError::Protocol`] sur JSON invalide/trame > 8 MiB.
    pub async fn next_frame(&mut self) -> Result<Option<SubscribeEventsFrame>, ClientError> {
        let Some(raw) = self
            .conn
            .read_raw_frame_unbounded_wait("SubscribeEventsFrame")
            .await?
        else {
            return Ok(None);
        };
        crate::transport::decode_response_or_ipc_error(&raw, "SubscribeEventsFrame").map(Some)
    }
}

/// Filtre et paramètres de suivi d'un [`EventSynchronizer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventFollowerConfig {
    /// Filtre projet optionnel.
    pub project_id: Option<ProjectId>,
    /// Filtre agrégat optionnel.
    pub aggregate_id: Option<Uuid>,
    /// Taille maximale d'un lot d'événements demandé au daemon (`1..=10000`).
    pub batch_limit: u32,
    /// Payload typé transmis à `GetStateSnapshot` lors de l'initialisation ou de la resynchronisation.
    pub snapshot_query_payload: Map<String, Value>,
}

impl Default for EventFollowerConfig {
    fn default() -> Self {
        Self {
            project_id: None,
            aggregate_id: None,
            batch_limit: DEFAULT_BATCH_LIMIT,
            snapshot_query_payload: Map::new(),
        }
    }
}

/// Événement produit par [`EventSynchronizer`] après déduplication et gestion atomique des
/// bascules `ResyncRequired`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum EventSyncUpdate {
    /// Snapshot complet et son watermark transactionnel chargés atomiquement.
    SnapshotLoaded {
        /// Watermark transactionnel exact du snapshot.
        watermark: EventCursor,
        /// Projection d'état retournée par `GetStateSnapshot`.
        snapshot: Value,
        /// Motif fourni par le daemon si déclenché par `ResyncRequired`.
        resync_reason: Option<String>,
    },
    /// Lot ordonné d'événements dédupliqués strictement postérieurs au watermark courant.
    Events {
        /// Événements filtrés sans doublon.
        events: Vec<EventEnvelope>,
        /// Nouveau curseur atteint dans le flux actif.
        cursor: EventCursor,
    },
}

/// Synchroniseur d'état client garantissant reprise `(stream_id, sequence)`, déduplication
/// at-least-once bornée et rechargement atomique snapshot+watermark sur `ResyncRequired`.
#[derive(Debug)]
pub struct EventSynchronizer {
    config: ClientConfig,
    follower: EventFollowerConfig,
    cursor: Option<EventCursor>,
    seen_ids: HashSet<Uuid>,
    seen_order: VecDeque<Uuid>,
}

impl EventSynchronizer {
    /// Construit un nouveau synchroniseur pour la configuration IPC et le filtre donnés.
    #[must_use]
    pub fn new(config: ClientConfig, follower: EventFollowerConfig) -> Self {
        Self {
            config,
            follower,
            cursor: None,
            seen_ids: HashSet::new(),
            seen_order: VecDeque::new(),
        }
    }

    /// Curseur courant connu du client (watermark initial ou dernier lot reçu).
    #[must_use]
    pub const fn current_cursor(&self) -> Option<EventCursor> {
        self.cursor
    }

    /// Charge un `GetStateSnapshot` initial avec son watermark transactionnel puis ouvre le
    /// flux `SubscribeEvents` à partir de `(watermark.stream_id, watermark.sequence)`.
    ///
    /// # Sûreté à l'annulation
    /// N'avance le curseur interne qu'après réception réussie du snapshot et ouverture du flux.
    ///
    /// # Errors
    /// Retourne [`ClientError::MissingSnapshotWatermark`] si le serveur ne renvoie pas de
    /// watermark, ou toute erreur de transport/protocole.
    pub async fn sync_initial(
        &mut self,
        query_conn: &mut IpcConnection,
        request_id: RequestId,
    ) -> Result<(EventSyncUpdate, EventStreamReader), ClientError> {
        let (snapshot, watermark) = self
            .fetch_snapshot_with_watermark(query_conn, request_id)
            .await?;
        let reader = self.open_stream_at(watermark).await?;
        self.reset_cursor_atomically(watermark);
        Ok((
            EventSyncUpdate::SnapshotLoaded {
                watermark,
                snapshot,
                resync_reason: None,
            },
            reader,
        ))
    }

    /// Ouvre directement un flux `SubscribeEvents` à partir d'un [`EventCursor`] déjà connu
    /// sans exécuter de requête `GetStateSnapshot` préalable (`REQ-CORE-010`, `ADR-27`).
    ///
    /// Si le curseur est obsolète ou rattaché à un ancien `stream_id`, un appel ultérieur à
    /// [`Self::poll_next`] intercepte `SubscribeEventsFrame::ResyncRequired` ou
    /// `ErrorCode::ResyncRequired`, exécute automatiquement `GetStateSnapshot` + réabonnement
    /// et émet [`EventSyncUpdate::SnapshotLoaded`] avec `resync_reason: Some(...)`.
    ///
    /// # Sûreté à l'annulation
    /// N'avance et ne réinitialise le curseur interne (`self.cursor` et la fenêtre bornée de
    /// déduplication) qu'après ouverture réussie du flux par `open_stream_at`. Une annulation
    /// ou une erreur avant retour laisse l'état interne strictement inchangé.
    ///
    /// # Errors
    /// Retourne [`ClientError`] si la connexion, le handshake `Hello` ou l'envoi de
    /// `SubscribeEventsRequest` échoue.
    pub async fn resume_from_cursor(
        &mut self,
        cursor: EventCursor,
    ) -> Result<EventStreamReader, ClientError> {
        let reader = self.open_stream_at(cursor).await?;
        self.reset_cursor_atomically(cursor);
        Ok(reader)
    }

    /// Consomme le prochain lot du flux d'abonnement `stream` ou exécute une resynchronisation
    /// atomique `GetStateSnapshot` + réabonnement dès qu'un `ResyncRequired` survient.
    ///
    /// Lorsque une resynchronisation crée un nouveau [`EventStreamReader`], celui-ci est retourné
    /// en `Some(new_stream)` et doit remplacer `stream` pour les appels suivants.
    ///
    /// # Sûreté à l'annulation
    /// Le curseur local n'est mis à jour qu'une fois les données valides décodées (et, lors d'un
    /// `ResyncRequired`, qu'après le nouveau `GetStateSnapshot` et la réouverture réussie du flux).
    ///
    /// # Errors
    /// Retourne [`ClientError::Disconnected`] si le flux se ferme sans `ResyncRequired`,
    /// [`ClientError::UnexpectedResponse`] si un lot arrive avec un `stream_id` incohérent, ou
    /// [`ClientError::MissingSnapshotWatermark`] / erreurs réseau et protocole.
    pub async fn poll_next<F>(
        &mut self,
        stream: &mut EventStreamReader,
        query_conn: &mut IpcConnection,
        mut fresh_request_id: F,
    ) -> Result<(EventSyncUpdate, Option<EventStreamReader>), ClientError>
    where
        F: FnMut() -> RequestId,
    {
        match stream.next_frame().await {
            Ok(Some(SubscribeEventsFrame::Events { events, cursor })) => {
                let filtered = self.filter_and_advance(events, cursor)?;
                Ok((
                    EventSyncUpdate::Events {
                        events: filtered,
                        cursor,
                    },
                    None,
                ))
            }
            Ok(Some(SubscribeEventsFrame::ResyncRequired { reason, .. })) => {
                self.perform_atomic_resync(query_conn, fresh_request_id(), reason)
                    .await
            }
            Ok(Some(_)) => Err(ClientError::UnexpectedResponse {
                expected: "SubscribeEventsFrame",
                detail: String::from("Variante de trame SubscribeEventsFrame inconnue"),
            }),
            Ok(None) => Err(ClientError::Disconnected {
                operation: "SubscribeEvents",
            }),
            Err(ClientError::Remote(ipc_err)) if ipc_err.code == ErrorCode::ResyncRequired => {
                self.perform_atomic_resync(query_conn, fresh_request_id(), ipc_err.message)
                    .await
            }
            Err(other) => Err(other),
        }
    }

    /// Consomme le prochain lot du flux d'abonnement `stream` sans maintenir de seconde socket UDS
    /// ouverte tant qu'aucun `ResyncRequired` ne survient (`ADR-27`).
    ///
    /// Lorsqu'un `ResyncRequired` survient, une connexion IPC éphémère est ouverte à la demande
    /// pour exécuter `GetStateSnapshot` + réabonnement atomique puis refermée immédiatement.
    ///
    /// # Sûreté à l'annulation
    /// Le curseur local n'est mis à jour qu'une fois les données valides décodées ou la
    /// resynchronisation atomique achevée.
    ///
    /// # Errors
    /// Retourne les mêmes erreurs que [`Self::poll_next`], y compris toute erreur de connexion
    /// IPC survenue lors d'une resynchronisation paresseuse.
    pub async fn poll_next_lazy_resync<F>(
        &mut self,
        stream: &mut EventStreamReader,
        mut fresh_request_id: F,
    ) -> Result<(EventSyncUpdate, Option<EventStreamReader>), ClientError>
    where
        F: FnMut() -> RequestId,
    {
        match stream.next_frame().await {
            Ok(Some(SubscribeEventsFrame::Events { events, cursor })) => {
                let filtered = self.filter_and_advance(events, cursor)?;
                Ok((
                    EventSyncUpdate::Events {
                        events: filtered,
                        cursor,
                    },
                    None,
                ))
            }
            Ok(Some(SubscribeEventsFrame::ResyncRequired { reason, .. })) => {
                let mut resync_conn = IpcConnection::connect(&self.config).await?;
                self.perform_atomic_resync(&mut resync_conn, fresh_request_id(), reason)
                    .await
            }
            Ok(Some(_)) => Err(ClientError::UnexpectedResponse {
                expected: "SubscribeEventsFrame",
                detail: String::from("Variante de trame SubscribeEventsFrame inconnue"),
            }),
            Ok(None) => Err(ClientError::Disconnected {
                operation: "SubscribeEvents",
            }),
            Err(ClientError::Remote(ipc_err)) if ipc_err.code == ErrorCode::ResyncRequired => {
                let mut resync_conn = IpcConnection::connect(&self.config).await?;
                self.perform_atomic_resync(&mut resync_conn, fresh_request_id(), ipc_err.message)
                    .await
            }
            Err(other) => Err(other),
        }
    }

    async fn perform_atomic_resync(
        &mut self,
        query_conn: &mut IpcConnection,
        request_id: RequestId,
        reason: String,
    ) -> Result<(EventSyncUpdate, Option<EventStreamReader>), ClientError> {
        let (snapshot, new_watermark) = self
            .fetch_snapshot_with_watermark(query_conn, request_id)
            .await?;
        let new_reader = self.open_stream_at(new_watermark).await?;
        self.reset_cursor_atomically(new_watermark);
        Ok((
            EventSyncUpdate::SnapshotLoaded {
                watermark: new_watermark,
                snapshot,
                resync_reason: Some(reason),
            },
            Some(new_reader),
        ))
    }

    async fn fetch_snapshot_with_watermark(
        &self,
        query_conn: &mut IpcConnection,
        request_id: RequestId,
    ) -> Result<(Value, EventCursor), ClientError> {
        let query = QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id,
            query_type: String::from("GetStateSnapshot"),
            project_id: self.follower.project_id,
            payload: self.follower.snapshot_query_payload.clone(),
        };
        query_conn
            .send_json_frame(&query, "GetStateSnapshot")
            .await?;
        let resp: QueryResponse = query_conn.read_json_response("GetStateSnapshot").await?;
        if resp.request_id != request_id {
            return Err(ClientError::CorrelationMismatch {
                expected: request_id.to_string(),
                actual: resp.request_id.to_string(),
            });
        }
        let watermark = resp
            .watermark
            .ok_or(ClientError::MissingSnapshotWatermark)?;
        Ok((resp.result, watermark))
    }

    async fn open_stream_at(&self, cursor: EventCursor) -> Result<EventStreamReader, ClientError> {
        let req = SubscribeEventsRequest {
            stream_id: cursor.stream_id,
            after_sequence: cursor.sequence,
            project_id: self.follower.project_id,
            aggregate_id: self.follower.aggregate_id,
            batch_limit: self.follower.batch_limit.clamp(1, 10_000),
        };
        EventStreamReader::subscribe(&self.config, &req).await
    }

    fn reset_cursor_atomically(&mut self, watermark: EventCursor) {
        self.cursor = Some(watermark);
        self.seen_ids.clear();
        self.seen_order.clear();
    }

    fn filter_and_advance(
        &mut self,
        events: Vec<EventEnvelope>,
        batch_cursor: EventCursor,
    ) -> Result<Vec<EventEnvelope>, ClientError> {
        let active_stream: Option<StreamId> = self.cursor.map(|c| c.stream_id);
        if let Some(stream) = active_stream
            && batch_cursor.stream_id != stream
        {
            return Err(ClientError::UnexpectedResponse {
                expected: "Events (stream_id cohérent)",
                detail: format!(
                    "stream_id reçu {:?} différent du flux actif {:?}",
                    batch_cursor.stream_id, stream
                ),
            });
        }

        let mut accepted = Vec::with_capacity(events.len());
        let mut highest_seq = self.cursor.map_or(0, |c| c.sequence.as_u64());

        for ev in events {
            if let Some(stream) = active_stream
                && ev.stream_id != stream
            {
                continue;
            }
            if ev.sequence.as_u64() <= highest_seq {
                continue;
            }
            if !self.record_seen_event_id(ev.event_id) {
                continue;
            }
            highest_seq = ev.sequence.as_u64();
            accepted.push(ev);
        }

        let new_seq = batch_cursor.sequence.as_u64().max(highest_seq);
        self.cursor = Some(EventCursor::new(
            batch_cursor.stream_id,
            unleash_domain::Sequence::new(new_seq),
        ));
        Ok(accepted)
    }

    fn record_seen_event_id(&mut self, event_id: Uuid) -> bool {
        if !self.seen_ids.insert(event_id) {
            return false;
        }
        self.seen_order.push_back(event_id);
        while self.seen_order.len() > MAX_DEDUP_WINDOW {
            if let Some(oldest) = self.seen_order.pop_front() {
                self.seen_ids.remove(&oldest);
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use chrono::{DateTime, Utc};
    use serde_json::Map;
    use unleash_domain::{ReceiptId, Revision, Sequence, Sha256Digest, StreamId};
    use unleash_protocol::{ClientKind, EventCausation, EventCursor, EventEnvelope, Sensitivity};
    use uuid::Uuid;

    use super::{EventFollowerConfig, EventSynchronizer};
    use crate::errors::ClientError;
    use crate::transport::ClientConfig;

    fn sample_event(stream_id: StreamId, seq: u64, event_id: u128) -> EventEnvelope {
        let ts: DateTime<Utc> = DateTime::from_timestamp(1_700_000_000, 0).unwrap_or_default();
        EventEnvelope {
            event_id: Uuid::from_u128(event_id),
            stream_id,
            sequence: Sequence::new(seq),
            event_type: String::from("StepUpdated"),
            schema_version: 1,
            occurred_at: ts,
            recorded_at: ts,
            project_id: None,
            aggregate_id: Uuid::from_u128(0xA001),
            aggregate_revision: Revision::new(seq),
            actor_ref: String::from("daemon"),
            correlation_id: Uuid::from_u128(0xC001),
            causation: EventCausation::from_command_receipt(ReceiptId::from_u128(0xB001)),
            command_id: None,
            payload_hash: Sha256Digest::from_bytes(b"{}"),
            payload: Map::new(),
            sensitivity: Sensitivity::Project,
        }
    }

    #[test]
    fn filter_and_advance_rejects_mismatched_stream_id_without_mutating_state() {
        let mut sync = EventSynchronizer::new(
            ClientConfig::new(
                PathBuf::from("/tmp/unleash-unused.sock"),
                ClientKind::Cli,
                "0.1.0",
            ),
            EventFollowerConfig::default(),
        );
        let s1 = StreamId::from_u128(0x1111);
        let s2 = StreamId::from_u128(0x2222);
        let initial_cursor = EventCursor::new(s1, Sequence::new(5));
        sync.reset_cursor_atomically(initial_cursor);

        let ev_in_active_stream = sample_event(s1, 6, 0xE006);
        let err = sync
            .filter_and_advance(
                vec![ev_in_active_stream],
                EventCursor::new(s2, Sequence::new(10)),
            )
            .expect_err("Un curseur sur le mauvais stream_id doit être rejeté");

        assert!(matches!(err, ClientError::UnexpectedResponse { .. }));
        assert_eq!(sync.current_cursor(), Some(initial_cursor));
        assert!(sync.seen_ids.is_empty());
        assert!(sync.seen_order.is_empty());

        // Sur le stream actif, l'événement rejeté plus haut n'a pas pollué seen_ids et passe normalement
        let accepted = sync
            .filter_and_advance(
                vec![
                    sample_event(s1, 6, 0xE006),
                    sample_event(s1, 7, 0xE006),
                    sample_event(s1, 8, 0xE008),
                ],
                EventCursor::new(s1, Sequence::new(8)),
            )
            .expect("Un curseur cohérent doit être accepté");

        assert_eq!(accepted.len(), 2);
        assert_eq!(
            sync.current_cursor(),
            Some(EventCursor::new(s1, Sequence::new(8)))
        );
    }

    mod resume_fixture {
        use std::path::PathBuf;
        use std::sync::{Arc, Mutex};
        use std::time::Duration;

        use serde_json::{Value, json};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::{UnixListener, UnixStream};
        use tokio::task::JoinHandle;
        use unleash_domain::{
            AuthorityGeneration, DaemonEpoch, DaemonInstanceId, Sequence, StreamId,
        };
        use unleash_platform::{bind_private_unix_listener, verify_same_uid_peer};
        use unleash_protocol::{
            ClientKind, ErrorCode, EventCursor, EventEnvelope, HelloRequest, HelloResponse,
            IpcError, MAX_FRAME_BYTES, ProtocolVersion, QueryEnvelope, QueryResponse, RetryClass,
            SubscribeEventsFrame, SubscribeEventsRequest, from_json_str_strict,
        };
        use unleash_testkit::local_test_dir;

        use super::sample_event;
        use crate::transport::ClientConfig;

        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub(super) enum SubscribeBehavior {
            StreamWithDuplicates,
            ResyncFrameToS2,
            ResyncIpcErrorToS2,
            RefuseHandshake,
        }

        pub(super) struct ResumeServerState {
            pub(super) active_stream: StreamId,
            pub(super) snapshot_seq: u64,
            pub(super) snapshot_calls: usize,
            pub(super) subscribe_requests: Vec<SubscribeEventsRequest>,
            pub(super) next_behavior: SubscribeBehavior,
        }

        pub(super) struct ResumeFixtureDaemon {
            pub(super) socket_path: PathBuf,
            pub(super) state: Arc<Mutex<ResumeServerState>>,
            accept_task: JoinHandle<()>,
            _sandbox: tempfile::TempDir,
        }

        impl Drop for ResumeFixtureDaemon {
            fn drop(&mut self) {
                self.accept_task.abort();
            }
        }

        impl ResumeFixtureDaemon {
            pub(super) fn start(active_stream: StreamId, next_behavior: SubscribeBehavior) -> Self {
                let sandbox = local_test_dir("client-resume").expect("local temp dir");
                let rdv = sandbox.path().join("rdv");
                unleash_platform::ensure_private_rendezvous_dir(&rdv).expect("rdv dir");
                let socket_path = rdv.join("daemon.sock");
                let std_listener = bind_private_unix_listener(&socket_path).expect("unix bind");
                std_listener.set_nonblocking(true).expect("nonblocking");
                let listener = UnixListener::from_std(std_listener).expect("tokio listener");

                let state = Arc::new(Mutex::new(ResumeServerState {
                    active_stream,
                    snapshot_seq: 10,
                    snapshot_calls: 0,
                    subscribe_requests: Vec::new(),
                    next_behavior,
                }));
                let bg = Arc::clone(&state);
                let accept_task = tokio::spawn(async move {
                    while let Ok((stream, _)) = listener.accept().await {
                        let st = Arc::clone(&bg);
                        tokio::spawn(async move {
                            let _ = handle_conn(stream, st).await;
                        });
                    }
                });
                Self {
                    socket_path,
                    state,
                    accept_task,
                    _sandbox: sandbox,
                }
            }

            pub(super) fn client_config(&self) -> ClientConfig {
                ClientConfig::new(self.socket_path.clone(), ClientKind::Gui, "1.0.0")
                    .with_timeouts(Duration::from_secs(3), Duration::from_secs(3))
            }
        }

        async fn read_frame(stream: &mut UnixStream) -> std::io::Result<Option<String>> {
            let mut header = [0u8; 4];
            match stream.read_exact(&mut header).await {
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
                Err(e) => return Err(e),
            }
            let len = u32::from_be_bytes(header) as usize;
            assert!(len <= MAX_FRAME_BYTES);
            let mut body = vec![0u8; len];
            stream.read_exact(&mut body).await?;
            Ok(Some(String::from_utf8(body).expect("utf8")))
        }

        async fn write_json<T: serde::Serialize>(
            stream: &mut UnixStream,
            value: &T,
        ) -> std::io::Result<()> {
            let bytes = serde_json::to_vec(value).expect("serialize");
            let len = u32::try_from(bytes.len()).expect("u32 len");
            stream.write_all(&len.to_be_bytes()).await?;
            stream.write_all(&bytes).await?;
            stream.flush().await
        }

        async fn handle_conn(
            mut stream: UnixStream,
            state: Arc<Mutex<ResumeServerState>>,
        ) -> std::io::Result<()> {
            verify_same_uid_peer(&stream)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e))?;
            let Some(hello_raw) = read_frame(&mut stream).await? else {
                return Ok(());
            };
            let _hello: HelloRequest = from_json_str_strict(&hello_raw)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;

            let (active_stream, refuse) = {
                let st = state.lock().expect("lock");
                (
                    st.active_stream,
                    st.next_behavior == SubscribeBehavior::RefuseHandshake,
                )
            };
            if refuse {
                let err = IpcError::new(
                    ErrorCode::ProtocolIncompatible,
                    None,
                    "Handshake refusé pour test d'atomicité",
                    RetryClass::Never,
                );
                return write_json(&mut stream, &err).await;
            }

            let hello_resp = HelloResponse {
                protocol_version: ProtocolVersion,
                authority_generation: AuthorityGeneration::from_u128(0xAA01),
                daemon_epoch: DaemonEpoch::new(1),
                daemon_instance_id: DaemonInstanceId::from_u128(0xDD01),
                stream_id: active_stream,
                max_frame_bytes: u32::try_from(MAX_FRAME_BYTES).expect("u32"),
                suggested_segment_bytes: 32 * 1024,
                idempotency_retention_seconds: 604_800,
                capabilities: vec![String::from("core_v2"), String::from("events")],
            };
            write_json(&mut stream, &hello_resp).await?;

            while let Some(raw) = read_frame(&mut stream).await? {
                if let Ok(query) = from_json_str_strict::<QueryEnvelope>(&raw) {
                    let (wm_stream, wm_seq) = {
                        let mut st = state.lock().expect("lock");
                        st.snapshot_calls += 1;
                        (st.active_stream, st.snapshot_seq)
                    };
                    let resp = QueryResponse {
                        request_id: query.request_id,
                        watermark: Some(EventCursor::new(wm_stream, Sequence::new(wm_seq))),
                        result: json!({ "resynced": true, "seq": wm_seq }),
                    };
                    write_json(&mut stream, &resp).await?;
                } else if let Ok(sub_req) = from_json_str_strict::<SubscribeEventsRequest>(&raw) {
                    let (behavior, cur_stream, cur_snap_seq) = {
                        let mut st = state.lock().expect("lock");
                        st.subscribe_requests.push(sub_req.clone());
                        (st.next_behavior, st.active_stream, st.snapshot_seq)
                    };
                    handle_subscribe(
                        &mut stream,
                        &sub_req,
                        behavior,
                        cur_stream,
                        cur_snap_seq,
                        &state,
                    )
                    .await?;
                    break;
                } else {
                    break;
                }
            }
            Ok(())
        }

        async fn handle_subscribe(
            stream: &mut UnixStream,
            sub_req: &SubscribeEventsRequest,
            behavior: SubscribeBehavior,
            cur_stream: StreamId,
            cur_snap_seq: u64,
            state: &Arc<Mutex<ResumeServerState>>,
        ) -> std::io::Result<()> {
            if sub_req.stream_id != cur_stream {
                if behavior == SubscribeBehavior::ResyncIpcErrorToS2 {
                    let err = IpcError::new(
                        ErrorCode::ResyncRequired,
                        None,
                        "cursor_stream_mismatch_ipc",
                        RetryClass::AfterRefresh,
                    );
                    return write_json(stream, &err).await;
                }
                let frame = SubscribeEventsFrame::ResyncRequired {
                    stream_id: cur_stream,
                    current_watermark: EventCursor::new(cur_stream, Sequence::new(cur_snap_seq)),
                    reason: String::from("cursor_stream_mismatch_frame"),
                };
                return write_json(stream, &frame).await;
            }

            let base = sub_req.after_sequence.as_u64();
            let batch: Vec<EventEnvelope> = match behavior {
                SubscribeBehavior::StreamWithDuplicates => vec![
                    sample_event(cur_stream, base, 0xE000 + u128::from(base)),
                    sample_event(cur_stream, base + 1, 0xE000 + u128::from(base + 1)),
                    // Doublon at-least-once sur même event_id
                    sample_event(cur_stream, base + 2, 0xE000 + u128::from(base + 1)),
                    sample_event(cur_stream, base + 3, 0xE000 + u128::from(base + 3)),
                ],
                _ => vec![sample_event(
                    cur_stream,
                    base + 1,
                    0xF000 + u128::from(base + 1),
                )],
            };
            let last_seq = batch.last().map_or(base, |e| e.sequence.as_u64());
            let frame = SubscribeEventsFrame::Events {
                events: batch,
                cursor: EventCursor::new(cur_stream, Sequence::new(last_seq)),
            };
            write_json(stream, &frame).await?;

            // Si demandé, basculer sur un nouveau flux et émettre ResyncRequired sur la trame suivante
            let next_b = state.lock().expect("lock").next_behavior;
            if matches!(next_b, SubscribeBehavior::ResyncFrameToS2)
                && sub_req.stream_id == cur_stream
            {
                let resync = SubscribeEventsFrame::ResyncRequired {
                    stream_id: cur_stream,
                    current_watermark: EventCursor::new(cur_stream, Sequence::new(cur_snap_seq)),
                    reason: String::from("stream_rotated"),
                };
                let _ = write_json(stream, &resync).await;
            }
            let _: Option<Value> = read_frame(stream)
                .await
                .ok()
                .flatten()
                .and_then(|s| serde_json::from_str(&s).ok());
            Ok(())
        }
    }

    // T-REQ-CORE-010 / ADR-27 : reprise directe sur EventCursor, déduplication et ResyncRequired
    #[tokio::test]
    async fn t_req_core_010_resume_from_cursor_deduplicates_and_resyncs() {
        use crate::events::EventSyncUpdate;
        use crate::transport::IpcConnection;
        use resume_fixture::{ResumeFixtureDaemon, SubscribeBehavior};
        use unleash_domain::RequestId;

        let s1 = StreamId::from_u128(0x5101);
        let s2 = StreamId::from_u128(0x5202);
        let daemon = ResumeFixtureDaemon::start(s1, SubscribeBehavior::StreamWithDuplicates);

        let mut query_conn = IpcConnection::connect(&daemon.client_config())
            .await
            .expect("query conn");
        let mut sync =
            EventSynchronizer::new(daemon.client_config(), EventFollowerConfig::default());

        // 1. Reprise directe sans GetStateSnapshot redondant
        let resume_cursor = EventCursor::new(s1, Sequence::new(5));
        let mut reader = sync
            .resume_from_cursor(resume_cursor)
            .await
            .expect("resume_from_cursor réussit");
        assert_eq!(sync.current_cursor(), Some(resume_cursor));
        assert_eq!(
            daemon.state.lock().expect("lock").snapshot_calls,
            0,
            "resume_from_cursor ne doit pas exécuter de GetStateSnapshot initial"
        );

        let (update, maybe_new) = sync
            .poll_next(&mut reader, &mut query_conn, || RequestId::from_u128(1))
            .await
            .expect("poll_next après reprise");
        assert!(maybe_new.is_none());
        match update {
            EventSyncUpdate::Events { events, cursor } => {
                let seqs: Vec<u64> = events.iter().map(|e| e.sequence.as_u64()).collect();
                assert_eq!(
                    seqs,
                    vec![6, 8],
                    "seq<=5 et doublon event_id doivent être dédupliqués"
                );
                assert_eq!(cursor, EventCursor::new(s1, Sequence::new(8)));
            }
            other => panic!("Attendu Events, obtenu {other:?}"),
        }

        // 2. Reprise avec curseur d'un ancien stream -> SubscribeEventsFrame::ResyncRequired
        {
            let mut st = daemon.state.lock().expect("lock");
            st.active_stream = s2;
            st.snapshot_seq = 20;
            st.next_behavior = SubscribeBehavior::ResyncFrameToS2;
        }
        let stale_cursor = EventCursor::new(s1, Sequence::new(8));
        let mut stale_reader = sync
            .resume_from_cursor(stale_cursor)
            .await
            .expect("ouverture flux avant ResyncRequired");
        let (resync_update, maybe_resynced) = sync
            .poll_next(&mut stale_reader, &mut query_conn, || {
                RequestId::from_u128(2)
            })
            .await
            .expect("ResyncRequired trame déclenche GetStateSnapshot + réabonnement");
        let mut s2_reader = maybe_resynced.expect("nouveau lecteur sur S2");
        match resync_update {
            EventSyncUpdate::SnapshotLoaded {
                watermark,
                resync_reason,
                ..
            } => {
                assert_eq!(watermark, EventCursor::new(s2, Sequence::new(20)));
                assert_eq!(
                    resync_reason.as_deref(),
                    Some("cursor_stream_mismatch_frame")
                );
            }
            other => panic!("Attendu SnapshotLoaded, obtenu {other:?}"),
        }
        assert_eq!(daemon.state.lock().expect("lock").snapshot_calls, 1);

        // Vérifier que les événements sur S2 arrivent juste après le resync
        let (after_resync, _) = sync
            .poll_next(&mut s2_reader, &mut query_conn, || RequestId::from_u128(3))
            .await
            .expect("événement post-resync");
        match after_resync {
            EventSyncUpdate::Events { events, cursor } => {
                assert_eq!(events.len(), 1);
                assert_eq!(cursor, EventCursor::new(s2, Sequence::new(21)));
            }
            other => panic!("Attendu Events post-resync, obtenu {other:?}"),
        }
    }

    // T-REQ-CORE-010 / ADR-27 : ErrorCode::ResyncRequired et préservation du curseur sur erreur d'ouverture
    #[tokio::test]
    async fn t_req_core_010_resume_from_cursor_ipc_resync_and_open_failure_atomicity() {
        use crate::events::EventSyncUpdate;
        use crate::transport::IpcConnection;
        use resume_fixture::{ResumeFixtureDaemon, SubscribeBehavior};
        use unleash_domain::RequestId;

        let s1 = StreamId::from_u128(0x5301);
        let s2 = StreamId::from_u128(0x5402);
        let daemon = ResumeFixtureDaemon::start(s2, SubscribeBehavior::ResyncIpcErrorToS2);
        daemon.state.lock().expect("lock").snapshot_seq = 30;

        let mut query_conn = IpcConnection::connect(&daemon.client_config())
            .await
            .expect("query conn");
        let mut sync =
            EventSynchronizer::new(daemon.client_config(), EventFollowerConfig::default());

        // 1. Reprise déclenchant ErrorCode::ResyncRequired (IpcError) -> resync atomique
        let stale_cursor = EventCursor::new(s1, Sequence::new(8));
        let mut ipc_err_reader = sync
            .resume_from_cursor(stale_cursor)
            .await
            .expect("ouverture flux avant IpcError ResyncRequired");
        let (ipc_resync, maybe_reader) = sync
            .poll_next(&mut ipc_err_reader, &mut query_conn, || {
                RequestId::from_u128(4)
            })
            .await
            .expect("ErrorCode::ResyncRequired déclenche resync atomique");
        assert!(maybe_reader.is_some());
        match ipc_resync {
            EventSyncUpdate::SnapshotLoaded {
                watermark,
                resync_reason,
                ..
            } => {
                assert_eq!(watermark, EventCursor::new(s2, Sequence::new(30)));
                assert_eq!(resync_reason.as_deref(), Some("cursor_stream_mismatch_ipc"));
            }
            other => panic!("Attendu SnapshotLoaded après IpcError, obtenu {other:?}"),
        }

        // 2. Sûreté à l'annulation / atomicité : si open_stream_at échoue, le curseur précédent est préservé
        let cursor_before_failure = sync.current_cursor();
        daemon.state.lock().expect("lock").next_behavior = SubscribeBehavior::RefuseHandshake;
        let failed = sync
            .resume_from_cursor(EventCursor::new(s1, Sequence::new(999)))
            .await
            .expect_err("handshake refusé doit échouer");
        assert!(matches!(failed, ClientError::Remote(_)));
        assert_eq!(
            sync.current_cursor(),
            cursor_before_failure,
            "le curseur interne ne doit pas changer si open_stream_at échoue"
        );
    }
}

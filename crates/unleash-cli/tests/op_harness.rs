// SPDX-License-Identifier: Apache-2.0
//! Daemon de test de `unleash op` : double de contrat `unleash.ipc.v2`.
//!
//! Reprend le harnais de `unleash-client/tests/ipc_integration.rs` (salut `Hello`, cadrage des
//! trames, reçu, idempotence, `GetCommandReceipt`, `SubscribeEvents`) et applique l'ordre de
//! traitement d'`ipc-and-apis.md` : la lignée est contrôlée avant la recherche de reçu, même clé
//! et même empreinte rendent le reçu original, une autre empreinte rend `IdempotencyConflict`.
//! Il ne porte aucune règle métier : refus, états de reçus et résultats de lecture sont scriptés
//! par chaque test.

// Module inclus par plusieurs exécutables de test : chacun n'utilise qu'une partie de l'API.
#![allow(dead_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{HashMap, hash_map::RandomState};
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Notify, oneshot};
use unleash_domain::{
    AuthorityGeneration, CommandId, DaemonEpoch, DaemonInstanceId, OperationId, ReceiptId,
    Revision, Sequence, Sha256Digest, StreamId,
};
use unleash_platform::{
    bind_private_unix_listener, ensure_private_rendezvous_dir, verify_same_uid_peer,
};
use unleash_protocol::{
    CommandEnvelope, CommandReceipt, CommandReceiptInspection, ErrorCode, EventCausation,
    EventCursor, EventEnvelope, HelloRequest, HelloResponse, IpcError, LineageStatus,
    MAX_FRAME_BYTES, ProtocolVersion, QueryEnvelope, QueryResponse, ReasonCode, ReceiptState,
    RetryClass, Sensitivity, SubscribeEventsFrame, SubscribeEventsRequest,
    compute_command_digest_v2, from_json_str_strict,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

const MAX_BATCH_LIMIT: u32 = 10_000;

/// Reçu fictif : seule source de la crate pour un horodatage `DateTime<Utc>`.
const SAMPLE_RECEIPT: &str = r#"{
    "receipt_id": "00000000-4000-8000-0000-000000000ec1",
    "command_id": "00000000-4000-8000-0000-000000000c01",
    "accepted_at": "2026-11-25T12:00:00Z",
    "aggregate_id": "00000000-4000-8000-0000-000000000a01",
    "new_revision": 1,
    "operation_id": null,
    "state": "accepted",
    "event_cursor": {"stream_id": "00000000-4000-8000-0000-00000000057e", "sequence": 1}
}"#;

/// Identifiant de forme UUID v4, déterministe pour un numéro donné.
pub(crate) fn v4(number: u64) -> Uuid {
    Uuid::from_u128((0x0000_0000_4000_8000_u128 << 64) | u128::from(number))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Reçu engagé, tel que `GetCommandReceipt` le rend ; l'état courant peut évoluer par script.
struct StoredReceipt {
    digest: String,
    lineage: AuthorityGeneration,
    state: ReceiptState,
    receipt: CommandReceipt,
}

#[derive(Clone, Copy)]
enum NextReceiptInspection {
    DropConnection,
    Hang,
    RestoreLineage,
}

/// Comportements scriptés par un test ; aucun ne dérive d'une règle métier.
#[derive(Default)]
struct Script {
    command_refusal: Option<ScriptedRefusal>,
    query_results: HashMap<String, Value, RandomState>,
    commit_state: Option<ReceiptState>,
    receipt_timeline: HashMap<CommandId, Vec<ReceiptState>, RandomState>,
    duplicate_next_batch: bool,
    resync_as_error: bool,
    drop_next_command_reply: bool,
    next_receipt_inspection: Option<NextReceiptInspection>,
}

struct ScriptedRefusal {
    command_type: Option<String>,
    error: IpcError,
}

impl Script {
    fn take_receipt_connection_fault(&mut self) -> Option<NextReceiptInspection> {
        match self.next_receipt_inspection {
            Some(NextReceiptInspection::DropConnection | NextReceiptInspection::Hang) => {
                self.next_receipt_inspection.take()
            }
            Some(NextReceiptInspection::RestoreLineage) | None => None,
        }
    }
}

impl ScriptedRefusal {
    fn concerns(&self, command_type: &str) -> bool {
        self.command_type
            .as_deref()
            .is_none_or(|expected| expected == command_type)
    }
}

struct ServerState {
    authority_generation: AuthorityGeneration,
    stream_id: StreamId,
    effects: u64,
    last_sequence: u64,
    events: Vec<EventEnvelope>,
    receipts: HashMap<CommandId, StoredReceipt, RandomState>,
    commands: Vec<CommandEnvelope>,
    queries: Vec<QueryEnvelope>,
    subscriptions: Vec<SubscribeEventsRequest>,
    script: Script,
    sample: CommandReceipt,
}

enum Reply {
    Receipt(CommandReceipt),
    Error(IpcError),
}

enum Outcome {
    Events(SubscribeEventsFrame),
    Resync {
        stream_id: StreamId,
        current_watermark: EventCursor,
        reason: String,
    },
}

impl ServerState {
    fn new() -> Self {
        Self {
            authority_generation: AuthorityGeneration::from_uuid(v4(0xA11)),
            stream_id: StreamId::from_uuid(v4(0x57E)),
            effects: 0,
            last_sequence: 0,
            events: Vec::new(),
            receipts: HashMap::new(),
            commands: Vec::new(),
            queries: Vec::new(),
            subscriptions: Vec::new(),
            script: Script::default(),
            sample: from_json_str_strict(SAMPLE_RECEIPT).unwrap(),
        }
    }

    fn watermark(&self) -> EventCursor {
        EventCursor::new(self.stream_id, Sequence::new(self.last_sequence))
    }

    fn push_event(&mut self, event_type: &str, payload: Value) {
        self.last_sequence += 1;
        let sequence = self.last_sequence;
        let stamp = self.sample.accepted_at;
        self.events.push(EventEnvelope {
            event_id: v4(0xE000_0000 + sequence),
            stream_id: self.stream_id,
            sequence: Sequence::new(sequence),
            event_type: event_type.to_owned(),
            schema_version: 1,
            occurred_at: stamp,
            recorded_at: stamp,
            project_id: None,
            aggregate_id: v4(0xA01),
            aggregate_revision: Revision::new(sequence),
            actor_ref: String::from("client:local-user"),
            correlation_id: v4(0xC01),
            causation: EventCausation::from_command_receipt(ReceiptId::from_uuid(v4(
                0xB000_0000 + sequence
            ))),
            command_id: None,
            payload_hash: Sha256Digest::from_bytes(format!("{event_type}:{sequence}").as_bytes()),
            payload: if let Value::Object(fields) = payload {
                fields
            } else {
                serde_json::Map::new()
            },
            sensitivity: Sensitivity::Project,
        });
    }

    fn commit(&mut self, command: &CommandEnvelope, digest: String) -> CommandReceipt {
        self.effects += 1;
        self.push_event(
            "CommandCommitted",
            json!({"command_type": command.command_type}),
        );
        let state = self.script.commit_state.unwrap_or(ReceiptState::Accepted);
        let mut receipt = self.sample.clone();
        receipt.receipt_id = ReceiptId::from_uuid(v4(0x9000_0000 + self.effects));
        receipt.command_id = command.command_id;
        receipt.aggregate_id = command.aggregate_id;
        receipt.new_revision = command.expected_revision.next();
        receipt.operation_id = Some(OperationId::from_uuid(v4(0x8000_0001 + self.effects)));
        receipt.state = state;
        receipt.event_cursor = self.watermark();
        receipt.result_ref = None;
        self.receipts.insert(
            command.command_id,
            StoredReceipt {
                digest,
                lineage: self.authority_generation,
                state,
                receipt: receipt.clone(),
            },
        );
        receipt
    }

    /// Ordre du contrat : lignée, puis recherche par clé et empreinte, puis engagement.
    fn process_command(&mut self, command: &CommandEnvelope) -> Reply {
        self.commands.push(command.clone());
        if command.authority_generation != self.authority_generation {
            return Reply::Error(
                IpcError::from_reason(
                    ReasonCode::StaleAuthorityGeneration,
                    "Lignée d'autorité différente de la lignée active",
                )
                .with_command_id(command.command_id),
            );
        }
        let Ok(digest) = compute_command_digest_v2(command) else {
            return Reply::Error(invalid_argument("Empreinte canonique impossible"));
        };
        let digest = digest.as_prefixed_str();
        if let Some(stored) = self.receipts.get(&command.command_id) {
            if stored.digest == digest {
                return Reply::Receipt(stored.receipt.clone());
            }
            return Reply::Error(
                IpcError::new(
                    ErrorCode::IdempotencyConflict,
                    None,
                    "Même command_id avec un digest canonique différent",
                    RetryClass::Never,
                )
                .with_command_id(command.command_id),
            );
        }
        match self.script.command_refusal.take() {
            // Refus scripté pour une autre opération : il reste en attente.
            Some(refusal) if !refusal.concerns(&command.command_type) => {
                self.script.command_refusal = Some(refusal);
            }
            Some(refusal) => {
                let error = refusal.error;
                let error = if error.command_id.is_none() {
                    error.with_command_id(command.command_id)
                } else {
                    error
                };
                return Reply::Error(error);
            }
            None => {}
        }
        Reply::Receipt(self.commit(command, digest))
    }

    fn process_query(&mut self, query: &QueryEnvelope) -> Result<QueryResponse, IpcError> {
        self.queries.push(query.clone());
        let watermark = Some(self.watermark());
        if query.query_type != "GetCommandReceipt" {
            let result = self
                .script
                .query_results
                .get(&query.query_type)
                .cloned()
                .unwrap_or_else(|| json!({"ok": true}));
            return Ok(QueryResponse {
                request_id: query.request_id,
                watermark,
                result,
            });
        }
        let command_id = query
            .payload
            .get("command_id")
            .and_then(Value::as_str)
            .and_then(|raw| raw.parse::<CommandId>().ok())
            .ok_or_else(|| invalid_argument("Payload GetCommandReceipt invalide"))?;
        if matches!(
            self.script.next_receipt_inspection,
            Some(NextReceiptInspection::RestoreLineage)
        ) {
            self.script.next_receipt_inspection = None;
            self.authority_generation = AuthorityGeneration::from_uuid(v4(0xA12));
        }
        let scripted_state = self
            .script
            .receipt_timeline
            .get_mut(&command_id)
            .filter(|timeline| !timeline.is_empty())
            .map(|timeline| timeline.remove(0));
        let stored = self
            .receipts
            .get_mut(&command_id)
            .ok_or_else(|| missing_receipt(command_id))?;
        if let Some(state) = scripted_state {
            stored.state = state;
        }
        let lineage_status = if stored.lineage == self.authority_generation {
            LineageStatus::Current
        } else {
            LineageStatus::Historical
        };
        let mut receipt = stored.receipt.clone();
        receipt.state = stored.state;
        let inspection = CommandReceiptInspection {
            receipt,
            authority_generation: stored.lineage,
            lineage_status,
            provenance_ref: Some(String::from("test-journal")),
        };
        Ok(QueryResponse {
            request_id: query.request_id,
            watermark,
            result: serde_json::to_value(inspection).unwrap(),
        })
    }

    /// Prochain lot d'un abonnement : rattrapage depuis `sent_after`, vide sans rien de nouveau.
    fn next_batch(&mut self, request: &SubscribeEventsRequest, sent_after: &mut u64) -> Outcome {
        if request.stream_id != self.stream_id {
            return Outcome::Resync {
                stream_id: self.stream_id,
                current_watermark: self.watermark(),
                reason: String::from("stream_id restauré ou curseur expiré"),
            };
        }
        let mut batch: Vec<EventEnvelope> = self
            .events
            .iter()
            .filter(|event| event.sequence.as_u64() > *sent_after)
            .take(request.batch_limit as usize)
            .cloned()
            .collect();
        if let Some(first) = batch.first().cloned()
            && self.script.duplicate_next_batch
        {
            self.script.duplicate_next_batch = false;
            batch.push(first);
        }
        let max_sequence = batch
            .iter()
            .map(|event| event.sequence.as_u64())
            .max()
            .unwrap_or(*sent_after);
        *sent_after = max_sequence;
        Outcome::Events(SubscribeEventsFrame::Events {
            events: batch,
            cursor: EventCursor::new(request.stream_id, Sequence::new(max_sequence)),
        })
    }
}

fn invalid_argument(message: &str) -> IpcError {
    IpcError::new(ErrorCode::InvalidArgument, None, message, RetryClass::Never)
}

fn missing_receipt(command_id: CommandId) -> IpcError {
    IpcError::from_reason(
        ReasonCode::ResourceMissingOrHidden,
        "Reçu introuvable ou masqué",
    )
    .with_command_id(command_id)
}

struct Shared {
    state: Mutex<ServerState>,
    notify: Notify,
}

async fn read_frame(stream: &mut UnixStream) -> std::io::Result<Option<String>> {
    let mut header = [0u8; 4];
    match stream.read_exact(&mut header).await {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    }
    let length = u32::from_be_bytes(header) as usize;
    assert!(
        length <= MAX_FRAME_BYTES,
        "trame de test trop volumineuse : {length}"
    );
    let mut body = vec![0u8; length];
    stream.read_exact(&mut body).await?;
    Ok(Some(String::from_utf8(body).unwrap()))
}

async fn write_json(stream: &mut UnixStream, value: &Value) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(value).unwrap();
    let length = u32::try_from(bytes.len()).unwrap();
    stream.write_all(&length.to_be_bytes()).await?;
    stream.write_all(&bytes).await?;
    stream.flush().await
}

async fn run_subscription(
    stream: &mut UnixStream,
    shared: &Shared,
    request: SubscribeEventsRequest,
) -> std::io::Result<()> {
    if request.batch_limit == 0 || request.batch_limit > MAX_BATCH_LIMIT {
        let error = invalid_argument("batch_limit doit être compris entre 1 et 10000");
        return write_json(stream, &serde_json::to_value(error).unwrap()).await;
    }
    lock(&shared.state).subscriptions.push(request.clone());
    let mut sent_after = request.after_sequence.as_u64();
    loop {
        // Enregistré avant l'examen de l'état : aucune notification n'est perdue.
        let notified = shared.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let outcome = lock(&shared.state).next_batch(&request, &mut sent_after);
        let sent = match outcome {
            Outcome::Events(frame) => {
                let has_events = matches!(
                    &frame,
                    SubscribeEventsFrame::Events { events, .. } if !events.is_empty()
                );
                if has_events {
                    write_json(stream, &serde_json::to_value(&frame).unwrap()).await?;
                }
                has_events
            }
            Outcome::Resync {
                stream_id,
                current_watermark,
                reason,
            } => {
                let as_error = {
                    let mut state = lock(&shared.state);
                    let as_error = state.script.resync_as_error;
                    state.script.resync_as_error = false;
                    as_error
                };
                let value = if as_error {
                    serde_json::to_value(IpcError::from_reason(ReasonCode::CursorExpired, reason))
                } else {
                    serde_json::to_value(SubscribeEventsFrame::ResyncRequired {
                        stream_id,
                        current_watermark,
                        reason,
                    })
                }
                .unwrap();
                return write_json(stream, &value).await;
            }
        };
        if !sent {
            notified.await;
        }
    }
}

fn take_script_flag(shared: &Shared, select: impl FnOnce(&mut Script) -> &mut bool) -> bool {
    let mut state = lock(&shared.state);
    let flag = select(&mut state.script);
    std::mem::take(flag)
}

async fn handle_connection(mut stream: UnixStream, shared: Arc<Shared>) -> std::io::Result<()> {
    verify_same_uid_peer(&stream)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::PermissionDenied, error))?;
    let Some(hello) = read_frame(&mut stream).await? else {
        return Ok(());
    };
    from_json_str_strict::<HelloRequest>(&hello)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    let hello = {
        let state = lock(&shared.state);
        HelloResponse {
            protocol_version: ProtocolVersion,
            authority_generation: state.authority_generation,
            daemon_epoch: DaemonEpoch::new(1),
            daemon_instance_id: DaemonInstanceId::from_uuid(v4(0xD01)),
            stream_id: state.stream_id,
            max_frame_bytes: u32::try_from(MAX_FRAME_BYTES).unwrap(),
            suggested_segment_bytes: 32 * 1024,
            idempotency_retention_seconds: 604_800,
            capabilities: vec![String::from("core_v2"), String::from("events")],
        }
    };
    write_json(&mut stream, &serde_json::to_value(&hello).unwrap()).await?;
    while let Some(raw) = read_frame(&mut stream).await? {
        if let Ok(command) = from_json_str_strict::<CommandEnvelope>(&raw) {
            // La garde est libérée avant tout `await` : la tâche doit rester `Send`.
            let reply = lock(&shared.state).process_command(&command);
            if take_script_flag(&shared, |s| &mut s.drop_next_command_reply) {
                return Ok(());
            }
            match reply {
                Reply::Receipt(receipt) => {
                    write_json(&mut stream, &serde_json::to_value(&receipt).unwrap()).await?;
                    shared.notify.notify_waiters();
                }
                Reply::Error(error) => {
                    write_json(&mut stream, &serde_json::to_value(&error).unwrap()).await?;
                }
            }
            continue;
        }
        if let Ok(query) = from_json_str_strict::<QueryEnvelope>(&raw) {
            if query.query_type == "GetCommandReceipt" {
                let scripted = lock(&shared.state).script.take_receipt_connection_fault();
                match scripted {
                    Some(NextReceiptInspection::DropConnection) => return Ok(()),
                    Some(NextReceiptInspection::Hang) => {
                        tokio::select! {
                            () = tokio::time::sleep(Duration::from_secs(5)) => {}
                            _ = read_frame(&mut stream) => {}
                        }
                        return Ok(());
                    }
                    Some(NextReceiptInspection::RestoreLineage) | None => {}
                }
            }
            let reply = match lock(&shared.state).process_query(&query) {
                Ok(response) => serde_json::to_value(response),
                Err(error) => serde_json::to_value(error),
            }
            .unwrap();
            write_json(&mut stream, &reply).await?;
            continue;
        }
        if let Ok(request) = from_json_str_strict::<SubscribeEventsRequest>(&raw) {
            return run_subscription(&mut stream, &shared, request).await;
        }
        let error = invalid_argument("Trame inconnue du daemon de test");
        write_json(&mut stream, &serde_json::to_value(error).unwrap()).await?;
    }
    Ok(())
}

/// Daemon de test : un fil dédié porte le runtime Tokio, le fil du test pilote le binaire.
pub(crate) struct TestDaemon {
    socket_path: PathBuf,
    dir: PathBuf,
    shared: Arc<Shared>,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl TestDaemon {
    pub(crate) fn start() -> Self {
        let sandbox = local_test_dir("op").unwrap();
        let dir = sandbox.path().to_path_buf();
        let rendezvous = dir.join("rdv");
        ensure_private_rendezvous_dir(&rendezvous).unwrap();
        let socket_path = rendezvous.join("daemon.sock");
        let std_listener = bind_private_unix_listener(&socket_path).unwrap();
        std_listener.set_nonblocking(true).unwrap();
        let shared = Arc::new(Shared {
            state: Mutex::new(ServerState::new()),
            notify: Notify::new(),
        });
        let (stop, mut stopped) = oneshot::channel();
        let thread_shared = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name(String::from("op-test-daemon"))
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                runtime.block_on(async move {
                    // Le répertoire temporaire vit jusqu'à l'arrêt du daemon.
                    let _sandbox = sandbox;
                    let listener = UnixListener::from_std(std_listener).unwrap();
                    loop {
                        tokio::select! {
                            _ = &mut stopped => break,
                            accepted = listener.accept() => {
                                let Ok((stream, _)) = accepted else { break };
                                let shared = Arc::clone(&thread_shared);
                                tokio::spawn(async move {
                                    let _ = handle_connection(stream, shared).await;
                                });
                            }
                        }
                    }
                });
            })
            .unwrap();
        Self {
            socket_path,
            dir,
            shared,
            stop: Some(stop),
            thread: Some(thread),
        }
    }

    pub(crate) fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Répertoire temporaire du test (charges utiles, journaux).
    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    pub(crate) fn authority_generation(&self) -> AuthorityGeneration {
        lock(&self.shared.state).authority_generation
    }

    pub(crate) fn stream_id(&self) -> StreamId {
        lock(&self.shared.state).stream_id
    }

    /// Nombre d'effets engagés par le daemon.
    pub(crate) fn effects(&self) -> u64 {
        lock(&self.shared.state).effects
    }

    /// Trames de commande reçues, dans l'ordre.
    pub(crate) fn commands(&self) -> Vec<CommandEnvelope> {
        lock(&self.shared.state).commands.clone()
    }

    /// Requêtes de lecture reçues, dans l'ordre.
    pub(crate) fn queries(&self) -> Vec<QueryEnvelope> {
        lock(&self.shared.state).queries.clone()
    }

    /// Abonnements reçus, dans l'ordre.
    pub(crate) fn subscriptions(&self) -> Vec<SubscribeEventsRequest> {
        lock(&self.shared.state).subscriptions.clone()
    }

    /// Reçus originaux détenus par le daemon.
    pub(crate) fn receipts(&self) -> Vec<CommandReceipt> {
        lock(&self.shared.state)
            .receipts
            .values()
            .map(|stored| stored.receipt.clone())
            .collect()
    }

    /// Publie un événement durable et réveille les abonnés ; rend sa séquence.
    pub(crate) fn emit_event(&self, event_type: &str, payload: Value) -> u64 {
        let sequence = {
            let mut state = lock(&self.shared.state);
            state.push_event(event_type, payload);
            state.last_sequence
        };
        self.shared.notify.notify_waiters();
        sequence
    }

    pub(crate) fn set_query_result(&self, query_type: &str, result: Value) {
        lock(&self.shared.state)
            .script
            .query_results
            .insert(query_type.to_owned(), result);
    }

    /// Prochaine commande (de ce type, ou de n'importe quel type) refusée avant tout effet.
    pub(crate) fn refuse_next_command(&self, command_type: Option<&str>, error: IpcError) {
        lock(&self.shared.state).script.command_refusal = Some(ScriptedRefusal {
            command_type: command_type.map(str::to_owned),
            error,
        });
    }

    /// État porté par tout reçu engagé à partir de maintenant.
    pub(crate) fn set_commit_state(&self, state: ReceiptState) {
        lock(&self.shared.state).script.commit_state = Some(state);
    }

    /// États rendus par les prochaines inspections du reçu, une par lecture.
    pub(crate) fn script_receipt_states(&self, command_id: CommandId, states: &[ReceiptState]) {
        lock(&self.shared.state)
            .script
            .receipt_timeline
            .insert(command_id, states.to_vec());
    }

    /// Le prochain lot porte deux fois son premier événement (diffusion au moins une fois).
    pub(crate) fn duplicate_next_batch(&self) {
        lock(&self.shared.state).script.duplicate_next_batch = true;
    }

    /// La prochaine demande de resynchronisation part en erreur `IpcError`, pas en trame.
    pub(crate) fn resync_as_error(&self) {
        lock(&self.shared.state).script.resync_as_error = true;
    }

    /// Coupe la connexion immédiatement après le prochain traitement de commande, sans écrire le reçu.
    pub(crate) fn drop_next_command_reply(&self) {
        lock(&self.shared.state).script.drop_next_command_reply = true;
    }

    /// Coupe la connexion lors de la prochaine inspection `GetCommandReceipt`.
    pub(crate) fn drop_next_receipt_inspection(&self) {
        lock(&self.shared.state).script.next_receipt_inspection =
            Some(NextReceiptInspection::DropConnection);
    }

    /// Retarde la prochaine inspection `GetCommandReceipt` au-delà du délai court des tests.
    pub(crate) fn hang_next_receipt_inspection(&self) {
        lock(&self.shared.state).script.next_receipt_inspection = Some(NextReceiptInspection::Hang);
    }

    /// Change la lignée du daemon lors de la prochaine inspection `GetCommandReceipt` (`Historical`).
    pub(crate) fn restore_on_next_receipt_inspection(&self) {
        lock(&self.shared.state).script.next_receipt_inspection =
            Some(NextReceiptInspection::RestoreLineage);
    }

    /// Restauration : nouvelle lignée d'autorité et nouveau flux ; les reçus antérieurs deviennent historiques.
    pub(crate) fn restore(&self) -> (AuthorityGeneration, StreamId) {
        let mut state = lock(&self.shared.state);
        state.authority_generation = AuthorityGeneration::from_uuid(v4(0xA12));
        state.stream_id = StreamId::from_uuid(v4(0x57F));
        state.last_sequence = 0;
        state.events.clear();
        (state.authority_generation, state.stream_id)
    }
}

impl Drop for TestDaemon {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Sortie d'une invocation du vrai binaire `unleash`, `stdin` fermé.
pub(crate) struct Invocation {
    pub(crate) code: Option<i32>,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

pub(crate) fn run_unleash(socket: &Path, args: &[&str]) -> Invocation {
    let output = Process::new(env!("CARGO_BIN_EXE_unleash"))
        .arg("--socket")
        .arg(socket)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    Invocation {
        code: output.status.code(),
        stdout: String::from_utf8(output.stdout).unwrap(),
        stderr: String::from_utf8(output.stderr).unwrap(),
    }
}

pub(crate) fn run_unleash_timeout(socket: &Path, timeout_ms: u64, args: &[&str]) -> Invocation {
    let timeout_text = timeout_ms.to_string();
    let output = Process::new(env!("CARGO_BIN_EXE_unleash"))
        .arg("--socket")
        .arg(socket)
        .args(["--timeout-ms", &timeout_text])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    Invocation {
        code: output.status.code(),
        stdout: String::from_utf8(output.stdout).unwrap(),
        stderr: String::from_utf8(output.stderr).unwrap(),
    }
}

/// Document JSON unique : ni texte, ni second document, ni séquence d'échappement autour.
pub(crate) fn single_document(stdout: &str) -> Value {
    let mut documents = serde_json::Deserializer::from_str(stdout).into_iter::<Value>();
    let document = documents
        .next()
        .unwrap_or_else(|| panic!("stdout ne porte aucun document JSON : {stdout:?}"))
        .unwrap();
    let rest = stdout
        .get(documents.byte_offset()..)
        .unwrap_or_default()
        .trim();
    assert!(
        rest.is_empty(),
        "stdout porte autre chose qu'un document JSON unique : {rest:?}"
    );
    document
}

/// Une valeur JSON par ligne ; une ligne vide ou du texte libre est refusé.
pub(crate) fn ndjson(output: &str) -> Vec<Value> {
    output
        .lines()
        .map(|line| {
            serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("ligne NDJSON invalide ({error}) : {line:?}"))
        })
        .collect()
}

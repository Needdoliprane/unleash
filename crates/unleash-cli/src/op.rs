// SPDX-License-Identifier: Apache-2.0
//! Commande générique `unleash op` : joindre en ligne de commande toute opération que le daemon
//! accepte (`REQ-CLI-001`, `REQ-CLI-002`, `REQ-CLI-003`, `REQ-CLI-004`, `REQ-CLI-008`).
//!
//! ## Frontières
//! - Passe exclusivement par [`unleash_client::UnleashClient`].
//! - Aucune règle métier, aucune autorisation, aucune transition : un refus du daemon est restitué
//!   champ pour champ, et aucune opération n'est filtrée localement.
//! - `stdout` ne porte que des données : un document JSON par commande, une ligne NDJSON par
//!   enregistrement de `watch`. `stderr` porte les diagnostics, un objet JSON par ligne.
//! - Le binaire possède les flux et quitte au retour de [`delegate`].
//! - Un signal restitue le dernier curseur confirmé. Une ligne terminée en concurrence avec
//!   le signal peut être rejouée si son accusé n'est pas encore observable.

use std::collections::{HashSet, VecDeque, hash_map::RandomState};
use std::fs::File;
use std::io::{self, ErrorKind, Write};
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use clap::{ArgMatches, Args, FromArgMatches, Subcommand};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{FileType, fstat};
use rustix::io::Errno;
use serde_json::{Map, Value, json};
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt, Stderr, Stdout, stderr, stdout};
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use unleash_cli::resolve_socket_path;
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_domain::{AuthorityGeneration, CommandId, ProjectId, RequestId, Revision};
use unleash_protocol::{
    ClientKind, CommandEnvelope, CommandReceipt, ErrorCode, EventCursor, IpcError, MAX_FRAME_BYTES,
    ProtocolError, ProtocolVersion, QueryEnvelope, ReasonCode, ReceiptState, SubscribeEventsFrame,
    SubscribeEventsRequest, from_json_str_strict, parse_json_value_strict,
};
use uuid::Uuid;

/// Taille de lot demandée à `SubscribeEvents`.
const WATCH_BATCH_LIMIT: u32 = 128;
/// Borne chaque écriture native avant de vérifier de nouveau si la ligne est attendue.
const WATCH_WRITE_BYTES: usize = 16 * 1024;
/// Intervalle entre deux vérifications de l'accusé sur une sortie non bloquante saturée.
const WATCH_WRITE_READY_WAIT: Timespec = Timespec {
    tv_sec: 0,
    tv_nsec: 20_000_000,
};
/// Fenêtre de déduplication des identifiants d'événements déjà rendus.
const DEDUPLICATION_WINDOW: usize = 4096;
/// Intervalle entre deux inspections de reçu pendant `--wait`.
const RECEIPT_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Code de sortie de `unleash op` (contrat non interactif de F015, README de la crate).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpExit {
    /// Lecture réussie, ou acceptation explicite d'une commande (`state=accepted`).
    Success = 0,
    /// Sortie de données impossible à écrire.
    Output = 1,
    /// Usage ou entrée invalide, protocole incompatible, ressource introuvable ou masquée.
    Usage = 2,
    /// Authentification ou autorisation refusée.
    Denied = 3,
    /// Conflit de révision, d'idempotence ou de lignée.
    Conflict = 4,
    /// Daemon ou transport indisponible.
    Unavailable = 5,
    /// Résultat métier échoué, rejeté ou bloqué, constaté par le reçu ou pendant `--wait`.
    BusinessFailure = 6,
    /// Délai client dépassé ou issue restant à inspecter.
    Unknown = 7,
    /// Ressource occupée, quota, resynchronisation requise ou défaillance interne.
    Busy = 8,
}

impl From<OpExit> for ExitCode {
    fn from(code: OpExit) -> Self {
        Self::from(code as u8)
    }
}

/// Échec d'une exécution `unleash op`.
#[derive(Debug, Error)]
enum OpError {
    /// Argument local invalide, refusé avant tout échange avec le daemon.
    #[error("Argument `unleash op` invalide : {0}")]
    Argument(String),

    /// Refus du daemon, restitué champ pour champ.
    #[error(
        "Refus du daemon {code} ({reason}) : {message}",
        code = .0.code.as_str(),
        reason = .0.reason_code.as_ref().map_or("sans raison", ReasonCode::as_str),
        message = .0.message
    )]
    Refused(IpcError),

    /// Daemon ou transport indisponible, sans effet à inspecter.
    #[error("Daemon ou transport indisponible : {detail}")]
    Unavailable {
        /// Cause observée.
        detail: String,
    },

    /// Issue d'une commande envoyée restant à inspecter par `unleash op receipt`.
    #[error("Issue de la commande {command_id} restant à inspecter : {detail}")]
    Unknown {
        /// Identifiant à utiliser pour retrouver le reçu.
        command_id: CommandId,
        /// Cause observée.
        detail: String,
    },

    /// Sortie de données impossible à écrire.
    #[error("Écriture de la sortie de données impossible : {0}")]
    Output(#[source] std::io::Error),

    /// Le consommateur de `stdout` a fermé le flux : fin normale, sans diagnostic.
    #[error("Le consommateur de la sortie a fermé le flux")]
    ConsumerClosed,

    /// Document JSON impossible à sérialiser.
    #[error("Sérialisation JSON impossible : {0}")]
    Json(#[from] serde_json::Error),
}

impl OpError {
    fn exit(&self) -> OpExit {
        match self {
            Self::Argument(_) => OpExit::Usage,
            Self::Refused(refusal) => refused_exit(refusal),
            Self::Unavailable { .. } => OpExit::Unavailable,
            Self::Unknown { .. } => OpExit::Unknown,
            Self::Output(_) | Self::Json(_) => OpExit::Output,
            Self::ConsumerClosed => OpExit::Success,
        }
    }
}

/// Code de sortie d'un refus, selon la classe rendue par le daemon.
fn refused_exit(refusal: &IpcError) -> OpExit {
    match refusal.code {
        ErrorCode::InvalidArgument
        | ErrorCode::NotFoundOrHidden
        | ErrorCode::ProtocolIncompatible => OpExit::Usage,
        ErrorCode::AuthenticationFailed | ErrorCode::CapabilityDenied | ErrorCode::ScopeDenied => {
            OpExit::Denied
        }
        ErrorCode::RevisionConflict | ErrorCode::IdempotencyConflict | ErrorCode::StaleFence => {
            OpExit::Conflict
        }
        ErrorCode::ContractViolation
            if refusal.reason_code == Some(ReasonCode::IdempotencyWindowExpired) =>
        {
            OpExit::Conflict
        }
        ErrorCode::BudgetExceeded
        | ErrorCode::IsolationUnavailable
        | ErrorCode::ContractViolation => OpExit::BusinessFailure,
        ErrorCode::ResourceBusy
        | ErrorCode::RateLimited
        | ErrorCode::ResyncRequired
        | ErrorCode::InternalFailure => OpExit::Busy,
        // Issue inconnue signalée par le daemon ou classe ajoutée après cette version du client.
        _ => OpExit::Unknown,
    }
}

/// Code de sortie d'un reçu observé.
fn receipt_exit(receipt: &CommandReceipt) -> OpExit {
    match receipt.state {
        ReceiptState::Completed | ReceiptState::Accepted => OpExit::Success,
        ReceiptState::Blocked | ReceiptState::Rejected => OpExit::BusinessFailure,
        // État inconnu de cette version du client.
        _ => OpExit::Unknown,
    }
}

/// Moment d'un échec de transport : seul un envoi de commande laisse une issue à inspecter.
#[derive(Debug, Clone, Copy)]
enum Phase {
    Connect,
    Read,
    Command(CommandId),
}

fn frame_too_large(length: u32, max: u32) -> String {
    format!(
        "trame de {length} octets au-delà du plafond de {max} octets annoncé par le daemon ; \
         réduisez la charge utile ou paginez"
    )
}

fn classify(error: ClientError, phase: Phase) -> OpError {
    match error {
        ClientError::Remote(refusal) => OpError::Refused(refusal),
        ClientError::Protocol(ProtocolError::ProtocolIncompatible { version }) => {
            OpError::Argument(format!("version de protocole incompatible : {version}"))
        }
        ClientError::Protocol(ProtocolError::FrameTooLarge { length, max }) => {
            OpError::Argument(frame_too_large(length, max))
        }
        other => match phase {
            Phase::Command(command_id) => OpError::Unknown {
                command_id,
                detail: other.to_string(),
            },
            Phase::Connect | Phase::Read => OpError::Unavailable {
                detail: other.to_string(),
            },
        },
    }
}

/// Identifiants rendus avec tout diagnostic.
#[derive(Debug, Default)]
struct Context {
    operation: Option<String>,
    request_id: Option<RequestId>,
}

/// Diagnostic d'échec : le refus du daemon garde ses champs du fil, jamais reformulés.
fn failure(error: &OpError, context: &Context) -> Value {
    let mut fields = Map::new();
    fields.insert(String::from("error"), Value::String(error.to_string()));
    fields.insert(String::from("exit_code"), json!(error.exit() as u8));
    if let OpError::Refused(refusal) = error
        && let Value::Object(wire) = serde_json::to_value(refusal).unwrap_or(Value::Null)
    {
        fields.extend(wire);
    }
    if let Some(operation) = &context.operation {
        fields.insert(String::from("operation"), Value::String(operation.clone()));
    }
    if let Some(request_id) = &context.request_id {
        fields.insert(String::from("request_id"), json!(request_id));
    }
    Value::Object(fields)
}

struct WatchLine {
    bytes: Vec<u8>,
    completed: oneshot::Sender<io::Result<()>>,
}

/// Écrivain du processus CLI pour un pipe ou socket hérité. Une ligne attend son accusé
/// d'écriture avant la suivante.
struct WatchStdout {
    requests: mpsc::Sender<WatchLine>,
    worker: JoinHandle<()>,
}

impl WatchStdout {
    fn open() -> io::Result<Option<Self>> {
        let descriptor = io::stdout().as_fd().try_clone_to_owned()?;
        let file_type = FileType::from_raw_mode(fstat(&descriptor)?.st_mode);
        if !matches!(file_type, FileType::Fifo | FileType::Socket) {
            return Ok(None);
        }

        let (requests, mut lines) = mpsc::channel::<WatchLine>(1);
        let worker = thread::Builder::new()
            .name(String::from("unleash-watch-stdout"))
            .spawn(move || {
                let mut output = File::from(descriptor);
                while let Some(line) = lines.blocking_recv() {
                    let result = write_watch_line(&mut output, &line);
                    if line.completed.send(result).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Some(Self { requests, worker }))
    }

    async fn write(&mut self, bytes: Vec<u8>) -> io::Result<()> {
        let (completed, response) = oneshot::channel();
        self.requests
            .send(WatchLine { bytes, completed })
            .await
            .map_err(|_| io::Error::other("écrivain de watch arrêté"))?;
        response
            .await
            .map_err(|_| io::Error::other("écriture de la ligne de watch non confirmée"))?
    }

    async fn finish(self, interrupted: bool) {
        let Self { requests, worker } = self;
        drop(requests);
        if !interrupted {
            let _ = tokio::task::spawn_blocking(move || worker.join()).await;
        }
        // À l'interruption, le binaire quitte. Le processus possède l'appel système
        // éventuellement encore bloqué, et la file fermée interdit une nouvelle ligne.
    }
}

fn write_watch_line(out: &mut File, line: &WatchLine) -> io::Result<()> {
    let mut remaining = line.bytes.as_slice();
    while !remaining.is_empty() {
        if line.completed.is_closed() {
            return Err(ErrorKind::Interrupted.into());
        }
        let (chunk, _) = remaining.split_at(remaining.len().min(WATCH_WRITE_BYTES));
        match out.write(chunk) {
            Ok(0) => return Err(ErrorKind::WriteZero.into()),
            Ok(count) => remaining = remaining.split_at(count).1,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                let mut descriptors = [PollFd::new(out, PollFlags::OUT)];
                if let Err(error) = poll(&mut descriptors, Some(&WATCH_WRITE_READY_WAIT))
                    && error != Errno::INTR
                {
                    return Err(error.into());
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

enum DataOutput {
    Standard(Stdout),
    Watch(WatchStdout),
}

/// Flux d'une exécution : données sur `out`, diagnostics sur `err`.
struct Streams {
    out: DataOutput,
    err: Stderr,
}

impl Streams {
    /// Écrit un document sur une ligne et le livre immédiatement.
    async fn data(&mut self, document: &Value) -> Result<(), OpError> {
        let mut line = serde_json::to_vec(document)?;
        line.push(b'\n');
        let written = match &mut self.out {
            DataOutput::Standard(out) => match out.write_all(&line).await {
                Ok(()) => out.flush().await,
                Err(error) => Err(error),
            },
            DataOutput::Watch(out) => out.write(line).await,
        };
        written.map_err(|error| match error.kind() {
            ErrorKind::BrokenPipe => OpError::ConsumerClosed,
            _ => OpError::Output(error),
        })
    }

    /// Écrit un diagnostic sans changer l'issue de l'exécution.
    async fn diagnostic(&mut self, diagnostic: &Value) {
        if let Ok(mut line) = serde_json::to_vec(diagnostic) {
            line.push(b'\n');
            let _ = self.err.write_all(&line).await;
            let _ = self.err.flush().await;
        }
    }
}

/// En-tête commun à chaque enregistrement de `watch` : version, nature et curseur.
fn head(kind: &str, cursor: EventCursor) -> Map<String, Value> {
    Map::from_iter([
        (
            String::from("protocol_version"),
            Value::String(String::from(ProtocolVersion.as_str())),
        ),
        (String::from("kind"), Value::String(String::from(kind))),
        (String::from("cursor"), json!(cursor)),
    ])
}

/// Identifiants d'événements déjà rendus, sur une fenêtre bornée.
#[derive(Debug, Default)]
struct Seen {
    ids: HashSet<Uuid, RandomState>,
    order: VecDeque<Uuid>,
}

impl Seen {
    fn already(&mut self, event_id: Uuid) -> bool {
        if !self.ids.insert(event_id) {
            return true;
        }
        self.order.push_back(event_id);
        if self.order.len() > DEDUPLICATION_WINDOW
            && let Some(oldest) = self.order.pop_front()
        {
            self.ids.remove(&oldest);
        }
        false
    }
}

#[derive(Subcommand)]
enum OpEntry {
    /// Exécute une opération du catalogue IPC ou suit le flux d'événements.
    Op {
        /// Action à exécuter.
        #[command(subcommand)]
        action: OpCommand,
    },
}

/// Sous-commandes de `unleash op`.
#[derive(Debug, Clone, Subcommand)]
enum OpCommand {
    /// Envoie une lecture et rend sa réponse.
    Query {
        /// Nom canonique de l'opération de lecture (ex. `GetProject`).
        operation: String,
        /// Projet porté par l'enveloppe de lecture.
        #[arg(long)]
        project: Option<Uuid>,
        /// Objet JSON lu dans `@fichier`.
        #[arg(long)]
        payload: Option<String>,
    },
    /// Envoie une mutation et rend son reçu.
    Command {
        /// Nom canonique de l'opération mutante (ex. `PauseMission`).
        operation: String,
        /// Cible et identité de la commande.
        #[command(flatten)]
        options: CommandOptions,
    },
    /// Lit un reçu par `GetCommandReceipt`.
    Receipt {
        /// Identifiant de la commande.
        command_id: Uuid,
    },
    /// Suit le flux `SubscribeEvents`, une ligne NDJSON par enregistrement.
    Watch {
        /// Curseur de reprise, tel que rendu par chaque ligne de `watch`.
        #[arg(long)]
        after: Option<String>,
    },
}

/// Cible et identité d'une commande `unleash op command`.
#[derive(Debug, Clone, Args)]
struct CommandOptions {
    /// Agrégat ciblé par la commande.
    #[arg(long)]
    aggregate: Uuid,
    /// Révision attendue de l'agrégat (0 pour une création).
    #[arg(long)]
    expected_revision: u64,
    /// Projet porté par l'enveloppe.
    #[arg(long)]
    project: Option<Uuid>,
    /// Objet JSON lu dans `@fichier`.
    #[arg(long)]
    payload: Option<String>,
    /// Clé d'idempotence à fournir avec sa lignée d'origine. Générée si omise.
    #[arg(long)]
    command_id: Option<Uuid>,
    /// Lignée d'origine d'une commande rejouée ; jamais recopiée depuis `Hello`.
    #[arg(long, requires = "command_id")]
    authority_generation: Option<Uuid>,
    /// Suit la commande jusqu'à un état terminal, une erreur ou le délai `--timeout-ms`.
    #[arg(long)]
    wait: bool,
}

pub(super) fn with_subcommand(command: clap::Command) -> clap::Command {
    OpEntry::augment_subcommands(command)
}

/// Exécute `unleash op` quand c'est la commande demandée et rend son code de sortie.
///
/// Toute autre commande reste traitée par [`unleash_cli::run_cli`].
pub(super) async fn delegate(arguments: &mut ArgMatches) -> Option<ExitCode> {
    if !OpEntry::has_subcommand(arguments.subcommand_name()?) {
        return None;
    }
    let OpEntry::Op { action } =
        OpEntry::from_arg_matches_mut(arguments).unwrap_or_else(|error| error.exit());
    let socket = arguments.get_one::<PathBuf>("socket").map(PathBuf::as_path);
    let timeout_ms = arguments
        .get_one::<u64>("timeout_ms")
        .copied()
        .unwrap_or_default();
    let timeout = Duration::from_millis(timeout_ms.max(100));
    let mut streams = Streams {
        out: DataOutput::Standard(stdout()),
        err: stderr(),
    };
    let mut context = Context::default();
    let outcome = run(socket, timeout, &action, &mut streams, &mut context).await;
    let watch_interrupted = matches!(&outcome, Ok(OpExit::Success));
    let exit = match outcome {
        Ok(code) => code.into(),
        Err(OpError::ConsumerClosed) => OpExit::Success.into(),
        Err(error) => {
            streams.diagnostic(&failure(&error, &context)).await;
            error.exit().into()
        }
    };
    if let DataOutput::Watch(stdout) = streams.out {
        stdout.finish(watch_interrupted).await;
    }
    Some(exit)
}

async fn resolve_socket(explicit: Option<&Path>) -> Result<PathBuf, OpError> {
    let Some(path) = explicit else {
        return match tokio::task::spawn_blocking(|| resolve_socket_path(None)).await {
            Ok(Ok(path)) => Ok(path),
            Ok(Err(error)) => Err(OpError::Unavailable {
                detail: error.to_string(),
            }),
            Err(error) => Err(OpError::Unavailable {
                detail: format!("résolution du chemin du socket interrompue : {error}"),
            }),
        };
    };
    Ok(path.to_path_buf())
}

/// Action dont les arguments locaux sont validés, avant tout échange avec le daemon.
enum Prepared {
    Query {
        operation: String,
        project: Option<Uuid>,
        payload: Map<String, Value>,
    },
    Command(PreparedCommand),
    Receipt {
        command_id: CommandId,
    },
    Watch {
        start: Option<EventCursor>,
    },
}

struct PreparedCommand {
    operation: String,
    aggregate: Uuid,
    expected_revision: Revision,
    project: Option<ProjectId>,
    explicit_identity: Option<(CommandId, AuthorityGeneration)>,
    payload: Map<String, Value>,
    wait: bool,
}

async fn run(
    explicit_socket: Option<&Path>,
    timeout: Duration,
    action: &OpCommand,
    streams: &mut Streams,
    context: &mut Context,
) -> Result<OpExit, OpError> {
    let prepared = match action {
        OpCommand::Query {
            operation,
            project,
            payload,
        } => Prepared::Query {
            operation: operation.clone(),
            project: *project,
            payload: read_payload(payload.as_deref()).await?,
        },
        OpCommand::Command { operation, options } => {
            let explicit_identity = match (options.command_id, options.authority_generation) {
                (Some(id), Some(generation)) => Some((
                    CommandId::from_uuid(id),
                    AuthorityGeneration::from_uuid(generation),
                )),
                (None, None) => None,
                _ => {
                    return Err(OpError::Argument(String::from(
                        "--command-id et --authority-generation doivent être fournis ensemble",
                    )));
                }
            };
            Prepared::Command(PreparedCommand {
                operation: operation.clone(),
                aggregate: options.aggregate,
                expected_revision: Revision::new(options.expected_revision),
                project: options.project.map(ProjectId::from_uuid),
                explicit_identity,
                payload: read_payload(options.payload.as_deref()).await?,
                wait: options.wait,
            })
        }
        OpCommand::Receipt { command_id } => Prepared::Receipt {
            command_id: CommandId::from_uuid(*command_id),
        },
        OpCommand::Watch { after } => Prepared::Watch {
            start: after.as_deref().map(parse_cursor).transpose()?,
        },
    };
    let socket = resolve_socket(explicit_socket).await?;
    let config = ClientConfig::new(socket, ClientKind::Cli, env!("CARGO_PKG_VERSION"))
        .with_timeouts(timeout, timeout);
    let mut client = UnleashClient::connect(config)
        .await
        .map_err(|error| classify(error, Phase::Connect))?;
    match prepared {
        Prepared::Query {
            operation,
            project,
            payload,
        } => {
            context.operation = Some(operation.clone());
            query(&mut client, streams, context, &operation, project, payload).await
        }
        Prepared::Command(request) => {
            context.operation = Some(request.operation.clone());
            command(&mut client, streams, context, request, timeout).await
        }
        Prepared::Receipt { command_id } => {
            context.operation = Some(String::from("GetCommandReceipt"));
            receipt(&mut client, streams, context, command_id).await
        }
        Prepared::Watch { start } => {
            context.operation = Some(String::from("SubscribeEvents"));
            watch(&mut client, streams, context, start).await
        }
    }
}

/// Lit `@fichier` : objet JSON strict. Aucune valeur littérale n'est acceptée sur la ligne de
/// commande, où un secret serait visible.
async fn read_payload(argument: Option<&str>) -> Result<Map<String, Value>, OpError> {
    let Some(argument) = argument else {
        return Ok(Map::new());
    };
    let path = argument.strip_prefix('@').ok_or_else(|| {
        OpError::Argument(String::from(
            "--payload exige @<fichier> ; aucune valeur littérale n'est acceptée",
        ))
    })?;
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|error| OpError::Argument(format!("charge utile {path:?} illisible : {error}")))?;
    let limit = u64::try_from(MAX_FRAME_BYTES + 1).unwrap_or(u64::MAX);
    let mut bytes = Vec::new();
    file.take(limit)
        .read_to_end(&mut bytes)
        .await
        .map_err(|error| OpError::Argument(format!("charge utile {path:?} illisible : {error}")))?;
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(OpError::Argument(format!(
            "charge utile {path:?} au-delà du plafond de {MAX_FRAME_BYTES} octets"
        )));
    }
    let raw = std::str::from_utf8(&bytes)
        .map_err(|error| OpError::Argument(format!("charge utile {path:?} illisible : {error}")))?;
    let value = parse_json_value_strict(raw).map_err(|error| {
        OpError::Argument(format!("charge utile {path:?} : JSON invalide ({error})"))
    })?;
    match value {
        Value::Object(payload) => Ok(payload),
        other => Err(OpError::Argument(format!(
            "charge utile {path:?} : objet JSON attendu, pas {}",
            json_kind(&other)
        ))),
    }
}

/// Nature d'une valeur JSON, pour un message d'erreur sans contenu.
fn json_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "booléen",
        Value::Number(_) => "nombre",
        Value::String(_) => "chaîne",
        Value::Array(_) => "tableau",
        Value::Object(_) => "objet",
    }
}

fn parse_cursor(raw: &str) -> Result<EventCursor, OpError> {
    from_json_str_strict(raw).map_err(|_| {
        OpError::Argument(format!(
            "--after exige le curseur rendu par `watch` (objet JSON {{\"stream_id\",\"sequence\"}}) ; reçu : {:?}",
            raw.chars().take(120).collect::<String>()
        ))
    })
}

async fn query(
    client: &mut UnleashClient,
    streams: &mut Streams,
    context: &mut Context,
    operation: &str,
    project: Option<Uuid>,
    payload: Map<String, Value>,
) -> Result<OpExit, OpError> {
    let request_id = RequestId::from_uuid(Uuid::new_v4());
    context.request_id = Some(request_id);
    let envelope = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id,
        query_type: operation.to_owned(),
        project_id: project.map(ProjectId::from_uuid),
        payload,
    };
    let response = client
        .query(&envelope)
        .await
        .map_err(|error| classify(error, Phase::Read))?;
    streams
        .data(&json!({
            "protocol_version": ProtocolVersion.as_str(),
            "request_id": request_id,
            "operation": operation,
            "watermark": response.watermark,
            "result": response.result,
        }))
        .await?;
    Ok(OpExit::Success)
}

async fn receipt(
    client: &mut UnleashClient,
    streams: &mut Streams,
    context: &mut Context,
    command_id: CommandId,
) -> Result<OpExit, OpError> {
    let request_id = RequestId::from_uuid(Uuid::new_v4());
    context.request_id = Some(request_id);
    let inspection = client
        .get_command_receipt(request_id, command_id)
        .await
        .map_err(|error| classify(error, Phase::Read))?;
    let code = receipt_exit(&inspection.receipt);
    streams
        .data(&json!({
            "protocol_version": ProtocolVersion.as_str(),
            "request_id": request_id,
            "operation": "GetCommandReceipt",
            "result": inspection,
        }))
        .await?;
    Ok(code)
}

async fn command(
    client: &mut UnleashClient,
    streams: &mut Streams,
    context: &mut Context,
    request: PreparedCommand,
    timeout: Duration,
) -> Result<OpExit, OpError> {
    let (command_id, authority_generation) = request.explicit_identity.unwrap_or_else(|| {
        (
            CommandId::from_uuid(Uuid::new_v4()),
            client.hello().authority_generation,
        )
    });
    let envelope = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_uuid(Uuid::new_v4()),
        command_id,
        authority_generation,
        actor_ref: None,
        project_id: request.project,
        aggregate_id: request.aggregate,
        expected_revision: request.expected_revision,
        command_type: request.operation,
        payload: request.payload,
    };
    context.request_id = Some(envelope.request_id);
    let mut receipt = client
        .send_command(&envelope)
        .await
        .map_err(|error| classify(error, Phase::Command(command_id)))?;
    let mut code = receipt_exit(&receipt);
    if request.wait && receipt.state == ReceiptState::Accepted {
        match follow(client, command_id, timeout, receipt.clone()).await {
            Followed::Terminal(latest) => {
                receipt = latest;
                code = receipt_exit(&receipt);
            }
            Followed::Pending(latest) => {
                receipt = latest;
                streams.data(&command_document(&envelope, &receipt)).await?;
                streams
                    .diagnostic(&json!({
                        "diagnostic": "wait_timeout",
                        "command_id": command_id,
                        "operation_id": receipt.operation_id,
                        "receipt_state": receipt.state,
                        "timeout_ms": u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                    }))
                    .await;
                return Ok(OpExit::Unknown);
            }
            Followed::Failed(latest, error) => {
                receipt = latest;
                streams.data(&command_document(&envelope, &receipt)).await?;
                return Err(error);
            }
        }
    }
    streams.data(&command_document(&envelope, &receipt)).await?;
    Ok(code)
}

fn command_document(envelope: &CommandEnvelope, receipt: &CommandReceipt) -> Value {
    json!({
        "protocol_version": ProtocolVersion.as_str(),
        "request_id": envelope.request_id,
        "operation": envelope.command_type,
        "command_id": envelope.command_id,
        "authority_generation": envelope.authority_generation,
        "receipt": receipt,
    })
}

enum Followed {
    Terminal(CommandReceipt),
    Pending(CommandReceipt),
    Failed(CommandReceipt, OpError),
}

/// Suit un reçu accepté en le réinspectant, sans jamais annuler ni réémettre la commande.
async fn follow(
    client: &mut UnleashClient,
    command_id: CommandId,
    timeout: Duration,
    mut latest: CommandReceipt,
) -> Followed {
    let deadline = Instant::now() + timeout;
    loop {
        let request_id = RequestId::from_uuid(Uuid::new_v4());
        let inspection =
            tokio::time::timeout_at(deadline, client.get_command_receipt(request_id, command_id))
                .await;
        match inspection {
            Ok(Ok(found)) => {
                latest = found.receipt;
                if latest.state != ReceiptState::Accepted {
                    return Followed::Terminal(latest);
                }
            }
            Ok(Err(error)) => return Followed::Failed(latest, classify(error, Phase::Read)),
            Err(_) => return Followed::Pending(latest),
        }
        let next_poll = (Instant::now() + RECEIPT_POLL_INTERVAL).min(deadline);
        tokio::time::sleep_until(next_poll).await;
    }
}

async fn wait_signal(signal: Option<&mut Signal>) {
    match signal {
        Some(signal) => {
            signal.recv().await;
        }
        None => std::future::pending::<()>().await,
    }
}

async fn watch_signal(
    interrupt: &mut Option<Signal>,
    terminate: &mut Option<Signal>,
) -> &'static str {
    tokio::select! {
        () = wait_signal(interrupt.as_mut()) => "interrupt",
        () = wait_signal(terminate.as_mut()) => "terminate",
    }
}

/// Arrêt demandé : le curseur atteint est rendu sur `stderr` pour la reprise.
async fn interrupted(streams: &mut Streams, cursor: EventCursor, name: &str) -> OpExit {
    streams
        .diagnostic(&json!({
            "diagnostic": "interrupted",
            "signal": name,
            "cursor": cursor,
        }))
        .await;
    OpExit::Success
}

async fn on_frame(
    frame: Result<Option<SubscribeEventsFrame>, ClientError>,
    cursor: &mut EventCursor,
    seen: &mut Seen,
    streams: &mut Streams,
) -> Result<Option<OpExit>, OpError> {
    match frame {
        Ok(Some(SubscribeEventsFrame::Events { events, .. })) => {
            for event in events {
                if seen.already(event.event_id) {
                    continue;
                }
                let delivered = EventCursor::new(event.stream_id, event.sequence);
                let mut record = head("event", delivered);
                record.insert(String::from("event"), json!(event));
                streams.data(&Value::Object(record)).await?;
                *cursor = delivered;
            }
            Ok(None)
        }
        Ok(Some(SubscribeEventsFrame::ResyncRequired {
            stream_id,
            current_watermark,
            reason,
        })) => {
            let mut record = head("resync_required", *cursor);
            record.insert(String::from("stream_id"), json!(stream_id));
            record.insert(String::from("current_watermark"), json!(current_watermark));
            record.insert(String::from("reason"), Value::String(reason));
            streams.data(&Value::Object(record)).await?;
            Ok(Some(OpExit::Busy))
        }
        Ok(Some(_)) => Err(OpError::Unavailable {
            detail: String::from("trame d'abonnement d'un type inconnu de ce client"),
        }),
        Ok(None) => Err(OpError::Unavailable {
            detail: String::from(
                "le daemon a fermé le flux d'événements sans demande de resynchronisation",
            ),
        }),
        Err(ClientError::Remote(refusal)) if refusal.code == ErrorCode::ResyncRequired => {
            let mut record = head("resync_required", *cursor);
            record.insert(String::from("error"), serde_json::to_value(&refusal)?);
            streams.data(&Value::Object(record)).await?;
            Ok(Some(OpExit::Busy))
        }
        Err(error) => Err(classify(error, Phase::Read)),
    }
}

async fn watch(
    client: &mut UnleashClient,
    streams: &mut Streams,
    context: &mut Context,
    after: Option<EventCursor>,
) -> Result<OpExit, OpError> {
    // Sans curseur : position courante du journal, lue avec la vue transactionnelle.
    let start = if let Some(cursor) = after {
        cursor
    } else {
        let request_id = RequestId::from_uuid(Uuid::new_v4());
        context.request_id = Some(request_id);
        client
            .get_state_snapshot(request_id, None, Map::new())
            .await
            .map_err(|error| classify(error, Phase::Read))?
            .1
    };
    let mut reader = client
        .subscribe_events(&SubscribeEventsRequest {
            stream_id: start.stream_id,
            after_sequence: start.sequence,
            project_id: None,
            aggregate_id: None,
            batch_limit: WATCH_BATCH_LIMIT,
        })
        .await
        .map_err(|error| classify(error, Phase::Read))?;
    let mut cursor = start;
    if let Some(out) = WatchStdout::open().map_err(OpError::Output)? {
        streams.out = DataOutput::Watch(out);
    }
    let interruptible_output = matches!(&streams.out, DataOutput::Watch(_));
    let mut interrupt = signal(SignalKind::interrupt()).ok();
    let mut terminate = signal(SignalKind::terminate()).ok();
    let started = Value::Object(head("started", cursor));
    tokio::select! {
        biased;
        result = streams.data(&started) => result?,
        name = watch_signal(&mut interrupt, &mut terminate), if interruptible_output => {
            return Ok(interrupted(streams, cursor, name).await);
        }
    }

    let mut seen = Seen::default();
    loop {
        let frame = tokio::select! {
            frame = reader.next_frame() => frame,
            name = watch_signal(&mut interrupt, &mut terminate) => {
                return Ok(interrupted(streams, cursor, name).await);
            }
        };
        let result = tokio::select! {
            biased;
            result = on_frame(frame, &mut cursor, &mut seen, streams) => result?,
            name = watch_signal(&mut interrupt, &mut terminate), if interruptible_output => {
                return Ok(interrupted(streams, cursor, name).await);
            }
        };
        if let Some(code) = result {
            return Ok(code);
        }
    }
}

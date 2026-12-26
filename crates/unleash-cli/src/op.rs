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
use unleash_cli::{CliError, resolve_socket_path};
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_domain::{AuthorityGeneration, CommandId, ProjectId, RequestId, Revision};
use unleash_platform::PlatformError;
use unleash_protocol::{
    ClientKind, CommandEnvelope, CommandReceipt, ErrorCode, EventCursor, IpcError, LineageStatus,
    MAX_FRAME_BYTES, ProtocolError, ProtocolVersion, QueryEnvelope, ReasonCode, ReceiptState,
    RetryClass, SubscribeEventsFrame, SubscribeEventsRequest, from_json_str_strict,
    parse_json_value_strict,
};
use uuid::Uuid;

use crate::{
    CliExit as OpExit, client_error_exit, ipc_error_exit, platform_error_exit, receipt_state_exit,
};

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

/// Échec d'une exécution `unleash op`.
#[derive(Debug, Error)]
enum OpError {
    /// Argument local invalide, refusé avant tout échange avec le daemon.
    #[error("Argument `unleash op` invalide : {0}")]
    Argument(String),

    /// Erreur plateforme lors de la résolution du chemin socket par défaut.
    #[error("Erreur plateforme : {0}")]
    Platform(#[from] PlatformError),

    /// Refus du daemon, restitué champ pour champ.
    #[error(
        "Refus du daemon {code} ({reason}) : {message}",
        code = .0.code.as_str(),
        reason = .0.reason_code.as_ref().map_or("sans raison", ReasonCode::as_str),
        message = .0.message
    )]
    Refused(IpcError),

    /// Erreur client IPC ou protocolaire avant une phase à issue incertaine.
    #[error("{error}")]
    Client {
        /// Erreur sous-jacente du client IPC.
        #[source]
        error: ClientError,
        /// Indique si l'erreur survient dans le contexte d'une mutation.
        command_sent: bool,
    },

    /// Daemon ou transport indisponible, sans effet à inspecter.
    #[error("Daemon ou transport indisponible : {detail}")]
    Unavailable {
        /// Cause observée.
        detail: String,
    },

    /// Issue d'une commande envoyée restant à inspecter par `unleash op receipt`.
    #[error(
        "Issue de la commande {command_id} (lignée {authority_generation}) \
         restant à inspecter : {detail}"
    )]
    Unknown {
        /// Identifiant à utiliser pour retrouver le reçu.
        command_id: CommandId,
        /// Lignée d'autorité épinglée pour cette intention.
        authority_generation: AuthorityGeneration,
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
            Self::Platform(error) => platform_error_exit(error),
            Self::Refused(refusal) => ipc_error_exit(refusal),
            Self::Client {
                error,
                command_sent,
            } => client_error_exit(error, *command_sent),
            Self::Unavailable { .. } => OpExit::Unavailable,
            Self::Unknown { .. } => OpExit::Unknown,
            Self::Output(_) | Self::Json(_) => OpExit::Busy,
            Self::ConsumerClosed => OpExit::Success,
        }
    }
}

/// Code de sortie d'un reçu observé.
fn receipt_exit(receipt: &CommandReceipt) -> OpExit {
    receipt_state_exit(receipt.state)
}

/// Moment d'un échec de transport : seul un envoi de commande laisse une issue à inspecter.
#[derive(Debug, Clone, Copy)]
enum Phase {
    Connect,
    Read,
    Command {
        command_id: CommandId,
        authority_generation: AuthorityGeneration,
    },
}

fn classify(error: ClientError, phase: Phase) -> OpError {
    match error {
        ClientError::Remote(refusal) => OpError::Refused(refusal),
        other => match phase {
            Phase::Command {
                command_id,
                authority_generation,
            } if client_error_exit(&other, true) == OpExit::Unknown => OpError::Unknown {
                command_id,
                authority_generation,
                detail: other.to_string(),
            },
            Phase::Command { .. } => OpError::Client {
                error: other,
                command_sent: true,
            },
            Phase::Connect | Phase::Read => OpError::Client {
                error: other,
                command_sent: false,
            },
        },
    }
}

fn platform_wire(error: &PlatformError) -> (ErrorCode, Option<ReasonCode>, RetryClass) {
    match error {
        PlatformError::ForbiddenDocumentationPath { .. }
        | PlatformError::InvalidPath { .. }
        | PlatformError::SocketPathTooLong { .. } => {
            (ErrorCode::InvalidArgument, None, RetryClass::Never)
        }
        PlatformError::PeerUidMismatch { .. } => {
            (ErrorCode::AuthenticationFailed, None, RetryClass::Never)
        }
        PlatformError::PermissionDenied { .. } => {
            (ErrorCode::CapabilityDenied, None, RetryClass::Never)
        }
        _ => (ErrorCode::InternalFailure, None, RetryClass::AfterBackoff),
    }
}

fn client_wire(
    error: &ClientError,
    command_sent: bool,
) -> (ErrorCode, Option<ReasonCode>, RetryClass) {
    match error {
        ClientError::Remote(refusal) => (refusal.code, refusal.reason_code, refusal.retry_class),
        ClientError::Platform(platform) => platform_wire(platform),
        ClientError::Protocol(protocol) => match protocol {
            ProtocolError::ProtocolIncompatible { .. } => {
                (ErrorCode::ProtocolIncompatible, None, RetryClass::Never)
            }
            ProtocolError::FrameTooLarge { .. }
            | ProtocolError::DuplicateKey { .. }
            | ProtocolError::Validation(_) => (ErrorCode::InvalidArgument, None, RetryClass::Never),
            _ if command_sent => (
                ErrorCode::OutcomeUnknown,
                None,
                RetryClass::AfterReconciliation,
            ),
            _ => (ErrorCode::InternalFailure, None, RetryClass::AfterBackoff),
        },
        ClientError::UploadTooLarge { .. } | ClientError::UnknownCommand { .. } => {
            (ErrorCode::InvalidArgument, None, RetryClass::Never)
        }
        ClientError::StaleLineageLocked { .. } => (
            ErrorCode::StaleFence,
            Some(ReasonCode::StaleAuthorityGeneration),
            RetryClass::Never,
        ),
        ClientError::LocalIdempotencyConflict { .. } => {
            (ErrorCode::IdempotencyConflict, None, RetryClass::Never)
        }
        ClientError::AlreadyTerminal { .. } => (
            ErrorCode::ContractViolation,
            Some(ReasonCode::TerminalImmutable),
            RetryClass::Never,
        ),
        ClientError::Timeout { .. } => (
            ErrorCode::OutcomeUnknown,
            None,
            if command_sent {
                RetryClass::AfterReconciliation
            } else {
                RetryClass::AfterBackoff
            },
        ),
        ClientError::Disconnected { operation } if *operation == "CommandReceipt" => (
            ErrorCode::OutcomeUnknown,
            None,
            RetryClass::AfterReconciliation,
        ),
        _ if command_sent => (
            ErrorCode::OutcomeUnknown,
            None,
            RetryClass::AfterReconciliation,
        ),
        _ => (ErrorCode::InternalFailure, None, RetryClass::AfterBackoff),
    }
}

fn error_wire(error: &OpError) -> (ErrorCode, Option<ReasonCode>, RetryClass) {
    match error {
        OpError::Argument(_) => (ErrorCode::InvalidArgument, None, RetryClass::Never),
        OpError::Platform(platform) => platform_wire(platform),
        OpError::Refused(refusal) => (refusal.code, refusal.reason_code, refusal.retry_class),
        OpError::Client {
            error,
            command_sent,
        } => client_wire(error, *command_sent),
        OpError::Unavailable { .. } => (ErrorCode::InternalFailure, None, RetryClass::AfterBackoff),
        OpError::Unknown { .. } => (
            ErrorCode::OutcomeUnknown,
            None,
            RetryClass::AfterReconciliation,
        ),
        OpError::Output(_) | OpError::Json(_) => {
            (ErrorCode::InternalFailure, None, RetryClass::Never)
        }
        OpError::ConsumerClosed => (ErrorCode::InternalFailure, None, RetryClass::Never),
    }
}

/// Identifiants rendus avec tout diagnostic.
#[derive(Debug, Default)]
struct Context {
    operation: Option<String>,
    request_id: Option<RequestId>,
    command_id: Option<CommandId>,
    authority_generation: Option<AuthorityGeneration>,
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
    } else {
        let (code, reason_code, retry_class) = error_wire(error);
        fields.insert(String::from("code"), json!(code));
        fields.insert(String::from("reason_code"), json!(reason_code));
        fields.insert(String::from("retry_class"), json!(retry_class));
    }
    let command_id = match error {
        OpError::Unknown { command_id, .. } => Some(*command_id),
        _ => context.command_id,
    };
    let authority_generation = match error {
        OpError::Unknown {
            authority_generation,
            ..
        } => Some(*authority_generation),
        _ => context.authority_generation,
    };
    if let Some(command_id) = command_id
        && matches!(fields.get("command_id"), None | Some(Value::Null))
    {
        fields.insert(String::from("command_id"), json!(command_id));
    }
    if let Some(authority_generation) = authority_generation {
        fields.insert(
            String::from("authority_generation"),
            json!(authority_generation),
        );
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
            Ok(Err(CliError::Platform(error))) => Err(OpError::Platform(error)),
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
    context.operation = Some(match action {
        OpCommand::Query { operation, .. } | OpCommand::Command { operation, .. } => {
            operation.clone()
        }
        OpCommand::Receipt { .. } => String::from("GetCommandReceipt"),
        OpCommand::Watch { .. } => String::from("SubscribeEvents"),
    });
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
            if let Some((command_id, authority_generation)) = explicit_identity {
                context.command_id = Some(command_id);
                context.authority_generation = Some(authority_generation);
            }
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
        OpCommand::Receipt { command_id } => {
            let command_id = CommandId::from_uuid(*command_id);
            context.command_id = Some(command_id);
            Prepared::Receipt { command_id }
        }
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
        } => query(&mut client, streams, context, &operation, project, payload).await,
        Prepared::Command(request) => {
            command(&mut client, streams, context, request, timeout).await
        }
        Prepared::Receipt { command_id } => {
            receipt(&mut client, streams, context, command_id).await
        }
        Prepared::Watch { start } => watch(&mut client, streams, context, start).await,
    }
}

/// Lit `@fichier` (ou `@-` depuis `stdin`) : objet JSON strict. Aucune valeur littérale n'est
/// acceptée sur la ligne de commande, où un secret serait visible.
async fn read_payload(argument: Option<&str>) -> Result<Map<String, Value>, OpError> {
    let Some(argument) = argument else {
        return Ok(Map::new());
    };
    let path = argument.strip_prefix('@').ok_or_else(|| {
        OpError::Argument(String::from(
            "--payload exige @<fichier> ou @- ; aucune valeur littérale n'est acceptée",
        ))
    })?;
    let limit = u64::try_from(MAX_FRAME_BYTES + 1).unwrap_or(u64::MAX);
    let mut bytes = Vec::new();
    if path == "-" {
        tokio::io::stdin()
            .take(limit)
            .read_to_end(&mut bytes)
            .await
            .map_err(|error| {
                OpError::Argument(format!("charge utile stdin illisible : {error}"))
            })?;
    } else {
        let file = tokio::fs::File::open(path).await.map_err(|error| {
            OpError::Argument(format!("charge utile {path:?} illisible : {error}"))
        })?;
        file.take(limit)
            .read_to_end(&mut bytes)
            .await
            .map_err(|error| {
                OpError::Argument(format!("charge utile {path:?} illisible : {error}"))
            })?;
    }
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
    context.command_id = Some(command_id);
    context.authority_generation = Some(authority_generation);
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
    let mut receipt = client.send_command(&envelope).await.map_err(|error| {
        classify(
            error,
            Phase::Command {
                command_id,
                authority_generation,
            },
        )
    })?;
    let mut code = receipt_exit(&receipt);
    if request.wait && receipt.state == ReceiptState::Accepted {
        match follow(
            client,
            command_id,
            authority_generation,
            timeout,
            receipt.clone(),
        )
        .await
        {
            Followed::Terminal(latest) => {
                receipt = latest;
                code = receipt_exit(&receipt);
            }
            Followed::Pending(latest) => {
                receipt = latest;
                streams.data(&command_document(&envelope, &receipt)).await?;
                let timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
                streams
                    .diagnostic(&json!({
                        "diagnostic": "wait_timeout",
                        "error": format!(
                            "Délai d'attente de {timeout_ms} ms dépassé pour {command_id} \
                             (lignée {authority_generation})"
                        ),
                        "exit_code": OpExit::Unknown as u8,
                        "code": ErrorCode::OutcomeUnknown,
                        "reason_code": Option::<ReasonCode>::None,
                        "retry_class": RetryClass::AfterReconciliation,
                        "operation": envelope.command_type,
                        "request_id": envelope.request_id,
                        "command_id": command_id,
                        "authority_generation": authority_generation,
                        "operation_id": receipt.operation_id,
                        "receipt_state": receipt.state,
                        "timeout_ms": timeout_ms,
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
    authority_generation: AuthorityGeneration,
    timeout: Duration,
    mut latest: CommandReceipt,
) -> Followed {
    let deadline = Instant::now() + timeout;
    loop {
        if Instant::now() >= deadline {
            return Followed::Pending(latest);
        }
        let request_id = RequestId::from_uuid(Uuid::new_v4());
        let inspection =
            tokio::time::timeout_at(deadline, client.get_command_receipt(request_id, command_id))
                .await;
        match inspection {
            Ok(Ok(found)) => {
                if found.lineage_status != LineageStatus::Current {
                    return Followed::Failed(
                        latest,
                        OpError::Unknown {
                            command_id,
                            authority_generation,
                            detail: format!(
                                "le reçu inspecté appartient à une lignée historique ({})",
                                found.authority_generation
                            ),
                        },
                    );
                }
                latest = found.receipt;
                if latest.state != ReceiptState::Accepted {
                    return Followed::Terminal(latest);
                }
            }
            Ok(Err(error)) => {
                return Followed::Failed(
                    latest,
                    classify(
                        error,
                        Phase::Command {
                            command_id,
                            authority_generation,
                        },
                    ),
                );
            }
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn op_classify_matches_f015_platform_and_protocol_exit_codes() {
        // Plateforme : 2 / 3 / 5
        assert_eq!(
            OpError::Platform(PlatformError::InvalidPath {
                path: String::from("bad"),
                reason: String::from("nul"),
            })
            .exit(),
            OpExit::Usage
        );
        assert_eq!(
            classify(
                ClientError::Platform(PlatformError::PeerUidMismatch {
                    expected_uid: 1000,
                    actual_uid: 1001,
                }),
                Phase::Connect,
            )
            .exit(),
            OpExit::Denied
        );
        assert_eq!(
            classify(
                ClientError::Platform(PlatformError::RuntimeRootUnavailable {
                    root: String::from("/run/user/1000"),
                    rendezvous_dir: String::from("/run/user/1000/unleash"),
                    reason: String::from("absent"),
                    remediation: String::from("loginctl"),
                }),
                Phase::Connect,
            )
            .exit(),
            OpExit::Unavailable
        );

        // Protocole : 2 / 5 / 8 avant commande
        let incompatible = ProtocolError::ProtocolIncompatible {
            version: String::from("unleash.ipc.v1"),
        };
        assert_eq!(
            classify(ClientError::Protocol(incompatible), Phase::Connect).exit(),
            OpExit::Usage
        );
        assert_eq!(
            classify(
                ClientError::Protocol(ProtocolError::UnexpectedEof),
                Phase::Read
            )
            .exit(),
            OpExit::Unavailable
        );
        assert_eq!(
            classify(
                ClientError::Protocol(ProtocolError::Jcs(String::from("invalide"))),
                Phase::Read,
            )
            .exit(),
            OpExit::Busy
        );
    }

    #[test]
    fn op_classify_maps_timeout_post_command_and_io_to_7_and_8() {
        let command_id = CommandId::from_uuid(Uuid::from_u128(0x1111));
        let authority_generation = AuthorityGeneration::from_uuid(Uuid::from_u128(0x2222));
        let cmd_phase = Phase::Command {
            command_id,
            authority_generation,
        };

        // Timeout client -> 7 (`Unknown`), coupure post-envoi -> 7 (`Unknown`, jamais 5)
        let read_timeout = ClientError::Timeout {
            operation: "QueryResponse",
            timeout_ms: 250,
        };
        assert_eq!(classify(read_timeout, Phase::Read).exit(), OpExit::Unknown);

        let cmd_timeout = ClientError::Timeout {
            operation: "CommandReceipt",
            timeout_ms: 250,
        };
        let cmd_unknown = classify(cmd_timeout, cmd_phase);
        assert_eq!(cmd_unknown.exit(), OpExit::Unknown);
        assert!(matches!(
            cmd_unknown,
            OpError::Unknown {
                command_id: cid,
                authority_generation: ag,
                ..
            } if cid == command_id && ag == authority_generation
        ));

        let follow_disconnect = classify(
            ClientError::Disconnected {
                operation: "QueryResponse",
            },
            cmd_phase,
        );
        assert_eq!(follow_disconnect.exit(), OpExit::Unknown);

        // Sortie I/O / JSON -> 8 (pas de code 1 non spécifié)
        let io_err = std::io::Error::other("cassé");
        assert_eq!(OpError::Output(io_err).exit(), OpExit::Busy);
        let json_err = serde_json::from_str::<Value>("{").unwrap_err();
        assert_eq!(OpError::Json(json_err).exit(), OpExit::Busy);
    }

    #[test]
    fn op_failure_json_always_includes_code_reason_code_retry_class_and_command_identity() {
        let command_id = CommandId::from_uuid(Uuid::from_u128(0xABCD));
        let authority_generation = AuthorityGeneration::from_uuid(Uuid::from_u128(0xEF01));
        let request_id = RequestId::from_uuid(Uuid::from_u128(0x9999));

        let unknown = classify(
            ClientError::Disconnected {
                operation: "QueryResponse",
            },
            Phase::Command {
                command_id,
                authority_generation,
            },
        );
        let context = Context {
            operation: Some(String::from("PauseMission")),
            request_id: Some(request_id),
            command_id: Some(command_id),
            authority_generation: Some(authority_generation),
        };
        let payload = failure(&unknown, &context);
        assert_eq!(payload.get("exit_code"), Some(&json!(7)));
        assert_eq!(payload.get("code"), Some(&json!("OutcomeUnknown")));
        assert_eq!(payload.get("reason_code"), Some(&Value::Null));
        assert_eq!(
            payload.get("retry_class"),
            Some(&json!("after_reconciliation"))
        );
        assert_eq!(payload.get("command_id"), Some(&json!(command_id)));
        assert_eq!(
            payload.get("authority_generation"),
            Some(&json!(authority_generation))
        );
        assert_eq!(payload.get("operation"), Some(&json!("PauseMission")));
        assert_eq!(payload.get("request_id"), Some(&json!(request_id)));

        let local_arg = failure(
            &OpError::Argument(String::from("invalide")),
            &Context::default(),
        );
        assert_eq!(local_arg.get("exit_code"), Some(&json!(2)));
        assert_eq!(local_arg.get("code"), Some(&json!("InvalidArgument")));
        assert_eq!(local_arg.get("reason_code"), Some(&Value::Null));
        assert_eq!(local_arg.get("retry_class"), Some(&json!("never")));
    }
}

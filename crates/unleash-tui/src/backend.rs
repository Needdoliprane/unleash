// SPDX-License-Identifier: Apache-2.0
//! Accès au daemon de la TUI (`ADR-15`, `F015`) : commandes du contrôleur vers la tâche I/O,
//! réponses en retour et worker borné dont `UnleashClient` est la seule voie d'accès.
//!
//! ## Frontières
//! - Aucune règle métier, transition ou autorisation : le worker transporte et restitue.
//! - Une [`CommandEnvelope`] est construite une seule fois, par le contrôleur, qui épingle
//!   `command_id`, `authority_generation` et `expected_revision` à la création de l'intention ;
//!   le worker l'envoie telle quelle et ne la recalcule jamais.
//! - Toute coupure ou tout délai survenu après l'émission d'une mutation est rendu comme issue
//!   inconnue ([`BackendUpdate::CommandOutcomeUnknown`]) : jamais comme un échec, un succès ou un
//!   retry automatique. Une mutation n'est jamais émise sur une connexion fermée.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};
use tokio::sync::mpsc;
use unleash_client::{
    ClientConfig, ClientError, CommandCorrelationQueue, EventStreamReader, RunPageRequest,
    UnleashClient,
};
use unleash_domain::{
    AgentId, AuthorityGeneration, CommandId, MissionId, ProjectId, RequestId, Revision, RunId,
};
use unleash_protocol::{
    CommandEnvelope, CommandReceipt, ErrorCode, EventCursor, IpcError, OperationName,
    ProtocolVersion, QueryEnvelope, QueryResponse, RunPage, SubscribeEventsFrame,
    SubscribeEventsRequest,
};
use uuid::Uuid;

/// Commande envoyée par le contrôleur TUI vers la tâche I/O `unleash-client`.
#[derive(Debug, Clone)]
pub enum BackendCommand {
    /// Lecture sans périmètre projet ni paramètre, dont la liste des projets de Workflows.
    ExecuteQuery {
        /// Opération de lecture.
        operation: OperationName,
    },
    /// Lecture typée du catalogue, avec son périmètre projet et son payload.
    Query {
        /// Opération de lecture.
        operation: OperationName,
        /// Périmètre projet de l'enveloppe.
        project_id: Option<ProjectId>,
        /// Paramètres typés de la lecture.
        payload: Map<String, Value>,
    },
    /// Lecture CSV avec identité locale de rendu, sans modification de l'enveloppe IPC.
    ReadCsvRevision {
        /// Projet demandé.
        project_id: Option<ProjectId>,
        /// Révision exacte demandée.
        reference: String,
        /// Génération locale de la lecture.
        ticket: u64,
    },
    /// Page d'une conversation avec une identité de lecture propre à l'écran.
    ReadConversationPage {
        /// Projet de l'enveloppe.
        project_id: Option<ProjectId>,
        /// Fil ouvert.
        conversation_id: String,
        /// Curseur opaque de reprise, absent pour la première page.
        cursor: Option<String>,
        /// Identité locale à restituer.
        ticket: u64,
    },
    /// Abonnement explicite ou ponctuel au flux d'événements `SubscribeEvents` (`A05-009`).
    SubscribeEvents {
        /// Filtre projet optionnel.
        project_id: Option<ProjectId>,
        /// Filtre agrégat optionnel.
        aggregate_id: Option<Uuid>,
    },
    /// Lecture d'une page des runs d'un projet.
    ListRuns {
        /// Projet de l'enveloppe.
        project_id: ProjectId,
        /// Curseur opaque de reprise, absent pour la première page.
        cursor: Option<String>,
        /// Identité locale à restituer avec la réponse.
        ticket: u64,
    },
    /// Lecture du détail d'un run sélectionné.
    GetRun {
        /// Projet de l'enveloppe.
        project_id: ProjectId,
        /// Run sélectionné.
        run_id: RunId,
        /// Identité locale à restituer avec la réponse.
        ticket: u64,
    },
    /// Mutation : enveloppe d'origine, transportée telle quelle et jamais recalculée.
    SendCommand {
        /// Enveloppe construite par le contrôleur à la création de l'intention.
        envelope: CommandEnvelope,
    },
    /// Mutation avec transfert préalable segmenté `ClientUploadSegment` + soumission (`UX-CSV-001`).
    UploadAndSendCommand {
        /// Enveloppe construite par le contrôleur référençant `ClientUpload`.
        envelope: CommandEnvelope,
        /// Octets bruts transférés par segments avant soumission de l'enveloppe.
        payload_bytes: Vec<u8>,
    },
}

/// Événement envoyé par la tâche I/O client vers la tâche unique de rendu TUI.
#[derive(Debug, Clone)]
pub enum BackendUpdate {
    /// Connexion `Hello` réussie.
    Connected {
        /// Curseur courant initial si disponible.
        cursor: Option<EventCursor>,
    },
    /// Réponse de requête reçue du daemon.
    QueryResult {
        /// Opération concernée.
        operation: OperationName,
        /// Résumé textuel borné.
        summary: String,
    },
    /// Projets proposés à la sélection dans Workflows.
    WorkflowProjects {
        /// Projection du daemon et son watermark, ou cause du refus.
        result: Result<(Value, Option<EventCursor>), String>,
    },
    /// Réponse de pagination du projet sélectionné.
    WorkflowPage {
        /// Identité locale de la demande, pour écarter une réponse obsolète.
        ticket: u64,
        /// Page typée et son watermark, ou cause du refus.
        result: Result<(RunPage, EventCursor), String>,
    },
    /// Version engagée du run ouvert dans Workflows.
    WorkflowDetail {
        /// Identité locale de la demande, pour écarter une réponse obsolète.
        ticket: u64,
        /// Version retournée par `GetRun` et son watermark, ou cause du refus.
        result: Result<(String, EventCursor), String>,
    },
    /// Coupure ou erreur de transport sans arrêter la TUI ni ses brouillons locaux.
    Disconnected {
        /// Raison bornée.
        reason: String,
    },
    /// Lignée d'autorité annoncée par `Hello` : toute nouvelle intention l'épingle à sa création.
    Lineage {
        /// Génération d'autorité du daemon joint.
        authority_generation: AuthorityGeneration,
    },
    /// Réponse à une lecture, à projeter dans l'état de l'espace concerné.
    QueryAnswered {
        /// Opération concernée.
        operation: OperationName,
        /// Périmètre projet associé à la requête (`None` pour une lecture globale).
        project_id: Option<ProjectId>,
        /// Résultat brut, non fiable et à projeter strictement.
        result: Value,
        /// Watermark transactionnel de la vue projetée si l'opération en fournit un.
        watermark: Option<EventCursor>,
    },
    /// Réponse CSV corrélée au contexte local de la demande.
    CsvRevisionRead {
        /// Projet d'origine.
        project_id: Option<ProjectId>,
        /// Révision demandée.
        reference: String,
        /// Génération locale d'origine.
        ticket: u64,
        /// Projection native ou refus du daemon.
        result: Result<(Value, Option<EventCursor>), IpcError>,
    },
    /// Page du fil demandé ou motif du refus, corrélé à sa lecture.
    ConversationPage {
        /// Identité locale de la lecture.
        ticket: u64,
        /// Projection reçue ou erreur de lecture.
        result: Result<Value, String>,
    },
    /// Résultat de la découverte demandée pour l’agent sélectionné dans la palette.
    AgentTerminals {
        /// Agent qui a servi de filtre à la lecture.
        agent_id: AgentId,
        /// Projet envoyé avec la requête.
        project_id: Option<ProjectId>,
        /// Projection du daemon ou motif du refus.
        result: Result<Value, String>,
    },
    /// Lecture refusée par le daemon, restituée telle quelle.
    QueryRefused {
        /// Opération concernée.
        operation: OperationName,
        /// Refus du daemon.
        error: IpcError,
    },
    /// Reçu d'une commande, corrélé par son `command_id`.
    Receipt {
        /// Reçu émis par le daemon.
        receipt: CommandReceipt,
    },
    /// Mutation refusée par le daemon, restituée telle quelle.
    CommandRefused {
        /// Commande refusée.
        command_id: CommandId,
        /// Refus du daemon.
        error: IpcError,
    },
    /// Mutation jamais parvenue au worker I/O : aucun effet possible.
    CommandNotSent {
        /// Commande non émise.
        command_id: CommandId,
        /// Raison.
        reason: String,
    },
    /// Issue inconnue : coupure ou délai après l'émission, avant le reçu.
    CommandOutcomeUnknown {
        /// Commande dont l'issue est inconnue.
        command_id: CommandId,
        /// Raison de la coupure.
        reason: String,
    },
    /// Lot d'événements poussés par le flux `SubscribeEvents` (`A05-002`).
    EventsBatch {
        /// Nombre d'événements reçus dans le lot.
        count: usize,
        /// Noms d'événements du lot (pour cibler les rafraîchissements).
        event_types: Vec<String>,
        /// Curseur atteint après ce lot.
        cursor: EventCursor,
    },
}

/// Construit l'enveloppe d'origine d'une transition de mission : `command_id` neuf à la création
/// de l'intention, lignée d'autorité épinglée, révision affichée. Elle n'est ensuite jamais
/// recalculée.
pub(crate) fn mission_transition_envelope(
    command_type: &str,
    mission_id: MissionId,
    project_id: ProjectId,
    expected_revision: Revision,
    authority_generation: AuthorityGeneration,
) -> CommandEnvelope {
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_uuid(fresh_uuid()),
        command_id: CommandId::from_uuid(fresh_uuid()),
        authority_generation,
        actor_ref: None,
        project_id: Some(project_id),
        aggregate_id: mission_id.as_uuid(),
        expected_revision,
        command_type: command_type.to_owned(),
        payload: Map::new(),
    }
}

static ID_SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// Génère une paire fraîche `(CommandId, RequestId)` unique par appel et par processus.
pub(crate) fn fresh_ids() -> (CommandId, RequestId) {
    (
        CommandId::from_uuid(fresh_uuid()),
        RequestId::from_uuid(fresh_uuid()),
    )
}

/// Identifiant frais, unique par processus et par appel : deux intentions ne partagent jamais un
/// `command_id`, y compris entre deux sessions TUI successives.
pub(crate) fn fresh_uuid() -> Uuid {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1, |elapsed| elapsed.as_nanos());
    let high =
        u64::try_from(nanos).unwrap_or(u64::MAX) ^ u64::from(std::process::id()).rotate_left(32);
    let low = ID_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let mut bytes = [0u8; 16];
    let (head, tail) = bytes.split_at_mut(8);
    head.copy_from_slice(&high.to_be_bytes());
    tail.copy_from_slice(&low.to_be_bytes());
    uuid::Builder::from_random_bytes(bytes).into_uuid()
}

/// Session I/O : connexion établie, ou fermée après une coupure (reprise paresseuse sur lecture).
struct Session {
    client: Option<UnleashClient>,
    initial_snapshot_attempted: bool,
}

impl Session {
    const fn closed() -> Self {
        Self {
            client: None,
            initial_snapshot_attempted: false,
        }
    }

    const fn is_open(&self) -> bool {
        self.client.is_some()
    }
}

/// Annonce une mise à jour sur la file bornée ; une tâche de rendu arrêtée ferme le canal et
/// l'échec d'envoi n'a alors plus d'effet.
async fn announce(upd_tx: &mpsc::Sender<BackendUpdate>, update: BackendUpdate) {
    let _ = upd_tx.send(update).await;
}

/// Ouvre (ou rouvre) la session et annonce `Connected` puis la lignée d'autorité de `Hello`.
async fn connect(config: &ClientConfig, upd_tx: &mpsc::Sender<BackendUpdate>) -> Session {
    match UnleashClient::connect(config.clone()).await {
        Ok(client) => {
            tracing::info!(stream_id = %client.hello().stream_id, "Connexion IPC TUI établie");
            announce(upd_tx, BackendUpdate::Connected { cursor: None }).await;
            let authority_generation = client.hello().authority_generation;
            announce(
                upd_tx,
                BackendUpdate::Lineage {
                    authority_generation,
                },
            )
            .await;
            Session {
                client: Some(client),
                initial_snapshot_attempted: false,
            }
        }
        Err(err) => {
            tracing::warn!(error = %err, "Échec connexion IPC TUI");
            announce(
                upd_tx,
                BackendUpdate::Disconnected {
                    reason: err.to_string(),
                },
            )
            .await;
            Session::closed()
        }
    }
}

/// Ferme la session après une coupure ou un délai : le cadrage du flux n'est plus fiable.
async fn cut(session: &mut Session, upd_tx: &mpsc::Sender<BackendUpdate>, err: &ClientError) {
    tracing::warn!(error = %err, "Transport IPC TUI interrompu");
    *session = Session::closed();
    announce(
        upd_tx,
        BackendUpdate::Disconnected {
            reason: err.to_string(),
        },
    )
    .await;
}

async fn query(
    client: &mut UnleashClient,
    operation: OperationName,
    project_id: Option<ProjectId>,
    payload: Map<String, Value>,
) -> Result<QueryResponse, ClientError> {
    let query = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_uuid(fresh_uuid()),
        query_type: operation.as_str().to_owned(),
        project_id,
        payload,
    };
    client.query(&query).await
}

fn workflow_read<T>(
    result: Result<T, ClientError>,
    update: impl FnOnce(Result<T, String>) -> BackendUpdate,
) -> Result<BackendUpdate, ClientError> {
    match result {
        Err(error @ ClientError::Disconnected { .. }) => Err(error),
        result => Ok(update(result.map_err(|error| error.to_string()))),
    }
}

async fn execute_query(
    client: &mut UnleashClient,
    operation: OperationName,
) -> Result<BackendUpdate, ClientError> {
    if operation == OperationName::GetStateSnapshot {
        let request_id = RequestId::from_uuid(fresh_uuid());
        return match client
            .get_state_snapshot(request_id, None, Map::new())
            .await
        {
            Ok((result, watermark)) => Ok(BackendUpdate::QueryAnswered {
                operation,
                project_id: None,
                result,
                watermark: Some(watermark),
            }),
            Err(ClientError::Remote(error)) => Ok(BackendUpdate::QueryRefused { operation, error }),
            Err(error) => Err(error),
        };
    }
    let response = query(client, operation, None, Map::new()).await;
    if operation == OperationName::ListProjects {
        return workflow_read(response, |result| BackendUpdate::WorkflowProjects {
            result: result.map(|response| (response.result, response.watermark)),
        });
    }
    response.map(|response| BackendUpdate::QueryResult {
        operation,
        summary: format!("watermark={:?}", response.watermark),
    })
}

fn current_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Émet une mutation sur la session ouverte ; sur session fermée, elle n'est jamais émise.
async fn run_command(
    session: &mut Session,
    upd_tx: &mpsc::Sender<BackendUpdate>,
    envelope: CommandEnvelope,
) {
    let Some(client) = session.client.as_mut() else {
        announce(
            upd_tx,
            BackendUpdate::CommandNotSent {
                command_id: envelope.command_id,
                reason: String::from("Transport daemon fermé : commande jamais émise"),
            },
        )
        .await;
        return;
    };
    match client.send_command(&envelope).await {
        Ok(receipt) => announce(upd_tx, BackendUpdate::Receipt { receipt }).await,
        Err(ClientError::Remote(error)) => {
            announce(
                upd_tx,
                BackendUpdate::CommandRefused {
                    command_id: envelope.command_id,
                    error,
                },
            )
            .await;
        }
        Err(err) => {
            announce(
                upd_tx,
                BackendUpdate::CommandOutcomeUnknown {
                    command_id: envelope.command_id,
                    reason: err.to_string(),
                },
            )
            .await;
            cut(session, upd_tx, &err).await;
        }
    }
}

/// Transfère des octets par segments (`ClientUploadSegment`) puis soumet l'enveloppe liée (`UX-CSV-001`).
async fn run_upload_and_command(
    session: &mut Session,
    upd_tx: &mpsc::Sender<BackendUpdate>,
    mut envelope: CommandEnvelope,
    payload_bytes: Vec<u8>,
) {
    let Some(client) = session.client.as_mut() else {
        announce(
            upd_tx,
            BackendUpdate::CommandNotSent {
                command_id: envelope.command_id,
                reason: String::from("Transport daemon fermé : upload et commande jamais émis"),
            },
        )
        .await;
        return;
    };
    if envelope.authority_generation == AuthorityGeneration::from_u128(0) {
        envelope.authority_generation = client.hello().authority_generation;
    }
    let cmd_id = envelope.command_id;
    let req_id = envelope.request_id;
    let now_ms = current_unix_ms();
    let mut queue = CommandCorrelationQueue::in_memory();
    if let Err(err) = queue.enqueue(envelope, now_ms) {
        announce(
            upd_tx,
            BackendUpdate::CommandNotSent {
                command_id: cmd_id,
                reason: err.to_string(),
            },
        )
        .await;
        return;
    }
    match client
        .upload_and_submit(&mut queue, cmd_id, req_id, &payload_bytes, now_ms)
        .await
    {
        Ok((_summary, receipt)) => announce(upd_tx, BackendUpdate::Receipt { receipt }).await,
        Err(ClientError::Remote(error)) => {
            announce(
                upd_tx,
                BackendUpdate::CommandRefused {
                    command_id: cmd_id,
                    error,
                },
            )
            .await;
        }
        Err(err) => {
            announce(
                upd_tx,
                BackendUpdate::CommandOutcomeUnknown {
                    command_id: cmd_id,
                    reason: err.to_string(),
                },
            )
            .await;
            cut(session, upd_tx, &err).await;
        }
    }
}

async fn dispatch(
    config: Option<&ClientConfig>,
    session: &mut Session,
    upd_tx: &mpsc::Sender<BackendUpdate>,
    command: BackendCommand,
) {
    let result = match (command, session.client.as_mut()) {
        (BackendCommand::SendCommand { envelope }, _) => {
            run_command(session, upd_tx, envelope).await;
            return;
        }
        (
            BackendCommand::UploadAndSendCommand {
                envelope,
                payload_bytes,
            },
            _,
        ) => {
            run_upload_and_command(session, upd_tx, envelope, payload_bytes).await;
            return;
        }
        (BackendCommand::ReadConversationPage { ticket, .. }, None) => Ok(offline_page(ticket)),
        (_, None) => return,
        (
            BackendCommand::SubscribeEvents {
                project_id,
                aggregate_id,
            },
            Some(client),
        ) => dispatch_subscribe_events(config, client, upd_tx, project_id, aggregate_id).await,
        (BackendCommand::ExecuteQuery { operation }, Some(client)) => {
            if operation == OperationName::GetStateSnapshot {
                if session.initial_snapshot_attempted {
                    return;
                }
                session.initial_snapshot_attempted = true;
            }
            execute_query(client, operation).await
        }
        (
            BackendCommand::ReadCsvRevision {
                project_id,
                reference,
                ticket,
            },
            Some(client),
        ) => dispatch_csv_read(client, project_id, reference, ticket).await,
        (
            BackendCommand::ReadConversationPage {
                project_id,
                conversation_id,
                cursor,
                ticket,
            },
            Some(client),
        ) => dispatch_conversation_read(client, project_id, conversation_id, cursor, ticket).await,
        (
            BackendCommand::Query {
                operation,
                project_id,
                payload,
            },
            Some(client),
        ) => dispatch_query(client, operation, project_id, payload).await,
        (
            BackendCommand::ListRuns {
                project_id,
                cursor,
                ticket,
            },
            Some(client),
        ) => {
            let request = cursor
                .as_deref()
                .map_or_else(RunPageRequest::first, RunPageRequest::after);
            let request_id = RequestId::from_uuid(fresh_uuid());
            let result = client.list_runs(request_id, project_id, &request).await;
            workflow_read(result, |result| BackendUpdate::WorkflowPage {
                ticket,
                result,
            })
        }
        (
            BackendCommand::GetRun {
                project_id,
                run_id,
                ticket,
            },
            Some(client),
        ) => dispatch_get_run(client, upd_tx, project_id, run_id, ticket).await,
    };
    match result {
        Ok(update) => announce(upd_tx, update).await,
        Err(error) => cut(session, upd_tx, &error).await,
    }
}

async fn dispatch_query(
    client: &mut UnleashClient,
    operation: OperationName,
    project_id: Option<ProjectId>,
    payload: Map<String, Value>,
) -> Result<BackendUpdate, ClientError> {
    let terminal_agent = if operation == OperationName::DiscoverTerminals {
        payload
            .get("agent_id")
            .and_then(Value::as_str)
            .and_then(|id| id.parse().ok())
    } else {
        None
    };
    let response = match query(client, operation, project_id, payload).await {
        Ok(response) => Ok(response),
        Err(ClientError::Remote(error)) => Err(error),
        Err(error) => return Err(error),
    };
    if let Some(agent_id) = terminal_agent {
        return Ok(BackendUpdate::AgentTerminals {
            agent_id,
            project_id,
            result: response
                .map(|response| response.result)
                .map_err(|error| crate::spaces::theme::format_ipc_error(&error)),
        });
    }
    Ok(match response {
        Ok(response) => BackendUpdate::QueryAnswered {
            operation,
            project_id,
            result: response.result,
            watermark: response.watermark,
        },
        Err(error) => BackendUpdate::QueryRefused { operation, error },
    })
}

async fn dispatch_conversation_read(
    client: &mut UnleashClient,
    project_id: Option<ProjectId>,
    conversation_id: String,
    cursor: Option<String>,
    ticket: u64,
) -> Result<BackendUpdate, ClientError> {
    let mut payload = Map::from_iter([
        ("conversation_id".into(), Value::String(conversation_id)),
        ("page_size".into(), Value::from(40)),
    ]);
    if let Some(cursor) = cursor {
        payload.insert("opaque_cursor".into(), Value::String(cursor));
    }
    let result = match query(client, OperationName::GetConversation, project_id, payload).await {
        Ok(response) => Ok(response.result),
        Err(ClientError::Remote(error)) => Err(crate::spaces::theme::format_ipc_error(&error)),
        Err(error) => return Err(error),
    };
    Ok(BackendUpdate::ConversationPage { ticket, result })
}

fn offline_page(ticket: u64) -> BackendUpdate {
    BackendUpdate::ConversationPage {
        ticket,
        result: Err(String::from("Connexion au daemon indisponible")),
    }
}

async fn dispatch_csv_read(
    client: &mut UnleashClient,
    project_id: Option<ProjectId>,
    reference: String,
    ticket: u64,
) -> Result<BackendUpdate, ClientError> {
    let response = query(
        client,
        OperationName::GetAutomationDataRevision,
        project_id,
        Map::from_iter([("data_revision_id".into(), Value::String(reference.clone()))]),
    )
    .await;
    match response {
        Ok(response) => Ok(BackendUpdate::CsvRevisionRead {
            project_id,
            reference,
            ticket,
            result: Ok((response.result, response.watermark)),
        }),
        Err(ClientError::Remote(error)) => Ok(BackendUpdate::CsvRevisionRead {
            project_id,
            reference,
            ticket,
            result: Err(error),
        }),
        Err(error) => Err(error),
    }
}

async fn dispatch_get_run(
    client: &mut UnleashClient,
    upd_tx: &mpsc::Sender<BackendUpdate>,
    project_id: ProjectId,
    run_id: RunId,
    ticket: u64,
) -> Result<BackendUpdate, ClientError> {
    let request_id = RequestId::from_uuid(fresh_uuid());
    match client.get_run(request_id, project_id, run_id).await {
        Err(error @ ClientError::Disconnected { .. }) => Err(error),
        Ok(detail) => {
            announce(
                upd_tx,
                BackendUpdate::QueryAnswered {
                    operation: OperationName::GetRun,
                    project_id: Some(project_id),
                    result: detail.result.clone(),
                    watermark: Some(detail.watermark),
                },
            )
            .await;
            let summary = detail
                .workflow_version_id()
                .filter(|version| !version.is_empty())
                .map(|version| (version.to_owned(), detail.watermark))
                .ok_or_else(|| String::from("Version engagée absente du détail du run"));
            Ok(BackendUpdate::WorkflowDetail {
                ticket,
                result: summary,
            })
        }
        Err(error) => Ok(BackendUpdate::WorkflowDetail {
            ticket,
            result: Err(error.to_string()),
        }),
    }
}

async fn fetch_and_announce_snapshot(
    client: &mut UnleashClient,
    upd_tx: &mpsc::Sender<BackendUpdate>,
) -> Result<EventCursor, ClientError> {
    let (snap, wm) = client
        .get_state_snapshot(RequestId::from_uuid(fresh_uuid()), None, Map::new())
        .await?;
    announce(
        upd_tx,
        BackendUpdate::QueryAnswered {
            operation: OperationName::GetStateSnapshot,
            project_id: None,
            result: snap,
            watermark: Some(wm),
        },
    )
    .await;
    Ok(wm)
}

async fn dispatch_subscribe_events(
    config: Option<&ClientConfig>,
    client: &mut UnleashClient,
    upd_tx: &mpsc::Sender<BackendUpdate>,
    project_id: Option<ProjectId>,
    aggregate_id: Option<Uuid>,
) -> Result<BackendUpdate, ClientError> {
    let Some(cfg) = config else {
        return Ok(BackendUpdate::QueryResult {
            operation: OperationName::SubscribeEvents,
            summary: String::from("Configuration daemon absente pour SubscribeEvents"),
        });
    };
    let wm = match fetch_and_announce_snapshot(client, upd_tx).await {
        Ok(wm) => wm,
        Err(ClientError::Remote(error)) => {
            return Ok(BackendUpdate::QueryRefused {
                operation: OperationName::SubscribeEvents,
                error,
            });
        }
        Err(err) => return Err(err),
    };
    let req = SubscribeEventsRequest {
        stream_id: wm.stream_id,
        after_sequence: wm.sequence,
        project_id,
        aggregate_id,
        batch_limit: 64,
    };
    match EventStreamReader::subscribe(cfg, &req).await {
        Ok(_) => Ok(BackendUpdate::QueryResult {
            operation: OperationName::SubscribeEvents,
            summary: format!(
                "Flux SubscribeEvents prêt sur stream {} (seq {})",
                wm.stream_id,
                wm.sequence.as_u64()
            ),
        }),
        Err(ClientError::Remote(error)) => Ok(BackendUpdate::QueryRefused {
            operation: OperationName::SubscribeEvents,
            error,
        }),
        Err(err) => Err(err),
    }
}

/// Worker I/O borné reliant la TUI à `UnleashClient` hors thread de rendu.
///
/// # Sûreté à l'annulation
/// Annuler cette future ferme le canal de mises à jour sans laisser de tâche orpheline ; une
/// mutation émise et non acquittée reste d'issue inconnue pour le contrôleur, qui ne la réémet pas.
pub async fn run_backend_io_worker(
    client_config: Option<ClientConfig>,
    mut cmd_rx: mpsc::Receiver<BackendCommand>,
    upd_tx: mpsc::Sender<BackendUpdate>,
) {
    let Some(config) = client_config else {
        tracing::debug!("Worker TUI démarré sans socket daemon configurée");
        announce(
            &upd_tx,
            BackendUpdate::Disconnected {
                reason: String::from("Socket daemon non configuré"),
            },
        )
        .await;
        return;
    };

    let mut session = connect(&config, &upd_tx).await;
    while let Some(cmd) = cmd_rx.recv().await {
        if upd_tx.is_closed() {
            break;
        }
        if !session.is_open()
            && !matches!(
                cmd,
                BackendCommand::SendCommand { .. }
                    | BackendCommand::UploadAndSendCommand { .. }
                    | BackendCommand::ExecuteQuery {
                        operation: OperationName::GetStateSnapshot,
                    }
            )
        {
            session = connect(&config, &upd_tx).await;
        }
        dispatch(Some(&config), &mut session, &upd_tx, cmd).await;
    }
}

async fn open_live_subscription(
    config: &ClientConfig,
    client: &mut UnleashClient,
    upd_tx: &mpsc::Sender<BackendUpdate>,
    last_cursor: &mut Option<EventCursor>,
) -> Option<EventStreamReader> {
    let stream_id = client.hello().stream_id;
    if last_cursor.is_none_or(|c| c.stream_id != stream_id) {
        let wm = fetch_and_announce_snapshot(client, upd_tx).await.ok()?;
        *last_cursor = Some(wm);
    }
    let cursor = last_cursor.filter(|c| c.stream_id == stream_id)?;
    let req = SubscribeEventsRequest {
        stream_id: cursor.stream_id,
        after_sequence: cursor.sequence,
        project_id: None,
        aggregate_id: None,
        batch_limit: 128,
    };
    match EventStreamReader::subscribe(config, &req).await {
        Ok(reader) => Some(reader),
        Err(ClientError::Remote(ipc_err)) if ipc_err.code == ErrorCode::ResyncRequired => {
            if let Ok(wm) = fetch_and_announce_snapshot(client, upd_tx).await {
                *last_cursor = Some(wm);
                let retry_req = SubscribeEventsRequest {
                    stream_id: wm.stream_id,
                    after_sequence: wm.sequence,
                    project_id: None,
                    aggregate_id: None,
                    batch_limit: 128,
                };
                return EventStreamReader::subscribe(config, &retry_req).await.ok();
            }
            None
        }
        Err(_) => None,
    }
}

type LiveReaderFrame = (u64, Result<Option<SubscribeEventsFrame>, ClientError>);

struct LiveReaderSlot {
    task: Option<tokio::task::JoinHandle<()>>,
    tx: mpsc::Sender<LiveReaderFrame>,
    rx: mpsc::Receiver<LiveReaderFrame>,
    epoch: u64,
    sub_backoff_ms: u64,
    next_retry_at: Option<tokio::time::Instant>,
}

impl Drop for LiveReaderSlot {
    fn drop(&mut self) {
        if let Some(handle) = self.task.take() {
            handle.abort();
        }
    }
}

impl LiveReaderSlot {
    fn new() -> Self {
        let (tx, rx) = mpsc::channel(64);
        Self {
            task: None,
            tx,
            rx,
            epoch: 0,
            sub_backoff_ms: 200,
            next_retry_at: None,
        }
    }

    const fn is_active(&self) -> bool {
        self.task.is_some()
    }

    fn abort(&mut self) {
        if let Some(handle) = self.task.take() {
            handle.abort();
        }
        self.epoch = self.epoch.wrapping_add(1);
    }

    fn reset_backoff(&mut self) {
        self.sub_backoff_ms = 200;
        self.next_retry_at = None;
    }

    fn schedule_retry(&mut self) {
        self.next_retry_at =
            Some(tokio::time::Instant::now() + Duration::from_millis(self.sub_backoff_ms));
        self.sub_backoff_ms = (self.sub_backoff_ms.saturating_mul(2)).min(2_000);
    }

    fn attach(&mut self, mut reader: EventStreamReader) {
        self.abort();
        self.reset_backoff();
        let tx = self.tx.clone();
        let epoch = self.epoch;
        // Tâche dédiée propriétaire de `EventStreamReader` : `next_frame()` n'est JAMAIS annulée
        // à mi-trame par un autre bras du `tokio::select!` (`mpsc::Receiver::recv()` est cancel-safe).
        self.task = Some(tokio::spawn(async move {
            loop {
                let res = reader.next_frame().await;
                let keep_reading = matches!(&res, Ok(Some(SubscribeEventsFrame::Events { .. })));
                if tx.send((epoch, res)).await.is_err() || !keep_reading {
                    break;
                }
            }
        }));
    }

    async fn try_open(
        &mut self,
        config: &ClientConfig,
        session: &mut Session,
        upd_tx: &mpsc::Sender<BackendUpdate>,
        last_cursor: &mut Option<EventCursor>,
        respect_backoff: bool,
    ) {
        if self.is_active() {
            return;
        }
        if respect_backoff
            && self
                .next_retry_at
                .is_some_and(|deadline| tokio::time::Instant::now() < deadline)
        {
            return;
        }
        let Some(client) = session.client.as_mut() else {
            return;
        };
        if let Some(reader) = open_live_subscription(config, client, upd_tx, last_cursor).await {
            self.attach(reader);
        } else {
            self.schedule_retry();
        }
    }

    async fn recv_active(&mut self) -> Result<Option<SubscribeEventsFrame>, ClientError> {
        if self.task.is_none() {
            return std::future::pending().await;
        }
        loop {
            match self.rx.recv().await {
                Some((frame_epoch, res)) if frame_epoch == self.epoch => {
                    if !matches!(&res, Ok(Some(SubscribeEventsFrame::Events { .. }))) {
                        self.task = None;
                    }
                    return res;
                }
                Some(_) => {}
                None => {
                    self.task = None;
                    return Ok(None);
                }
            }
        }
    }
}

/// Worker I/O temps réel pour `unleash tui` : détection passive immédiate de perte du daemon
/// (EOF sur `SubscribeEvents` ou battement de cœur), reconnexion automatique bornée et flux
/// d'événements poussés (`A05-001`, `A05-002`, `TUI-008`).
///
/// # Sûreté à l'annulation
/// `EventStreamReader::next_frame()` s'exécute dans une tâche dédiée communicant via canal borné ;
/// l'annulation d'autres bras du `tokio::select!` ne corrompt jamais le cadrage des trames.
pub async fn run_live_backend_io_worker(
    client_config: Option<ClientConfig>,
    mut cmd_rx: mpsc::Receiver<BackendCommand>,
    upd_tx: mpsc::Sender<BackendUpdate>,
) {
    let Some(config) = client_config else {
        run_offline_live_worker(cmd_rx, upd_tx).await;
        return;
    };

    let mut session = connect(&config, &upd_tx).await;
    let mut last_cursor: Option<EventCursor> = None;
    let mut reader_slot = LiveReaderSlot::new();
    reader_slot
        .try_open(&config, &mut session, &upd_tx, &mut last_cursor, false)
        .await;
    let mut backoff_ms: u64 = 200;
    let mut heartbeat = tokio::time::interval(Duration::from_millis(500));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        if upd_tx.is_closed() {
            break;
        }
        if !session.is_open() {
            reader_slot.abort();
            let sleep_fut = tokio::time::sleep(Duration::from_millis(backoff_ms));
            tokio::select! {
                biased;
                maybe_cmd = cmd_rx.recv() => {
                    let Some(cmd) = maybe_cmd else {
                        break;
                    };
                    dispatch(Some(&config), &mut session, &upd_tx, cmd).await;
                }
                () = sleep_fut => {
                    session = connect(&config, &upd_tx).await;
                    if session.is_open() {
                        backoff_ms = 200;
                        reader_slot.reset_backoff();
                        reader_slot
                            .try_open(&config, &mut session, &upd_tx, &mut last_cursor, false)
                            .await;
                    } else {
                        backoff_ms = (backoff_ms.saturating_mul(2)).min(2_000);
                    }
                }
            }
            continue;
        }

        tokio::select! {
            biased;
            maybe_cmd = cmd_rx.recv() => {
                let Some(cmd) = maybe_cmd else {
                    break;
                };
                dispatch(Some(&config), &mut session, &upd_tx, cmd).await;
                if !session.is_open() {
                    reader_slot.abort();
                }
            }
            frame_res = reader_slot.recv_active() => {
                handle_live_event_frame(
                    &config,
                    &mut session,
                    &upd_tx,
                    &mut reader_slot,
                    &mut last_cursor,
                    frame_res,
                )
                .await;
            }
            _ = heartbeat.tick() => {
                if !reader_slot.is_active() {
                    poll_heartbeat(&mut session, &upd_tx).await;
                    if session.is_open() {
                        reader_slot
                            .try_open(&config, &mut session, &upd_tx, &mut last_cursor, true)
                            .await;
                    }
                }
            }
        }
    }
}

async fn run_offline_live_worker(
    mut cmd_rx: mpsc::Receiver<BackendCommand>,
    upd_tx: mpsc::Sender<BackendUpdate>,
) {
    tracing::debug!("Worker live TUI démarré sans socket daemon configurée");
    announce(
        &upd_tx,
        BackendUpdate::Disconnected {
            reason: String::from("Socket daemon non configuré"),
        },
    )
    .await;
    while let Some(cmd) = cmd_rx.recv().await {
        if upd_tx.is_closed() {
            break;
        }
        match cmd {
            BackendCommand::ReadConversationPage { ticket, .. } => {
                announce(&upd_tx, offline_page(ticket)).await;
            }
            BackendCommand::SendCommand { envelope }
            | BackendCommand::UploadAndSendCommand { envelope, .. } => {
                announce(
                    &upd_tx,
                    BackendUpdate::CommandNotSent {
                        command_id: envelope.command_id,
                        reason: String::from("Socket daemon non configuré"),
                    },
                )
                .await;
            }
            _ => {}
        }
    }
}

async fn poll_heartbeat(session: &mut Session, upd_tx: &mpsc::Sender<BackendUpdate>) {
    let Some(client) = session.client.as_mut() else {
        return;
    };
    match query(client, OperationName::GetDaemonStatus, None, Map::new()).await {
        Ok(resp) => {
            announce(
                upd_tx,
                BackendUpdate::QueryAnswered {
                    operation: OperationName::GetDaemonStatus,
                    project_id: None,
                    result: resp.result,
                    watermark: resp.watermark,
                },
            )
            .await;
        }
        Err(ClientError::Remote(_)) => {}
        Err(err) => {
            cut(session, upd_tx, &err).await;
        }
    }
}

async fn handle_live_event_frame(
    config: &ClientConfig,
    session: &mut Session,
    upd_tx: &mpsc::Sender<BackendUpdate>,
    reader_slot: &mut LiveReaderSlot,
    last_cursor: &mut Option<EventCursor>,
    frame_res: Result<Option<SubscribeEventsFrame>, ClientError>,
) {
    match frame_res {
        Ok(Some(SubscribeEventsFrame::Events { events, cursor })) => {
            *last_cursor = Some(cursor);
            let event_types = events.iter().map(|e| e.event_type.clone()).collect();
            announce(
                upd_tx,
                BackendUpdate::EventsBatch {
                    count: events.len(),
                    event_types,
                    cursor,
                },
            )
            .await;
        }
        Ok(Some(SubscribeEventsFrame::ResyncRequired {
            current_watermark,
            reason,
            ..
        })) => {
            *last_cursor = Some(current_watermark);
            reader_slot.abort();
            resync_live_subscription(config, session, upd_tx, reader_slot, last_cursor, &reason)
                .await;
        }
        Ok(Some(_)) => {}
        Ok(None) => {
            reader_slot.abort();
            let eof_err = ClientError::Disconnected {
                operation: "SubscribeEvents",
            };
            cut(session, upd_tx, &eof_err).await;
        }
        Err(ClientError::Remote(ipc_err)) if ipc_err.code == ErrorCode::ResyncRequired => {
            reader_slot.abort();
            resync_live_subscription(
                config,
                session,
                upd_tx,
                reader_slot,
                last_cursor,
                &ipc_err.message,
            )
            .await;
        }
        Err(ClientError::Remote(_)) => {
            // Rejet transitoire du flux SubscribeEvents sans coupure du transport principal :
            // réessayer l'abonnement sur backoff borné tout en vérifiant la santé via heartbeat.
            reader_slot.abort();
            reader_slot.schedule_retry();
        }
        Err(err) => {
            reader_slot.abort();
            cut(session, upd_tx, &err).await;
        }
    }
}

async fn resync_live_subscription(
    config: &ClientConfig,
    session: &mut Session,
    upd_tx: &mpsc::Sender<BackendUpdate>,
    reader_slot: &mut LiveReaderSlot,
    last_cursor: &mut Option<EventCursor>,
    _reason: &str,
) {
    let Some(client) = session.client.as_mut() else {
        return;
    };
    match fetch_and_announce_snapshot(client, upd_tx).await {
        Ok(wm) => {
            *last_cursor = Some(wm);
            reader_slot.reset_backoff();
            reader_slot
                .try_open(config, session, upd_tx, last_cursor, false)
                .await;
        }
        Err(err) => cut(session, upd_tx, &err).await,
    }
}

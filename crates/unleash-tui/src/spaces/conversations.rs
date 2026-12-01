// SPDX-License-Identifier: Apache-2.0
//! Espace `Conversations` (`PAR-CONVERSATIONS-01..05`) : projets/missions, conversations structurées
//! `N+2 / N+1`, citations de preuves/rapports/décisions, confirmation explicite des décisions
//! (`RecordGoalDecision`, `RecordMissionDecision`) et alertes actives, avec conservation du brouillon
//! lors des déconnexions (`AC-F015-016`).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::text::Line;
use serde_json::{Map, Value};
use unleash_domain::{ProjectId, Revision};
use unleash_protocol::OperationName;
use uuid::Uuid;

use crate::backend::BackendUpdate;
use crate::sanitize::sanitize_single_line;
use crate::spaces::theme::{
    DispatchAttempt, SpaceLoadState, TrackedMutation, dispatch_tracked_command, draw_hints_bar,
    draw_selectable_list, draw_space_header_bar, draw_text_panel, format_ipc_error, move_index,
    request_query,
};
use crate::spaces::{KeyFlow, Transport};
use crate::state::{InputMode, TuiState};

/// Panneau actif dans `Conversations`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConversationsPane {
    /// Fils humains et missions associées.
    #[default]
    Threads,
    /// Messages et composeur de brouillon.
    Messages,
    /// Décisions, approbations et alertes.
    DecisionsAndAlerts,
}

impl ConversationsPane {
    const fn next(self) -> Self {
        match self {
            Self::Threads => Self::Messages,
            Self::Messages => Self::DecisionsAndAlerts,
            Self::DecisionsAndAlerts => Self::Threads,
        }
    }

    const fn prev(self) -> Self {
        match self {
            Self::Threads => Self::DecisionsAndAlerts,
            Self::Messages => Self::Threads,
            Self::DecisionsAndAlerts => Self::Messages,
        }
    }
}

/// Fil de conversation structurée `N+2 / N+1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadSummary {
    /// Identifiant du thread.
    pub thread_id: String,
    /// Titre ou sujet de la mission.
    pub title: String,
    /// Portée de visibilité (`N+2`, `N+1`, sans injection LLM implicite).
    pub visibility_scope: String,
    /// Identifiant mission rattaché.
    pub mission_id: Option<String>,
    /// Révision attendue.
    pub revision: Revision,
}

/// Message dans le thread sélectionné.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageEntry {
    /// Identifiant du message.
    pub message_id: String,
    /// Auteur (`user`, `leader`, `N+2`).
    pub author: String,
    /// Contenu textuel assaini.
    pub body: String,
    /// Citations éventuelles (`evidence:...`, `report:...`, `decision:...`).
    pub citations: Vec<String>,
}

/// Décision ou approbation à confirmer explicitement (`RecordGoalDecision` / `RecordMissionDecision`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionEntry {
    /// Identifiant de la décision.
    pub decision_id: String,
    /// Cible (`goal` ou `mission`).
    pub target_kind: String,
    /// Identifiant de l'agrégat cible.
    pub target_id: String,
    /// Verdict (`pending`, `approved`, `rejected`, `revise`).
    pub verdict: String,
    /// Révision examinée.
    pub revision: Revision,
}

/// État complet de l'espace `Conversations` (Missions, Conversations, Décisions & Alertes).
#[derive(Debug, Default)]
pub struct ConversationsState {
    /// État de cycle de vie de projection.
    pub load_state: SpaceLoadState,
    /// Panneau focalisé.
    pub pane: ConversationsPane,
    /// Threads lus.
    pub threads: Vec<ThreadSummary>,
    /// Index sélectionné dans `threads`.
    pub selected_thread: usize,
    /// Messages du thread sélectionné.
    pub messages: Vec<MessageEntry>,
    /// Décisions en attente ou enregistrées.
    pub decisions: Vec<DecisionEntry>,
    /// Sélection dans `decisions`.
    pub selected_decision: usize,
    /// Alertes liées aux missions/décisions.
    pub alerts: Vec<String>,
    /// Brouillon local conservé hors ligne sans soumission silencieuse (`PAR-CONVERSATIONS-05`).
    pub draft_message: String,
    /// Confirmation explicite exigée avant d'émettre une décision ou un message.
    pub pending_decision_confirm: Option<String>,
    /// Dernière commande suivie (`SendHumanMessage`, `RecordMissionDecision`).
    pub tracked_command: Option<TrackedMutation>,
}

impl ConversationsState {
    /// Gère les touches propres à `Conversations`.
    pub(crate) fn handle_key(
        state: &mut TuiState,
        key: KeyEvent,
        transport: Transport<'_>,
    ) -> KeyFlow {
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if !plain {
            return KeyFlow::Unhandled;
        }
        let conv = &mut state.spaces.conversations;
        match key.code {
            KeyCode::Right | KeyCode::Char('l') => {
                conv.pane = conv.pane.next();
                KeyFlow::Handled
            }
            KeyCode::Left | KeyCode::Char('h') => {
                conv.pane = conv.pane.prev();
                KeyFlow::Handled
            }
            KeyCode::Down | KeyCode::Char('j') => {
                match conv.pane {
                    ConversationsPane::Threads => {
                        move_index(&mut conv.selected_thread, conv.threads.len(), true);
                    }
                    ConversationsPane::DecisionsAndAlerts => {
                        move_index(&mut conv.selected_decision, conv.decisions.len(), true);
                    }
                    ConversationsPane::Messages => {}
                }
                KeyFlow::Handled
            }
            KeyCode::Up | KeyCode::Char('k') => {
                match conv.pane {
                    ConversationsPane::Threads => {
                        move_index(&mut conv.selected_thread, conv.threads.len(), false);
                    }
                    ConversationsPane::DecisionsAndAlerts => {
                        move_index(&mut conv.selected_decision, conv.decisions.len(), false);
                    }
                    ConversationsPane::Messages => {}
                }
                KeyFlow::Handled
            }
            KeyCode::Char('r') => {
                let project_id = state.spaces.overview.selected_project;
                let sent = request_query(
                    transport,
                    OperationName::ListConversations,
                    project_id,
                    Map::new(),
                );
                let _ = request_query(
                    transport,
                    OperationName::ListDecisions,
                    project_id,
                    Map::new(),
                );
                let _ = request_query(transport, OperationName::ListAlerts, project_id, Map::new());
                if sent {
                    state.spaces.conversations.load_state = SpaceLoadState::Loading;
                    state.status_line =
                        String::from("Conversations : lecture des fils, décisions et alertes…");
                } else {
                    state.status_line =
                        String::from("Transport indisponible : lecture Conversations non émise");
                }
                KeyFlow::Handled
            }
            KeyCode::Char('e') => {
                state.editor =
                    crate::editor::TuiEditor::new(&state.spaces.conversations.draft_message);
                state.mode = InputMode::Editing;
                state.status_line = String::from(
                    "Rédaction brouillon message (Esc: sauvegarder brouillon local sans envoi)",
                );
                KeyFlow::Handled
            }
            KeyCode::Char('c') => {
                confirm_decision(state, transport);
                KeyFlow::Handled
            }
            KeyCode::Char('s') => {
                send_draft_message(state, transport);
                KeyFlow::Handled
            }
            KeyCode::Esc => {
                if state
                    .spaces
                    .conversations
                    .pending_decision_confirm
                    .take()
                    .is_some()
                {
                    state.status_line = String::from("Confirmation de décision annulée");
                    return KeyFlow::Handled;
                }
                KeyFlow::Unhandled
            }
            _ => KeyFlow::Unhandled,
        }
    }

    /// Projette les réponses backend dans `ConversationsState`.
    pub(crate) fn apply_update(&mut self, update: &BackendUpdate) -> Option<String> {
        if let Some(tracked) = self.tracked_command.as_mut()
            && tracked.apply_backend_update(update)
        {
            return Some(tracked.status_line());
        }
        match update {
            BackendUpdate::Connected { .. } => {
                if matches!(self.load_state, SpaceLoadState::Disconnected(_)) {
                    self.load_state = if self.threads.is_empty() && self.decisions.is_empty() {
                        SpaceLoadState::Empty
                    } else {
                        SpaceLoadState::Ready
                    };
                }
                None
            }
            BackendUpdate::Disconnected { reason } => {
                self.load_state.mark_disconnected(reason);
                None
            }
            BackendUpdate::QueryAnswered {
                operation, result, ..
            } => self.project_query(*operation, result),
            BackendUpdate::QueryRefused { operation, error }
                if matches!(
                    operation,
                    OperationName::ListConversations
                        | OperationName::GetConversation
                        | OperationName::ListDecisions
                ) =>
            {
                let msg = format_ipc_error(error);
                self.load_state = SpaceLoadState::Error(msg.clone());
                Some(format!("Conversations ({}) : {msg}", operation.as_str()))
            }
            _ => None,
        }
    }

    fn project_query(&mut self, operation: OperationName, result: &Value) -> Option<String> {
        match operation {
            OperationName::ListConversations => {
                if let Some(arr) = result
                    .get("conversations")
                    .and_then(Value::as_array)
                    .or_else(|| result.as_array())
                {
                    self.threads = arr
                        .iter()
                        .enumerate()
                        .map(|(i, item)| ThreadSummary {
                            thread_id: item
                                .get("conversation_id")
                                .and_then(Value::as_str)
                                .map_or_else(|| format!("conv-{i}"), sanitize_single_line),
                            title: item
                                .get("title")
                                .and_then(Value::as_str)
                                .map_or_else(|| format!("Fil #{i}"), sanitize_single_line),
                            visibility_scope: item
                                .get("visibility")
                                .and_then(Value::as_str)
                                .map_or_else(|| String::from("N+1/N+2"), sanitize_single_line),
                            mission_id: item
                                .get("mission_id")
                                .and_then(Value::as_str)
                                .map(sanitize_single_line),
                            revision: Revision::new(
                                item.get("revision").and_then(Value::as_u64).unwrap_or(0),
                            ),
                        })
                        .collect();
                    self.selected_thread = 0;
                    self.load_state = if self.threads.is_empty() && self.decisions.is_empty() {
                        SpaceLoadState::Empty
                    } else {
                        SpaceLoadState::Ready
                    };
                }
                None
            }
            OperationName::GetConversation => {
                if let Some(arr) = result.get("messages").and_then(Value::as_array) {
                    self.messages = arr
                        .iter()
                        .enumerate()
                        .map(|(i, item)| MessageEntry {
                            message_id: item
                                .get("message_id")
                                .and_then(Value::as_str)
                                .map_or_else(|| format!("msg-{i}"), sanitize_single_line),
                            author: item
                                .get("author")
                                .and_then(Value::as_str)
                                .map_or_else(|| String::from("user"), sanitize_single_line),
                            body: item
                                .get("body")
                                .and_then(Value::as_str)
                                .map_or_else(String::new, sanitize_single_line),
                            citations: item
                                .get("citations")
                                .and_then(Value::as_array)
                                .map(|c| {
                                    c.iter()
                                        .filter_map(Value::as_str)
                                        .map(sanitize_single_line)
                                        .collect()
                                })
                                .unwrap_or_default(),
                        })
                        .collect();
                    self.load_state = SpaceLoadState::Ready;
                }
                None
            }
            OperationName::ListDecisions => {
                if let Some(arr) = result
                    .get("decisions")
                    .and_then(Value::as_array)
                    .or_else(|| result.as_array())
                {
                    self.decisions = arr
                        .iter()
                        .enumerate()
                        .map(|(i, item)| DecisionEntry {
                            decision_id: item
                                .get("decision_id")
                                .and_then(Value::as_str)
                                .map_or_else(|| format!("dec-{i}"), sanitize_single_line),
                            target_kind: item
                                .get("target_kind")
                                .and_then(Value::as_str)
                                .map_or_else(|| String::from("mission"), sanitize_single_line),
                            target_id: item
                                .get("target_id")
                                .and_then(Value::as_str)
                                .map_or_else(|| String::from("-"), sanitize_single_line),
                            verdict: item
                                .get("verdict")
                                .and_then(Value::as_str)
                                .map_or_else(|| String::from("pending"), sanitize_single_line),
                            revision: Revision::new(
                                item.get("revision").and_then(Value::as_u64).unwrap_or(0),
                            ),
                        })
                        .collect();
                    self.selected_decision = 0;
                    self.load_state = SpaceLoadState::Ready;
                }
                None
            }
            OperationName::ListAlerts => {
                if let Some(arr) = result
                    .get("alerts")
                    .and_then(Value::as_array)
                    .or_else(|| result.as_array())
                {
                    self.alerts = arr
                        .iter()
                        .filter_map(|v| v.get("message").and_then(Value::as_str))
                        .map(sanitize_single_line)
                        .collect();
                }
                None
            }
            _ => None,
        }
    }
}

fn confirm_decision(state: &mut TuiState, transport: Transport<'_>) {
    let Some(dec) = state
        .spaces
        .conversations
        .decisions
        .get(state.spaces.conversations.selected_decision)
        .cloned()
    else {
        state.status_line = String::from("Aucune décision sélectionnée à confirmer");
        return;
    };
    if state
        .spaces
        .conversations
        .pending_decision_confirm
        .as_deref()
        != Some(&dec.decision_id)
    {
        state.spaces.conversations.pending_decision_confirm = Some(dec.decision_id.clone());
        state.status_line = format!(
            "Confirmation explicite : rappuyer 'c' pour approuver {} {} (rev {})",
            dec.target_kind,
            dec.target_id,
            dec.revision.as_u64()
        );
        return;
    }
    state.spaces.conversations.pending_decision_confirm = None;
    let op = if dec.target_kind == "goal" {
        OperationName::RecordGoalDecision
    } else {
        OperationName::RecordMissionDecision
    };
    let mut payload = Map::new();
    payload.insert(
        String::from("decision_id"),
        Value::String(dec.decision_id.clone()),
    );
    payload.insert(
        String::from("verdict"),
        Value::String(String::from("approved")),
    );
    let project_id: Option<ProjectId> = state.spaces.overview.selected_project;
    let aggregate_id = dec
        .target_id
        .parse::<Uuid>()
        .unwrap_or_else(|_| project_id.map_or_else(Uuid::nil, ProjectId::as_uuid));
    match dispatch_tracked_command(
        &state.connection,
        state.authority_generation,
        state.spaces.conversations.tracked_command.as_ref(),
        transport,
        op,
        dec.target_id,
        project_id,
        aggregate_id,
        dec.revision,
        payload,
    ) {
        DispatchAttempt::Sent(tracked) => {
            state.status_line = tracked.status_line();
            state.spaces.conversations.tracked_command = Some(tracked);
        }
        DispatchAttempt::Blocked(reason) => state.status_line = reason,
    }
}

fn send_draft_message(state: &mut TuiState, transport: Transport<'_>) {
    let draft = state.spaces.conversations.draft_message.trim().to_owned();
    if draft.is_empty() {
        state.status_line = String::from("Brouillon vide : saisir avec 'e' avant 's'");
        return;
    }
    let Some(thread) = state
        .spaces
        .conversations
        .threads
        .get(state.spaces.conversations.selected_thread)
        .cloned()
    else {
        state.status_line = String::from("Aucun fil sélectionné : brouillon local conservé");
        return;
    };
    let mut payload = Map::new();
    payload.insert(
        String::from("conversation_id"),
        Value::String(thread.thread_id.clone()),
    );
    payload.insert(String::from("body"), Value::String(draft));
    let project_id: Option<ProjectId> = state.spaces.overview.selected_project;
    let aggregate_id = thread
        .thread_id
        .parse::<Uuid>()
        .unwrap_or_else(|_| project_id.map_or_else(Uuid::nil, ProjectId::as_uuid));

    match dispatch_tracked_command(
        &state.connection,
        state.authority_generation,
        state.spaces.conversations.tracked_command.as_ref(),
        transport,
        OperationName::SendHumanMessage,
        thread.thread_id,
        project_id,
        aggregate_id,
        thread.revision,
        payload,
    ) {
        DispatchAttempt::Sent(tracked) => {
            state.status_line = tracked.status_line();
            state.spaces.conversations.tracked_command = Some(tracked);
        }
        DispatchAttempt::Blocked(reason) => state.status_line = reason,
    }
}

/// Dessine l'espace `Conversations` (Missions, Threads `N+2/N+1`, Décisions & Alertes).
pub(crate) fn draw(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let conv = &state.spaces.conversations;
    let caps = &state.capabilities;
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(8),
            Constraint::Length(1),
        ])
        .split(area);
    let (Some(hdr), Some(body), Some(hints)) = (
        rows.first().copied(),
        rows.get(1).copied(),
        rows.get(2).copied(),
    ) else {
        return;
    };

    draw_space_header_bar(
        frame,
        hdr,
        "Conversations",
        "Missions, Fils N+2/N+1, Décisions & Alertes",
        &conv.load_state,
        caps,
    );

    let thread_rows: Vec<String> = conv
        .threads
        .iter()
        .map(|t| format!("{} [{}] {}", t.title, t.visibility_scope, t.thread_id))
        .collect();
    let msg_lines = message_lines(conv);
    let dec_lines = decision_alert_lines(conv);

    if area.width >= 100 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints(if state.inspector_open {
                vec![
                    Constraint::Percentage(32),
                    Constraint::Percentage(38),
                    Constraint::Percentage(30),
                ]
            } else {
                vec![Constraint::Percentage(45), Constraint::Percentage(55)]
            })
            .split(body);
        if let Some(left) = cols.first().copied() {
            draw_selectable_list(
                frame,
                left,
                " Fils & Missions ",
                &thread_rows,
                conv.selected_thread,
                conv.pane == ConversationsPane::Threads,
                caps,
                "Aucun fil de conversation actif",
            );
        }
        if let Some(center) = cols.get(1).copied() {
            draw_text_panel(
                frame,
                center,
                " Messages & Brouillon ",
                msg_lines,
                conv.pane == ConversationsPane::Messages,
                caps,
            );
        }
        if state.inspector_open
            && let Some(right) = cols.get(2).copied()
        {
            draw_text_panel(
                frame,
                right,
                " Décisions & Alertes ",
                dec_lines,
                conv.pane == ConversationsPane::DecisionsAndAlerts,
                caps,
            );
        }
    } else {
        match conv.pane {
            ConversationsPane::Threads => draw_selectable_list(
                frame,
                body,
                " Fils & Missions ",
                &thread_rows,
                conv.selected_thread,
                true,
                caps,
                "Aucun fil de conversation actif",
            ),
            ConversationsPane::Messages => {
                draw_text_panel(frame, body, " Messages & Brouillon ", msg_lines, true, caps);
            }
            ConversationsPane::DecisionsAndAlerts => {
                draw_text_panel(frame, body, " Décisions & Alertes ", dec_lines, true, caps);
            }
        }
    }

    draw_hints_bar(
        frame,
        hints,
        "h/l: panneau · j/k: naviguer · e: rédiger brouillon · s: envoyer · c: confirmer décision · r: relire",
        caps,
    );
}

fn message_lines(conv: &ConversationsState) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if conv.messages.is_empty() {
        lines.push(Line::from("Aucun message dans ce fil."));
    } else {
        for msg in conv.messages.iter().take(12) {
            let cites = if msg.citations.is_empty() {
                String::new()
            } else {
                format!(" [refs: {}]", msg.citations.join(", "))
            };
            lines.push(Line::from(format!("[{}] {}{cites}", msg.author, msg.body)));
        }
    }
    lines.push(Line::from(format!(
        "Brouillon local (conservé hors ligne) : {}",
        if conv.draft_message.is_empty() {
            "(vide)"
        } else {
            &conv.draft_message
        }
    )));
    if let Some(tracked) = &conv.tracked_command {
        lines.push(Line::from(tracked.status_line()));
    }
    lines
}

fn decision_alert_lines(conv: &ConversationsState) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from(format!("Décisions : {}", conv.decisions.len()))];
    for (idx, dec) in conv.decisions.iter().enumerate() {
        let mark = if idx == conv.selected_decision {
            "> "
        } else {
            "  "
        };
        lines.push(Line::from(format!(
            "{mark}{} {} [{}] rev {}",
            dec.target_kind,
            dec.target_id,
            dec.verdict,
            dec.revision.as_u64()
        )));
    }
    if let Some(pending) = &conv.pending_decision_confirm {
        lines.push(Line::from(format!(
            "[ATTENTE] Confirmation requise sur {pending} ('c' pour valider, Esc annuler)"
        )));
    }
    lines.push(Line::from(format!(
        "Alertes actives : {}",
        conv.alerts.len()
    )));
    for alert in conv.alerts.iter().take(5) {
        lines.push(Line::from(format!("  ! {alert}")));
    }
    lines
}

/// Lignes de `Conversations` en mode lecture linéaire accessible.
pub(crate) fn linear_lines(state: &TuiState) -> Vec<Line<'static>> {
    let conv = &state.spaces.conversations;
    let mut lines = vec![
        Line::from("Espace : Conversations"),
        Line::from(format!(
            "État Conversations : {}",
            conv.load_state.summary()
        )),
        Line::from(format!("Fils : {}", conv.threads.len())),
    ];
    for (idx, t) in conv.threads.iter().enumerate() {
        let mark = if idx == conv.selected_thread {
            "> "
        } else {
            "  "
        };
        lines.push(Line::from(format!(
            "{mark}{} [{}] {}",
            t.title, t.visibility_scope, t.thread_id
        )));
    }
    lines.extend(message_lines(conv));
    lines.extend(decision_alert_lines(conv));
    lines
}

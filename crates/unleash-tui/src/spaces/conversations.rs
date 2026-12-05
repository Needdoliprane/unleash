// SPDX-License-Identifier: Apache-2.0
//! Espace `Conversations` (`PAR-CONVERSATIONS-01..05`) : projets/missions, conversations structurées
//! `N+2 / N+1`, citations de preuves/rapports/décisions, confirmation explicite des décisions
//! (`RecordGoalDecision`, `RecordMissionDecision`) et alertes actives, avec conservation du brouillon
//! lors des déconnexions (`AC-F015-016`).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;
use serde_json::{Map, Value, json};
use unleash_domain::{ProjectId, Revision};
use unleash_protocol::{OperationName, ReceiptState};

use crate::backend::BackendUpdate;
use crate::sanitize::sanitize_single_line;
use crate::spaces::theme::{
    ConfirmStep, PendingConfirmation, SelectableList, SpaceLoadState, TrackedMutation,
    ascii_fold_opt, draw_hints_bar, draw_selectable_list, draw_space_header_bar, draw_text_panel,
    format_ipc_error, move_index, request_query, resolve_aggregate_id, restore_selection_by_id,
    split_space_frame, split_wide_columns, step_confirmation, step_list_navigation,
};
use crate::spaces::{KeyFlow, Transport};
use crate::state::{InputMode, Space, TuiState};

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
    /// Tours IA observés avec provenance durable fournie par le daemon.
    pub assistant_turns: Vec<Value>,
    /// Invocation dont la révision exacte est en cours de lecture avant interruption.
    pub pending_interruption: Option<(String, Option<ProjectId>)>,
    /// Décisions en attente ou enregistrées.
    pub decisions: Vec<DecisionEntry>,
    /// Sélection dans `decisions`.
    pub selected_decision: usize,
    /// Alertes liées aux missions/décisions.
    pub alerts: Vec<String>,
    /// Brouillon local conservé hors ligne sans soumission silencieuse (`PAR-CONVERSATIONS-05`).
    pub draft_message: String,
    /// Confirmation explicite exigée avant d'émettre une décision ou un message.
    pub pending_confirm: Option<PendingConfirmation>,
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
        if !matches!(
            step_confirmation(
                &mut state.spaces.conversations.pending_confirm,
                key,
                &state.connection,
                state.authority_generation,
                &mut state.spaces.conversations.tracked_command,
                transport,
                &mut state.status_line,
            ),
            ConfirmStep::NonePending
        ) {
            return KeyFlow::Handled;
        }
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if !plain {
            return KeyFlow::Unhandled;
        }
        let conv = &mut state.spaces.conversations;
        if handle_conversations_nav_key(conv, key.code) {
            return KeyFlow::Handled;
        }
        match key.code {
            KeyCode::Char('r') => {
                refresh_conversations(state, transport);
                KeyFlow::Handled
            }
            KeyCode::Char('e') => {
                let mut ed =
                    crate::editor::TuiEditor::new(&state.spaces.conversations.draft_message);
                ed.move_to_end();
                state.editor = ed;
                state.mode = InputMode::Editing;
                state.status_line = String::from(
                    "Rédaction brouillon message (Esc: sauvegarder brouillon local sans envoi)",
                );
                KeyFlow::Handled
            }
            KeyCode::Enter => {
                refresh_selected_conversation(state, transport);
                KeyFlow::Handled
            }
            KeyCode::Char('a') => {
                state.command_drawer =
                    crate::spaces::command_form::CommandFormState::open_operation(
                        state,
                        OperationName::SendHumanMessage,
                    );
                KeyFlow::Handled
            }
            KeyCode::Char('x') => {
                request_assistant_interruption(state, transport);
                KeyFlow::Handled
            }
            KeyCode::Char('c') => {
                queue_confirm_decision(state);
                KeyFlow::Handled
            }
            KeyCode::Char('s') => {
                queue_send_draft_message(state);
                KeyFlow::Handled
            }
            _ => KeyFlow::Unhandled,
        }
    }

    /// Projette les réponses backend dans `ConversationsState`.
    pub(crate) fn apply_update(&mut self, update: &BackendUpdate) -> Option<String> {
        if let Some(tracked) = self.tracked_command.as_mut()
            && tracked.apply_backend_update(update)
        {
            if tracked.operation == OperationName::SendHumanMessage.as_str()
                && matches!(
                    update,
                    BackendUpdate::Receipt { receipt } if receipt.state == ReceiptState::Completed
                )
            {
                self.draft_message.clear();
            }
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
            OperationName::ListConversations => self.project_conversations(result),
            OperationName::GetConversation => self.project_messages(result),
            OperationName::GetInvocation => {
                if let Some((id, project_id)) = &self.pending_interruption {
                    let invocation = result.get("invocation").unwrap_or(result);
                    if invocation.get("invocation_id").and_then(Value::as_str) == Some(id.as_str())
                        && let Some(revision) = invocation.get("revision").and_then(Value::as_u64)
                        && let Ok(aggregate_id) = id.parse()
                    {
                        let confirmation = PendingConfirmation::new(
                            OperationName::RequestInterruption,
                            id.clone(),
                            "Arrêter la réponse IA en cours",
                            *project_id,
                            aggregate_id,
                            Revision::new(revision),
                            Map::from_iter([
                                ("target_kind".into(), json!("invocation")),
                                ("target_id".into(), json!(id)),
                                (
                                    "reason".into(),
                                    json!("Arrêt demandé depuis la conversation"),
                                ),
                            ]),
                        );
                        let banner = confirmation.banner_line();
                        self.pending_confirm = Some(confirmation);
                        self.pending_interruption = None;
                        return Some(banner);
                    }
                }
            }
            OperationName::ListDecisions => self.project_decisions(result),
            OperationName::ListAlerts => {
                if let Some(arr) = result
                    .get("alerts")
                    .or_else(|| result.get("items"))
                    .and_then(Value::as_array)
                    .or_else(|| result.as_array())
                {
                    self.alerts = arr
                        .iter()
                        .filter_map(|v| v.get("message").and_then(Value::as_str))
                        .map(sanitize_single_line)
                        .collect();
                    self.load_state = self.compute_load_state();
                }
            }
            _ => {}
        }
        None
    }

    fn compute_load_state(&self) -> SpaceLoadState {
        if self.threads.is_empty()
            && self.messages.is_empty()
            && self.decisions.is_empty()
            && self.alerts.is_empty()
        {
            SpaceLoadState::Empty
        } else {
            SpaceLoadState::Ready
        }
    }

    fn project_conversations(&mut self, result: &Value) {
        let Some(arr) = result
            .get("conversations")
            .or_else(|| result.get("items"))
            .and_then(Value::as_array)
            .or_else(|| result.as_array())
        else {
            return;
        };
        let previous_id = self
            .threads
            .get(self.selected_thread)
            .map(|t| t.thread_id.clone());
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
                revision: Revision::new(item.get("revision").and_then(Value::as_u64).unwrap_or(0)),
            })
            .collect();
        restore_selection_by_id(
            &self.threads,
            previous_id.as_deref(),
            &mut self.selected_thread,
            |t| t.thread_id.as_str(),
        );
        self.load_state = self.compute_load_state();
    }

    fn project_messages(&mut self, result: &Value) {
        let expected = self
            .threads
            .get(self.selected_thread)
            .map(|t| t.thread_id.as_str());
        let returned = result
            .get("conversation")
            .and_then(|c| c.get("conversation_id"))
            .and_then(Value::as_str);
        if returned.is_some() && returned != expected {
            return;
        }
        self.assistant_turns = result
            .get("assistant_turns")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if let Some(revision) = result
            .get("conversation")
            .and_then(|c| c.get("revision"))
            .and_then(Value::as_u64)
            && let Some(thread) = self.threads.get_mut(self.selected_thread)
        {
            thread.revision = Revision::new(revision);
        }
        let Some(arr) = result
            .get("messages")
            .or_else(|| result.get("items"))
            .and_then(Value::as_array)
        else {
            return;
        };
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
        self.load_state = self.compute_load_state();
    }

    fn project_decisions(&mut self, result: &Value) {
        let Some(arr) = result
            .get("decisions")
            .or_else(|| result.get("items"))
            .and_then(Value::as_array)
            .or_else(|| result.as_array())
        else {
            return;
        };
        let previous_id = self
            .decisions
            .get(self.selected_decision)
            .map(|d| d.decision_id.clone());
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
                revision: Revision::new(item.get("revision").and_then(Value::as_u64).unwrap_or(0)),
            })
            .collect();
        restore_selection_by_id(
            &self.decisions,
            previous_id.as_deref(),
            &mut self.selected_decision,
            |d| d.decision_id.as_str(),
        );
        self.load_state = self.compute_load_state();
    }
}

fn queue_confirm_decision(state: &mut TuiState) {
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
    let aggregate_id = resolve_aggregate_id(Some(&dec.target_id), project_id);
    let confirm = PendingConfirmation::new(
        op,
        format!("{} {}", dec.target_kind, dec.target_id),
        "Enregistrer l'approbation humaine explicite",
        project_id,
        aggregate_id,
        dec.revision,
        payload,
    );
    state.status_line = confirm.banner_line();
    state.spaces.conversations.pending_confirm = Some(confirm);
}

fn queue_send_draft_message(state: &mut TuiState) {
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
    let aggregate_id = resolve_aggregate_id(Some(&thread.thread_id), project_id);
    let confirm = PendingConfirmation::new(
        OperationName::SendHumanMessage,
        thread.thread_id,
        "Envoyer le message brouillon (conservé localement jusqu'à Completed)",
        project_id,
        aggregate_id,
        thread.revision,
        payload,
    );
    state.status_line = confirm.banner_line();
    state.spaces.conversations.pending_confirm = Some(confirm);
}

fn handle_conversations_nav_key(conv: &mut ConversationsState, code: KeyCode) -> bool {
    match code {
        KeyCode::Right | KeyCode::Char('l') | KeyCode::Tab => {
            conv.pane = conv.pane.next();
            true
        }
        KeyCode::Left | KeyCode::Char('h') | KeyCode::BackTab => {
            conv.pane = conv.pane.prev();
            true
        }
        KeyCode::Down | KeyCode::Char('j') => {
            move_conversations_selection(conv, true);
            true
        }
        KeyCode::Up | KeyCode::Char('k') => {
            move_conversations_selection(conv, false);
            true
        }
        KeyCode::Home | KeyCode::End | KeyCode::PageUp | KeyCode::PageDown => {
            match conv.pane {
                ConversationsPane::Threads => {
                    let _ =
                        step_list_navigation(&mut conv.selected_thread, conv.threads.len(), code);
                }
                ConversationsPane::DecisionsAndAlerts => {
                    let _ = step_list_navigation(
                        &mut conv.selected_decision,
                        conv.decisions.len(),
                        code,
                    );
                }
                ConversationsPane::Messages => {}
            }
            true
        }
        _ => false,
    }
}

fn move_conversations_selection(conv: &mut ConversationsState, forward: bool) {
    match conv.pane {
        ConversationsPane::Threads => {
            move_index(&mut conv.selected_thread, conv.threads.len(), forward);
        }
        ConversationsPane::DecisionsAndAlerts => {
            move_index(&mut conv.selected_decision, conv.decisions.len(), forward);
        }
        ConversationsPane::Messages => {}
    }
}

fn refresh_selected_conversation(state: &mut TuiState, transport: Transport<'_>) {
    if let Some(thread) = state
        .spaces
        .conversations
        .threads
        .get(state.spaces.conversations.selected_thread)
    {
        let payload = Map::from_iter([("conversation_id".into(), json!(thread.thread_id))]);
        let _ = request_query(
            transport,
            OperationName::GetConversation,
            state.spaces.overview.selected_project,
            payload,
        );
    }
}

fn request_assistant_interruption(state: &mut TuiState, transport: Transport<'_>) {
    let invocation = state
        .spaces
        .conversations
        .assistant_turns
        .iter()
        .rev()
        .find(|t| {
            matches!(
                t.get("state").and_then(Value::as_str),
                Some("queued" | "running")
            )
        })
        .and_then(|t| t.get("invocation_id"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let Some(id) = invocation else {
        state.status_line = String::from("Aucune réponse IA en cours dans ce fil");
        return;
    };
    let project = state.spaces.overview.selected_project;
    if request_query(
        transport,
        OperationName::GetInvocation,
        project,
        Map::from_iter([("invocation_id".into(), json!(id))]),
    ) {
        state.spaces.conversations.pending_interruption = Some((id, project));
        state.status_line = String::from("Lecture de la révision de la réponse avant interruption");
    }
}

fn refresh_conversations(state: &mut TuiState, transport: Transport<'_>) {
    let project_id = state.spaces.overview.selected_project;
    state
        .spaces
        .settings
        .request_chat_preferences(transport, project_id);
    refresh_selected_conversation(state, transport);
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
        state.status_line = String::from("Conversations : lecture des fils, décisions et alertes…");
    } else {
        state.status_line =
            String::from("Transport indisponible : lecture Conversations non émise");
    }
}

/// Dessine l'espace `Conversations` (Missions, Threads `N+2/N+1`, Décisions & Alertes).
pub(crate) fn draw(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let Some((hdr, body, hints)) = split_space_frame(area) else {
        return;
    };
    let conv = &state.spaces.conversations;
    let caps = &state.capabilities;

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
    let live_edit = (state.mode == InputMode::Editing
        && state.active_space == Space::Conversations)
        .then(|| state.editor.text());
    let msg_lines = message_lines(conv, live_edit.as_deref(), caps.ascii_only);
    let dec_lines = decision_alert_lines(conv, caps.ascii_only);

    if area.width >= 100 {
        draw_wide(frame, body, state, &thread_rows, msg_lines, dec_lines);
    } else {
        draw_narrow(frame, body, state, &thread_rows, msg_lines, dec_lines);
    }

    draw_hints_bar(
        frame,
        hints,
        "h/l: panneau · j/k: naviguer · Entrée/r: relire · e: rédiger · s: humain · a: réponse IA · x: arrêter · c: décision",
        caps,
    );
}

fn draw_wide(
    frame: &mut Frame<'_>,
    body: Rect,
    state: &TuiState,
    thread_rows: &[String],
    msg_lines: Vec<Line<'static>>,
    dec_lines: Vec<Line<'static>>,
) {
    let conv = &state.spaces.conversations;
    let caps = &state.capabilities;
    let (left, center, right) =
        split_wide_columns(body, state.inspector_open, (32, 38, 30), (45, 55));
    if let Some(area) = left {
        draw_selectable_list(
            frame,
            area,
            &SelectableList {
                title: " Fils & Missions ",
                rows: thread_rows,
                selected: conv.selected_thread,
                focused: conv.pane == ConversationsPane::Threads,
                empty_label: "Aucun fil de conversation actif",
            },
            caps,
        );
    }
    if let Some(area) = center {
        draw_text_panel(
            frame,
            area,
            " Messages & Brouillon ",
            msg_lines,
            conv.pane == ConversationsPane::Messages,
            caps,
        );
    }
    if let Some(area) = right {
        draw_text_panel(
            frame,
            area,
            " Décisions & Alertes ",
            dec_lines,
            conv.pane == ConversationsPane::DecisionsAndAlerts,
            caps,
        );
    }
}

fn draw_narrow(
    frame: &mut Frame<'_>,
    body: Rect,
    state: &TuiState,
    thread_rows: &[String],
    msg_lines: Vec<Line<'static>>,
    dec_lines: Vec<Line<'static>>,
) {
    let conv = &state.spaces.conversations;
    let caps = &state.capabilities;
    match conv.pane {
        ConversationsPane::Threads => draw_selectable_list(
            frame,
            body,
            &SelectableList {
                title: " Fils & Missions ",
                rows: thread_rows,
                selected: conv.selected_thread,
                focused: true,
                empty_label: "Aucun fil de conversation actif",
            },
            caps,
        ),
        ConversationsPane::Messages => {
            draw_text_panel(frame, body, " Messages & Brouillon ", msg_lines, true, caps);
        }
        ConversationsPane::DecisionsAndAlerts => {
            draw_text_panel(frame, body, " Décisions & Alertes ", dec_lines, true, caps);
        }
    }
}

fn message_lines(
    conv: &ConversationsState,
    live_editor: Option<&str>,
    ascii: bool,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if conv.messages.is_empty() {
        lines.push(Line::from("Aucun message dans ce fil."));
    } else {
        for msg in conv
            .messages
            .iter()
            .skip(conv.messages.len().saturating_sub(12))
        {
            let cites = if msg.citations.is_empty() {
                String::new()
            } else {
                format!(" [refs: {}]", msg.citations.join(", "))
            };
            lines.push(Line::from(format!("[{}] {}{cites}", msg.author, msg.body)));
        }
    }
    for turn in &conv.assistant_turns {
        let text = |key| {
            turn.get(key)
                .and_then(Value::as_str)
                .unwrap_or("non observé")
        };
        lines.push(Line::from(sanitize_single_line(&format!(
            "IA [{}] {} · profil {} v{} · localité {} (observée {})",
            text("state"),
            text("model_id"),
            text("profile_id"),
            turn.get("profile_version")
                .map_or_else(|| "?".into(), Value::to_string),
            text("data_locality"),
            text("observed_locality")
        ))));
        lines.push(Line::from(sanitize_single_line(&format!(
            "invocation {} · tentative {} · durée {} ms · jetons entrée {} / sortie {}",
            text("invocation_id"),
            text("attempt_id"),
            turn.get("latency_ms")
                .map_or_else(|| "non observée".into(), Value::to_string),
            turn.get("input_tokens")
                .map_or_else(|| "non fournis".into(), Value::to_string),
            turn.get("output_tokens")
                .map_or_else(|| "non fournis".into(), Value::to_string)
        ))));
        if let Some(reason) = turn.get("reason").and_then(Value::as_str) {
            let display = if reason == "conversation_output_truncated" {
                format!("Limite de sortie atteinte : réponse tronquée. [{reason}]")
            } else {
                reason.to_owned()
            };
            lines.push(Line::from(ascii_fold_opt(
                ascii,
                &sanitize_single_line(&display),
            )));
        }
    }
    if let Some(live_text) = live_editor {
        lines.push(Line::from(ascii_fold_opt(
            ascii,
            "Brouillon local [EDITION EN COURS] (Esc: sauver) :",
        )));
        let split_lines: Vec<&str> = live_text.split('\n').collect();
        let total = split_lines.len();
        for (idx, raw_line) in split_lines.into_iter().take(12).enumerate() {
            let suffix = if idx + 1 == total { "_" } else { "" };
            lines.push(Line::from(format!(
                "  | {}{suffix}",
                sanitize_single_line(raw_line)
            )));
        }
    } else if conv.draft_message.is_empty() {
        lines.push(Line::from(ascii_fold_opt(
            ascii,
            "Brouillon local (conservé hors ligne) : (vide)",
        )));
    } else {
        lines.push(Line::from(ascii_fold_opt(
            ascii,
            "Brouillon local (conservé hors ligne) :",
        )));
        for raw_line in conv.draft_message.split('\n').take(12) {
            lines.push(Line::from(format!(
                "  | {}",
                sanitize_single_line(raw_line)
            )));
        }
    }
    if let Some(tracked) = &conv.tracked_command {
        lines.push(Line::from(tracked.status_line_for(ascii)));
    }
    lines
}

fn decision_alert_lines(conv: &ConversationsState, ascii: bool) -> Vec<Line<'static>> {
    let dec_lbl = ascii_fold_opt(ascii, "Décisions");
    let mut lines = vec![Line::from(format!("{dec_lbl} : {}", conv.decisions.len()))];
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
    if let Some(confirm) = &conv.pending_confirm {
        lines.push(Line::from(confirm.banner_line_for(ascii)));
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
    let ascii = state.capabilities.ascii_only;
    let etat_lbl = ascii_fold_opt(ascii, "État Conversations");
    let mut lines = vec![
        Line::from(format!(
            "{etat_lbl} : {}",
            conv.load_state.summary_for(ascii)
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
    let live_edit = (state.mode == InputMode::Editing
        && state.active_space == Space::Conversations)
        .then(|| state.editor.text());
    lines.extend(message_lines(conv, live_edit.as_deref(), ascii));
    lines.extend(decision_alert_lines(conv, ascii));
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::TerminalCapabilities;

    #[test]
    fn t_v2_tui_chat_truncation_reason_is_explicit_without_partial_answer() {
        let conv = ConversationsState {
            assistant_turns: vec![json!({
                "state":"failed",
                "reason":"conversation_output_truncated",
                "output_tokens":64
            })],
            ..ConversationsState::default()
        };
        let backend = ratatui::backend::TestBackend::new(160, 12);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| {
                frame.render_widget(
                    ratatui::widgets::Paragraph::new(message_lines(&conv, None, false)),
                    frame.area(),
                );
            })
            .unwrap();
        let screen = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>();
        assert!(screen.contains("Limite de sortie atteinte : réponse tronquée"));
        assert!(screen.contains("conversation_output_truncated"));
        assert!(screen.contains("IA [failed]"));
        assert!(!screen.contains("[assistant]"));
    }
    #[test]
    fn t_v2_tui_chat_stop_waits_for_exact_invocation_revision() {
        let mut conv = ConversationsState::default();
        let invocation = "00000000-0000-4000-8000-000000000103";
        let project = ProjectId::from_u128(12);
        conv.pending_interruption = Some((invocation.into(), Some(project)));
        conv.project_query(
            OperationName::GetInvocation,
            &json!({
                "invocation":{"invocation_id":invocation,"revision":9}
            }),
        );
        let confirmation = conv.pending_confirm.as_ref().unwrap();
        assert_eq!(confirmation.target.expected_revision, Revision::new(9));
        assert_eq!(confirmation.target.project_id, Some(project));
        assert_eq!(
            confirmation.payload.get("target_kind").unwrap(),
            "invocation"
        );
        assert_eq!(confirmation.payload.get("target_id").unwrap(), invocation);
        assert!(conv.pending_interruption.is_none());
    }

    #[test]
    fn t_v2_chat_projection_displays_assistant_provenance_and_reloads_revision() {
        let mut state = TuiState::new(TerminalCapabilities::default());
        state.spaces.conversations.threads.push(ThreadSummary {
            thread_id: "conversation-v2".into(),
            title: "Question".into(),
            visibility_scope: "project".into(),
            mission_id: None,
            revision: Revision::new(1),
        });
        state.spaces.conversations.project_messages(&json!({
            "conversation":{"conversation_id":"conversation-v2","revision":4},
            "messages":[{"message_id":"answer","author":"assistant","body":"Réponse persistée"}],
            "assistant_turns":[{"state":"succeeded","profile_id":"profile","profile_version":3,
                "model_id":"fixture-model","data_locality":"local_only","observed_locality":"local_machine",
                "invocation_id":"invocation","attempt_id":"attempt","latency_ms":123,"input_tokens":8,"output_tokens":5}]
        }));
        let output = linear_lines(&state)
            .into_iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        for expected in [
            "[assistant] Réponse persistée",
            "fixture-model",
            "local_machine",
            "123 ms",
            "entrée 8 / sortie 5",
            "invocation",
            "attempt",
        ] {
            assert!(output.contains(expected), "{expected}: {output}");
        }
        assert_eq!(
            state.spaces.conversations.threads.first().unwrap().revision,
            Revision::new(4)
        );
        state.spaces.conversations.project_messages(&json!({
            "conversation":{"conversation_id":"another","revision":9},"messages":[],"assistant_turns":[]
        }));
        assert_eq!(
            state.spaces.conversations.messages.len(),
            1,
            "Late response for other thread ignored"
        );
    }
}

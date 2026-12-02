// SPDX-License-Identifier: Apache-2.0
//! Boucle événementielle unique (`crossterm::event::EventStream` sous Tokio) et pont I/O
//! asynchrone vers `unleash_client::UnleashClient` (`ADR-15` règle 4).

use std::future::poll_fn;
use std::pin::Pin;

use crossterm::event::{Event, EventStream, KeyCode, KeyEvent, KeyModifiers};
use futures_core::Stream;
use ratatui::backend::Backend;
use tokio::sync::mpsc;
use unleash_client::ClientConfig;
use unleash_protocol::{OperationKind, OperationName};

pub use crate::backend::{BackendCommand, BackendUpdate, run_backend_io_worker};
use crate::spaces::{self, KeyFlow, WorkflowsSubView, overview_panel::OverviewSubView};
use crate::state::{
    ConnectionBanner, EVENT_PAGE_LIMIT, FocusPane, InputMode, MAX_NOTIFICATION_QUEUE, Space,
    TuiState,
};
use crate::terminal::{TerminalCapabilities, TerminalGuard, TerminalLifecycleError};
use crate::ui::draw;

/// Traite un événement clavier/terminal/redimensionnement sur `TuiState` de manière déterministe
/// (utilisé à la fois par la boucle interactive `run_tui` et par les tests `TestBackend`).
pub fn handle_terminal_event(
    state: &mut TuiState,
    event: Event,
    backend_tx: Option<&mpsc::Sender<BackendCommand>>,
) {
    let previous_space = state.active_space;
    match event {
        Event::Key(key) => handle_key_event(state, key, backend_tx),
        Event::Paste(pasted) => {
            // Collage contrôlé : jamais interprété comme soumission ni commande globale.
            if state.mode == InputMode::Editing {
                state.editor.insert_str(&pasted);
            } else if state.mode == InputMode::Search {
                state
                    .filter_query
                    .push_str(&pasted.replace(['\r', '\n'], " "));
                state.recompute_visible_agents();
                state.load_event_page(0);
            } else if state.mode == InputMode::PtyAttached {
                let _ = state.pty.queue_input(pasted.as_bytes());
            } else if state.mode == InputMode::Navigation
                && state
                    .command_drawer
                    .as_ref()
                    .is_some_and(|drawer| drawer.editing_field)
            {
                spaces::command_form::CommandFormState::handle_paste(state, &pasted);
            } else if state.mode == InputMode::SecretEntry {
                // Jamais conserver d'octets secrets dans l'état TUI : seul le masque est compté.
                for _ in pasted.chars() {
                    state.spaces.settings.push_masked_secret_char();
                }
            }
        }
        Event::Resize(cols, rows) => {
            state.pty.resize(rows / 3, cols / 2);
            state.status_line =
                format!("Redimensionné {cols}x{rows} (sélection et brouillon conservés)");
        }
        Event::FocusGained | Event::FocusLost | Event::Mouse(_) => {}
    }
    if previous_space != Space::Workflows
        && state.active_space == Space::Workflows
        && state.spaces.workflows_view == WorkflowsSubView::Runs
        && !state.fixture
    {
        state.workflows.enter(backend_tx);
    }
}

fn handle_key_event(
    state: &mut TuiState,
    key: KeyEvent,
    backend_tx: Option<&mpsc::Sender<BackendCommand>>,
) {
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        state.should_quit = true;
        return;
    }

    match state.mode {
        InputMode::PtyAttached => {
            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char(']') {
                state.pty.detach();
                state.mode = InputMode::Navigation;
                state.status_line = String::from("PTY détaché (processus backend toujours actif)");
                return;
            }
            if let KeyCode::Char(c) = key.code {
                let mut buf = [0u8; 4];
                let s = c.encode_utf8(&mut buf);
                let _ = state.pty.queue_input(s.as_bytes());
            } else if key.code == KeyCode::Enter {
                let _ = state.pty.queue_input(b"\n");
            }
        }
        InputMode::Editing => handle_editing_key(state, key),
        InputMode::Search => match key.code {
            KeyCode::Esc | KeyCode::Enter => {
                state.mode = InputMode::Navigation;
            }
            KeyCode::Backspace => {
                state.filter_query.pop();
                state.recompute_visible_agents();
                state.load_event_page(0);
            }
            KeyCode::Char(c) => {
                state.filter_query.push(c);
                state.recompute_visible_agents();
                state.load_event_page(0);
            }
            _ => {}
        },
        InputMode::SecretEntry => handle_secret_entry_key(state, key, backend_tx),
        InputMode::Palette => handle_palette_key(state, key, backend_tx),
        InputMode::Help => {
            if matches!(key.code, KeyCode::Esc | KeyCode::Char('?' | 'q')) {
                state.mode = InputMode::Navigation;
            }
        }
        InputMode::Navigation => handle_navigation_key(state, key, backend_tx),
    }
}

fn handle_secret_entry_key(
    state: &mut TuiState,
    key: KeyEvent,
    backend_tx: Option<&mpsc::Sender<BackendCommand>>,
) {
    let has_mod = key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
    match key.code {
        KeyCode::Esc => {
            state.spaces.settings.cancel_secret_import();
            state.mode = InputMode::Navigation;
            state.status_line = String::from("Import secret masqué annulé");
        }
        KeyCode::Tab if !has_mod => {
            state.spaces.settings.cycle_secret_target();
            let (ns, purpose, kind, _, target_id) = state.spaces.settings.current_secret_target();
            state.status_line = format!("Cible secret : {ns}/{purpose} ({kind}) -> {target_id}");
        }
        KeyCode::Enter if !has_mod => {
            spaces::settings::SettingsState::submit_secret_import(state, backend_tx);
            state.mode = InputMode::Navigation;
        }
        KeyCode::Backspace if !has_mod => state.spaces.settings.pop_masked_secret_char(),
        KeyCode::Char(_) if !has_mod => state.spaces.settings.push_masked_secret_char(),
        _ => {}
    }
}

fn handle_editing_key(state: &mut TuiState, key: KeyEvent) {
    match key.code {
        KeyCode::Esc => {
            let text = state.editor.text();
            if state.active_space == Space::Skills {
                state.spaces.studio.sync_draft_from_editor(text);
            } else if state.active_space == Space::Conversations {
                state.spaces.conversations.draft_message = text;
            } else if state.active_space == Space::Workflows
                && state.spaces.workflows_view == WorkflowsSubView::Automations
            {
                state.spaces.automations.sync_draft_from_editor(text);
            }
            state.mode = InputMode::Navigation;
            state.status_line = String::from("Retour en navigation (brouillon conservé)");
        }
        KeyCode::Enter => state.editor.insert_char('\n'),
        KeyCode::Backspace => state.editor.backspace(),
        KeyCode::Up => state.editor.move_up(),
        KeyCode::Down => state.editor.move_down(),
        KeyCode::Left => state.editor.move_left(),
        KeyCode::Right => state.editor.move_right(),
        KeyCode::Char('z') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            let _ = state.editor.undo();
        }
        KeyCode::Char('y') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            let _ = state.editor.redo();
        }
        KeyCode::Char(c) => state.editor.insert_char(c),
        _ => {}
    }
}

fn handle_palette_key(
    state: &mut TuiState,
    key: KeyEvent,
    backend_tx: Option<&mpsc::Sender<BackendCommand>>,
) {
    let filtered_len = state.filtered_palette_commands().len();
    match key.code {
        KeyCode::Esc => state.mode = InputMode::Navigation,
        KeyCode::Backspace => {
            state.palette_query.pop();
            state.palette_selected = 0;
        }
        KeyCode::Up => {
            state.palette_selected = state.palette_selected.saturating_sub(1);
        }
        KeyCode::Down => {
            if state.palette_selected + 1 < filtered_len {
                state.palette_selected += 1;
            }
        }
        KeyCode::Enter => {
            let chosen = state
                .filtered_palette_commands()
                .get(state.palette_selected)
                .map(|c| (c.space, c.operation, c.label, c.par_group));
            if let Some((space, op, label, par_group)) = chosen {
                state.active_space = space;
                state.mode = InputMode::Navigation;
                if par_group.is_some_and(|g| g.starts_with("PAR-AUTOMATION-")) {
                    state.spaces.workflows_view = WorkflowsSubView::Automations;
                } else if space == Space::Workflows {
                    state.spaces.workflows_view = WorkflowsSubView::Runs;
                }
                if par_group == Some("PAR-ONBOARDING-01") {
                    state.spaces.overview_meta.sub_view = OverviewSubView::DashboardAndOnboarding;
                }
                if op == OperationName::BeginSecretImport {
                    let (ns, purpose, kind, t_kind, t_id) =
                        state.spaces.settings.current_secret_target();
                    state
                        .spaces
                        .settings
                        .open_secret_import_full(ns, purpose, kind, t_kind, &t_id);
                    state.command_drawer = None;
                    state.inspector_open = true;
                    state.mode = InputMode::SecretEntry;
                    state.status_line = format!(
                        "Import secret masqué ({ns}/{t_id} — Tab: cible · Entrée: BeginSecretImport · Esc: annuler)"
                    );
                    return;
                }
                if op.kind() == OperationKind::Command {
                    if op == OperationName::ReviseProject
                        && let Some(pid) = state.spaces.overview.selected_project
                        && let Some(tx) = backend_tx
                        && matches!(state.connection, ConnectionBanner::Connected { .. })
                    {
                        let _ = tx.try_send(BackendCommand::Query {
                            operation: OperationName::GetProject,
                            project_id: Some(pid),
                            payload: serde_json::Map::new(),
                        });
                    }
                    if let Some(drawer) =
                        spaces::command_form::CommandFormState::open_operation(state, op)
                    {
                        state.status_line = format!(
                            "Formulaire {} — Tab: champ · Entrée: éditer · Ctrl+S: soumettre · Esc: fermer",
                            op.as_str()
                        );
                        state.command_drawer = Some(drawer);
                    }
                } else {
                    state.command_drawer = None;
                    state.status_line = format!("Palette : {label} ({})", op.as_str());
                    if let Some(tx) = backend_tx
                        && op.kind() == OperationKind::Query
                        && (space != Space::Workflows || op != OperationName::ListProjects)
                    {
                        dispatch_palette_query(state, op, tx);
                    }
                }
            }
        }
        KeyCode::Char(c) => {
            state.palette_query.push(c);
            state.palette_selected = 0;
        }
        _ => {}
    }
}

fn dispatch_palette_query(
    state: &mut TuiState,
    op: OperationName,
    tx: &mpsc::Sender<BackendCommand>,
) {
    let selected_project = state.spaces.overview.selected_project;
    match op {
        OperationName::GetOverview => {
            let _ = tx.try_send(BackendCommand::ExecuteQuery { operation: op });
        }
        OperationName::GetDaemonStatus
        | OperationName::GetHealth
        | OperationName::ReadGuardHealth
        | OperationName::InspectRecovery
        | OperationName::ListConnectorAccounts => {
            let _ = tx.try_send(BackendCommand::Query {
                operation: op,
                project_id: None,
                payload: serde_json::Map::new(),
            });
        }
        OperationName::ReadSettings => {
            let (project_id, payload) = spaces::settings::settings_query_target(selected_project);
            let _ = tx.try_send(BackendCommand::Query {
                operation: op,
                project_id,
                payload,
            });
        }
        OperationName::ReadPolicySummary
        | OperationName::ListProjects
        | OperationName::ListAgents
        | OperationName::ListInvocations
        | OperationName::ListConversations
        | OperationName::ListDecisions
        | OperationName::ListAlerts
        | OperationName::ListGuidedTemplates
        | OperationName::ListDependencies
        | OperationName::ListReports
        | OperationName::SearchAutomations
        | OperationName::SearchSkills
        | OperationName::SearchRoles
        | OperationName::SearchKnowledge
        | OperationName::ListAssignments
        | OperationName::ListProcesses
        | OperationName::DiscoverTerminals => {
            let _ = tx.try_send(BackendCommand::Query {
                operation: op,
                project_id: selected_project,
                payload: serde_json::Map::new(),
            });
        }
        _ => dispatch_palette_target_query(state, op, selected_project, tx),
    }
}

fn dispatch_palette_target_query(
    state: &mut TuiState,
    op: OperationName,
    selected_project: Option<unleash_domain::ProjectId>,
    tx: &mpsc::Sender<BackendCommand>,
) {
    match op {
        OperationName::ListProviderProfiles => {
            let mut payload = serde_json::Map::new();
            payload.insert(String::from("limit"), serde_json::Value::from(50u64));
            let _ = tx.try_send(BackendCommand::Query {
                operation: op,
                project_id: selected_project,
                payload,
            });
        }
        OperationName::ListWorktrees => {
            if let Some(repo_id) = &state.spaces.workspaces.repo_id {
                let mut payload = serde_json::Map::new();
                payload.insert(
                    String::from("repo_id"),
                    serde_json::Value::String(repo_id.clone()),
                );
                let _ = tx.try_send(BackendCommand::Query {
                    operation: op,
                    project_id: selected_project,
                    payload,
                });
            } else {
                state.status_line = String::from(
                    "Palette : ListWorktrees requiert repo_id (lancer GetProject / sélectionner projet)",
                );
            }
        }
        OperationName::GetProject | OperationName::ListRuns => {
            if selected_project.is_some() {
                let _ = tx.try_send(BackendCommand::Query {
                    operation: op,
                    project_id: selected_project,
                    payload: serde_json::Map::new(),
                });
            } else {
                state.status_line =
                    format!("Palette : {} requiert un projet sélectionné", op.as_str());
            }
        }
        OperationName::GetAgent | OperationName::GetInvocation | OperationName::ReadTerminalLog => {
            dispatch_palette_entity_query(state, op, selected_project, tx);
        }
        _ => {
            state.status_line = format!(
                "Palette : espace ouvert — sélectionner l'élément cible pour {}",
                op.as_str()
            );
        }
    }
}

fn dispatch_palette_entity_query(
    state: &mut TuiState,
    op: OperationName,
    selected_project: Option<unleash_domain::ProjectId>,
    tx: &mpsc::Sender<BackendCommand>,
) {
    match op {
        OperationName::GetAgent => {
            if let Some(ag) = state
                .spaces
                .agents
                .entries
                .get(state.spaces.agents.selected_agent)
            {
                let mut payload = serde_json::Map::new();
                payload.insert(
                    String::from("agent_id"),
                    serde_json::Value::String(ag.agent_id.clone()),
                );
                let _ = tx.try_send(BackendCommand::Query {
                    operation: op,
                    project_id: selected_project,
                    payload,
                });
            } else {
                state.status_line = String::from("Palette : sélectionner un agent avant GetAgent");
            }
        }
        OperationName::GetInvocation => {
            if let Some(inv) = state
                .spaces
                .agents
                .invocations
                .get(state.spaces.agents.selected_invocation)
            {
                let mut payload = serde_json::Map::new();
                payload.insert(
                    String::from("invocation_id"),
                    serde_json::Value::String(inv.invocation_id.clone()),
                );
                payload.insert(
                    String::from("after_attempt_ordinal"),
                    serde_json::Value::from(0u64),
                );
                payload.insert(String::from("limit"), serde_json::Value::from(20u64));
                let _ = tx.try_send(BackendCommand::Query {
                    operation: op,
                    project_id: selected_project,
                    payload,
                });
            } else {
                state.status_line =
                    String::from("Palette : sélectionner une invocation avant GetInvocation");
            }
        }
        OperationName::ReadTerminalLog => {
            if let Some(proc_entry) = state
                .spaces
                .terminals
                .processes
                .get(state.spaces.terminals.selected_process)
            {
                let mut payload = serde_json::Map::new();
                payload.insert(
                    String::from("terminal_id"),
                    serde_json::Value::String(proc_entry.terminal_id.clone()),
                );
                payload.insert(
                    String::from("after_offset"),
                    serde_json::Value::from(state.spaces.terminals.log_offset as u64),
                );
                payload.insert(
                    String::from("max_bytes"),
                    serde_json::Value::from(65_536u64),
                );
                let _ = tx.try_send(BackendCommand::Query {
                    operation: op,
                    project_id: proc_entry.project_id.or(selected_project),
                    payload,
                });
            } else {
                state.status_line =
                    String::from("Palette : sélectionner un terminal avant ReadTerminalLog");
            }
        }
        _ => {}
    }
}

fn handle_navigation_key(
    state: &mut TuiState,
    key: KeyEvent,
    backend_tx: Option<&mpsc::Sender<BackendCommand>>,
) {
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('p') {
        state.mode = InputMode::Palette;
        state.palette_query.clear();
        state.palette_selected = 0;
        return;
    }
    if !state.fixture
        && state.command_drawer.is_some()
        && spaces::command_form::CommandFormState::handle_key(state, key, backend_tx)
            == KeyFlow::Handled
    {
        return;
    }
    if !state.fixture && spaces::handle_navigation_key(state, key, backend_tx) == KeyFlow::Handled {
        return;
    }

    match key.code {
        KeyCode::Char('q') => state.should_quit = true,
        KeyCode::Tab => state.focus = state.focus.next(),
        KeyCode::BackTab => state.focus = state.focus.prev(),
        KeyCode::Char('/') => state.mode = InputMode::Search,
        KeyCode::Char('?') => state.mode = InputMode::Help,
        KeyCode::Char('i') => state.inspector_open = !state.inspector_open,
        KeyCode::Char('e') => {
            state.focus = FocusPane::Editor;
            state.mode = InputMode::Editing;
        }
        KeyCode::Char('a') => {
            state.focus = FocusPane::Pty;
            if state.fixture {
                state.pty.attach("lease-001", 7);
                state.mode = InputMode::PtyAttached;
            } else {
                state.status_line = String::from("Aucune session PTY disponible");
            }
        }
        KeyCode::Char(']') => {
            state.active_space = state.active_space.next();
            if let Some(tx) = backend_tx
                && (state.active_space != Space::Workflows || state.fixture)
            {
                let _ = tx.try_send(BackendCommand::ExecuteQuery {
                    operation: OperationName::GetOverview,
                });
            }
        }
        KeyCode::Char('[') => state.active_space = state.active_space.prev(),
        KeyCode::Char(d @ '0'..='9') => {
            let idx = match d {
                '1' => 0,
                '2' => 1,
                '3' => 2,
                '4' => 3,
                '5' => 4,
                '6' => 5,
                '7' => 6,
                '8' => 7,
                '9' => 8,
                _ => 9,
            };
            if let Some(space) = Space::ALL.get(idx).copied() {
                state.active_space = space;
                state.status_line = format!("Espace actif : {}", space.label());
            }
        }
        KeyCode::Down | KeyCode::Char('j') => move_selection_down(state),
        KeyCode::Up | KeyCode::Char('k') => move_selection_up(state),
        KeyCode::Enter | KeyCode::Left | KeyCode::Right => toggle_selected_agent(state),
        KeyCode::Char('n') => {
            let next_offset = (state.event_page_offset + EVENT_PAGE_LIMIT)
                .min(state.total_events.saturating_sub(EVENT_PAGE_LIMIT));
            state.load_event_page(next_offset);
        }
        KeyCode::Char('p') => {
            let prev_offset = state.event_page_offset.saturating_sub(EVENT_PAGE_LIMIT);
            state.load_event_page(prev_offset);
        }
        _ => {}
    }
}

fn move_selection_down(state: &mut TuiState) {
    match state.focus {
        FocusPane::AgentTree => {
            if state.selected_agent_pos + 1 < state.visible_agent_indices.len() {
                state.selected_agent_pos += 1;
            }
        }
        FocusPane::Timeline => {
            if state.selected_event_pos + 1 < state.event_page.len() {
                state.selected_event_pos += 1;
            }
        }
        FocusPane::DiffViewer => {
            let next = (state.diff_scroll_line + 20).min(state.total_diff_lines.saturating_sub(1));
            state.load_diff_window(next, 40);
        }
        FocusPane::Editor => state.editor.move_down(),
        FocusPane::Pty => {}
    }
}

fn move_selection_up(state: &mut TuiState) {
    match state.focus {
        FocusPane::AgentTree => {
            state.selected_agent_pos = state.selected_agent_pos.saturating_sub(1);
        }
        FocusPane::Timeline => {
            state.selected_event_pos = state.selected_event_pos.saturating_sub(1);
        }
        FocusPane::DiffViewer => {
            let prev = state.diff_scroll_line.saturating_sub(20);
            state.load_diff_window(prev, 40);
        }
        FocusPane::Editor => state.editor.move_up(),
        FocusPane::Pty => {}
    }
}

fn toggle_selected_agent(state: &mut TuiState) {
    if state.focus != FocusPane::AgentTree {
        return;
    }
    let Some(agent_id) = state
        .selected_agent()
        .filter(|a| a.has_children)
        .map(|a| a.id.clone())
    else {
        return;
    };
    if !state.collapsed_agent_ids.remove(&agent_id) {
        state.collapsed_agent_ids.insert(agent_id);
    }
    state.recompute_visible_agents();
}

/// Applique une mise à jour asynchrone reçue depuis `unleash-client`, sans canal de commandes.
pub fn apply_backend_update(state: &mut TuiState, update: BackendUpdate) {
    apply_backend_update_with_transport(state, update, None);
}

/// Projette une mise à jour dans l'espace concerné et conserve la connexion commune.
pub fn apply_backend_update_with_transport(
    state: &mut TuiState,
    update: BackendUpdate,
    backend_tx: Option<&mpsc::Sender<BackendCommand>>,
) {
    let watermark = match update {
        BackendUpdate::Lineage {
            authority_generation,
        } => {
            state.authority_generation = Some(authority_generation);
            None
        }
        BackendUpdate::Connected { cursor } => {
            state.connection = ConnectionBanner::Connected { cursor };
            state.push_notification("Connexion IPC v2 établie avec le daemon");
            spaces::apply_update(state, BackendUpdate::Connected { cursor }, backend_tx);
            if !state.fixture
                && spaces::emit(
                    backend_tx,
                    BackendCommand::ExecuteQuery {
                        operation: OperationName::GetStateSnapshot,
                    },
                ) == spaces::Emission::QueueClosed
            {
                state.spaces.overview.read = spaces::overview::OverviewRead::Failed {
                    detail: String::from("File I/O saturée ou fermée"),
                };
            }
            None
        }
        BackendUpdate::WorkflowProjects { result } => state.workflows.projects_read(result),
        BackendUpdate::WorkflowPage { ticket, result } => state.workflows.page_read(ticket, result),
        BackendUpdate::WorkflowDetail { ticket, result } => state
            .workflows
            .detail_read_with_transport(ticket, result, backend_tx),
        BackendUpdate::Disconnected { reason } => {
            state.authority_generation = None;
            state.workflows.disconnect(&reason);
            spaces::apply_update(
                state,
                BackendUpdate::Disconnected {
                    reason: reason.clone(),
                },
                backend_tx,
            );
            state.connection = ConnectionBanner::Disconnected { reason };
            state.push_notification("Transport daemon interrompu (brouillons préservés)");
            None
        }
        other => {
            if let BackendUpdate::QueryAnswered {
                operation: operation @ (OperationName::GetRun | OperationName::SearchEvents),
                ref result,
                ..
            } = other
            {
                state.workflows.apply_query_answered(operation, result);
            }
            spaces::apply_update(state, other, backend_tx);
            None
        }
    };
    if let Some(cursor) = watermark {
        state.connection = ConnectionBanner::Connected {
            cursor: Some(cursor),
        };
    }
}

/// Reçoit la prochaine mise à jour du worker I/O ou bascule en attente passive dès que le
/// canal se ferme, afin d'éviter toute boucle de redraw à 100 % CPU lorsque le daemon est absent.
async fn recv_update(upd_rx: &mut Option<mpsc::Receiver<BackendUpdate>>) -> BackendUpdate {
    if let Some(rx) = upd_rx.as_mut() {
        if let Some(upd) = rx.recv().await {
            return upd;
        }
        *upd_rx = None;
    }
    std::future::pending().await
}

/// Boucle événementielle TUI réutilisable sur tout [`Backend`] Ratatui et flux [`Stream`].
///
/// # Sûreté à l'annulation
/// Ne conserve aucun verrou synchrone à travers `.await` et termine dès la fermeture du flux
/// d'événements terminal ou lorsque `state.should_quit` devient vrai.
///
/// # Errors
/// Propage toute erreur émise par [`ratatui::Terminal::draw`].
pub async fn run_tui_loop<B, S>(
    terminal: &mut ratatui::Terminal<B>,
    state: &mut TuiState,
    mut event_stream: S,
    cmd_tx: Option<&mpsc::Sender<BackendCommand>>,
    mut upd_rx: Option<mpsc::Receiver<BackendUpdate>>,
) -> Result<(), B::Error>
where
    B: Backend,
    S: Stream<Item = std::io::Result<Event>> + Unpin,
{
    loop {
        terminal.draw(|frame| draw(frame, state))?;
        if state.should_quit {
            break;
        }

        let mut pinned_stream = Pin::new(&mut event_stream);
        tokio::select! {
            maybe_event = poll_fn(|cx| pinned_stream.as_mut().poll_next(cx)) => {
                match maybe_event {
                    Some(Ok(ev)) => handle_terminal_event(state, ev, cmd_tx),
                    Some(Err(_)) | None => break,
                }
            }
            upd = recv_update(&mut upd_rx) => {
                apply_backend_update_with_transport(state, upd, cmd_tx);
            }
        }
    }
    Ok(())
}

/// Lance la TUI interactive plein écran avec garde RAII terminal, lecteur d'événements unique et
/// worker asynchrone `unleash-client`.
///
/// # Sûreté à l'annulation
/// À la sortie normale, erreur ou panique, `TerminalGuard` restaure le mode terminal avant retour.
///
/// # Errors
/// Retourne [`TerminalLifecycleError::NotATty`] hors terminal interactif, ou [`TerminalLifecycleError::Io`].
pub async fn run_tui(
    client_config: Option<ClientConfig>,
    capabilities: TerminalCapabilities,
) -> Result<(), TerminalLifecycleError> {
    let mut guard = TerminalGuard::enter(&capabilities)?;
    let mut state = TuiState::new(capabilities);

    let (cmd_tx, cmd_rx) = mpsc::channel::<BackendCommand>(64);
    let (upd_tx, upd_rx) = mpsc::channel::<BackendUpdate>(MAX_NOTIFICATION_QUEUE);

    let io_task = tokio::spawn(run_backend_io_worker(client_config, cmd_rx, upd_tx));
    let event_stream = EventStream::new();

    let loop_res = run_tui_loop(
        guard.terminal_mut(),
        &mut state,
        event_stream,
        Some(&cmd_tx),
        Some(upd_rx),
    )
    .await;

    drop(cmd_tx);
    let _ = io_task.await;
    guard.restore()?;
    loop_res.map_err(TerminalLifecycleError::Io)
}

/// Effectue un rendu unique déterministe sur n'importe quel backend Ratatui (notamment `TestBackend`).
///
/// # Errors
/// Propage toute erreur du backend de rendu.
pub fn render_once<B: Backend>(
    terminal: &mut ratatui::Terminal<B>,
    state: &mut TuiState,
) -> Result<(), B::Error> {
    terminal.draw(|frame| draw(frame, state))?;
    Ok(())
}

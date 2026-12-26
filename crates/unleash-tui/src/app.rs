// SPDX-License-Identifier: Apache-2.0
//! Boucle événementielle unique (`crossterm::event::EventStream` sous Tokio) et pont I/O
//! asynchrone vers `unleash_client::UnleashClient` (`ADR-15` règle 4).

use std::future::poll_fn;
use std::pin::Pin;

use crossterm::event::{Event, EventStream, KeyCode, KeyEvent, KeyModifiers};
use futures_core::Stream;
use ratatui::backend::Backend;
use serde_json::{Map, Value};
use tokio::sync::mpsc;
use unicode_segmentation::UnicodeSegmentation;
use unleash_client::ClientConfig;
use unleash_domain::AgentId;
use unleash_protocol::{OperationKind, OperationName};

pub use crate::backend::{
    BackendCommand, BackendUpdate, run_backend_io_worker, run_live_backend_io_worker,
};
use crate::secret_vault::OsSecretVault;
use crate::spaces::csv_repair::{CsvModalAction, CsvRepairModalState};
use crate::spaces::overview_panel::OverviewSubView;
use crate::spaces::theme::ascii_fold_opt;
use crate::spaces::{self, KeyFlow, WorkflowsSubView};
use crate::state::{
    ConnectionBanner, EVENT_PAGE_LIMIT, FocusPane, InputMode, MAX_NOTIFICATION_QUEUE, Space,
    TuiState,
};
use crate::terminal::{TerminalCapabilities, TerminalGuard, TerminalLifecycleError};
use crate::ui::draw;

fn pop_last_grapheme(text: &mut String) {
    if let Some((idx, _)) = text.grapheme_indices(true).next_back() {
        text.truncate(idx);
    }
}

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
                state.spaces.settings.push_secret_pasted(&pasted);
            } else if state.mode == InputMode::CsvRepair
                && let Some(modal) = state.csv_repair_modal.as_mut()
            {
                modal.handle_paste(&pasted);
            }
        }
        Event::Resize(cols, rows) => {
            state.pty.resize(rows / 3, cols / 2);
            state.status_line = ascii_fold_opt(
                state.capabilities.ascii_only,
                &format!("Redimensionné {cols}x{rows} (sélection et brouillon conservés)"),
            );
        }
        Event::FocusGained | Event::FocusLost | Event::Mouse(_) => {}
    }
    if previous_space == Space::Agents
        && state.active_space != Space::Agents
        && state
            .query_inspector
            .as_ref()
            .is_some_and(|(op, _)| *op == OperationName::DiscoverTerminals)
    {
        state.query_inspector = None;
    }
    if previous_space != Space::Workflows
        && state.active_space == Space::Workflows
        && state.spaces.workflows_view == WorkflowsSubView::Runs
        && !state.fixture
    {
        state.workflows.enter(backend_tx);
    }
    if !state.fixture && state.live_auto_fetch && state.active_space != previous_space {
        prefetch_active_space(state, backend_tx);
    }
}

fn prefetch_active_space(state: &mut TuiState, backend_tx: Option<&mpsc::Sender<BackendCommand>>) {
    let Some(tx) = backend_tx else {
        return;
    };
    if !matches!(state.connection, ConnectionBanner::Connected { .. }) {
        return;
    }
    let project_id = state.spaces.overview.selected_project;
    let send_q =
        |op: OperationName, pid: Option<unleash_domain::ProjectId>, payload: Map<String, Value>| {
            let _ = tx.try_send(BackendCommand::Query {
                operation: op,
                project_id: pid,
                payload,
            });
        };
    match state.active_space {
        Space::Overview => {
            send_q(OperationName::GetOverview, project_id, Map::new());
            send_q(OperationName::ListGuidedTemplates, None, Map::new());
            send_q(OperationName::ListGoals, project_id, Map::new());
            send_q(OperationName::ListAlerts, project_id, Map::new());
        }
        Space::Workspaces => {
            send_q(OperationName::ListWorkspaces, project_id, Map::new());
            send_q(OperationName::ListDependencies, project_id, Map::new());
            if let Some(repo_id) = &state.spaces.workspaces.repo_id {
                let mut payload = Map::new();
                payload.insert(String::from("repo_id"), Value::String(repo_id.clone()));
                send_q(OperationName::ListWorktrees, project_id, payload);
            }
        }
        Space::Agents => {
            send_q(OperationName::ListAgents, project_id, Map::new());
            send_q(OperationName::ListInvocations, project_id, Map::new());
        }
        Space::Conversations => {
            state
                .spaces
                .settings
                .request_chat_preferences(backend_tx, project_id);
            spaces::conversations::refresh_open_conversation(state, backend_tx);
            send_q(OperationName::ListConversations, project_id, Map::new());
            send_q(OperationName::ListDecisions, project_id, Map::new());
            send_q(OperationName::ListAlerts, project_id, Map::new());
        }
        Space::Workflows => {
            send_q(OperationName::SearchAutomations, project_id, Map::new());
            send_q(OperationName::ListGuidedTemplates, None, Map::new());
        }
        Space::Skills => {
            send_q(OperationName::SearchSkills, project_id, Map::new());
            send_q(OperationName::SearchRoles, project_id, Map::new());
        }
        Space::Knowledge => {
            if let Some(project_id) = spaces::knowledge::selected_project_for_search(state) {
                send_q(OperationName::SearchKnowledge, Some(project_id), Map::new());
            }
            send_q(OperationName::ListAssignments, project_id, Map::new());
        }
        Space::Activity => {
            send_q(OperationName::ListProcesses, project_id, Map::new());
            send_q(OperationName::InspectRecovery, None, Map::new());
            let mut ev_payload = Map::new();
            ev_payload.insert(String::from("page_size"), Value::from(20u64));
            send_q(OperationName::SearchEvents, project_id, ev_payload);
        }
        Space::Reports => {
            state
                .spaces
                .reports
                .note_fresh_list_requested(project_id, &state.filter_query);
            send_q(OperationName::ListReports, project_id, Map::new());
        }
        Space::Settings => {
            let scope = state.spaces.settings.provider_scope;
            let _ = state.spaces.settings.request_profiles(Some(tx), scope);
            send_q(OperationName::ListConnectorAccounts, None, Map::new());
            send_q(OperationName::ReadGuardHealth, None, Map::new());
            let _ = state
                .spaces
                .settings
                .request_policy_summary(Some(tx), project_id);
            let _ = state.spaces.settings.request_settings(Some(tx), project_id);
        }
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
    if !matches!(
        state.mode,
        InputMode::Editing | InputMode::PtyAttached | InputMode::SecretEntry | InputMode::CsvRepair
    ) && key.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(key.code, KeyCode::Char('z' | 'Z'))
    {
        state.suspend_requested = true;
        return;
    }

    match state.mode {
        InputMode::PtyAttached => {
            // TUI-006 : Ctrl+] / Ctrl+5 / \x1d détachent la session PTY sans jamais fuiter d'octets.
            let is_detach = (key.modifiers.contains(KeyModifiers::CONTROL)
                && matches!(key.code, KeyCode::Char(']' | '5')))
                || key.code == KeyCode::Char('\x1d');
            if is_detach {
                state.pty.detach();
                state.mode = InputMode::Navigation;
                state.status_line = ascii_fold_opt(
                    state.capabilities.ascii_only,
                    "PTY détaché (processus backend toujours actif)",
                );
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
                pop_last_grapheme(&mut state.filter_query);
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
        InputMode::CsvRepair => handle_csv_repair_key(state, key, backend_tx),
        InputMode::Palette => handle_palette_key(state, key, backend_tx),
        InputMode::Help => {
            if matches!(key.code, KeyCode::Esc | KeyCode::Char('?' | 'q')) {
                state.mode = InputMode::Navigation;
            }
        }
        InputMode::Navigation => handle_navigation_key(state, key, backend_tx),
    }
}

fn handle_csv_repair_key(
    state: &mut TuiState,
    key: KeyEvent,
    backend_tx: Option<&mpsc::Sender<BackendCommand>>,
) {
    let ascii = state.capabilities.ascii_only;
    let action = state
        .csv_repair_modal
        .as_mut()
        .map_or(CsvModalAction::Stay(None), |modal| modal.handle_key(key));
    match action {
        CsvModalAction::Stay(Some(msg)) => {
            state.status_line = ascii_fold_opt(ascii, &msg);
        }
        CsvModalAction::Stay(None) => {}
        CsvModalAction::Close(msg) => {
            state.csv_repair_modal = None;
            state.mode = InputMode::Navigation;
            state.status_line = ascii_fold_opt(ascii, &msg);
        }
        CsvModalAction::SubmitUpload {
            mut envelope,
            payload_bytes,
            sha256_hex,
            correction_provenance_ref,
        } => {
            if !matches!(state.connection, ConnectionBanner::Connected { .. }) {
                state.status_line = ascii_fold_opt(
                    ascii,
                    "Hors connexion : import CSV bloqué (modifications conservées dans la modale)",
                );
                return;
            }
            let Some(gen_val) = state.authority_generation else {
                state.status_line = ascii_fold_opt(
                    ascii,
                    "Lignée d'autorité Hello absente : import CSV bloqué (modifications conservées)",
                );
                return;
            };
            envelope.authority_generation = gen_val;
            if let Some(tx) = backend_tx {
                let target_label = state
                    .csv_repair_modal
                    .as_ref()
                    .map_or_else(|| String::from("csv"), |m| m.source_label.clone());
                let cmd_res = tx.try_send(BackendCommand::UploadAndSendCommand {
                    envelope: (*envelope).clone(),
                    payload_bytes,
                });
                if cmd_res.is_ok() {
                    let prefix: String = sha256_hex.chars().take(12).collect();
                    let tracked = crate::spaces::theme::TrackedMutation {
                        operation: String::from("ImportAutomationData"),
                        target_label,
                        envelope: *envelope,
                        outcome: crate::spaces::overview::CommandOutcome::AwaitingReceipt,
                    };
                    state.spaces.automations.tracked_command = Some(tracked);
                    state.csv_repair_modal = None;
                    state.mode = InputMode::Navigation;
                    state.status_line = ascii_fold_opt(
                        ascii,
                        &format!(
                            "[ATTENTE] CSV validé envoyé ({prefix} · {correction_provenance_ref})"
                        ),
                    );
                } else {
                    state.status_line =
                        ascii_fold_opt(ascii, "File I/O saturée : réessayez l'import CSV");
                }
            } else {
                state.status_line =
                    ascii_fold_opt(ascii, "Transport indisponible : import CSV non émis");
            }
        }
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
            state.status_line =
                ascii_fold_opt(state.capabilities.ascii_only, "Import secret masqué annulé");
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
        KeyCode::Backspace if !has_mod => state.spaces.settings.pop_secret_char(),
        KeyCode::Char(c) if !has_mod => state.spaces.settings.push_secret_char(c),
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
            state.status_line = ascii_fold_opt(
                state.capabilities.ascii_only,
                "Retour en navigation (brouillon conservé)",
            );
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
            pop_last_grapheme(&mut state.palette_query);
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
        KeyCode::Enter => handle_palette_enter(state, backend_tx),
        KeyCode::Char(c) => {
            state.palette_query.push(c);
            state.palette_selected = 0;
        }
        _ => {}
    }
}

fn handle_palette_enter(state: &mut TuiState, backend_tx: Option<&mpsc::Sender<BackendCommand>>) {
    let chosen = state
        .filtered_palette_commands()
        .get(state.palette_selected)
        .map(|c| (c.space, c.operation, c.label, c.par_group, c.csv_repair));
    let Some((space, op, label, par_group, csv_repair)) = chosen else {
        return;
    };
    if state.active_space != Space::Agents || op != OperationName::DiscoverTerminals {
        state.active_space = space;
    }
    state.mode = InputMode::Navigation;
    if csv_repair {
        state.command_drawer = None;
        state.csv_repair_modal = Some(CsvRepairModalState::open_path_prompt(
            state.spaces.overview.selected_project,
            "",
            state.spaces.automations.csv_revision_id.clone(),
        ));
        state.mode = InputMode::CsvRepair;
        state.status_line = ascii_fold_opt(
            state.capabilities.ascii_only,
            "Réparation CSV locale (saisir le chemin du fichier CSV puis Entrée, sans LLM)",
        );
        return;
    }
    if par_group.is_some_and(|g| g.starts_with("PAR-AUTOMATION-")) {
        state.spaces.workflows_view = WorkflowsSubView::Automations;
    } else if space == Space::Workflows {
        state.spaces.workflows_view = WorkflowsSubView::Runs;
    }
    if par_group == Some("PAR-ONBOARDING-01") {
        state.spaces.overview_meta.sub_view = OverviewSubView::DashboardAndOnboarding;
    }
    if op == OperationName::BeginSecretImport {
        let (ns, purpose, kind, t_kind, t_id) = state.spaces.settings.current_secret_target();
        state
            .spaces
            .settings
            .open_secret_import_full(ns, purpose, kind, t_kind, &t_id);
        state.command_drawer = None;
        state.inspector_open = true;
        state.mode = InputMode::SecretEntry;
        state.status_line = ascii_fold_opt(
            state.capabilities.ascii_only,
            &format!(
                "Import secret masqué ({ns}/{t_id} — Tab: cible · Entrée: BeginSecretImport · Esc: annuler)"
            ),
        );
        return;
    }
    if op == OperationName::SubscribeEvents {
        state.command_drawer = None;
        let command = BackendCommand::SubscribeEvents {
            project_id: state.spaces.overview.selected_project,
            aggregate_id: None,
        };
        state.status_line = if spaces::emit(backend_tx, command) == spaces::Emission::Sent {
            String::from("Abonnement flux SubscribeEvents actif")
        } else {
            String::from("Transport indisponible : SubscribeEvents non émis")
        };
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
                payload: Map::new(),
            });
        }
        if let Some(drawer) = spaces::command_form::CommandFormState::open_operation(state, op) {
            state.status_line = ascii_fold_opt(
                state.capabilities.ascii_only,
                &format!(
                    "Formulaire {} — Tab: champ · Entrée: éditer · Ctrl+S: soumettre · Esc: fermer",
                    op.as_str()
                ),
            );
            state.command_drawer = Some(drawer);
        }
        return;
    }
    state.command_drawer = None;
    state.status_line = ascii_fold_opt(
        state.capabilities.ascii_only,
        &format!("Palette : {label} ({})", op.as_str()),
    );
    if let Some(tx) = backend_tx
        && op.kind() == OperationKind::Query
        && (space != Space::Workflows || op != OperationName::ListProjects)
    {
        dispatch_palette_query(state, op, tx);
    }
}

fn emit_palette_query(
    state: &mut TuiState,
    op: OperationName,
    project_id: Option<unleash_domain::ProjectId>,
    payload: Map<String, Value>,
    tx: &mpsc::Sender<BackendCommand>,
) -> bool {
    if tx
        .try_send(BackendCommand::Query {
            operation: op,
            project_id,
            payload,
        })
        .is_ok()
    {
        state.last_palette_query = Some(op);
        return true;
    }
    false
}

fn dispatch_palette_query(
    state: &mut TuiState,
    op: OperationName,
    tx: &mpsc::Sender<BackendCommand>,
) {
    let selected_project = state.spaces.overview.selected_project;
    match op {
        OperationName::GetOverview => {
            if tx
                .try_send(BackendCommand::ExecuteQuery { operation: op })
                .is_ok()
            {
                state.last_palette_query = Some(op);
            }
        }
        OperationName::GetDaemonStatus
        | OperationName::GetHealth
        | OperationName::ReadGuardHealth
        | OperationName::InspectRecovery
        | OperationName::ListConnectorAccounts
        | OperationName::ListProjects
        | OperationName::ListGuidedTemplates
        | OperationName::GetClientCapabilities
        | OperationName::GetStateSnapshot => {
            emit_palette_query(state, op, None, Map::new(), tx);
        }
        OperationName::ListProviderProfiles => {
            let mut payload = Map::new();
            payload.insert(String::from("limit"), Value::from(50u64));
            emit_palette_query(state, op, None, payload, tx);
        }
        OperationName::ReadSettings => {
            let (project_id, payload) = spaces::settings::settings_query_target(selected_project);
            if emit_palette_query(state, op, project_id, payload, tx) {
                state.spaces.settings.note_read_settings_requested(
                    spaces::settings::SettingsScopeExpectation::SelectedProject(selected_project),
                );
            }
        }
        OperationName::ReadPolicySummary => {
            if emit_palette_query(state, op, selected_project, Map::new(), tx) {
                state.spaces.settings.note_policy_summary_requested(
                    spaces::settings::SettingsScopeExpectation::SelectedProject(selected_project),
                );
            }
        }
        OperationName::SearchKnowledge => {
            if let Some(project_id) = spaces::knowledge::selected_project_for_search(state) {
                emit_palette_query(state, op, Some(project_id), Map::new(), tx);
            }
        }
        OperationName::DiscoverTerminals if state.active_space == Space::Agents => {
            dispatch_agent_terminal_discovery(state, tx);
        }
        OperationName::ListReports => {
            state
                .spaces
                .reports
                .note_fresh_list_requested(selected_project, &state.filter_query);
            emit_palette_query(state, op, selected_project, Map::new(), tx);
        }
        OperationName::ListAgents
        | OperationName::ListInvocations
        | OperationName::ListConversations
        | OperationName::ListDecisions
        | OperationName::ListAlerts
        | OperationName::ListDependencies
        | OperationName::ListGoals
        | OperationName::ListMissions
        | OperationName::ListWorkflows
        | OperationName::ListWorkspaces
        | OperationName::SearchAutomations
        | OperationName::SearchSkills
        | OperationName::SearchRoles
        | OperationName::ListAssignments
        | OperationName::ListProcesses
        | OperationName::DiscoverTerminals
        | OperationName::GetActivitySnapshot
        | OperationName::GetSecretReferenceStatus
        | OperationName::GetIntegration => {
            emit_palette_query(state, op, selected_project, Map::new(), tx);
        }
        OperationName::SearchConversations | OperationName::SearchResources => {
            let mut payload = Map::new();
            let q = state.filter_query.trim();
            if !q.is_empty() {
                payload.insert(String::from("query"), Value::String(q.to_owned()));
            }
            payload.insert(String::from("page_size"), Value::from(20u64));
            emit_palette_query(state, op, selected_project, payload, tx);
        }
        OperationName::SearchEvents | OperationName::BrowseResources => {
            let mut payload = Map::new();
            payload.insert(String::from("page_size"), Value::from(20u64));
            emit_palette_query(state, op, selected_project, payload, tx);
        }
        _ => dispatch_palette_target_query(state, op, selected_project, tx),
    }
}

fn selected_terminal_agent(state: &TuiState) -> Option<AgentId> {
    state
        .spaces
        .agents
        .selected_visible_agent(&state.filter_query)?
        .agent_id
        .parse()
        .ok()
}

fn dispatch_agent_terminal_discovery(state: &mut TuiState, tx: &mpsc::Sender<BackendCommand>) {
    state.last_palette_query = None;
    state.query_inspector = None;
    let Some(agent_id) = selected_terminal_agent(state) else {
        state.status_line = String::from("Sélectionnez un agent visible pour lire ses terminaux");
        return;
    };
    if matches!(state.connection, ConnectionBanner::Disconnected { .. }) {
        state.status_line =
            String::from("Connexion au daemon indisponible pour lire les terminaux");
        return;
    }
    let payload = Map::from_iter([
        ("agent_id".into(), Value::String(agent_id.to_string())),
        ("page_size".into(), Value::from(50)),
    ]);
    if !emit_palette_query(
        state,
        OperationName::DiscoverTerminals,
        state.spaces.overview.selected_project,
        payload,
        tx,
    ) {
        state.status_line = String::from("La lecture des terminaux n’a pas pu être envoyée");
    }
}

fn dispatch_palette_target_query(
    state: &mut TuiState,
    op: OperationName,
    selected_project: Option<unleash_domain::ProjectId>,
    tx: &mpsc::Sender<BackendCommand>,
) {
    match op {
        OperationName::ListWorktrees => {
            if let Some(repo_id) = state.spaces.workspaces.repo_id.clone() {
                let mut payload = Map::new();
                payload.insert(String::from("repo_id"), Value::String(repo_id));
                emit_palette_query(state, op, selected_project, payload, tx);
            } else {
                state.status_line = String::from(
                    "Palette : ListWorktrees requiert repo_id (lancer GetProject / sélectionner projet)",
                );
            }
        }
        OperationName::GetProject | OperationName::ListRuns => {
            if selected_project.is_some() {
                emit_palette_query(state, op, selected_project, Map::new(), tx);
            } else {
                state.status_line =
                    format!("Palette : {} requiert un projet sélectionné", op.as_str());
            }
        }
        OperationName::GetWorkspaceDiff => {
            let mut payload = Map::new();
            if let Some(repo_id) = state.spaces.workspaces.repo_id.clone() {
                payload.insert(String::from("repo_id"), Value::String(repo_id));
            }
            if let Some(wt) = state
                .spaces
                .workspaces
                .worktrees
                .get(state.spaces.workspaces.selected_worktree)
            {
                payload.insert(
                    String::from("worktree_id"),
                    Value::String(wt.worktree_id.clone()),
                );
            }
            emit_palette_query(state, op, selected_project, payload, tx);
        }
        OperationName::GetSetupPreview | OperationName::GetGuidedSetupValidation => {
            let mut payload = Map::new();
            if let Some(draft_id) = state
                .spaces
                .overview_meta
                .guided_draft
                .as_ref()
                .and_then(|d| d.draft_id)
            {
                payload.insert(
                    String::from("draft_id"),
                    Value::String(draft_id.to_string()),
                );
            }
            emit_palette_query(state, op, selected_project, payload, tx);
        }
        OperationName::GetAutomationDataRevision => {
            let reference = if state.filter_query.trim().is_empty() {
                state.spaces.automations.csv_revision_id.clone()
            } else {
                Some(state.filter_query.trim().to_owned())
            };
            if let Some(reference) = reference.filter(|value| !value.is_empty()) {
                clear_csv_inspector(state);
                if state.spaces.automations.request_data_revision(
                    Some(tx),
                    selected_project,
                    reference,
                ) {
                    state.last_palette_query = Some(op);
                }
            } else {
                state.status_line = String::from(
                    "Révision CSV requise : saisir son ID dans le filtre / puis relancer GetAutomationDataRevision",
                );
            }
        }
        OperationName::GetAutomationEvaluation => {
            let mut payload = Map::new();
            if let Some(draft_id) = state.spaces.automations.workflow_draft.draft_id.clone() {
                payload.insert(String::from("draft_id"), Value::String(draft_id));
            }
            emit_palette_query(state, op, selected_project, payload, tx);
        }
        _ => dispatch_palette_entity_query(state, op, selected_project, tx),
    }
}

fn dispatch_palette_entity_query(
    state: &mut TuiState,
    op: OperationName,
    selected_project: Option<unleash_domain::ProjectId>,
    tx: &mpsc::Sender<BackendCommand>,
) {
    match op {
        OperationName::GetGoal => dispatch_palette_goal_query(state, selected_project, tx),
        OperationName::GetMission => dispatch_palette_mission_query(state, selected_project, tx),
        OperationName::GetAgent
        | OperationName::GetInvocation
        | OperationName::GetInvocationManifest
        | OperationName::GetContextManifest => {
            dispatch_palette_agent_query(state, op, selected_project, tx);
        }
        OperationName::GetConversation | OperationName::GetMessage | OperationName::GetDecision => {
            dispatch_palette_conv_query(state, op, selected_project, tx);
        }
        OperationName::ReadTerminalLog | OperationName::GetProcess => {
            dispatch_palette_terminal_query(state, op, selected_project, tx);
        }
        _ => dispatch_palette_secondary_query(state, op, selected_project, tx),
    }
}

fn dispatch_palette_goal_query(
    state: &mut TuiState,
    selected_project: Option<unleash_domain::ProjectId>,
    tx: &mpsc::Sender<BackendCommand>,
) {
    if let Some(goal) = state
        .spaces
        .overview_meta
        .goals
        .get(state.spaces.overview_meta.selected_goal)
        .or_else(|| state.spaces.overview_meta.goals.first())
    {
        let mut payload = Map::new();
        payload.insert(String::from("goal_id"), Value::String(goal.goal_id.clone()));
        emit_palette_query(state, OperationName::GetGoal, selected_project, payload, tx);
    } else {
        state.status_line = String::from("Palette : sélectionner ou charger un Goal (ListGoals)");
    }
}

fn dispatch_palette_mission_query(
    state: &mut TuiState,
    selected_project: Option<unleash_domain::ProjectId>,
    tx: &mpsc::Sender<BackendCommand>,
) {
    if let Some(mid) = state
        .spaces
        .overview
        .selected_mission
        .or_else(|| state.spaces.overview.missions.first().map(|m| m.mission_id))
    {
        let mut payload = Map::new();
        payload.insert(String::from("mission_id"), Value::String(mid.to_string()));
        emit_palette_query(
            state,
            OperationName::GetMission,
            selected_project,
            payload,
            tx,
        );
    } else {
        state.status_line = String::from("Palette : sélectionner une mission avant GetMission");
    }
}

fn dispatch_palette_agent_query(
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
                let mut payload = Map::new();
                payload.insert(String::from("agent_id"), Value::String(ag.agent_id.clone()));
                emit_palette_query(state, op, selected_project, payload, tx);
            } else {
                state.status_line = String::from("Palette : sélectionner un agent avant GetAgent");
            }
        }
        OperationName::GetInvocation | OperationName::GetInvocationManifest => {
            if let Some(inv) = state
                .spaces
                .agents
                .invocations
                .get(state.spaces.agents.selected_invocation)
            {
                let mut payload = Map::new();
                payload.insert(
                    String::from("invocation_id"),
                    Value::String(inv.invocation_id.clone()),
                );
                if op == OperationName::GetInvocation {
                    payload.insert(String::from("after_attempt_ordinal"), Value::from(0u64));
                    payload.insert(String::from("limit"), Value::from(20u64));
                }
                emit_palette_query(state, op, selected_project, payload, tx);
            } else {
                state.status_line = format!(
                    "Palette : sélectionner une invocation avant {}",
                    op.as_str()
                );
            }
        }
        _ => {
            let mut payload = Map::new();
            if let Some(inv) = state
                .spaces
                .agents
                .invocations
                .get(state.spaces.agents.selected_invocation)
            {
                payload.insert(
                    String::from("invocation_id"),
                    Value::String(inv.invocation_id.clone()),
                );
            } else if let Some(sid) = state
                .spaces
                .agents
                .entries
                .get(state.spaces.agents.selected_agent)
                .and_then(|a| a.session_id.as_ref())
            {
                payload.insert(String::from("session_id"), Value::String(sid.clone()));
            }
            if payload.is_empty() {
                state.status_line = String::from(
                    "Palette : sélectionner un agent/invocation avant GetContextManifest",
                );
            } else {
                emit_palette_query(state, op, selected_project, payload, tx);
            }
        }
    }
}

fn dispatch_palette_conv_query(
    state: &mut TuiState,
    op: OperationName,
    selected_project: Option<unleash_domain::ProjectId>,
    tx: &mpsc::Sender<BackendCommand>,
) {
    match op {
        OperationName::GetConversation => {
            if let Some(th) = state
                .spaces
                .conversations
                .threads
                .get(state.spaces.conversations.selected_thread)
            {
                let mut payload = Map::new();
                payload.insert(
                    String::from("conversation_id"),
                    Value::String(th.thread_id.clone()),
                );
                emit_palette_query(state, op, selected_project, payload, tx);
            } else {
                state.status_line =
                    String::from("Palette : sélectionner un fil avant GetConversation");
            }
        }
        OperationName::GetMessage => {
            if let Some(msg) = state.spaces.conversations.messages.first() {
                let mut payload = Map::new();
                payload.insert(
                    String::from("message_id"),
                    Value::String(msg.message_id.clone()),
                );
                if let Some(th) = state
                    .spaces
                    .conversations
                    .threads
                    .get(state.spaces.conversations.selected_thread)
                {
                    payload.insert(
                        String::from("conversation_id"),
                        Value::String(th.thread_id.clone()),
                    );
                }
                emit_palette_query(state, op, selected_project, payload, tx);
            } else {
                state.status_line = String::from("Palette : aucun message chargé pour GetMessage");
            }
        }
        _ => {
            if let Some(dec) = state
                .spaces
                .conversations
                .decisions
                .get(state.spaces.conversations.selected_decision)
            {
                let mut payload = Map::new();
                payload.insert(
                    String::from("decision_id"),
                    Value::String(dec.decision_id.clone()),
                );
                emit_palette_query(state, op, selected_project, payload, tx);
            } else {
                state.status_line =
                    String::from("Palette : sélectionner une décision avant GetDecision");
            }
        }
    }
}

fn dispatch_palette_terminal_query(
    state: &mut TuiState,
    op: OperationName,
    selected_project: Option<unleash_domain::ProjectId>,
    tx: &mpsc::Sender<BackendCommand>,
) {
    if let Some(proc_entry) = state
        .spaces
        .terminals
        .processes
        .get(state.spaces.terminals.selected_process)
    {
        let mut payload = Map::new();
        payload.insert(
            String::from("terminal_id"),
            Value::String(proc_entry.terminal_id.clone()),
        );
        if op == OperationName::ReadTerminalLog {
            payload.insert(
                String::from("after_offset"),
                Value::from(state.spaces.terminals.log_byte_offset),
            );
            payload.insert(String::from("max_bytes"), Value::from(65_536u64));
        }
        emit_palette_query(
            state,
            op,
            proc_entry.project_id.or(selected_project),
            payload,
            tx,
        );
    } else {
        state.status_line = format!("Palette : sélectionner un terminal avant {}", op.as_str());
    }
}

fn dispatch_palette_secondary_query(
    state: &mut TuiState,
    op: OperationName,
    selected_project: Option<unleash_domain::ProjectId>,
    tx: &mpsc::Sender<BackendCommand>,
) {
    match op {
        OperationName::GetWorktree
        | OperationName::GetWorkspace
        | OperationName::GetSnapshot
        | OperationName::GetBackupManifest => {
            dispatch_palette_workspace_backup_query(state, op, selected_project, tx);
        }
        OperationName::GetGuidedSetupDraft => {
            dispatch_palette_guided_draft_query(state, op, selected_project, tx);
        }
        OperationName::GetWorkflowDraft
        | OperationName::GetAutomationDraft
        | OperationName::GetWorkflowSimulation
        | OperationName::GetWorkflowValidation
        | OperationName::GetWorkflowVersion
        | OperationName::GetAutomationVersion
        | OperationName::GetRun
        | OperationName::GetBinding => {
            dispatch_palette_workflow_run_query(state, op, selected_project, tx);
        }
        _ => dispatch_palette_tertiary_query(state, op, selected_project, tx),
    }
}

fn dispatch_palette_workspace_backup_query(
    state: &mut TuiState,
    op: OperationName,
    selected_project: Option<unleash_domain::ProjectId>,
    tx: &mpsc::Sender<BackendCommand>,
) {
    match op {
        OperationName::GetWorktree | OperationName::GetWorkspace => {
            if let Some(wt) = state
                .spaces
                .workspaces
                .worktrees
                .get(state.spaces.workspaces.selected_worktree)
            {
                let mut payload = Map::new();
                let key = if op == OperationName::GetWorktree {
                    "worktree_id"
                } else {
                    "workspace_id"
                };
                payload.insert(String::from(key), Value::String(wt.worktree_id.clone()));
                if op == OperationName::GetWorktree
                    && let Some(repo_id) = state.spaces.workspaces.repo_id.clone()
                {
                    payload.insert(String::from("repo_id"), Value::String(repo_id));
                }
                emit_palette_query(state, op, selected_project, payload, tx);
            } else {
                state.status_line =
                    format!("Palette : sélectionner un worktree avant {}", op.as_str());
            }
        }
        OperationName::GetSnapshot => {
            if let Some((_, hex)) = state
                .spaces
                .workspaces
                .worktrees
                .get(state.spaces.workspaces.selected_worktree)
                .and_then(|w| w.head_oid.as_ref())
            {
                let mut payload = Map::new();
                payload.insert(String::from("snapshot_id"), Value::String(hex.clone()));
                emit_palette_query(state, op, selected_project, payload, tx);
            } else {
                state.status_line =
                    String::from("Palette : aucun snapshot/head_oid sélectionné pour GetSnapshot");
            }
        }
        _ => {
            if let Some(b) = state.spaces.terminals.selected_backup_entry() {
                let mut payload = Map::new();
                payload.insert(
                    String::from("backup_id"),
                    Value::String(b.backup_id.clone()),
                );
                emit_palette_query(state, op, None, payload, tx);
            } else {
                state.status_line = String::from("Palette : aucune sauvegarde sélectionnée");
            }
        }
    }
}

fn dispatch_palette_guided_draft_query(
    state: &mut TuiState,
    op: OperationName,
    selected_project: Option<unleash_domain::ProjectId>,
    tx: &mpsc::Sender<BackendCommand>,
) {
    if let Some(did) = state
        .spaces
        .overview_meta
        .guided_draft
        .as_ref()
        .and_then(|d| d.draft_id)
        .or_else(|| {
            state
                .spaces
                .overview_meta
                .saved_drafts
                .get(state.spaces.overview_meta.selected_saved_draft)
                .map(|d| d.draft_id)
        })
    {
        let mut payload = Map::new();
        payload.insert(String::from("draft_id"), Value::String(did.to_string()));
        emit_palette_query(state, op, selected_project, payload, tx);
    } else {
        state.status_line =
            String::from("Palette : aucun brouillon Q-20 sélectionné pour GetGuidedSetupDraft");
    }
}

fn dispatch_palette_workflow_run_query(
    state: &mut TuiState,
    op: OperationName,
    selected_project: Option<unleash_domain::ProjectId>,
    tx: &mpsc::Sender<BackendCommand>,
) {
    match op {
        OperationName::GetWorkflowDraft
        | OperationName::GetAutomationDraft
        | OperationName::GetWorkflowSimulation => {
            if let Some(did) = state.spaces.automations.workflow_draft.draft_id.clone() {
                let mut payload = Map::new();
                payload.insert(String::from("draft_id"), Value::String(did));
                emit_palette_query(state, op, selected_project, payload, tx);
            } else {
                state.status_line = format!(
                    "Palette : aucun brouillon workflow actif pour {}",
                    op.as_str()
                );
            }
        }
        OperationName::GetWorkflowValidation => {
            if let Some(rid) = state
                .spaces
                .automations
                .workflow_draft
                .validation_report_id
                .clone()
            {
                let mut payload = Map::new();
                payload.insert(String::from("validation_report_id"), Value::String(rid));
                emit_palette_query(state, op, selected_project, payload, tx);
            } else {
                state.status_line = String::from(
                    "Palette : aucun rapport de validation disponible (ValidateWorkflowDraft d'abord)",
                );
            }
        }
        OperationName::GetWorkflowVersion => {
            let wf_id = state.spaces.automations.workflow_draft.workflow_id.clone();
            if wf_id.is_empty() {
                state.status_line =
                    String::from("Palette : aucun workflow_id connu pour GetWorkflowVersion");
            } else {
                let mut payload = Map::new();
                payload.insert(String::from("workflow_id"), Value::String(wf_id));
                emit_palette_query(state, op, selected_project, payload, tx);
            }
        }
        OperationName::GetAutomationVersion => {
            if let Some(id) = state.spaces.automations.published_automations.first() {
                let mut payload = Map::new();
                payload.insert(
                    String::from("automation_version_id"),
                    Value::String(id.clone()),
                );
                emit_palette_query(state, op, selected_project, payload, tx);
            } else {
                state.status_line =
                    String::from("Palette : aucune automatisation publiée sélectionnée");
            }
        }
        _ => {
            if let Some((pid, rid, _)) = state.workflows.selected_run() {
                let mut payload = Map::new();
                payload.insert(String::from("run_id"), Value::String(rid.to_string()));
                if op == OperationName::GetBinding {
                    payload.insert(
                        String::from("slot_id"),
                        Value::String(String::from("default")),
                    );
                }
                emit_palette_query(state, op, Some(pid), payload, tx);
            } else {
                state.status_line = format!("Palette : sélectionner un run avant {}", op.as_str());
            }
        }
    }
}

fn dispatch_palette_tertiary_query(
    state: &mut TuiState,
    op: OperationName,
    selected_project: Option<unleash_domain::ProjectId>,
    tx: &mpsc::Sender<BackendCommand>,
) {
    match op {
        OperationName::GetSkillDraft
        | OperationName::GetRoleDraft
        | OperationName::GetSkillVersion
        | OperationName::GetRoleVersion
        | OperationName::ListVersionUsages
        | OperationName::GetVersionDiff => {
            dispatch_palette_studio_query(state, op, selected_project, tx);
        }
        OperationName::GetResource
        | OperationName::PreviewResource
        | OperationName::GetReportSnapshot
        | OperationName::CompareReports
        | OperationName::ReadEvidence => {
            dispatch_palette_knowledge_report_query(state, op, selected_project, tx);
        }
        OperationName::GetConnectorAccount
        | OperationName::GetAccountConnection
        | OperationName::GetProviderProfile
        | OperationName::GetCommandReceipt => {
            dispatch_palette_settings_receipt_query(state, op, selected_project, tx);
        }
        _ => {
            state.status_line = format!(
                "Palette : sélectionner la ressource cible dans {} pour {}",
                state.active_space.label(),
                op.as_str()
            );
        }
    }
}

fn dispatch_palette_studio_query(
    state: &mut TuiState,
    op: OperationName,
    selected_project: Option<unleash_domain::ProjectId>,
    tx: &mpsc::Sender<BackendCommand>,
) {
    if op == OperationName::GetRoleVersion {
        spaces::studio::read_selected_role_version(state, Some(tx));
        return;
    }
    let Some(entry) = state
        .spaces
        .studio
        .entries
        .get(state.spaces.studio.selected)
    else {
        state.status_line = format!("Palette : sélectionner un skill/rôle avant {}", op.as_str());
        return;
    };
    let kind_str = if entry.kind == spaces::studio::ArtifactKind::Skill {
        "skill"
    } else {
        "role"
    };
    let mut payload = Map::new();
    match op {
        OperationName::GetSkillDraft | OperationName::GetRoleDraft => {
            payload.insert(String::from("draft_id"), Value::String(entry.id.clone()));
        }
        OperationName::GetSkillVersion => {
            payload.insert(String::from("skill_id"), Value::String(entry.id.clone()));
        }
        OperationName::ListVersionUsages => {
            payload.insert(String::from("kind"), Value::String(kind_str.to_owned()));
            payload.insert(
                String::from("version_id"),
                Value::String(format!("{}@{}", entry.id, entry.version)),
            );
        }
        OperationName::GetVersionDiff => {
            payload.insert(String::from("kind"), Value::String(kind_str.to_owned()));
            payload.insert(
                String::from("left_ref"),
                Value::String(format!("{}@1", entry.id)),
            );
            payload.insert(
                String::from("right_ref"),
                Value::String(format!("{}@{}", entry.id, entry.version)),
            );
        }
        _ => {}
    }
    emit_palette_query(state, op, selected_project, payload, tx);
}

fn dispatch_palette_knowledge_report_query(
    state: &mut TuiState,
    op: OperationName,
    selected_project: Option<unleash_domain::ProjectId>,
    tx: &mpsc::Sender<BackendCommand>,
) {
    match op {
        OperationName::GetResource | OperationName::PreviewResource => {
            if let Some(item) = state
                .spaces
                .knowledge
                .items
                .get(state.spaces.knowledge.selected)
            {
                let mut payload = Map::new();
                payload.insert(String::from("resource_id"), Value::String(item.id.clone()));
                emit_palette_query(state, op, selected_project, payload, tx);
            } else {
                state.status_line =
                    format!("Palette : sélectionner une ressource avant {}", op.as_str());
            }
        }
        OperationName::GetReportSnapshot | OperationName::CompareReports => {
            if let Some(rep) = state
                .spaces
                .reports
                .reports
                .get(state.spaces.reports.selected)
            {
                let mut payload = Map::new();
                if op == OperationName::GetReportSnapshot {
                    payload.insert(
                        String::from("report_id"),
                        Value::String(rep.report_id.clone()),
                    );
                } else {
                    let Some(peer) = state
                        .spaces
                        .reports
                        .reports
                        .iter()
                        .find(|other| other.report_id != rep.report_id)
                    else {
                        state.status_line = String::from(
                            "Deux rapports distincts sont nécessaires pour CompareReports",
                        );
                        return;
                    };
                    let right = peer.report_id.clone();
                    state.status_line = format!("CompareReports : {} <> {right}", rep.report_id);
                    payload.insert(
                        String::from("left_report_id"),
                        Value::String(rep.report_id.clone()),
                    );
                    payload.insert(String::from("right_report_id"), Value::String(right));
                }
                emit_palette_query(state, op, selected_project, payload, tx);
            } else {
                state.status_line =
                    format!("Palette : sélectionner un rapport avant {}", op.as_str());
            }
        }
        _ => {
            if let Some(ev) = state
                .spaces
                .reports
                .rows
                .first()
                .map(|r| r.evidence_ref.clone())
                .filter(|s| !s.is_empty() && s != "aucune")
            {
                let mut payload = Map::new();
                payload.insert(String::from("evidence_id"), Value::String(ev));
                emit_palette_query(state, op, selected_project, payload, tx);
            } else {
                state.status_line =
                    String::from("Palette : aucune preuve sélectionnée pour ReadEvidence");
            }
        }
    }
}

fn dispatch_palette_settings_receipt_query(
    state: &mut TuiState,
    op: OperationName,
    selected_project: Option<unleash_domain::ProjectId>,
    tx: &mpsc::Sender<BackendCommand>,
) {
    match op {
        OperationName::GetConnectorAccount | OperationName::GetAccountConnection => {
            if let Some(acc) = state
                .spaces
                .settings
                .connectors
                .get(state.spaces.settings.selected_connector)
            {
                let mut payload = Map::new();
                let key = if op == OperationName::GetConnectorAccount {
                    "connector_account_id"
                } else {
                    "connection_id"
                };
                payload.insert(String::from(key), Value::String(acc.account_id.clone()));
                emit_palette_query(state, op, None, payload, tx);
            } else {
                state.status_line =
                    format!("Palette : sélectionner un connecteur avant {}", op.as_str());
            }
        }
        OperationName::GetProviderProfile => {
            if let Some(prof) = state
                .spaces
                .settings
                .providers
                .get(state.spaces.settings.selected_provider)
            {
                let mut payload = Map::new();
                payload.insert(
                    String::from("profile_id"),
                    Value::String(prof.profile_id.clone()),
                );
                payload.insert(
                    String::from("profile_version"),
                    Value::from(prof.profile_version.max(1)),
                );
                emit_palette_query(state, op, None, payload, tx);
            } else {
                state.status_line = String::from(
                    "Palette : sélectionner un profil fournisseur avant GetProviderProfile",
                );
            }
        }
        _ => {
            if let Some(cid) = latest_tracked_command_id(state) {
                let mut payload = Map::new();
                payload.insert(String::from("command_id"), Value::String(cid.to_string()));
                emit_palette_query(state, op, selected_project, payload, tx);
            } else {
                state.status_line =
                    String::from("Palette : aucune commande suivie pour GetCommandReceipt");
            }
        }
    }
}

fn latest_tracked_command_id(state: &TuiState) -> Option<unleash_domain::CommandId> {
    if let Some(followed) = &state.spaces.overview.followed {
        return Some(followed.envelope.command_id);
    }
    let tracked_slots = [
        state.spaces.overview_meta.tracked_command.as_ref(),
        state.spaces.agents.tracked_command.as_ref(),
        state.spaces.conversations.tracked_command.as_ref(),
        state.spaces.automations.tracked_command.as_ref(),
        state.spaces.studio.tracked_command.as_ref(),
        state.spaces.workspaces.tracked_command.as_ref(),
        state.spaces.knowledge.tracked_command.as_ref(),
        state.spaces.terminals.tracked_command.as_ref(),
        state.spaces.reports.tracked_command.as_ref(),
        state.spaces.settings.tracked_command.as_ref(),
    ];
    tracked_slots
        .into_iter()
        .flatten()
        .next()
        .map(|t| t.envelope.command_id)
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
    if !state.fixture && state.query_inspector.is_some() && key.code == KeyCode::Esc {
        state.query_inspector = None;
        state.status_line = String::from("Inspecteur requête fermé");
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
        KeyCode::Char('e') => open_fixture_editor(state),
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
        KeyCode::Char(d @ '0'..='9') => select_space_by_digit(state, d),
        KeyCode::Down | KeyCode::Char('j') => move_selection_down(state),
        KeyCode::Up | KeyCode::Char('k') => move_selection_up(state),
        KeyCode::Home | KeyCode::End | KeyCode::PageUp | KeyCode::PageDown => {
            move_selection_page(state, key.code);
        }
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

fn open_fixture_editor(state: &mut TuiState) {
    if state.active_space == Space::Skills {
        let initial = state
            .spaces
            .studio
            .entries
            .get(state.spaces.studio.selected)
            .map_or(state.spaces.studio.scratch_draft.as_str(), |e| {
                e.draft_content.as_str()
            });
        let mut ed = crate::editor::TuiEditor::new(initial);
        ed.move_to_end();
        state.editor = ed;
    } else if state.active_space == Space::Conversations {
        let mut ed = crate::editor::TuiEditor::new(&state.spaces.conversations.draft_message);
        ed.move_to_end();
        state.editor = ed;
    }
    state.focus = FocusPane::Editor;
    state.mode = InputMode::Editing;
}

fn select_space_by_digit(state: &mut TuiState, d: char) {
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

fn move_selection_page(state: &mut TuiState, code: KeyCode) {
    match state.focus {
        FocusPane::AgentTree => {
            let _ = spaces::theme::step_list_navigation(
                &mut state.selected_agent_pos,
                state.visible_agent_indices.len(),
                code,
            );
        }
        FocusPane::Timeline => {
            let _ = spaces::theme::step_list_navigation(
                &mut state.selected_event_pos,
                state.event_page.len(),
                code,
            );
        }
        FocusPane::DiffViewer => {
            let next = match code {
                KeyCode::Home => 0,
                KeyCode::End => state.total_diff_lines.saturating_sub(1),
                KeyCode::PageUp => state.diff_scroll_line.saturating_sub(40),
                KeyCode::PageDown => {
                    (state.diff_scroll_line + 40).min(state.total_diff_lines.saturating_sub(1))
                }
                _ => state.diff_scroll_line,
            };
            state.load_diff_window(next, 40);
        }
        FocusPane::Editor | FocusPane::Pty => {}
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

fn report_comparison_lines(result: &Value) -> Vec<String> {
    use unleash_protocol::dto::CompareReportsResponse;
    let Ok(page) = serde_json::from_value::<CompareReportsResponse>(result.clone()) else {
        return vec![String::from("Comparaison de rapports illisible")];
    };
    let mut lines = vec![
        format!("Rapport ouvert : {}", page.left_report_id),
        format!("Second rapport : {}", page.right_report_id),
    ];
    if page.truncated || page.next_cursor.is_some() {
        lines.push(String::from("Comparaison partielle, suite disponible"));
    }
    if page.entries.is_empty() {
        lines.push(String::from("Aucune section sur cette page"));
    }
    for entry in page.entries {
        let status = entry.summary.strip_prefix(&entry.key);
        let label = match status {
            Some(" (modified)") => "modifiée",
            Some(" (added)") => "ajoutée",
            Some(" (removed)") => "retirée",
            Some(" (unchanged)") => "inchangée",
            Some(" (unavailable)") => "indisponible",
            _ => &entry.summary,
        };
        lines.push(format!("{} : {label}", entry.key));
    }
    if !page.missing_sections.is_empty() {
        lines.push(format!(
            "Sources indisponibles : {}",
            page.missing_sections.len()
        ));
        lines.extend(page.missing_sections.into_iter().take(3));
    }
    lines
}

fn format_query_inspector_lines(op: OperationName, result: &Value) -> Vec<String> {
    if op == OperationName::CompareReports {
        return report_comparison_lines(result);
    }
    if op == OperationName::GetAutomationDataRevision {
        let mut lines = vec![
            format!("Opération : {}", op.as_str()),
            format!(
                "Révision CSV : {}",
                result
                    .get("data_revision_id")
                    .and_then(Value::as_str)
                    .unwrap_or("non fournie")
            ),
        ];
        lines.extend(
            spaces::automations::csv_validation_report_lines(
                spaces::automations::csv_validation_report_for_revision(result),
                false,
            )
            .into_iter()
            .map(|line| line.to_string()),
        );
        return lines;
    }
    let mut lines = vec![format!("Opération : {}", op.as_str())];
    match result {
        Value::Object(map) => {
            for (k, v) in map.iter().take(14) {
                let preview = match v {
                    Value::Array(arr) => format!("[{} élément(s)]", arr.len()),
                    Value::Object(obj) => format!("{{{} clé(s)}}", obj.len()),
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                lines.push(format!("{k} : {preview}"));
            }
            if map.len() > 14 {
                lines.push(format!("... ({} champs supplémentaires)", map.len() - 14));
            }
        }
        Value::Array(arr) => {
            lines.push(format!("{} élément(s) reçus", arr.len()));
            for (idx, item) in arr.iter().take(10).enumerate() {
                lines.push(format!("  [{idx}] {item}"));
            }
        }
        other => lines.push(other.to_string()),
    }
    lines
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
            handle_connected_update(state, cursor, backend_tx);
            None
        }
        BackendUpdate::EventsBatch {
            count,
            event_types,
            cursor,
        } => {
            handle_events_batch_update(state, count, &event_types, cursor, backend_tx);
            Some(cursor)
        }
        BackendUpdate::WorkflowProjects { result } => state.workflows.projects_read(result),
        BackendUpdate::WorkflowPage { ticket, result } => state.workflows.page_read(ticket, result),
        BackendUpdate::WorkflowDetail { ticket, result } => state
            .workflows
            .detail_read_with_transport(ticket, result, backend_tx),
        BackendUpdate::Disconnected { reason } => {
            state.spaces.automations.clear_csv_observation();
            clear_csv_inspector(state);
            spaces::studio::clear_role_version_read(state);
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
            handle_other_backend_update(state, other, backend_tx);
            None
        }
    };
    if let Some(cursor) = watermark {
        state.connection = ConnectionBanner::Connected {
            cursor: Some(cursor),
        };
    }
}

fn handle_connected_update(
    state: &mut TuiState,
    cursor: Option<unleash_protocol::EventCursor>,
    backend_tx: Option<&mpsc::Sender<BackendCommand>>,
) {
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
    if !state.fixture && state.live_auto_fetch {
        prefetch_active_space(state, backend_tx);
    }
}

fn handle_events_batch_update(
    state: &mut TuiState,
    count: usize,
    event_types: &[String],
    cursor: unleash_protocol::EventCursor,
    backend_tx: Option<&mpsc::Sender<BackendCommand>>,
) {
    if state.fixture || !matches!(state.connection, ConnectionBanner::Connected { .. }) {
        return;
    }
    let summary = if event_types.is_empty() {
        format!(
            "Flux événements : +{count} (seq {})",
            cursor.sequence.as_u64()
        )
    } else {
        format!(
            "Flux événements : {} (seq {})",
            event_types.join(", "),
            cursor.sequence.as_u64()
        )
    };
    state.push_notification(&summary);
    if state.active_space == Space::Conversations
        && event_types.iter().any(|event| {
            matches!(
                event.as_str(),
                "HumanMessageSent" | "ConversationAssistantTurnChanged"
            )
        })
    {
        spaces::conversations::refresh_open_conversation(state, backend_tx);
    }
    let _ = spaces::emit(
        backend_tx,
        BackendCommand::Query {
            operation: OperationName::GetStateSnapshot,
            project_id: None,
            payload: Map::new(),
        },
    );
    let _ = spaces::emit(
        backend_tx,
        BackendCommand::Query {
            operation: OperationName::GetOverview,
            project_id: state.spaces.overview.selected_project,
            payload: Map::new(),
        },
    );
}

pub(crate) fn clear_csv_inspector(state: &mut TuiState) {
    if state
        .query_inspector
        .as_ref()
        .is_some_and(|(op, _)| *op == OperationName::GetAutomationDataRevision)
    {
        state.query_inspector = None;
    }
    if state.last_palette_query == Some(OperationName::GetAutomationDataRevision) {
        state.last_palette_query = None;
    }
}

fn correlate_csv_update(state: &mut TuiState, other: BackendUpdate) -> Option<BackendUpdate> {
    let correlated_csv = matches!(other, BackendUpdate::CsvRevisionRead { .. });
    let other = if let BackendUpdate::CsvRevisionRead {
        project_id,
        reference,
        ticket,
        result,
    } = other
    {
        if !state.spaces.automations.accepts_csv_read(
            project_id,
            ticket,
            &reference,
            state.spaces.overview.selected_project,
        ) {
            return None;
        }
        match result {
            Ok((result, watermark))
                if result.get("data_revision_id").and_then(Value::as_str)
                    == Some(reference.as_str()) =>
            {
                BackendUpdate::QueryAnswered {
                    operation: OperationName::GetAutomationDataRevision,
                    project_id,
                    result,
                    watermark,
                }
            }
            Ok(_) => {
                state.spaces.automations.clear_csv_observation();
                let message = "Révision CSV : identité de réponse absente ou divergente";
                state.spaces.automations.load_state =
                    spaces::theme::SpaceLoadState::Error(message.into());
                state.status_line = message.into();
                clear_csv_inspector(state);
                return None;
            }
            Err(error) => {
                clear_csv_inspector(state);
                BackendUpdate::QueryRefused {
                    operation: OperationName::GetAutomationDataRevision,
                    error,
                }
            }
        }
    } else {
        other
    };
    if !correlated_csv
        && matches!(
            other,
            BackendUpdate::QueryAnswered {
                operation: OperationName::GetAutomationDataRevision,
                ..
            } | BackendUpdate::QueryRefused {
                operation: OperationName::GetAutomationDataRevision,
                ..
            }
        )
    {
        return None;
    }
    Some(other)
}

fn handle_other_backend_update(
    state: &mut TuiState,
    other: BackendUpdate,
    backend_tx: Option<&mpsc::Sender<BackendCommand>>,
) {
    if spaces::studio::receive_role_version_read(state, &other) {
        return;
    }
    let Some(other) = correlate_csv_update(state, other) else {
        return;
    };
    if let BackendUpdate::QueryAnswered {
        operation,
        project_id: Some(resp_pid),
        ..
    } = &other
    {
        let selected = state.spaces.overview.selected_project;
        let log_for_selected_proc = *operation == OperationName::ReadTerminalLog
            && selected.is_none()
            && state
                .spaces
                .terminals
                .processes
                .get(state.spaces.terminals.selected_process)
                .is_some_and(|p| p.project_id == Some(*resp_pid));
        let receipt_lookup = *operation == OperationName::GetCommandReceipt;
        if !log_for_selected_proc && !receipt_lookup && Some(*resp_pid) != selected {
            state
                .spaces
                .settings
                .discard_stale_query_expectation(*operation, *resp_pid);
            return;
        }
    }
    if let BackendUpdate::AgentTerminals {
        agent_id,
        project_id,
        ref result,
    } = other
    {
        show_agent_terminals(state, agent_id, project_id, result);
        return;
    }
    if let BackendUpdate::Receipt { receipt } = &other
        && receipt.state == unleash_protocol::ReceiptState::Completed
        && state
            .spaces
            .automations
            .tracked_command
            .as_ref()
            .is_some_and(|tracked| {
                tracked.envelope.command_id == receipt.command_id
                    && tracked.envelope.project_id == state.spaces.overview.selected_project
                    && matches!(
                        tracked.envelope.command_type.as_str(),
                        "ImportAutomationData" | "ValidateAutomationData"
                    )
            })
    {
        clear_csv_inspector(state);
    }
    let mut skip_space_projection = false;
    if let BackendUpdate::QueryAnswered {
        operation,
        ref result,
        ..
    } = other
    {
        if matches!(
            operation,
            OperationName::GetRun | OperationName::SearchEvents
        ) {
            state.workflows.apply_query_answered(operation, result);
        }
        if state.last_palette_query == Some(operation)
            && !(operation == OperationName::DiscoverTerminals
                && state.active_space == Space::Agents)
        {
            state.last_palette_query = None;
            let lines = format_query_inspector_lines(operation, result);
            state.query_inspector = Some((operation, lines));
            state.status_line = ascii_fold_opt(
                state.capabilities.ascii_only,
                &format!("[OK] {} lu (Esc: fermer)", operation.as_str()),
            );
            if operation == OperationName::DiscoverTerminals {
                skip_space_projection = true;
                if let Some(tx) = backend_tx {
                    let _ = tx.try_send(BackendCommand::Query {
                        operation: OperationName::ListProcesses,
                        project_id: state.spaces.overview.selected_project,
                        payload: Map::new(),
                    });
                }
            }
        }
    }
    if !skip_space_projection {
        spaces::apply_update(state, other, backend_tx);
    }
}

fn show_agent_terminals(
    state: &mut TuiState,
    agent_id: AgentId,
    project_id: Option<unleash_domain::ProjectId>,
    result: &Result<Value, String>,
) {
    let operation = OperationName::DiscoverTerminals;
    if state.active_space != Space::Agents
        || state.last_palette_query != Some(operation)
        || selected_terminal_agent(state) != Some(agent_id)
        || state.spaces.overview.selected_project != project_id
    {
        return;
    }
    state.last_palette_query = None;
    let ascii = state.capabilities.ascii_only;
    let heading = ascii_fold_opt(ascii, "Terminaux de l’agent sélectionné");
    let id = agent_id.to_string();
    let mut lines = vec![heading.clone(), format!("Agent : {id}")];
    match result {
        Ok(projection) => append_discovered_terminals(&mut lines, projection, &id, ascii),
        Err(error) => lines.push(format!(
            "{} : {error}",
            ascii_fold_opt(ascii, "Lecture refusée")
        )),
    }
    state.query_inspector = Some((operation, lines));
    state.status_line = heading;
}

fn append_discovered_terminals(lines: &mut Vec<String>, projection: &Value, id: &str, ascii: bool) {
    let Some(items) = projection.get("items").and_then(Value::as_array) else {
        lines.push(ascii_fold_opt(ascii, "Réponse de découverte illisible"));
        return;
    };
    if items.is_empty() {
        lines.push(ascii_fold_opt(
            ascii,
            "Aucun terminal visible pour cet agent.",
        ));
    }
    for terminal in items {
        let label = if terminal.get("owner_agent_id").and_then(Value::as_str) == Some(id) {
            "Terminal de l’agent"
        } else {
            "Terminal de la mission"
        };
        let purpose = terminal
            .get("purpose_key")
            .and_then(Value::as_str)
            .unwrap_or("Terminal");
        let terminal_id = terminal
            .get("terminal_id")
            .and_then(Value::as_str)
            .unwrap_or("?");
        lines.push(format!("{} : {purpose}", ascii_fold_opt(ascii, label)));
        lines.push(format!("  {terminal_id}"));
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

#[cfg(unix)]
const fn sigtstp_raw() -> i32 {
    if cfg!(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    )) {
        18
    } else {
        20
    }
}

#[cfg(unix)]
const fn sigcont_raw() -> i32 {
    if cfg!(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    )) {
        19
    } else {
        18
    }
}

#[cfg(unix)]
async fn run_stop_signal_command(program: &str, args: &[&str]) -> bool {
    let program = program.to_owned();
    let owned_args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    tokio::task::spawn_blocking(move || {
        std::process::Command::new(&program)
            .args(&owned_args)
            .status()
            .is_ok_and(|status| status.success())
    })
    .await
    .is_ok_and(|succeeded| succeeded)
}

#[cfg(unix)]
async fn suspend_self_stop() -> bool {
    let pid = std::process::id().to_string();
    run_stop_signal_command("kill", &["-s", "STOP", &pid]).await
}

#[cfg(unix)]
async fn recv_unix_signal(sig: Option<&mut tokio::signal::unix::Signal>) {
    if let Some(signal) = sig {
        let _ = signal.recv().await;
    } else {
        std::future::pending::<()>().await;
    }
}

#[cfg(unix)]
async fn run_tui_live_loop<S>(
    guard: &mut TerminalGuard,
    state: &mut TuiState,
    mut event_stream: S,
    cmd_tx: &mpsc::Sender<BackendCommand>,
    mut upd_rx: Option<mpsc::Receiver<BackendUpdate>>,
) -> Result<(), std::io::Error>
where
    S: Stream<Item = std::io::Result<Event>> + Unpin,
{
    use tokio::signal::unix::{SignalKind, signal};

    let mut sig_term = signal(SignalKind::terminate()).ok();
    let mut sig_int = signal(SignalKind::interrupt()).ok();
    let mut sig_hup = signal(SignalKind::hangup()).ok();
    let mut sig_tstp = signal(SignalKind::from_raw(sigtstp_raw())).ok();
    let mut sig_cont = signal(SignalKind::from_raw(sigcont_raw())).ok();

    loop {
        guard.terminal_mut().draw(|frame| draw(frame, state))?;
        if state.should_quit {
            break;
        }
        if state.suspend_requested {
            state.suspend_requested = false;
            let _ = guard.restore();
            if suspend_self_stop().await
                && let Some(sc) = sig_cont.as_mut()
            {
                let _ = sc.recv().await;
            }
            let _ = guard.reenter_after_resume(&state.capabilities);
            continue;
        }

        let mut pinned_stream = Pin::new(&mut event_stream);
        tokio::select! {
            maybe_event = poll_fn(|cx| pinned_stream.as_mut().poll_next(cx)) => {
                match maybe_event {
                    Some(Ok(ev)) => handle_terminal_event(state, ev, Some(cmd_tx)),
                    Some(Err(_)) | None => break,
                }
            }
            upd = recv_update(&mut upd_rx) => {
                apply_backend_update_with_transport(state, upd, Some(cmd_tx));
            }
            () = recv_unix_signal(sig_term.as_mut()) => {
                state.should_quit = true;
                break;
            }
            () = recv_unix_signal(sig_int.as_mut()) => {
                state.should_quit = true;
                break;
            }
            () = recv_unix_signal(sig_hup.as_mut()) => {
                state.should_quit = true;
                break;
            }
            () = recv_unix_signal(sig_tstp.as_mut()) => {
                let _ = guard.restore();
                if suspend_self_stop().await
                    && let Some(sc) = sig_cont.as_mut()
                {
                    let _ = sc.recv().await;
                }
                let _ = guard.reenter_after_resume(&state.capabilities);
            }
            () = recv_unix_signal(sig_cont.as_mut()) => {
                let _ = guard.reenter_after_resume(&state.capabilities);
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
    state.set_secret_vault(OsSecretVault::detect_default());
    state.set_live_auto_fetch(true);

    let (cmd_tx, cmd_rx) = mpsc::channel::<BackendCommand>(64);
    let (upd_tx, upd_rx) = mpsc::channel::<BackendUpdate>(MAX_NOTIFICATION_QUEUE);

    let io_task = tokio::spawn(run_live_backend_io_worker(client_config, cmd_rx, upd_tx));
    let event_stream = EventStream::new();

    #[cfg(unix)]
    let loop_res =
        run_tui_live_loop(&mut guard, &mut state, event_stream, &cmd_tx, Some(upd_rx)).await;

    #[cfg(not(unix))]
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

#[cfg(all(test, unix))]
mod tests {
    use super::run_stop_signal_command;

    #[tokio::test]
    async fn suspend_command_checks_exit_status_strictly() {
        assert!(run_stop_signal_command("true", &[]).await);
        assert!(!run_stop_signal_command("false", &[]).await);
        assert!(!run_stop_signal_command("/nonexistent/unleash-missing-kill", &[]).await);
    }
}

#[cfg(test)]
mod terminal_discovery_tests {
    use super::*;
    use serde_json::json;
    use unleash_domain::ProjectId;

    const VISIBLE_AGENT: &str = "00000000-0000-4000-8000-000000000022";
    const OTHER_AGENT: &str = "00000000-0000-4000-8000-000000000011";

    fn agents() -> (TuiState, ProjectId) {
        let project = ProjectId::from_u128(10);
        let mut state = TuiState::new(TerminalCapabilities::default());
        state.active_space = Space::Agents;
        state.spaces.overview.selected_project = Some(project);
        apply_backend_update(
            &mut state,
            BackendUpdate::QueryAnswered {
                operation: OperationName::ListAgents,
                project_id: Some(project),
                result: json!({"items":[
                    {"agent_id":OTHER_AGENT,"name":"Premier"},
                    {"agent_id":VISIBLE_AGENT,"name":"Agent recherché"}
                ]}),
                watermark: None,
            },
        );
        state.filter_query = "recherché".into();
        (state, project)
    }

    fn choose_discover_terminals(state: &mut TuiState, tx: &mpsc::Sender<BackendCommand>) {
        let palette = KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL);
        handle_terminal_event(state, Event::Key(palette), Some(tx));
        for ch in OperationName::DiscoverTerminals.as_str().chars() {
            handle_terminal_event(state, Event::Key(KeyCode::Char(ch).into()), Some(tx));
        }
        handle_terminal_event(state, Event::Key(KeyCode::Enter.into()), Some(tx));
    }

    #[test]
    fn t_v2_agent_terminal_palette_filters_the_visible_agent_and_can_clear_the_filter() {
        let (mut state, project) = agents();
        let (tx, mut rx) = mpsc::channel(8);
        choose_discover_terminals(&mut state, &tx);
        let BackendCommand::Query {
            operation,
            project_id,
            payload,
        } = rx.try_recv().unwrap()
        else {
            panic!("Lecture des terminaux attendue");
        };
        assert_eq!(operation, OperationName::DiscoverTerminals);
        assert_eq!(project_id, Some(project));
        assert_eq!(payload.get("agent_id"), Some(&json!(VISIBLE_AGENT)));
        assert_eq!(state.active_space, Space::Agents);

        state.filter_query = "aucun résultat".into();
        choose_discover_terminals(&mut state, &tx);
        assert!(
            rx.try_recv().is_err(),
            "Une sélection vide ne doit rien lire"
        );

        state.active_space = Space::Activity;
        choose_discover_terminals(&mut state, &tx);
        let BackendCommand::Query {
            operation,
            project_id,
            payload,
        } = rx.try_recv().unwrap()
        else {
            panic!("Lecture projet des terminaux attendue");
        };
        assert_eq!(operation, OperationName::DiscoverTerminals);
        assert_eq!(project_id, Some(project));
        assert!(payload.get("agent_id").is_none());
    }

    #[test]
    fn t_v2_agent_terminal_palette_projects_only_the_matching_result() {
        let (mut state, project) = agents();
        let (tx, mut rx) = mpsc::channel(8);
        apply_backend_update(
            &mut state,
            BackendUpdate::QueryAnswered {
                operation: OperationName::ListProcesses,
                project_id: Some(project),
                result: json!({"items":[{"terminal_id":"project-terminal"}]}),
                watermark: None,
            },
        );
        choose_discover_terminals(&mut state, &tx);
        assert!(rx.try_recv().is_ok());
        let candidate = json!({"items":[
            {"terminal_id":"terminal-de-la-mission","purpose_key":"Essai PTY réel","owner_agent_id":null},
            {"terminal_id":"terminal-direct","purpose_key":"Observation directe","owner_agent_id":VISIBLE_AGENT}
        ]});
        for (agent, scope) in [
            (OTHER_AGENT, project),
            (VISIBLE_AGENT, ProjectId::from_u128(11)),
        ] {
            apply_backend_update(
                &mut state,
                BackendUpdate::AgentTerminals {
                    agent_id: agent.parse().unwrap(),
                    project_id: Some(scope),
                    result: Ok(candidate.clone()),
                },
            );
            assert!(state.query_inspector.is_none());
        }
        apply_backend_update(
            &mut state,
            BackendUpdate::AgentTerminals {
                agent_id: VISIBLE_AGENT.parse().unwrap(),
                project_id: Some(project),
                result: Ok(candidate),
            },
        );
        assert_eq!(
            state
                .spaces
                .terminals
                .processes
                .first()
                .unwrap()
                .terminal_id,
            "project-terminal"
        );
        for linear in [false, true] {
            state.capabilities.linear_reader_mode = linear;
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
            render_once(&mut terminal, &mut state).unwrap();
            let screen = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(ratatui::buffer::Cell::symbol)
                .collect::<String>();
            for expected in [
                VISIBLE_AGENT,
                "Terminal de la mission",
                "Essai PTY réel",
                "terminal-direct",
            ] {
                assert!(screen.contains(expected), "{expected} : {screen}");
            }
        }
        handle_terminal_event(&mut state, Event::Key(KeyCode::Char('8').into()), Some(&tx));
        assert_eq!(state.active_space, Space::Activity);
        assert!(state.query_inspector.is_none());
    }
}

#[cfg(test)]
mod role_version_query_tests {
    use super::*;
    use serde_json::json;
    use unleash_domain::ProjectId;
    use unleash_protocol::{ErrorCode, IpcError, RetryClass};

    const ROLE_VERSION: &str = "00000000-0000-4000-8000-000000000075";

    fn studio() -> (TuiState, ProjectId) {
        let project = ProjectId::from_u128(74);
        let mut state = TuiState::new(crate::terminal::TerminalCapabilities::default());
        state.active_space = Space::Skills;
        state.spaces.overview.selected_project = Some(project);
        apply_backend_update(
            &mut state,
            BackendUpdate::QueryAnswered {
                operation: OperationName::SearchRoles,
                project_id: Some(project),
                result: json!({"items":[{
                    "id":"role.contract", "version_id":ROLE_VERSION, "version":3,
                    "namespace":project, "status":"published", "revision":1
                }]}),
                watermark: None,
            },
        );
        (state, project)
    }

    #[test]
    fn t_v2_role_version_palette_requests_the_selected_uuid() {
        let (mut state, project) = studio();
        let (tx, mut rx) = mpsc::channel(4);
        dispatch_palette_query(&mut state, OperationName::GetRoleVersion, &tx);
        let BackendCommand::Query {
            operation,
            project_id,
            payload,
        } = rx.try_recv().unwrap()
        else {
            panic!("Lecture de la version exacte du rôle attendue");
        };
        assert_eq!(operation, OperationName::GetRoleVersion);
        assert_eq!(project_id, Some(project));
        assert_eq!(
            Value::Object(payload),
            json!({"registry_version_id": ROLE_VERSION})
        );
    }

    #[test]
    fn t_v2_role_version_palette_displays_policy_omission_refusal_and_stale_scope() {
        let (mut state, project) = studio();
        let (tx, mut rx) = mpsc::channel(4);
        let role = json!({
            "version_id": ROLE_VERSION, "entry_kind":"role", "scope_kind":"project",
            "namespace":project, "id":"role.contract", "version":3, "schema_version":1,
            "content_hash":"sha256:0000000000000000000000000000000000000000000000000000000000000075",
            "status":"published", "author_principal_id":"uid:fixture",
            "discovery_receipt_id":"00000000-0000-4000-8000-000000000076",
            "evaluation_report_id":"00000000-0000-4000-8000-000000000077", "published_at_ms":1
        });
        let mut with_policy = role.clone();
        with_policy.as_object_mut().unwrap().insert(
            "model_policy".into(),
            json!({
                "policy_ref":{"id":"model-policy.exact", "version":2},
                "required_capabilities":["structured_output"], "fallback_allowed":false
            }),
        );
        for (result, expected) in [
            (
                with_policy.clone(),
                "Politique modèle du rôle · model-policy.exact v2",
            ),
            (role, "Politique modèle non renseignée"),
        ] {
            dispatch_palette_query(&mut state, OperationName::GetRoleVersion, &tx);
            assert!(rx.try_recv().is_ok());
            apply_backend_update(
                &mut state,
                BackendUpdate::QueryAnswered {
                    operation: OperationName::GetRoleVersion,
                    project_id: Some(project),
                    result,
                    watermark: None,
                },
            );
            let (_, lines) = state.query_inspector.as_ref().unwrap();
            assert!(
                lines.iter().any(|line| line.contains(expected)),
                "{lines:?}"
            );
        }

        dispatch_palette_query(&mut state, OperationName::GetRoleVersion, &tx);
        assert!(rx.try_recv().is_ok());
        state.spaces.overview.selected_project = None;
        apply_backend_update(
            &mut state,
            BackendUpdate::QueryAnswered {
                operation: OperationName::GetRoleVersion,
                project_id: Some(project),
                result: with_policy,
                watermark: None,
            },
        );
        assert!(state.query_inspector.is_none());

        state.spaces.overview.selected_project = Some(project);
        dispatch_palette_query(&mut state, OperationName::GetRoleVersion, &tx);
        assert!(rx.try_recv().is_ok());
        apply_backend_update(
            &mut state,
            BackendUpdate::QueryRefused {
                operation: OperationName::GetRoleVersion,
                error: IpcError::new(
                    ErrorCode::NotFoundOrHidden,
                    None,
                    "Rôle introuvable",
                    RetryClass::Never,
                ),
            },
        );
        let (_, lines) = state.query_inspector.as_ref().unwrap();
        assert!(
            lines
                .iter()
                .any(|line| line.contains("Politique modèle indisponible"))
        );
    }
}

#[cfg(test)]
mod csv_validation_query_tests {
    use super::*;

    #[test]
    fn t_v2_tui_csv_query_reads_an_explicit_reference_and_report() {
        let mut state = TuiState::new(crate::terminal::TerminalCapabilities::default());
        let project = unleash_domain::ProjectId::from_u128(12);
        state.spaces.overview.selected_project = Some(project);
        state.filter_query = "dr-exact".into();
        let (tx, mut rx) = mpsc::channel(4);
        dispatch_palette_query(&mut state, OperationName::GetAutomationDataRevision, &tx);
        let BackendCommand::ReadCsvRevision {
            project_id,
            reference,
            ..
        } = rx.try_recv().unwrap()
        else {
            panic!("Expected a read-only CSV query");
        };
        assert_eq!(project_id, Some(project));
        assert_eq!(reference, "dr-exact");
        let output = format_query_inspector_lines(
            OperationName::GetAutomationDataRevision,
            &serde_json::json!({
                "data_revision_id":"dr-exact",
                "validation_report":{"evaluation_report_id":"aer-data-exact",
                    "subject_kind":"automation_data_revision","subject_id":"dr-exact",
                    "result":"invalid","validated_binding":{"automation_version_id":"av-exact",
                    "automation_mode":"replay","model_policy":"forbidden"}}
            }),
        )
        .join("\n");
        for expected in [
            "aer-data-exact",
            "av-exact",
            "invalid",
            "replay",
            "forbidden",
        ] {
            assert!(output.contains(expected), "{expected}: {output}");
        }
    }

    #[test]
    fn bug_p1_11_stale_project_query_ignored_and_overview_switch_clears_dependent_spaces() {
        let mut state = TuiState::new(crate::terminal::TerminalCapabilities::default());
        let project_a = unleash_domain::ProjectId::from_u128(0x1111_0001);
        let project_b = unleash_domain::ProjectId::from_u128(0x2222_0002);
        apply_backend_update(&mut state, BackendUpdate::Connected { cursor: None });
        apply_backend_update(
            &mut state,
            BackendUpdate::QueryAnswered {
                operation: OperationName::GetStateSnapshot,
                project_id: None,
                result: serde_json::json!({
                    "daemon": {"mode": "ready"},
                    "projects": [
                        {"project_id": project_a, "name": "Alpha", "state": "active", "revision": 1},
                        {"project_id": project_b, "name": "Beta", "state": "active", "revision": 1}
                    ],
                    "missions": []
                }),
                watermark: None,
            },
        );
        assert_eq!(state.spaces.overview.selected_project, Some(project_a));

        apply_backend_update(
            &mut state,
            BackendUpdate::QueryAnswered {
                operation: OperationName::ListConversations,
                project_id: Some(project_a),
                result: serde_json::json!({
                    "items": [{"thread_id": "conv-alpha", "title": "Fil Alpha", "state": "open"}]
                }),
                watermark: None,
            },
        );
        assert_eq!(state.spaces.conversations.threads.len(), 1);

        let (tx, _rx) = mpsc::channel(16);
        state.active_space = Space::Overview;
        handle_terminal_event(
            &mut state,
            Event::Key(KeyEvent::from(KeyCode::Down)),
            Some(&tx),
        );
        assert_eq!(state.spaces.overview.selected_project, Some(project_b));
        assert!(
            state.spaces.conversations.threads.is_empty(),
            "changer de projet depuis Overview doit vider le cache Conversations de l'ancien projet"
        );

        let stale_agent = "00000000-0000-4000-8000-0000000000aa";
        apply_backend_update(
            &mut state,
            BackendUpdate::QueryAnswered {
                operation: OperationName::ListAgents,
                project_id: Some(project_a),
                result: serde_json::json!({
                    "items": [{"agent_id": stale_agent, "name": "Agent Alpha périmé"}]
                }),
                watermark: None,
            },
        );
        assert!(
            state.spaces.agents.entries.is_empty(),
            "une réponse tardive scopée à project_a doit être écartée après bascule vers project_b"
        );

        let fresh_agent = "00000000-0000-4000-8000-0000000000bb";
        apply_backend_update(
            &mut state,
            BackendUpdate::QueryAnswered {
                operation: OperationName::ListAgents,
                project_id: Some(project_b),
                result: serde_json::json!({
                    "items": [{"agent_id": fresh_agent, "name": "Agent Beta actif"}]
                }),
                watermark: None,
            },
        );
        assert_eq!(state.spaces.agents.entries.len(), 1);
        assert_eq!(
            state
                .spaces
                .agents
                .entries
                .first()
                .map(|e| e.agent_id.as_str()),
            Some(fresh_agent)
        );
    }
}

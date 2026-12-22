// SPDX-License-Identifier: Apache-2.0
//! Délégation unifiée des dix espaces (`F015`, 58 groupes `PAR-*`) et outils partagés de présentation.
//!
//! Chaque espace expose ses touches, son rendu plein écran (`120x40` / `80x24`), sa lecture
//! linéaire accessible et la projection pure des réponses asynchrones du daemon via `unleash-client`.
//! En mode fixture (`TuiState::with_m0_fixture`), la charge M0 conserve le corps `shell`.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use tokio::sync::mpsc::{self, error::TrySendError};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;
use unleash_protocol::OperationName;

use crate::backend::{BackendCommand, BackendUpdate};
use crate::sanitize::sanitize_single_line;
use crate::state::{Space, TuiState};
use crate::terminal::TerminalCapabilities;
use crate::ui::border_set;

pub mod agents;
pub mod automations;
pub mod command_form;
pub mod conversations;
pub mod csv_repair;
pub mod knowledge;
pub mod overview;
pub mod overview_panel;
pub mod parity;
pub mod reports;
pub mod settings;
pub(crate) mod shell;
pub mod studio;
pub mod terminals;
pub mod theme;
pub mod workspaces;

/// Sous-vue active dans `Space::Workflows` (`Runs` par défaut pour préserver `workflows.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorkflowsSubView {
    /// Projets et runs de workflow (`workflows.rs`).
    #[default]
    Runs,
    /// Catalogue `Q-20`, brouillons, validation `CSV` et `dry-run` (`automations.rs`).
    Automations,
}

/// État agrégé de l'ensemble des dix espaces de la TUI, porté par `TuiState`.
#[derive(Debug, Default)]
pub struct Spaces {
    /// Espace `Overview` historique (`spaces/overview.rs`).
    pub overview: overview::OverviewState,
    /// Statut daemon, capacité `5/50`, alertes et onboarding `Q-20`.
    pub overview_meta: overview_panel::OverviewMetaState,
    /// Espace `Workspaces` (dépôts, worktrees, diffs, intégrations).
    pub workspaces: workspaces::WorkspacesState,
    /// Espace `Agents` (arbre `N+2/N+1/N`, file invocations, manifeste contexte).
    pub agents: agents::AgentsState,
    /// Espace `Conversations` (missions, threads `N+1/N+2`, décisions, alertes).
    pub conversations: conversations::ConversationsState,
    /// Sous-vue active dans `Workflows`.
    pub workflows_view: WorkflowsSubView,
    /// Sous-vue `Automations` (Q-20, Replay vs Supervision).
    pub automations: automations::AutomationsState,
    /// Espace `Skills Studio` (registre versionné `Skills`/`Rôles` + éditeur inline).
    pub studio: studio::StudioState,
    /// Espace `Knowledge` (index, provenance, preview, `Pin`/`Scope`/`Watch`).
    pub knowledge: knowledge::KnowledgeState,
    /// Espace `Activity / Terminals` (`PTY`, logs paginés, réconciliation `OutcomeUnknown`).
    pub terminals: terminals::TerminalsState,
    /// Espace `Reports` (résultats par ligne, assertions, preuves, réparations).
    pub reports: reports::ReportsState,
    /// Espace `Settings` (fournisseurs, connecteurs `PKCE`/Notion, `AI-Guard`, isolation, secrets).
    pub settings: settings::SettingsState,
}

/// Canal vers le worker I/O, absent hors boucle interactive (banc, tests sans transport).
pub(crate) type Transport<'a> = Option<&'a mpsc::Sender<BackendCommand>>;

/// Issue de l'offre d'une touche de navigation à l'espace actif.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyFlow {
    /// Touche consommée par l'espace.
    Handled,
    /// Touche laissée au shell (changements d'espace, aide, palette, sortie).
    Unhandled,
}

/// Issue de la tentative d'émission d'une commande vers le worker I/O.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Emission {
    /// Commande remise au worker.
    Sent,
    /// Aucun worker I/O relié : rien n'est parti.
    NoTransport,
    /// File bornée saturée ou fermée : rien n'est parti.
    QueueClosed,
}

/// Tente d'émettre une commande ; un échec n'est jamais silencieux pour l'appelant.
pub(crate) fn emit(transport: Transport<'_>, command: BackendCommand) -> Emission {
    let Some(tx) = transport else {
        return Emission::NoTransport;
    };
    match tx.try_send(command) {
        Ok(()) => Emission::Sent,
        Err(TrySendError::Full(_) | TrySendError::Closed(_)) => Emission::QueueClosed,
    }
}

/// Assainit et tronque une ligne issue du daemon à la largeur d'un panneau : le début, qui porte
/// l'identité, est conservé et la troncature est marquée (`~` en bordures ASCII).
pub(crate) fn fit(text: &str, width: u16, capabilities: &TerminalCapabilities) -> String {
    let clean = sanitize_single_line(text);
    let limit = usize::from(width);
    if limit == 0 || clean.width() <= limit {
        return clean;
    }
    let budget = limit - 1;
    let mut out = String::with_capacity(clean.len());
    let mut used = 0usize;
    for grapheme in clean.graphemes(true) {
        let grapheme_width = grapheme.width();
        if used + grapheme_width > budget {
            break;
        }
        out.push_str(grapheme);
        used += grapheme_width;
    }
    out.push_str(if capabilities.ascii_only { "~" } else { "…" });
    out
}

/// Offre une touche de navigation à l'espace actif (hors charge M0).
pub(crate) fn handle_navigation_key(
    state: &mut TuiState,
    key: KeyEvent,
    transport: Transport<'_>,
) -> KeyFlow {
    match state.active_space {
        Space::Overview => overview_panel::OverviewMetaState::handle_key(state, key, transport),
        Space::Workspaces => workspaces::WorkspacesState::handle_key(state, key, transport),
        Space::Agents => agents::AgentsState::handle_key(state, key, transport),
        Space::Conversations => {
            conversations::ConversationsState::handle_key(state, key, transport)
        }
        Space::Workflows => handle_workflows_key(state, key, transport),
        Space::Skills => studio::StudioState::handle_key(state, key, transport),
        Space::Knowledge => knowledge::KnowledgeState::handle_key(state, key, transport),
        Space::Activity => terminals::TerminalsState::handle_key(state, key, transport),
        Space::Reports => reports::ReportsState::handle_key(state, key, transport),
        Space::Settings => settings::SettingsState::handle_key(state, key, transport),
    }
}

fn handle_workflows_key(state: &mut TuiState, key: KeyEvent, transport: Transport<'_>) -> KeyFlow {
    let plain = !key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
    if plain && key.code == KeyCode::Char('v') {
        state.spaces.workflows_view = match state.spaces.workflows_view {
            WorkflowsSubView::Runs => {
                state.status_line = String::from("Workflows : sous-vue Automations Q-20");
                WorkflowsSubView::Automations
            }
            WorkflowsSubView::Automations => {
                state.status_line = String::from("Workflows : projets et runs");
                if !state.fixture {
                    state.workflows.enter(transport);
                }
                WorkflowsSubView::Runs
            }
        };
        return KeyFlow::Handled;
    }
    match state.spaces.workflows_view {
        WorkflowsSubView::Runs => {
            if state.workflows.handle_key(key, transport) {
                KeyFlow::Handled
            } else {
                KeyFlow::Unhandled
            }
        }
        WorkflowsSubView::Automations => {
            if state.spaces.automations.pending_confirm.is_none()
                && plain
                && key.code == KeyCode::Esc
            {
                state.spaces.workflows_view = WorkflowsSubView::Runs;
                state.status_line = String::from("Workflows : retour aux runs");
                if !state.fixture {
                    state.workflows.enter(transport);
                }
                return KeyFlow::Handled;
            }
            automations::AutomationsState::handle_key(state, key, transport)
        }
    }
}

/// Retourne la confirmation explicite éventuellement ouverte dans l'espace actif.
#[must_use]
pub(crate) fn active_confirmation(state: &TuiState) -> Option<&theme::PendingConfirmation> {
    match state.active_space {
        Space::Overview => state.spaces.overview_meta.pending_confirm.as_ref(),
        Space::Workspaces => state.spaces.workspaces.pending_confirm.as_ref(),
        Space::Agents => state.spaces.agents.pending_confirm.as_ref(),
        Space::Conversations => state.spaces.conversations.pending_confirm.as_ref(),
        Space::Workflows => match state.spaces.workflows_view {
            WorkflowsSubView::Runs => None,
            WorkflowsSubView::Automations => state.spaces.automations.pending_confirm.as_ref(),
        },
        Space::Skills => state.spaces.studio.pending_confirm.as_ref(),
        Space::Knowledge => state.spaces.knowledge.pending_confirm.as_ref(),
        Space::Activity => state.spaces.terminals.pending_confirm.as_ref(),
        Space::Reports => state.spaces.reports.pending_confirm.as_ref(),
        Space::Settings => state.spaces.settings.pending_confirm.as_ref(),
    }
}

/// Dessine le corps de l'espace actif parmi les dix espaces normatifs.
pub(crate) fn draw(frame: &mut Frame<'_>, area: Rect, state: &mut TuiState) {
    match state.active_space {
        Space::Overview => overview_panel::draw(frame, area, state),
        Space::Workspaces => workspaces::draw(frame, area, state),
        Space::Agents => agents::draw(frame, area, state),
        Space::Conversations => conversations::draw(frame, area, state),
        Space::Workflows => match state.spaces.workflows_view {
            WorkflowsSubView::Runs => draw_workflows(frame, area, state),
            WorkflowsSubView::Automations => automations::draw(frame, area, state),
        },
        Space::Skills => studio::draw(frame, area, state),
        Space::Knowledge => knowledge::draw(frame, area, state),
        Space::Activity => terminals::draw(frame, area, state),
        Space::Reports => reports::draw(frame, area, state),
        Space::Settings => settings::draw(frame, area, state),
    }
    if let Some(confirm) = active_confirmation(state) {
        theme::draw_confirmation_overlay(frame, area, confirm, &state.capabilities);
    }
}

/// Lignes de l'espace actif en lecture linéaire accessible.
pub(crate) fn linear_lines(state: &TuiState, area: Rect) -> Vec<Line<'static>> {
    match state.active_space {
        Space::Overview => overview_panel::linear_lines(state),
        Space::Workspaces => workspaces::linear_lines(state),
        Space::Agents => agents::linear_lines(state),
        Space::Conversations => conversations::linear_lines(state, area.width),
        Space::Workflows => match state.spaces.workflows_view {
            WorkflowsSubView::Runs => state.workflows.lines(
                usize::from(area.height.saturating_sub(7)),
                usize::from(area.width),
                state.capabilities.ascii_only,
            ),
            WorkflowsSubView::Automations => automations::linear_lines(state),
        },
        Space::Skills => studio::linear_lines(state),
        Space::Knowledge => knowledge::linear_lines(state),
        Space::Activity => terminals::linear_lines(state),
        Space::Reports => reports::linear_lines(state),
        Space::Settings => settings::linear_lines(state),
    }
}

fn draw_workflows(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let block = Block::default()
        .title(" Workflows (v: Automations Q-20) ")
        .borders(Borders::ALL)
        .border_set(border_set(state.capabilities.ascii_only));
    let inner = block.inner(area);
    let lines = theme::sanitize_lines(
        state.workflows.lines(
            usize::from(inner.height.saturating_sub(4)),
            usize::from(inner.width),
            state.capabilities.ascii_only,
        ),
        state.capabilities.ascii_only,
    );
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .wrap(Wrap { trim: false }),
        area,
    );
}

/// Signale une demande de resynchronisation (`ResyncRequired`) à tous les espaces.
pub(crate) fn mark_resync_required(state: &mut TuiState, reason: &str) {
    state
        .spaces
        .overview_meta
        .load_state
        .mark_resync_required(reason);
    state
        .spaces
        .workspaces
        .load_state
        .mark_resync_required(reason);
    state.spaces.agents.load_state.mark_resync_required(reason);
    state
        .spaces
        .conversations
        .load_state
        .mark_resync_required(reason);
    state
        .spaces
        .automations
        .load_state
        .mark_resync_required(reason);
    state.spaces.studio.load_state.mark_resync_required(reason);
    state
        .spaces
        .knowledge
        .load_state
        .mark_resync_required(reason);
    state
        .spaces
        .terminals
        .load_state
        .mark_resync_required(reason);
    state.spaces.reports.load_state.mark_resync_required(reason);
    state
        .spaces
        .settings
        .load_state
        .mark_resync_required(reason);
}

/// Répercute un changement de projet sélectionné dans tous les espaces dépendants du périmètre.
pub(crate) fn notify_selected_project_changed(
    state: &mut TuiState,
    previous: Option<unleash_domain::ProjectId>,
    next: Option<unleash_domain::ProjectId>,
    transport: Transport<'_>,
) {
    if previous == next {
        return;
    }
    state.spaces.conversations.change_project();
    state.spaces.reports.on_project_changed(next);
    studio::clear_role_version_read(state);
    settings::on_selected_project_changed(state, previous, next, transport);
    if previous.is_some()
        || state
            .spaces
            .terminals
            .processes
            .get(state.spaces.terminals.selected_process)
            .and_then(|p| p.project_id)
            .is_some_and(|pid| Some(pid) != next)
    {
        state.spaces.terminals.reset_log_stream();
    }
}

/// Projette une mise à jour backend dans les espaces concernés, quel que soit l'espace actif.
pub(crate) fn apply_update(state: &mut TuiState, update: BackendUpdate, transport: Transport<'_>) {
    if let BackendUpdate::QueryResult { operation, summary } = update {
        state.push_notification(&format!("{}: {summary}", operation.as_str()));
        return;
    }

    let forward_to_overview = match &update {
        BackendUpdate::QueryAnswered { operation, .. } => matches!(
            operation,
            OperationName::GetStateSnapshot
                | OperationName::ListProjects
                | OperationName::GetProject
        ),
        BackendUpdate::QueryRefused { operation, .. } => matches!(
            operation,
            OperationName::GetStateSnapshot
                | OperationName::ListProjects
                | OperationName::GetProject
        ),
        _ => true,
    };

    let previous_selected_project = state.spaces.overview.selected_project;

    let is_mutation_outcome = matches!(
        update,
        BackendUpdate::Receipt { .. }
            | BackendUpdate::CommandRefused { .. }
            | BackendUpdate::CommandOutcomeUnknown { .. }
            | BackendUpdate::CommandNotSent { .. }
    );
    let notes = collect_space_notes(state, &update, transport);
    for note in &notes {
        state.push_notification(note);
    }
    if is_mutation_outcome && let Some(first_note) = notes.first() {
        state.status_line.clone_from(first_note);
    }

    if let Some(drawer_note) =
        command_form::CommandFormState::apply_update(state, &update, transport)
    {
        state.push_notification(&drawer_note);
    }

    if forward_to_overview {
        overview::apply_update(state, update, transport);
    }

    let next_selected_project = state.spaces.overview.selected_project;
    if previous_selected_project != next_selected_project {
        notify_selected_project_changed(
            state,
            previous_selected_project,
            next_selected_project,
            transport,
        );
    }
}

fn collect_space_notes(
    state: &mut TuiState,
    update: &BackendUpdate,
    transport: Transport<'_>,
) -> Vec<String> {
    let mut notes = Vec::new();
    let conn = state.connection.clone();
    let authority_generation = state.authority_generation;
    let vault = std::sync::Arc::clone(&state.secret_vault);
    let selected_project = state.spaces.overview.selected_project;
    let spaces = &mut state.spaces;
    for maybe in [
        spaces.overview_meta.apply_update(update, transport),
        spaces.workspaces.apply_update(update),
        spaces.agents.apply_update(update),
        spaces
            .conversations
            .apply_update(update, selected_project, transport),
        spaces.automations.apply_update(update, selected_project),
        spaces.studio.apply_update(update),
        spaces.knowledge.apply_update(update),
        spaces.terminals.apply_update(update),
        spaces.reports.apply_update(update, selected_project),
        spaces.settings.apply_update_with_context(
            update,
            selected_project,
            transport,
            &conn,
            authority_generation,
            &vault,
        ),
    ]
    .into_iter()
    .flatten()
    {
        notes.push(maybe);
    }
    notes
}

// SPDX-License-Identifier: Apache-2.0
//! Espace `Workspaces` (`PAR-WORKSPACES-01..05`) : dépôts Git, worktrees gérés, diffs paginés,
//! dépendances et intégrations avec détection explicite de cible checkout (`blocked_target_checkout`).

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
    request_query, visible_slice,
};
use crate::spaces::{KeyFlow, Transport};
use crate::state::TuiState;

/// Panneau actif dans `Workspaces`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorkspacesPane {
    /// Liste des dépôts et worktrees gérés.
    #[default]
    Worktrees,
    /// Diff paginé du snapshot/worktree.
    Diff,
    /// Intégrations et dépendances (`blocked_target_checkout`).
    Integrations,
}

impl WorkspacesPane {
    const fn next(self) -> Self {
        match self {
            Self::Worktrees => Self::Diff,
            Self::Diff => Self::Integrations,
            Self::Integrations => Self::Worktrees,
        }
    }

    const fn prev(self) -> Self {
        match self {
            Self::Worktrees => Self::Integrations,
            Self::Diff => Self::Worktrees,
            Self::Integrations => Self::Diff,
        }
    }
}

/// Worktree Git projeté depuis `ListWorktrees` / `GetWorktree`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeEntry {
    /// Identifiant du worktree.
    pub worktree_id: String,
    /// Branche associée.
    pub branch: String,
    /// Chemin local affiché (assaini).
    pub path: String,
    /// Présence de modifications locales non commitées.
    pub dirty: bool,
    /// Présence d'un processus actif bloquant le retrait.
    pub active_process: bool,
    /// Révision de l'agrégat pour `RetireWorktree`.
    pub revision: Revision,
}

/// État d'intégration (`PAR-WORKSPACES-04`) incluant les remèdes `blocked_target_checkout`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntegrationView {
    /// Identifiant de l'intégration.
    pub integration_id: String,
    /// Statut (`ready`, `blocked_target_checkout`, `conflict`, `published`).
    pub status: String,
    /// Branche cible gérée proposée par défaut (`Q-10`).
    pub managed_target_branch: Option<String>,
    /// Instructions exactes de libération du checkout humain (jamais exécutées par Unleash).
    pub release_instructions: Option<String>,
}

/// État complet de l'espace `Workspaces`.
#[derive(Debug, Default)]
pub struct WorkspacesState {
    /// État de cycle de vie de projection.
    pub load_state: SpaceLoadState,
    /// Panneau focalisé.
    pub pane: WorkspacesPane,
    /// Worktrees chargés.
    pub worktrees: Vec<WorktreeEntry>,
    /// Sélection dans `worktrees`.
    pub selected_worktree: usize,
    /// Lignes du diff unifié courant.
    pub diff_lines: Vec<String>,
    /// Décalage de défilement du diff.
    pub diff_scroll: usize,
    /// Dépendances inter-lots (`ListDependencies`).
    pub dependencies: Vec<String>,
    /// État d'intégration courant (`GetIntegration`).
    pub integration: Option<IntegrationView>,
    /// Confirmation en attente pour `RetireWorktree`.
    pub pending_retire_id: Option<String>,
    /// Dernière commande suivie (`RetireWorktree`, `PrepareIntegration`, etc.).
    pub tracked_command: Option<TrackedMutation>,
}

impl WorkspacesState {
    /// Gère les touches propres à `Workspaces`.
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
        let ws = &mut state.spaces.workspaces;
        match key.code {
            KeyCode::Right | KeyCode::Char('l') => {
                ws.pane = ws.pane.next();
                KeyFlow::Handled
            }
            KeyCode::Left | KeyCode::Char('h') => {
                ws.pane = ws.pane.prev();
                KeyFlow::Handled
            }
            KeyCode::Down | KeyCode::Char('j') => {
                match ws.pane {
                    WorkspacesPane::Worktrees => {
                        move_index(&mut ws.selected_worktree, ws.worktrees.len(), true);
                    }
                    WorkspacesPane::Diff => {
                        move_index(&mut ws.diff_scroll, ws.diff_lines.len(), true);
                    }
                    WorkspacesPane::Integrations => {}
                }
                KeyFlow::Handled
            }
            KeyCode::Up | KeyCode::Char('k') => {
                match ws.pane {
                    WorkspacesPane::Worktrees => {
                        move_index(&mut ws.selected_worktree, ws.worktrees.len(), false);
                    }
                    WorkspacesPane::Diff => {
                        move_index(&mut ws.diff_scroll, ws.diff_lines.len(), false);
                    }
                    WorkspacesPane::Integrations => {}
                }
                KeyFlow::Handled
            }
            KeyCode::Char('r') => {
                let project_id = state.spaces.overview.selected_project;
                let sent = request_query(
                    transport,
                    OperationName::ListWorktrees,
                    project_id,
                    Map::new(),
                );
                let _ = request_query(
                    transport,
                    OperationName::ListDependencies,
                    project_id,
                    Map::new(),
                );
                if sent {
                    state.spaces.workspaces.load_state = SpaceLoadState::Loading;
                    state.status_line = String::from("Workspaces : lecture des worktrees…");
                } else {
                    state.status_line =
                        String::from("Transport indisponible : lecture Workspaces non émise");
                }
                KeyFlow::Handled
            }
            KeyCode::Char('d') => {
                let project_id = state.spaces.overview.selected_project;
                if request_query(
                    transport,
                    OperationName::GetWorkspaceDiff,
                    project_id,
                    Map::new(),
                ) {
                    state.spaces.workspaces.pane = WorkspacesPane::Diff;
                    state.status_line = String::from("Workspaces : chargement du diff…");
                } else {
                    state.status_line = String::from("Transport indisponible : diff non demandé");
                }
                KeyFlow::Handled
            }
            KeyCode::Char('x') => {
                request_retire_worktree(state, transport);
                KeyFlow::Handled
            }
            KeyCode::Esc => {
                if state.spaces.workspaces.pending_retire_id.take().is_some() {
                    state.status_line = String::from("Retrait de worktree annulé");
                    return KeyFlow::Handled;
                }
                KeyFlow::Unhandled
            }
            _ => KeyFlow::Unhandled,
        }
    }

    /// Projette les réponses backend dans `WorkspacesState`.
    pub(crate) fn apply_update(&mut self, update: &BackendUpdate) -> Option<String> {
        if let Some(tracked) = self.tracked_command.as_mut()
            && tracked.apply_backend_update(update)
        {
            return Some(tracked.status_line());
        }
        match update {
            BackendUpdate::Connected { .. } => {
                if matches!(self.load_state, SpaceLoadState::Disconnected(_)) {
                    self.load_state = if self.worktrees.is_empty() {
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
                    OperationName::ListWorktrees
                        | OperationName::ListWorkspaces
                        | OperationName::GetWorkspaceDiff
                        | OperationName::GetIntegration
                        | OperationName::ListDependencies
                ) =>
            {
                let msg = format_ipc_error(error);
                self.load_state = SpaceLoadState::Error(msg.clone());
                Some(format!("Workspaces ({}) : {msg}", operation.as_str()))
            }
            _ => None,
        }
    }

    fn project_query(&mut self, operation: OperationName, result: &Value) -> Option<String> {
        match operation {
            OperationName::ListWorktrees | OperationName::ListWorkspaces => {
                let items = result
                    .get("items")
                    .and_then(Value::as_array)
                    .or_else(|| result.as_array());
                if let Some(arr) = items {
                    self.worktrees = arr
                        .iter()
                        .enumerate()
                        .map(|(i, item)| WorktreeEntry {
                            worktree_id: item
                                .get("worktree_id")
                                .and_then(Value::as_str)
                                .map_or_else(|| format!("wt-{i}"), sanitize_single_line),
                            branch: item
                                .get("branch")
                                .and_then(Value::as_str)
                                .map_or_else(|| String::from("main"), sanitize_single_line),
                            path: item
                                .get("path")
                                .and_then(Value::as_str)
                                .map_or_else(|| String::from("."), sanitize_single_line),
                            dirty: item.get("dirty").and_then(Value::as_bool).unwrap_or(false),
                            active_process: item
                                .get("active_process")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                            revision: Revision::new(
                                item.get("revision").and_then(Value::as_u64).unwrap_or(0),
                            ),
                        })
                        .collect();
                    self.selected_worktree = 0;
                    self.load_state = if self.worktrees.is_empty() {
                        SpaceLoadState::Empty
                    } else {
                        SpaceLoadState::Ready
                    };
                }
                None
            }
            OperationName::GetWorkspaceDiff => {
                let lines = result
                    .get("lines")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(sanitize_single_line)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                self.diff_lines = lines;
                self.diff_scroll = 0;
                self.load_state = SpaceLoadState::Ready;
                None
            }
            OperationName::GetIntegration => {
                let id = result
                    .get("integration_id")
                    .and_then(Value::as_str)
                    .unwrap_or("int-current");
                let status = result
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                self.integration = Some(IntegrationView {
                    integration_id: sanitize_single_line(id),
                    status: sanitize_single_line(status),
                    managed_target_branch: result
                        .get("managed_target_branch")
                        .and_then(Value::as_str)
                        .map(sanitize_single_line),
                    release_instructions: result
                        .get("release_instructions")
                        .and_then(Value::as_str)
                        .map(sanitize_single_line),
                });
                self.load_state = SpaceLoadState::Ready;
                None
            }
            OperationName::ListDependencies => {
                if let Some(arr) = result
                    .get("dependencies")
                    .and_then(Value::as_array)
                    .or_else(|| result.as_array())
                {
                    self.dependencies = arr
                        .iter()
                        .filter_map(|v| v.get("summary").and_then(Value::as_str))
                        .map(sanitize_single_line)
                        .collect();
                }
                None
            }
            _ => None,
        }
    }
}

fn request_retire_worktree(state: &mut TuiState, transport: Transport<'_>) {
    let Some(wt) = state
        .spaces
        .workspaces
        .worktrees
        .get(state.spaces.workspaces.selected_worktree)
        .cloned()
    else {
        state.status_line = String::from("Aucun worktree sélectionné à retirer");
        return;
    };
    if state.spaces.workspaces.pending_retire_id.as_deref() != Some(&wt.worktree_id) {
        state.spaces.workspaces.pending_retire_id = Some(wt.worktree_id.clone());
        state.status_line = format!(
            "Confirmation requise : rappuyer sur 'x' pour RetireWorktree {} (Esc: annuler)",
            wt.worktree_id
        );
        return;
    }
    state.spaces.workspaces.pending_retire_id = None;
    let mut payload = Map::new();
    payload.insert(
        String::from("worktree_id"),
        Value::String(wt.worktree_id.clone()),
    );
    let project_id: Option<ProjectId> = state.spaces.overview.selected_project;
    let aggregate_id = wt
        .worktree_id
        .parse::<Uuid>()
        .unwrap_or_else(|_| project_id.map_or_else(Uuid::nil, ProjectId::as_uuid));
    match dispatch_tracked_command(
        &state.connection,
        state.authority_generation,
        state.spaces.workspaces.tracked_command.as_ref(),
        transport,
        OperationName::RetireWorktree,
        wt.worktree_id,
        project_id,
        aggregate_id,
        wt.revision,
        payload,
    ) {
        DispatchAttempt::Sent(tracked) => {
            state.status_line = tracked.status_line();
            state.spaces.workspaces.tracked_command = Some(tracked);
        }
        DispatchAttempt::Blocked(reason) => state.status_line = reason,
    }
}

/// Dessine l'espace `Workspaces` (`120x40` multi-panneaux, `80x24` compact).
pub(crate) fn draw(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let ws = &state.spaces.workspaces;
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
        "Workspaces",
        "Git, Worktrees, Diffs & Intégrations",
        &ws.load_state,
        caps,
    );

    let wt_rows: Vec<String> = ws
        .worktrees
        .iter()
        .map(|wt| {
            let flags = match (wt.dirty, wt.active_process) {
                (true, true) => " [dirty, active_process]",
                (true, false) => " [dirty]",
                (false, true) => " [active_process]",
                (false, false) => " [propre]",
            };
            format!("{} · {}{flags}", wt.worktree_id, wt.branch)
        })
        .collect();
    let diff_view_lines: Vec<Line<'static>> = if ws.diff_lines.is_empty() {
        vec![Line::from("Aucun diff chargé (d: GetWorkspaceDiff)")]
    } else {
        visible_slice(&ws.diff_lines, ws.diff_scroll, 30)
            .map(|(i, l)| Line::from(format!("{:>4} | {l}", i + 1)))
            .collect()
    };

    if area.width >= 100 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints(if state.inspector_open {
                vec![
                    Constraint::Percentage(34),
                    Constraint::Percentage(38),
                    Constraint::Percentage(28),
                ]
            } else {
                vec![Constraint::Percentage(48), Constraint::Percentage(52)]
            })
            .split(body);
        if let Some(left) = cols.first().copied() {
            draw_selectable_list(
                frame,
                left,
                " Worktrees gérés ",
                &wt_rows,
                ws.selected_worktree,
                ws.pane == WorkspacesPane::Worktrees,
                caps,
                "Aucun worktree (normal si mission sans dépôt Git)",
            );
        }
        if let Some(center) = cols.get(1).copied() {
            draw_text_panel(
                frame,
                center,
                " Diff & Snapshots ",
                diff_view_lines,
                ws.pane == WorkspacesPane::Diff,
                caps,
            );
        }
        if state.inspector_open
            && let Some(right) = cols.get(2).copied()
        {
            draw_text_panel(
                frame,
                right,
                " Intégrations & Dépendances ",
                integration_lines(ws),
                ws.pane == WorkspacesPane::Integrations,
                caps,
            );
        }
    } else {
        match ws.pane {
            WorkspacesPane::Worktrees => draw_selectable_list(
                frame,
                body,
                " Worktrees gérés ",
                &wt_rows,
                ws.selected_worktree,
                true,
                caps,
                "Aucun worktree (normal si mission sans dépôt Git)",
            ),
            WorkspacesPane::Diff => {
                draw_text_panel(
                    frame,
                    body,
                    " Diff & Snapshots ",
                    diff_view_lines,
                    true,
                    caps,
                );
            }
            WorkspacesPane::Integrations => draw_text_panel(
                frame,
                body,
                " Intégrations & Dépendances ",
                integration_lines(ws),
                true,
                caps,
            ),
        }
    }

    draw_hints_bar(
        frame,
        hints,
        "h/l: panneau · j/k: naviguer · r: ListWorktrees · d: diff · x: RetireWorktree · i: détail",
        caps,
    );
}

fn integration_lines(ws: &WorkspacesState) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if let Some(wt) = ws.worktrees.get(ws.selected_worktree) {
        lines.push(Line::from(format!(
            "Worktree : {} ({})",
            wt.worktree_id, wt.branch
        )));
        lines.push(Line::from(format!("Chemin : {}", wt.path)));
        lines.push(Line::from(format!(
            "État : dirty={} · active_process={} · rev {}",
            wt.dirty,
            wt.active_process,
            wt.revision.as_u64()
        )));
    }
    if let Some(int) = &ws.integration {
        lines.push(Line::from(format!(
            "Intégration {} : {}",
            int.integration_id, int.status
        )));
        if int.status == "blocked_target_checkout" {
            lines.push(Line::from("[BLOQUE] Cible checkout protégée (Q-10)"));
            if let Some(branch) = &int.managed_target_branch {
                lines.push(Line::from(format!("Branche gérée proposée : {branch}")));
            }
            if let Some(instr) = &int.release_instructions {
                lines.push(Line::from(format!("Libération manuelle : {instr}")));
            }
        }
    } else {
        lines.push(Line::from("Intégration : aucune lecture en cours"));
    }
    if let Some(tracked) = &ws.tracked_command {
        lines.push(Line::from(tracked.status_line()));
    }
    lines.push(Line::from(format!(
        "Dépendances : {}",
        ws.dependencies.len()
    )));
    for dep in ws.dependencies.iter().take(4) {
        lines.push(Line::from(format!("  - {dep}")));
    }
    lines
}

/// Lignes de `Workspaces` en mode lecture linéaire accessible.
pub(crate) fn linear_lines(state: &TuiState) -> Vec<Line<'static>> {
    let ws = &state.spaces.workspaces;
    let mut lines = vec![
        Line::from(format!("État Workspaces : {}", ws.load_state.summary())),
        Line::from(format!("Worktrees lus : {}", ws.worktrees.len())),
    ];
    for (idx, wt) in ws.worktrees.iter().enumerate() {
        let mark = if idx == ws.selected_worktree {
            "> "
        } else {
            "  "
        };
        lines.push(Line::from(format!(
            "{mark}{} ({}) dirty={} active={}",
            wt.worktree_id, wt.branch, wt.dirty, wt.active_process
        )));
    }
    lines.push(Line::from(format!(
        "Lignes de diff chargées : {}",
        ws.diff_lines.len()
    )));
    lines.extend(integration_lines(ws));
    lines
}

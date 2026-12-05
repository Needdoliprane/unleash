// SPDX-License-Identifier: Apache-2.0
//! Espace `Workspaces` (`PAR-WORKSPACES-01..05`) : dépôts Git, worktrees gérés, diffs paginés,
//! dépendances et intégrations (`PrepareIntegration`, `RetireWorktree`) avec détection explicite
//! de cible checkout (`blocked_target_checkout`) et propreté trivalente (`Clean`/`Dirty`/`Unknown`).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;
use serde_json::{Map, Value, json};
use unleash_domain::{ProjectId, Revision};
use unleash_protocol::OperationName;

use crate::backend::BackendUpdate;
use crate::sanitize::sanitize_single_line;
use crate::spaces::theme::{
    ConfirmStep, PendingConfirmation, SelectableList, SpaceLoadState, TrackedMutation,
    ascii_fold_opt, draw_hints_bar, draw_selectable_list, draw_space_header_bar, draw_text_panel,
    format_ipc_error, move_index, request_query, resolve_aggregate_id, restore_selection_by_id,
    split_space_frame, split_wide_columns, step_confirmation, step_list_navigation, visible_slice,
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

/// État observé de propreté d'un worktree (`INV-026`, `WorktreeDirty`) : `Unknown` ne devient
/// JAMAIS `Clean` / `[propre]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorktreeCleanliness {
    /// Aucun changement observé.
    Clean,
    /// Modifications locales ou fichiers non suivis observés.
    Dirty,
    /// Observation incertaine ou absente.
    #[default]
    Unknown,
}

impl WorktreeCleanliness {
    fn from_value(val: Option<&Value>) -> Self {
        match val {
            Some(Value::String(s)) if s == "clean" => Self::Clean,
            Some(Value::String(s)) if s == "dirty" => Self::Dirty,
            Some(Value::Bool(false)) => Self::Clean,
            Some(Value::Bool(true)) => Self::Dirty,
            _ => Self::Unknown,
        }
    }

    const fn badge_for(self, ascii: bool) -> &'static str {
        match (self, ascii) {
            (Self::Clean, _) => "[propre]",
            (Self::Dirty, _) => "[dirty]",
            (Self::Unknown, false) => "[état dirty inconnu]",
            (Self::Unknown, true) => "[etat dirty inconnu]",
        }
    }

    const fn wire_label(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::Dirty => "dirty",
            Self::Unknown => "unknown",
        }
    }
}

/// Worktree Git projeté depuis `ListWorktrees` (`WorktreeItem`) / `GetWorktree`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeEntry {
    /// Identifiant du worktree (ou chemin local si non nommé).
    pub worktree_id: String,
    /// Identité de l’espace connue via `ListWorkspaces`, distincte du registre Git.
    pub workspace_id: Option<String>,
    /// Type d’espace déclaré (directory ou `git_worktree`), sans inférence de propreté.
    pub workspace_kind: Option<String>,
    /// Branche associée (`branch_ref` complet ou court).
    pub branch: String,
    /// Chemin local affiché (assaini).
    pub path: String,
    /// État de propreté strict à 3 valeurs (`clean`, `dirty`, `unknown`).
    pub dirty: WorktreeCleanliness,
    /// Empreinte `HEAD` observée (`(format, hex)`).
    pub head_oid: Option<(String, String)>,
    /// Propriété observée (`managed`, `external`, `unknown`).
    pub ownership: String,
    /// Opérations Git en cours observées (`rebase`, `merge`, `bisect`, `cherry_pick`).
    pub operations: Vec<String>,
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
    /// Identifiant du dépôt Git sélectionné (`repo_id` exigé par `ListWorktrees`).
    pub repo_id: Option<String>,
    /// Dépôts rattachés découverts sur le projet actif.
    pub repositories: Vec<String>,
    /// Statut de couverture retourné par `ListWorktrees` (`complete` / `incomplete`).
    pub coverage_status: Option<String>,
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
    /// Demande de confirmation explicite en attente (`RetireWorktree`, `PrepareIntegration`).
    pub pending_confirm: Option<PendingConfirmation>,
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
        if !matches!(
            step_confirmation(
                &mut state.spaces.workspaces.pending_confirm,
                key,
                &state.connection,
                state.authority_generation,
                &mut state.spaces.workspaces.tracked_command,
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
        let ws = &mut state.spaces.workspaces;
        if handle_workspaces_nav_key(ws, key.code) {
            return KeyFlow::Handled;
        }
        match key.code {
            KeyCode::Char('r') => {
                refresh_workspaces(state, transport);
                KeyFlow::Handled
            }
            KeyCode::Char('a') => {
                let project = state.spaces.overview.selected_project;
                if project.is_some() {
                    state.command_drawer =
                        crate::spaces::command_form::CommandFormState::open_operation(
                            state,
                            OperationName::ReviseProject,
                        );
                    let _ =
                        request_query(transport, OperationName::GetProject, project, Map::new());
                    if let Some(drawer) = &mut state.command_drawer
                        && let Some(index) = drawer
                            .fields
                            .iter()
                            .position(|f| f.key == "adopt_workspace_path")
                    {
                        drawer.focused_field = index;
                    }
                    state.status_line = String::from(
                        "Ajouter un espace : renseigner le chemin local dans la définition du projet",
                    );
                } else {
                    state.status_line = String::from("Choisir un projet avant d’ajouter un espace");
                }
                KeyFlow::Handled
            }
            KeyCode::Char('d') => {
                request_workspace_diff(state, transport);
                KeyFlow::Handled
            }
            KeyCode::Char('x') => {
                queue_retire_worktree(state);
                KeyFlow::Handled
            }
            KeyCode::Char('m') => {
                queue_prepare_integration(state);
                KeyFlow::Handled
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
            OperationName::GetProject => {
                self.ingest_repositories(result.get("repositories"));
                None
            }
            OperationName::ListProjects => {
                if let Some(projects) = result.get("projects").and_then(Value::as_array) {
                    for p in projects {
                        self.ingest_repositories(p.get("repositories"));
                    }
                }
                None
            }
            OperationName::ListWorktrees | OperationName::ListWorkspaces => {
                self.project_worktrees_list(result, operation == OperationName::ListWorkspaces);
                None
            }
            OperationName::GetWorkspaceDiff => {
                let lines = result
                    .get("lines")
                    .or_else(|| result.get("items"))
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
                self.load_state = self.compute_load_state();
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
                self.load_state = self.compute_load_state();
                None
            }
            OperationName::ListDependencies => {
                if let Some(arr) = result
                    .get("dependencies")
                    .or_else(|| result.get("items"))
                    .and_then(Value::as_array)
                    .or_else(|| result.as_array())
                {
                    self.dependencies = arr
                        .iter()
                        .filter_map(|v| v.get("summary").and_then(Value::as_str))
                        .map(sanitize_single_line)
                        .collect();
                    self.load_state = self.compute_load_state();
                }
                None
            }
            _ => None,
        }
    }

    fn compute_load_state(&self) -> SpaceLoadState {
        if self.worktrees.is_empty()
            && self.diff_lines.is_empty()
            && self.integration.is_none()
            && self.dependencies.is_empty()
        {
            SpaceLoadState::Empty
        } else {
            SpaceLoadState::Ready
        }
    }

    fn project_worktrees_list(&mut self, result: &Value, workspace_projection: bool) {
        if let Some(repo) = result.get("repo_id").and_then(Value::as_str) {
            self.repo_id = Some(sanitize_single_line(repo));
        }
        self.coverage_status = result
            .pointer("/coverage/status")
            .and_then(Value::as_str)
            .map(sanitize_single_line);
        let items = result
            .get("items")
            .and_then(Value::as_array)
            .or_else(|| result.as_array());
        if let Some(arr) = items {
            let previous_id = self
                .worktrees
                .get(self.selected_worktree)
                .map(|w| w.worktree_id.clone());
            let previous = std::mem::take(&mut self.worktrees);
            self.worktrees = arr
                .iter()
                .enumerate()
                .map(|(i, item)| {
                    let mut row = parse_worktree_item(i, item);
                    if !workspace_projection
                        && let Some(old) = previous
                            .iter()
                            .find(|old| old.worktree_id == row.worktree_id)
                    {
                        row.workspace_id.clone_from(&old.workspace_id);
                        row.workspace_kind.clone_from(&old.workspace_kind);
                    }
                    row
                })
                .collect();
            for old in previous {
                let keep = if workspace_projection {
                    old.workspace_id.is_none()
                } else {
                    old.workspace_kind.as_deref() == Some("directory")
                };
                if keep
                    && !self
                        .worktrees
                        .iter()
                        .any(|row| row.worktree_id == old.worktree_id)
                {
                    self.worktrees.push(old);
                }
            }
            restore_selection_by_id(
                &self.worktrees,
                previous_id.as_deref(),
                &mut self.selected_worktree,
                |w| w.worktree_id.as_str(),
            );
            self.load_state = self.compute_load_state();
        }
    }

    fn ingest_repositories(&mut self, value: Option<&Value>) {
        let Some(arr) = value.and_then(Value::as_array) else {
            return;
        };
        for repo in arr {
            if let Some(id) = repo.get("repo_id").and_then(Value::as_str) {
                let clean = sanitize_single_line(id);
                if !self.repositories.contains(&clean) {
                    self.repositories.push(clean.clone());
                }
                if self.repo_id.is_none() {
                    self.repo_id = Some(clean);
                }
            }
        }
    }
}

fn parse_worktree_item(idx: usize, item: &Value) -> WorktreeEntry {
    let path = item
        .get("path")
        .or_else(|| item.get("root_path"))
        .and_then(Value::as_str)
        .map_or_else(|| String::from("."), sanitize_single_line);
    let worktree_id = item
        .get("worktree_id")
        .and_then(Value::as_str)
        .or_else(|| item.get("workspace_id").and_then(Value::as_str))
        .map_or_else(
            || {
                path.rsplit('/')
                    .next()
                    .filter(|s| !s.is_empty())
                    .map_or_else(|| format!("wt-{idx}"), sanitize_single_line)
            },
            sanitize_single_line,
        );
    let branch = item
        .get("branch_ref")
        .or_else(|| item.get("branch"))
        .and_then(Value::as_str)
        .map_or_else(
            || String::from("Branche non observée"),
            sanitize_single_line,
        );
    let head_oid = item.get("head_oid").and_then(|v| {
        let fmt = v.get("format").and_then(Value::as_str)?;
        let hex = v.get("hex").and_then(Value::as_str)?;
        Some((sanitize_single_line(fmt), sanitize_single_line(hex)))
    });
    let operations: Vec<String> = item
        .get("operations")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(sanitize_single_line)
                .collect()
        })
        .unwrap_or_default();
    let ownership = item
        .get("ownership")
        .and_then(Value::as_str)
        .map_or_else(|| String::from("unknown"), sanitize_single_line);
    WorktreeEntry {
        worktree_id,
        workspace_id: item
            .get("workspace_id")
            .and_then(Value::as_str)
            .map(sanitize_single_line),
        workspace_kind: item
            .get("kind")
            .and_then(Value::as_str)
            .map(sanitize_single_line),
        branch,
        path,
        dirty: WorktreeCleanliness::from_value(item.get("dirty")),
        head_oid,
        ownership,
        operations,
        active_process: item
            .get("active_process")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        revision: Revision::new(item.get("revision").and_then(Value::as_u64).unwrap_or(0)),
    }
}

fn refresh_workspaces(state: &mut TuiState, transport: Transport<'_>) {
    let project_id = state.spaces.overview.selected_project;
    let _ = request_query(
        transport,
        OperationName::ListWorkspaces,
        project_id,
        Map::new(),
    );
    let Some(repo_id) = state.spaces.workspaces.repo_id.clone() else {
        if let Some(pid) = project_id {
            let _ = request_query(transport, OperationName::GetProject, Some(pid), Map::new());
            state.status_line =
                String::from("Workspaces : lecture GetProject pour résoudre repo_id...");
        } else {
            state.status_line =
                String::from("Workspaces : aucun projet/dépôt sélectionné pour ListWorktrees");
        }
        return;
    };
    let mut payload = Map::new();
    payload.insert(String::from("repo_id"), Value::String(repo_id));
    let sent = request_query(transport, OperationName::ListWorktrees, project_id, payload);
    let _ = request_query(
        transport,
        OperationName::ListDependencies,
        project_id,
        Map::new(),
    );
    if sent {
        state.spaces.workspaces.load_state = SpaceLoadState::Loading;
        state.status_line = String::from("Workspaces : lecture ListWorktrees...");
    } else {
        state.status_line = String::from("Transport indisponible : lecture Workspaces non émise");
    }
}

fn queue_retire_worktree(state: &mut TuiState) {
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
    if wt.workspace_kind.as_deref() == Some("directory") {
        state.status_line = String::from("Cet espace local ne désigne aucune copie Git à retirer");
        return;
    }
    let mut payload = Map::new();
    payload.insert(
        String::from("worktree_id"),
        Value::String(wt.worktree_id.clone()),
    );
    payload.insert(String::from("path"), Value::String(wt.path));
    let project_id: Option<ProjectId> = state.spaces.overview.selected_project;
    let aggregate_id = resolve_aggregate_id(Some(&wt.worktree_id), project_id);
    let confirm = PendingConfirmation::new(
        OperationName::RetireWorktree,
        wt.worktree_id,
        "Retirer le worktree géré (refusé si dirty, non publié ou processus actif)",
        project_id,
        aggregate_id,
        wt.revision,
        payload,
    );
    state.status_line = confirm.banner_line();
    state.spaces.workspaces.pending_confirm = Some(confirm);
}

fn queue_prepare_integration(state: &mut TuiState) {
    let Some(repo_id) = state.spaces.workspaces.repo_id.clone() else {
        state.status_line = String::from("PrepareIntegration requiert un repo_id sélectionné");
        return;
    };
    let Some(mission_id) = state.spaces.overview.selected_mission else {
        state.status_line = String::from("PrepareIntegration requiert une mission sélectionnée");
        return;
    };
    let Some(wt) = state
        .spaces
        .workspaces
        .worktrees
        .get(state.spaces.workspaces.selected_worktree)
        .cloned()
    else {
        state.status_line = String::from("PrepareIntegration requiert un worktree sélectionné");
        return;
    };
    let Some((fmt, hex)) = wt.head_oid else {
        state.status_line =
            String::from("PrepareIntegration requiert un head_oid observé sur le worktree");
        return;
    };
    let target_ref = if wt.branch.starts_with("refs/heads/") {
        wt.branch.clone()
    } else {
        format!("refs/heads/{}", wt.branch)
    };
    let run_id = crate::backend::fresh_uuid();
    let mut payload = Map::new();
    payload.insert(String::from("repo_id"), Value::String(repo_id));
    payload.insert(
        String::from("mission_id"),
        Value::String(mission_id.to_string()),
    );
    payload.insert(
        String::from("source_oid"),
        json!({ "format": fmt, "hex": hex }),
    );
    payload.insert(
        String::from("target_ref"),
        Value::String(target_ref.clone()),
    );
    payload.insert(
        String::from("expected_target_oid"),
        json!({ "format": fmt, "hex": hex }),
    );
    payload.insert(
        String::from("strategy"),
        Value::String(String::from("ff_only")),
    );
    payload.insert(
        String::from("workflow_run_id"),
        Value::String(run_id.to_string()),
    );
    payload.insert(
        String::from("policy_version"),
        Value::String(String::from("unleash.security.v1")),
    );
    payload.insert(
        String::from("required_validation_ids"),
        Value::Array(Vec::new()),
    );

    let project_id = state.spaces.overview.selected_project;
    let confirm = PendingConfirmation::new(
        OperationName::PrepareIntegration,
        format!("{} -> {target_ref}", wt.worktree_id),
        "Préparer le candidat d'intégration sans modifier le checkout humain",
        project_id,
        mission_id.as_uuid(),
        wt.revision,
        payload,
    );
    state.status_line = confirm.banner_line();
    state.spaces.workspaces.pending_confirm = Some(confirm);
}

fn handle_workspaces_nav_key(ws: &mut WorkspacesState, code: KeyCode) -> bool {
    match code {
        KeyCode::Right | KeyCode::Char('l') | KeyCode::Tab => {
            ws.pane = ws.pane.next();
            true
        }
        KeyCode::Left | KeyCode::Char('h') | KeyCode::BackTab => {
            ws.pane = ws.pane.prev();
            true
        }
        KeyCode::Down | KeyCode::Char('j') => {
            move_workspaces_selection(ws, true);
            true
        }
        KeyCode::Up | KeyCode::Char('k') => {
            move_workspaces_selection(ws, false);
            true
        }
        KeyCode::Home | KeyCode::End | KeyCode::PageUp | KeyCode::PageDown => {
            match ws.pane {
                WorkspacesPane::Worktrees => {
                    let _ =
                        step_list_navigation(&mut ws.selected_worktree, ws.worktrees.len(), code);
                }
                WorkspacesPane::Diff => {
                    let _ = step_list_navigation(&mut ws.diff_scroll, ws.diff_lines.len(), code);
                }
                WorkspacesPane::Integrations => {}
            }
            true
        }
        _ => false,
    }
}

fn move_workspaces_selection(ws: &mut WorkspacesState, forward: bool) {
    match ws.pane {
        WorkspacesPane::Worktrees => {
            move_index(&mut ws.selected_worktree, ws.worktrees.len(), forward);
        }
        WorkspacesPane::Diff => {
            move_index(&mut ws.diff_scroll, ws.diff_lines.len(), forward);
        }
        WorkspacesPane::Integrations => {}
    }
}

fn request_workspace_diff(state: &mut TuiState, transport: Transport<'_>) {
    let project_id = state.spaces.overview.selected_project;
    let selected = state
        .spaces
        .workspaces
        .worktrees
        .get(state.spaces.workspaces.selected_worktree);
    if selected.is_some_and(|row| row.workspace_kind.as_deref() == Some("directory")) {
        state.status_line = String::from("Choisir une copie Git pour consulter un diff");
        return;
    }
    let Some(repo_id) = &state.spaces.workspaces.repo_id else {
        state.status_line = String::from("Déclarer un dépôt pour consulter ses différences Git");
        return;
    };
    let mut payload = Map::from_iter([("repo_id".into(), Value::String(repo_id.clone()))]);
    if let Some(row) = selected {
        payload.insert("worktree_id".into(), Value::String(row.worktree_id.clone()));
    }
    if request_query(
        transport,
        OperationName::GetWorkspaceDiff,
        project_id,
        payload,
    ) {
        state.spaces.workspaces.pane = WorkspacesPane::Diff;
        state.status_line = String::from("Lecture du diff de la copie Git sélectionnée");
    } else {
        state.status_line = String::from("Transport indisponible : diff non demandé");
    }
}

fn worktree_rows(ws: &WorkspacesState, ascii: bool) -> Vec<String> {
    let sep = if ascii { "|" } else { "·" };
    ws.worktrees
        .iter()
        .map(|wt| {
            let mut tags = Vec::new();
            if wt.active_process {
                tags.push(String::from("[active_process]"));
            }
            if !wt.operations.is_empty() {
                tags.push(format!("[ops:{}]", wt.operations.join(",")));
            }
            let suffix = if tags.is_empty() {
                String::new()
            } else {
                format!(" {}", tags.join(" "))
            };
            let branch = if wt.branch == "HEAD détaché" {
                ascii_fold_opt(ascii, &wt.branch)
            } else {
                wt.branch.clone()
            };
            format!(
                "{} {} {sep} {branch} ({}){suffix}",
                wt.worktree_id,
                wt.dirty.badge_for(ascii),
                wt.ownership,
            )
        })
        .collect()
}

fn diff_panel_lines(ws: &WorkspacesState, ascii: bool) -> Vec<Line<'static>> {
    if ws.diff_lines.is_empty() {
        return vec![Line::from(ascii_fold_opt(
            ascii,
            "Aucun diff chargé (d: GetWorkspaceDiff)",
        ))];
    }
    visible_slice(&ws.diff_lines, ws.diff_scroll, 30)
        .map(|(i, l)| Line::from(format!("{:>4} | {l}", i + 1)))
        .collect()
}

pub(crate) fn draw(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let Some((hdr, body, hints)) = split_space_frame(area) else {
        return;
    };
    let ws = &state.spaces.workspaces;
    let caps = &state.capabilities;

    draw_space_header_bar(
        frame,
        hdr,
        "Workspaces",
        "Git, Worktrees, Diffs & Intégrations",
        &ws.load_state,
        caps,
    );

    let wt_rows = worktree_rows(ws, caps.ascii_only);
    let diff_lines = diff_panel_lines(ws, caps.ascii_only);
    if area.width >= 100 {
        draw_wide(frame, body, state, &wt_rows, diff_lines);
    } else {
        draw_narrow(frame, body, state, &wt_rows, diff_lines);
    }

    draw_hints_bar(
        frame,
        hints,
        "h/l/Tab: panneau · j/k: naviguer · r: ListWorktrees · d: diff · m: PrepareIntegration · x: RetireWorktree",
        caps,
    );
}

fn draw_wide(
    frame: &mut Frame<'_>,
    body: Rect,
    state: &TuiState,
    wt_rows: &[String],
    diff_lines: Vec<Line<'static>>,
) {
    let ws = &state.spaces.workspaces;
    let caps = &state.capabilities;
    let (left, center, right) =
        split_wide_columns(body, state.inspector_open, (34, 38, 28), (48, 52));
    if let Some(area) = left {
        draw_selectable_list(
            frame,
            area,
            &SelectableList {
                title: " Worktrees gérés ",
                rows: wt_rows,
                selected: ws.selected_worktree,
                focused: ws.pane == WorkspacesPane::Worktrees,
                empty_label: "Aucun worktree (normal si mission sans dépôt Git)",
            },
            caps,
        );
    }
    if let Some(area) = center {
        draw_text_panel(
            frame,
            area,
            " Diff & Snapshots ",
            diff_lines,
            ws.pane == WorkspacesPane::Diff,
            caps,
        );
    }
    if let Some(area) = right {
        draw_text_panel(
            frame,
            area,
            " Intégrations & Dépendances ",
            integration_lines(ws, caps.ascii_only),
            ws.pane == WorkspacesPane::Integrations,
            caps,
        );
    }
}

fn draw_narrow(
    frame: &mut Frame<'_>,
    body: Rect,
    state: &TuiState,
    wt_rows: &[String],
    diff_lines: Vec<Line<'static>>,
) {
    let ws = &state.spaces.workspaces;
    let caps = &state.capabilities;
    match ws.pane {
        WorkspacesPane::Worktrees => draw_selectable_list(
            frame,
            body,
            &SelectableList {
                title: " Worktrees gérés ",
                rows: wt_rows,
                selected: ws.selected_worktree,
                focused: true,
                empty_label: "Aucun worktree (normal si mission sans dépôt Git)",
            },
            caps,
        ),
        WorkspacesPane::Diff => {
            draw_text_panel(frame, body, " Diff & Snapshots ", diff_lines, true, caps);
        }
        WorkspacesPane::Integrations => draw_text_panel(
            frame,
            body,
            " Intégrations & Dépendances ",
            integration_lines(ws, caps.ascii_only),
            true,
            caps,
        ),
    }
}

fn integration_lines(ws: &WorkspacesState, ascii: bool) -> Vec<Line<'static>> {
    let sep = if ascii { "|" } else { "·" };
    let repo_lbl = ascii_fold_opt(ascii, "Dépôt");
    let not_sel = ascii_fold_opt(ascii, "non sélectionné");
    let mut lines = vec![Line::from(format!(
        "{repo_lbl} : {} | Couverture : {}",
        ws.repo_id.as_deref().unwrap_or(&not_sel),
        ws.coverage_status.as_deref().unwrap_or("non lue")
    ))];
    if let Some(wt) = ws.worktrees.get(ws.selected_worktree) {
        lines.push(Line::from(format!(
            "Worktree : {} ({})",
            wt.worktree_id, wt.branch
        )));
        lines.push(Line::from(format!("Chemin : {}", wt.path)));
        let etat_lbl = ascii_fold_opt(ascii, "État");
        lines.push(Line::from(format!(
            "{etat_lbl} : dirty={} ({}) {sep} ownership={} {sep} rev {}",
            wt.dirty.wire_label(),
            wt.dirty.badge_for(ascii),
            wt.ownership,
            wt.revision.as_u64()
        )));
    }
    if let Some(int) = &ws.integration {
        let int_lbl = ascii_fold_opt(ascii, "Intégration");
        lines.push(Line::from(format!(
            "{int_lbl} {} : {}",
            int.integration_id, int.status
        )));
        if int.status == "blocked_target_checkout" {
            lines.push(Line::from(ascii_fold_opt(
                ascii,
                "[BLOQUE] Cible checkout protégée (Q-10)",
            )));
            if let Some(branch) = &int.managed_target_branch {
                let br_lbl = ascii_fold_opt(ascii, "Branche gérée proposée");
                lines.push(Line::from(format!("{br_lbl} : {branch}")));
            }
            if let Some(instr) = &int.release_instructions {
                let lib_lbl = ascii_fold_opt(ascii, "Libération manuelle");
                lines.push(Line::from(format!("{lib_lbl} : {instr}")));
            }
        }
    } else {
        lines.push(Line::from(ascii_fold_opt(
            ascii,
            "Intégration : aucune lecture en cours",
        )));
    }
    if let Some(confirm) = &ws.pending_confirm {
        lines.push(Line::from(confirm.banner_line_for(ascii)));
    }
    if let Some(tracked) = &ws.tracked_command {
        lines.push(Line::from(tracked.status_line_for(ascii)));
    }
    let dep_lbl = ascii_fold_opt(ascii, "Dépendances");
    lines.push(Line::from(format!("{dep_lbl} : {}", ws.dependencies.len())));
    for dep in ws.dependencies.iter().take(4) {
        lines.push(Line::from(format!("  - {dep}")));
    }
    lines
}

/// Lignes de `Workspaces` en mode lecture linéaire accessible.
pub(crate) fn linear_lines(state: &TuiState) -> Vec<Line<'static>> {
    let ws = &state.spaces.workspaces;
    let ascii = state.capabilities.ascii_only;
    let etat_lbl = ascii_fold_opt(ascii, "État Workspaces");
    let mut lines = vec![
        Line::from(format!("{etat_lbl} : {}", ws.load_state.summary_for(ascii))),
        Line::from(format!("Worktrees lus : {}", ws.worktrees.len())),
    ];
    for (idx, wt) in ws.worktrees.iter().enumerate() {
        let mark = if idx == ws.selected_worktree {
            "> "
        } else {
            "  "
        };
        lines.push(Line::from(format!(
            "{mark}{} ({}) {} ownership={} active={}",
            wt.worktree_id,
            wt.branch,
            wt.dirty.badge_for(ascii),
            wt.ownership,
            wt.active_process
        )));
    }
    lines.push(Line::from(format!(
        "Extrait diff ({} lignes) :",
        ws.diff_lines.len()
    )));
    for (i, line) in visible_slice(&ws.diff_lines, ws.diff_scroll, 8) {
        lines.push(Line::from(format!(
            "  {:>4} | {}",
            i + 1,
            sanitize_single_line(line)
        )));
    }
    lines.extend(integration_lines(ws, ascii));
    lines
}

#[cfg(test)]
mod v2_tests {
    use super::*;
    use crate::terminal::TerminalCapabilities;
    use serde_json::json;

    #[test]
    fn t_v2_directory_workspace_retains_identity_without_becoming_a_git_worktree() {
        let mut state = TuiState::new(TerminalCapabilities::default());
        state.spaces.workspaces.project_worktrees_list(&json!({"items":[{
            "workspace_id":"workspace-v2","worktree_id":null,"kind":"directory","root_path":"/fixture/project","revision":2
        }]}),true);
        let row = state.spaces.workspaces.worktrees.first().unwrap();
        assert_eq!(row.workspace_id.as_deref(), Some("workspace-v2"));
        assert_eq!(row.path, "/fixture/project");
        assert_eq!(row.workspace_kind.as_deref(), Some("directory"));
        assert_eq!(row.dirty, WorktreeCleanliness::Unknown);
        queue_retire_worktree(&mut state);
        assert!(state.spaces.workspaces.pending_confirm.is_none());
        assert!(state.status_line.contains("aucune copie Git"));
        state
            .spaces
            .workspaces
            .project_worktrees_list(&json!({"items":[]}), false);
        assert_eq!(
            state.spaces.workspaces.worktrees.len(),
            1,
            "Git refresh preserves independent directory roots"
        );
        state
            .spaces
            .workspaces
            .project_worktrees_list(&json!({"items":[]}), true);
        assert!(state.spaces.workspaces.worktrees.is_empty());
    }
}

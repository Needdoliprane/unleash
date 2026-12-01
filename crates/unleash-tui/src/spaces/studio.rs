// SPDX-License-Identifier: Apache-2.0
//! Espace `Skills Studio` (`Space::Skills`, `PAR-SKILLS-01..05`) : registre versionné
//! `Skills` / `Rôles` / `Contrats` (`Draft`, `Validated`, `Published`, `Deprecated`, `Revoked`),
//! éditeur/inspecteur inline borné (`TuiEditor`) et opérations de cycle de vie sans dépendance GUI.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::text::Line;
use serde_json::{Map, Value};
use unleash_domain::{ProjectId, Revision};
use unleash_protocol::OperationName;
use uuid::Uuid;

use crate::backend::BackendUpdate;
use crate::editor::TuiEditor;
use crate::sanitize::sanitize_single_line;
use crate::spaces::theme::{
    DispatchAttempt, SpaceLoadState, TrackedMutation, dispatch_tracked_command, draw_hints_bar,
    draw_selectable_list, draw_space_header_bar, draw_text_panel, format_ipc_error, move_index,
    request_query,
};
use crate::spaces::{KeyFlow, Transport};
use crate::state::{FocusPane, InputMode, TuiState};

/// Panneau actif dans `Skills Studio`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StudioPane {
    /// Catalogue versionné `Skills` & `Rôles`.
    #[default]
    Registry,
    /// Éditeur inline borné (`TuiEditor`).
    Editor,
    /// Contrats, évaluations, usages et diff.
    ContractsAndDiff,
}

impl StudioPane {
    const fn next(self) -> Self {
        match self {
            Self::Registry => Self::Editor,
            Self::Editor => Self::ContractsAndDiff,
            Self::ContractsAndDiff => Self::Registry,
        }
    }

    const fn prev(self) -> Self {
        match self {
            Self::Registry => Self::ContractsAndDiff,
            Self::Editor => Self::Registry,
            Self::ContractsAndDiff => Self::Editor,
        }
    }
}

/// Nature d'artefact dans le Studio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactKind {
    /// Skill réutilisable.
    Skill,
    /// Rôle composé de skills versionnés.
    Role,
}

impl ArtifactKind {
    const fn label(self) -> &'static str {
        match self {
            Self::Skill => "Skill",
            Self::Role => "Rôle",
        }
    }
}

/// Statut de version d'un `Skill` ou `Rôle` (`PAR-SKILLS-01..05`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionLifecycle {
    /// Brouillon modifiable (jamais exécutable avant validation/publication).
    Draft,
    /// Contrats et syntaxe validés.
    Validated,
    /// Version publiée immuable.
    Published,
    /// Version dépréciée (usages historiques conservés).
    Deprecated,
    /// Version révoquée.
    Revoked,
}

impl VersionLifecycle {
    /// Badge textuel explicite (jamais uniquement chromatique).
    #[must_use]
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Draft => "[BROUILLON]",
            Self::Validated => "[VALIDE]",
            Self::Published => "[PUBLIE]",
            Self::Deprecated => "[DEPRECIE]",
            Self::Revoked => "[REVOQUE]",
        }
    }

    fn from_wire(raw: &str) -> Self {
        match raw {
            "validated" => Self::Validated,
            "published" => Self::Published,
            "deprecated" => Self::Deprecated,
            "revoked" => Self::Revoked,
            _ => Self::Draft,
        }
    }
}

/// Entrée versionnée du registre `Skills Studio`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StudioEntry {
    /// `Skill` ou `Rôle`.
    pub kind: ArtifactKind,
    /// Identifiant de l'artefact.
    pub id: String,
    /// Version exacte (`1`, `v2`, etc.).
    pub version: String,
    /// Espace de nom (`global`, `project`, `repository`).
    pub namespace: String,
    /// Statut de cycle de vie.
    pub lifecycle: VersionLifecycle,
    /// Révision de l'agrégat pour mutations concurrentes.
    pub revision: Revision,
    /// Résumé des contrats et permissions.
    pub contracts_summary: String,
    /// Dernier résultat d'évaluation / usage.
    pub evaluation_summary: String,
    /// Contenu textuel source (éditable dans `TuiEditor`).
    pub draft_content: String,
}

/// Action de cycle de vie demandée dans `Studio`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StudioLifecycleAction {
    /// `ValidateSkill` / `ValidateRole`.
    Validate,
    /// `PublishSkillVersion` / `PublishRoleVersion`.
    Publish,
    /// `DeprecateSkillVersion` / `DeprecateRoleVersion`.
    Deprecate,
    /// `RevokeSkillVersion` / `RevokeRoleVersion`.
    Revoke,
}

impl StudioLifecycleAction {
    const fn operation(self, kind: ArtifactKind) -> OperationName {
        match (self, kind) {
            (Self::Validate, ArtifactKind::Skill) => OperationName::ValidateSkill,
            (Self::Validate, ArtifactKind::Role) => OperationName::ValidateRole,
            (Self::Publish, ArtifactKind::Skill) => OperationName::PublishSkillVersion,
            (Self::Publish, ArtifactKind::Role) => OperationName::PublishRoleVersion,
            (Self::Deprecate, ArtifactKind::Skill) => OperationName::DeprecateSkillVersion,
            (Self::Deprecate, ArtifactKind::Role) => OperationName::DeprecateRoleVersion,
            (Self::Revoke, ArtifactKind::Skill) => OperationName::RevokeSkillVersion,
            (Self::Revoke, ArtifactKind::Role) => OperationName::RevokeRoleVersion,
        }
    }

    const fn requires_confirm(self) -> bool {
        matches!(self, Self::Publish | Self::Deprecate | Self::Revoke)
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Validate => "valider",
            Self::Publish => "publier",
            Self::Deprecate => "déprécier",
            Self::Revoke => "révoquer",
        }
    }
}

/// État complet de l'espace `Skills Studio`.
#[derive(Debug, Default)]
pub struct StudioState {
    /// État de projection.
    pub load_state: SpaceLoadState,
    /// Panneau focalisé.
    pub pane: StudioPane,
    /// Catalogue unifié `Skills` + `Rôles`.
    pub entries: Vec<StudioEntry>,
    /// Sélection dans `entries`.
    pub selected: usize,
    /// Lignes de diff ou diagnostics de contrat (`GetVersionDiff`).
    pub diff_lines: Vec<String>,
    /// Confirmation en attente (`Publish` / `Deprecate` / `Revoke`).
    pub pending_confirm: Option<(StudioLifecycleAction, String)>,
    /// Dernière commande suivie.
    pub tracked_command: Option<TrackedMutation>,
}

impl StudioState {
    /// Gère les touches propres à `Skills Studio`.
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
        let studio = &mut state.spaces.studio;
        match key.code {
            KeyCode::Right | KeyCode::Char('l') => {
                studio.pane = studio.pane.next();
                KeyFlow::Handled
            }
            KeyCode::Left | KeyCode::Char('h') => {
                studio.pane = studio.pane.prev();
                KeyFlow::Handled
            }
            KeyCode::Down | KeyCode::Char('j') => {
                move_index(&mut studio.selected, studio.entries.len(), true);
                KeyFlow::Handled
            }
            KeyCode::Up | KeyCode::Char('k') => {
                move_index(&mut studio.selected, studio.entries.len(), false);
                KeyFlow::Handled
            }
            KeyCode::Char('r') => {
                let project_id = state.spaces.overview.selected_project;
                let sent = request_query(
                    transport,
                    OperationName::SearchSkills,
                    project_id,
                    Map::new(),
                );
                let _ = request_query(
                    transport,
                    OperationName::SearchRoles,
                    project_id,
                    Map::new(),
                );
                if sent {
                    state.spaces.studio.load_state = SpaceLoadState::Loading;
                    state.status_line =
                        String::from("Studio : lecture du registre Skills & Rôles…");
                } else {
                    state.status_line =
                        String::from("Transport indisponible : lecture Studio non émise");
                }
                KeyFlow::Handled
            }
            KeyCode::Char('e') => {
                if let Some(entry) = state
                    .spaces
                    .studio
                    .entries
                    .get(state.spaces.studio.selected)
                {
                    state.editor = TuiEditor::new(&entry.draft_content);
                }
                state.spaces.studio.pane = StudioPane::Editor;
                state.focus = FocusPane::Editor;
                state.mode = InputMode::Editing;
                state.status_line = String::from(
                    "Studio : édition inline du brouillon (Esc: retour, brouillon conservé)",
                );
                KeyFlow::Handled
            }
            KeyCode::Char('v') => {
                trigger_lifecycle(state, StudioLifecycleAction::Validate, transport);
                KeyFlow::Handled
            }
            KeyCode::Char('p') => {
                trigger_lifecycle(state, StudioLifecycleAction::Publish, transport);
                KeyFlow::Handled
            }
            KeyCode::Char('d') => {
                trigger_lifecycle(state, StudioLifecycleAction::Deprecate, transport);
                KeyFlow::Handled
            }
            KeyCode::Char('x') => {
                trigger_lifecycle(state, StudioLifecycleAction::Revoke, transport);
                KeyFlow::Handled
            }
            KeyCode::Esc => {
                if state.spaces.studio.pending_confirm.take().is_some() {
                    state.status_line = String::from("Action Studio annulée");
                    return KeyFlow::Handled;
                }
                KeyFlow::Unhandled
            }
            _ => KeyFlow::Unhandled,
        }
    }

    /// Sauvegarde le texte de `TuiEditor` dans le brouillon sélectionné au retour d'édition.
    pub(crate) fn sync_draft_from_editor(&mut self, text: String) {
        if let Some(entry) = self.entries.get_mut(self.selected) {
            entry.draft_content = text;
        }
    }

    /// Projette les réponses backend dans `StudioState`.
    pub(crate) fn apply_update(&mut self, update: &BackendUpdate) -> Option<String> {
        if let Some(tracked) = self.tracked_command.as_mut()
            && tracked.apply_backend_update(update)
        {
            return Some(tracked.status_line());
        }
        match update {
            BackendUpdate::Connected { .. } => {
                if matches!(self.load_state, SpaceLoadState::Disconnected(_)) {
                    self.load_state = if self.entries.is_empty() {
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
                    OperationName::SearchSkills
                        | OperationName::SearchRoles
                        | OperationName::GetSkillVersion
                        | OperationName::GetRoleVersion
                        | OperationName::GetVersionDiff
                ) =>
            {
                let msg = format_ipc_error(error);
                self.load_state = SpaceLoadState::Error(msg.clone());
                Some(format!("Studio ({}) : {msg}", operation.as_str()))
            }
            _ => None,
        }
    }

    fn project_query(&mut self, operation: OperationName, result: &Value) -> Option<String> {
        match operation {
            OperationName::SearchSkills | OperationName::SearchRoles => {
                let kind = if operation == OperationName::SearchSkills {
                    ArtifactKind::Skill
                } else {
                    ArtifactKind::Role
                };
                if let Some(arr) = result
                    .get("items")
                    .and_then(Value::as_array)
                    .or_else(|| result.as_array())
                {
                    self.entries.retain(|e| e.kind != kind);
                    for (i, item) in arr.iter().enumerate() {
                        self.entries.push(parse_studio_entry(kind, i, item));
                    }
                    self.selected = self.selected.min(self.entries.len().saturating_sub(1));
                    self.load_state = if self.entries.is_empty() {
                        SpaceLoadState::Empty
                    } else {
                        SpaceLoadState::Ready
                    };
                }
                None
            }
            OperationName::GetVersionDiff => {
                if let Some(arr) = result.get("lines").and_then(Value::as_array) {
                    self.diff_lines = arr
                        .iter()
                        .filter_map(Value::as_str)
                        .map(sanitize_single_line)
                        .collect();
                    self.load_state = SpaceLoadState::Ready;
                }
                None
            }
            _ => None,
        }
    }
}

fn parse_studio_entry(kind: ArtifactKind, idx: usize, item: &Value) -> StudioEntry {
    let default_id = if kind == ArtifactKind::Skill {
        format!("skill-{idx}")
    } else {
        format!("role-{idx}")
    };
    let id = item
        .get("id")
        .or_else(|| item.get("skill_id"))
        .or_else(|| item.get("role_id"))
        .and_then(Value::as_str)
        .map_or(default_id, sanitize_single_line);
    StudioEntry {
        kind,
        id,
        version: item
            .get("version")
            .and_then(Value::as_str)
            .map_or_else(|| String::from("v1"), sanitize_single_line),
        namespace: item
            .get("namespace")
            .and_then(Value::as_str)
            .map_or_else(|| String::from("project"), sanitize_single_line),
        lifecycle: VersionLifecycle::from_wire(
            item.get("status")
                .and_then(Value::as_str)
                .unwrap_or("draft"),
        ),
        revision: Revision::new(item.get("revision").and_then(Value::as_u64).unwrap_or(0)),
        contracts_summary: item
            .get("contracts")
            .and_then(Value::as_str)
            .map_or_else(|| String::from("contrats standards"), sanitize_single_line),
        evaluation_summary: item
            .get("evaluation")
            .and_then(Value::as_str)
            .map_or_else(|| String::from("non évalué"), sanitize_single_line),
        draft_content: item
            .get("content")
            .and_then(Value::as_str)
            .map_or_else(String::new, str::to_owned),
    }
}

fn trigger_lifecycle(
    state: &mut TuiState,
    action: StudioLifecycleAction,
    transport: Transport<'_>,
) {
    let Some(entry) = state
        .spaces
        .studio
        .entries
        .get(state.spaces.studio.selected)
        .cloned()
    else {
        state.status_line = String::from("Aucun skill ou rôle sélectionné");
        return;
    };
    if action.requires_confirm() {
        let key = (action, entry.id.clone());
        if state.spaces.studio.pending_confirm.as_ref() != Some(&key) {
            state.spaces.studio.pending_confirm = Some(key);
            state.status_line = format!(
                "Confirmation : rappuyer pour {} {} {} (Esc: annuler)",
                action.label(),
                entry.kind.label(),
                entry.id
            );
            return;
        }
        state.spaces.studio.pending_confirm = None;
    }

    let mut payload = Map::new();
    payload.insert(String::from("artifact_id"), Value::String(entry.id.clone()));
    payload.insert(String::from("version"), Value::String(entry.version));
    let project_id: Option<ProjectId> = state.spaces.overview.selected_project;
    let aggregate_id = entry
        .id
        .parse::<Uuid>()
        .unwrap_or_else(|_| project_id.map_or_else(Uuid::nil, ProjectId::as_uuid));
    match dispatch_tracked_command(
        &state.connection,
        state.authority_generation,
        state.spaces.studio.tracked_command.as_ref(),
        transport,
        action.operation(entry.kind),
        entry.id,
        project_id,
        aggregate_id,
        entry.revision,
        payload,
    ) {
        DispatchAttempt::Sent(tracked) => {
            state.status_line = tracked.status_line();
            state.spaces.studio.tracked_command = Some(tracked);
        }
        DispatchAttempt::Blocked(reason) => state.status_line = reason,
    }
}

/// Dessine l'espace `Skills Studio` (`120x40` multi-panneaux, `80x24` compact).
pub(crate) fn draw(frame: &mut Frame<'_>, area: Rect, state: &mut TuiState) {
    let caps = state.capabilities.clone();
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
        "Skills Studio",
        "Registre versionné Skills / Rôles / Contrats",
        &state.spaces.studio.load_state,
        &caps,
    );

    let reg_rows: Vec<String> = state
        .spaces
        .studio
        .entries
        .iter()
        .map(|e| {
            format!(
                "{} {}@{} [{}] ({})",
                e.lifecycle.badge(),
                e.id,
                e.version,
                e.kind.label(),
                e.namespace
            )
        })
        .collect();
    let contract_lines = contracts_lines(&state.spaces.studio);
    let selected_idx = state.spaces.studio.selected;
    let active_pane = state.spaces.studio.pane;

    if area.width >= 100 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints(if state.inspector_open {
                vec![
                    Constraint::Percentage(34),
                    Constraint::Percentage(36),
                    Constraint::Percentage(30),
                ]
            } else {
                vec![Constraint::Percentage(48), Constraint::Percentage(52)]
            })
            .split(body);
        if let Some(left) = cols.first().copied() {
            draw_selectable_list(
                frame,
                left,
                " Registre Skills & Rôles ",
                &reg_rows,
                selected_idx,
                active_pane == StudioPane::Registry,
                &caps,
                "Aucun skill ou rôle chargé",
            );
        }
        if let Some(center) = cols.get(1).copied() {
            draw_studio_editor(frame, center, state, active_pane == StudioPane::Editor);
        }
        if state.inspector_open
            && let Some(right) = cols.get(2).copied()
        {
            draw_text_panel(
                frame,
                right,
                " Contrats, Évals & Diff ",
                contract_lines,
                active_pane == StudioPane::ContractsAndDiff,
                &caps,
            );
        }
    } else {
        match active_pane {
            StudioPane::Registry => draw_selectable_list(
                frame,
                body,
                " Registre Skills & Rôles ",
                &reg_rows,
                selected_idx,
                true,
                &caps,
                "Aucun skill ou rôle chargé",
            ),
            StudioPane::Editor => draw_studio_editor(frame, body, state, true),
            StudioPane::ContractsAndDiff => {
                draw_text_panel(
                    frame,
                    body,
                    " Contrats, Évals & Diff ",
                    contract_lines,
                    true,
                    &caps,
                );
            }
        }
    }

    draw_hints_bar(
        frame,
        hints,
        "h/l: panneau · j/k: sélection · e: éditer · v: valider · p: publier · d: déprécier · x: révoquer",
        &caps,
    );
}

fn draw_studio_editor(frame: &mut Frame<'_>, area: Rect, state: &mut TuiState, focused: bool) {
    let block = ratatui::widgets::Block::default()
        .borders(ratatui::widgets::Borders::ALL)
        .border_set(crate::ui::border_set(state.capabilities.ascii_only))
        .border_style(crate::ui::focus_style(
            focused || state.mode == InputMode::Editing,
            state.capabilities.no_color,
        ))
        .title(format!(
            " Éditeur SKILL/Rôle ({} lignes) [e: éditer] ",
            state.editor.line_count()
        ));
    state
        .editor
        .render_into(area, frame.buffer_mut(), block, state.capabilities.no_color);
}

fn contracts_lines(studio: &StudioState) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if let Some(entry) = studio.entries.get(studio.selected) {
        lines.push(Line::from(format!(
            "{} {}@{} ({})",
            entry.kind.label(),
            entry.id,
            entry.version,
            entry.namespace
        )));
        lines.push(Line::from(format!("Statut : {}", entry.lifecycle.badge())));
        lines.push(Line::from(format!(
            "Contrats : {}",
            entry.contracts_summary
        )));
        lines.push(Line::from(format!(
            "Évaluation : {}",
            entry.evaluation_summary
        )));
    } else {
        lines.push(Line::from("Aucune version sélectionnée"));
    }
    if let Some((action, target)) = &studio.pending_confirm {
        lines.push(Line::from(format!(
            "[ATTENTE] Confirmation requise : {} {target}",
            action.label()
        )));
    }
    if let Some(tracked) = &studio.tracked_command {
        lines.push(Line::from(tracked.status_line()));
    }
    if !studio.diff_lines.is_empty() {
        lines.push(Line::from("--- Diff versionné ---"));
        for line in studio.diff_lines.iter().take(6) {
            lines.push(Line::from(line.clone()));
        }
    }
    lines
}

/// Lignes de `Skills Studio` en mode lecture linéaire accessible.
pub(crate) fn linear_lines(state: &TuiState) -> Vec<Line<'static>> {
    let studio = &state.spaces.studio;
    let mut lines = vec![
        Line::from("Espace : Skills"),
        Line::from(format!("État Studio : {}", studio.load_state.summary())),
        Line::from(format!("Artefacts versionnés : {}", studio.entries.len())),
    ];
    for (idx, e) in studio.entries.iter().enumerate() {
        let mark = if idx == studio.selected { "> " } else { "  " };
        lines.push(Line::from(format!(
            "{mark}{} {}@{} [{}] ({})",
            e.lifecycle.badge(),
            e.id,
            e.version,
            e.kind.label(),
            e.namespace
        )));
    }
    lines.extend(contracts_lines(studio));
    lines
}

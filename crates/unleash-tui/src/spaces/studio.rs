// SPDX-License-Identifier: Apache-2.0
//! Espace `Skills Studio` (`Space::Skills`, `PAR-SKILLS-01..05`) : registre versionné
//! `Skills` / `Rôles` / `Contrats` (`Draft`, `Validated`, `Published`, `Deprecated`, `Revoked`),
//! éditeur/inspecteur inline borné (`TuiEditor`) et opérations de cycle de vie sans dépendance GUI.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;
use serde_json::{Map, Value};
use unleash_domain::{ProjectId, Revision};
use unleash_protocol::OperationName;

use crate::backend::BackendUpdate;
use crate::editor::TuiEditor;
use crate::sanitize::sanitize_single_line;
use crate::spaces::theme::{
    ConfirmStep, PendingConfirmation, SelectableList, SpaceLoadState, TrackedMutation,
    ascii_fold_opt, draw_hints_bar, draw_selectable_list, draw_space_header_bar, draw_text_panel,
    format_ipc_error, move_index, request_query, resolve_aggregate_id, split_space_frame,
    split_wide_columns, step_confirmation, step_list_navigation,
};
use crate::spaces::{KeyFlow, Transport};
use crate::state::{FocusPane, InputMode, Space, TuiState};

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

    const fn label_for(self, ascii: bool) -> &'static str {
        match (self, ascii) {
            (Self::Skill, _) => "Skill",
            (Self::Role, false) => "Rôle",
            (Self::Role, true) => "Role",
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
    /// Empreinte SHA-256 observée depuis le registre daemon (`SearchSkills` / `GetSkillDraft`).
    pub content_digest: Option<String>,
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
    /// Confirmation explicite (`Validate` / `Publish` / `Deprecate` / `Revoke`).
    pub pending_confirm: Option<PendingConfirmation>,
    /// Dernière commande suivie.
    pub tracked_command: Option<TrackedMutation>,
    /// Brouillon local isolé lorsque aucun artefact du registre n'est encore sélectionné (`A05-016`).
    pub scratch_draft: String,
}

impl StudioState {
    /// Gère les touches propres à `Skills Studio`.
    pub(crate) fn handle_key(
        state: &mut TuiState,
        key: KeyEvent,
        transport: Transport<'_>,
    ) -> KeyFlow {
        if !matches!(
            step_confirmation(
                &mut state.spaces.studio.pending_confirm,
                key,
                &state.connection,
                state.authority_generation,
                &mut state.spaces.studio.tracked_command,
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
        let studio = &mut state.spaces.studio;
        match key.code {
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Tab => {
                studio.pane = studio.pane.next();
                KeyFlow::Handled
            }
            KeyCode::Left | KeyCode::Char('h') | KeyCode::BackTab => {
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
            KeyCode::Home | KeyCode::End | KeyCode::PageUp | KeyCode::PageDown => {
                let _ = step_list_navigation(&mut studio.selected, studio.entries.len(), key.code);
                KeyFlow::Handled
            }
            KeyCode::Char('r') => {
                refresh_studio(state, transport);
                KeyFlow::Handled
            }
            KeyCode::Char('e') => {
                open_studio_editor(state);
                KeyFlow::Handled
            }
            KeyCode::Char('v') => {
                queue_lifecycle(state, StudioLifecycleAction::Validate);
                KeyFlow::Handled
            }
            KeyCode::Char('p') => {
                queue_lifecycle(state, StudioLifecycleAction::Publish);
                KeyFlow::Handled
            }
            KeyCode::Char('d') => {
                queue_lifecycle(state, StudioLifecycleAction::Deprecate);
                KeyFlow::Handled
            }
            KeyCode::Char('x') => {
                queue_lifecycle(state, StudioLifecycleAction::Revoke);
                KeyFlow::Handled
            }
            _ => KeyFlow::Unhandled,
        }
    }

    /// Sauvegarde le texte de `TuiEditor` dans le brouillon sélectionné au retour d'édition.
    pub(crate) fn sync_draft_from_editor(&mut self, text: String) {
        if let Some(entry) = self.entries.get_mut(self.selected) {
            entry.draft_content = text;
        } else {
            self.scratch_draft = text;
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
                    let prev_key = self
                        .entries
                        .get(self.selected)
                        .map(|e| (e.kind, e.id.clone()));
                    self.entries.retain(|e| e.kind != kind);
                    for (i, item) in arr.iter().enumerate() {
                        self.entries.push(parse_studio_entry(kind, i, item));
                    }
                    if let Some((pk, pid)) = prev_key
                        && let Some(pos) = self
                            .entries
                            .iter()
                            .position(|e| e.kind == pk && e.id == pid)
                    {
                        self.selected = pos;
                    } else {
                        self.selected = self.selected.min(self.entries.len().saturating_sub(1));
                    }
                    self.load_state = if self.entries.is_empty() {
                        SpaceLoadState::Empty
                    } else {
                        SpaceLoadState::Ready
                    };
                }
                None
            }
            OperationName::GetVersionDiff => {
                if let Some(arr) = result
                    .get("lines")
                    .or_else(|| result.get("items"))
                    .and_then(Value::as_array)
                {
                    self.diff_lines = arr
                        .iter()
                        .filter_map(Value::as_str)
                        .map(sanitize_single_line)
                        .collect();
                    self.load_state = if self.entries.is_empty() && self.diff_lines.is_empty() {
                        SpaceLoadState::Empty
                    } else {
                        SpaceLoadState::Ready
                    };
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
        content_digest: item
            .get("content_digest")
            .and_then(Value::as_str)
            .map(sanitize_single_line)
            .filter(|s| !s.is_empty()),
    }
}

fn queue_lifecycle(state: &mut TuiState, action: StudioLifecycleAction) {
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
    let mut payload = Map::new();
    payload.insert(String::from("artifact_id"), Value::String(entry.id.clone()));
    payload.insert(
        String::from("version"),
        Value::String(entry.version.clone()),
    );
    let project_id: Option<ProjectId> = state.spaces.overview.selected_project;
    let aggregate_id = resolve_aggregate_id(Some(&entry.id), project_id);
    let confirm = PendingConfirmation::new(
        action.operation(entry.kind),
        format!("{}@{} ({})", entry.id, entry.version, entry.kind.label()),
        format!(
            "Appliquer l'action `{}` sur le registre versionné",
            action.label()
        ),
        project_id,
        aggregate_id,
        entry.revision,
        payload,
    );
    state.status_line = confirm.banner_line();
    state.spaces.studio.pending_confirm = Some(confirm);
}

fn refresh_studio(state: &mut TuiState, transport: Transport<'_>) {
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
        state.status_line = String::from("Studio : lecture du registre Skills & Rôles…");
    } else {
        state.status_line = String::from("Transport indisponible : lecture Studio non émise");
    }
}

fn open_studio_editor(state: &mut TuiState) {
    let initial = state
        .spaces
        .studio
        .entries
        .get(state.spaces.studio.selected)
        .map_or(state.spaces.studio.scratch_draft.as_str(), |e| {
            e.draft_content.as_str()
        });
    let mut ed = TuiEditor::new(initial);
    ed.move_to_end();
    state.editor = ed;
    state.spaces.studio.pane = StudioPane::Editor;
    state.focus = FocusPane::Editor;
    state.mode = InputMode::Editing;
    state.status_line =
        String::from("Studio : édition inline du brouillon (Esc: retour, brouillon conservé)");
}

/// Dessine l'espace `Skills Studio` (`120x40` multi-panneaux, `80x24` compact).
pub(crate) fn draw(frame: &mut Frame<'_>, area: Rect, state: &mut TuiState) {
    let Some((hdr, body, hints)) = split_space_frame(area) else {
        return;
    };
    let caps = state.capabilities.clone();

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
                e.kind.label_for(caps.ascii_only),
                e.namespace
            )
        })
        .collect();
    let contract_lines = contracts_lines(&state.spaces.studio, caps.ascii_only);

    if area.width >= 100 {
        draw_wide(frame, body, state, &reg_rows, contract_lines);
    } else {
        draw_narrow(frame, body, state, &reg_rows, contract_lines);
    }

    draw_hints_bar(
        frame,
        hints,
        "h/l: panneau · j/k: sélection · e: éditer · v: valider · p: publier · d: déprécier · x: révoquer",
        &caps,
    );
}

fn draw_wide(
    frame: &mut Frame<'_>,
    body: Rect,
    state: &mut TuiState,
    reg_rows: &[String],
    contract_lines: Vec<Line<'static>>,
) {
    let caps = state.capabilities.clone();
    let selected_idx = state.spaces.studio.selected;
    let active_pane = state.spaces.studio.pane;
    let (left, center, right) =
        split_wide_columns(body, state.inspector_open, (34, 36, 30), (48, 52));
    if let Some(area) = left {
        draw_selectable_list(
            frame,
            area,
            &SelectableList {
                title: " Registre Skills & Rôles ",
                rows: reg_rows,
                selected: selected_idx,
                focused: active_pane == StudioPane::Registry,
                empty_label: "Aucun skill ou rôle chargé",
            },
            &caps,
        );
    }
    if let Some(area) = center {
        draw_studio_editor(frame, area, state, active_pane == StudioPane::Editor);
    }
    if let Some(area) = right {
        draw_text_panel(
            frame,
            area,
            " Contrats, Évals & Diff ",
            contract_lines,
            active_pane == StudioPane::ContractsAndDiff,
            &caps,
        );
    }
}

fn draw_narrow(
    frame: &mut Frame<'_>,
    body: Rect,
    state: &mut TuiState,
    reg_rows: &[String],
    contract_lines: Vec<Line<'static>>,
) {
    let caps = state.capabilities.clone();
    let selected_idx = state.spaces.studio.selected;
    match state.spaces.studio.pane {
        StudioPane::Registry => draw_selectable_list(
            frame,
            body,
            &SelectableList {
                title: " Registre Skills & Rôles ",
                rows: reg_rows,
                selected: selected_idx,
                focused: true,
                empty_label: "Aucun skill ou rôle chargé",
            },
            &caps,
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

fn draw_studio_editor(frame: &mut Frame<'_>, area: Rect, state: &mut TuiState, focused: bool) {
    let ascii = state.capabilities.ascii_only;
    let no_color = state.capabilities.no_color;
    let editing_studio = state.mode == InputMode::Editing && state.active_space == Space::Skills;
    let ed_lbl = ascii_fold_opt(ascii, "Éditeur SKILL/Rôle");
    if editing_studio {
        let block = ratatui::widgets::Block::default()
            .borders(ratatui::widgets::Borders::ALL)
            .border_set(crate::ui::border_set(ascii))
            .border_style(crate::ui::focus_style(true, no_color))
            .title(format!(
                " {ed_lbl} ({} lignes) [EDITION] ",
                state.editor.line_count()
            ));
        state
            .editor
            .render_into_with_ascii(area, frame.buffer_mut(), block, ascii, no_color);
    } else {
        let content = state
            .spaces
            .studio
            .entries
            .get(state.spaces.studio.selected)
            .map_or(state.spaces.studio.scratch_draft.as_str(), |e| {
                e.draft_content.as_str()
            });
        let mut preview = TuiEditor::new(content);
        let edit_hint = ascii_fold_opt(ascii, "éditer");
        let block = ratatui::widgets::Block::default()
            .borders(ratatui::widgets::Borders::ALL)
            .border_set(crate::ui::border_set(ascii))
            .border_style(crate::ui::focus_style(focused, no_color))
            .title(format!(
                " {ed_lbl} ({} lignes) [e: {edit_hint}] ",
                preview.line_count()
            ));
        preview.render_into_with_ascii(area, frame.buffer_mut(), block, ascii, no_color);
    }
}

fn contracts_lines(studio: &StudioState, ascii: bool) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if let Some(entry) = studio.entries.get(studio.selected) {
        lines.push(Line::from(format!(
            "{} {}@{} ({})",
            entry.kind.label_for(ascii),
            entry.id,
            entry.version,
            entry.namespace
        )));
        lines.push(Line::from(format!("Statut : {}", entry.lifecycle.badge())));
        lines.push(Line::from(format!(
            "Contrats : {}",
            entry.contracts_summary
        )));
        let eval_lbl = ascii_fold_opt(ascii, "Évaluation");
        let eval_val = if entry.evaluation_summary == "non évalué" {
            ascii_fold_opt(ascii, "non évalué")
        } else {
            entry.evaluation_summary.clone()
        };
        lines.push(Line::from(format!("{eval_lbl} : {eval_val}")));
    } else {
        lines.push(Line::from(ascii_fold_opt(
            ascii,
            "Aucune version sélectionnée",
        )));
    }
    if let Some(confirm) = &studio.pending_confirm {
        lines.push(Line::from(confirm.banner_line()));
    }
    if let Some(tracked) = &studio.tracked_command {
        lines.push(Line::from(ascii_fold_opt(ascii, &tracked.status_line())));
    }
    if !studio.diff_lines.is_empty() {
        lines.push(Line::from(ascii_fold_opt(ascii, "--- Diff versionné ---")));
        for line in studio.diff_lines.iter().take(6) {
            lines.push(Line::from(line.clone()));
        }
    }
    lines
}

/// Lignes de `Skills Studio` en mode lecture linéaire accessible.
pub(crate) fn linear_lines(state: &TuiState) -> Vec<Line<'static>> {
    let studio = &state.spaces.studio;
    let ascii = state.capabilities.ascii_only;
    let etat_lbl = ascii_fold_opt(ascii, "État Studio");
    let art_lbl = ascii_fold_opt(ascii, "Artefacts versionnés");
    let mut lines = vec![
        Line::from(format!(
            "{etat_lbl} : {}",
            studio.load_state.summary_for(ascii)
        )),
        Line::from(format!("{art_lbl} : {}", studio.entries.len())),
    ];
    for (idx, e) in studio.entries.iter().enumerate() {
        let mark = if idx == studio.selected { "> " } else { "  " };
        lines.push(Line::from(format!(
            "{mark}{} {}@{} [{}] ({})",
            e.lifecycle.badge(),
            e.id,
            e.version,
            e.kind.label_for(ascii),
            e.namespace
        )));
    }
    lines.extend(contracts_lines(studio, ascii));
    lines
}

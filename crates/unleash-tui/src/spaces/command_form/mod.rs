// SPDX-License-Identifier: Apache-2.0
//! Tiroir/formulaire interactif 100 % clavier pour les mutations client (`FUN-002`, `FUN-004`,
//! `58` groupes `PAR-*`) : édition guidée `Q-20` et exécution typée des `107` commandes client
//! hors import secret (`BeginSecretImport` restant géré par [`crate::state::InputMode::SecretEntry`]).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Wrap};
use serde_json::{Map, Value, json};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;
use unleash_domain::{ProjectId, Revision};
use unleash_protocol::{ErrorCode, OperationName, ReceiptState, RetryClass};
use uuid::Uuid;

use crate::backend::BackendUpdate;
use crate::sanitize::sanitize_single_line;
use crate::spaces::overview::CommandOutcome;
use crate::spaces::overview_panel::GuidedSetupDraftState;
use crate::spaces::theme::{
    CommandTarget, ConfirmStep, DispatchAttempt, PendingConfirmation, TrackedMutation,
    ascii_fold_opt, dispatch_tracked_command, draw_confirmation_overlay, format_ipc_error,
    ovpt_accent_style, ovpt_muted_style, request_query, sanitize_lines, step_confirmation,
};
use crate::spaces::{KeyFlow, Transport, fit};
use crate::state::TuiState;
use crate::ui::border_set;

mod envelope;
mod fields;
mod specs_core;
mod specs_ops;
#[cfg(test)]
mod tests;

use envelope::{build_command_envelope_parts, emit_refresh_queries, sync_context_after_completed};
use fields::{field_map, opt_str, parse_csv, str_or, uuid_or};
use specs_core::{build_spec, dynamic_summary_for, guided_draft_content_fields};

/// Cible d'exécution du tiroir de commande clavier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandFormTarget {
    /// Édition locale d'un brouillon de démarrage guidé (`Overview -> DashboardAndOnboarding`).
    GuidedDraftEdit,
    /// Exécution typée d'une commande protocole du catalogue client (`!= BeginSecretImport`).
    Operation(OperationName),
}

/// Type de validation inline appliqué à un champ du formulaire clavier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    /// Chaîne libre (mono-ligne assainie).
    Text,
    /// Identifiant UUID non nul si requis.
    Uuid,
    /// Empreinte SHA-256 préfixée `sha256:<64 hex>`.
    Sha256,
    /// Empreinte Git OID (`40` hex SHA-1 ou `64` hex SHA-256, non nulle).
    GitOid,
    /// Objet JSON `{...}` sérialisé sur une ligne (`TUI-003`).
    JsonObject,
    /// Entier signé borné.
    Int {
        /// Borne minimale incluse.
        min: i64,
        /// Borne maximale incluse.
        max: i64,
    },
    /// Booléen (`true` / `false`).
    Bool,
    /// Énumération fermée sélectionnable par cycle (`Espace` / `Gauche` / `Droite`).
    Enum(&'static [&'static str]),
    /// Liste de valeurs séparées par des virgules.
    CsvList,
}

/// Champ éditable au clavier dans le formulaire d'exécution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandFormField {
    /// Clé technique du paramètre.
    pub key: &'static str,
    /// Libellé lisible.
    pub label: &'static str,
    /// Type de validation inline.
    pub kind: FieldKind,
    /// Indique si une valeur non vide est obligatoire avant envoi.
    pub required: bool,
    /// Tampon courant de saisie.
    pub value: String,
    /// Position du curseur en indices de graphèmes Unicode (`0..=graphemes(true).count()`).
    pub cursor: usize,
    /// Vrai lorsque ce champ a été modifié localement par l'opérateur.
    pub edited_by_user: bool,
    /// Aide concise sur le format attendu.
    pub help: &'static str,
}

impl CommandFormField {
    fn clamp_cursor(&mut self) -> usize {
        let len = grapheme_count(&self.value);
        self.cursor = self.cursor.min(len);
        self.cursor
    }

    fn set_hydrated_value(&mut self, next: String) {
        if !self.edited_by_user {
            self.value = next;
            self.cursor = grapheme_count(&self.value);
        }
    }

    fn insert_char_at_cursor(&mut self, c: char) {
        let idx = self.clamp_cursor();
        let byte_idx = grapheme_to_byte_idx(&self.value, idx);
        self.value.insert(byte_idx, c);
        self.cursor = grapheme_index_at_byte(&self.value, byte_idx + c.len_utf8());
        self.edited_by_user = true;
    }

    fn insert_str_at_cursor(&mut self, text: &str) {
        let idx = self.clamp_cursor();
        let byte_idx = grapheme_to_byte_idx(&self.value, idx);
        self.value.insert_str(byte_idx, text);
        self.cursor = grapheme_index_at_byte(&self.value, byte_idx + text.len());
        self.edited_by_user = true;
    }

    fn backspace_at_cursor(&mut self) -> bool {
        let idx = self.clamp_cursor();
        if idx == 0 {
            return false;
        }
        let start = grapheme_to_byte_idx(&self.value, idx - 1);
        let end = grapheme_to_byte_idx(&self.value, idx);
        self.value.replace_range(start..end, "");
        self.cursor = idx - 1;
        self.edited_by_user = true;
        true
    }

    fn delete_at_cursor(&mut self) -> bool {
        let len = grapheme_count(&self.value);
        let idx = self.clamp_cursor();
        if idx >= len {
            return false;
        }
        let start = grapheme_to_byte_idx(&self.value, idx);
        let end = grapheme_to_byte_idx(&self.value, idx + 1);
        self.value.replace_range(start..end, "");
        self.edited_by_user = true;
        true
    }
}

fn grapheme_count(s: &str) -> usize {
    s.graphemes(true).count()
}

fn grapheme_to_byte_idx(s: &str, grapheme_idx: usize) -> usize {
    s.grapheme_indices(true)
        .nth(grapheme_idx)
        .map_or(s.len(), |(b, _)| b)
}

fn grapheme_index_at_byte(s: &str, byte_end: usize) -> usize {
    s.grapheme_indices(true)
        .take_while(|(b, _)| *b < byte_end)
        .count()
}

/// État du tiroir/formulaire d'exécution clavier de commandes (`FUN-002`, `FUN-004`).
#[derive(Debug, Clone)]
pub struct CommandFormState {
    /// Cible (`GuidedDraftEdit` ou `OperationName`).
    pub target: CommandFormTarget,
    /// Titre affiché en bordure du tiroir.
    pub title: String,
    /// Résumé opérationnel de la commande et de ses effets.
    pub summary: String,
    /// Périmètre projet pré-lié (optionnel pour les opérations globales).
    pub project_id: Option<ProjectId>,
    /// Agrégat cible par défaut pour l'enveloppe.
    pub aggregate_id: Uuid,
    /// Révision attendue pour l'enveloppe.
    pub expected_revision: Revision,
    /// Indique si une confirmation explicite `y/Entrée` est demandée avant envoi.
    pub requires_confirmation: bool,
    /// Liste ordonnée des champs éditables.
    pub fields: Vec<CommandFormField>,
    /// Index focalisé (`fields.len()` désigne le bouton `[Soumettre]`).
    pub focused_field: usize,
    /// Vrai lorsque le champ focalisé capture les touches de saisie.
    pub editing_field: bool,
    /// Vrai dès qu'un champ a été modifié par l'utilisateur.
    pub dirty: bool,
    /// Dernière erreur de validation locale bloquante.
    pub validation_error: Option<String>,
    /// Dernière erreur IPC structurée retournée par le daemon.
    pub last_ipc_error: Option<String>,
    /// Confirmation explicite en attente avant soumission.
    pub pending_confirm: Option<PendingConfirmation>,
    /// Dernière intention émise depuis ce tiroir.
    pub tracked_command: Option<TrackedMutation>,
    /// Sources projet conservées depuis `GetProject` pour éviter leur perte lors de `ReviseProject`.
    pub preserved_sources: Vec<Value>,
    /// Dépôts projet conservés depuis `GetProject` pour éviter leur perte lors de `ReviseProject`.
    pub preserved_repositories: Vec<Value>,
    /// Paramètres JSON projet conservés depuis `GetProject` pour éviter leur perte lors de `ReviseProject`.
    pub preserved_settings_json: Map<String, Value>,
}

struct CommandSpec {
    summary: &'static str,
    project_id: Option<ProjectId>,
    aggregate_id: Uuid,
    expected_revision: Revision,
    requires_confirmation: bool,
    fields: Vec<CommandFormField>,
}

impl CommandFormState {
    /// Retourne l'opération protocole visée si ce formulaire cible une commande IPC.
    #[must_use]
    pub const fn target_operation(&self) -> Option<OperationName> {
        match self.target {
            CommandFormTarget::GuidedDraftEdit => None,
            CommandFormTarget::Operation(op) => Some(op),
        }
    }

    /// Ouvre le formulaire d'édition locale d'un brouillon guidé (`Overview -> 'e'`).
    #[must_use]
    pub fn open_guided_draft_edit(draft: &GuidedSetupDraftState) -> Self {
        Self {
            target: CommandFormTarget::GuidedDraftEdit,
            title: format!("Édition brouillon guidé ({})", draft.template_id),
            summary: String::from(
                "Toute modification locale invalide validation_id et preview_digest ('w': Save, 't': Validate, 'p': Preview)",
            ),
            project_id: draft.project_id,
            aggregate_id: draft.draft_id.unwrap_or_else(Uuid::nil),
            expected_revision: draft.expected_revision,
            requires_confirmation: false,
            fields: guided_draft_content_fields(Some(draft)),
            focused_field: 0,
            editing_field: false,
            dirty: false,
            validation_error: None,
            last_ipc_error: draft.last_error.clone(),
            pending_confirm: None,
            tracked_command: None,
            preserved_sources: Vec::new(),
            preserved_repositories: Vec::new(),
            preserved_settings_json: Map::new(),
        }
    }

    /// Construit un formulaire clavier exécutable pour toute commande client non secrète.
    #[must_use]
    pub fn open_operation(state: &TuiState, op: OperationName) -> Option<Self> {
        if op.kind() != unleash_protocol::OperationKind::Command
            || !op.is_exposed_to_gui()
            || op == OperationName::BeginSecretImport
        {
            return None;
        }
        let spec = build_spec(state, op)?;
        let summary = dynamic_summary_for(state, op).unwrap_or_else(|| spec.summary.to_owned());
        let (preserved_sources, preserved_repositories, preserved_settings_json) = if op
            == OperationName::ReviseProject
            && let Some(pid) = spec.project_id
            && let Some(meta) = state.spaces.overview.project_details.get(&pid)
        {
            (
                meta.sources.clone(),
                meta.repositories.clone(),
                meta.settings_json.clone(),
            )
        } else {
            (Vec::new(), Vec::new(), Map::new())
        };
        Some(Self {
            target: CommandFormTarget::Operation(op),
            title: op.as_str().to_owned(),
            summary,
            project_id: spec.project_id,
            aggregate_id: spec.aggregate_id,
            expected_revision: spec.expected_revision,
            requires_confirmation: spec.requires_confirmation,
            fields: spec.fields,
            focused_field: 0,
            editing_field: false,
            dirty: false,
            validation_error: if op == OperationName::ApplyGuidedSetup {
                guided_apply_precondition_error(state)
            } else {
                None
            },
            last_ipc_error: None,
            pending_confirm: None,
            tracked_command: None,
            preserved_sources,
            preserved_repositories,
            preserved_settings_json,
        })
    }

    /// Gère les touches clavier dans le tiroir d'exécution de commande.
    pub(crate) fn handle_key(
        state: &mut TuiState,
        key: KeyEvent,
        transport: Transport<'_>,
    ) -> KeyFlow {
        let Some(drawer) = state.command_drawer.as_mut() else {
            return KeyFlow::Unhandled;
        };
        match step_confirmation(
            &mut drawer.pending_confirm,
            key,
            &state.connection,
            state.authority_generation,
            &mut drawer.tracked_command,
            transport,
            &mut state.status_line,
        ) {
            ConfirmStep::Confirmed { .. } => {
                drawer.last_ipc_error = None;
                drawer.validation_error = None;
                return KeyFlow::Handled;
            }
            ConfirmStep::Cancelled | ConfirmStep::Blocked | ConfirmStep::AwaitingDecision => {
                return KeyFlow::Handled;
            }
            ConfirmStep::NonePending => {}
        }

        let has_ctrl_alt = key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('s') {
            drawer.editing_field = false;
            submit_drawer(state, transport);
            return KeyFlow::Handled;
        }

        if drawer.editing_field {
            return handle_editing_field_key(state, key, has_ctrl_alt);
        }

        if !has_ctrl_alt && !drawer.dirty && matches!(key.code, KeyCode::Char('0'..='9')) {
            state.command_drawer = None;
            return KeyFlow::Unhandled;
        }

        handle_field_select_key(state, key, has_ctrl_alt, transport)
    }

    /// Gère le collage contrôlé dans le champ actif du tiroir.
    pub(crate) fn handle_paste(state: &mut TuiState, pasted: &str) {
        let Some(drawer) = state.command_drawer.as_mut() else {
            return;
        };
        if !drawer.editing_field {
            return;
        }
        if let Some(field) = drawer.fields.get_mut(drawer.focused_field) {
            let normalized = if field.kind == FieldKind::CsvList {
                pasted.replace("\r\n", ", ").replace(['\r', '\n'], ", ")
            } else {
                pasted.replace(['\r', '\n'], " ")
            };
            let clean = sanitize_single_line(&normalized);
            field.insert_str_at_cursor(&clean);
            drawer.dirty = true;
            drawer.validation_error = None;
            sync_guided_edit_if_needed(state);
        }
    }

    /// Projette un reçu ou un refus backend pour la commande issue du tiroir et lance les lectures.
    pub(crate) fn apply_update(
        state: &mut TuiState,
        update: &BackendUpdate,
        transport: Transport<'_>,
    ) -> Option<String> {
        let fallback_proj = state.spaces.overview.selected_project;
        let (
            status_line,
            outcome_op,
            completed_ctx,
            failed_guided,
            terminal_draft_on_fail,
            refused_without_rev,
        ) = {
            let drawer = state.command_drawer.as_mut()?;
            if hydrate_drawer_from_query(drawer, update) {
                return None;
            }
            let target_op = drawer.target_operation();
            let drawer_proj = drawer.project_id.or(fallback_proj);
            let tracked = drawer.tracked_command.as_mut()?;
            if !tracked.apply_backend_update(update) {
                return None;
            }
            let status_line = tracked.status_line();
            let refused_without_rev = matches!(
                &tracked.outcome,
                CommandOutcome::Refused(err)
                    if err.current_revision.is_none()
                        && (matches!(
                            err.code,
                            ErrorCode::RevisionConflict | ErrorCode::StaleFence
                        ) || err.retry_class == RetryClass::AfterRefresh)
            );
            let outcome = classify_drawer_outcome(drawer, target_op, drawer_proj, &status_line);
            let terminal_draft_on_fail = (target_op == Some(OperationName::SendTerminalInput)
                && outcome.1.is_some())
            .then(|| {
                drawer
                    .fields
                    .iter()
                    .find(|f| f.key == "input")
                    .map(|f| f.value.clone())
            })
            .flatten();
            (
                status_line,
                target_op,
                outcome.0,
                outcome.1,
                terminal_draft_on_fail,
                refused_without_rev,
            )
        };

        if let Some(draft_text) = terminal_draft_on_fail {
            state.spaces.terminals.terminal_input_draft = draft_text;
        }
        state.status_line.clone_from(&status_line);
        if let Some((op, proj, agg, new_rev, result_ref, envelope)) = completed_ctx {
            sync_context_after_completed(state, op, agg, new_rev, result_ref.as_deref(), &envelope);
            emit_refresh_queries(state, transport, op, proj, agg, new_rev);
            state.command_drawer = None;
        } else if let (Some(op), Some(err_msg)) = (outcome_op, failed_guided) {
            if refused_without_rev {
                refresh_on_missing_revision(op, fallback_proj, transport);
            }
            invalidate_guided_draft_on_failure(state, op, &err_msg, refused_without_rev, transport);
        }
        Some(status_line)
    }

    /// Dessine le tiroir d'exécution clavier en superposition centrée (`120x40` & `80x24`).
    pub(crate) fn draw(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
        let Some(drawer) = &state.command_drawer else {
            return;
        };
        let caps = &state.capabilities;
        let width = area
            .width
            .saturating_sub(4)
            .min(92)
            .max(24.min(area.width))
            .min(area.width);
        let height = area
            .height
            .saturating_sub(2)
            .min(28)
            .max(12.min(area.height))
            .min(area.height);
        let popup = Rect::new(
            area.x + (area.width.saturating_sub(width)) / 2,
            area.y + (area.height.saturating_sub(height)) / 2,
            width,
            height,
        );
        frame.render_widget(Clear, popup);

        let block = Block::default()
            .borders(Borders::ALL)
            .border_set(border_set(caps.ascii_only))
            .border_style(ovpt_accent_style(caps.no_color))
            .title(ascii_fold_opt(
                caps.ascii_only,
                &format!(
                    " Commande : {} (rev {}) ",
                    drawer.title,
                    drawer.expected_revision.as_u64()
                ),
            ));
        let inner = block.inner(popup);
        frame.render_widget(block, popup);

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(2),
                Constraint::Min(4),
                Constraint::Length(2),
            ])
            .split(inner);
        let (Some(hdr_r), Some(list_r), Some(ftr_r)) = (
            chunks.first().copied(),
            chunks.get(1).copied(),
            chunks.get(2).copied(),
        ) else {
            return;
        };

        let header_lines = vec![
            Line::from(fit(
                &ascii_fold_opt(caps.ascii_only, &drawer.summary),
                hdr_r.width,
                caps,
            )),
            Line::from(fit(
                &format!(
                    "Cible : agg={} {} projet={}",
                    drawer.aggregate_id,
                    if caps.ascii_only { "|" } else { "·" },
                    drawer
                        .project_id
                        .map_or_else(|| String::from("global"), |p| p.to_string())
                ),
                hdr_r.width,
                caps,
            )),
        ];
        frame.render_widget(
            Paragraph::new(sanitize_lines(header_lines, caps.ascii_only)),
            hdr_r,
        );

        draw_fields_list(frame, list_r, drawer, caps);

        let ftr_lines = drawer_footer_lines(drawer, ftr_r.width, caps);
        frame.render_widget(
            Paragraph::new(sanitize_lines(ftr_lines, caps.ascii_only)).wrap(Wrap { trim: true }),
            ftr_r,
        );

        if let Some(confirm) = &drawer.pending_confirm {
            draw_confirmation_overlay(frame, area, confirm, caps);
        }
    }

    /// Rendu linéaire accessible du tiroir d'exécution clavier.
    #[must_use]
    pub fn linear_lines(&self) -> Vec<Line<'static>> {
        self.linear_lines_for(false)
    }

    /// Rendu linéaire accessible adapté à `--ascii` (chrome replié, valeurs utilisateur intactes).
    #[must_use]
    pub fn linear_lines_for(&self, ascii: bool) -> Vec<Line<'static>> {
        let mut lines = vec![
            Line::from(format!(
                "Formulaire : {} (rev {})",
                ascii_fold_opt(ascii, &self.title),
                self.expected_revision.as_u64()
            )),
            Line::from(ascii_fold_opt(ascii, &self.summary)),
        ];
        for (idx, field) in self.fields.iter().enumerate() {
            let mark = if idx == self.focused_field {
                "> "
            } else {
                "  "
            };
            let edit = if idx == self.focused_field && self.editing_field {
                " [SAISIE]"
            } else {
                ""
            };
            lines.push(Line::from(format!(
                "{mark}{}{}: {}{}",
                ascii_fold_opt(ascii, field.label),
                if field.required { "*" } else { "" },
                sanitize_single_line(&field.value),
                edit
            )));
        }
        let submit_mark = if self.focused_field == self.fields.len() {
            "> "
        } else {
            "  "
        };
        lines.push(Line::from(format!("{submit_mark}[Soumettre Ctrl+S]")));
        if let Some(err) = &self.validation_error {
            lines.push(Line::from(format!(
                "[BLOQUE] Validation : {}",
                ascii_fold_opt(ascii, err)
            )));
        }
        if let Some(err) = &self.last_ipc_error {
            lines.push(Line::from(format!(
                "[BLOQUE] Refus daemon : {}",
                ascii_fold_opt(ascii, err)
            )));
        }
        if let Some(tracked) = &self.tracked_command {
            lines.push(Line::from(tracked.status_line_for(ascii)));
        }
        if let Some(confirm) = &self.pending_confirm {
            lines.push(Line::from(confirm.banner_line_for(ascii)));
        }
        lines
    }
}

fn hydrate_drawer_from_query(drawer: &mut CommandFormState, update: &BackendUpdate) -> bool {
    let BackendUpdate::QueryAnswered {
        operation, result, ..
    } = update
    else {
        return false;
    };
    match (drawer.target_operation(), *operation) {
        (Some(OperationName::ReviseProject), OperationName::GetProject) => {
            hydrate_revise_project_drawer(drawer, result);
            true
        }
        (Some(OperationName::ReviseGoal), OperationName::ListGoals) => {
            hydrate_revise_goal_drawer(drawer, result);
            true
        }
        _ => false,
    }
}

fn hydrate_revise_project_drawer(drawer: &mut CommandFormState, result: &Value) {
    let target_id = drawer.aggregate_id.to_string();
    if result
        .get("project_id")
        .and_then(Value::as_str)
        .is_some_and(|id| id != target_id)
    {
        return;
    }
    if let Some(rev) = result.get("revision").and_then(Value::as_u64) {
        drawer.expected_revision = Revision::new(rev);
    }
    if let Some(arr) = result.get("sources").and_then(Value::as_array) {
        drawer.preserved_sources = arr
            .iter()
            .filter_map(|item| {
                let kind = item.get("kind").and_then(Value::as_str)?;
                let path_or_uri = item.get("path_or_uri").and_then(Value::as_str)?;
                let label = item
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or(path_or_uri);
                let read_only = item
                    .get("read_only")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                Some(json!({
                    "kind": kind,
                    "path_or_uri": path_or_uri,
                    "label": label,
                    "read_only": read_only,
                }))
            })
            .collect();
    }
    if let Some(arr) = result.get("repositories").and_then(Value::as_array) {
        drawer.preserved_repositories = arr
            .iter()
            .filter_map(|item| {
                let repo_id = item.get("repo_id").and_then(Value::as_str)?;
                let root_path = item
                    .get("root_path")
                    .or_else(|| item.get("local_path"))
                    .and_then(Value::as_str)?;
                let default_branch = item
                    .get("default_branch")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                Some(json!({
                    "repo_id": repo_id,
                    "root_path": root_path,
                    "default_branch": default_branch,
                }))
            })
            .collect();
    }
    if let Some(obj) = result.get("settings_json").and_then(Value::as_object) {
        drawer.preserved_settings_json.clone_from(obj);
    }
    for field in &mut drawer.fields {
        match field.key {
            "name" => {
                if let Some(v) = result.get("name").and_then(Value::as_str) {
                    field.set_hydrated_value(sanitize_single_line(v));
                }
            }
            "description" => {
                if let Some(v) = result.get("description").and_then(Value::as_str) {
                    field.set_hydrated_value(sanitize_single_line(v));
                }
            }
            "weight" => {
                if let Some(w) = result.get("weight").and_then(Value::as_i64) {
                    field.set_hydrated_value(w.clamp(1, 10).to_string());
                }
            }
            "primary_root_path" => {
                if result.get("primary_root_path").is_some() {
                    let next = result
                        .get("primary_root_path")
                        .and_then(Value::as_str)
                        .map_or_else(String::new, sanitize_single_line);
                    field.set_hydrated_value(next);
                }
            }
            _ => {}
        }
    }
}

fn hydrate_revise_goal_drawer(drawer: &mut CommandFormState, result: &Value) {
    let Some(items) = result
        .get("items")
        .and_then(Value::as_array)
        .or_else(|| result.as_array())
    else {
        return;
    };
    let target_id = drawer.aggregate_id.to_string();
    let Some(goal) = items
        .iter()
        .find(|item| item.get("goal_id").and_then(Value::as_str) == Some(target_id.as_str()))
    else {
        return;
    };
    if let Some(rev) = goal.get("revision").and_then(Value::as_u64) {
        drawer.expected_revision = Revision::new(rev);
    }
    if let Some(pid) = goal
        .get("project_id")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<Uuid>().ok())
    {
        drawer.project_id = Some(ProjectId::from_uuid(pid));
    }
    for field in &mut drawer.fields {
        match field.key {
            "definition_ref" => {
                if let Some(v) = goal.get("definition_ref").and_then(Value::as_str) {
                    field.set_hydrated_value(sanitize_single_line(v));
                }
            }
            "completion_policy" => {
                if let Some(v) = goal.get("completion_policy").and_then(Value::as_str) {
                    field.set_hydrated_value(sanitize_single_line(v));
                }
            }
            _ => {}
        }
    }
}

type CompletedDrawerCtx = (
    OperationName,
    Option<ProjectId>,
    Uuid,
    Revision,
    Option<String>,
    unleash_protocol::CommandEnvelope,
);

fn classify_drawer_outcome(
    drawer: &mut CommandFormState,
    target_op: Option<OperationName>,
    drawer_proj: Option<ProjectId>,
    status_line: &str,
) -> (Option<CompletedDrawerCtx>, Option<String>) {
    let Some(tracked) = drawer.tracked_command.as_ref() else {
        return (None, None);
    };
    let mut completed_ctx = None;
    let mut failed_guided = None;
    let mut refusal = None;
    let mut next_rev = None;
    let mut clear_ipc_err = false;
    match &tracked.outcome {
        CommandOutcome::Receipted(receipt) => {
            clear_ipc_err = true;
            next_rev = Some(receipt.new_revision);
            if receipt.state == ReceiptState::Completed {
                completed_ctx = target_op.map(|op| {
                    (
                        op,
                        drawer_proj,
                        receipt.aggregate_id,
                        receipt.new_revision,
                        receipt.result_ref.clone(),
                        tracked.envelope.clone(),
                    )
                });
            } else if matches!(
                receipt.state,
                ReceiptState::Blocked | ReceiptState::Rejected
            ) {
                failed_guided = Some(status_line.to_owned());
            }
        }
        CommandOutcome::Refused(err) => {
            let msg = format_ipc_error(err);
            failed_guided = Some(msg.clone());
            refusal = Some((msg, err.current_revision));
        }
        CommandOutcome::NotSent { reason } | CommandOutcome::OutcomeUnknown { reason } => {
            clear_ipc_err = true;
            failed_guided = Some(reason.clone());
        }
        CommandOutcome::AwaitingReceipt => {}
    }
    if clear_ipc_err {
        drawer.last_ipc_error = None;
    }
    if let Some(rev) = next_rev {
        drawer.expected_revision = rev;
    }
    if let Some((err_text, opt_rev)) = refusal {
        drawer.last_ipc_error = Some(err_text);
        if let Some(rev) = opt_rev {
            drawer.expected_revision = rev;
        }
    }
    (completed_ctx, failed_guided)
}

fn refresh_on_missing_revision(
    op: OperationName,
    project_id: Option<ProjectId>,
    transport: Transport<'_>,
) {
    match op {
        OperationName::ReviseProject => {
            let _ = request_query(transport, OperationName::GetStateSnapshot, None, Map::new());
            if let Some(pid) = project_id {
                let _ = request_query(transport, OperationName::GetProject, Some(pid), Map::new());
            }
        }
        OperationName::ReviseGoal => {
            let _ = request_query(transport, OperationName::ListGoals, project_id, Map::new());
        }
        _ => {}
    }
}

fn invalidate_guided_draft_on_failure(
    state: &mut TuiState,
    op: OperationName,
    err_msg: &str,
    refresh_draft: bool,
    transport: Transport<'_>,
) {
    if !matches!(
        op,
        OperationName::ValidateGuidedSetup | OperationName::ApplyGuidedSetup
    ) {
        return;
    }
    if let Some(draft) = state.spaces.overview_meta.guided_draft.as_mut() {
        draft.invalidate_verification();
        draft.last_error = Some(format!(
            "{err_msg} — Revalider ('t') / Recalculer l'aperçu ('p') · Valider puis prévisualiser avant d'appliquer"
        ));
        if refresh_draft && let Some(did) = draft.draft_id {
            crate::spaces::overview_panel::request_guided_draft_read(
                transport,
                draft.project_id,
                did,
            );
        }
    }
    state.spaces.overview_meta.sync_guided_draft_cache();
}

fn guided_apply_precondition_error(state: &TuiState) -> Option<String> {
    let draft = state.spaces.overview_meta.guided_draft.as_ref();
    if draft
        .and_then(crate::spaces::overview_panel::GuidedSetupDraftState::ready_for_apply)
        .is_some()
    {
        None
    } else {
        Some(String::from(
            "Valider puis prévisualiser avant d'appliquer (Create -> Validate -> Preview requis)",
        ))
    }
}

fn window_field_value(
    value: &str,
    cursor: usize,
    budget: usize,
    editing: bool,
    _ascii_only: bool,
) -> String {
    if budget == 0 {
        return String::new();
    }
    let clean = sanitize_single_line(value);
    let graphemes: Vec<&str> = clean.graphemes(true).collect();
    let clamped = cursor.min(graphemes.len());

    let mut seq: Vec<(&str, usize)> = Vec::with_capacity(graphemes.len() + usize::from(editing));
    for (i, g) in graphemes.iter().enumerate() {
        if editing && i == clamped {
            seq.push(("_", 1));
        }
        seq.push((*g, g.width().max(1)));
    }
    if editing && clamped == graphemes.len() {
        seq.push(("_", 1));
    }

    let total_w: usize = seq.iter().map(|(_, w)| *w).sum();
    if total_w <= budget {
        return seq.into_iter().map(|(g, _)| g).collect();
    }
    let focus_idx = clamped.min(seq.len().saturating_sub(1));
    let Some(&(_, focus_w)) = seq.get(focus_idx) else {
        return String::new();
    };
    if focus_w > budget {
        return String::new();
    }

    let mut start = focus_idx;
    let mut end = focus_idx + 1;
    let mut used = focus_w;
    let lookahead_cap = (budget / 4).max(4);
    let mut lookahead = 0usize;
    while let Some(&(_, next_w)) = seq.get(end) {
        if lookahead + next_w > lookahead_cap {
            break;
        }
        let left_reserve = usize::from(start > 0);
        let right_reserve = usize::from(end + 1 < seq.len());
        if used + next_w + left_reserve + right_reserve > budget {
            break;
        }
        used += next_w;
        lookahead += next_w;
        end += 1;
    }

    while start > 0 {
        let Some(&(_, next_w)) = seq.get(start - 1) else {
            break;
        };
        let left_reserve = usize::from(start > 1);
        let right_reserve = usize::from(end < seq.len());
        if used + next_w + left_reserve + right_reserve > budget {
            break;
        }
        start -= 1;
        used += next_w;
    }

    while let Some(&(_, next_w)) = seq.get(end) {
        let left_reserve = usize::from(start > 0);
        let right_reserve = usize::from(end + 1 < seq.len());
        if used + next_w + left_reserve + right_reserve > budget {
            break;
        }
        end += 1;
        used += next_w;
    }

    let mut out = String::new();
    if start > 0 {
        out.push('<');
    }
    for (g, _) in seq.iter().skip(start).take(end.saturating_sub(start)) {
        out.push_str(g);
    }
    if end < seq.len() {
        out.push('>');
    }
    out
}

fn draw_fields_list(
    frame: &mut Frame<'_>,
    area: Rect,
    drawer: &CommandFormState,
    caps: &crate::terminal::TerminalCapabilities,
) {
    let total = drawer.fields.len() + 1;
    let rows_avail = usize::from(area.height).max(1);
    let start = drawer
        .focused_field
        .saturating_add(1)
        .saturating_sub(rows_avail)
        .min(total.saturating_sub(rows_avail));

    let mut items = Vec::new();
    for idx in start..(start + rows_avail).min(total) {
        let is_focus = idx == drawer.focused_field;
        if let Some(field) = drawer.fields.get(idx) {
            let marker = if is_focus { ">" } else { " " };
            let req = if field.required { "*" } else { "" };
            let label = ascii_fold_opt(caps.ascii_only, field.label);
            let prefix = format!("{marker} {label}{req}: ");
            let prefix_w = prefix.width();
            let total_w = usize::from(area.width);
            let rendered_line = if prefix_w >= total_w {
                fit(&prefix, area.width, caps)
            } else {
                let val_win = window_field_value(
                    &field.value,
                    field.cursor,
                    total_w - prefix_w,
                    is_focus && drawer.editing_field,
                    caps.ascii_only,
                );
                format!("{prefix}{val_win}")
            };
            let style = if is_focus {
                ovpt_accent_style(caps.no_color)
            } else {
                ratatui::style::Style::default()
            };
            items.push(ListItem::new(rendered_line).style(style));
        } else {
            let marker = if is_focus { ">" } else { " " };
            let action = match drawer.target {
                CommandFormTarget::GuidedDraftEdit => "[Appliquer modifications (Esc puis w)]",
                CommandFormTarget::Operation(_) => "[Soumettre commande (Ctrl+S)]",
            };
            let style = if is_focus {
                ovpt_accent_style(caps.no_color)
            } else {
                ratatui::style::Style::default().add_modifier(Modifier::BOLD)
            };
            items.push(
                ListItem::new(fit(&format!("{marker} {action}"), area.width, caps)).style(style),
            );
        }
    }
    frame.render_widget(List::new(items), area);
}

fn drawer_footer_lines(
    drawer: &CommandFormState,
    width: u16,
    caps: &crate::terminal::TerminalCapabilities,
) -> Vec<Line<'static>> {
    let ascii = caps.ascii_only;
    let line1 = if let Some(err) = &drawer.validation_error {
        Line::from(fit(
            &format!("[BLOQUE] {}", ascii_fold_opt(ascii, err)),
            width,
            caps,
        ))
    } else if let Some(err) = &drawer.last_ipc_error {
        Line::from(fit(
            &format!("[BLOQUE] Daemon : {}", ascii_fold_opt(ascii, err)),
            width,
            caps,
        ))
    } else if let Some(tracked) = &drawer.tracked_command {
        Line::from(fit(&tracked.status_line_for(ascii), width, caps))
    } else {
        let help = drawer
            .fields
            .get(drawer.focused_field)
            .map_or("Entrée / Ctrl+S pour soumettre", |f| f.help);
        Line::from(Span::styled(
            fit(
                &format!("Aide : {}", ascii_fold_opt(ascii, help)),
                width,
                caps,
            ),
            ovpt_muted_style(caps.no_color),
        ))
    };
    let line2_txt = if drawer.editing_field {
        "SAISIE ACTIVE · Entrée/Esc: valider · Gauche/Droite/Début/Fin: curseur · Ctrl+S: soumettre"
    } else {
        "Tab/Haut/Bas: champ · Entrée: éditer · Espace: basculer · Ctrl+S: soumettre · Esc: fermer"
    };
    let line2 = Line::from(Span::styled(
        fit(&ascii_fold_opt(ascii, line2_txt), width, caps),
        ovpt_muted_style(caps.no_color),
    ));
    vec![line1, line2]
}

fn handle_editing_field_key(state: &mut TuiState, key: KeyEvent, has_ctrl_alt: bool) -> KeyFlow {
    let Some(drawer) = state.command_drawer.as_mut() else {
        return KeyFlow::Unhandled;
    };
    match key.code {
        KeyCode::Esc | KeyCode::Enter => {
            drawer.editing_field = false;
            sync_guided_edit_if_needed(state);
            KeyFlow::Handled
        }
        KeyCode::Tab => {
            drawer.editing_field = false;
            let count = drawer.fields.len() + 1;
            drawer.focused_field = (drawer.focused_field + 1) % count;
            sync_guided_edit_if_needed(state);
            KeyFlow::Handled
        }
        KeyCode::BackTab => {
            drawer.editing_field = false;
            let count = drawer.fields.len() + 1;
            drawer.focused_field = (drawer.focused_field + count - 1) % count;
            sync_guided_edit_if_needed(state);
            KeyFlow::Handled
        }
        KeyCode::Left if !has_ctrl_alt => {
            if let Some(field) = drawer.fields.get_mut(drawer.focused_field) {
                let len = grapheme_count(&field.value);
                field.cursor = field.cursor.min(len).saturating_sub(1);
            }
            KeyFlow::Handled
        }
        KeyCode::Right if !has_ctrl_alt => {
            if let Some(field) = drawer.fields.get_mut(drawer.focused_field) {
                let len = grapheme_count(&field.value);
                field.cursor = (field.cursor + 1).min(len);
            }
            KeyFlow::Handled
        }
        KeyCode::Home if !has_ctrl_alt => {
            if let Some(field) = drawer.fields.get_mut(drawer.focused_field) {
                field.cursor = 0;
            }
            KeyFlow::Handled
        }
        KeyCode::End if !has_ctrl_alt => {
            if let Some(field) = drawer.fields.get_mut(drawer.focused_field) {
                field.cursor = grapheme_count(&field.value);
            }
            KeyFlow::Handled
        }
        KeyCode::Backspace if !has_ctrl_alt => {
            if let Some(field) = drawer.fields.get_mut(drawer.focused_field)
                && field.backspace_at_cursor()
            {
                drawer.dirty = true;
                drawer.validation_error = None;
                sync_guided_edit_if_needed(state);
            }
            KeyFlow::Handled
        }
        KeyCode::Delete if !has_ctrl_alt => {
            if let Some(field) = drawer.fields.get_mut(drawer.focused_field)
                && field.delete_at_cursor()
            {
                drawer.dirty = true;
                drawer.validation_error = None;
                sync_guided_edit_if_needed(state);
            }
            KeyFlow::Handled
        }
        KeyCode::Char(c) if !has_ctrl_alt => {
            if let Some(field) = drawer.fields.get_mut(drawer.focused_field)
                && !c.is_control()
            {
                field.insert_char_at_cursor(c);
                drawer.dirty = true;
                drawer.validation_error = None;
                sync_guided_edit_if_needed(state);
            }
            KeyFlow::Handled
        }
        _ => KeyFlow::Handled,
    }
}

fn handle_field_select_key(
    state: &mut TuiState,
    key: KeyEvent,
    has_ctrl_alt: bool,
    transport: Transport<'_>,
) -> KeyFlow {
    let Some(drawer) = state.command_drawer.as_mut() else {
        return KeyFlow::Unhandled;
    };
    if has_ctrl_alt {
        return KeyFlow::Handled;
    }
    let count = drawer.fields.len() + 1;
    match key.code {
        KeyCode::Esc => {
            state.command_drawer = None;
            state.status_line = ascii_fold_opt(state.capabilities.ascii_only, "Formulaire fermé");
            KeyFlow::Handled
        }
        KeyCode::Tab | KeyCode::Down | KeyCode::Char('j') => {
            drawer.focused_field = (drawer.focused_field + 1) % count;
            KeyFlow::Handled
        }
        KeyCode::BackTab | KeyCode::Up | KeyCode::Char('k') => {
            drawer.focused_field = (drawer.focused_field + count - 1) % count;
            KeyFlow::Handled
        }
        KeyCode::Home => {
            drawer.focused_field = 0;
            KeyFlow::Handled
        }
        KeyCode::End => {
            drawer.focused_field = drawer.fields.len();
            KeyFlow::Handled
        }
        KeyCode::Left => {
            cycle_enum_or_bool(drawer, false);
            sync_guided_edit_if_needed(state);
            KeyFlow::Handled
        }
        KeyCode::Right | KeyCode::Char(' ') => {
            cycle_enum_or_bool(drawer, true);
            sync_guided_edit_if_needed(state);
            KeyFlow::Handled
        }
        KeyCode::Enter | KeyCode::Char('e') => {
            if drawer.focused_field >= drawer.fields.len() {
                submit_drawer(state, transport);
            } else if let Some(field) = drawer.fields.get(drawer.focused_field) {
                if matches!(field.kind, FieldKind::Bool | FieldKind::Enum(_)) {
                    cycle_enum_or_bool(drawer, true);
                    sync_guided_edit_if_needed(state);
                } else {
                    drawer.editing_field = true;
                }
            }
            KeyFlow::Handled
        }
        KeyCode::Char('x') => {
            submit_drawer(state, transport);
            KeyFlow::Handled
        }
        _ => KeyFlow::Handled,
    }
}

fn cycle_enum_or_bool(drawer: &mut CommandFormState, forward: bool) {
    let target_op = drawer.target_operation();
    let changed_key: Option<&'static str>;
    let changed_val: Option<String>;
    {
        let Some(field) = drawer.fields.get_mut(drawer.focused_field) else {
            return;
        };
        match field.kind {
            FieldKind::Bool => {
                field.value = if field.value.trim() == "true" {
                    String::from("false")
                } else {
                    String::from("true")
                };
                field.cursor = grapheme_count(&field.value);
                field.edited_by_user = true;
                changed_key = Some(field.key);
                changed_val = Some(field.value.clone());
                drawer.dirty = true;
                drawer.validation_error = None;
            }
            FieldKind::Enum(opts) if !opts.is_empty() => {
                let cur = opts
                    .iter()
                    .position(|o| *o == field.value.trim())
                    .unwrap_or(0);
                let next = if forward {
                    (cur + 1) % opts.len()
                } else {
                    (cur + opts.len() - 1) % opts.len()
                };
                if let Some(choice) = opts.get(next) {
                    field.value = (*choice).to_owned();
                    field.cursor = grapheme_count(&field.value);
                    field.edited_by_user = true;
                    changed_key = Some(field.key);
                    changed_val = Some(field.value.clone());
                    drawer.dirty = true;
                    drawer.validation_error = None;
                } else {
                    changed_key = None;
                    changed_val = None;
                }
            }
            _ => {
                changed_key = None;
                changed_val = None;
            }
        }
    }
    if target_op == Some(OperationName::ConfigureGuard)
        && changed_key == Some("guard_mode")
        && let Some(mode) = changed_val
    {
        sync_guard_dependent_fields(drawer, &mode);
    } else if target_op == Some(OperationName::ConnectAccount)
        && changed_key == Some("auth_mode")
        && let Some(mode) = changed_val
    {
        sync_connector_dependent_fields(drawer, &mode);
    }
}

fn sync_guard_dependent_fields(drawer: &mut CommandFormState, mode: &str) {
    for f in &mut drawer.fields {
        match f.key {
            "guard_mapping_profile" => {
                if mode == "broker_only" {
                    f.value = String::from("none_accepted");
                    f.cursor = grapheme_count(&f.value);
                    f.edited_by_user = false;
                } else if !f.edited_by_user
                    || matches!(f.value.trim(), "" | "none_accepted" | "unverified")
                {
                    f.value = String::from("unleash.guard_mapping.approval_v1");
                    f.cursor = grapheme_count(&f.value);
                }
            }
            "fallback_policy_ref" => {
                if mode == "guard_optional" {
                    if !f.edited_by_user && f.value.trim().is_empty() {
                        f.value = String::from("policy.local.fallback.v1");
                        f.cursor = grapheme_count(&f.value);
                    }
                } else {
                    f.value.clear();
                    f.cursor = 0;
                    f.edited_by_user = false;
                }
            }
            "transport" => {
                if mode == "broker_only" {
                    f.value = String::from("none");
                    f.cursor = 4;
                    f.edited_by_user = false;
                } else if f.value.trim() == "none" {
                    f.value = String::from("https_tls");
                    f.cursor = 9;
                    f.edited_by_user = false;
                }
            }
            "endpoint" | "secret_ref_id" if mode == "broker_only" => {
                f.value.clear();
                f.cursor = 0;
                f.edited_by_user = false;
            }
            _ => {}
        }
    }
}

fn sync_connector_dependent_fields(drawer: &mut CommandFormState, mode: &str) {
    for f in &mut drawer.fields {
        if f.key == "client_profile" && !f.edited_by_user {
            let next = if mode == "secret_ref" {
                "internal_token"
            } else {
                "ovpt_official"
            };
            f.value = String::from(next);
            f.cursor = grapheme_count(&f.value);
        }
    }
}

fn sync_guided_edit_if_needed(state: &mut TuiState) {
    let Some(drawer) = &state.command_drawer else {
        return;
    };
    if drawer.target != CommandFormTarget::GuidedDraftEdit || !drawer.dirty {
        return;
    }
    let map = field_map(&drawer.fields);
    let field_edited = |key: &str| {
        drawer
            .fields
            .iter()
            .find(|f| f.key == key)
            .is_some_and(|f| f.edited_by_user)
    };
    let name = map.get("name").cloned().unwrap_or_default();
    let goal = map.get("goal").cloned().unwrap_or_default();
    let model_policy = map
        .get("model_policy")
        .cloned()
        .unwrap_or_else(|| String::from("forbidden"));

    if let Some(draft) = state.spaces.overview_meta.guided_draft.as_mut() {
        let criteria = if field_edited("completion_criteria") {
            parse_csv(map.get("completion_criteria").map_or("", String::as_str))
        } else {
            draft.completion_criteria.clone()
        };
        let sources = if field_edited("sources") {
            parse_csv(map.get("sources").map_or("", String::as_str))
        } else {
            draft.sources.clone()
        };
        let parameters = if field_edited("parameters") {
            let raw = map.get("parameters").map_or("", String::as_str).trim();
            if raw.is_empty() {
                None
            } else if let Ok(obj) = serde_json::from_str::<Map<String, Value>>(raw) {
                Some(obj)
            } else {
                draft.parameters.clone()
            }
        } else {
            draft.parameters.clone()
        };
        let provider_profile_ref = if field_edited("provider_profile_ref") {
            opt_str(&map, "provider_profile_ref")
        } else {
            draft.provider_profile_ref.clone()
        };
        let budget_micros = if field_edited("budget_micros") {
            let raw = map.get("budget_micros").map_or("", String::as_str).trim();
            if raw.is_empty() {
                None
            } else if let Ok(b) = raw.parse::<u64>() {
                Some(b)
            } else {
                draft.budget_micros
            }
        } else {
            draft.budget_micros
        };
        let policy_refs = if field_edited("policy_refs") {
            parse_csv(map.get("policy_refs").map_or("", String::as_str))
        } else {
            draft.policy_refs.clone()
        };
        draft.mark_edited_cas(
            &name,
            &goal,
            criteria,
            sources,
            parameters,
            &model_policy,
            provider_profile_ref,
            budget_micros,
            policy_refs,
        );
    }
    state.spaces.overview_meta.sync_guided_draft_cache();
}

fn submit_drawer(state: &mut TuiState, transport: Transport<'_>) {
    let apply_precond_err = guided_apply_precondition_error(state);
    let ascii = state.capabilities.ascii_only;

    let Some(drawer) = state.command_drawer.as_mut() else {
        return;
    };
    if drawer.target == CommandFormTarget::Operation(OperationName::ApplyGuidedSetup)
        && let Some(err) = apply_precond_err
    {
        drawer.validation_error = Some(err.clone());
        state.status_line = format!("[BLOQUE] {}", ascii_fold_opt(ascii, &err));
        return;
    }
    if let Err(err) = validate_drawer_fields(&drawer.fields) {
        drawer.validation_error = Some(err.clone());
        state.status_line = format!(
            "[BLOQUE] Validation formulaire : {}",
            ascii_fold_opt(ascii, &err)
        );
        return;
    }
    if let CommandFormTarget::Operation(op) = drawer.target
        && let Err(err) = validate_command_preconditions(drawer, op)
    {
        drawer.validation_error = Some(err.clone());
        state.status_line = format!("[BLOQUE] {}", ascii_fold_opt(ascii, &err));
        return;
    }
    drawer.validation_error = None;

    match drawer.target {
        CommandFormTarget::GuidedDraftEdit => {
            sync_guided_edit_if_needed(state);
            state.command_drawer = None;
            state.status_line = ascii_fold_opt(
                ascii,
                "Modifications locales appliquées (w: Save · t: Validate · p: Preview)",
            );
        }
        CommandFormTarget::Operation(op) => dispatch_operation_drawer(state, op, transport),
    }
}

fn dispatch_operation_drawer(state: &mut TuiState, op: OperationName, transport: Transport<'_>) {
    let pool = state.spaces.settings.execution_pool.clone();
    let connection = state.connection.clone();
    let authority_generation = state.authority_generation;
    let backup_entries = state.spaces.terminals.backup_entries.clone();
    let Some(drawer) = state.command_drawer.as_mut() else {
        return;
    };
    let (project_id, aggregate_id, expected_revision, payload) =
        build_command_envelope_parts(&pool, drawer, op);
    drawer.project_id = project_id;
    drawer.aggregate_id = aggregate_id;
    drawer.expected_revision = expected_revision;

    if drawer.requires_confirmation {
        let (confirm_label, confirm_consequence) = if op == OperationName::RestoreBackup {
            let validation = backup_entries
                .iter()
                .find(|b| b.backup_id == aggregate_id.to_string())
                .map_or("inconnue", |b| b.validation_status.as_str());
            (
                format!("{aggregate_id} (validation: {validation})"),
                String::from(
                    "Restauration de sauvegarde : maintenance exclusive + nouvelle lignée",
                ),
            )
        } else {
            (aggregate_id.to_string(), drawer.summary.clone())
        };
        let confirm = PendingConfirmation::new(
            op,
            confirm_label,
            confirm_consequence,
            project_id,
            aggregate_id,
            expected_revision,
            payload,
        );
        state.status_line = confirm.banner_line();
        drawer.pending_confirm = Some(confirm);
        return;
    }

    match dispatch_tracked_command(
        &connection,
        authority_generation,
        drawer.tracked_command.as_ref(),
        transport,
        CommandTarget {
            operation: op,
            label: aggregate_id.to_string(),
            project_id,
            aggregate_id,
            expected_revision,
        },
        payload,
    ) {
        DispatchAttempt::Sent(tracked) => {
            drawer.last_ipc_error = None;
            drawer.validation_error = None;
            state.status_line = tracked.status_line();
            drawer.tracked_command = Some(*tracked);
        }
        DispatchAttempt::Blocked(reason) => {
            drawer.validation_error = Some(reason.clone());
            state.status_line = reason;
        }
    }
}

fn validate_command_preconditions(
    drawer: &CommandFormState,
    op: OperationName,
) -> Result<(), String> {
    let map = field_map(&drawer.fields);
    let resolved_agg = match op {
        OperationName::AssignTask => uuid_or(&map, "task_id", drawer.aggregate_id),
        OperationName::SaveWorkflowDraft | OperationName::SaveAutomationDraft => {
            uuid_or(&map, "draft_id", drawer.aggregate_id)
        }
        _ => drawer.aggregate_id,
    };
    if matches!(
        op,
        OperationName::ReviseProject
            | OperationName::SaveWorkflowDraft
            | OperationName::SaveAutomationDraft
            | OperationName::AssignTask
    ) && resolved_agg.is_nil()
    {
        return Err(String::from(
            "cible réelle manquante dans le contexte actif",
        ));
    }
    if op == OperationName::CreateRun
        && str_or(&map, "source_kind", "workflow_version") == "automation_version"
        && opt_str(&map, "data_revision_ref").is_none()
    {
        return Err(String::from(
            "Référence CSV immuable requise pour automation_version",
        ));
    }
    if op == OperationName::CreateAgent {
        let keys: &[&str] = match str_or(&map, "mode", "task_worker").as_str() {
            "bootstrap_project_leader" => &["role_binding_ref", "objective"],
            "operator_delegation" => &[
                "mission_id",
                "organization_parent_id",
                "owner_agent_id",
                "scope_ref",
                "role_binding_ref",
                "objective",
            ],
            _ => &["mission_id", "task_id"],
        };
        for key in keys {
            if opt_str(&map, key).is_none() {
                return Err(format!("champ requis pour cette création : {key}"));
            }
        }
    }
    if op == OperationName::AcquireTerminal
        && map.get("mode").map(String::as_str) == Some("registered")
    {
        let tid = opt_str(&map, "terminal_id").and_then(|s| s.parse::<Uuid>().ok());
        let prun = opt_str(&map, "process_run_uuid").and_then(|s| s.parse::<Uuid>().ok());
        if tid.is_none_or(|u| u.is_nil()) || prun.is_none_or(|u| u.is_nil()) {
            return Err(String::from(
                "terminal_id et process_run_uuid non nuls requis en mode registered",
            ));
        }
    }
    if op == OperationName::StopProcess
        && opt_str(&map, "terminal_id").is_none()
        && drawer.aggregate_id.is_nil()
    {
        return Err(String::from("UUID terminal cible requis"));
    }
    if op == OperationName::ValidateBackup
        && opt_str(&map, "backup_id").is_none()
        && opt_str(&map, "manifest_path").is_none()
    {
        return Err(String::from("backup_id ou manifest_path requis"));
    }
    if op == OperationName::RefreshResource
        && opt_str(&map, "connector_account_id").is_none()
        && opt_str(&map, "resource_id").is_none()
    {
        return Err(String::from("connector_account_id ou resource_id requis"));
    }
    if op == OperationName::RequestSkillEvaluation
        && opt_str(&map, "draft_id").is_none()
        && opt_str(&map, "registry_version_id").is_none()
    {
        return Err(String::from("draft_id ou registry_version_id requis"));
    }
    Ok(())
}

fn validate_drawer_fields(fields: &[CommandFormField]) -> Result<(), String> {
    let bootstrap = fields
        .iter()
        .any(|f| f.key == "mode" && f.value == "bootstrap_project_leader");
    let delegation = fields
        .iter()
        .any(|f| f.key == "mode" && f.value == "operator_delegation");
    for field in fields {
        if delegation && matches!(field.key, "task_id" | "task_revision") {
            continue;
        }
        if bootstrap
            && matches!(
                field.key,
                "mission_id" | "mission_revision" | "task_id" | "task_revision"
            )
        {
            continue;
        }
        let trimmed = field.value.trim();
        if field.required && trimmed.is_empty() {
            return Err(format!("champ obligatoire manquant : {}", field.label));
        }
        if trimmed.is_empty() {
            continue;
        }
        match field.kind {
            FieldKind::Uuid => {
                let u = Uuid::parse_str(trimmed)
                    .map_err(|_| format!("{} doit être un UUID valide", field.label))?;
                if field.required && u.is_nil() {
                    return Err(format!("{} ne peut pas être nul", field.label));
                }
            }
            FieldKind::Sha256 => {
                let hex = trimmed
                    .strip_prefix("sha256:")
                    .ok_or_else(|| format!("{} doit commencer par sha256:", field.label))?;
                if hex.len() != 64 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                    return Err(format!(
                        "{} doit contenir exactement 64 hex minuscules après sha256:",
                        field.label
                    ));
                }
            }
            FieldKind::GitOid => {
                let valid_len = trimmed.len() == 40 || trimmed.len() == 64;
                let valid_hex = trimmed
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
                let all_zero = trimmed.bytes().all(|b| b == b'0');
                if !valid_len || !valid_hex || all_zero {
                    return Err(format!(
                        "{} doit être un OID Git hex valide (40 ou 64 car., non nul)",
                        field.label
                    ));
                }
            }
            FieldKind::JsonObject => {
                serde_json::from_str::<Map<String, Value>>(trimmed)
                    .map_err(|_| format!("{} doit être un objet JSON valide", field.label))?;
            }
            FieldKind::Int { min, max } => {
                let n = trimmed
                    .parse::<i64>()
                    .map_err(|_| format!("{} doit être un entier", field.label))?;
                if !(min..=max).contains(&n) {
                    return Err(format!("{} hors plage [{min}..={max}]", field.label));
                }
            }
            FieldKind::Bool => {
                if !matches!(trimmed, "true" | "false") {
                    return Err(format!("{} doit valoir true ou false", field.label));
                }
            }
            FieldKind::Enum(opts) => {
                if !opts.contains(&trimmed) {
                    return Err(format!(
                        "{} invalide (attendu : {})",
                        field.label,
                        opts.join("/")
                    ));
                }
            }
            FieldKind::Text => {}
            FieldKind::CsvList => {
                if field.required && parse_csv(trimmed).is_empty() {
                    return Err(format!(
                        "{} requiert au moins une valeur non vide",
                        field.label
                    ));
                }
            }
        }
    }
    Ok(())
}

// SPDX-License-Identifier: Apache-2.0
//! Tiroir/formulaire interactif 100 % clavier pour les mutations client (`FUN-002`, `FUN-004`,
//! `58` groupes `PAR-*`) : édition guidée `Q-20` et exécution typée des `107` commandes client
//! hors import secret (`BeginSecretImport` restant géré par [`crate::state::InputMode::SecretEntry`]).

use std::collections::BTreeMap;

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
use crate::spaces::settings::{
    ExecutionPoolView, build_set_provider_profile_payload, canonical_connector_auth_mode,
    canonical_connector_client_profile, provider_profile_preset,
};
use crate::spaces::theme::{
    CommandTarget, ConfirmStep, DispatchAttempt, PendingConfirmation, TrackedMutation,
    ascii_fold_opt, dispatch_tracked_command, draw_confirmation_overlay, format_ipc_error,
    ovpt_accent_style, ovpt_muted_style, request_query, sanitize_lines, step_confirmation,
};
use crate::spaces::{KeyFlow, Transport, fit};
use crate::state::TuiState;
use crate::ui::border_set;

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
    let criteria = parse_csv(map.get("completion_criteria").map_or("", String::as_str));
    let sources = parse_csv(map.get("sources").map_or("", String::as_str));
    let model_policy = map
        .get("model_policy")
        .cloned()
        .unwrap_or_else(|| String::from("forbidden"));

    if let Some(draft) = state.spaces.overview_meta.guided_draft.as_mut() {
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

// ---------------------------------------------------------------------------
// Constructeurs concis de champs & lecture contextuelle
// ---------------------------------------------------------------------------

fn txt(
    key: &'static str,
    label: &'static str,
    value: &str,
    required: bool,
    help: &'static str,
) -> CommandFormField {
    CommandFormField {
        key,
        label,
        kind: FieldKind::Text,
        required,
        value: value.to_owned(),
        cursor: grapheme_count(value),
        edited_by_user: false,
        help,
    }
}

fn uuid_f(
    key: &'static str,
    label: &'static str,
    value: &str,
    required: bool,
    help: &'static str,
) -> CommandFormField {
    CommandFormField {
        key,
        label,
        kind: FieldKind::Uuid,
        required,
        value: value.to_owned(),
        cursor: grapheme_count(value),
        edited_by_user: false,
        help,
    }
}

fn sha_f(
    key: &'static str,
    label: &'static str,
    value: &str,
    required: bool,
    help: &'static str,
) -> CommandFormField {
    CommandFormField {
        key,
        label,
        kind: FieldKind::Sha256,
        required,
        value: value.to_owned(),
        cursor: grapheme_count(value),
        edited_by_user: false,
        help,
    }
}

fn oid_f(
    key: &'static str,
    label: &'static str,
    value: &str,
    required: bool,
    help: &'static str,
) -> CommandFormField {
    CommandFormField {
        key,
        label,
        kind: FieldKind::GitOid,
        required,
        value: value.to_owned(),
        cursor: grapheme_count(value),
        edited_by_user: false,
        help,
    }
}

fn json_f(
    key: &'static str,
    label: &'static str,
    value: &str,
    required: bool,
    help: &'static str,
) -> CommandFormField {
    CommandFormField {
        key,
        label,
        kind: FieldKind::JsonObject,
        required,
        value: value.to_owned(),
        cursor: grapheme_count(value),
        edited_by_user: false,
        help,
    }
}

fn int_f(
    key: &'static str,
    label: &'static str,
    value: i64,
    min: i64,
    max: i64,
    required: bool,
    help: &'static str,
) -> CommandFormField {
    let val = value.to_string();
    let cursor = grapheme_count(&val);
    CommandFormField {
        key,
        label,
        kind: FieldKind::Int { min, max },
        required,
        value: val,
        cursor,
        edited_by_user: false,
        help,
    }
}

fn opt_int_f(
    key: &'static str,
    label: &'static str,
    value: &str,
    min: i64,
    max: i64,
    help: &'static str,
) -> CommandFormField {
    CommandFormField {
        key,
        label,
        kind: FieldKind::Int { min, max },
        required: false,
        value: value.to_owned(),
        cursor: grapheme_count(value),
        edited_by_user: false,
        help,
    }
}

fn bool_f(
    key: &'static str,
    label: &'static str,
    value: bool,
    help: &'static str,
) -> CommandFormField {
    let val = if value {
        String::from("true")
    } else {
        String::from("false")
    };
    let cursor = grapheme_count(&val);
    CommandFormField {
        key,
        label,
        kind: FieldKind::Bool,
        required: true,
        value: val,
        cursor,
        edited_by_user: false,
        help,
    }
}

fn enum_f(
    key: &'static str,
    label: &'static str,
    value: &str,
    opts: &'static [&'static str],
    help: &'static str,
) -> CommandFormField {
    CommandFormField {
        key,
        label,
        kind: FieldKind::Enum(opts),
        required: true,
        value: value.to_owned(),
        cursor: grapheme_count(value),
        edited_by_user: false,
        help,
    }
}

fn csv_f(
    key: &'static str,
    label: &'static str,
    value: &str,
    required: bool,
    help: &'static str,
) -> CommandFormField {
    CommandFormField {
        key,
        label,
        kind: FieldKind::CsvList,
        required,
        value: value.to_owned(),
        cursor: grapheme_count(value),
        edited_by_user: false,
        help,
    }
}

fn field_map(fields: &[CommandFormField]) -> BTreeMap<&'static str, String> {
    fields
        .iter()
        .map(|f| (f.key, f.value.trim().to_owned()))
        .collect()
}

fn parse_csv(raw: &str) -> Vec<String> {
    raw.split([',', '\n', '\r'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn str_or(map: &BTreeMap<&'static str, String>, key: &'static str, fallback: &str) -> String {
    map.get(key)
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| fallback.to_owned())
}

fn opt_str(map: &BTreeMap<&'static str, String>, key: &'static str) -> Option<String> {
    map.get(key).filter(|s| !s.is_empty()).cloned()
}

fn int_or(map: &BTreeMap<&'static str, String>, key: &'static str, fallback: i64) -> i64 {
    map.get(key)
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(fallback)
}

fn u64_or(map: &BTreeMap<&'static str, String>, key: &'static str, fallback: u64) -> u64 {
    map.get(key)
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(fallback)
}

fn bool_or(map: &BTreeMap<&'static str, String>, key: &'static str, fallback: bool) -> bool {
    match map.get(key).map(String::as_str) {
        Some("true") => true,
        Some("false") => false,
        _ => fallback,
    }
}

fn uuid_or(map: &BTreeMap<&'static str, String>, key: &'static str, fallback: Uuid) -> Uuid {
    map.get(key)
        .and_then(|s| Uuid::parse_str(s).ok())
        .filter(|u| !u.is_nil())
        .unwrap_or(fallback)
}

fn opt_uuid_str(id: Option<Uuid>) -> String {
    id.filter(|u| !u.is_nil())
        .map_or_else(String::new, |u| u.to_string())
}

fn opt_project(state: &TuiState) -> Option<ProjectId> {
    state.spaces.overview.selected_project
}

fn ctx_project_rev(state: &TuiState, pid: Option<ProjectId>) -> Revision {
    let Some(pid) = pid else {
        return Revision::new(1);
    };
    state
        .spaces
        .overview
        .projects
        .iter()
        .find(|p| p.project_id == pid)
        .map_or(Revision::new(1), |p| p.revision)
}

fn opt_mission(state: &TuiState) -> Option<(Uuid, Revision)> {
    state
        .spaces
        .overview
        .missions
        .iter()
        .find(|m| Some(m.mission_id) == state.spaces.overview.selected_mission)
        .or_else(|| state.spaces.overview.missions.first())
        .map(|m| (m.mission_id.as_uuid(), m.revision))
}

fn opt_distinct_consumer_mission(state: &TuiState, producer: Option<Uuid>) -> Option<Uuid> {
    state
        .spaces
        .overview
        .missions
        .iter()
        .map(|m| m.mission_id.as_uuid())
        .find(|id| Some(*id) != producer)
}

fn opt_run(state: &TuiState) -> Option<(Uuid, Revision)> {
    state
        .workflows
        .selected_run()
        .map(|(_, r, rev)| (r.as_uuid(), rev))
}

fn ctx_repo_id(state: &TuiState) -> String {
    state
        .spaces
        .workspaces
        .repo_id
        .as_deref()
        .or_else(|| {
            state
                .spaces
                .workspaces
                .repositories
                .first()
                .map(String::as_str)
        })
        .unwrap_or("")
        .to_owned()
}

fn ctx_lineage(state: &TuiState) -> Uuid {
    state
        .authority_generation
        .map_or_else(Uuid::nil, |a| a.as_uuid())
}

// ---------------------------------------------------------------------------
// Spécifications des 107 commandes client (`FUN-004`, 58 PAR-*)
// ---------------------------------------------------------------------------

fn dynamic_summary_for(state: &TuiState, op: OperationName) -> Option<String> {
    match op {
        OperationName::ValidateBackup => state
            .spaces
            .terminals
            .selected_backup_entry()
            .map(|b| {
                format!(
                    "Sauvegarde sélectionnée : {} [validation: {}] — vérifier intégrité du manifeste",
                    b.backup_id, b.validation_status
                )
            }),
        OperationName::RestoreBackup => state
            .spaces
            .terminals
            .selected_backup_entry()
            .map(|b| {
                format!(
                    "Sauvegarde sélectionnée : {} [validation: {}] (maintenance exclusive + nouvelle lignée)",
                    b.backup_id, b.validation_status
                )
            }),
        OperationName::ResolveActionApproval => state
            .spaces
            .terminals
            .selected_approval_entry()
            .map(|a| {
                format!(
                    "Approbation : {} | cible {} | raison: {} (rev {})",
                    a.approval_scope,
                    a.scope_key,
                    a.reason,
                    a.revision.as_u64()
                )
            }),
        _ => None,
    }
}

fn build_spec(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    spec_projects(state, op)
        .or_else(|| spec_goal_create(state, op))
        .or_else(|| spec_goal_revise(state, op))
        .or_else(|| spec_goal_decision(state, op))
        .or_else(|| spec_mission_assign_or_state(state, op))
        .or_else(|| spec_mission_revise(state, op))
        .or_else(|| spec_mission_decision(state, op))
        .or_else(|| spec_guided_setup_create(state, op))
        .or_else(|| spec_guided_setup_save(state, op))
        .or_else(|| spec_guided_setup_verify_apply(state, op))
        .or_else(|| build_spec_ops(state, op))
}

fn build_spec_ops(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    spec_prepare_integration(state, op)
        .or_else(|| spec_workspace_publish_and_retire(state, op))
        .or_else(|| spec_workspace_dependency(state, op))
        .or_else(|| spec_agent_assign(state, op))
        .or_else(|| spec_agent_control(state, op))
        .or_else(|| spec_conversations(state, op))
        .or_else(|| spec_workflow_draft_edit(state, op))
        .or_else(|| spec_workflow_draft_verify(state, op))
        .or_else(|| spec_workflow_publish(state, op))
        .or_else(|| spec_run_lifecycle(state, op))
        .or_else(|| spec_run_decisions(state, op))
        .or_else(|| spec_run_controls(state, op))
        .or_else(|| spec_automation_draft_edit(state, op))
        .or_else(|| spec_automation_draft_eval(state, op))
        .or_else(|| spec_automation_design_pub(state, op))
        .or_else(|| spec_automation_versions(state, op))
        .or_else(|| spec_automation_data(state, op))
        .or_else(|| spec_skill_drafts(state, op))
        .or_else(|| spec_skill_eval_pub(state, op))
        .or_else(|| spec_role_drafts(state, op))
        .or_else(|| spec_role_versions(state, op))
        .or_else(|| spec_knowledge_intent(state, op))
        .or_else(|| spec_knowledge_decision(state, op))
        .or_else(|| spec_knowledge_receipt(state, op))
        .or_else(|| spec_knowledge_index_assign(state, op))
        .or_else(|| spec_knowledge_watch_refresh(state, op))
        .or_else(|| spec_reports(state, op))
        .or_else(|| spec_terminal_acquire(state, op))
        .or_else(|| spec_terminal_input(state, op))
        .or_else(|| spec_terminal_resize_release(state, op))
        .or_else(|| spec_terminals_process(state, op))
        .or_else(|| spec_connectors(state, op))
        .or_else(|| spec_providers(state, op))
        .or_else(|| spec_policy_and_settings(state, op))
        .or_else(|| spec_secrets_specs(state, op))
        .or_else(|| spec_action_approval_spec(state, op))
        .or_else(|| spec_action_reconcile_outcome(state, op))
        .or_else(|| spec_authority_subjects(state, op))
        .or_else(|| spec_declassification(state, op))
        .or_else(|| spec_backups(state, op))
        .or_else(|| spec_admin_ops(state, op))
}

fn spec_projects(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let proj_rev = ctx_project_rev(state, pid);
    let fresh = crate::backend::fresh_uuid();

    Some(match op {
        OperationName::CreateProject => {
            let new_pid = ProjectId::from_uuid(fresh);
            CommandSpec {
                summary: "Créer un nouveau projet avec nom et poids d'ordonnancement (1..=10)",
                project_id: Some(new_pid),
                aggregate_id: new_pid.as_uuid(),
                expected_revision: Revision::INITIAL,
                requires_confirmation: false,
                fields: vec![
                    txt(
                        "name",
                        "Nom du projet",
                        "Nouveau projet",
                        true,
                        "Obligatoire non vide",
                    ),
                    int_f(
                        "weight",
                        "Poids (1..10)",
                        5,
                        1,
                        10,
                        true,
                        "Priorité relative du projet",
                    ),
                ],
            }
        }
        OperationName::ReviseProject => {
            let meta = pid.and_then(|p| state.spaces.overview.project_details.get(&p));
            let name = pid
                .and_then(|id| {
                    state
                        .spaces
                        .overview
                        .projects
                        .iter()
                        .find(|p| p.project_id == id)
                })
                .map_or("", |p| p.name.as_str());
            let description = meta.map_or("", |m| m.description.as_str());
            let weight = meta.map_or(5, |m| m.weight);
            let root = meta
                .and_then(|m| m.primary_root_path.as_deref())
                .unwrap_or("");
            CommandSpec {
                summary: "Réviser nom, description et poids du projet sélectionné",
                project_id: pid,
                aggregate_id: pid.map_or_else(Uuid::nil, |id| id.as_uuid()),
                expected_revision: proj_rev,
                requires_confirmation: false,
                fields: vec![
                    txt("name", "Nom du projet", name, true, "Nom mis à jour"),
                    txt(
                        "description",
                        "Description",
                        description,
                        false,
                        "Texte descriptif",
                    ),
                    int_f(
                        "weight",
                        "Poids (1..10)",
                        weight,
                        1,
                        10,
                        true,
                        "Entier 1..=10",
                    ),
                    txt(
                        "adopt_workspace_path",
                        "Ajouter un espace local",
                        "",
                        false,
                        "Chemin absolu à déclarer et adopter explicitement",
                    ),
                    txt(
                        "primary_root_path",
                        "Racine principale",
                        root,
                        false,
                        "Chemin absolu optionnel",
                    ),
                ],
            }
        }
        _ => return None,
    })
}

fn spec_goal_create(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::CreateGoal {
        return None;
    }
    let pid = opt_project(state);
    let fresh = crate::backend::fresh_uuid();
    Some(CommandSpec {
        summary: "Créer un goal rattaché au projet actif",
        project_id: pid,
        aggregate_id: fresh,
        expected_revision: Revision::INITIAL,
        requires_confirmation: false,
        fields: vec![
            txt(
                "title",
                "Titre du goal",
                "Objectif principal V1",
                true,
                "Mandat non vide",
            ),
            enum_f(
                "completion_policy",
                "Politique clôture",
                "mechanical",
                &["mechanical", "human", "owner_agent"],
                "Condition de fin",
            ),
            txt(
                "definition_ref",
                "Référence définition",
                "goal.v1",
                true,
                "Ex. goal.v1",
            ),
            csv_f(
                "criteria",
                "Critères de fin",
                "Preuves vérifiées",
                false,
                "Séparés par virgules",
            ),
            int_f(
                "priority",
                "Priorité (1..10)",
                5,
                1,
                10,
                true,
                "Entier 1..=10",
            ),
        ],
    })
}

fn spec_goal_revise(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::ReviseGoal {
        return None;
    }
    let goal = state
        .spaces
        .overview_meta
        .goals
        .get(state.spaces.overview_meta.selected_goal);
    let pid = goal
        .and_then(|g| g.project_id)
        .or_else(|| opt_project(state));
    let gid = goal.and_then(|g| g.goal_id.parse::<Uuid>().ok());
    let rev = goal.map_or(Revision::new(1), |g| g.revision);
    let def_ref = goal
        .and_then(|g| state.spaces.overview_meta.goal_definitions.get(&g.goal_id))
        .map_or("", String::as_str);
    let policy = goal.map_or("mechanical", |g| g.completion_policy.as_str());
    Some(CommandSpec {
        summary: "Réviser le goal sélectionné sans affecter les runs engagés",
        project_id: pid,
        aggregate_id: gid.unwrap_or_else(Uuid::nil),
        expected_revision: rev,
        requires_confirmation: false,
        fields: vec![
            uuid_f(
                "goal_id",
                "ID du goal",
                &opt_uuid_str(gid),
                true,
                "UUID du goal cible",
            ),
            txt(
                "definition_ref",
                "Réf définition",
                def_ref,
                false,
                "Référence non vide (optionnelle)",
            ),
            enum_f(
                "completion_policy",
                "Politique clôture",
                policy,
                &["mechanical", "human", "owner_agent"],
                "Politique cible",
            ),
            txt(
                "reason",
                "Motif",
                "Révision opérateur TUI",
                true,
                "Justification",
            ),
        ],
    })
}

fn spec_goal_decision(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::RecordGoalDecision {
        return None;
    }
    let pid = opt_project(state);
    let goal = state
        .spaces
        .overview_meta
        .goals
        .get(state.spaces.overview_meta.selected_goal);
    let gid = goal.and_then(|g| g.goal_id.parse::<Uuid>().ok());
    let rev = goal.map_or(Revision::new(1), |g| g.revision);
    Some(CommandSpec {
        summary: "Enregistrer une décision humaine explicite sur un goal",
        project_id: pid,
        aggregate_id: gid.unwrap_or_else(Uuid::nil),
        expected_revision: rev,
        requires_confirmation: true,
        fields: vec![
            uuid_f(
                "subject_id",
                "ID du goal",
                &opt_uuid_str(gid),
                true,
                "UUID du goal",
            ),
            enum_f(
                "verdict",
                "Verdict",
                "accept",
                &["accept", "rework", "escalate", "fail", "approved"],
                "Décision typée",
            ),
            int_f(
                "criteria_revision",
                "Rév critères",
                1,
                1,
                999_999,
                true,
                "Révision critères",
            ),
            int_f(
                "reviewed_revision",
                "Rév revue",
                1,
                1,
                999_999,
                true,
                "Révision examinée",
            ),
            bool_f(
                "confirmed_explicitly",
                "Confirmation explicite",
                true,
                "true requis",
            ),
            txt(
                "reason",
                "Motif",
                "Décision humaine TUI",
                true,
                "Justification",
            ),
        ],
    })
}

fn spec_mission_assign_or_state(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let mission = opt_mission(state);
    let mission_id = mission.map(|(id, _)| id);
    let mission_rev = mission.map_or(Revision::new(1), |(_, r)| r);
    let fresh = crate::backend::fresh_uuid();

    Some(match op {
        OperationName::AssignMission => CommandSpec {
            summary: "Affecter une nouvelle mission sur le projet actif",
            project_id: pid,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: false,
            fields: vec![
                enum_f(
                    "completion_policy",
                    "Politique clôture",
                    "mechanical",
                    &["mechanical", "human", "owner_agent"],
                    "Politique de clôture",
                ),
                enum_f(
                    "state",
                    "État initial",
                    "active",
                    &["active", "ready"],
                    "État initial",
                ),
                uuid_f(
                    "goal_id",
                    "ID du goal lié",
                    "",
                    false,
                    "UUID optionnel du goal",
                ),
            ],
        },
        OperationName::PauseMission
        | OperationName::ResumeMission
        | OperationName::CancelMission => CommandSpec {
            summary: "Demander une transition d'état sur la mission sélectionnée",
            project_id: pid,
            aggregate_id: mission_id.unwrap_or_else(Uuid::nil),
            expected_revision: mission_rev,
            requires_confirmation: op == OperationName::CancelMission,
            fields: vec![
                uuid_f(
                    "mission_id",
                    "ID mission",
                    &opt_uuid_str(mission_id),
                    true,
                    "UUID mission",
                ),
                txt(
                    "reason",
                    "Motif",
                    "Transition demandée par l'opérateur",
                    false,
                    "Motif optionnel",
                ),
            ],
        },
        _ => return None,
    })
}

fn spec_mission_revise(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::ReviseMission {
        return None;
    }
    let pid = opt_project(state);
    let mission = opt_mission(state);
    let mission_id = mission.map(|(id, _)| id);
    let mission_rev = mission.map_or(Revision::new(1), |(_, r)| r);
    Some(CommandSpec {
        summary: "Réviser le mandat ou la politique de la mission sélectionnée",
        project_id: pid,
        aggregate_id: mission_id.unwrap_or_else(Uuid::nil),
        expected_revision: mission_rev,
        requires_confirmation: false,
        fields: vec![
            uuid_f(
                "mission_id",
                "ID mission",
                &opt_uuid_str(mission_id),
                true,
                "UUID mission",
            ),
            uuid_f(
                "leader_agent_id",
                "Agent leader",
                "",
                false,
                "UUID agent leader optionnel",
            ),
            enum_f(
                "completion_policy",
                "Politique clôture",
                "mechanical",
                &["mechanical", "human", "owner_agent"],
                "Politique",
            ),
            txt(
                "reason",
                "Motif",
                "Révision mandat depuis TUI",
                true,
                "Justification",
            ),
        ],
    })
}

fn spec_mission_decision(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::RecordMissionDecision {
        return None;
    }
    let pid = opt_project(state);
    let mission = opt_mission(state);
    let mission_id = mission.map(|(id, _)| id);
    let mission_rev = mission.map_or(Revision::new(1), |(_, r)| r);
    Some(CommandSpec {
        summary: "Enregistrer une décision explicite sur la mission sélectionnée",
        project_id: pid,
        aggregate_id: mission_id.unwrap_or_else(Uuid::nil),
        expected_revision: mission_rev,
        requires_confirmation: true,
        fields: vec![
            uuid_f(
                "subject_id",
                "ID mission",
                &opt_uuid_str(mission_id),
                true,
                "UUID mission",
            ),
            enum_f(
                "verdict",
                "Verdict",
                "accept",
                &["accept", "rework", "escalate", "fail", "approved"],
                "Verdict",
            ),
            int_f(
                "criteria_revision",
                "Rév critères",
                1,
                1,
                999_999,
                true,
                "Révision critères",
            ),
            int_f(
                "reviewed_revision",
                "Rév revue",
                1,
                1,
                999_999,
                true,
                "Révision examinée",
            ),
            bool_f(
                "confirmed_explicitly",
                "Confirmation explicite",
                true,
                "true requis",
            ),
            txt(
                "reason",
                "Motif",
                "Décision mission TUI",
                true,
                "Justification",
            ),
        ],
    })
}

fn spec_guided_setup_create(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::CreateGuidedSetupDraft {
        return None;
    }
    let fresh = crate::backend::fresh_uuid();
    let tpl = state
        .spaces
        .overview_meta
        .templates
        .get(state.spaces.overview_meta.selected_template);
    let tid = tpl.map_or("template.reconcile-csv", |t| t.id.as_str());
    let title = tpl.map_or("Rapprocher deux CSV", |t| t.title.as_str());
    let policy = tpl.map_or("forbidden", |t| t.model_policy.as_str());
    Some(CommandSpec {
        summary: "Créer un brouillon de démarrage guidé Q-20",
        project_id: state.spaces.overview.selected_project,
        aggregate_id: fresh,
        expected_revision: Revision::INITIAL,
        requires_confirmation: false,
        fields: vec![
            txt(
                "template_id",
                "Template Q-20",
                tid,
                true,
                "Ex. template.reconcile-csv",
            ),
            txt("name", "Nom", title, true, "Libellé du brouillon"),
            txt("goal", "Objectif", title, true, "Objectif non vide requis"),
            csv_f(
                "completion_criteria",
                "Critères de fin",
                "Preuves enregistrées",
                true,
                "Séparés par virgules",
            ),
            enum_f(
                "model_policy",
                "Politique modèle",
                policy,
                &["forbidden", "allowed_bounded"],
                "forbidden = Replay",
            ),
        ],
    })
}

fn guided_draft_content_fields(draft: Option<&GuidedSetupDraftState>) -> Vec<CommandFormField> {
    let params_val = draft
        .and_then(|d| d.parameters.as_ref())
        .map_or_else(String::new, |p| {
            serde_json::to_string(&Value::Object(p.clone())).unwrap_or_default()
        });
    let budget_val = draft
        .and_then(|d| d.budget_micros)
        .map_or_else(String::new, |b| b.to_string());
    let criteria_val = draft
        .filter(|d| !d.completion_criteria.is_empty())
        .map_or_else(
            || String::from("Preuves enregistrées"),
            |d| d.completion_criteria.join(", "),
        );
    let sources_val = draft.map_or_else(String::new, |d| d.sources.join(", "));
    let policies_val = draft.map_or_else(String::new, |d| d.policy_refs.join(", "));
    vec![
        txt(
            "name",
            "Nom du brouillon",
            draft.map_or("Rapprocher deux CSV", |d| d.name.as_str()),
            true,
            "Libellé lisible",
        ),
        txt(
            "goal",
            "Objectif (goal)",
            draft.map_or("Rapprocher deux CSV", |d| d.goal.as_str()),
            true,
            "Obligatoire pour ValidateGuidedSetup",
        ),
        csv_f(
            "completion_criteria",
            "Critères de fin",
            &criteria_val,
            true,
            "Séparés par des virgules",
        ),
        csv_f(
            "sources",
            "Sources déclarées",
            &sources_val,
            false,
            "Chemins/connecteurs séparés par virgules",
        ),
        enum_f(
            "model_policy",
            "Politique modèle",
            draft.map_or("forbidden", |d| d.model_policy.as_str()),
            &["forbidden", "allowed_bounded"],
            "forbidden = Replay sans appel modèle",
        ),
        json_f(
            "parameters",
            "Paramètres (JSON)",
            &params_val,
            false,
            "Objet JSON {} (vide = aucun)",
        ),
        txt(
            "provider_profile_ref",
            "Profil fournisseur",
            draft
                .and_then(|d| d.provider_profile_ref.as_deref())
                .unwrap_or(""),
            false,
            "Référence profil si modèle autorisé",
        ),
        opt_int_f(
            "budget_micros",
            "Budget (micro-USD)",
            &budget_val,
            0,
            i64::MAX,
            "Plafond micro-USD >= 0 ou vide",
        ),
        csv_f(
            "policy_refs",
            "Politiques (policy_refs)",
            &policies_val,
            false,
            "Références séparées par des virgules",
        ),
    ]
}

fn spec_guided_setup_save(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::SaveGuidedSetupDraft {
        return None;
    }
    let draft = state.spaces.overview_meta.guided_draft.as_ref();
    let did = draft.and_then(|d| d.draft_id);
    let rev = draft.map_or(Revision::new(1), |d| d.expected_revision);
    let mut fields = vec![uuid_f(
        "draft_id",
        "ID brouillon",
        &opt_uuid_str(did),
        true,
        "UUID du brouillon",
    )];
    fields.extend(guided_draft_content_fields(draft));
    Some(CommandSpec {
        summary: "Enregistrer une révision du brouillon guidé (invalide validation/aperçu)",
        project_id: draft
            .and_then(|d| d.project_id)
            .or_else(|| opt_project(state)),
        aggregate_id: did.unwrap_or_else(Uuid::nil),
        expected_revision: rev,
        requires_confirmation: false,
        fields,
    })
}

fn spec_guided_setup_verify_apply(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    match op {
        OperationName::ValidateGuidedSetup => Some(spec_guided_setup_validate(state)),
        OperationName::ApplyGuidedSetup => Some(spec_guided_setup_apply(state)),
        _ => None,
    }
}

fn spec_guided_setup_validate(state: &TuiState) -> CommandSpec {
    let draft = state.spaces.overview_meta.guided_draft.as_ref();
    let did = draft.and_then(|d| d.draft_id);
    let rev = draft.map_or(Revision::new(1), |d| d.expected_revision);
    CommandSpec {
        summary: "Valider le brouillon guidé pour produire validation_id",
        project_id: draft
            .and_then(|d| d.project_id)
            .or_else(|| opt_project(state)),
        aggregate_id: did.unwrap_or_else(Uuid::nil),
        expected_revision: rev,
        requires_confirmation: false,
        fields: vec![
            uuid_f(
                "draft_id",
                "ID brouillon",
                &opt_uuid_str(did),
                true,
                "UUID du brouillon",
            ),
            txt(
                "template_id",
                "Template Q-20",
                draft.map_or("template.reconcile-csv", |d| d.template_id.as_str()),
                true,
                "Template attendu",
            ),
        ],
    }
}

fn spec_guided_setup_apply(state: &TuiState) -> CommandSpec {
    let draft = state.spaces.overview_meta.guided_draft.as_ref();
    let did_opt = draft.and_then(|d| d.draft_id);
    let did_str = did_opt.map_or_else(String::new, |d| d.to_string());
    let did = did_opt.unwrap_or_else(Uuid::nil);
    let rev = draft.map_or(Revision::INITIAL, |d| d.expected_revision);
    let vid = draft.and_then(|d| d.validation_id.as_deref()).unwrap_or("");
    let prev = draft
        .and_then(|d| d.preview_digest.as_deref())
        .unwrap_or("");
    let ch = draft.and_then(|d| d.content_hash.as_deref()).unwrap_or("");
    CommandSpec {
        summary: "Appliquer le brouillon validé et prévisualisé sans StartRun",
        project_id: draft
            .and_then(|d| d.project_id)
            .or_else(|| opt_project(state)),
        aggregate_id: did,
        expected_revision: rev,
        requires_confirmation: true,
        fields: vec![
            uuid_f("draft_id", "ID brouillon", &did_str, true, "UUID brouillon"),
            int_f(
                "draft_revision",
                "Révision brouillon",
                i64::try_from(rev.as_u64()).unwrap_or(0),
                0,
                999_999,
                true,
                "Révision exacte du brouillon validé",
            ),
            sha_f(
                "content_hash",
                "Empreinte contenu",
                ch,
                false,
                "sha256:... optionnel",
            ),
            txt(
                "template_id",
                "Template Q-20",
                draft.map_or("template.reconcile-csv", |d| d.template_id.as_str()),
                true,
                "Template",
            ),
            uuid_f(
                "validation_id",
                "validation_id",
                vid,
                true,
                "Obtenu via ValidateGuidedSetup + GetGuidedSetupValidation",
            ),
            sha_f(
                "preview_digest",
                "preview_digest",
                prev,
                true,
                "Obtenu via GetSetupPreview",
            ),
            enum_f(
                "model_policy",
                "Politique modèle",
                draft.map_or("forbidden", |d| d.model_policy.as_str()),
                &["forbidden", "allowed_bounded"],
                "Politique modèle",
            ),
        ],
    }
}

fn spec_prepare_integration(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::PrepareIntegration {
        return None;
    }
    let pid = opt_project(state);
    let mission_id = opt_mission(state).map(|(id, _)| id);
    let run_id = opt_run(state).map(|(id, _)| id);
    let repo_id = ctx_repo_id(state);
    let fresh = crate::backend::fresh_uuid();
    let target_ref = state
        .spaces
        .workspaces
        .integration
        .as_ref()
        .and_then(|i| i.managed_target_branch.clone())
        .unwrap_or_else(|| String::from("refs/heads/unleash-integration"));
    Some(CommandSpec {
        summary: "Préparer un candidat d'intégration Git sans checkout implicite",
        project_id: pid,
        aggregate_id: fresh,
        expected_revision: Revision::INITIAL,
        requires_confirmation: true,
        fields: vec![
            txt("repo_id", "ID dépôt", &repo_id, true, "Dépôt enregistré"),
            uuid_f(
                "mission_id",
                "Mission",
                &opt_uuid_str(mission_id),
                true,
                "UUID mission",
            ),
            uuid_f(
                "workflow_run_id",
                "Run",
                &opt_uuid_str(run_id),
                true,
                "UUID run",
            ),
            oid_f(
                "source_oid",
                "OID source",
                "",
                true,
                "40 ou 64 hex Git (non nul)",
            ),
            txt(
                "target_ref",
                "Ref cible",
                &target_ref,
                true,
                "refs/heads/...",
            ),
            oid_f(
                "expected_target_oid",
                "OID cible attendu",
                "",
                true,
                "40 ou 64 hex Git (non nul)",
            ),
            enum_f(
                "strategy",
                "Stratégie",
                "ff_only",
                &["ff_only", "merge_commit_or_ff", "rebase_then_ff"],
                "Stratégie Git",
            ),
        ],
    })
}

fn spec_workspace_publish_and_retire(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    match op {
        OperationName::PublishIntegration => Some(spec_publish_integration(state, pid)),
        OperationName::RetireWorktree => Some(spec_retire_worktree(state, pid)),
        _ => None,
    }
}

fn spec_publish_integration(state: &TuiState, pid: Option<ProjectId>) -> CommandSpec {
    let repo_id = ctx_repo_id(state);
    let integ_id = state
        .spaces
        .workspaces
        .integration
        .as_ref()
        .and_then(|i| i.integration_id.parse::<Uuid>().ok())
        .filter(|u| !u.is_nil());
    let target_ref = state
        .spaces
        .workspaces
        .integration
        .as_ref()
        .and_then(|i| i.managed_target_branch.clone())
        .unwrap_or_else(|| String::from("refs/heads/unleash-integration"));
    CommandSpec {
        summary: "Publier l'intégration préparée vers la référence cible",
        project_id: pid,
        aggregate_id: integ_id.unwrap_or_else(Uuid::nil),
        expected_revision: Revision::new(1),
        requires_confirmation: true,
        fields: vec![
            uuid_f(
                "candidate_id",
                "ID candidat",
                &opt_uuid_str(integ_id),
                true,
                "UUID candidat d'intégration",
            ),
            txt(
                "target_ref",
                "Ref cible",
                &target_ref,
                true,
                "refs/heads/...",
            ),
            txt("repo_id", "ID dépôt", &repo_id, false, "Dépôt"),
            txt(
                "reason",
                "Motif",
                "Publication TUI",
                false,
                "Motif optionnel",
            ),
        ],
    }
}

fn spec_retire_worktree(state: &TuiState, pid: Option<ProjectId>) -> CommandSpec {
    let wt = state
        .spaces
        .workspaces
        .worktrees
        .get(state.spaces.workspaces.selected_worktree);
    let wt_uuid = wt
        .and_then(|w| w.worktree_id.parse::<Uuid>().ok())
        .filter(|u| !u.is_nil());
    let wid_str = opt_uuid_str(wt_uuid);
    CommandSpec {
        summary: "Retirer proprement un worktree Git géré",
        project_id: pid,
        aggregate_id: wt_uuid.unwrap_or_else(Uuid::nil),
        expected_revision: wt.map_or(Revision::new(1), |w| w.revision),
        requires_confirmation: true,
        fields: vec![
            uuid_f(
                "worktree_id",
                "ID worktree",
                &wid_str,
                true,
                "UUID du worktree",
            ),
            txt(
                "path",
                "Chemin",
                wt.map_or("", |w| w.path.as_str()),
                false,
                "Chemin local",
            ),
            enum_f(
                "retention_policy",
                "Rétention branche",
                "keep_branch",
                &["keep_branch", "archive", "delete_if_merged"],
                "Politique",
            ),
            txt(
                "reason",
                "Motif",
                "Retrait demandé depuis TUI",
                false,
                "Justification",
            ),
        ],
    }
}

fn spec_workspace_dependency(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::RequestDependency {
        return None;
    }
    let pid = opt_project(state);
    let producer = opt_mission(state).map(|(id, _)| id);
    let consumer = opt_distinct_consumer_mission(state, producer);
    let fresh = crate::backend::fresh_uuid();
    Some(CommandSpec {
        summary: "Déclarer une dépendance inter-missions producteur -> consommateur",
        project_id: pid,
        aggregate_id: fresh,
        expected_revision: Revision::INITIAL,
        requires_confirmation: false,
        fields: vec![
            uuid_f(
                "producer_mission_id",
                "Mission productrice",
                &opt_uuid_str(producer),
                true,
                "UUID producteur",
            ),
            uuid_f(
                "consumer_mission_id",
                "Mission consommatrice",
                &opt_uuid_str(consumer),
                true,
                "UUID distinct",
            ),
            txt(
                "expected_resource_ref",
                "Ressource attendue",
                "artifact:build",
                true,
                "Référence livrable",
            ),
        ],
    })
}

fn spec_agent_assign(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let mission = opt_mission(state);
    let mission_id = mission.map(|(id, _)| id);
    let mission_rev = mission.map_or(Revision::new(1), |(_, r)| r);
    let agent = state
        .spaces
        .agents
        .entries
        .get(state.spaces.agents.selected_agent);
    let fresh = crate::backend::fresh_uuid();

    Some(match op {
        OperationName::CreateAgent => {
            let task = state.spaces.agents.ready_task.as_ref();
            let eff_mission = task.map(|t| t.mission_id.as_uuid()).or(mission_id);
            CommandSpec {
                summary: "Créer un agent logique et sa session durable sur une tâche prête",
                project_id: pid,
                aggregate_id: fresh,
                expected_revision: Revision::INITIAL,
                requires_confirmation: false,
                fields: agent_creation_fields(state, eff_mission, mission_rev),
            }
        }
        OperationName::AssignTask => {
            let aid = agent.and_then(|a| a.agent_id.parse::<Uuid>().ok());
            let tid_opt = state
                .spaces
                .agents
                .ready_task
                .as_ref()
                .map(|t| t.task_id)
                .filter(|u| !u.is_nil());
            CommandSpec {
                summary: "Affecter une tâche prête à un agent logique",
                project_id: pid,
                aggregate_id: tid_opt.unwrap_or_else(Uuid::nil),
                expected_revision: Revision::new(1),
                requires_confirmation: false,
                fields: vec![
                    uuid_f(
                        "task_id",
                        "ID tâche",
                        &opt_uuid_str(tid_opt),
                        true,
                        "UUID de la tâche prête",
                    ),
                    uuid_f(
                        "agent_id",
                        "ID agent",
                        &opt_uuid_str(aid),
                        true,
                        "UUID de l'agent",
                    ),
                ],
            }
        }
        _ => return None,
    })
}

fn agent_creation_fields(
    state: &TuiState,
    eff_mission: Option<Uuid>,
    mission_rev: Revision,
) -> Vec<CommandFormField> {
    let task = state.spaces.agents.ready_task.as_ref();
    let mut fields = agent_operator_fields(state);
    fields.extend([
        uuid_f(
            "mission_id",
            "Mission",
            &opt_uuid_str(eff_mission),
            true,
            "UUID mission (agent de tâche)",
        ),
        int_f(
            "mission_revision",
            "Rév mission",
            i64::try_from(task.map_or(mission_rev.as_u64(), |t| t.mission_revision.as_u64()))
                .unwrap_or(1),
            1,
            999_999,
            true,
            "Révision mission",
        ),
        uuid_f(
            "task_id",
            "ID tâche",
            &opt_uuid_str(task.map(|t| t.task_id)),
            true,
            "UUID tâche prête (agent de tâche)",
        ),
        int_f(
            "task_revision",
            "Rév tâche",
            i64::try_from(task.map_or(1, |t| t.task_revision.as_u64())).unwrap_or(1),
            1,
            999_999,
            true,
            "Révision tâche",
        ),
    ]);
    fields
}

fn agent_operator_fields(state: &TuiState) -> Vec<CommandFormField> {
    let agent = state
        .spaces
        .agents
        .entries
        .get(state.spaces.agents.selected_agent);
    vec![
        enum_f(
            "mode",
            "Création",
            "task_worker",
            &[
                "task_worker",
                "bootstrap_project_leader",
                "operator_delegation",
            ],
            "Agent de tâche ou premier pilote du projet",
        ),
        enum_f(
            "level",
            "Niveau délégué",
            "N",
            &["N", "N+1", "N+2"],
            "Niveau du rôle publié",
        ),
        uuid_f(
            "organization_parent_id",
            "Agent parent",
            &opt_uuid_str(agent.and_then(|a| a.agent_id.parse::<Uuid>().ok())),
            false,
            "UUID d’un pilote actif",
        ),
        uuid_f(
            "owner_agent_id",
            "Agent responsable",
            &opt_uuid_str(agent.and_then(|a| a.agent_id.parse::<Uuid>().ok())),
            false,
            "UUID du responsable dans la hiérarchie",
        ),
        txt(
            "scope_ref",
            "Portée de mission",
            "",
            false,
            "Référence de portée explicite et retenue",
        ),
        uuid_f(
            "role_binding_ref",
            "Rôle publié N+2",
            "",
            false,
            "UUID public de SearchRoles",
        ),
        txt(
            "objective",
            "Objectif du pilote",
            "",
            false,
            "Objectif explicite du projet",
        ),
    ]
}

fn spec_agent_control(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let agent = state
        .spaces
        .agents
        .entries
        .get(state.spaces.agents.selected_agent);

    Some(match op {
        OperationName::RequestInterruption => {
            let inv_id = state
                .spaces
                .agents
                .invocations
                .get(state.spaces.agents.selected_invocation)
                .and_then(|i| i.invocation_id.parse::<Uuid>().ok());
            CommandSpec {
                summary: "Demander l'interruption coopérative de l'invocation sélectionnée",
                project_id: pid,
                aggregate_id: inv_id.unwrap_or_else(Uuid::nil),
                expected_revision: Revision::new(1),
                requires_confirmation: true,
                fields: vec![
                    enum_f(
                        "target_kind",
                        "Type cible",
                        "invocation",
                        &["invocation", "attempt", "mission"],
                        "Cible",
                    ),
                    uuid_f(
                        "invocation_id",
                        "ID cible",
                        &opt_uuid_str(inv_id),
                        true,
                        "UUID cible",
                    ),
                    txt(
                        "reason",
                        "Motif",
                        "Interruption demandée par l'opérateur",
                        true,
                        "Justification",
                    ),
                ],
            }
        }
        OperationName::RequestAgentReassignment => {
            let aid = agent.and_then(|a| a.agent_id.parse::<Uuid>().ok());
            CommandSpec {
                summary: "Réaffecter l'agent au prochain point sûr",
                project_id: pid,
                aggregate_id: aid.unwrap_or_else(Uuid::nil),
                expected_revision: agent.map_or(Revision::new(1), |a| a.revision),
                requires_confirmation: true,
                fields: vec![
                    uuid_f(
                        "agent_id",
                        "ID agent",
                        &opt_uuid_str(aid),
                        true,
                        "UUID agent",
                    ),
                    txt(
                        "reason",
                        "Motif",
                        "Réaffectation manuelle TUI",
                        true,
                        "Justification",
                    ),
                ],
            }
        }
        _ => return None,
    })
}

fn spec_conversations(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let agent = state
        .spaces
        .agents
        .entries
        .get(state.spaces.agents.selected_agent);
    let conv = state
        .spaces
        .conversations
        .threads
        .get(state.spaces.conversations.selected_thread);

    Some(match op {
        OperationName::SendHumanMessage => {
            let cid = conv.map_or("", |c| c.thread_id.as_str());
            let agg = cid.parse::<Uuid>().unwrap_or_else(|_| Uuid::nil());
            let draft_body = if state.spaces.conversations.draft_message.trim().is_empty() {
                "Point d'étape opérateur depuis TUI"
            } else {
                state.spaces.conversations.draft_message.trim()
            };
            let profile = assistant_profile_suggestion(state);
            CommandSpec {
                summary: "Envoyer un message, avec réponse IA si un profil exact est choisi",
                project_id: pid,
                aggregate_id: agg,
                expected_revision: conv.map_or(Revision::new(1), |c| c.revision),
                requires_confirmation: false,
                fields: assistant_message_fields(cid, draft_body, profile),
            }
        }
        OperationName::RequestContextCompaction => {
            let sid = agent
                .and_then(|a| a.session_id.as_deref())
                .and_then(|s| s.parse::<Uuid>().ok())
                .filter(|u| !u.is_nil());
            CommandSpec {
                summary: "Demander une compaction explicite du manifeste de contexte",
                project_id: pid,
                aggregate_id: sid.unwrap_or_else(Uuid::nil),
                expected_revision: agent.map_or(Revision::new(1), |a| a.revision),
                requires_confirmation: false,
                fields: vec![
                    uuid_f(
                        "session_id",
                        "ID session",
                        &opt_uuid_str(sid),
                        true,
                        "UUID session durable",
                    ),
                    enum_f(
                        "reason",
                        "Motif",
                        "operator_request",
                        &["operator_request", "token_pressure"],
                        "Motif",
                    ),
                ],
            }
        }
        _ => return None,
    })
}

fn assistant_profile_suggestion(state: &TuiState) -> Option<(&str, u64)> {
    let settings = &state.spaces.settings;
    if let Some((id, version)) = settings.chat_profile_selection.as_ref() {
        return Some((id.as_str(), *version));
    }
    if !settings.chat_default_profile_read {
        return None;
    }
    let preference = settings
        .chat_default_profile
        .as_ref()
        .or(settings.chat_user_default_profile.as_ref())?;
    let id = preference.get("profile_id")?.as_str()?;
    let version = preference
        .get("profile_version")?
        .as_u64()
        .filter(|v| (1..=9_007_199_254_740_991).contains(v))?;
    id.parse::<Uuid>().ok().filter(|id| !id.is_nil())?;
    Some((id, version))
}

fn assistant_message_fields(
    cid: &str,
    draft_body: &str,
    profile: Option<(&str, u64)>,
) -> Vec<CommandFormField> {
    vec![
        uuid_f("conversation_id", "ID conversation", cid, true, "Fil cible"),
        txt(
            "body",
            "Message",
            draft_body,
            true,
            "Contenu texte non vide",
        ),
        uuid_f(
            "profile_id",
            "Profil IA (vide : message humain)",
            profile.map_or("", |(id, _)| id),
            false,
            "Profil exact, autorisation vérifiée par le daemon",
        ),
        int_f(
            "profile_version",
            "Version du profil",
            profile.map_or(1, |(_, version)| i64::try_from(version).unwrap_or(1)),
            1,
            9_007_199_254_740_991,
            true,
            "Version immuable choisie",
        ),
        enum_f(
            "model_policy",
            "Politique modèle",
            "allowed_bounded",
            &["allowed_bounded", "forbidden"],
            "forbidden interdit tout appel modèle",
        ),
        int_f(
            "max_output_tokens",
            "Jetons maximum",
            512,
            1,
            4096,
            true,
            "De 1 à 4096 jetons, dans la borne du profil",
        ),
        int_f(
            "timeout_ms",
            "Délai maximum (ms)",
            60_000,
            1,
            60_000,
            true,
            "De 1 à 60 000 ms, attente et exécution comprises",
        ),
        csv_f(
            "citations",
            "Citations",
            "",
            false,
            "evidence:... / report:...",
        ),
    ]
}

fn spec_workflow_draft_edit(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let wf = &state.spaces.automations.workflow_draft;
    let draft_uuid = wf
        .draft_id
        .as_deref()
        .and_then(|s| s.parse::<Uuid>().ok())
        .filter(|u| !u.is_nil());
    let fresh = crate::backend::fresh_uuid();

    Some(match op {
        OperationName::CreateWorkflowDraft => CommandSpec {
            summary: "Créer un brouillon de workflow manuel",
            project_id: pid,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: false,
            fields: vec![txt(
                "text",
                "Source workflow",
                &wf.draft_text,
                false,
                "YAML/JSON workflow",
            )],
        },
        OperationName::SaveWorkflowDraft => CommandSpec {
            summary: "Enregistrer le texte courant du brouillon workflow",
            project_id: pid,
            aggregate_id: draft_uuid.unwrap_or_else(Uuid::nil),
            expected_revision: wf.draft_revision.max(Revision::new(1)),
            requires_confirmation: false,
            fields: vec![txt(
                "text",
                "Texte brouillon",
                &wf.draft_text,
                false,
                "Contenu conservé tel quel",
            )],
        },
        OperationName::DraftWorkflowFromIntent => CommandSpec {
            summary: "Générer un brouillon workflow depuis une intention textuelle",
            project_id: pid,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: false,
            fields: vec![
                txt(
                    "intent_text",
                    "Intention",
                    "Automatiser le contrôle quotidien",
                    true,
                    "Description non vide",
                ),
                txt(
                    "target_workflow_id",
                    "ID workflow cible",
                    &wf.workflow_id,
                    false,
                    "Identifiant logique",
                ),
            ],
        },
        _ => return None,
    })
}

fn spec_workflow_draft_verify(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let wf = &state.spaces.automations.workflow_draft;
    let draft_uuid = wf
        .draft_id
        .as_deref()
        .and_then(|s| s.parse::<Uuid>().ok())
        .filter(|u| !u.is_nil());
    let rev_num = i64::try_from(wf.draft_revision.as_u64().max(1)).unwrap_or(1);

    Some(match op {
        OperationName::ValidateWorkflowDraft | OperationName::NormalizeWorkflowDraft => {
            let summary = if op == OperationName::ValidateWorkflowDraft {
                "Valider syntaxe et contrats du brouillon workflow sans créer de run"
            } else {
                "Normaliser l'AST du brouillon workflow"
            };
            CommandSpec {
                summary,
                project_id: pid,
                aggregate_id: draft_uuid.unwrap_or_else(Uuid::nil),
                expected_revision: wf.draft_revision.max(Revision::new(1)),
                requires_confirmation: false,
                fields: vec![
                    uuid_f(
                        "draft_id",
                        "ID brouillon",
                        &opt_uuid_str(draft_uuid),
                        true,
                        "UUID brouillon",
                    ),
                    int_f(
                        "draft_revision",
                        "Révision brouillon",
                        rev_num,
                        1,
                        999_999,
                        true,
                        "Révision >= 1",
                    ),
                ],
            }
        }
        OperationName::SimulateWorkflow => CommandSpec {
            summary: "Simuler la trajectoire workflow sans outil réel",
            project_id: pid,
            aggregate_id: draft_uuid.unwrap_or_else(Uuid::nil),
            expected_revision: wf.draft_revision.max(Revision::new(1)),
            requires_confirmation: false,
            fields: vec![
                uuid_f(
                    "draft_id",
                    "ID brouillon",
                    &opt_uuid_str(draft_uuid),
                    true,
                    "UUID brouillon",
                ),
                txt(
                    "scenario_name",
                    "Scénario",
                    "nominal",
                    false,
                    "Nom du scénario",
                ),
                int_f(
                    "seed",
                    "Graine",
                    42,
                    0,
                    i64::MAX,
                    false,
                    "Graine déterministe",
                ),
            ],
        },
        _ => return None,
    })
}

fn spec_workflow_publish(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::PublishWorkflowVersion {
        return None;
    }
    let pid = opt_project(state);
    let wf = &state.spaces.automations.workflow_draft;
    let draft_uuid = wf
        .draft_id
        .as_deref()
        .and_then(|s| s.parse::<Uuid>().ok())
        .filter(|u| !u.is_nil());
    let vid = wf.validation_report_id.as_deref().unwrap_or("");
    let dig = wf.normalized_digest.as_deref().unwrap_or("");
    Some(CommandSpec {
        summary: "Publier une version immuable du workflow validé",
        project_id: pid,
        aggregate_id: draft_uuid.unwrap_or_else(Uuid::nil),
        expected_revision: wf.draft_revision.max(Revision::new(1)),
        requires_confirmation: true,
        fields: vec![
            uuid_f(
                "draft_id",
                "ID brouillon",
                &opt_uuid_str(draft_uuid),
                true,
                "UUID brouillon",
            ),
            int_f(
                "draft_revision",
                "Rév brouillon",
                i64::try_from(wf.draft_revision.as_u64().max(1)).unwrap_or(1),
                1,
                999_999,
                true,
                "Révision >= 1",
            ),
            uuid_f(
                "validation_report_id",
                "ID validation",
                vid,
                true,
                "Rapport de validation",
            ),
            sha_f(
                "normalized_digest",
                "Digest normalisé",
                dig,
                true,
                "sha256:...",
            ),
            txt(
                "workflow_id",
                "ID workflow",
                &wf.workflow_id,
                true,
                "Minuscules [a-z0-9._-]+",
            ),
            int_f(
                "expected_previous_version",
                "Version préc.",
                0,
                0,
                999_999,
                true,
                "0 initial",
            ),
        ],
    })
}

fn spec_run_lifecycle(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let mission_id = opt_mission(state).map(|(id, _)| id);
    let run = opt_run(state);
    let run_id = run.map(|(id, _)| id);
    let run_rev = run.map_or(Revision::new(1), |(_, r)| r);
    let wf = &state.spaces.automations.workflow_draft;
    let fresh = crate::backend::fresh_uuid();
    let dig = wf.normalized_digest.as_deref().unwrap_or("");

    Some(match op {
        OperationName::CreateRun => CommandSpec {
            summary: "Créer un run opérationnel à partir d'une version publiée (sans StartRun)",
            project_id: pid,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: false,
            fields: vec![
                enum_f(
                    "source_kind",
                    "Source publiée",
                    "workflow_version",
                    &["workflow_version", "automation_version"],
                    "Choix explicite du type de version publiée",
                ),
                uuid_f(
                    "mission_id",
                    "Mission",
                    &opt_uuid_str(mission_id),
                    true,
                    "UUID mission",
                ),
                txt(
                    "workflow_id",
                    "ID source publiée",
                    &wf.workflow_id,
                    true,
                    "Workflow ou automation_version_id exact selon la source",
                ),
                int_f(
                    "version",
                    "Version publiée",
                    1,
                    1,
                    999_999,
                    true,
                    "Numéro de version",
                ),
                sha_f("digest", "Digest version", dig, true, "sha256:..."),
                txt(
                    "data_revision_ref",
                    "Révision CSV (automatisation)",
                    state
                        .spaces
                        .automations
                        .csv_revision_id
                        .as_deref()
                        .unwrap_or(""),
                    false,
                    "Référence immuable requise pour automation_version",
                ),
                enum_f(
                    "automation_mode",
                    "Mode automatisation",
                    "replay",
                    &["replay", "supervised"],
                    "Mode publié ; vérifié par le daemon",
                ),
                txt(
                    "selection_reason",
                    "Motif sélection",
                    "Lancement depuis TUI",
                    true,
                    "Motif",
                ),
                sha_f("scope_ref", "Digest portée", "", true, "sha256:..."),
            ],
        },
        OperationName::StartRun => CommandSpec {
            summary: "Démarrer le run préparé (consomme une place d'admission)",
            project_id: pid,
            aggregate_id: run_id.unwrap_or_else(Uuid::nil),
            expected_revision: run_rev,
            requires_confirmation: true,
            fields: vec![uuid_f(
                "run_id",
                "ID run",
                &opt_uuid_str(run_id),
                true,
                "UUID du run cible",
            )],
        },
        _ => return None,
    })
}

fn spec_run_decisions(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let run = opt_run(state);
    let run_id = run.map(|(id, _)| id);
    let run_rev = run.map_or(Revision::new(1), |(_, r)| r);
    let step_id = state
        .spaces
        .automations
        .dry_run
        .as_ref()
        .and_then(|d| d.step_id.as_deref())
        .and_then(|s| s.parse::<Uuid>().ok())
        .filter(|u| !u.is_nil());

    Some(match op {
        OperationName::AcceptStep => CommandSpec {
            summary: "Accepter explicitement une étape humaine suspendue",
            project_id: pid,
            aggregate_id: step_id.unwrap_or_else(Uuid::nil),
            expected_revision: run_rev,
            requires_confirmation: true,
            fields: vec![
                uuid_f(
                    "step_id",
                    "ID étape",
                    &opt_uuid_str(step_id),
                    true,
                    "UUID exact step_instances.step_id",
                ),
                uuid_f(
                    "run_id",
                    "ID run",
                    &opt_uuid_str(run_id),
                    false,
                    "UUID du run optionnel",
                ),
                int_f(
                    "step_attempt",
                    "Tentative étape",
                    1,
                    1,
                    999,
                    false,
                    "Numéro de tentative",
                ),
                txt(
                    "reason",
                    "Motif",
                    "AUTOMATION_HUMAN_STEP_REQUIRED",
                    true,
                    "Motif explicite",
                ),
            ],
        },
        OperationName::RequestCorrection => CommandSpec {
            summary: "Demander une correction bornée sur une étape / checkpoint du run",
            project_id: pid,
            aggregate_id: step_id.unwrap_or_else(Uuid::nil),
            expected_revision: run_rev,
            requires_confirmation: true,
            fields: vec![
                uuid_f(
                    "step_id",
                    "ID étape",
                    &opt_uuid_str(step_id),
                    true,
                    "UUID étape exacte",
                ),
                uuid_f(
                    "run_id",
                    "ID run",
                    &opt_uuid_str(run_id),
                    false,
                    "UUID run optionnel",
                ),
                txt(
                    "instructions",
                    "Instructions",
                    "Vérifier les assertions avant poursuite",
                    true,
                    "Instructions bornées",
                ),
                txt(
                    "reason",
                    "Motif",
                    "Correction demandée depuis TUI",
                    false,
                    "Motif",
                ),
            ],
        },
        _ => return None,
    })
}

fn spec_run_controls(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let run = opt_run(state);
    let run_id = run.map(|(id, _)| id);
    let run_rev = run.map_or(Revision::new(1), |(_, r)| r);

    Some(match op {
        OperationName::PauseRun | OperationName::ResumeRun | OperationName::CancelRun => {
            CommandSpec {
                summary: "Contrôler l'exécution du run sélectionné",
                project_id: pid,
                aggregate_id: run_id.unwrap_or_else(Uuid::nil),
                expected_revision: run_rev,
                requires_confirmation: op == OperationName::CancelRun,
                fields: vec![
                    uuid_f(
                        "run_id",
                        "ID run",
                        &opt_uuid_str(run_id),
                        true,
                        "UUID du run",
                    ),
                    txt(
                        "reason",
                        "Motif",
                        "Contrôle opérateur TUI",
                        false,
                        "Justification",
                    ),
                ],
            }
        }
        OperationName::BindRole => CommandSpec {
            summary: "Lier un rôle versionné à un slot du workflow",
            project_id: pid,
            aggregate_id: run_id.unwrap_or_else(Uuid::nil),
            expected_revision: run_rev,
            requires_confirmation: false,
            fields: vec![
                uuid_f("run_id", "ID run", &opt_uuid_str(run_id), true, "UUID run"),
                txt("slot_id", "Slot workflow", "reviewer", true, "Nom du slot"),
                uuid_f(
                    "role_version_id",
                    "ID version rôle",
                    "",
                    false,
                    "UUID registre",
                ),
                txt(
                    "justification",
                    "Justification",
                    "Adéquation vérifiée",
                    false,
                    "Justification",
                ),
            ],
        },
        _ => return None,
    })
}

fn spec_automation_draft_edit(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let draft_uuid = state
        .spaces
        .automations
        .workflow_draft
        .draft_id
        .as_deref()
        .and_then(|s| s.parse::<Uuid>().ok())
        .filter(|u| !u.is_nil());
    let fresh = crate::backend::fresh_uuid();

    Some(match op {
        OperationName::CreateAutomationDraft => CommandSpec {
            summary: "Créer un brouillon d'automatisation réutilisable",
            project_id: pid,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: false,
            fields: vec![
                txt(
                    "entry_id",
                    "ID automatisation",
                    "auto.reconcile.csv",
                    true,
                    "Identifiant logique",
                ),
                enum_f(
                    "origin_kind",
                    "Origine",
                    "manual",
                    &["manual", "learn", "repair", "derived"],
                    "Origine",
                ),
                enum_f(
                    "mode",
                    "Mode",
                    "replay",
                    &["replay", "supervised"],
                    "replay vs supervised",
                ),
                txt(
                    "content",
                    "Contenu",
                    "steps: []",
                    false,
                    "Définition YAML/JSON",
                ),
            ],
        },
        OperationName::SaveAutomationDraft => CommandSpec {
            summary: "Enregistrer les modifications d'un brouillon d'automatisation",
            project_id: pid,
            aggregate_id: draft_uuid.unwrap_or_else(Uuid::nil),
            expected_revision: Revision::new(1),
            requires_confirmation: false,
            fields: vec![
                txt("content", "Contenu", "steps: []", false, "Contenu complet"),
                txt("reason", "Motif", "Sauvegarde TUI", false, "Motif"),
            ],
        },
        _ => return None,
    })
}

fn spec_automation_draft_eval(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let draft_uuid = state
        .spaces
        .automations
        .workflow_draft
        .draft_id
        .as_deref()
        .and_then(|s| s.parse::<Uuid>().ok())
        .filter(|u| !u.is_nil());
    let draft_rev = state
        .spaces
        .automations
        .workflow_draft
        .draft_revision
        .as_u64()
        .max(1);
    match op {
        OperationName::ValidateAutomationDraft => {
            Some(spec_validate_automation_draft(pid, draft_uuid, draft_rev))
        }
        OperationName::EvaluateAutomationDraft => {
            Some(spec_evaluate_automation_draft(pid, draft_uuid, draft_rev))
        }
        _ => None,
    }
}

fn spec_validate_automation_draft(
    pid: Option<ProjectId>,
    draft_uuid: Option<Uuid>,
    draft_rev: u64,
) -> CommandSpec {
    CommandSpec {
        summary: "Valider un brouillon d'automatisation",
        project_id: pid,
        aggregate_id: draft_uuid.unwrap_or_else(Uuid::nil),
        expected_revision: Revision::new(draft_rev),
        requires_confirmation: false,
        fields: vec![
            uuid_f(
                "draft_id",
                "ID brouillon",
                &opt_uuid_str(draft_uuid),
                true,
                "UUID brouillon",
            ),
            int_f(
                "draft_revision",
                "Révision",
                i64::try_from(draft_rev).unwrap_or(1),
                1,
                999_999,
                true,
                "Révision",
            ),
        ],
    }
}

fn spec_evaluate_automation_draft(
    pid: Option<ProjectId>,
    draft_uuid: Option<Uuid>,
    draft_rev: u64,
) -> CommandSpec {
    CommandSpec {
        summary: "Évaluer un brouillon d'automatisation (dry-run / fixture / live)",
        project_id: pid,
        aggregate_id: draft_uuid.unwrap_or_else(Uuid::nil),
        expected_revision: Revision::new(draft_rev),
        requires_confirmation: true,
        fields: vec![
            uuid_f(
                "draft_id",
                "ID brouillon",
                &opt_uuid_str(draft_uuid),
                true,
                "UUID brouillon",
            ),
            int_f(
                "draft_revision",
                "Révision brouillon",
                i64::try_from(draft_rev).unwrap_or(1),
                1,
                999_999,
                true,
                "Révision attendue",
            ),
            enum_f(
                "automation_mode",
                "Mode exécution",
                "replay",
                &["replay", "supervised"],
                "replay/supervised",
            ),
            txt(
                "template_id",
                "Template",
                "template.reconcile-csv",
                false,
                "Template Q-20",
            ),
            enum_f(
                "target",
                "Cible",
                "fixture",
                &["simulation", "fixture", "test_service", "live"],
                "Catégorie cible",
            ),
            enum_f(
                "model_policy",
                "Politique modèle",
                "forbidden",
                &["forbidden", "allowed_bounded"],
                "Politique",
            ),
        ],
    }
}

fn spec_automation_design_pub(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let fresh = crate::backend::fresh_uuid();
    let draft_uuid = state
        .spaces
        .automations
        .workflow_draft
        .draft_id
        .as_deref()
        .and_then(|s| s.parse::<Uuid>().ok())
        .filter(|u| !u.is_nil());

    Some(match op {
        OperationName::LearnAutomation => CommandSpec {
            summary: "Lancer une conception assistée LearnAutomation bornée",
            project_id: pid,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: true,
            fields: vec![
                txt(
                    "target_ref",
                    "Cible conception",
                    "demo.learn.csv",
                    true,
                    "Cible autorisée",
                ),
                enum_f(
                    "model_policy",
                    "Politique modèle",
                    "allowed_bounded",
                    &["forbidden", "allowed_bounded"],
                    "Politique",
                ),
                int_f(
                    "budget_micros",
                    "Budget (µUSD)",
                    2_000_000,
                    0,
                    100_000_000,
                    false,
                    "Plafond micro-dollars",
                ),
            ],
        },
        OperationName::PublishAutomationVersion => CommandSpec {
            summary: "Publier une version immuable d'automatisation",
            project_id: pid,
            aggregate_id: draft_uuid.unwrap_or_else(Uuid::nil),
            expected_revision: Revision::new(1),
            requires_confirmation: true,
            fields: vec![
                uuid_f(
                    "draft_id",
                    "ID brouillon",
                    &opt_uuid_str(draft_uuid),
                    true,
                    "UUID brouillon",
                ),
                int_f(
                    "draft_revision",
                    "Rév brouillon",
                    1,
                    1,
                    999_999,
                    true,
                    "Révision",
                ),
                txt(
                    "release_notes",
                    "Notes",
                    "Publication V1 depuis TUI",
                    false,
                    "Notes",
                ),
            ],
        },
        _ => return None,
    })
}

fn spec_automation_versions(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let fresh = crate::backend::fresh_uuid();

    Some(match op {
        OperationName::DeprecateAutomationVersion | OperationName::RevokeAutomationVersion => {
            CommandSpec {
                summary: "Déprécier ou révoquer une version d'automatisation publiée",
                project_id: pid,
                aggregate_id: fresh,
                expected_revision: Revision::new(1),
                requires_confirmation: true,
                fields: vec![
                    txt(
                        "automation_version_id",
                        "ID version",
                        "auto.reconcile.csv@1",
                        true,
                        "Version cible",
                    ),
                    txt(
                        "reason",
                        "Motif",
                        "Cycle de vie version TUI",
                        true,
                        "Justification obligatoire",
                    ),
                ],
            }
        }
        OperationName::RepairAutomation => CommandSpec {
            summary: "Ouvrir un nouveau brouillon de réparation séparée mandatée",
            project_id: pid,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: true,
            fields: vec![
                txt(
                    "source_automation_version_id",
                    "Version source",
                    "auto.reconcile.csv@1",
                    false,
                    "Version à réparer",
                ),
                txt(
                    "reason",
                    "Motif",
                    "Réparation suite incident observé",
                    true,
                    "Justification",
                ),
            ],
        },
        _ => return None,
    })
}

fn spec_automation_data(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let fresh = crate::backend::fresh_uuid();

    Some(match op {
        OperationName::ImportAutomationData => CommandSpec {
            summary: "Importer des données CSV/JSON immuables (ou 'C' dans Automations pour réparer CSV)",
            project_id: pid,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: false,
            fields: vec![
                txt(
                    "path",
                    "Chemin relatif projet",
                    "data/input.csv",
                    true,
                    "Chemin relatif autorisé",
                ),
                txt("schema_ref", "Schéma validation", "", false, "Optionnel"),
            ],
        },
        OperationName::ValidateAutomationData => CommandSpec {
            summary: "Valider une révision immuable de données contre une automatisation",
            project_id: pid,
            aggregate_id: fresh,
            expected_revision: Revision::new(1),
            requires_confirmation: false,
            fields: vec![
                txt(
                    "data_revision_id",
                    "ID révision données",
                    "data-rev-1",
                    true,
                    "Révision immuable",
                ),
                txt(
                    "automation_version_id",
                    "Version automatisation",
                    "auto.reconcile.csv@1",
                    true,
                    "Version cible",
                ),
                enum_f(
                    "automation_mode",
                    "Mode",
                    "replay",
                    &["replay", "supervised"],
                    "Mode visé",
                ),
            ],
        },
        _ => return None,
    })
}

fn spec_skill_drafts(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let studio_entry = state
        .spaces
        .studio
        .entries
        .get(state.spaces.studio.selected);
    let entry_id = studio_entry.map_or("skill.example", |e| e.id.as_str());
    let entry_rev = studio_entry.map_or(Revision::new(1), |e| e.revision);
    let entry_uuid = studio_entry.and_then(|e| e.id.parse::<Uuid>().ok());
    let fresh = crate::backend::fresh_uuid();

    Some(match op {
        OperationName::CreateSkillDraft => CommandSpec {
            summary: "Créer un brouillon de Skill dans le Studio",
            project_id: pid,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: false,
            fields: vec![
                txt(
                    "skill_id",
                    "ID Skill",
                    entry_id,
                    true,
                    "Identifiant logique",
                ),
                txt(
                    "content",
                    "Contenu",
                    "name: skill\nversion: 1\n",
                    true,
                    "Définition du skill",
                ),
            ],
        },
        OperationName::SaveSkillDraft => CommandSpec {
            summary: "Sauvegarder le brouillon du Skill sélectionné",
            project_id: pid,
            aggregate_id: entry_uuid.unwrap_or(fresh),
            expected_revision: entry_rev,
            requires_confirmation: false,
            fields: vec![
                txt(
                    "skill_id",
                    "ID Skill",
                    entry_id,
                    false,
                    "Identifiant logique",
                ),
                txt(
                    "content",
                    "Contenu",
                    studio_entry.map_or("name: skill\n", |e| e.draft_content.as_str()),
                    true,
                    "Contenu",
                ),
                txt("reason", "Motif", "Édition Studio TUI", false, "Motif"),
            ],
        },
        OperationName::ValidateSkill => CommandSpec {
            summary: "Valider les contrats du Skill sélectionné",
            project_id: pid,
            aggregate_id: entry_uuid.unwrap_or(fresh),
            expected_revision: entry_rev,
            requires_confirmation: false,
            fields: vec![txt(
                "artifact_id",
                "ID Skill",
                entry_id,
                true,
                "Identifiant skill",
            )],
        },
        _ => return None,
    })
}

fn spec_skill_eval_pub(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let studio_entry = state
        .spaces
        .studio
        .entries
        .get(state.spaces.studio.selected);
    let entry_id = studio_entry.map_or("skill.example", |e| e.id.as_str());
    let entry_rev = studio_entry.map_or(Revision::new(1), |e| e.revision);
    let entry_uuid = studio_entry.and_then(|e| e.id.parse::<Uuid>().ok());
    let fresh = crate::backend::fresh_uuid();

    Some(match op {
        OperationName::RequestSkillEvaluation => CommandSpec {
            summary: "Demander une évaluation reproductible de Skill sur corpus",
            project_id: pid,
            aggregate_id: entry_uuid.unwrap_or_else(Uuid::nil),
            expected_revision: entry_rev,
            requires_confirmation: false,
            fields: vec![
                uuid_f(
                    "draft_id",
                    "ID brouillon Skill",
                    &opt_uuid_str(entry_uuid),
                    false,
                    "UUID du brouillon (ou laisser vide pour registry_version_id)",
                ),
                uuid_f(
                    "registry_version_id",
                    "ID version registre",
                    "",
                    false,
                    "UUID version publiée optionnel",
                ),
                sha_f(
                    "content_digest",
                    "Digest contenu",
                    studio_entry
                        .and_then(|e| e.content_digest.as_deref())
                        .unwrap_or(""),
                    true,
                    "sha256:...",
                ),
                txt(
                    "corpus_ref",
                    "Référence corpus",
                    "corpus.default",
                    true,
                    "Corpus d'évaluation",
                ),
                enum_f(
                    "mode",
                    "Mode",
                    "replay",
                    &["replay", "supervised"],
                    "Mode autorisé",
                ),
            ],
        },
        OperationName::PublishSkillVersion
        | OperationName::DeprecateSkillVersion
        | OperationName::RevokeSkillVersion => CommandSpec {
            summary: "Gérer le cycle de vie publié du Skill sélectionné",
            project_id: pid,
            aggregate_id: entry_uuid.unwrap_or(fresh),
            expected_revision: entry_rev,
            requires_confirmation: true,
            fields: vec![
                txt(
                    "artifact_id",
                    "ID Skill",
                    entry_id,
                    true,
                    "Identifiant skill",
                ),
                txt(
                    "version",
                    "Version",
                    studio_entry.map_or("1", |e| e.version.as_str()),
                    false,
                    "Version",
                ),
                txt("reason", "Motif", "Décision registre TUI", false, "Motif"),
            ],
        },
        _ => return None,
    })
}

fn spec_role_drafts(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let studio_entry = state
        .spaces
        .studio
        .entries
        .get(state.spaces.studio.selected);
    let entry_id = studio_entry.map_or("role.reviewer", |e| e.id.as_str());
    let entry_rev = studio_entry.map_or(Revision::new(1), |e| e.revision);
    let entry_uuid = studio_entry.and_then(|e| e.id.parse::<Uuid>().ok());
    let fresh = crate::backend::fresh_uuid();

    Some(match op {
        OperationName::CreateRoleDraft => CommandSpec {
            summary: "Créer un brouillon de Rôle composé de Skills",
            project_id: pid,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: false,
            fields: vec![
                txt(
                    "role_id",
                    "ID Rôle",
                    "role.reviewer",
                    true,
                    "Identifiant logique",
                ),
                csv_f(
                    "skills",
                    "Skills liés",
                    "skill.review",
                    false,
                    "Séparés par virgules",
                ),
                txt(
                    "content",
                    "Contenu",
                    "role: reviewer\n",
                    false,
                    "Définition du rôle",
                ),
            ],
        },
        OperationName::SaveRoleDraft => CommandSpec {
            summary: "Sauvegarder le brouillon du Rôle sélectionné",
            project_id: pid,
            aggregate_id: entry_uuid.unwrap_or(fresh),
            expected_revision: entry_rev,
            requires_confirmation: false,
            fields: vec![
                txt("role_id", "ID Rôle", entry_id, false, "Identifiant logique"),
                csv_f("skills", "Skills", "skill.review", false, "Skills liés"),
                txt("content", "Contenu", "role: reviewer\n", false, "Contenu"),
            ],
        },
        _ => return None,
    })
}

fn spec_role_versions(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let studio_entry = state
        .spaces
        .studio
        .entries
        .get(state.spaces.studio.selected);
    let entry_id = studio_entry.map_or("role.reviewer", |e| e.id.as_str());
    let entry_rev = studio_entry.map_or(Revision::new(1), |e| e.revision);
    let entry_uuid = studio_entry.and_then(|e| e.id.parse::<Uuid>().ok());
    let fresh = crate::backend::fresh_uuid();

    Some(match op {
        OperationName::ValidateRole => CommandSpec {
            summary: "Valider les contrats du Rôle sélectionné",
            project_id: pid,
            aggregate_id: entry_uuid.unwrap_or(fresh),
            expected_revision: entry_rev,
            requires_confirmation: false,
            fields: vec![txt(
                "artifact_id",
                "ID Rôle",
                entry_id,
                true,
                "Identifiant rôle",
            )],
        },
        OperationName::PublishRoleVersion
        | OperationName::DeprecateRoleVersion
        | OperationName::RevokeRoleVersion => CommandSpec {
            summary: "Gérer le cycle de vie publié du Rôle sélectionné",
            project_id: pid,
            aggregate_id: entry_uuid.unwrap_or(fresh),
            expected_revision: entry_rev,
            requires_confirmation: true,
            fields: vec![
                txt("artifact_id", "ID Rôle", entry_id, true, "Identifiant rôle"),
                txt("version", "Version", "1", false, "Version"),
                txt("reason", "Motif", "Décision registre TUI", false, "Motif"),
            ],
        },
        _ => return None,
    })
}

fn spec_knowledge_intent(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let intent = state.spaces.knowledge.active_intent;
    let fresh = crate::backend::fresh_uuid();

    Some(match op {
        OperationName::DeclareWorkIntent => CommandSpec {
            summary: "Déclarer une intention de travail préalable à la création/discovery",
            project_id: pid,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: false,
            fields: vec![
                enum_f(
                    "category",
                    "Catégorie",
                    "technical_resource",
                    &[
                        "skill",
                        "role",
                        "workflow",
                        "automation",
                        "technical_resource",
                    ],
                    "Type",
                ),
                txt(
                    "objective",
                    "Objectif",
                    "Vérifier ressources existantes",
                    true,
                    "Texte non vide",
                ),
            ],
        },
        OperationName::DiscoverResources => {
            let iid = intent.map(|(id, _)| id);
            let irev = intent.map_or(1, |(_, r)| r);
            CommandSpec {
                summary: "Rechercher les ressources existantes liées à l'intention active",
                project_id: pid,
                aggregate_id: fresh,
                expected_revision: Revision::INITIAL,
                requires_confirmation: false,
                fields: vec![
                    uuid_f(
                        "intent_id",
                        "ID intention",
                        &opt_uuid_str(iid),
                        true,
                        "UUID intention",
                    ),
                    int_f(
                        "intent_revision",
                        "Rév intention",
                        i64::try_from(irev).unwrap_or(1),
                        1,
                        999_999,
                        true,
                        "Révision >= 1",
                    ),
                    txt("query", "Requête", "*", true, "Motif de recherche"),
                ],
            }
        }
        _ => return None,
    })
}

fn spec_knowledge_decision(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::RecordDiscoveryDecision {
        return None;
    }
    let pid = opt_project(state);
    let intent = state.spaces.knowledge.active_intent;
    let fresh = crate::backend::fresh_uuid();
    let iid = intent.map(|(id, _)| id);
    let irev = intent.map_or(1, |(_, r)| r);
    let qid = state
        .spaces
        .knowledge
        .last_query_id
        .filter(|q| Some(*q) != iid);
    Some(CommandSpec {
        summary: "Enregistrer la décision pré-création durable (create / new)",
        project_id: pid,
        aggregate_id: fresh,
        expected_revision: Revision::INITIAL,
        requires_confirmation: true,
        fields: vec![
            uuid_f(
                "intent_id",
                "ID intention",
                &opt_uuid_str(iid),
                true,
                "UUID intention",
            ),
            int_f(
                "intent_revision",
                "Rév intention",
                i64::try_from(irev).unwrap_or(1),
                1,
                999_999,
                true,
                "Révision",
            ),
            uuid_f(
                "query_id",
                "ID requête",
                &opt_uuid_str(qid),
                true,
                "Distinct de intent_id",
            ),
            txt(
                "justification",
                "Justification",
                "Création justifiée après inspection",
                true,
                "Motif non vide",
            ),
            int_f(
                "expected_catalog_revision",
                "Rév catalogue",
                i64::try_from(state.spaces.knowledge.catalog_revision).unwrap_or(0),
                0,
                999_999,
                true,
                "Révision catalogue",
            ),
        ],
    })
}

fn spec_knowledge_receipt(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::AttachDiscoveryReceipt {
        return None;
    }
    let pid = opt_project(state);
    let fresh = crate::backend::fresh_uuid();
    Some(CommandSpec {
        summary: "Rattacher un reçu de discovery immuable à une cible",
        project_id: pid,
        aggregate_id: fresh,
        expected_revision: Revision::new(1),
        requires_confirmation: false,
        fields: vec![
            uuid_f(
                "discovery_receipt_id",
                "ID reçu discovery",
                "",
                true,
                "UUID du reçu",
            ),
            enum_f(
                "use_kind",
                "Nature d'usage",
                "authorization",
                &[
                    "authorization",
                    "creation_observation",
                    "completion_revalidation",
                ],
                "Usage",
            ),
            txt(
                "target_kind",
                "Type cible",
                "workflow",
                true,
                "workflow/skill/role",
            ),
            txt(
                "target_id",
                "ID cible",
                "demo.workflow",
                true,
                "Identifiant cible",
            ),
        ],
    })
}

fn spec_knowledge_index_assign(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let fresh = crate::backend::fresh_uuid();

    Some(match op {
        OperationName::RebuildIndex => CommandSpec {
            summary: "Reconstruire l'index local de connaissances",
            project_id: pid,
            aggregate_id: pid.map_or(fresh, |id| id.as_uuid()),
            expected_revision: Revision::new(1),
            requires_confirmation: true,
            fields: vec![
                enum_f(
                    "scope",
                    "Portée",
                    "project",
                    &["all", "project", "snapshot"],
                    "Portée",
                ),
                txt(
                    "reason",
                    "Motif",
                    "Réindexation manuelle TUI",
                    false,
                    "Motif",
                ),
            ],
        },
        OperationName::AssignResource => CommandSpec {
            summary: "Affecter une ressource documentaire épinglée",
            project_id: pid,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: false,
            fields: vec![
                txt(
                    "connector_account_id",
                    "Compte connecteur",
                    "acc-default",
                    true,
                    "Compte source",
                ),
                txt("resource_id", "ID ressource", "res-1", true, "Ressource"),
                enum_f(
                    "access_mode",
                    "Accès",
                    "read_only",
                    &["read_only", "read_snapshot_pinned"],
                    "Mode accès",
                ),
            ],
        },
        OperationName::AssignDocumentScope => CommandSpec {
            summary: "Déclarer une portée documentaire (dossier/racine autorisée)",
            project_id: pid,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: false,
            fields: vec![
                txt(
                    "root",
                    "Racine documentaire",
                    "/Specs",
                    true,
                    "Chemin racine",
                ),
                enum_f(
                    "access_mode",
                    "Accès",
                    "read_only",
                    &["read_only", "read_snapshot_pinned"],
                    "Mode accès",
                ),
            ],
        },
        _ => return None,
    })
}

fn spec_knowledge_watch_refresh(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let fresh = crate::backend::fresh_uuid();

    Some(match op {
        OperationName::ConfigureWatch => CommandSpec {
            summary: "Configurer la fréquence bornée de veille d'un connecteur (30..=86400s)",
            project_id: pid,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: false,
            fields: vec![
                txt(
                    "connector_account_id",
                    "Compte connecteur",
                    "acc-default",
                    true,
                    "Compte surveillé",
                ),
                int_f(
                    "poll_interval_s",
                    "Intervalle (s)",
                    300,
                    30,
                    86_400,
                    true,
                    "30..=86400 secondes",
                ),
                enum_f(
                    "state",
                    "État",
                    "active",
                    &["active", "paused"],
                    "État veille",
                ),
            ],
        },
        OperationName::RemoveAssignment => CommandSpec {
            summary: "Retirer une affectation documentaire existante",
            project_id: pid,
            aggregate_id: Uuid::nil(),
            expected_revision: Revision::new(1),
            requires_confirmation: true,
            fields: vec![
                uuid_f(
                    "assignment_id",
                    "ID affectation",
                    "",
                    true,
                    "UUID affectation cible",
                ),
                txt("reason", "Motif", "Retrait TUI", false, "Motif"),
            ],
        },
        OperationName::RefreshResource => {
            let conn_id = state
                .spaces
                .settings
                .connectors
                .get(state.spaces.settings.selected_connector)
                .map_or("", |c| c.account_id.as_str());
            let res_id = state
                .spaces
                .knowledge
                .items
                .get(state.spaces.knowledge.selected)
                .map_or("", |item| item.id.as_str());
            CommandSpec {
                summary: "Rafraîchir une ressource ou un compte documentaire",
                project_id: pid,
                aggregate_id: fresh,
                expected_revision: Revision::new(1),
                requires_confirmation: false,
                fields: vec![
                    txt(
                        "connector_account_id",
                        "Compte connecteur",
                        conn_id,
                        false,
                        "Compte",
                    ),
                    txt("resource_id", "ID ressource", res_id, false, "Ressource"),
                    enum_f(
                        "mode",
                        "Mode",
                        "delta_sync",
                        &["delta_sync", "snapshot_refresh"],
                        "Synchronisation",
                    ),
                ],
            }
        }
        _ => return None,
    })
}

fn spec_reports(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    match op {
        OperationName::CreateReportSnapshot => Some(spec_create_report_snapshot(pid)),
        OperationName::ExportReport => Some(spec_export_report(state, pid)),
        OperationName::ExportBundle => Some(spec_export_bundle(pid)),
        _ => None,
    }
}

fn spec_create_report_snapshot(pid: Option<ProjectId>) -> CommandSpec {
    CommandSpec {
        summary: "Générer un snapshot transactionnel de rapport sans synthèse modèle implicite",
        project_id: pid,
        aggregate_id: crate::backend::fresh_uuid(),
        expected_revision: Revision::INITIAL,
        requires_confirmation: false,
        fields: vec![
            enum_f(
                "scope",
                "Portée",
                "project",
                &["project", "run", "mission", "automation"],
                "Portée",
            ),
            enum_f(
                "subject_kind",
                "Type sujet",
                "project",
                &["project", "run", "mission", "automation"],
                "Catégorie sujet",
            ),
            txt(
                "subject_id",
                "ID sujet",
                &opt_uuid_str(pid.map(|id| id.as_uuid())),
                false,
                "Identifiant sujet",
            ),
            enum_f(
                "format",
                "Format",
                "json",
                &["json", "markdown", "html"],
                "Format",
            ),
        ],
    }
}

fn spec_export_report(state: &TuiState, pid: Option<ProjectId>) -> CommandSpec {
    let rep = state
        .spaces
        .reports
        .reports
        .get(state.spaces.reports.selected);
    let agg = rep
        .and_then(|r| r.report_id.parse::<Uuid>().ok())
        .filter(|u| !u.is_nil());
    let rid = opt_uuid_str(agg);
    CommandSpec {
        summary: "Exporter le rapport sélectionné avec ses références de preuves",
        project_id: pid,
        aggregate_id: agg.unwrap_or_else(Uuid::nil),
        expected_revision: rep.map_or(Revision::new(1), |r| r.revision),
        requires_confirmation: true,
        fields: vec![
            uuid_f("report_id", "ID rapport", &rid, true, "UUID rapport cible"),
            enum_f(
                "format",
                "Format",
                "markdown",
                &["json", "markdown", "html"],
                "Format export",
            ),
            bool_f(
                "include_evidence_refs",
                "Inclure preuves",
                true,
                "true/false",
            ),
        ],
    }
}

fn spec_export_bundle(pid: Option<ProjectId>) -> CommandSpec {
    CommandSpec {
        summary: "Exporter un bundle versionné et ses dépendances",
        project_id: pid,
        aggregate_id: crate::backend::fresh_uuid(),
        expected_revision: Revision::new(1),
        requires_confirmation: true,
        fields: vec![
            txt(
                "kind",
                "Type entité",
                "workflow_version",
                true,
                "workflow_version/skill/role",
            ),
            txt("id", "ID cible", "demo.workflow", true, "Identifiant exact"),
            enum_f(
                "format",
                "Format",
                "json",
                &["json", "markdown", "html"],
                "Format",
            ),
            bool_f(
                "include_dependencies",
                "Inclure dépendances",
                true,
                "true/false",
            ),
        ],
    }
}

fn spec_terminal_acquire(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::AcquireTerminal {
        return None;
    }
    let pid = opt_project(state);
    let proj_rev = ctx_project_rev(state, pid).as_u64().max(1);
    let mission_id = opt_mission(state).map(|(id, _)| id);
    let proc_entry = state
        .spaces
        .terminals
        .processes
        .get(state.spaces.terminals.selected_process);
    let fresh = crate::backend::fresh_uuid();
    let tid = proc_entry.map_or("", |p| p.terminal_id.as_str());
    let prun = proc_entry.map_or("", |p| p.process_run_uuid.as_str());
    let (mode, agg) = if let Some(p) = proc_entry {
        (
            "registered",
            p.terminal_id
                .parse::<Uuid>()
                .unwrap_or_else(|_| Uuid::nil()),
        )
    } else {
        ("new_allocation", fresh)
    };
    Some(CommandSpec {
        summary: "Acquérir un bail PTY exclusif ou allouer un terminal supervisé",
        project_id: pid,
        aggregate_id: agg,
        expected_revision: proc_entry.map_or(Revision::INITIAL, |p| p.revision),
        requires_confirmation: false,
        fields: vec![
            enum_f(
                "mode",
                "Mode",
                mode,
                &["registered", "new_allocation"],
                "Enregistré vs nouveau",
            ),
            uuid_f(
                "terminal_id",
                "ID terminal",
                tid,
                false,
                "Requis si registered",
            ),
            uuid_f(
                "process_run_uuid",
                "UUID exécution",
                prun,
                false,
                "Requis si registered",
            ),
            uuid_f(
                "mission_id",
                "ID mission",
                &opt_uuid_str(mission_id),
                false,
                "UUID mission active (si new_allocation)",
            ),
            int_f(
                "scope_revision",
                "Rév projet",
                i64::try_from(proj_rev).unwrap_or(1),
                1,
                999_999,
                false,
                "Révision projet attendue",
            ),
            txt(
                "program",
                "Programme",
                "/bin/sh",
                false,
                "Chemin absolu si new_allocation",
            ),
            txt("cwd", "Répertoire", ".", false, "Sous-répertoire projet"),
        ],
    })
}

fn spec_terminal_input(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::SendTerminalInput {
        return None;
    }
    let pid = opt_project(state);
    let term = &state.spaces.terminals;
    let proc_entry = term.processes.get(term.selected_process);
    let tid = proc_entry.map_or("", |p| p.terminal_id.as_str());
    let prun = proc_entry.map_or("", |p| p.process_run_uuid.as_str());
    let lid = proc_entry.and_then(|p| p.lease_id.as_deref()).unwrap_or("");
    let seq = i64::try_from(proc_entry.map_or(1, |p| p.input_seq.max(1))).unwrap_or(1);
    let initial_input = if term.terminal_input_draft.is_empty() {
        "status\n"
    } else {
        term.terminal_input_draft.as_str()
    };
    Some(CommandSpec {
        summary: "Envoyer une entrée PTY sous lease et fence (aucun retry automatique)",
        project_id: pid,
        aggregate_id: tid.parse::<Uuid>().unwrap_or_else(|_| Uuid::nil()),
        expected_revision: proc_entry.map_or(Revision::new(1), |p| p.revision),
        requires_confirmation: false,
        fields: vec![
            uuid_f("terminal_id", "ID terminal", tid, true, "UUID terminal"),
            uuid_f(
                "process_run_uuid",
                "UUID exécution",
                prun,
                true,
                "UUID processus",
            ),
            uuid_f("lease_id", "ID lease", lid, true, "Lease actif"),
            int_f(
                "fence",
                "Fence",
                i64::try_from(proc_entry.map_or(1, |p| p.fence.max(1))).unwrap_or(1),
                1,
                i64::MAX,
                true,
                "Barrière",
            ),
            int_f(
                "input_seq",
                "Séquence input",
                seq,
                1,
                i64::MAX,
                true,
                "Compteur monotone par processus",
            ),
            txt(
                "input",
                "Texte à envoyer",
                initial_input,
                true,
                "Encodé en octets UTF-8",
            ),
        ],
    })
}

fn spec_terminal_resize_release(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let proc_entry = state
        .spaces
        .terminals
        .processes
        .get(state.spaces.terminals.selected_process);
    let tid = proc_entry.map_or("", |p| p.terminal_id.as_str());
    let prun = proc_entry.map_or("", |p| p.process_run_uuid.as_str());
    let lid = proc_entry.and_then(|p| p.lease_id.as_deref()).unwrap_or("");
    let agg = tid.parse::<Uuid>().unwrap_or_else(|_| Uuid::nil());
    let rev = proc_entry.map_or(Revision::new(1), |p| p.revision);
    let fence = i64::try_from(proc_entry.map_or(1, |p| p.fence.max(1))).unwrap_or(1);
    let base_fields = || {
        vec![
            uuid_f("terminal_id", "ID terminal", tid, true, "UUID terminal"),
            uuid_f(
                "process_run_uuid",
                "UUID exécution",
                prun,
                true,
                "UUID processus",
            ),
            uuid_f("lease_id", "ID lease", lid, true, "Lease actif"),
            int_f("fence", "Fence", fence, 1, i64::MAX, true, "Barrière"),
        ]
    };

    match op {
        OperationName::ResizeTerminal => {
            let mut fields = base_fields();
            fields.push(int_f("rows", "Lignes", 24, 5, 200, true, "Hauteur PTY"));
            fields.push(int_f("cols", "Colonnes", 100, 20, 400, true, "Largeur PTY"));
            Some(CommandSpec {
                summary: "Redimensionner le PTY sous lease et fence détenus",
                project_id: pid,
                aggregate_id: agg,
                expected_revision: rev,
                requires_confirmation: false,
                fields,
            })
        }
        OperationName::ReleaseTerminal => Some(CommandSpec {
            summary: "Libérer le lease exclusif sans arrêter le processus",
            project_id: pid,
            aggregate_id: agg,
            expected_revision: rev,
            requires_confirmation: false,
            fields: base_fields(),
        }),
        _ => None,
    }
}

fn spec_terminals_process(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let proc_entry = state
        .spaces
        .terminals
        .processes
        .get(state.spaces.terminals.selected_process);
    let uncertain = state
        .spaces
        .terminals
        .uncertain_actions
        .get(state.spaces.terminals.selected_uncertain)
        .filter(|u| u.kind == crate::spaces::terminals::UncertainEntryKind::BrokerAction)
        .or_else(|| {
            state
                .spaces
                .terminals
                .uncertain_actions
                .iter()
                .find(|u| u.kind == crate::spaces::terminals::UncertainEntryKind::BrokerAction)
        });

    Some(match op {
        OperationName::StopProcess => {
            let tid = proc_entry.map_or("", |p| p.terminal_id.as_str());
            CommandSpec {
                summary: "Arrêter proprement le processus supervisé sélectionné",
                project_id: pid,
                aggregate_id: tid.parse::<Uuid>().unwrap_or_else(|_| Uuid::nil()),
                expected_revision: proc_entry.map_or(Revision::new(1), |p| p.revision),
                requires_confirmation: true,
                fields: vec![
                    uuid_f("terminal_id", "ID terminal", tid, true, "UUID terminal"),
                    txt("reason", "Motif", "Arrêt demandé depuis TUI", true, "Motif"),
                ],
            }
        }
        OperationName::ReconcileProcess => {
            let tid = proc_entry.map_or("", |p| p.terminal_id.as_str());
            let prun = proc_entry.map_or("", |p| p.process_run_uuid.as_str());
            let action_id = uncertain.map_or("", |u| u.action_id.as_str());
            let dispatch = uncertain
                .and_then(|u| u.last_dispatch_id.as_deref())
                .unwrap_or("");
            CommandSpec {
                summary: "Attester une libération PTY incertaine sans retry aveugle",
                project_id: pid,
                aggregate_id: tid.parse::<Uuid>().unwrap_or_else(|_| Uuid::nil()),
                expected_revision: proc_entry.map_or(Revision::new(1), |p| p.revision),
                requires_confirmation: true,
                fields: vec![
                    uuid_f(
                        "terminal_id",
                        "ID terminal",
                        tid,
                        true,
                        "UUID terminal non nul",
                    ),
                    uuid_f(
                        "process_run_uuid",
                        "UUID exécution",
                        prun,
                        true,
                        "UUID run physique",
                    ),
                    uuid_f(
                        "source_action_id",
                        "ID action source",
                        action_id,
                        true,
                        "UUID action",
                    ),
                    uuid_f(
                        "source_dispatch_id",
                        "ID dispatch source",
                        dispatch,
                        true,
                        "UUID dispatch",
                    ),
                ],
            }
        }
        _ => return None,
    })
}

fn spec_connectors(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let conn = state
        .spaces
        .settings
        .connectors
        .get(state.spaces.settings.selected_connector);
    let fresh = crate::backend::fresh_uuid();

    match op {
        OperationName::ConnectAccount => Some(spec_connect_account(state, conn, fresh)),
        OperationName::CancelAccountConnection
        | OperationName::DisconnectAccount
        | OperationName::TestConnectorAccount => {
            let cid = conn.map_or("", |c| c.account_id.as_str());
            Some(CommandSpec {
                summary: "Gérer ou tester la connexion du compte connecteur sélectionné",
                project_id: state.spaces.overview.selected_project,
                aggregate_id: cid.parse::<Uuid>().unwrap_or_else(|_| Uuid::nil()),
                expected_revision: conn.map_or(Revision::new(1), |c| c.revision),
                requires_confirmation: op != OperationName::TestConnectorAccount,
                fields: vec![
                    txt("account_id", "ID compte", cid, true, "Identifiant compte"),
                    txt("reason", "Motif", "Action connecteur TUI", false, "Motif"),
                ],
            })
        }
        _ => None,
    }
}

fn spec_connect_account(
    state: &TuiState,
    conn: Option<&crate::spaces::settings::ConnectorView>,
    fresh: Uuid,
) -> CommandSpec {
    let provider = conn.map_or("google_drive", |c| match c.provider.as_str() {
        "onedrive" => "microsoft_graph",
        other => other,
    });
    let extras = conn.and_then(|c| state.spaces.settings.connector_extras.get(&c.account_id));
    let is_secret_ref = provider == "notion"
        || conn.is_some_and(|c| canonical_connector_auth_mode(&c.auth_mode) == "secret_ref")
        || extras.and_then(|e| e.secret_ref_id.as_ref()).is_some();
    let default_auth = if is_secret_ref {
        "secret_ref"
    } else {
        "oauth_pkce"
    };
    let default_profile_ref = extras.and_then(|e| e.profile_ref.as_deref()).unwrap_or("");
    let default_client_profile = canonical_connector_client_profile(
        extras.and_then(|e| e.client_profile.as_deref()),
        (!default_profile_ref.is_empty()).then_some(default_profile_ref),
        is_secret_ref,
    );
    let default_secret_ref = extras
        .and_then(|e| e.secret_ref_id.as_deref())
        .unwrap_or("");
    let (aggregate_id, expected_revision) = if is_secret_ref {
        (
            conn.and_then(|c| c.account_id.parse::<Uuid>().ok())
                .unwrap_or(fresh),
            conn.map_or(Revision::INITIAL, |c| c.revision),
        )
    } else {
        (fresh, Revision::INITIAL)
    };
    CommandSpec {
        summary: "Initier la connexion OAuth PKCE ou SecretRef d'un connecteur",
        project_id: state.spaces.overview.selected_project,
        aggregate_id,
        expected_revision,
        requires_confirmation: true,
        fields: vec![
            enum_f(
                "provider",
                "Fournisseur",
                provider,
                &["google_drive", "microsoft_graph", "notion", "mcp"],
                "Fournisseur",
            ),
            enum_f(
                "auth_mode",
                "Mode auth",
                default_auth,
                &["oauth_pkce", "secret_ref"],
                "oauth_pkce ou secret_ref",
            ),
            enum_f(
                "client_profile",
                "Profil client",
                default_client_profile,
                &["ovpt_official", "bring_your_own", "internal_token"],
                "ovpt_official | bring_your_own | internal_token",
            ),
            txt(
                "profile_ref",
                "Réf profil (BYO)",
                default_profile_ref,
                false,
                "Requis si bring_your_own",
            ),
            txt(
                "secret_ref_id",
                "ID SecretRef",
                default_secret_ref,
                false,
                "Requis si auth_mode=secret_ref",
            ),
        ],
    }
}

fn spec_providers(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let prof = state
        .spaces
        .settings
        .providers
        .get(state.spaces.settings.selected_provider);
    match op {
        OperationName::SetProviderProfile => Some(spec_set_provider_profile(state, prof)),
        OperationName::TestProviderProfile => Some(spec_test_provider_profile(state, prof)),
        _ => None,
    }
}

fn spec_set_provider_profile(
    state: &TuiState,
    prof: Option<&crate::spaces::settings::ProviderProfileView>,
) -> CommandSpec {
    let agg = prof
        .and_then(|p| p.profile_id.parse::<Uuid>().ok())
        .unwrap_or_else(crate::backend::fresh_uuid);
    CommandSpec {
        summary: "Enregistrer ou mettre à jour un profil fournisseur (zéro clé secrète en clair)",
        project_id: state.spaces.overview.selected_project,
        aggregate_id: agg,
        expected_revision: prof.map_or(Revision::INITIAL, |p| p.revision),
        requires_confirmation: true,
        fields: vec![
            uuid_f(
                "profile_id",
                "ID profil",
                &agg.to_string(),
                false,
                "UUID cible de profil",
            ),
            enum_f(
                "provider_kind",
                "Fournisseur",
                prof.map_or("ollama", |p| p.provider_kind.as_str()),
                &[
                    "ollama",
                    "lmstudio",
                    "llama_cpp",
                    "openai_compatible",
                    "openai",
                    "anthropic",
                ],
                "Kind",
            ),
            txt(
                "model",
                "Modèle",
                prof.map_or("qwen3", |p| p.model.as_str()),
                true,
                "Identifiant modèle",
            ),
            enum_f(
                "locality",
                "Localité",
                "local_only",
                &["local_only", "approved_remote"],
                "local_only interdit repli cloud",
            ),
            txt(
                "secret_ref",
                "SecretRef",
                prof.and_then(|p| p.secret_ref.as_deref()).unwrap_or(""),
                false,
                "Référence opaque",
            ),
        ],
    }
}

fn spec_test_provider_profile(
    state: &TuiState,
    prof: Option<&crate::spaces::settings::ProviderProfileView>,
) -> CommandSpec {
    let pid_str = prof.map_or("", |p| p.profile_id.as_str());
    CommandSpec {
        summary: "Valider passivement la configuration du profil fournisseur",
        project_id: state.spaces.overview.selected_project,
        aggregate_id: pid_str.parse::<Uuid>().unwrap_or_else(|_| Uuid::nil()),
        expected_revision: prof.map_or(Revision::new(1), |p| p.revision),
        requires_confirmation: false,
        fields: vec![
            txt(
                "profile_id",
                "ID profil",
                pid_str,
                true,
                "Identifiant du profil cible",
            ),
            int_f(
                "profile_version",
                "Version",
                i64::try_from(prof.map_or(1, |p| p.profile_version)).unwrap_or(1),
                1,
                999,
                true,
                "Version",
            ),
            enum_f(
                "locality",
                "Localité",
                "local_only",
                &["local_only", "approved_remote"],
                "Localité",
            ),
        ],
    }
}

fn spec_policy_and_settings(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let lineage = ctx_lineage(state);

    Some(match op {
        OperationName::SetPolicy => CommandSpec {
            summary: "Basculer la politique de sécurité et d'isolation effective",
            project_id: None,
            aggregate_id: lineage,
            expected_revision: state.spaces.settings.policy_revision,
            requires_confirmation: true,
            fields: vec![
                enum_f(
                    "isolation_mode",
                    "Isolation",
                    "strict",
                    &["standard", "strict"],
                    "standard vs strict",
                ),
                txt(
                    "reason",
                    "Motif",
                    "Changement explicite depuis TUI",
                    true,
                    "Justification",
                ),
            ],
        },
        OperationName::ConfigureGuard => spec_configure_guard(state, lineage),
        OperationName::SetSettings => CommandSpec {
            summary: "Régler la capacité d'admission (défaut 5 / plafond 50) et la réserve contrôle",
            project_id: None,
            aggregate_id: lineage,
            expected_revision: state.spaces.settings.settings_revision,
            requires_confirmation: true,
            fields: vec![
                int_f(
                    "max_active_executions",
                    "Slots admission (1..50)",
                    i64::try_from(state.spaces.settings.execution_pool_limit.unwrap_or(5))
                        .unwrap_or(5),
                    1,
                    50,
                    true,
                    "Défaut 5, max 50",
                ),
                enum_f(
                    "control_reserve_mode",
                    "Mode réserve",
                    &state.spaces.settings.execution_pool.control_reserve_mode,
                    &["soft", "hard"],
                    "soft/hard",
                ),
            ],
        },
        _ => return None,
    })
}

fn spec_configure_guard(state: &TuiState, lineage: Uuid) -> CommandSpec {
    let cur_mode = state
        .spaces
        .settings
        .guard_health
        .guard_mode
        .as_deref()
        .filter(|m| matches!(*m, "broker_only" | "guard_optional" | "guard_required"))
        .unwrap_or("broker_only");
    let cur_map = if cur_mode == "broker_only" {
        "none_accepted"
    } else {
        state
            .spaces
            .settings
            .guard_health
            .guard_mapping_profile
            .as_deref()
            .filter(|p| !p.trim().is_empty() && *p != "unverified" && *p != "none_accepted")
            .unwrap_or("unleash.guard_mapping.approval_v1")
    };
    let default_fallback = if cur_mode == "guard_optional" {
        "policy.local.fallback.v1"
    } else {
        ""
    };
    let default_transport = if cur_mode == "broker_only" {
        "none"
    } else {
        "https_tls"
    };
    CommandSpec {
        summary: "Configurer AI-Guard (mode, transport, endpoint, SecretRef et mapping)",
        project_id: None,
        aggregate_id: lineage,
        expected_revision: state.spaces.settings.policy_revision,
        requires_confirmation: true,
        fields: vec![
            enum_f(
                "guard_mode",
                "Mode AI-Guard",
                cur_mode,
                &["broker_only", "guard_optional", "guard_required"],
                "broker_only | guard_optional | guard_required",
            ),
            enum_f(
                "transport",
                "Transport",
                default_transport,
                &["none", "https_tls", "https_mtls"],
                "none | https_tls | https_mtls",
            ),
            txt(
                "endpoint",
                "Endpoint",
                "",
                false,
                "Requis si guard_optional / guard_required",
            ),
            txt(
                "secret_ref_id",
                "Réf secret (SecretRef)",
                "",
                false,
                "Référence opaque optionnelle",
            ),
            txt(
                "fallback_policy_ref",
                "Politique de repli",
                default_fallback,
                false,
                "Requis si guard_optional (policy.local.fallback.v1)",
            ),
            txt(
                "guard_mapping_profile",
                "Profil mapping",
                cur_map,
                true,
                "none_accepted ou unleash.guard_mapping.approval_v1",
            ),
            txt(
                "reason",
                "Motif",
                "Configuration AI-Guard TUI",
                true,
                "Justification",
            ),
        ],
    }
}

fn spec_secrets_specs(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let prof = state
        .spaces
        .settings
        .providers
        .get(state.spaces.settings.selected_provider);
    let fresh = crate::backend::fresh_uuid();

    Some(match op {
        OperationName::SetSecretReference => CommandSpec {
            summary: "Lier une référence opaque SecretRef déjà importée",
            project_id: state.spaces.overview.selected_project,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: false,
            fields: vec![
                txt(
                    "opaque_secret_ref",
                    "SecretRef opaque",
                    prof.and_then(|p| p.secret_ref.as_deref()).unwrap_or(""),
                    true,
                    "Référence opaque sans valeur en clair",
                ),
                txt(
                    "target_kind",
                    "Type cible",
                    "provider_profile",
                    true,
                    "provider_profile/connector_account",
                ),
                txt(
                    "target_id",
                    "ID cible",
                    prof.map_or("", |p| p.profile_id.as_str()),
                    true,
                    "Identifiant cible",
                ),
            ],
        },
        OperationName::RevokeSecretReference => CommandSpec {
            summary: "Révoquer une référence opaque SecretRef",
            project_id: state.spaces.overview.selected_project,
            aggregate_id: fresh,
            expected_revision: Revision::new(1),
            requires_confirmation: true,
            fields: vec![
                txt(
                    "secret_ref_id",
                    "ID SecretRef",
                    prof.and_then(|p| p.secret_ref.as_deref()).unwrap_or(""),
                    true,
                    "Référence",
                ),
                enum_f(
                    "revocation",
                    "Portée",
                    "local_only",
                    &["local_only", "local_and_remote"],
                    "Portée",
                ),
                txt(
                    "reason",
                    "Motif",
                    "Révocation demandée par l'opérateur",
                    false,
                    "Motif",
                ),
            ],
        },
        _ => return None,
    })
}

fn spec_action_approval_spec(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::ResolveActionApproval {
        return None;
    }
    let approval = state.spaces.terminals.selected_approval_entry();
    let aid_str = approval.map_or("", |a| a.action_id.as_str());
    let agg = aid_str.parse::<Uuid>().unwrap_or_else(|_| Uuid::nil());
    let scope = approval.map_or("external_dispatch", |a| a.approval_scope.as_str());
    let digest = approval.map_or("", |a| a.payload_digest.as_str());
    let rev = approval.map_or(Revision::new(1), |a| a.revision);
    let proj = approval
        .and_then(|a| a.project_id)
        .or(state.spaces.overview.selected_project);
    Some(CommandSpec {
        summary: "Approuver ou refuser une action externe AI-Guard sur digest exact",
        project_id: proj,
        aggregate_id: agg,
        expected_revision: rev,
        requires_confirmation: true,
        fields: vec![
            uuid_f("action_id", "ID action", aid_str, true, "UUID action"),
            txt("approval_scope", "Périmètre", scope, true, "Portée exacte"),
            sha_f(
                "payload_digest",
                "Digest payload",
                digest,
                true,
                "sha256:...",
            ),
            enum_f(
                "decision",
                "Décision",
                "approve",
                &["approve", "deny"],
                "approve/deny",
            ),
            txt(
                "reason",
                "Motif",
                "Revue humaine AI-Guard",
                true,
                "Justification",
            ),
        ],
    })
}

fn spec_action_reconcile_outcome(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let uncertain = state
        .spaces
        .terminals
        .uncertain_actions
        .get(state.spaces.terminals.selected_uncertain)
        .filter(|u| u.kind == crate::spaces::terminals::UncertainEntryKind::BrokerAction)
        .or_else(|| {
            state
                .spaces
                .terminals
                .uncertain_actions
                .iter()
                .find(|u| u.kind == crate::spaces::terminals::UncertainEntryKind::BrokerAction)
        });
    let aid = uncertain.and_then(|u| u.action_id.parse::<Uuid>().ok());
    let rev = uncertain.map_or(Revision::new(1), |u| u.revision);

    Some(match op {
        OperationName::ReconcileAction => CommandSpec {
            summary: "Réconcilier manuellement une action OutcomeUnknown sans retry aveugle",
            project_id: pid,
            aggregate_id: aid.unwrap_or_else(Uuid::nil),
            expected_revision: rev,
            requires_confirmation: true,
            fields: vec![
                uuid_f(
                    "action_id",
                    "ID action",
                    &opt_uuid_str(aid),
                    true,
                    "UUID action",
                ),
                enum_f(
                    "outcome",
                    "Issue observée",
                    "unknown",
                    &[
                        "confirmed_success",
                        "confirmed_failure_no_effect",
                        "still_running",
                        "conflict",
                        "unknown",
                        "observation_unavailable",
                    ],
                    "Observation",
                ),
                txt(
                    "reason",
                    "Motif",
                    "Inspection humaine sans retry auto",
                    true,
                    "Justification",
                ),
            ],
        },
        OperationName::ResolveActionOutcome => CommandSpec {
            summary: "Statuer explicitement sur une issue incertaine documentée",
            project_id: pid,
            aggregate_id: aid.unwrap_or_else(Uuid::nil),
            expected_revision: rev,
            requires_confirmation: true,
            fields: vec![
                uuid_f(
                    "action_id",
                    "ID action",
                    &opt_uuid_str(aid),
                    true,
                    "UUID action",
                ),
                enum_f(
                    "disposition",
                    "Disposition",
                    "acknowledge_unknown",
                    &[
                        "acknowledge_unknown",
                        "confirmed_external_failure",
                        "compensated",
                    ],
                    "Disposition",
                ),
                txt(
                    "reason",
                    "Motif",
                    "Disposition humaine enregistrée",
                    true,
                    "Justification",
                ),
            ],
        },
        _ => return None,
    })
}

fn spec_authority_subjects(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let pid = opt_project(state);
    let lineage = ctx_lineage(state);
    let inv_id = state
        .spaces
        .agents
        .invocations
        .get(state.spaces.agents.selected_invocation)
        .and_then(|i| i.invocation_id.parse::<Uuid>().ok());
    let selected_agent = state
        .spaces
        .agents
        .entries
        .get(state.spaces.agents.selected_agent);
    let agent_governance = selected_agent.and_then(|a| a.governance.as_ref());
    let agent_id = state
        .spaces
        .agents
        .entries
        .get(state.spaces.agents.selected_agent)
        .and_then(|a| a.agent_id.parse::<Uuid>().ok());

    Some(match op {
        OperationName::ResumeRecoveredInvocation => CommandSpec {
            summary: "Reprendre une invocation récupérée après neutralisation vérifiée",
            project_id: pid,
            aggregate_id: inv_id.unwrap_or_else(Uuid::nil),
            expected_revision: Revision::new(1),
            requires_confirmation: true,
            fields: vec![
                uuid_f(
                    "invocation_id",
                    "ID invocation",
                    &opt_uuid_str(inv_id),
                    true,
                    "UUID invocation",
                ),
                txt(
                    "reason",
                    "Motif",
                    "Neutralisation vérifiée avant reprise",
                    true,
                    "Justification",
                ),
            ],
        },
        OperationName::SuspendSubject
        | OperationName::ResumeSubject
        | OperationName::RevokeSubject => CommandSpec {
            summary: "Suspendre, reprendre ou révoquer l'autorité d'un sujet",
            project_id: pid,
            aggregate_id: agent_id.unwrap_or(lineage),
            expected_revision: Revision::new(
                agent_governance
                    .and_then(|g| g.get("revision"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            ),
            requires_confirmation: true,
            fields: vec![
                txt(
                    "subject_kind",
                    "Type sujet",
                    "agent",
                    true,
                    "agent/principal/project",
                ),
                txt(
                    "subject_id",
                    "ID sujet",
                    &opt_uuid_str(agent_id),
                    true,
                    "Identifiant cible",
                ),
                txt(
                    "scope_kind",
                    "Portée",
                    agent_governance
                        .and_then(|g| g.get("scope_kind"))
                        .and_then(Value::as_str)
                        .unwrap_or(if pid.is_some() { "project" } else { "global" }),
                    true,
                    "Portée exacte de la gouvernance",
                ),
                txt(
                    "scope_id",
                    "Identité de portée",
                    &agent_governance_scope_id(agent_governance, pid),
                    true,
                    "Projet UUID ou global",
                ),
                txt(
                    "reason",
                    "Motif",
                    "Décision sécurité opérateur",
                    true,
                    "Justification",
                ),
            ],
        },
        _ => return None,
    })
}

fn agent_governance_scope_id(governance: Option<&Value>, project: Option<ProjectId>) -> String {
    governance
        .and_then(|g| g.get("scope_id"))
        .and_then(Value::as_str)
        .map_or_else(
            || project.map_or_else(|| "global".into(), |p| p.to_string()),
            str::to_owned,
        )
}

fn spec_declassification(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    if op != OperationName::RecordDeclassificationDecision {
        return None;
    }
    let pid = opt_project(state);
    let fresh = crate::backend::fresh_uuid();
    Some(CommandSpec {
        summary: "Enregistrer une décision humaine immuable de déclassification",
        project_id: pid,
        aggregate_id: fresh,
        expected_revision: Revision::INITIAL,
        requires_confirmation: true,
        fields: vec![
            csv_f(
                "sources",
                "Sources",
                "doc:local",
                true,
                "Références sources séparées par virgules ou retours ligne",
            ),
            txt(
                "source_policy",
                "Politique source",
                "project",
                true,
                "Politique avant déclassification (ex. confidential, restricted, project)",
            ),
            txt(
                "target_policy",
                "Politique cible",
                "approved_remote",
                true,
                "Politique après déclassification (ex. project, approved_remote, confidential)",
            ),
            txt(
                "transformation",
                "Transformation",
                "redaction_pii",
                true,
                "Transformation",
            ),
            txt(
                "destination",
                "Destination",
                "approved_remote",
                true,
                "Destination",
            ),
            sha_f("content_digest", "Digest", "", true, "sha256:..."),
            txt("scope", "Portée", "project", true, "Portée"),
            int_f(
                "valid_until_ms",
                "Validité (ms UTC)",
                4_102_444_800_000,
                1_700_000_000_000,
                i64::MAX,
                true,
                "Horodatage futur en millisecondes UTC",
            ),
            txt(
                "justification",
                "Justification",
                "Revue humaine complète",
                true,
                "Obligatoire",
            ),
        ],
    })
}

fn spec_backups(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let fresh = crate::backend::fresh_uuid();
    let selected = state.spaces.terminals.selected_backup_entry();
    let backup_id = selected.map_or("", |b| b.backup_id.as_str());
    let backup_agg = backup_id.parse::<Uuid>().unwrap_or_else(|_| Uuid::nil());
    let manifest_path = selected
        .and_then(|b| b.manifest_path.as_deref())
        .unwrap_or("");
    Some(match op {
        OperationName::RequestBackup => CommandSpec {
            summary: "Déclencher une sauvegarde transactionnelle cohérente du ledger",
            project_id: None,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: true,
            fields: vec![],
        },
        OperationName::ValidateBackup => CommandSpec {
            summary: "Vérifier l'intégrité d'un manifeste de sauvegarde",
            project_id: None,
            aggregate_id: backup_agg,
            expected_revision: Revision::INITIAL,
            requires_confirmation: false,
            fields: vec![
                uuid_f(
                    "backup_id",
                    "ID sauvegarde",
                    backup_id,
                    false,
                    "UUID sauvegarde",
                ),
                txt(
                    "manifest_path",
                    "Chemin manifeste",
                    manifest_path,
                    false,
                    "Chemin autorisé",
                ),
            ],
        },
        OperationName::RestoreBackup => CommandSpec {
            summary: "Restaurer une sauvegarde validée (maintenance exclusive + nouvelle lignée)",
            project_id: None,
            aggregate_id: backup_agg,
            expected_revision: Revision::INITIAL,
            requires_confirmation: true,
            fields: vec![
                uuid_f(
                    "backup_id",
                    "ID sauvegarde",
                    backup_id,
                    true,
                    "UUID sauvegarde",
                ),
                bool_f(
                    "confirm_exclusive_recovery",
                    "Confirmer restauration exclusive",
                    true,
                    "true obligatoire",
                ),
                txt(
                    "reason",
                    "Motif",
                    "Restauration opérateur",
                    false,
                    "Justification",
                ),
            ],
        },
        _ => return None,
    })
}

fn spec_admin_ops(state: &TuiState, op: OperationName) -> Option<CommandSpec> {
    let lineage = ctx_lineage(state);
    let fresh = crate::backend::fresh_uuid();
    let daemon_rev = if state.spaces.overview_meta.daemon_revision > Revision::INITIAL {
        state.spaces.overview_meta.daemon_revision
    } else {
        state.draft_base_revision
    };
    Some(match op {
        OperationName::PurgeHistory => CommandSpec {
            summary: "Purger l'historique conformément aux bornes minimales de rétention",
            project_id: None,
            aggregate_id: fresh,
            expected_revision: Revision::INITIAL,
            requires_confirmation: true,
            fields: vec![txt(
                "reason",
                "Motif",
                "Purge contrôlée depuis TUI",
                true,
                "Obligatoire",
            )],
        },
        OperationName::StopDaemon => CommandSpec {
            summary: "Arrêter proprement le daemon utilisateur (drain contrôlé)",
            project_id: None,
            aggregate_id: lineage,
            expected_revision: daemon_rev,
            requires_confirmation: true,
            fields: vec![
                txt(
                    "reason",
                    "Motif",
                    "Arrêt daemon demandé depuis TUI",
                    false,
                    "Motif optionnel",
                ),
                int_f(
                    "drain_timeout_ms",
                    "Délai drain (ms)",
                    5000,
                    100,
                    60_000,
                    false,
                    "Millisecondes",
                ),
            ],
        },
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Construction exacte de CommandEnvelope (payloads stricts)
// ---------------------------------------------------------------------------

fn build_command_envelope_parts(
    pool: &ExecutionPoolView,
    drawer: &CommandFormState,
    op: OperationName,
) -> (Option<ProjectId>, Uuid, Revision, Map<String, Value>) {
    let map = field_map(&drawer.fields);
    let mut payload = Map::new();
    let project_id = drawer.project_id;
    let mut aggregate_id = drawer.aggregate_id;
    let mut expected_revision = drawer.expected_revision;

    let _ = payload_overview(
        op,
        &map,
        drawer,
        &mut aggregate_id,
        project_id,
        &mut payload,
    ) || payload_goals(op, &map, &mut aggregate_id, &mut payload)
        || payload_missions(op, &map, &mut aggregate_id, &mut payload)
        || payload_guided_setup(
            op,
            &map,
            &mut aggregate_id,
            &mut expected_revision,
            &mut payload,
        )
        || payload_git_integration(op, &map, &mut aggregate_id, &mut payload)
        || payload_worktrees_and_deps(op, &map, &mut aggregate_id, &mut payload)
        || payload_agents_and_conv(op, &map, &mut aggregate_id, &mut payload)
        || payload_workflow_drafts(op, &map, &mut aggregate_id, &mut payload)
        || payload_workflow_publish_sim(op, &map, &mut aggregate_id, &mut payload)
        || payload_workflow_runs(op, &map, &mut aggregate_id, &mut payload)
        || payload_workflow_run_steps(op, &map, &mut aggregate_id, &mut payload)
        || payload_automation_drafts(
            op,
            &map,
            &mut aggregate_id,
            &mut expected_revision,
            &mut payload,
        )
        || payload_automation_lifecycle(
            op,
            &map,
            &mut aggregate_id,
            &mut expected_revision,
            &mut payload,
        )
        || payload_skills(op, &map, &mut aggregate_id, &mut payload)
        || payload_roles(op, &map, &mut payload)
        || payload_discovery_intent(op, &map, project_id, &mut payload)
        || payload_discovery_decision(op, &map, &mut payload)
        || payload_knowledge_sources(op, &map, &mut aggregate_id, project_id, &mut payload)
        || payload_reports(op, &map, &mut aggregate_id, &mut payload)
        || payload_terminal_acquire(op, &map, &mut aggregate_id, project_id, &mut payload)
        || payload_terminal_stop_reconcile(op, &map, &mut aggregate_id, &mut payload)
        || payload_terminal_lease_io(op, &map, &mut aggregate_id, &mut payload)
        || payload_connectors(
            op,
            &map,
            &mut aggregate_id,
            &mut expected_revision,
            &mut payload,
        )
        || payload_providers(op, &map, &mut aggregate_id, &mut payload)
        || payload_policy_and_settings(pool, op, &map, &mut payload)
        || payload_secrets(op, &map, &mut aggregate_id, &mut payload)
        || payload_actions(op, &map, &mut aggregate_id, &mut payload)
        || payload_authority_subjects(op, &map, &mut aggregate_id, &mut payload)
        || payload_backup_and_admin(op, &map, &mut aggregate_id, &mut payload);

    (project_id, aggregate_id, expected_revision, payload)
}

fn payload_overview(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    drawer: &CommandFormState,
    aggregate_id: &mut Uuid,
    project_id: Option<ProjectId>,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::CreateProject => {
            payload.insert(
                String::from("name"),
                Value::String(str_or(map, "name", "Projet")),
            );
            payload.insert(
                String::from("weight"),
                Value::from(int_or(map, "weight", 5)),
            );
            if let Some(pid) = project_id {
                *aggregate_id = pid.as_uuid();
            }
        }
        OperationName::ReviseProject => {
            payload.insert(
                String::from("name"),
                Value::String(str_or(map, "name", "Alpha")),
            );
            payload.insert(
                String::from("description"),
                Value::String(map.get("description").cloned().unwrap_or_default()),
            );
            payload.insert(
                String::from("weight"),
                Value::from(int_or(map, "weight", 5)),
            );
            payload.insert(
                String::from("primary_root_path"),
                opt_str(map, "primary_root_path").map_or(Value::Null, Value::String),
            );
            let mut sources = drawer.preserved_sources.clone();
            if let Some(path) = opt_str(map, "adopt_workspace_path") {
                if !sources.iter().any(|source| {
                    source.get("path_or_uri").and_then(Value::as_str) == Some(path.as_str())
                }) {
                    sources.push(json!({"kind":"directory","path_or_uri":path,"label":"Espace local","read_only":false}));
                }
                payload.insert("adopt_workspace".into(), json!({"root_path":path}));
            }
            payload.insert(String::from("sources"), Value::Array(sources));
            payload.insert(
                String::from("repositories"),
                Value::Array(drawer.preserved_repositories.clone()),
            );
            payload.insert(
                String::from("settings_json"),
                Value::Object(drawer.preserved_settings_json.clone()),
            );
            if let Some(pid) = project_id {
                *aggregate_id = pid.as_uuid();
            }
        }
        _ => return false,
    }
    true
}

fn payload_goals(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::CreateGoal => {
            payload.insert(
                String::from("title"),
                Value::String(str_or(map, "title", "Goal V1")),
            );
            payload.insert(
                String::from("completion_policy"),
                Value::String(str_or(map, "completion_policy", "mechanical")),
            );
            payload.insert(
                String::from("definition_ref"),
                Value::String(str_or(map, "definition_ref", "goal.v1")),
            );
            let crit = parse_csv(map.get("criteria").map_or("", String::as_str));
            if !crit.is_empty() {
                payload.insert(String::from("criteria"), json!(crit));
            }
            payload.insert(
                String::from("priority"),
                Value::from(int_or(map, "priority", 5)),
            );
        }
        OperationName::ReviseGoal => {
            if let Some(id) = opt_str(map, "goal_id").and_then(|s| Uuid::parse_str(&s).ok()) {
                *aggregate_id = id;
            }
            if let Some(dref) = opt_str(map, "definition_ref") {
                payload.insert(String::from("definition_ref"), Value::String(dref));
            }
            if let Some(c) = opt_str(map, "completion_policy") {
                payload.insert(String::from("completion_policy"), Value::String(c));
            }
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        OperationName::RecordGoalDecision | OperationName::RecordMissionDecision => {
            let sid = str_or(map, "subject_id", &aggregate_id.to_string());
            if let Ok(id) = sid.parse::<Uuid>() {
                *aggregate_id = id;
            }
            payload.insert(String::from("subject_id"), Value::String(sid));
            payload.insert(
                String::from("verdict"),
                Value::String(str_or(map, "verdict", "accept")),
            );
            payload.insert(
                String::from("criteria_revision"),
                Value::from(u64_or(map, "criteria_revision", 1)),
            );
            payload.insert(
                String::from("reviewed_revision"),
                Value::from(u64_or(map, "reviewed_revision", 1)),
            );
            payload.insert(
                String::from("confirmed_explicitly"),
                Value::Bool(bool_or(map, "confirmed_explicitly", true)),
            );
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        _ => return false,
    }
    true
}

fn payload_missions(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::AssignMission => {
            payload.insert(
                String::from("completion_policy"),
                Value::String(str_or(map, "completion_policy", "mechanical")),
            );
            payload.insert(
                String::from("state"),
                Value::String(str_or(map, "state", "active")),
            );
            if let Some(gid) = opt_str(map, "goal_id") {
                payload.insert(String::from("goal_id"), Value::String(gid));
            }
        }
        OperationName::ReviseMission => {
            *aggregate_id = uuid_or(map, "mission_id", *aggregate_id);
            if let Some(la) = opt_str(map, "leader_agent_id") {
                payload.insert(String::from("leader_agent_id"), Value::String(la));
            }
            if let Some(cp) = opt_str(map, "completion_policy") {
                payload.insert(String::from("completion_policy"), Value::String(cp));
            }
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        OperationName::PauseMission
        | OperationName::ResumeMission
        | OperationName::CancelMission => {
            *aggregate_id = uuid_or(map, "mission_id", *aggregate_id);
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        _ => return false,
    }
    true
}

fn payload_guided_setup(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    expected_revision: &mut Revision,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::CreateGuidedSetupDraft => {
            payload.insert(
                String::from("template_id"),
                Value::String(str_or(map, "template_id", "template.reconcile-csv")),
            );
            payload.insert(
                String::from("name"),
                Value::String(str_or(map, "name", "Rapprocher deux CSV")),
            );
            payload.insert(
                String::from("goal"),
                Value::String(str_or(map, "goal", "Rapprocher deux CSV")),
            );
            payload.insert(
                String::from("completion_criteria"),
                json!(parse_csv(
                    map.get("completion_criteria")
                        .map_or("Preuves enregistrées", String::as_str)
                )),
            );
            payload.insert(
                String::from("model_policy"),
                Value::String(str_or(map, "model_policy", "forbidden")),
            );
        }
        OperationName::SaveGuidedSetupDraft => {
            *aggregate_id = uuid_or(map, "draft_id", *aggregate_id);
            let model_policy = str_or(map, "model_policy", "forbidden");
            let mode = if model_policy == "forbidden" {
                "replay"
            } else {
                "supervised"
            };
            payload.insert(
                String::from("name"),
                Value::String(str_or(map, "name", "Brouillon guidé")),
            );
            payload.insert(
                String::from("goal"),
                Value::String(str_or(map, "goal", "Objectif")),
            );
            payload.insert(
                String::from("completion_criteria"),
                json!(parse_csv(
                    map.get("completion_criteria")
                        .map_or("Preuves enregistrées", String::as_str)
                )),
            );
            payload.insert(
                String::from("sources"),
                json!(parse_csv(map.get("sources").map_or("", String::as_str))),
            );
            payload.insert(String::from("mode"), Value::String(String::from(mode)));
            payload.insert(String::from("model_policy"), Value::String(model_policy));
            if let Some(raw_params) = opt_str(map, "parameters")
                && let Ok(obj) = serde_json::from_str::<Map<String, Value>>(&raw_params)
            {
                payload.insert(String::from("parameters"), Value::Object(obj));
            }
            if let Some(pref) = opt_str(map, "provider_profile_ref") {
                payload.insert(String::from("provider_profile_ref"), Value::String(pref));
            }
            if let Some(raw_budget) = opt_str(map, "budget_micros")
                && let Ok(budget) = raw_budget.parse::<u64>()
            {
                payload.insert(String::from("budget_micros"), Value::from(budget));
            }
            payload.insert(
                String::from("policy_refs"),
                json!(parse_csv(map.get("policy_refs").map_or("", String::as_str))),
            );
        }
        OperationName::ValidateGuidedSetup => {
            let did = str_or(map, "draft_id", &aggregate_id.to_string());
            if let Ok(u) = did.parse::<Uuid>() {
                *aggregate_id = u;
            }
            payload.insert(String::from("draft_id"), Value::String(did));
            payload.insert(
                String::from("template_id"),
                Value::String(str_or(map, "template_id", "template.reconcile-csv")),
            );
        }
        OperationName::ApplyGuidedSetup => {
            payload_guided_apply(map, aggregate_id, expected_revision, payload);
        }
        _ => return false,
    }
    true
}

fn payload_guided_apply(
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    expected_revision: &mut Revision,
    payload: &mut Map<String, Value>,
) {
    if let Some(did) = opt_str(map, "draft_id") {
        if let Ok(u) = did.parse::<Uuid>()
            && !u.is_nil()
        {
            *aggregate_id = u;
        }
        payload.insert(String::from("draft_id"), Value::String(did));
    }
    let rev = u64_or(map, "draft_revision", expected_revision.as_u64());
    *expected_revision = Revision::new(rev);
    payload.insert(String::from("draft_revision"), Value::from(rev));
    if let Some(ch) = opt_str(map, "content_hash") {
        payload.insert(String::from("content_hash"), Value::String(ch));
    }
    payload.insert(
        String::from("template_id"),
        Value::String(str_or(map, "template_id", "template.reconcile-csv")),
    );
    if let Some(vid) = opt_str(map, "validation_id") {
        payload.insert(String::from("validation_id"), Value::String(vid));
    }
    if let Some(prev) = opt_str(map, "preview_digest") {
        payload.insert(String::from("preview_digest"), Value::String(prev));
    }
    payload.insert(
        String::from("model_policy"),
        Value::String(str_or(map, "model_policy", "forbidden")),
    );
}

fn payload_git_integration(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::PrepareIntegration => {
            let source_hex = str_or(map, "source_oid", "");
            let target_hex = str_or(map, "expected_target_oid", "");
            let source_fmt = if source_hex.len() == 64 {
                "sha256"
            } else {
                "sha1"
            };
            let target_fmt = if target_hex.len() == 64 {
                "sha256"
            } else {
                "sha1"
            };
            payload.insert(
                String::from("repo_id"),
                Value::String(str_or(map, "repo_id", "")),
            );
            payload.insert(
                String::from("mission_id"),
                Value::String(str_or(map, "mission_id", "")),
            );
            payload.insert(
                String::from("source_oid"),
                json!({ "format": source_fmt, "hex": source_hex }),
            );
            payload.insert(
                String::from("target_ref"),
                Value::String(str_or(map, "target_ref", "refs/heads/unleash-integration")),
            );
            payload.insert(
                String::from("expected_target_oid"),
                json!({ "format": target_fmt, "hex": target_hex }),
            );
            payload.insert(
                String::from("strategy"),
                Value::String(str_or(map, "strategy", "ff_only")),
            );
            payload.insert(
                String::from("workflow_run_id"),
                Value::String(str_or(map, "workflow_run_id", "")),
            );
            payload.insert(
                String::from("policy_version"),
                Value::String(String::from("unleash.git.v1")),
            );
            payload.insert(
                String::from("required_validation_ids"),
                Value::Array(Vec::new()),
            );
        }
        OperationName::PublishIntegration => {
            if let Some(cid) = opt_str(map, "candidate_id") {
                if let Ok(u) = cid.parse::<Uuid>()
                    && !u.is_nil()
                {
                    *aggregate_id = u;
                }
                payload.insert(String::from("candidate_id"), Value::String(cid));
            }
            payload.insert(
                String::from("target_ref"),
                Value::String(str_or(map, "target_ref", "refs/heads/unleash-integration")),
            );
            if let Some(r) = opt_str(map, "repo_id") {
                payload.insert(String::from("repo_id"), Value::String(r));
            }
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        _ => return false,
    }
    true
}

fn payload_worktrees_and_deps(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::RetireWorktree => {
            *aggregate_id = uuid_or(map, "worktree_id", *aggregate_id);
            payload.insert(
                String::from("worktree_id"),
                Value::String(aggregate_id.to_string()),
            );
            if let Some(p) = opt_str(map, "path") {
                payload.insert(String::from("path"), Value::String(p));
            }
            if let Some(rp) = opt_str(map, "retention_policy") {
                payload.insert(String::from("retention_policy"), Value::String(rp));
            }
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        OperationName::RequestDependency => {
            payload.insert(
                String::from("producer_mission_id"),
                Value::String(str_or(map, "producer_mission_id", "")),
            );
            payload.insert(
                String::from("consumer_mission_id"),
                Value::String(str_or(map, "consumer_mission_id", "")),
            );
            payload.insert(
                String::from("expected_resource_ref"),
                Value::String(str_or(map, "expected_resource_ref", "artifact:build")),
            );
        }
        _ => return false,
    }
    true
}

fn payload_agents_and_conv(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::CreateAgent => {
            payload_create_agent(map, payload);
        }
        OperationName::AssignTask => {
            *aggregate_id = uuid_or(map, "task_id", *aggregate_id);
            payload.insert(
                String::from("agent_id"),
                Value::String(str_or(map, "agent_id", "")),
            );
        }
        OperationName::RequestInterruption => {
            let tid = str_or(map, "invocation_id", &aggregate_id.to_string());
            if let Ok(u) = tid.parse::<Uuid>() {
                *aggregate_id = u;
            }
            payload.insert(
                String::from("target_kind"),
                Value::String(str_or(map, "target_kind", "invocation")),
            );
            payload.insert(String::from("target_id"), Value::String(tid));
            payload.insert(
                String::from("reason"),
                Value::String(str_or(map, "reason", "Interruption TUI")),
            );
        }
        OperationName::RequestAgentReassignment => {
            *aggregate_id = uuid_or(map, "agent_id", *aggregate_id);
            payload.insert(
                String::from("reason"),
                Value::String(str_or(map, "reason", "Réaffectation TUI")),
            );
        }
        OperationName::SendHumanMessage => {
            *aggregate_id = uuid_or(map, "conversation_id", *aggregate_id);
            payload.insert(
                String::from("conversation_id"),
                Value::String(str_or(map, "conversation_id", "")),
            );
            payload.insert(
                String::from("body"),
                Value::String(str_or(map, "body", "Message TUI")),
            );
            if let Some(profile_id) = opt_str(map, "profile_id") {
                payload.insert(
                    String::from("assistant_request"),
                    json!({
                        "profile_id": profile_id,
                        "profile_version": int_or(map, "profile_version", 1),
                        "model_policy": str_or(map, "model_policy", "allowed_bounded"),
                        "max_output_tokens": int_or(map, "max_output_tokens", 512),
                        "timeout_ms": int_or(map, "timeout_ms", 60_000)
                    }),
                );
            }
            let cit = parse_csv(map.get("citations").map_or("", String::as_str));
            if !cit.is_empty() {
                payload.insert(String::from("citations"), json!(cit));
            }
        }
        OperationName::RequestContextCompaction => {
            *aggregate_id = uuid_or(map, "session_id", *aggregate_id);
            payload.insert(
                String::from("session_id"),
                Value::String(aggregate_id.to_string()),
            );
            payload.insert(
                String::from("reason"),
                Value::String(str_or(map, "reason", "operator_request")),
            );
        }
        _ => return false,
    }
    true
}

fn payload_create_agent(map: &BTreeMap<&'static str, String>, payload: &mut Map<String, Value>) {
    if str_or(map, "mode", "task_worker") == "bootstrap_project_leader" {
        payload.extend(Map::from_iter([
            ("mode".into(), json!("bootstrap_project_leader")),
            ("level".into(), json!("N+2")),
            (
                "role_binding_ref".into(),
                json!(str_or(map, "role_binding_ref", "")),
            ),
            ("objective".into(), json!(str_or(map, "objective", ""))),
        ]));
        return;
    }
    if str_or(map, "mode", "task_worker") == "operator_delegation" {
        payload.extend(Map::from_iter([
            ("mode".into(), json!("operator_delegation")),
            ("level".into(), json!(str_or(map, "level", "N"))),
            (
                "organization_parent_id".into(),
                json!(str_or(map, "organization_parent_id", "")),
            ),
            (
                "owner_agent_id".into(),
                json!(str_or(map, "owner_agent_id", "")),
            ),
            ("scope_ref".into(), json!(str_or(map, "scope_ref", ""))),
            (
                "role_binding_ref".into(),
                json!(str_or(map, "role_binding_ref", "")),
            ),
            ("objective".into(), json!(str_or(map, "objective", ""))),
            ("mission_id".into(), json!(str_or(map, "mission_id", ""))),
            (
                "mission_revision".into(),
                json!(u64_or(map, "mission_revision", 1)),
            ),
        ]));
        return;
    }
    payload.insert(
        String::from("mission_id"),
        Value::String(str_or(map, "mission_id", "")),
    );
    payload.insert(
        String::from("mission_revision"),
        Value::from(u64_or(map, "mission_revision", 1)),
    );
    payload.insert(
        String::from("task_id"),
        Value::String(str_or(map, "task_id", "")),
    );
    payload.insert(
        String::from("task_revision"),
        Value::from(u64_or(map, "task_revision", 1)),
    );
}

fn payload_workflow_drafts(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::CreateWorkflowDraft => {
            payload.insert(
                String::from("source"),
                json!({ "kind": "text", "text": map.get("text").cloned().unwrap_or_default() }),
            );
        }
        OperationName::SaveWorkflowDraft => {
            payload.insert(
                String::from("text"),
                Value::String(map.get("text").cloned().unwrap_or_default()),
            );
        }
        OperationName::ValidateWorkflowDraft => {
            let did = str_or(map, "draft_id", &aggregate_id.to_string());
            if let Ok(u) = did.parse::<Uuid>() {
                *aggregate_id = u;
            }
            payload.insert(String::from("draft_id"), Value::String(did));
            payload.insert(
                String::from("draft_revision"),
                Value::from(u64_or(map, "draft_revision", 1)),
            );
            payload.insert(String::from("catalogue_snapshot_ref"), Value::Null);
        }
        OperationName::NormalizeWorkflowDraft => {
            let did = str_or(map, "draft_id", &aggregate_id.to_string());
            if let Ok(u) = did.parse::<Uuid>() {
                *aggregate_id = u;
            }
            payload.insert(String::from("draft_id"), Value::String(did));
            payload.insert(
                String::from("draft_revision"),
                Value::from(u64_or(map, "draft_revision", 1)),
            );
        }
        OperationName::DraftWorkflowFromIntent => {
            payload.insert(
                String::from("intent_text"),
                Value::String(str_or(map, "intent_text", "Workflow TUI")),
            );
            if let Some(t) = opt_str(map, "target_workflow_id") {
                payload.insert(String::from("target_workflow_id"), Value::String(t));
            }
        }
        _ => return false,
    }
    true
}

fn payload_workflow_publish_sim(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::SimulateWorkflow => {
            let did = str_or(map, "draft_id", &aggregate_id.to_string());
            if let Ok(u) = did.parse::<Uuid>() {
                *aggregate_id = u;
            }
            payload.insert(String::from("draft_id"), Value::String(did));
            if let Some(s) = opt_str(map, "scenario_name") {
                payload.insert(String::from("scenario_name"), Value::String(s));
            }
            payload.insert(String::from("seed"), Value::from(u64_or(map, "seed", 42)));
        }
        OperationName::PublishWorkflowVersion => {
            let did = str_or(map, "draft_id", &aggregate_id.to_string());
            if let Ok(u) = did.parse::<Uuid>() {
                *aggregate_id = u;
            }
            payload.insert(String::from("draft_id"), Value::String(did));
            payload.insert(
                String::from("draft_revision"),
                Value::from(u64_or(map, "draft_revision", 1)),
            );
            payload.insert(
                String::from("validation_report_id"),
                Value::String(str_or(map, "validation_report_id", "")),
            );
            payload.insert(
                String::from("normalized_digest"),
                Value::String(str_or(map, "normalized_digest", "")),
            );
            payload.insert(
                String::from("workflow_id"),
                Value::String(str_or(map, "workflow_id", "demo.workflow")),
            );
            payload.insert(
                String::from("expected_previous_version"),
                Value::from(u64_or(map, "expected_previous_version", 0)),
            );
        }
        _ => return false,
    }
    true
}

fn payload_workflow_runs(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::CreateRun => {
            payload.insert(
                String::from("mission_id"),
                Value::String(str_or(map, "mission_id", "")),
            );
            let source_kind = str_or(map, "source_kind", "workflow_version");
            let mut source = serde_json::Map::from_iter([
                ("kind".into(), json!(source_kind)),
                (
                    "id".into(),
                    json!(str_or(map, "workflow_id", "demo.workflow")),
                ),
                ("version".into(), json!(u64_or(map, "version", 1))),
                ("digest".into(), json!(str_or(map, "digest", ""))),
            ]);
            if source_kind == "automation_version" {
                source.insert(
                    "automation_mode".into(),
                    json!(str_or(map, "automation_mode", "replay")),
                );
                source.insert(
                    "data_revision_ref".into(),
                    json!(str_or(map, "data_revision_ref", "")),
                );
            }
            payload.insert("source".into(), Value::Object(source));
            payload.insert(
                String::from("purpose"),
                Value::String(String::from("operational")),
            );
            payload.insert(String::from("predecessor_run_id"), Value::Null);
            payload.insert(
                String::from("selection_reason"),
                Value::String(str_or(map, "selection_reason", "Lancement TUI")),
            );
            payload.insert(
                String::from("scope_ref"),
                Value::String(str_or(map, "scope_ref", "")),
            );
        }
        OperationName::StartRun => {
            *aggregate_id = uuid_or(map, "run_id", *aggregate_id);
        }
        OperationName::PauseRun | OperationName::ResumeRun | OperationName::CancelRun => {
            let rid = str_or(map, "run_id", &aggregate_id.to_string());
            if let Ok(u) = rid.parse::<Uuid>() {
                *aggregate_id = u;
            }
            payload.insert(String::from("run_id"), Value::String(rid));
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        _ => return false,
    }
    true
}

fn payload_workflow_run_steps(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::AcceptStep => {
            *aggregate_id = uuid_or(map, "step_id", *aggregate_id);
            payload.insert(
                String::from("step_id"),
                Value::String(aggregate_id.to_string()),
            );
            if let Some(rid) = opt_str(map, "run_id") {
                payload.insert(String::from("run_id"), Value::String(rid));
            }
            payload.insert(
                String::from("step_attempt"),
                Value::from(u64_or(map, "step_attempt", 1)),
            );
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        OperationName::RequestCorrection => {
            *aggregate_id = uuid_or(map, "step_id", *aggregate_id);
            payload.insert(
                String::from("step_id"),
                Value::String(aggregate_id.to_string()),
            );
            if let Some(rid) = opt_str(map, "run_id") {
                payload.insert(String::from("run_id"), Value::String(rid));
            }
            payload.insert(
                String::from("instructions"),
                Value::String(str_or(map, "instructions", "Vérifier avant reprise")),
            );
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        OperationName::BindRole => {
            *aggregate_id = uuid_or(map, "run_id", *aggregate_id);
            payload.insert(
                String::from("run_id"),
                Value::String(aggregate_id.to_string()),
            );
            payload.insert(
                String::from("slot_id"),
                Value::String(str_or(map, "slot_id", "reviewer")),
            );
            if let Some(rvid) = opt_str(map, "role_version_id") {
                payload.insert(String::from("role_version_id"), Value::String(rvid));
            }
            if let Some(j) = opt_str(map, "justification") {
                payload.insert(String::from("justification"), Value::String(j));
            }
        }
        _ => return false,
    }
    true
}

fn payload_automation_drafts(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    expected_revision: &mut Revision,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::CreateAutomationDraft => {
            payload.insert(
                String::from("entry_id"),
                Value::String(str_or(map, "entry_id", "auto.reconcile.csv")),
            );
            payload.insert(
                String::from("origin_kind"),
                Value::String(str_or(map, "origin_kind", "manual")),
            );
            payload.insert(
                String::from("supported_modes"),
                json!([str_or(map, "mode", "replay")]),
            );
            if let Some(c) = opt_str(map, "content") {
                payload.insert(String::from("content"), Value::String(c));
            }
        }
        OperationName::SaveAutomationDraft => {
            if let Some(c) = opt_str(map, "content") {
                payload.insert(String::from("content"), Value::String(c));
            }
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        OperationName::ValidateAutomationDraft => {
            *aggregate_id = uuid_or(map, "draft_id", *aggregate_id);
            let rev = u64_or(map, "draft_revision", expected_revision.as_u64().max(1));
            *expected_revision = Revision::new(rev);
            payload.insert(
                String::from("draft_id"),
                Value::String(aggregate_id.to_string()),
            );
            payload.insert(String::from("draft_revision"), Value::from(rev));
        }
        OperationName::EvaluateAutomationDraft => {
            *aggregate_id = uuid_or(map, "draft_id", *aggregate_id);
            let rev = u64_or(map, "draft_revision", expected_revision.as_u64().max(1));
            *expected_revision = Revision::new(rev);
            payload.insert(
                String::from("draft_id"),
                Value::String(aggregate_id.to_string()),
            );
            payload.insert(String::from("draft_revision"), Value::from(rev));
            payload.insert(
                String::from("automation_mode"),
                Value::String(str_or(map, "automation_mode", "replay")),
            );
            if let Some(t) = opt_str(map, "template_id") {
                payload.insert(String::from("template_id"), Value::String(t));
            }
            payload.insert(
                String::from("target"),
                Value::String(str_or(map, "target", "fixture")),
            );
            payload.insert(
                String::from("model_policy"),
                Value::String(str_or(map, "model_policy", "forbidden")),
            );
        }
        _ => return false,
    }
    true
}

fn payload_automation_lifecycle(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    expected_revision: &mut Revision,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::LearnAutomation => {
            payload.insert(
                String::from("target_ref"),
                Value::String(str_or(map, "target_ref", "demo.learn.csv")),
            );
            payload.insert(
                String::from("model_policy"),
                Value::String(str_or(map, "model_policy", "allowed_bounded")),
            );
            payload.insert(
                String::from("budget_micros"),
                Value::from(u64_or(map, "budget_micros", 2_000_000)),
            );
        }
        OperationName::PublishAutomationVersion => {
            *aggregate_id = uuid_or(map, "draft_id", *aggregate_id);
            let rev = u64_or(map, "draft_revision", expected_revision.as_u64().max(1));
            *expected_revision = Revision::new(rev);
            payload.insert(
                String::from("draft_id"),
                Value::String(aggregate_id.to_string()),
            );
            payload.insert(String::from("draft_revision"), Value::from(rev));
            if let Some(n) = opt_str(map, "release_notes") {
                payload.insert(String::from("release_notes"), Value::String(n));
            }
        }
        OperationName::DeprecateAutomationVersion | OperationName::RevokeAutomationVersion => {
            payload.insert(
                String::from("automation_version_id"),
                Value::String(str_or(map, "automation_version_id", "auto.reconcile.csv@1")),
            );
            payload.insert(
                String::from("reason"),
                Value::String(str_or(map, "reason", "Décision TUI")),
            );
        }
        OperationName::ImportAutomationData => {
            payload.insert(
                String::from("source"),
                json!({ "kind": "project_file", "path": str_or(map, "path", "data/input.csv") }),
            );
            if let Some(sr) = opt_str(map, "schema_ref") {
                payload.insert(String::from("schema_ref"), Value::String(sr));
            }
        }
        OperationName::ValidateAutomationData => {
            payload.insert(
                String::from("data_revision_id"),
                Value::String(str_or(map, "data_revision_id", "data-rev-1")),
            );
            payload.insert(
                String::from("automation_version_id"),
                Value::String(str_or(map, "automation_version_id", "auto.reconcile.csv@1")),
            );
            payload.insert(
                String::from("automation_mode"),
                Value::String(str_or(map, "automation_mode", "replay")),
            );
        }
        OperationName::RepairAutomation => {
            if let Some(v) = opt_str(map, "source_automation_version_id") {
                payload.insert(
                    String::from("source_automation_version_id"),
                    Value::String(v),
                );
            }
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        _ => return false,
    }
    true
}

fn payload_skills(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::CreateSkillDraft => {
            payload.insert(
                String::from("skill_id"),
                Value::String(str_or(map, "skill_id", "skill.example")),
            );
            payload.insert(
                String::from("content"),
                Value::String(str_or(map, "content", "name: skill\n")),
            );
        }
        OperationName::SaveSkillDraft => {
            if let Some(s) = opt_str(map, "skill_id") {
                payload.insert(String::from("skill_id"), Value::String(s));
            }
            payload.insert(
                String::from("content"),
                Value::String(str_or(map, "content", "name: skill\n")),
            );
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        OperationName::RequestSkillEvaluation => {
            let draft_opt = opt_str(map, "draft_id");
            let reg_opt = opt_str(map, "registry_version_id");
            if let Some(ref did) = draft_opt {
                if let Ok(u) = did.parse::<Uuid>()
                    && !u.is_nil()
                {
                    *aggregate_id = u;
                }
                payload.insert(String::from("draft_id"), Value::String(did.clone()));
            }
            if let Some(ref rvid) = reg_opt {
                if draft_opt.is_none()
                    && let Ok(u) = rvid.parse::<Uuid>()
                    && !u.is_nil()
                {
                    *aggregate_id = u;
                }
                payload.insert(
                    String::from("registry_version_id"),
                    Value::String(rvid.clone()),
                );
            }
            if draft_opt.is_none() && reg_opt.is_none() {
                payload.insert(
                    String::from("draft_id"),
                    Value::String(aggregate_id.to_string()),
                );
            }
            payload.insert(
                String::from("content_digest"),
                Value::String(str_or(map, "content_digest", "")),
            );
            payload.insert(
                String::from("corpus_ref"),
                Value::String(str_or(map, "corpus_ref", "corpus.default")),
            );
            payload.insert(
                String::from("mode"),
                Value::String(str_or(map, "mode", "replay")),
            );
        }
        _ => return false,
    }
    true
}

fn payload_roles(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::ValidateSkill | OperationName::ValidateRole => {
            payload.insert(
                String::from("artifact_id"),
                Value::String(str_or(map, "artifact_id", "artifact.v1")),
            );
            if let Some(v) = opt_str(map, "version") {
                payload.insert(String::from("version"), Value::String(v));
            }
        }
        OperationName::PublishSkillVersion
        | OperationName::DeprecateSkillVersion
        | OperationName::RevokeSkillVersion
        | OperationName::PublishRoleVersion
        | OperationName::DeprecateRoleVersion
        | OperationName::RevokeRoleVersion => {
            payload.insert(
                String::from("artifact_id"),
                Value::String(str_or(map, "artifact_id", "artifact.v1")),
            );
            if let Some(v) = opt_str(map, "version") {
                payload.insert(String::from("version"), Value::String(v));
            }
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        OperationName::CreateRoleDraft => {
            payload.insert(
                String::from("role_id"),
                Value::String(str_or(map, "role_id", "role.reviewer")),
            );
            payload.insert(
                String::from("skills"),
                json!(parse_csv(map.get("skills").map_or("", String::as_str))),
            );
            if let Some(c) = opt_str(map, "content") {
                payload.insert(String::from("content"), Value::String(c));
            }
        }
        OperationName::SaveRoleDraft => {
            if let Some(id) = opt_str(map, "role_id") {
                payload.insert(String::from("role_id"), Value::String(id));
            }
            payload.insert(
                String::from("skills"),
                json!(parse_csv(map.get("skills").map_or("", String::as_str))),
            );
            if let Some(c) = opt_str(map, "content") {
                payload.insert(String::from("content"), Value::String(c));
            }
        }
        _ => return false,
    }
    true
}

fn payload_discovery_intent(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    project_id: Option<ProjectId>,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::DeclareWorkIntent => {
            payload.insert(
                String::from("category"),
                Value::String(str_or(map, "category", "technical_resource")),
            );
            payload.insert(
                String::from("objective"),
                Value::String(str_or(map, "objective", "Vérifier ressources")),
            );
            payload.insert(String::from("mission_id"), Value::Null);
            payload.insert(String::from("constraints"), Value::Array(Vec::new()));
            payload.insert(String::from("deadline_at"), Value::Null);
        }
        OperationName::DiscoverResources => {
            let pid = project_id.map_or_else(Uuid::nil, |id| id.as_uuid());
            payload.insert(
                String::from("intent_id"),
                Value::String(str_or(map, "intent_id", "")),
            );
            payload.insert(
                String::from("intent_revision"),
                Value::from(u64_or(map, "intent_revision", 1)),
            );
            payload.insert(
                String::from("resource_kinds"),
                json!(["technical_resource", "function"]),
            );
            payload.insert(
                String::from("query"),
                Value::String(str_or(map, "query", "*")),
            );
            payload.insert(
                String::from("scope"),
                json!({
                    "project_id": pid,
                    "repo_ids": [],
                    "source_binding_ids": [],
                    "registry_scopes": ["project", "global"]
                }),
            );
            payload.insert(String::from("consumer_context_ref"), Value::Null);
            payload.insert(String::from("include_unmerged"), Value::Bool(false));
            payload.insert(
                String::from("required_freshness"),
                Value::String(String::from("current_or_explicitly_partial")),
            );
            payload.insert(String::from("limit"), Value::from(20u64));
            payload.insert(String::from("opaque_cursor"), Value::Null);
        }
        _ => return false,
    }
    true
}

fn payload_discovery_decision(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::RecordDiscoveryDecision => {
            let iid = str_or(map, "intent_id", "");
            let qid = str_or(map, "query_id", "");
            payload.insert(String::from("intent_id"), Value::String(iid));
            payload.insert(
                String::from("intent_revision"),
                Value::from(u64_or(map, "intent_revision", 1)),
            );
            payload.insert(String::from("query_ids"), json!([qid]));
            payload.insert(
                String::from("purpose"),
                Value::String(String::from("pre_creation")),
            );
            payload.insert(
                String::from("decision"),
                Value::String(String::from("create")),
            );
            payload.insert(String::from("strategy"), Value::String(String::from("new")));
            payload.insert(String::from("candidate_ids"), Value::Array(Vec::new()));
            payload.insert(
                String::from("justification"),
                Value::String(str_or(map, "justification", "Justification TUI")),
            );
            payload.insert(String::from("target_resource_id"), Value::Null);
            payload.insert(String::from("target_version_ref"), Value::Null);
            payload.insert(String::from("supersedes_receipt_id"), Value::Null);
            payload.insert(String::from("creation_use_id"), Value::Null);
            payload.insert(
                String::from("expected_catalog_revision"),
                Value::from(u64_or(map, "expected_catalog_revision", 0)),
            );
        }
        OperationName::AttachDiscoveryReceipt => {
            payload.insert(
                String::from("discovery_receipt_id"),
                Value::String(str_or(map, "discovery_receipt_id", "")),
            );
            payload.insert(
                String::from("use_kind"),
                Value::String(str_or(map, "use_kind", "authorization")),
            );
            payload.insert(
                String::from("target_kind"),
                Value::String(str_or(map, "target_kind", "workflow")),
            );
            payload.insert(
                String::from("target_id"),
                Value::String(str_or(map, "target_id", "demo.workflow")),
            );
        }
        _ => return false,
    }
    true
}

fn payload_knowledge_sources(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    project_id: Option<ProjectId>,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::RebuildIndex => {
            payload.insert(
                String::from("scope"),
                Value::String(str_or(map, "scope", "project")),
            );
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        OperationName::AssignResource => {
            let pid = project_id.map_or_else(Uuid::nil, |id| id.as_uuid());
            payload.insert(
                String::from("connector_account_id"),
                Value::String(str_or(map, "connector_account_id", "acc-default")),
            );
            payload.insert(
                String::from("resource_id"),
                Value::String(str_or(map, "resource_id", "res-1")),
            );
            payload.insert(
                String::from("owner_type"),
                Value::String(String::from("project")),
            );
            payload.insert(String::from("owner_id"), Value::String(pid.to_string()));
            payload.insert(
                String::from("access_mode"),
                Value::String(str_or(map, "access_mode", "read_only")),
            );
            payload.insert(
                String::from("revision_policy"),
                Value::String(String::from("latest_at_activation")),
            );
        }
        OperationName::AssignDocumentScope => {
            payload.insert(
                String::from("root"),
                Value::String(str_or(map, "root", "/Specs")),
            );
            payload.insert(
                String::from("access_mode"),
                Value::String(str_or(map, "access_mode", "read_only")),
            );
        }
        OperationName::ConfigureWatch => {
            payload.insert(
                String::from("connector_account_id"),
                Value::String(str_or(map, "connector_account_id", "acc-default")),
            );
            payload.insert(String::from("scope"), Value::Object(Map::new()));
            payload.insert(
                String::from("poll_interval_s"),
                Value::from(u64_or(map, "poll_interval_s", 300)),
            );
            payload.insert(
                String::from("state"),
                Value::String(str_or(map, "state", "active")),
            );
        }
        OperationName::RemoveAssignment => {
            *aggregate_id = uuid_or(map, "assignment_id", *aggregate_id);
            payload.insert(
                String::from("assignment_id"),
                Value::String(str_or(map, "assignment_id", "")),
            );
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        OperationName::RefreshResource => {
            if let Some(c) = opt_str(map, "connector_account_id") {
                payload.insert(String::from("connector_account_id"), Value::String(c));
            }
            if let Some(r) = opt_str(map, "resource_id") {
                payload.insert(String::from("resource_id"), Value::String(r));
            }
            payload.insert(
                String::from("mode"),
                Value::String(str_or(map, "mode", "delta_sync")),
            );
        }
        _ => return false,
    }
    true
}

fn payload_reports(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::CreateReportSnapshot => {
            let scope = str_or(map, "scope", "project");
            let subject_kind = str_or(map, "subject_kind", &scope);
            payload.insert(String::from("scope"), Value::String(scope));
            payload.insert(String::from("subject_kind"), Value::String(subject_kind));
            if let Some(s) = opt_str(map, "subject_id") {
                payload.insert(String::from("subject_id"), Value::String(s));
            }
            payload.insert(
                String::from("format"),
                Value::String(str_or(map, "format", "json")),
            );
        }
        OperationName::ExportReport => {
            *aggregate_id = uuid_or(map, "report_id", *aggregate_id);
            payload.insert(
                String::from("report_id"),
                Value::String(str_or(map, "report_id", &aggregate_id.to_string())),
            );
            payload.insert(
                String::from("format"),
                Value::String(str_or(map, "format", "markdown")),
            );
            payload.insert(
                String::from("include_evidence_refs"),
                Value::Bool(bool_or(map, "include_evidence_refs", true)),
            );
        }
        OperationName::ExportBundle => {
            payload.insert(
                String::from("target_ref"),
                json!({
                    "kind": str_or(map, "kind", "workflow_version"),
                    "id": str_or(map, "id", "demo.workflow")
                }),
            );
            payload.insert(
                String::from("format"),
                Value::String(str_or(map, "format", "json")),
            );
            payload.insert(
                String::from("include_dependencies"),
                Value::Bool(bool_or(map, "include_dependencies", true)),
            );
        }
        _ => return false,
    }
    true
}

fn payload_terminal_acquire(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    project_id: Option<ProjectId>,
    payload: &mut Map<String, Value>,
) -> bool {
    if op != OperationName::AcquireTerminal {
        return false;
    }
    let scope_rev = u64_or(map, "scope_revision", 1);
    if map.get("mode").map(String::as_str) == Some("registered") {
        let tid = str_or(map, "terminal_id", "");
        if let Ok(u) = tid.parse::<Uuid>() {
            *aggregate_id = u;
        }
        payload.insert(String::from("terminal_id"), Value::String(tid));
        payload.insert(
            String::from("process_run_uuid"),
            Value::String(str_or(map, "process_run_uuid", "")),
        );
        payload.insert(String::from("scope_revision"), Value::from(scope_rev));
        payload.insert(
            String::from("control_mode"),
            Value::String(String::from("exclusive")),
        );
    } else {
        let pid = project_id.map_or_else(Uuid::nil, |id| id.as_uuid());
        if let Some(mid) = opt_str(map, "mission_id") {
            payload.insert(String::from("mission_id"), Value::String(mid));
        } else {
            payload.insert(String::from("mission_id"), Value::Null);
        }
        payload.insert(String::from("invocation_id"), Value::Null);
        payload.insert(
            String::from("purpose_key"),
            Value::String(String::from("tui_interactive")),
        );
        payload.insert(
            String::from("reuse_policy"),
            Value::String(String::from("reuse_compatible")),
        );
        payload.insert(String::from("scope_id"), Value::String(pid.to_string()));
        payload.insert(String::from("scope_revision"), Value::from(scope_rev));
        payload.insert(String::from("worktree_id"), Value::Null);
        payload.insert(String::from("cwd"), Value::String(str_or(map, "cwd", ".")));
        payload.insert(
            String::from("program"),
            Value::String(str_or(map, "program", "/bin/sh")),
        );
        payload.insert(String::from("arguments"), Value::Array(Vec::new()));
        payload.insert(
            String::from("environment_profile_id"),
            Value::String(String::from("default")),
        );
        payload.insert(String::from("pty"), json!({ "rows": 24, "cols": 80 }));
        payload.insert(
            String::from("readiness"),
            json!({ "kind": "process_started", "timeout_ms": 5000 }),
        );
    }
    true
}

fn payload_terminal_stop_reconcile(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::StopProcess => {
            if let Some(t) = opt_str(map, "terminal_id") {
                if let Ok(u) = t.parse::<Uuid>()
                    && !u.is_nil()
                {
                    *aggregate_id = u;
                }
                payload.insert(String::from("terminal_id"), Value::String(t));
            }
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        OperationName::ReconcileProcess => {
            let tid = str_or(map, "terminal_id", "");
            if let Ok(u) = tid.parse::<Uuid>() {
                *aggregate_id = u;
            }
            payload.insert(
                String::from("kind"),
                Value::String(String::from("attest_terminal_release")),
            );
            payload.insert(String::from("terminal_id"), Value::String(tid));
            payload.insert(
                String::from("process_run_uuid"),
                Value::String(str_or(map, "process_run_uuid", "")),
            );
            payload.insert(
                String::from("source_action_id"),
                Value::String(str_or(map, "source_action_id", "")),
            );
            payload.insert(
                String::from("source_dispatch_id"),
                Value::String(str_or(map, "source_dispatch_id", "")),
            );
        }
        _ => return false,
    }
    true
}

fn payload_terminal_lease_io(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    if !matches!(
        op,
        OperationName::SendTerminalInput
            | OperationName::ResizeTerminal
            | OperationName::ReleaseTerminal
    ) {
        return false;
    }
    let tid = str_or(map, "terminal_id", "");
    if let Ok(u) = tid.parse::<Uuid>() {
        *aggregate_id = u;
    }
    payload.insert(String::from("terminal_id"), Value::String(tid));
    payload.insert(
        String::from("process_run_uuid"),
        Value::String(str_or(map, "process_run_uuid", "")),
    );
    payload.insert(
        String::from("lease_id"),
        Value::String(str_or(map, "lease_id", "")),
    );
    payload.insert(String::from("fence"), Value::from(u64_or(map, "fence", 1)));
    match op {
        OperationName::SendTerminalInput => {
            payload.insert(
                String::from("input_seq"),
                Value::from(u64_or(map, "input_seq", 1)),
            );
            let bytes = str_or(map, "input", "\n").into_bytes();
            payload.insert(String::from("payload_bytes"), Value::from(bytes));
        }
        OperationName::ResizeTerminal => {
            payload.insert(String::from("rows"), Value::from(u64_or(map, "rows", 24)));
            payload.insert(String::from("cols"), Value::from(u64_or(map, "cols", 100)));
        }
        _ => {}
    }
    true
}

fn payload_connectors(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    expected_revision: &mut Revision,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::ConnectAccount => {
            let provider = str_or(map, "provider", "google_drive");
            let provider = if provider == "onedrive" {
                String::from("microsoft_graph")
            } else {
                provider
            };
            payload.insert(String::from("provider"), Value::String(provider.clone()));
            let raw_auth = opt_str(map, "auth_mode");
            let is_secret_ref = provider == "notion"
                || raw_auth
                    .as_deref()
                    .is_some_and(|a| canonical_connector_auth_mode(a) == "secret_ref");
            let secret_ref = opt_str(map, "secret_ref_id");
            let profile_ref = opt_str(map, "profile_ref");
            if is_secret_ref {
                payload.insert(
                    String::from("auth_mode"),
                    Value::String(String::from("secret_ref")),
                );
                payload.insert(
                    String::from("client_profile"),
                    Value::String(String::from("internal_token")),
                );
                if let Some(sr) = secret_ref {
                    payload.insert(String::from("secret_ref_id"), Value::String(sr));
                }
                if *expected_revision > Revision::INITIAL {
                    payload.insert(
                        String::from("account_id"),
                        Value::String(aggregate_id.to_string()),
                    );
                }
            } else {
                if *expected_revision > Revision::INITIAL {
                    *aggregate_id = crate::backend::fresh_uuid();
                    *expected_revision = Revision::INITIAL;
                }
                let client_profile = canonical_connector_client_profile(
                    opt_str(map, "client_profile").as_deref(),
                    profile_ref.as_deref(),
                    false,
                );
                payload.insert(
                    String::from("auth_mode"),
                    Value::String(String::from("oauth_pkce")),
                );
                payload.insert(
                    String::from("client_profile"),
                    Value::String(String::from(client_profile)),
                );
                if client_profile == "bring_your_own"
                    && let Some(pref) = profile_ref
                {
                    payload.insert(String::from("profile_ref"), Value::String(pref));
                }
                payload.insert(String::from("pkce"), Value::Bool(true));
            }
        }
        OperationName::CancelAccountConnection => {
            *aggregate_id = uuid_or(map, "account_id", *aggregate_id);
            payload.insert(
                String::from("connection_id"),
                Value::String(str_or(map, "account_id", "acc-default")),
            );
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        OperationName::DisconnectAccount | OperationName::TestConnectorAccount => {
            *aggregate_id = uuid_or(map, "account_id", *aggregate_id);
            payload.insert(
                String::from("connector_account_id"),
                Value::String(str_or(map, "account_id", "acc-default")),
            );
            if op == OperationName::TestConnectorAccount {
                payload.insert(String::from("bounded_check"), Value::Bool(true));
                payload.insert(String::from("max_items"), Value::from(10u64));
            } else if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        _ => return false,
    }
    true
}

fn payload_providers(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::SetProviderProfile => {
            *aggregate_id = uuid_or(map, "profile_id", *aggregate_id);
            let kind = str_or(map, "provider_kind", "ollama");
            let model = str_or(map, "model", "qwen3");
            let locality = str_or(map, "locality", "local_only");
            let preset = provider_profile_preset(&kind);
            let auth = match opt_str(map, "secret_ref") {
                Some(sr) => json!({ "kind": "secret_ref", "secret_ref": sr }),
                None => json!({ "kind": "none" }),
            };
            *payload = build_set_provider_profile_payload(kind, model, auth, &locality, &preset);
        }
        OperationName::TestProviderProfile => {
            *aggregate_id = uuid_or(map, "profile_id", *aggregate_id);
            payload.insert(
                String::from("profile_id"),
                Value::String(str_or(map, "profile_id", &aggregate_id.to_string())),
            );
            payload.insert(
                String::from("profile_version"),
                Value::from(u64_or(map, "profile_version", 1)),
            );
            payload.insert(
                String::from("phase"),
                Value::String(String::from("validate_config")),
            );
            payload.insert(String::from("capability_set"), Value::Array(Vec::new()));
            payload.insert(
                String::from("limits"),
                json!({
                    "timeout_ms": 5000,
                    "max_calls": 1,
                    "max_output_tokens": 64,
                    "max_cost_usd_micros": 0
                }),
            );
            payload.insert(
                String::from("locality"),
                Value::String(str_or(map, "locality", "local_only")),
            );
            payload.insert(
                String::from("mandate_ref"),
                Value::String(String::from("tui:manual_validation")),
            );
        }
        _ => return false,
    }
    true
}

fn payload_policy_and_settings(
    pool: &ExecutionPoolView,
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::SetPolicy => {
            payload.insert(
                String::from("scope_kind"),
                Value::String(String::from("global")),
            );
            payload.insert(
                String::from("scope_id"),
                Value::String(String::from("global")),
            );
            payload.insert(
                String::from("isolation_mode"),
                Value::String(str_or(map, "isolation_mode", "strict")),
            );
            payload.insert(
                String::from("policy_version"),
                Value::String(String::from("unleash.security.v1")),
            );
            payload.insert(
                String::from("reason"),
                Value::String(str_or(map, "reason", "TUI")),
            );
        }
        OperationName::ConfigureGuard => {
            payload.insert(String::from("config"), build_configure_guard_config(map));
        }
        OperationName::SetSettings => {
            payload.insert(
                String::from("scope_kind"),
                Value::String(String::from("user")),
            );
            payload.insert(
                String::from("scope_id"),
                Value::String(String::from("default")),
            );
            payload.insert(
                String::from("patch"),
                json!({
                    "confirm_retention_shortening": false,
                    "execution_pool": {
                        "max_active_executions": u64_or(map, "max_active_executions", 5),
                        "control_reserve_mode": str_or(map, "control_reserve_mode", "soft"),
                        "control_reserved_units": pool.control_reserved_units,
                        "control_burst_limit": pool.control_burst_limit,
                        "checkpoint_escalation_s": pool.checkpoint_escalation_s,
                        "project_weight": pool.project_weight
                    }
                }),
            );
        }
        _ => return false,
    }
    true
}

fn build_configure_guard_config(map: &BTreeMap<&'static str, String>) -> Value {
    let guard_mode = str_or(map, "guard_mode", "broker_only");
    let is_broker = guard_mode == "broker_only";
    let transport = if is_broker {
        String::from("none")
    } else {
        let raw = str_or(map, "transport", "https_tls");
        if raw == "none" {
            String::from("https_tls")
        } else {
            raw
        }
    };
    let endpoint = if is_broker {
        None
    } else {
        opt_str(map, "endpoint")
    };
    let secret_ref_id = if is_broker {
        None
    } else {
        opt_str(map, "secret_ref_id")
    };
    let fallback_policy_ref = if guard_mode == "guard_optional" {
        opt_str(map, "fallback_policy_ref")
            .or_else(|| Some(String::from("policy.local.fallback.v1")))
    } else {
        None
    };
    let raw_mapping = str_or(map, "guard_mapping_profile", "none_accepted");
    let guard_mapping_profile = if is_broker {
        String::from("none_accepted")
    } else if matches!(raw_mapping.as_str(), "none_accepted" | "unverified") {
        String::from("unleash.guard_mapping.approval_v1")
    } else {
        raw_mapping
    };
    json!({
        "config_id": "default",
        "guard_mode": guard_mode,
        "endpoint": endpoint,
        "transport": transport,
        "secret_ref_id": secret_ref_id,
        "evaluate_timeout_ms": 2000,
        "health_check_interval_s": 30,
        "decision_cache_max_age_s": 300,
        "fallback_policy_ref": fallback_policy_ref,
        "guard_mapping_profile": guard_mapping_profile,
        "reason": str_or(map, "reason", "Configuration AI-Guard TUI")
    })
}

fn payload_secrets(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::SetSecretReference => {
            *aggregate_id = uuid_or(map, "target_id", *aggregate_id);
            payload.insert(
                String::from("opaque_secret_ref"),
                Value::String(str_or(map, "opaque_secret_ref", "secretref:local:1")),
            );
            payload.insert(
                String::from("target_kind"),
                Value::String(str_or(map, "target_kind", "provider_profile")),
            );
            payload.insert(
                String::from("target_id"),
                Value::String(str_or(map, "target_id", "default")),
            );
        }
        OperationName::RevokeSecretReference => {
            *aggregate_id = uuid_or(map, "secret_ref_id", *aggregate_id);
            payload.insert(
                String::from("secret_ref_id"),
                Value::String(str_or(map, "secret_ref_id", "secretref:local:1")),
            );
            payload.insert(
                String::from("revocation"),
                Value::String(str_or(map, "revocation", "local_only")),
            );
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        _ => return false,
    }
    true
}

fn payload_actions(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::ResolveActionApproval => {
            *aggregate_id = uuid_or(map, "action_id", *aggregate_id);
            payload.insert(
                String::from("action_id"),
                Value::String(aggregate_id.to_string()),
            );
            payload.insert(
                String::from("approval_scope"),
                Value::String(str_or(map, "approval_scope", "external_dispatch")),
            );
            payload.insert(
                String::from("payload_digest"),
                Value::String(str_or(map, "payload_digest", "")),
            );
            payload.insert(
                String::from("decision"),
                Value::String(str_or(map, "decision", "approve")),
            );
            payload.insert(
                String::from("reason"),
                Value::String(str_or(map, "reason", "Approbation TUI")),
            );
        }
        OperationName::ReconcileAction => {
            *aggregate_id = uuid_or(map, "action_id", *aggregate_id);
            payload.insert(
                String::from("action_id"),
                Value::String(aggregate_id.to_string()),
            );
            payload.insert(
                String::from("outcome"),
                Value::String(str_or(map, "outcome", "unknown")),
            );
            payload.insert(
                String::from("reason"),
                Value::String(str_or(map, "reason", "Réconciliation TUI")),
            );
        }
        OperationName::ResolveActionOutcome => {
            *aggregate_id = uuid_or(map, "action_id", *aggregate_id);
            payload.insert(
                String::from("action_id"),
                Value::String(aggregate_id.to_string()),
            );
            payload.insert(
                String::from("disposition"),
                Value::String(str_or(map, "disposition", "acknowledge_unknown")),
            );
            payload.insert(
                String::from("reason"),
                Value::String(str_or(map, "reason", "Disposition TUI")),
            );
        }
        _ => return false,
    }
    true
}

fn payload_authority_subjects(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::ResumeRecoveredInvocation => {
            *aggregate_id = uuid_or(map, "invocation_id", *aggregate_id);
            payload.insert(
                String::from("invocation_id"),
                Value::String(aggregate_id.to_string()),
            );
            payload.insert(
                String::from("reason"),
                Value::String(str_or(map, "reason", "Reprise contrôlée")),
            );
        }
        OperationName::SuspendSubject
        | OperationName::ResumeSubject
        | OperationName::RevokeSubject => {
            *aggregate_id = uuid_or(map, "subject_id", *aggregate_id);
            payload.insert(
                "scope_kind".into(),
                json!(str_or(map, "scope_kind", "global")),
            );
            payload.insert("scope_id".into(), json!(str_or(map, "scope_id", "global")));
            payload.insert(
                String::from("subject_kind"),
                Value::String(str_or(map, "subject_kind", "agent")),
            );
            payload.insert(
                String::from("subject_id"),
                Value::String(str_or(map, "subject_id", "")),
            );
            payload.insert(
                String::from("reason"),
                Value::String(str_or(map, "reason", "Décision sécurité TUI")),
            );
        }
        OperationName::RecordDeclassificationDecision => {
            let source_policy = str_or(map, "source_policy", "project");
            let target_policy = str_or(map, "target_policy", "approved_remote");
            let mut entries = map.get("sources").map_or_else(Vec::new, |s| parse_csv(s));
            if entries.is_empty() {
                entries.push(String::from("doc:local"));
            }
            let sources: Vec<Value> = entries
                .into_iter()
                .map(|source_ref| {
                    json!({
                        "source_ref": source_ref,
                        "policy_before": source_policy,
                        "policy_after": target_policy,
                    })
                })
                .collect();
            payload.insert(String::from("sources"), Value::Array(sources));
            payload.insert(
                String::from("transformation"),
                Value::String(str_or(map, "transformation", "redaction_pii")),
            );
            payload.insert(
                String::from("destination"),
                Value::String(str_or(map, "destination", "approved_remote")),
            );
            payload.insert(
                String::from("content_digest"),
                Value::String(str_or(map, "content_digest", "")),
            );
            payload.insert(
                String::from("scope"),
                Value::String(str_or(map, "scope", "project")),
            );
            payload.insert(
                String::from("valid_until_ms"),
                Value::from(int_or(map, "valid_until_ms", 4_102_444_800_000)),
            );
            payload.insert(
                String::from("justification"),
                Value::String(str_or(map, "justification", "Revue humaine")),
            );
        }
        _ => return false,
    }
    true
}

fn payload_backup_and_admin(
    op: OperationName,
    map: &BTreeMap<&'static str, String>,
    aggregate_id: &mut Uuid,
    payload: &mut Map<String, Value>,
) -> bool {
    match op {
        OperationName::RequestBackup => {}
        OperationName::ValidateBackup => {
            *aggregate_id = uuid_or(map, "backup_id", *aggregate_id);
            if let Some(b) = opt_str(map, "backup_id") {
                payload.insert(String::from("backup_id"), Value::String(b));
            }
            if let Some(p) = opt_str(map, "manifest_path") {
                payload.insert(String::from("manifest_path"), Value::String(p));
            }
        }
        OperationName::RestoreBackup => {
            *aggregate_id = uuid_or(map, "backup_id", *aggregate_id);
            if let Some(b) = opt_str(map, "backup_id") {
                payload.insert(String::from("backup_id"), Value::String(b));
            }
            payload.insert(
                String::from("confirm_exclusive_recovery"),
                Value::Bool(bool_or(map, "confirm_exclusive_recovery", true)),
            );
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
        }
        OperationName::PurgeHistory => {
            payload.insert(
                String::from("scope_kind"),
                Value::String(String::from("user")),
            );
            payload.insert(
                String::from("scope_id"),
                Value::String(String::from("default")),
            );
            payload.insert(
                String::from("reason"),
                Value::String(str_or(map, "reason", "Purge contrôlée")),
            );
        }
        OperationName::StopDaemon => {
            if let Some(r) = opt_str(map, "reason") {
                payload.insert(String::from("reason"), Value::String(r));
            }
            if let Some(ms) = map
                .get("drain_timeout_ms")
                .and_then(|s| s.parse::<u64>().ok())
            {
                payload.insert(String::from("drain_timeout_ms"), Value::from(ms));
            }
        }
        _ => return false,
    }
    true
}

fn sync_guided_after_completed(
    state: &mut TuiState,
    op: OperationName,
    agg: Uuid,
    rev: Revision,
    result_ref: Option<&str>,
    envelope: &unleash_protocol::CommandEnvelope,
) {
    match op {
        OperationName::CreateGuidedSetupDraft => {
            let tpl = state
                .spaces
                .overview_meta
                .templates
                .get(state.spaces.overview_meta.selected_template)
                .cloned();
            if let Some(t) = tpl {
                let mut draft = GuidedSetupDraftState::from_template(&t, envelope.project_id);
                if let Some(n) = envelope.payload.get("name").and_then(Value::as_str) {
                    draft.name = sanitize_single_line(n);
                }
                if let Some(g) = envelope.payload.get("goal").and_then(Value::as_str) {
                    draft.goal = sanitize_single_line(g);
                }
                draft.draft_id = Some(agg);
                draft.expected_revision = rev;
                draft.draft_state = String::from("draft");
                state.spaces.overview_meta.guided_draft = Some(draft);
            }
        }
        OperationName::SaveGuidedSetupDraft => {
            if let Some(draft) = state.spaces.overview_meta.guided_draft.as_mut() {
                sync_saved_guided_payload(draft, &envelope.payload);
                draft.expected_revision = rev;
                draft.dirty = false;
                draft.dirty_fields.clear();
                draft.conflicting_fields.clear();
                draft.invalidate_verification();
            }
            state.spaces.overview_meta.server_draft_conflict = None;
        }
        OperationName::ValidateGuidedSetup => {
            if let Some(draft) = state.spaces.overview_meta.guided_draft.as_mut() {
                draft.expected_revision = rev;
                draft.preview_digest = None;
                draft.server_preview_hash = None;
                draft.preview = None;
                draft.validation_status = None;
                draft.validation_errors.clear();
                draft.missing_prerequisites.clear();
                if let Some(vid) = result_ref.and_then(|r| r.strip_prefix("guided-validation:")) {
                    draft.validation_id = Some(vid.to_owned());
                }
            }
        }
        OperationName::ApplyGuidedSetup => {
            if let Some(draft) = state.spaces.overview_meta.guided_draft.as_mut() {
                draft.expected_revision = rev;
                draft.draft_state = String::from("applied");
            }
        }
        _ => return,
    }
    state.spaces.overview_meta.sync_guided_draft_cache();
}

fn sync_saved_guided_payload(draft: &mut GuidedSetupDraftState, payload: &Map<String, Value>) {
    if let Some(n) = payload.get("name").and_then(Value::as_str) {
        draft.name = sanitize_single_line(n);
    }
    if let Some(g) = payload.get("goal").and_then(Value::as_str) {
        draft.goal = sanitize_single_line(g);
    }
    if let Some(arr) = payload.get("completion_criteria").and_then(Value::as_array) {
        draft.completion_criteria = arr
            .iter()
            .filter_map(Value::as_str)
            .map(sanitize_single_line)
            .collect();
    }
    if let Some(arr) = payload.get("sources").and_then(Value::as_array) {
        draft.sources = arr
            .iter()
            .filter_map(Value::as_str)
            .map(sanitize_single_line)
            .collect();
    }
    if let Some(m) = payload.get("mode").and_then(Value::as_str) {
        draft.mode = sanitize_single_line(m);
    }
    if let Some(mp) = payload.get("model_policy").and_then(Value::as_str) {
        draft.model_policy = sanitize_single_line(mp);
    }
    if let Some(obj) = payload.get("parameters").and_then(Value::as_object) {
        draft.parameters = Some(obj.clone());
    }
    if let Some(pref) = payload.get("provider_profile_ref").and_then(Value::as_str) {
        draft.provider_profile_ref = Some(sanitize_single_line(pref));
    }
    if let Some(b) = payload.get("budget_micros").and_then(Value::as_u64) {
        draft.budget_micros = Some(b);
    }
    if let Some(arr) = payload.get("policy_refs").and_then(Value::as_array) {
        draft.policy_refs = arr
            .iter()
            .filter_map(Value::as_str)
            .map(sanitize_single_line)
            .collect();
    }
}

fn sync_context_after_completed(
    state: &mut TuiState,
    op: OperationName,
    agg: Uuid,
    rev: Revision,
    result_ref: Option<&str>,
    envelope: &unleash_protocol::CommandEnvelope,
) {
    match op {
        OperationName::ImportAutomationData | OperationName::ValidateAutomationData => {
            if envelope.project_id == state.spaces.overview.selected_project {
                state
                    .spaces
                    .automations
                    .csv_mutation_completed(envelope, result_ref);
                crate::app::clear_csv_inspector(state);
            }
        }
        OperationName::CreateProject => {
            let pid = ProjectId::from_uuid(agg);
            state.spaces.overview.selected_project = Some(pid);
        }
        OperationName::CreateGuidedSetupDraft
        | OperationName::SaveGuidedSetupDraft
        | OperationName::ValidateGuidedSetup
        | OperationName::ApplyGuidedSetup => {
            sync_guided_after_completed(state, op, agg, rev, result_ref, envelope);
        }
        OperationName::CreateWorkflowDraft | OperationName::SaveWorkflowDraft => {
            state.spaces.automations.workflow_draft.draft_id = Some(agg.to_string());
            state.spaces.automations.workflow_draft.draft_revision = rev;
        }
        OperationName::DeclareWorkIntent => {
            state.spaces.knowledge.active_intent = Some((agg, rev.as_u64().max(1)));
        }
        OperationName::DiscoverResources => {
            state.spaces.knowledge.last_query_id = Some(agg);
        }
        OperationName::SendTerminalInput => {
            state.spaces.terminals.terminal_input_draft.clear();
            let tid = agg.to_string();
            let sent_seq = envelope
                .payload
                .get("input_seq")
                .and_then(Value::as_u64)
                .unwrap_or(1);
            if let Some(p) = state
                .spaces
                .terminals
                .processes
                .iter_mut()
                .find(|p| p.terminal_id == tid)
            {
                p.input_seq = p.input_seq.max(sent_seq).saturating_add(1);
                p.revision = rev;
            }
        }
        OperationName::ValidateBackup => {
            state.spaces.terminals.mark_backup_validated(agg);
        }
        OperationName::ResolveActionApproval => {
            let decision = envelope
                .payload
                .get("decision")
                .and_then(Value::as_str)
                .unwrap_or("resolved");
            state
                .spaces
                .terminals
                .mark_approval_decided(agg, decision, rev);
        }
        _ => {}
    }
}

fn emit_refresh_queries(
    state: &mut TuiState,
    transport: Transport<'_>,
    op: OperationName,
    project_id: Option<ProjectId>,
    aggregate_id: Uuid,
    new_revision: Revision,
) {
    match op {
        OperationName::CreateProject
        | OperationName::ReviseProject
        | OperationName::CreateGoal
        | OperationName::ReviseGoal
        | OperationName::RecordGoalDecision
        | OperationName::AssignMission
        | OperationName::ReviseMission
        | OperationName::RecordMissionDecision
        | OperationName::PauseMission
        | OperationName::ResumeMission
        | OperationName::CancelMission
        | OperationName::ApplyGuidedSetup => {
            let _ = request_query(transport, OperationName::GetStateSnapshot, None, Map::new());
            let _ = request_query(
                transport,
                OperationName::GetOverview,
                project_id,
                Map::new(),
            );
            let _ = request_query(transport, OperationName::ListGoals, project_id, Map::new());
        }
        OperationName::CreateGuidedSetupDraft | OperationName::SaveGuidedSetupDraft => {
            let mut q = Map::new();
            q.insert(
                String::from("draft_id"),
                Value::String(aggregate_id.to_string()),
            );
            let _ = request_query(transport, OperationName::GetGuidedSetupDraft, project_id, q);
        }
        OperationName::ValidateGuidedSetup => {
            let mut q = Map::new();
            q.insert(
                String::from("draft_id"),
                Value::String(aggregate_id.to_string()),
            );
            q.insert(
                String::from("draft_revision"),
                Value::from(new_revision.as_u64()),
            );
            let _ = request_query(
                transport,
                OperationName::GetGuidedSetupValidation,
                project_id,
                q,
            );
        }
        _ => emit_refresh_queries_collab(
            state,
            transport,
            op,
            project_id,
            aggregate_id,
            new_revision,
        ),
    }
}

fn emit_refresh_queries_collab(
    state: &mut TuiState,
    transport: Transport<'_>,
    op: OperationName,
    project_id: Option<ProjectId>,
    aggregate_id: Uuid,
    new_revision: Revision,
) {
    match op {
        OperationName::PrepareIntegration
        | OperationName::PublishIntegration
        | OperationName::RetireWorktree
        | OperationName::RequestDependency => {
            let _ = request_query(
                transport,
                OperationName::ListWorkspaces,
                project_id,
                Map::new(),
            );
            let _ = request_query(
                transport,
                OperationName::ListDependencies,
                project_id,
                Map::new(),
            );
        }
        OperationName::CreateAgent
        | OperationName::AssignTask
        | OperationName::RequestInterruption
        | OperationName::RequestAgentReassignment
        | OperationName::RequestContextCompaction => {
            let _ = request_query(transport, OperationName::ListAgents, project_id, Map::new());
            let _ = request_query(
                transport,
                OperationName::ListInvocations,
                project_id,
                Map::new(),
            );
        }
        OperationName::SendHumanMessage => {
            let _ = request_query(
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
        }
        _ => emit_refresh_queries_secondary(
            state,
            transport,
            op,
            project_id,
            aggregate_id,
            new_revision,
        ),
    }
}

fn emit_refresh_queries_secondary(
    state: &mut TuiState,
    transport: Transport<'_>,
    op: OperationName,
    project_id: Option<ProjectId>,
    aggregate_id: Uuid,
    new_revision: Revision,
) {
    match op {
        OperationName::ImportAutomationData | OperationName::ValidateAutomationData => {
            if project_id == state.spaces.overview.selected_project {
                let _ = request_query(
                    transport,
                    OperationName::SearchAutomations,
                    project_id,
                    Map::new(),
                );
                if let Some(reference) = state.spaces.automations.csv_revision_id.clone() {
                    let _ = state
                        .spaces
                        .automations
                        .request_data_revision(transport, project_id, reference);
                }
            }
        }
        OperationName::CreateWorkflowDraft
        | OperationName::SaveWorkflowDraft
        | OperationName::ValidateWorkflowDraft
        | OperationName::NormalizeWorkflowDraft
        | OperationName::DraftWorkflowFromIntent
        | OperationName::SimulateWorkflow
        | OperationName::PublishWorkflowVersion
        | OperationName::CreateRun
        | OperationName::StartRun
        | OperationName::PauseRun
        | OperationName::ResumeRun
        | OperationName::CancelRun
        | OperationName::AcceptStep
        | OperationName::RequestCorrection
        | OperationName::BindRole => {
            let _ = request_query(
                transport,
                OperationName::ListWorkflows,
                project_id,
                Map::new(),
            );
            let _ = request_query(
                transport,
                OperationName::GetOverview,
                project_id,
                Map::new(),
            );
        }
        OperationName::CreateAutomationDraft
        | OperationName::SaveAutomationDraft
        | OperationName::ValidateAutomationDraft
        | OperationName::EvaluateAutomationDraft
        | OperationName::LearnAutomation
        | OperationName::PublishAutomationVersion
        | OperationName::DeprecateAutomationVersion
        | OperationName::RevokeAutomationVersion
        | OperationName::RepairAutomation => {
            let _ = request_query(
                transport,
                OperationName::SearchAutomations,
                project_id,
                Map::new(),
            );
        }
        OperationName::CreateSkillDraft
        | OperationName::SaveSkillDraft
        | OperationName::ValidateSkill
        | OperationName::RequestSkillEvaluation
        | OperationName::PublishSkillVersion
        | OperationName::DeprecateSkillVersion
        | OperationName::RevokeSkillVersion => {
            let _ = request_query(
                transport,
                OperationName::SearchSkills,
                project_id,
                Map::new(),
            );
        }
        OperationName::CreateRoleDraft
        | OperationName::SaveRoleDraft
        | OperationName::ValidateRole
        | OperationName::PublishRoleVersion
        | OperationName::DeprecateRoleVersion
        | OperationName::RevokeRoleVersion => {
            let _ = request_query(
                transport,
                OperationName::SearchRoles,
                project_id,
                Map::new(),
            );
        }
        _ => emit_refresh_queries_ops(state, transport, op, project_id, aggregate_id, new_revision),
    }
}

fn emit_refresh_queries_ops(
    state: &mut TuiState,
    transport: Transport<'_>,
    op: OperationName,
    project_id: Option<ProjectId>,
    aggregate_id: Uuid,
    new_revision: Revision,
) {
    match op {
        OperationName::DeclareWorkIntent
        | OperationName::DiscoverResources
        | OperationName::RecordDiscoveryDecision
        | OperationName::AttachDiscoveryReceipt
        | OperationName::RebuildIndex
        | OperationName::AssignResource
        | OperationName::AssignDocumentScope
        | OperationName::ConfigureWatch
        | OperationName::RemoveAssignment
        | OperationName::RefreshResource => {
            let _ = request_query(
                transport,
                OperationName::SearchKnowledge,
                project_id,
                Map::new(),
            );
            let _ = request_query(
                transport,
                OperationName::ListAssignments,
                project_id,
                Map::new(),
            );
        }
        OperationName::CreateReportSnapshot
        | OperationName::ExportReport
        | OperationName::ExportBundle => {
            let _ = request_query(
                transport,
                OperationName::ListReports,
                project_id,
                Map::new(),
            );
        }
        OperationName::AcquireTerminal
        | OperationName::SendTerminalInput
        | OperationName::ResizeTerminal
        | OperationName::ReleaseTerminal
        | OperationName::StopProcess
        | OperationName::ReconcileProcess => {
            let _ = request_query(
                transport,
                OperationName::ListProcesses,
                project_id,
                Map::new(),
            );
            let _ = request_query(
                transport,
                OperationName::DiscoverTerminals,
                project_id,
                Map::new(),
            );
        }
        OperationName::SetProviderProfile
        | OperationName::TestProviderProfile
        | OperationName::ConnectAccount
        | OperationName::CancelAccountConnection
        | OperationName::DisconnectAccount
        | OperationName::TestConnectorAccount
        | OperationName::SetPolicy
        | OperationName::ConfigureGuard
        | OperationName::SetSettings
        | OperationName::SetSecretReference
        | OperationName::RevokeSecretReference
        | OperationName::BeginSecretImport => {
            let selected_project = state.spaces.overview.selected_project;
            crate::spaces::settings::emit_settings_refresh_for_op(
                Some(&mut state.spaces.settings),
                selected_project,
                transport,
                op,
                project_id,
                aggregate_id,
                new_revision,
            );
        }
        OperationName::ValidateBackup if !aggregate_id.is_nil() => {
            let mut q = Map::new();
            q.insert(
                String::from("backup_id"),
                Value::String(aggregate_id.to_string()),
            );
            let _ = request_query(transport, OperationName::GetBackupManifest, None, q);
            let _ = request_query(transport, OperationName::InspectRecovery, None, Map::new());
        }
        _ => {
            let _ = request_query(transport, OperationName::GetDaemonStatus, None, Map::new());
            let _ = request_query(transport, OperationName::InspectRecovery, None, Map::new());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::CommandFormState;
    use crate::state::TuiState;
    use crate::terminal::TerminalCapabilities;
    use unleash_protocol::{OperationKind, OperationName};

    #[test]
    fn t_v2_tui_csv_create_run_retains_exact_automation_source() {
        let mut state = TuiState::new(TerminalCapabilities::default());
        state.spaces.automations.csv_revision_id = Some("dr-exact".into());
        let mut form = CommandFormState::open_operation(&state, OperationName::CreateRun).unwrap();
        let digest = format!("sha256:{}", "a".repeat(64));
        for (key, value) in [
            ("source_kind", "automation_version"),
            ("mission_id", "00000000-0000-4000-8000-000000000101"),
            ("workflow_id", "av-exact"),
            ("version", "4"),
            ("digest", digest.as_str()),
            ("scope_ref", digest.as_str()),
            ("automation_mode", "replay"),
        ] {
            form.fields.iter_mut().find(|f| f.key == key).unwrap().value = value.to_owned();
        }
        let (_, _, _, payload) = super::build_command_envelope_parts(
            &super::ExecutionPoolView::default(),
            &form,
            OperationName::CreateRun,
        );
        let value = serde_json::json!(payload);
        assert_eq!(
            value.get("source").unwrap(),
            &serde_json::json!({
                "kind":"automation_version","id":"av-exact","version":4,"digest":digest,
                "automation_mode":"replay","data_revision_ref":"dr-exact"
            })
        );
        let parsed: unleash_protocol::CreateRunPayload =
            serde_json::from_value(value.clone()).unwrap();
        assert!(matches!(
            parsed.source,
            unleash_protocol::CreateRunSource::AutomationVersion { .. }
        ));
        assert!(!value.to_string().contains("evaluation_report_id"));
        assert!(!value.to_string().contains("model_policy"));
        form.fields
            .iter_mut()
            .find(|f| f.key == "source_kind")
            .unwrap()
            .value = "workflow_version".into();
        let (_, _, _, workflow_payload) = super::build_command_envelope_parts(
            &super::ExecutionPoolView::default(),
            &form,
            OperationName::CreateRun,
        );
        let source = workflow_payload.get("source").unwrap();
        assert_eq!(source.get("kind").unwrap(), "workflow_version");
        assert!(source.get("automation_mode").is_none());
        assert!(source.get("data_revision_ref").is_none());
    }
    #[test]
    fn t_v2_operator_delegation_has_explicit_parent_role_and_scope_without_fake_evidence() {
        let mut map = std::collections::BTreeMap::new();
        for (key, value) in [
            ("mode", "operator_delegation"),
            ("level", "N+1"),
            ("mission_id", "00000000-0000-4000-8000-000000000101"),
            (
                "organization_parent_id",
                "00000000-0000-4000-8000-000000000102",
            ),
            ("owner_agent_id", "00000000-0000-4000-8000-000000000102"),
            ("role_binding_ref", "00000000-0000-4000-8000-000000000103"),
            ("scope_ref", "mission:scope"),
            ("objective", "Réaliser la mission"),
            ("mission_revision", "7"),
        ] {
            map.insert(key, value.to_owned());
        }
        let mut payload = serde_json::Map::new();
        assert!(super::payload_agents_and_conv(
            OperationName::CreateAgent,
            &map,
            &mut uuid::Uuid::nil(),
            &mut payload
        ));
        assert_eq!(payload.len(), 9);
        assert_eq!(payload.get("mode").unwrap(), "operator_delegation");
        assert_eq!(payload.get("level").unwrap(), "N+1");
        assert_eq!(payload.get("mission_revision").unwrap(), 7);
        assert!(!payload.contains_key("task_id"));
        assert!(!payload.contains_key("evidence_bundle_id"));
    }

    #[test]
    fn t_v2_bootstrap_and_workspace_forms_preserve_closed_payloads() {
        let state = TuiState::new(TerminalCapabilities::default());
        let mut form =
            CommandFormState::open_operation(&state, OperationName::CreateAgent).unwrap();
        for (key, value) in [
            ("mode", "bootstrap_project_leader"),
            ("role_binding_ref", "00000000-0000-4000-8000-000000000103"),
            ("objective", "Piloter le projet"),
        ] {
            form.fields.iter_mut().find(|f| f.key == key).unwrap().value = value.to_owned();
        }
        assert!(super::validate_command_preconditions(&form, OperationName::CreateAgent).is_ok());
        let (_, _, _, payload) = super::build_command_envelope_parts(
            &super::ExecutionPoolView::default(),
            &form,
            OperationName::CreateAgent,
        );
        assert_eq!(
            serde_json::json!(payload),
            serde_json::json!({
                "mode":"bootstrap_project_leader","level":"N+2",
                "role_binding_ref":"00000000-0000-4000-8000-000000000103","objective":"Piloter le projet"
            })
        );
        let mut form =
            CommandFormState::open_operation(&state, OperationName::ReviseProject).unwrap();
        form.preserved_sources = vec![
            serde_json::json!({"kind":"directory","path_or_uri":"/first","label":"A","read_only":true}),
        ];
        form.preserved_repositories = vec![serde_json::json!({"sentinel":"repository"})];
        form.preserved_settings_json =
            serde_json::Map::from_iter([("sentinel".into(), serde_json::json!(true))]);
        form.fields
            .iter_mut()
            .find(|f| f.key == "adopt_workspace_path")
            .unwrap()
            .value = "/second".into();
        let map = super::field_map(&form.fields);
        let mut payload = serde_json::Map::new();
        super::payload_overview(
            OperationName::ReviseProject,
            &map,
            &form,
            &mut uuid::Uuid::nil(),
            None,
            &mut payload,
        );
        assert_eq!(
            payload.get("adopt_workspace"),
            Some(&serde_json::json!({"root_path":"/second"}))
        );
        assert_eq!(
            payload.get("sources").unwrap().get(0).unwrap(),
            form.preserved_sources.first().unwrap()
        );
        assert_eq!(
            payload
                .get("sources")
                .unwrap()
                .get(1)
                .unwrap()
                .get("path_or_uri")
                .unwrap(),
            "/second"
        );
        assert_eq!(
            payload.get("settings_json").unwrap(),
            &serde_json::json!({"sentinel":true})
        );
        assert_eq!(
            payload.get("repositories").unwrap(),
            &serde_json::json!([{"sentinel":"repository"}])
        );
    }

    #[test]
    fn t_v2_chat_form_pins_profile_policy_and_output_bounds() {
        let state = TuiState::new(TerminalCapabilities::default());
        let form =
            CommandFormState::open_operation(&state, OperationName::SendHumanMessage).unwrap();
        for key in [
            "profile_id",
            "profile_version",
            "model_policy",
            "max_output_tokens",
            "timeout_ms",
        ] {
            assert!(form.fields.iter().any(|f| f.key == key), "missing {key}");
        }
        let mut map = std::collections::BTreeMap::new();
        map.insert(
            "conversation_id",
            "00000000-0000-4000-8000-000000000101".to_owned(),
        );
        map.insert("body", "Question".to_owned());
        map.insert(
            "profile_id",
            "00000000-0000-4000-8000-000000000102".to_owned(),
        );
        map.insert("profile_version", "7".to_owned());
        map.insert("model_policy", "forbidden".to_owned());
        map.insert("max_output_tokens", "128".to_owned());
        map.insert("timeout_ms", "4000".to_owned());
        let mut aggregate = uuid::Uuid::nil();
        let mut payload = serde_json::Map::new();
        assert!(super::payload_agents_and_conv(
            OperationName::SendHumanMessage,
            &map,
            &mut aggregate,
            &mut payload
        ));
        assert_eq!(
            payload.get("assistant_request"),
            Some(&serde_json::json!({
                "profile_id":"00000000-0000-4000-8000-000000000102",
                "profile_version":7, "model_policy":"forbidden", "max_output_tokens":128, "timeout_ms":4000
            }))
        );
        map.insert("profile_id", String::new());
        payload.clear();
        super::payload_agents_and_conv(
            OperationName::SendHumanMessage,
            &map,
            &mut aggregate,
            &mut payload,
        );
        assert!(
            !payload.contains_key("assistant_request"),
            "Human-only message remains explicit"
        );
    }

    #[test]
    fn t_v2_chat_form_blocks_output_and_deadline_outside_the_contract() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use tokio::sync::mpsc;

        let mut state = TuiState::new(TerminalCapabilities::default());
        state.connection = crate::state::ConnectionBanner::Connected { cursor: None };
        state.authority_generation =
            Some(unleash_domain::AuthorityGeneration::from_u128(0x0014_0001));
        let (cmd_tx, mut cmd_rx) = mpsc::channel(8);
        for (tokens, deadline, rejected_label) in [
            ("4096", "60000", None),
            ("4097", "60000", Some("Jetons maximum")),
            ("4096", "60001", Some("Délai maximum (ms)")),
            ("0", "60000", Some("Jetons maximum")),
            ("4096", "0", Some("Délai maximum (ms)")),
        ] {
            let mut form =
                CommandFormState::open_operation(&state, OperationName::SendHumanMessage).unwrap();
            for (key, value) in [
                ("conversation_id", "00000000-0000-4000-8000-000000000101"),
                ("profile_id", "00000000-0000-4000-8000-000000000102"),
                ("max_output_tokens", tokens),
                ("timeout_ms", deadline),
            ] {
                form.fields.iter_mut().find(|f| f.key == key).unwrap().value = value.to_owned();
            }
            state.command_drawer = Some(form);
            CommandFormState::handle_key(
                &mut state,
                KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
                Some(&cmd_tx),
            );
            if let Some(label) = rejected_label {
                assert!(
                    matches!(cmd_rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)),
                    "aucune commande attendue avec {tokens} jetons et {deadline} ms"
                );
                let error = state
                    .command_drawer
                    .as_ref()
                    .and_then(|drawer| drawer.validation_error.as_deref())
                    .unwrap();
                assert!(error.contains(label), "{error}");
            } else {
                let crate::backend::BackendCommand::SendCommand { envelope } =
                    cmd_rx.try_recv().expect("commande envoyée aux bornes")
                else {
                    panic!("attendu BackendCommand::SendCommand");
                };
                assert_eq!(
                    envelope.payload.get("assistant_request"),
                    Some(&serde_json::json!({
                        "profile_id":"00000000-0000-4000-8000-000000000102",
                        "profile_version":1,
                        "model_policy":"allowed_bounded",
                        "max_output_tokens":4096,
                        "timeout_ms":60000
                    }))
                );
            }
        }
    }

    #[test]
    fn all_107_non_secret_client_commands_build_valid_forms() {
        let state = TuiState::new(TerminalCapabilities::default());
        let mut count = 0usize;
        for op in OperationName::all_operations() {
            if op.kind() == OperationKind::Command
                && op.is_exposed_to_gui()
                && *op != OperationName::BeginSecretImport
            {
                let form = CommandFormState::open_operation(&state, *op)
                    .unwrap_or_else(|| panic!("formulaire manquant pour {}", op.as_str()));
                assert_eq!(form.target_operation(), Some(*op));
                count += 1;
            }
        }
        assert_eq!(count, 107);
    }

    #[test]
    fn q12_record_declassification_supports_multiple_sources_and_custom_policy_pair() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use tokio::sync::mpsc;
        use unleash_protocol::dto::RecordDeclassificationDecisionPayload;

        let mut state = TuiState::new(TerminalCapabilities::default());
        state.connection = crate::state::ConnectionBanner::Connected { cursor: None };
        state.authority_generation =
            Some(unleash_domain::AuthorityGeneration::from_u128(0x0012_0001));
        let pid = unleash_domain::ProjectId::from_u128(0x0012_0002);
        state.spaces.overview.selected_project = Some(pid);

        let form =
            CommandFormState::open_operation(&state, OperationName::RecordDeclassificationDecision)
                .expect("formulaire RecordDeclassificationDecision");
        state.command_drawer = Some(form);

        let (cmd_tx, mut cmd_rx) = mpsc::channel(16);
        let transport = Some(&cmd_tx);
        let key = |code: KeyCode| KeyEvent::new(code, KeyModifiers::NONE);

        let set_field = |st: &mut TuiState, field_key: &str, pasted: &str| {
            let drawer = st.command_drawer.as_mut().unwrap();
            let pos = drawer
                .fields
                .iter()
                .position(|f| f.key == field_key)
                .unwrap_or_else(|| panic!("champ '{field_key}' introuvable"));
            drawer.focused_field = pos;
            drawer.editing_field = true;
            if let Some(field) = drawer.fields.get_mut(pos) {
                field.value.clear();
                field.cursor = 0;
            }
            CommandFormState::handle_paste(st, pasted);
            st.command_drawer.as_mut().unwrap().editing_field = false;
        };

        let digest = unleash_domain::Sha256Digest::from_bytes(b"q12-declass").as_prefixed_str();
        set_field(
            &mut state,
            "sources",
            " artifact:sha256:aaa , \n project:11111111-1111-1111-1111-111111111111 , ",
        );
        set_field(&mut state, "source_policy", "confidential");
        set_field(&mut state, "target_policy", "project");
        set_field(&mut state, "content_digest", &digest);

        CommandFormState::handle_key(
            &mut state,
            KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
            transport,
        );
        assert!(
            state
                .command_drawer
                .as_ref()
                .is_some_and(|d| d.pending_confirm.is_some()),
            "validation doit réussir pour plusieurs sources et couple non par défaut : {:?}",
            state
                .command_drawer
                .as_ref()
                .and_then(|d| d.validation_error.clone())
        );
        CommandFormState::handle_key(&mut state, key(KeyCode::Char('y')), transport);

        let cmd = cmd_rx.try_recv().expect("commande émise");
        let crate::backend::BackendCommand::SendCommand { envelope: env } = cmd else {
            panic!("attendu BackendCommand::SendCommand");
        };
        assert_eq!(env.command_type, "RecordDeclassificationDecision");
        let parsed: RecordDeclassificationDecisionPayload =
            serde_json::from_value(serde_json::Value::Object(env.payload)).unwrap();
        let [first, second] = parsed.sources.as_slice() else {
            panic!("attendu 2 sources, reçu {:?}", parsed.sources);
        };
        assert_eq!(first.source_ref, "artifact:sha256:aaa");
        assert_eq!(first.policy_before, "confidential");
        assert_eq!(first.policy_after, "project");
        assert_eq!(
            second.source_ref,
            "project:11111111-1111-1111-1111-111111111111"
        );
        assert_eq!(second.policy_before, "confidential");
        assert_eq!(second.policy_after, "project");

        // Vérifier le rejet d'une liste de sources constituée uniquement de séparateurs
        let empty_form =
            CommandFormState::open_operation(&state, OperationName::RecordDeclassificationDecision)
                .unwrap();
        state.command_drawer = Some(empty_form);
        set_field(&mut state, "sources", " , \n , ");
        set_field(&mut state, "content_digest", &digest);
        CommandFormState::handle_key(
            &mut state,
            KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
            transport,
        );
        let drawer = state.command_drawer.as_ref().unwrap();
        assert!(drawer.validation_error.is_some());
        assert!(drawer.pending_confirm.is_none());
    }
    #[test]
    fn t_v2_tui_assistant_form_proposes_persisted_exact_profile_without_sending() {
        let mut state = crate::state::TuiState::new(TerminalCapabilities::default());
        state.spaces.settings.chat_default_profile_read = true;
        let id = "00000000-0000-4000-8000-000000000221";
        state.spaces.settings.chat_default_profile = Some(
            serde_json::json!({"profile_id":id,"profile_version":7,"configuration_digest":"retained"}),
        );
        let form =
            CommandFormState::open_operation(&state, OperationName::SendHumanMessage).unwrap();
        let value = |key| {
            form.fields
                .iter()
                .find(|f| f.key == key)
                .unwrap()
                .value
                .as_str()
        };
        assert_eq!(value("profile_id"), id);
        assert_eq!(value("profile_version"), "7");
        assert!(state.spaces.conversations.pending_confirm.is_none());
        state.spaces.settings.chat_profile_selection =
            Some(("00000000-0000-4000-8000-000000000222".into(), 3));
        assert_eq!(
            super::assistant_profile_suggestion(&state),
            Some(("00000000-0000-4000-8000-000000000222", 3))
        );
        state.spaces.settings.chat_profile_selection = None;
        state.spaces.settings.chat_default_profile = Some(serde_json::json!({"profile_id":id}));
        assert!(super::assistant_profile_suggestion(&state).is_none());
        state.spaces.settings.chat_default_profile = None;
        state.spaces.settings.chat_user_default_profile =
            Some(serde_json::json!({"profile_id":id,"profile_version":8}));
        assert_eq!(super::assistant_profile_suggestion(&state), Some((id, 8)));
        state.spaces.settings.chat_default_profile_read = false;
        assert!(super::assistant_profile_suggestion(&state).is_none());
    }
}

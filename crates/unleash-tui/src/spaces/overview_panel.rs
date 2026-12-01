// SPDX-License-Identifier: Apache-2.0
//! Volet complémentaire de l'espace `Overview` (`PAR-OVERVIEW-01..05`, `PAR-ONBOARDING-01`) :
//! statut du daemon, capacité globale d'admission (`5/50`), `dead_letter_count`, tâches et
//! approbations en attente, alertes actives (y compris hors filtre), goals (`ListGoals`), état de
//! connexion / resynchronisation et cycle complet de démarrage guidé `Q-20`
//! (`Create -> Edit/Save -> Validate -> Preview -> Apply`).
//!
//! Préserve intégralement `spaces/overview.rs` pour `Projects`/`Missions` et le suivi de `PauseMission`.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use serde_json::{Map, Value};
use unleash_domain::{ProjectId, Revision};
use unleash_protocol::{ErrorCode, OperationName, ReasonCode, ReceiptState};
use uuid::Uuid;

use crate::backend::BackendUpdate;
use crate::sanitize::sanitize_single_line;
pub use crate::spaces::automations::GuidedTemplateEntry;
use crate::spaces::automations::{default_q20_templates, parse_guided_templates};
use crate::spaces::command_form::CommandFormState;
use crate::spaces::overview::CommandOutcome;
use crate::spaces::theme::{
    ConfirmStep, PendingConfirmation, SelectableList, SemanticStatus, SpaceLoadState,
    TrackedMutation, draw_hints_bar, draw_space_header_bar, draw_text_panel, format_ipc_error,
    format_ui_text, move_index, ovpt_muted_style, request_query, status_badge, step_confirmation,
};
use crate::spaces::{KeyFlow, Transport, fit, overview};
use crate::state::{ConnectionBanner, TuiState};

const APPLY_GUARD_MSG: &str =
    "Valider puis prévisualiser avant d'appliquer (t: ValidateGuidedSetup · p: GetSetupPreview)";

/// Sous-vue active dans l'espace `Overview`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OverviewSubView {
    /// Vue historique Projets & Missions (`spaces/overview.rs`).
    #[default]
    Missions,
    /// Tableau de bord Daemon, capacité `5/50`, alertes et démarrage guidé `Q-20`.
    DashboardAndOnboarding,
}

/// Alerte active projetée par `ListAlerts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlertSummary {
    /// Identifiant de l'alerte.
    pub id: String,
    /// Sévérité (`blocking`, `attention`, `info`).
    pub severity: String,
    /// Indique si l'alerte bloque la progression et reste visible hors filtre (`PAR-OVERVIEW-05`).
    pub blocking: bool,
    /// Message assaini.
    pub message: String,
}

/// Goal projeté depuis `ListGoals` (`PAR-OVERVIEW-02`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalSummary {
    /// Identifiant unique du goal.
    pub goal_id: String,
    /// Projet propriétaire si présent.
    pub project_id: Option<ProjectId>,
    /// Titre lisible assaini.
    pub title: String,
    /// État lu depuis le daemon (`active`, `achieved`, etc.).
    pub state: String,
    /// Politique de clôture.
    pub completion_policy: String,
    /// Révision courante du goal.
    pub revision: Revision,
}

/// Résumé déterministe issu de `GetSetupPreview`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuidedPreviewSummary {
    /// Empreinte exacte de l'aperçu précalculé.
    pub preview_digest: String,
    /// Mode source (`replay`, `supervised`, `dev_workflow`).
    pub source_mode: String,
    /// Étapes prévues dans le plan local.
    pub steps: Vec<String>,
    /// Sources sélectionnées.
    pub selected_sources: Vec<String>,
    /// Référence du propriétaire prévu.
    pub owner_ref: String,
    /// Indique si des agents logiques seront créés/réutilisés.
    pub agents_required: bool,
    /// Autorisations manquantes éventuelles.
    pub missing_permissions: Vec<String>,
    /// Éléments inconnus ou périmés éventuels.
    pub unknown_or_stale_items: Vec<String>,
}

/// État complet du brouillon de démarrage guidé (`Create -> Save -> Validate -> Preview -> Apply`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuidedSetupDraftState {
    /// Identifiant unique du brouillon créé dans le daemon (`None` tant que non créé).
    pub draft_id: Option<Uuid>,
    /// Révision attendue pour la concurrence optimiste (`0` avant création).
    pub expected_revision: Revision,
    /// Projet épinglé à la création du brouillon.
    pub project_id: Option<ProjectId>,
    /// Identifiant logique du template (`template.reconcile-csv`, etc.).
    pub template_id: String,
    /// Version exacte du template source si connue.
    pub template_version_id: Option<String>,
    /// Empreinte du template source si connue.
    pub template_digest: Option<String>,
    /// Nom lisible du brouillon.
    pub name: String,
    /// Objectif visé non vide.
    pub goal: String,
    /// Critères de fin déclarés.
    pub completion_criteria: Vec<String>,
    /// Sources sélectionnées.
    pub sources: Vec<String>,
    /// Mode d'exécution guidé (`forbidden`, `supervised`, `dev_workflow`).
    pub mode: String,
    /// Politique modèle (`forbidden` ou `allowed_bounded`).
    pub model_policy: String,
    /// Empreinte CAS courante lue via `GetGuidedSetupDraft`.
    pub content_hash: Option<String>,
    /// État serveur (`uncreated`, `draft`, `applied`).
    pub draft_state: String,
    /// Indique une édition locale non encore sauvegardée par `SaveGuidedSetupDraft`.
    pub dirty: bool,
    /// Identifiant de la validation courante obtenue après `ValidateGuidedSetup`.
    pub validation_id: Option<String>,
    /// Verdict de validation (`valid`, `invalid`, `needs_prerequisites`).
    pub validation_status: Option<String>,
    /// Erreurs ou diagnostics de validation.
    pub validation_errors: Vec<String>,
    /// Prérequis manquants remontés par la validation.
    pub missing_prerequisites: Vec<String>,
    /// Empreinte d'aperçu confirmée par un appel explicite à `GetSetupPreview`.
    pub preview_digest: Option<String>,
    /// Détail projeté de `GetSetupPreview`.
    pub preview: Option<GuidedPreviewSummary>,
    /// Dernière erreur structurée ou motif de recouvrement.
    pub last_error: Option<String>,
}

impl GuidedSetupDraftState {
    /// Prépare un brouillon local éditable à partir du gabarit `Q-20` sélectionné.
    #[must_use]
    pub fn from_template(tpl: &GuidedTemplateEntry, project_id: Option<ProjectId>) -> Self {
        let default_goal = if tpl.title.trim().is_empty() {
            format!("Exécuter {}", tpl.id)
        } else {
            tpl.title.clone()
        };
        let default_sources = if tpl.required_sources.is_empty() {
            Vec::new()
        } else {
            tpl.required_sources.clone()
        };
        Self {
            draft_id: None,
            expected_revision: Revision::INITIAL,
            project_id,
            template_id: tpl.id.clone(),
            template_version_id: Some(tpl.version_id.clone()),
            template_digest: tpl.digest.clone(),
            name: tpl.title.clone(),
            goal: default_goal,
            completion_criteria: vec![String::from("Livrables vérifiés et preuves enregistrées")],
            sources: default_sources,
            mode: tpl.mode.clone(),
            model_policy: tpl.model_policy.clone(),
            content_hash: None,
            draft_state: String::from("uncreated"),
            dirty: false,
            validation_id: None,
            validation_status: None,
            validation_errors: Vec::new(),
            missing_prerequisites: tpl.missing_prerequisites.clone(),
            preview_digest: None,
            preview: None,
            last_error: None,
        }
    }

    /// Invalide `validation_id` et `preview_digest` après toute édition ou refus périmé.
    pub fn invalidate_verification(&mut self) {
        self.validation_id = None;
        self.validation_status = None;
        self.validation_errors.clear();
        self.preview_digest = None;
        self.preview = None;
    }

    /// Applique une édition locale et invalide immédiatement validation et aperçu.
    pub fn mark_edited(
        &mut self,
        name: &str,
        goal: &str,
        completion_criteria: Vec<String>,
        sources: Vec<String>,
        model_policy: &str,
    ) {
        self.name = sanitize_single_line(name);
        self.goal = sanitize_single_line(goal);
        self.completion_criteria = completion_criteria
            .into_iter()
            .map(|c| sanitize_single_line(&c))
            .filter(|c| !c.is_empty())
            .collect();
        self.sources = sources
            .into_iter()
            .map(|s| sanitize_single_line(&s))
            .filter(|s| !s.is_empty())
            .collect();
        self.model_policy = sanitize_single_line(model_policy);
        self.mode = if self.model_policy == "forbidden" {
            String::from("forbidden")
        } else {
            String::from("supervised")
        };
        self.dirty = true;
        self.last_error = None;
        self.invalidate_verification();
    }

    /// Retourne `(draft_id, validation_id, preview_digest)` si le brouillon est prêt pour Apply.
    #[must_use]
    pub fn ready_for_apply(&self) -> Option<(Uuid, String, String)> {
        if self.dirty {
            return None;
        }
        let draft_id = self.draft_id?;
        if self.validation_status.as_deref() != Some("valid") {
            return None;
        }
        let validation_id = self.validation_id.clone()?;
        let preview_digest = self.preview_digest.clone()?;
        Some((draft_id, validation_id, preview_digest))
    }
}

/// Statut daemon, capacité globale `5/50`, `dead_letter_count`, alertes, goals et gabarits `Q-20`.
#[derive(Debug)]
pub struct OverviewMetaState {
    /// Sous-vue courante (`Missions` par défaut pour préserver `overview.rs`).
    pub sub_view: OverviewSubView,
    /// État de chargement des métadonnées daemon/alertes.
    pub load_state: SpaceLoadState,
    /// Mode du daemon lu par `GetDaemonStatus` (`ready`, `draining`, etc.).
    pub daemon_mode: Option<String>,
    /// Places d'admission actuellement occupées.
    pub active_slots: u16,
    /// Limite effective (défaut `5`, plafond `50`).
    pub effective_limit: u16,
    /// Limite demandée en attente d'abaissement éventuel (`ADR-13`).
    pub requested_limit: Option<u16>,
    /// Réserve de contrôle configurée.
    pub control_reserve: u16,
    /// Nombre d'éléments `dead_letter` projeté depuis `GetDaemonStatus` / `GetHealth`.
    pub dead_letter_count: usize,
    /// Invocations/tâches en attente dans la file.
    pub pending_tasks: usize,
    /// Approbations `AI-Guard` en attente de décision humaine.
    pub pending_approvals: usize,
    /// Indique si une lecture réelle de capacité a déjà été reçue.
    pub capacity_loaded: bool,
    /// Alertes lues depuis `ListAlerts`.
    pub alerts: Vec<AlertSummary>,
    /// Goals lus depuis `ListGoals`.
    pub goals: Vec<GoalSummary>,
    /// Sélection dans `goals`.
    pub selected_goal: usize,
    /// Gabarits `Q-20` (`ListGuidedTemplates` ou socle partagé).
    pub templates: Vec<GuidedTemplateEntry>,
    /// Index du template `Q-20` sélectionné.
    pub selected_template: usize,
    /// État complet du brouillon guidé courant (`Create -> Save -> Validate -> Preview -> Apply`).
    pub guided_draft: Option<GuidedSetupDraftState>,
    /// Demande de confirmation explicite (`CreateGuidedSetupDraft`, `ApplyGuidedSetup`, etc.).
    pub pending_confirm: Option<PendingConfirmation>,
    /// Mutation suivie (`ApplyGuidedSetup`, etc.) avec reçu explicite.
    pub tracked_command: Option<TrackedMutation>,
}

impl Default for OverviewMetaState {
    fn default() -> Self {
        Self {
            sub_view: OverviewSubView::Missions,
            load_state: SpaceLoadState::Loading,
            daemon_mode: None,
            active_slots: 0,
            effective_limit: 5,
            requested_limit: None,
            control_reserve: 1,
            dead_letter_count: 0,
            pending_tasks: 0,
            pending_approvals: 0,
            capacity_loaded: false,
            alerts: Vec::new(),
            goals: Vec::new(),
            selected_goal: 0,
            templates: default_q20_templates(),
            selected_template: 0,
            guided_draft: None,
            pending_confirm: None,
            tracked_command: None,
        }
    }
}

impl OverviewMetaState {
    /// Résumé concis de la capacité globale (`défaut 5 / max 50`), sans jamais inventer `Pool 3/5`.
    #[must_use]
    pub fn capacity_summary(&self) -> String {
        if !self.capacity_loaded {
            return String::from("Admission : non lue (défaut 5 / plafond 50)");
        }
        let pending_drop = self
            .requested_limit
            .map_or_else(String::new, |req| format!(" (cible demandée {req})"));
        format!(
            "Admission : {}/{}{} (plafond 50, réserve {})",
            self.active_slots, self.effective_limit, pending_drop, self.control_reserve
        )
    }

    /// Résumé des alertes et `dead_letter_count`, toujours visible hors filtre.
    #[must_use]
    pub fn alerts_summary(&self) -> String {
        let blocking = self.alerts.iter().filter(|a| a.blocking).count();
        format!(
            "Alertes : {} ({} blq) · Dead-letters : {} · Tâches : {} · Approb : {}",
            self.alerts.len(),
            blocking,
            self.dead_letter_count,
            self.pending_tasks,
            self.pending_approvals
        )
    }

    /// Gère les touches propres à `Overview` en préservant `overview::handle_navigation_key`.
    pub(crate) fn handle_key(
        state: &mut TuiState,
        key: KeyEvent,
        transport: Transport<'_>,
    ) -> KeyFlow {
        match step_confirmation(
            &mut state.spaces.overview_meta.pending_confirm,
            key,
            &state.connection,
            state.authority_generation,
            &mut state.spaces.overview_meta.tracked_command,
            transport,
            &mut state.status_line,
        ) {
            ConfirmStep::Confirmed { tag, tracked } => {
                handle_confirmed_guided_action(state, tag, &tracked);
                return KeyFlow::Handled;
            }
            ConfirmStep::Cancelled | ConfirmStep::Blocked | ConfirmStep::AwaitingDecision => {
                return KeyFlow::Handled;
            }
            ConfirmStep::NonePending => {}
        }
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match (state.spaces.overview_meta.sub_view, key.code) {
            (OverviewSubView::Missions, KeyCode::Char('g' | 'v')) if plain => {
                state.spaces.overview_meta.sub_view = OverviewSubView::DashboardAndOnboarding;
                state.status_line =
                    String::from("Overview : tableau de bord daemon & démarrage guidé Q-20");
                KeyFlow::Handled
            }
            (OverviewSubView::Missions, _) => {
                overview::handle_navigation_key(state, key, transport)
            }
            (OverviewSubView::DashboardAndOnboarding, KeyCode::Char('g' | 'v') | KeyCode::Esc)
                if plain =>
            {
                state.spaces.overview_meta.sub_view = OverviewSubView::Missions;
                state.status_line = String::from("Overview : vue Projets & Missions");
                KeyFlow::Handled
            }
            (OverviewSubView::DashboardAndOnboarding, KeyCode::Down | KeyCode::Char('j'))
                if plain =>
            {
                let meta = &mut state.spaces.overview_meta;
                move_index(&mut meta.selected_template, meta.templates.len(), true);
                KeyFlow::Handled
            }
            (OverviewSubView::DashboardAndOnboarding, KeyCode::Up | KeyCode::Char('k'))
                if plain =>
            {
                let meta = &mut state.spaces.overview_meta;
                move_index(&mut meta.selected_template, meta.templates.len(), false);
                KeyFlow::Handled
            }
            (OverviewSubView::DashboardAndOnboarding, KeyCode::Char('r')) if plain => {
                refresh_dashboard(state, transport);
                KeyFlow::Handled
            }
            (OverviewSubView::DashboardAndOnboarding, KeyCode::Char('n')) if plain => {
                queue_create_guided_draft(state);
                KeyFlow::Handled
            }
            (OverviewSubView::DashboardAndOnboarding, KeyCode::Char('e')) if plain => {
                open_guided_draft_editor(state);
                KeyFlow::Handled
            }
            (OverviewSubView::DashboardAndOnboarding, KeyCode::Char('w')) if plain => {
                queue_save_guided_draft(state);
                KeyFlow::Handled
            }
            (OverviewSubView::DashboardAndOnboarding, KeyCode::Char('t')) if plain => {
                queue_validate_guided_setup(state);
                KeyFlow::Handled
            }
            (OverviewSubView::DashboardAndOnboarding, KeyCode::Char('p')) if plain => {
                request_guided_setup_preview(state, transport);
                KeyFlow::Handled
            }
            (OverviewSubView::DashboardAndOnboarding, KeyCode::Char('a')) if plain => {
                queue_apply_selected_template(state);
                KeyFlow::Handled
            }
            _ => KeyFlow::Unhandled,
        }
    }

    /// Projette les réponses daemon concernant `OverviewMetaState` et orchestre les lectures de suivi.
    pub(crate) fn apply_update(
        &mut self,
        update: &BackendUpdate,
        transport: Transport<'_>,
    ) -> Option<String> {
        if let Some(tracked) = self.tracked_command.as_mut()
            && tracked.apply_backend_update(update)
        {
            return self.handle_tracked_update(update, transport);
        }
        match update {
            BackendUpdate::Connected { .. } => {
                if matches!(self.load_state, SpaceLoadState::Disconnected(_)) {
                    self.load_state = SpaceLoadState::Ready;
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
                    OperationName::GetDaemonStatus
                        | OperationName::GetHealth
                        | OperationName::GetOverview
                        | OperationName::ListAlerts
                        | OperationName::ListGoals
                        | OperationName::ListGuidedTemplates
                        | OperationName::GetGuidedSetupDraft
                        | OperationName::GetGuidedSetupValidation
                        | OperationName::GetSetupPreview
                ) =>
            {
                let msg = format_ipc_error(error);
                if matches!(
                    operation,
                    OperationName::GetGuidedSetupDraft
                        | OperationName::GetGuidedSetupValidation
                        | OperationName::GetSetupPreview
                ) {
                    if let Some(draft) = self.guided_draft.as_mut() {
                        if let Some(rev) = error.current_revision {
                            draft.expected_revision = rev;
                        }
                        if *operation == OperationName::GetGuidedSetupValidation {
                            draft.invalidate_verification();
                        } else if *operation == OperationName::GetSetupPreview {
                            draft.preview_digest = None;
                            draft.preview = None;
                        }
                        draft.last_error = Some(msg.clone());
                    }
                } else {
                    self.load_state = SpaceLoadState::Error(msg.clone());
                }
                Some(format!("Overview ({}) : {msg}", operation.as_str()))
            }
            _ => None,
        }
    }

    fn handle_tracked_update(
        &mut self,
        update: &BackendUpdate,
        transport: Transport<'_>,
    ) -> Option<String> {
        let tracked = self.tracked_command.as_ref()?;
        let status_line = tracked.status_line();
        match &tracked.outcome {
            CommandOutcome::Receipted(receipt) if receipt.state == ReceiptState::Completed => {
                let op = tracked.operation.clone();
                if let Some(draft) = self.guided_draft.as_mut() {
                    apply_completed_guided_receipt(draft, &op, receipt, transport);
                }
                if matches!(
                    update,
                    BackendUpdate::Receipt { .. } | BackendUpdate::CommandRefused { .. }
                ) {
                    return Some(status_line);
                }
            }
            CommandOutcome::Receipted(receipt)
                if matches!(
                    receipt.state,
                    ReceiptState::Blocked | ReceiptState::Rejected
                ) =>
            {
                return Some(apply_blocked_guided_receipt(
                    self.guided_draft.as_mut(),
                    &tracked.operation,
                    receipt,
                    &status_line,
                ));
            }
            CommandOutcome::OutcomeUnknown { reason } => {
                return Some(apply_unknown_guided_outcome(
                    self.guided_draft.as_mut(),
                    &tracked.operation,
                    reason,
                    &status_line,
                ));
            }
            CommandOutcome::Refused(error) => {
                return Some(apply_refused_guided_command(
                    self.guided_draft.as_mut(),
                    &tracked.operation,
                    error,
                    status_line,
                ));
            }
            _ => {}
        }
        Some(status_line)
    }

    fn project_query(&mut self, operation: OperationName, result: &Value) -> Option<String> {
        match operation {
            OperationName::GetDaemonStatus
            | OperationName::GetHealth
            | OperationName::GetOverview => {
                self.project_overview_status(result);
            }
            OperationName::GetStateSnapshot => {
                if let Some(daemon) = result.get("daemon")
                    && let Some(mode) = daemon.get("mode").and_then(Value::as_str)
                {
                    self.daemon_mode = Some(sanitize_single_line(mode));
                }
                self.load_state = SpaceLoadState::Ready;
            }
            OperationName::ListAlerts => self.project_alerts(result),
            OperationName::ListGoals => self.project_goals(result),
            OperationName::ListGuidedTemplates => {
                if let Some(parsed) = parse_guided_templates(result) {
                    self.templates = parsed;
                    self.selected_template = 0;
                    self.load_state = SpaceLoadState::Ready;
                }
            }
            OperationName::GetGuidedSetupDraft => self.project_guided_draft(result),
            OperationName::GetGuidedSetupValidation => self.project_guided_validation(result),
            OperationName::GetSetupPreview => self.project_setup_preview(result),
            _ => {}
        }
        None
    }

    fn project_overview_status(&mut self, result: &Value) {
        if let Some(mode) = result.get("mode").and_then(Value::as_str) {
            self.daemon_mode = Some(sanitize_single_line(mode));
        }
        if let Some(dl) = result.get("dead_letter_count").and_then(Value::as_u64) {
            self.dead_letter_count = usize::try_from(dl).unwrap_or(usize::MAX);
        } else if let Some(arr) = result.get("dead_letter").and_then(Value::as_array) {
            self.dead_letter_count = arr.len();
        }
        if let Some(pool) = result.get("pool").or_else(|| result.get("admission")) {
            if let Some(v) = pool.get("active_slots").and_then(Value::as_u64) {
                self.active_slots = u16::try_from(v).unwrap_or(u16::MAX);
            }
            if let Some(v) = pool.get("effective_limit").and_then(Value::as_u64) {
                self.effective_limit = u16::try_from(v).unwrap_or(50).min(50);
            }
            self.requested_limit = pool
                .get("requested_limit")
                .and_then(Value::as_u64)
                .map(|v| u16::try_from(v).unwrap_or(50).min(50));
            if let Some(v) = pool.get("control_reserve").and_then(Value::as_u64) {
                self.control_reserve = u16::try_from(v).unwrap_or(1);
            }
            if let Some(v) = pool.get("queued_count").and_then(Value::as_u64) {
                self.pending_tasks = usize::try_from(v).unwrap_or(usize::MAX);
            }
            self.capacity_loaded = true;
        }
        // Forme réelle de GetOverviewResponse : champs top-level active_slots, configured_limit, tasks, alerts.
        if result.get("active_slots").is_some() || result.get("configured_limit").is_some() {
            if let Some(v) = result.get("active_slots").and_then(Value::as_u64) {
                self.active_slots = u16::try_from(v).unwrap_or(u16::MAX);
            }
            if let Some(v) = result
                .get("configured_limit")
                .or_else(|| result.get("effective_limit"))
                .and_then(Value::as_u64)
            {
                self.effective_limit = u16::try_from(v).unwrap_or(50).min(50);
            }
            if let Some(tasks) = result.get("tasks").and_then(Value::as_array) {
                self.pending_tasks = tasks.len();
            }
            if result.get("alerts").and_then(Value::as_array).is_some() {
                self.project_alerts(result);
            }
            self.capacity_loaded = true;
        }
        if let Some(approvals) = result.get("pending_approvals").and_then(Value::as_u64) {
            self.pending_approvals = usize::try_from(approvals).unwrap_or(usize::MAX);
        }
        self.load_state = SpaceLoadState::Ready;
    }

    fn project_alerts(&mut self, result: &Value) {
        let items = result
            .get("alerts")
            .and_then(Value::as_array)
            .or_else(|| result.as_array());
        if let Some(arr) = items {
            self.alerts = arr
                .iter()
                .enumerate()
                .map(|(i, item)| AlertSummary {
                    id: item
                        .get("alert_id")
                        .and_then(Value::as_str)
                        .map_or_else(|| format!("alert-{i}"), sanitize_single_line),
                    severity: item
                        .get("severity")
                        .and_then(Value::as_str)
                        .map_or_else(|| String::from("info"), sanitize_single_line),
                    blocking: item
                        .get("blocking")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    message: item
                        .get("message")
                        .or_else(|| item.get("summary"))
                        .and_then(Value::as_str)
                        .map_or_else(|| String::from("Alerte"), sanitize_single_line),
                })
                .collect();
            self.load_state = SpaceLoadState::Ready;
        }
    }

    fn project_goals(&mut self, result: &Value) {
        let Some(arr) = result
            .get("items")
            .and_then(Value::as_array)
            .or_else(|| result.as_array())
        else {
            return;
        };
        self.goals = arr
            .iter()
            .filter_map(|item| {
                let goal_id = item.get("goal_id").and_then(Value::as_str)?;
                let project_id = item
                    .get("project_id")
                    .and_then(Value::as_str)
                    .and_then(|s| s.parse::<Uuid>().ok())
                    .map(ProjectId::from_uuid);
                let title = item.get("title").and_then(Value::as_str).unwrap_or(goal_id);
                let state = item
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or("active");
                let policy = item
                    .get("completion_policy")
                    .and_then(Value::as_str)
                    .unwrap_or("mechanical");
                let rev = item.get("revision").and_then(Value::as_u64).unwrap_or(1);
                Some(GoalSummary {
                    goal_id: sanitize_single_line(goal_id),
                    project_id,
                    title: sanitize_single_line(title),
                    state: sanitize_single_line(state),
                    completion_policy: sanitize_single_line(policy),
                    revision: Revision::new(rev),
                })
            })
            .collect();
        self.selected_goal = self.selected_goal.min(self.goals.len().saturating_sub(1));
        self.load_state = SpaceLoadState::Ready;
    }

    fn project_guided_draft(&mut self, result: &Value) {
        let Some(did_str) = result.get("draft_id").and_then(Value::as_str) else {
            return;
        };
        let Ok(did) = did_str.parse::<Uuid>() else {
            return;
        };
        let template_ver = result
            .get("template_version_id")
            .and_then(Value::as_str)
            .map(sanitize_single_line);
        let template_id = template_ver
            .as_deref()
            .and_then(|tv| tv.split('@').next())
            .unwrap_or("template.reconcile-csv")
            .to_owned();
        let draft = self.guided_draft.get_or_insert_with(|| {
            let tpl = self
                .templates
                .iter()
                .find(|t| t.id == template_id)
                .cloned()
                .unwrap_or_else(|| GuidedTemplateEntry {
                    id: template_id.clone(),
                    version_id: format!("{template_id}@1"),
                    digest: None,
                    title: String::from("Brouillon guidé"),
                    model_policy: String::from("forbidden"),
                    mode: String::from("forbidden"),
                    recommended_default: false,
                    details: String::new(),
                    missing_prerequisites: Vec::new(),
                    required_sources: Vec::new(),
                });
            GuidedSetupDraftState::from_template(&tpl, None)
        });
        draft.draft_id = Some(did);
        if let Some(name) = result.get("name").and_then(Value::as_str) {
            draft.name = sanitize_single_line(name);
        }
        if let Some(pid) = result
            .get("project_id")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<Uuid>().ok())
        {
            draft.project_id = Some(ProjectId::from_uuid(pid));
        }
        if let Some(tv) = template_ver {
            draft.template_version_id = Some(tv);
        }
        if let Some(ch) = result.get("content_hash").and_then(Value::as_str) {
            draft.content_hash = Some(sanitize_single_line(ch));
        }
        if let Some(st) = result.get("state").and_then(Value::as_str) {
            draft.draft_state = sanitize_single_line(st);
        }
        if let Some(rev) = result.get("revision").and_then(Value::as_u64) {
            draft.expected_revision = Revision::new(rev);
        }
        draft.dirty = false;
        self.load_state = SpaceLoadState::Ready;
    }

    fn project_guided_validation(&mut self, result: &Value) {
        let Some(draft) = self.guided_draft.as_mut() else {
            return;
        };
        if let Some(resp_did) = result.get("draft_id").and_then(Value::as_str)
            && draft
                .draft_id
                .is_some_and(|local| local.to_string() != resp_did)
        {
            return;
        }
        if let Some(vid) = result.get("validation_id").and_then(Value::as_str) {
            draft.validation_id = Some(sanitize_single_line(vid));
        }
        if let Some(rev) = result.get("draft_revision").and_then(Value::as_u64) {
            draft.expected_revision = Revision::new(rev);
        }
        if let Some(ch) = result.get("content_hash").and_then(Value::as_str) {
            draft.content_hash = Some(sanitize_single_line(ch));
        }
        let status = result
            .get("status")
            .and_then(Value::as_str)
            .map(sanitize_single_line);
        draft.validation_status.clone_from(&status);
        let mut errors = Vec::new();
        if let Some(diags) = result.get("diagnostics").and_then(Value::as_array) {
            for diag in diags {
                let code = diag.get("code").and_then(Value::as_str).unwrap_or("DIAG");
                let msg = diag
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("Diagnostic");
                errors.push(sanitize_single_line(&format!("{code}: {msg}")));
            }
        }
        let missing: Vec<String> = result
            .get("missing_prerequisites")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(sanitize_single_line)
                    .collect()
            })
            .unwrap_or_default();
        draft.missing_prerequisites.clone_from(&missing);
        if !missing.is_empty() {
            errors.push(format!("Prérequis manquants: {}", missing.join(", ")));
        }
        draft.validation_errors = errors;
        // Important : `GetGuidedSetupValidation` ne remplit JAMAIS `preview_digest` ; l'utilisateur
        // doit explicitement invoquer `GetSetupPreview` ('p') avant `ApplyGuidedSetup`.
        draft.preview_digest = None;
        draft.preview = None;
        if status.as_deref() == Some("valid") {
            draft.last_error = None;
        } else {
            draft.last_error = Some(format!(
                "Validation {} — corriger puis re-valider et prévisualiser",
                status.as_deref().unwrap_or("incomplète")
            ));
        }
        self.load_state = SpaceLoadState::Ready;
    }

    fn project_setup_preview(&mut self, result: &Value) {
        let Some(draft) = self.guided_draft.as_mut() else {
            return;
        };
        if let Some(resp_did) = result.get("draft_id").and_then(Value::as_str)
            && draft
                .draft_id
                .is_some_and(|local| local.to_string() != resp_did)
        {
            return;
        }
        let Some(digest) = result.get("preview_digest").and_then(Value::as_str) else {
            return;
        };
        let clean_digest = sanitize_single_line(digest);
        draft.preview_digest = Some(clean_digest.clone());
        let str_vec = |key: &str| -> Vec<String> {
            result
                .get(key)
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(sanitize_single_line)
                        .collect()
                })
                .unwrap_or_default()
        };
        draft.preview = Some(GuidedPreviewSummary {
            preview_digest: clean_digest,
            source_mode: result
                .get("source_mode")
                .and_then(Value::as_str)
                .map_or_else(|| String::from("replay"), sanitize_single_line),
            steps: str_vec("steps"),
            selected_sources: str_vec("selected_sources"),
            owner_ref: result
                .get("owner_ref")
                .and_then(Value::as_str)
                .map_or_else(|| String::from("user"), sanitize_single_line),
            agents_required: result
                .get("agents_required")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            missing_permissions: str_vec("missing_permissions"),
            unknown_or_stale_items: str_vec("unknown_or_stale_items"),
        });
        draft.last_error = None;
        self.load_state = SpaceLoadState::Ready;
    }
}

fn apply_completed_guided_receipt(
    draft: &mut GuidedSetupDraftState,
    op: &str,
    receipt: &unleash_protocol::CommandReceipt,
    transport: Transport<'_>,
) {
    draft.expected_revision = receipt.new_revision;
    draft.last_error = None;
    let did = receipt.aggregate_id;
    let proj = draft.project_id;
    if op == OperationName::CreateGuidedSetupDraft.as_str() {
        draft.draft_id = Some(did);
        draft.draft_state = String::from("draft");
        draft.dirty = false;
        request_guided_draft_read(transport, proj, did);
    } else if op == OperationName::SaveGuidedSetupDraft.as_str() {
        draft.dirty = false;
        draft.invalidate_verification();
        request_guided_draft_read(transport, proj, did);
    } else if op == OperationName::ValidateGuidedSetup.as_str() {
        draft.preview_digest = None;
        draft.preview = None;
        draft.validation_status = None;
        draft.validation_errors.clear();
        draft.missing_prerequisites.clear();
        if let Some(val_id) = receipt
            .result_ref
            .as_deref()
            .and_then(|r| r.strip_prefix("guided-validation:"))
        {
            draft.validation_id = Some(val_id.to_owned());
        }
        let mut q = Map::new();
        q.insert(String::from("draft_id"), Value::String(did.to_string()));
        q.insert(
            String::from("draft_revision"),
            Value::from(receipt.new_revision.as_u64()),
        );
        if let Some(vid) = &draft.validation_id {
            q.insert(String::from("validation_id"), Value::String(vid.clone()));
        }
        let _ = request_query(transport, OperationName::GetGuidedSetupValidation, proj, q);
    } else if op == OperationName::ApplyGuidedSetup.as_str() {
        draft.draft_state = String::from("applied");
        let _ = request_query(transport, OperationName::GetStateSnapshot, None, Map::new());
        let _ = request_query(transport, OperationName::GetOverview, proj, Map::new());
        let _ = request_query(transport, OperationName::ListGoals, proj, Map::new());
    }
}

fn apply_blocked_guided_receipt(
    draft: Option<&mut GuidedSetupDraftState>,
    op: &str,
    receipt: &unleash_protocol::CommandReceipt,
    status_line: &str,
) -> String {
    let Some(draft) = draft else {
        return status_line.to_owned();
    };
    if op == OperationName::CreateGuidedSetupDraft.as_str() {
        draft.draft_id = None;
        draft.draft_state = String::from("uncreated");
        draft.last_error = Some(status_line.to_owned());
        return status_line.to_owned();
    }
    if receipt.new_revision > Revision::INITIAL {
        draft.expected_revision = receipt.new_revision;
    }
    if op == OperationName::ValidateGuidedSetup.as_str()
        || op == OperationName::ApplyGuidedSetup.as_str()
    {
        draft.invalidate_verification();
        draft.last_error = Some(format!(
            "{status_line} — Valider puis prévisualiser avant d'appliquer"
        ));
        return format!("{op} : {status_line} — Valider puis prévisualiser avant d'appliquer");
    }
    draft.last_error = Some(status_line.to_owned());
    status_line.to_owned()
}

fn apply_unknown_guided_outcome(
    draft: Option<&mut GuidedSetupDraftState>,
    op: &str,
    reason: &str,
    status_line: &str,
) -> String {
    let Some(draft) = draft else {
        return status_line.to_owned();
    };
    if op == OperationName::CreateGuidedSetupDraft.as_str() {
        draft.draft_id = None;
        draft.draft_state = String::from("uncreated");
        draft.last_error = Some(format!("Issue inconnue : {reason}"));
        return status_line.to_owned();
    }
    if op == OperationName::ValidateGuidedSetup.as_str()
        || op == OperationName::ApplyGuidedSetup.as_str()
    {
        draft.invalidate_verification();
        draft.last_error = Some(format!(
            "Issue inconnue ({reason}) — Valider puis prévisualiser avant d'appliquer"
        ));
        return status_line.to_owned();
    }
    draft.last_error = Some(format!("Issue inconnue : {reason}"));
    status_line.to_owned()
}

fn apply_refused_guided_command(
    draft: Option<&mut GuidedSetupDraftState>,
    op: &str,
    error: &unleash_protocol::IpcError,
    status_line: String,
) -> String {
    let err_msg = format_ipc_error(error);
    let Some(draft) = draft else {
        return status_line;
    };
    if let Some(rev) = error.current_revision {
        draft.expected_revision = rev;
    }
    let stale_validation = matches!(
        error.reason_code,
        Some(ReasonCode::ValidationMissing | ReasonCode::AppliedDraftConflict)
    ) || error.code == ErrorCode::RevisionConflict
        || op == OperationName::ApplyGuidedSetup.as_str();
    if stale_validation {
        draft.invalidate_verification();
    }
    draft.last_error = Some(err_msg.clone());
    if stale_validation {
        format!("{op} : {err_msg} — Valider puis prévisualiser avant d'appliquer")
    } else {
        status_line
    }
}

fn request_guided_draft_read(
    transport: Transport<'_>,
    project_id: Option<ProjectId>,
    draft_id: Uuid,
) {
    let mut payload = Map::new();
    payload.insert(
        String::from("draft_id"),
        Value::String(draft_id.to_string()),
    );
    let _ = request_query(
        transport,
        OperationName::GetGuidedSetupDraft,
        project_id,
        payload,
    );
}

fn refresh_dashboard(state: &mut TuiState, transport: Transport<'_>) {
    let project_id = state.spaces.overview.selected_project;
    let sent_status = request_query(transport, OperationName::GetDaemonStatus, None, Map::new());
    let _ = request_query(transport, OperationName::GetHealth, None, Map::new());
    let _ = request_query(
        transport,
        OperationName::GetOverview,
        project_id,
        Map::new(),
    );
    let _ = request_query(transport, OperationName::ListAlerts, None, Map::new());
    let _ = request_query(transport, OperationName::ListGoals, project_id, Map::new());
    let _ = request_query(
        transport,
        OperationName::ListGuidedTemplates,
        None,
        Map::new(),
    );
    if let Some(draft) = &state.spaces.overview_meta.guided_draft
        && let Some(did) = draft.draft_id
    {
        request_guided_draft_read(transport, draft.project_id, did);
    }
    if sent_status {
        state.spaces.overview_meta.load_state = SpaceLoadState::Loading;
        state.status_line = String::from(
            "Overview : lecture statut daemon, santé, alertes, goals et gabarits Q-20...",
        );
    } else {
        state.status_line = String::from("Transport indisponible : lecture Overview non émise");
    }
}

fn handle_confirmed_guided_action(state: &mut TuiState, tag: &str, tracked: &TrackedMutation) {
    let meta = &mut state.spaces.overview_meta;
    if tag == "create_guided_draft" {
        if let Some(tpl) = meta.templates.get(meta.selected_template).cloned() {
            let mut draft = GuidedSetupDraftState::from_template(&tpl, tracked.envelope.project_id);
            if let Some(n) = tracked.envelope.payload.get("name").and_then(Value::as_str) {
                draft.name = sanitize_single_line(n);
            }
            if let Some(g) = tracked.envelope.payload.get("goal").and_then(Value::as_str) {
                draft.goal = sanitize_single_line(g);
            }
            draft.draft_id = None;
            draft.expected_revision = Revision::INITIAL;
            draft.draft_state = String::from("uncreated");
            meta.guided_draft = Some(draft);
        }
    } else if tag == "save_guided_draft"
        && let Some(draft) = meta.guided_draft.as_mut()
    {
        draft.invalidate_verification();
    }
}

fn queue_create_guided_draft(state: &mut TuiState) {
    let Some(tpl) = state
        .spaces
        .overview_meta
        .templates
        .get(state.spaces.overview_meta.selected_template)
        .cloned()
    else {
        state.status_line = String::from("Aucun gabarit Q-20 sélectionné");
        return;
    };
    let project_id = state.spaces.overview.selected_project;
    let draft = GuidedSetupDraftState::from_template(&tpl, project_id);
    let draft_id = crate::backend::fresh_uuid();

    let mut payload = Map::new();
    payload.insert(
        String::from("template_id"),
        Value::String(draft.template_id.clone()),
    );
    if let Some(tv) = &draft.template_version_id {
        payload.insert(
            String::from("template_version_id"),
            Value::String(tv.clone()),
        );
    }
    if let Some(dig) = &draft.template_digest {
        payload.insert(String::from("template_digest"), Value::String(dig.clone()));
    }
    payload.insert(String::from("name"), Value::String(draft.name.clone()));
    payload.insert(String::from("goal"), Value::String(draft.goal.clone()));
    payload.insert(
        String::from("completion_criteria"),
        Value::Array(
            draft
                .completion_criteria
                .iter()
                .cloned()
                .map(Value::String)
                .collect(),
        ),
    );
    if !draft.sources.is_empty() {
        payload.insert(
            String::from("sources"),
            Value::Array(draft.sources.iter().cloned().map(Value::String).collect()),
        );
    }
    payload.insert(String::from("mode"), Value::String(draft.mode.clone()));
    payload.insert(
        String::from("model_policy"),
        Value::String(draft.model_policy),
    );

    let confirm = PendingConfirmation::new(
        OperationName::CreateGuidedSetupDraft,
        format!("{} ({draft_id})", tpl.id),
        "Créer un brouillon de démarrage guidé (aucun StartRun lancé)",
        project_id,
        draft_id,
        Revision::INITIAL,
        payload,
    )
    .with_tag("create_guided_draft");
    state.status_line = confirm.banner_line();
    state.spaces.overview_meta.pending_confirm = Some(confirm);
}

fn open_guided_draft_editor(state: &mut TuiState) {
    let meta = &mut state.spaces.overview_meta;
    if meta.guided_draft.is_none() {
        let Some(tpl) = meta.templates.get(meta.selected_template).cloned() else {
            state.status_line = String::from("Aucun gabarit Q-20 à éditer");
            return;
        };
        meta.guided_draft = Some(GuidedSetupDraftState::from_template(
            &tpl,
            state.spaces.overview.selected_project,
        ));
    }
    let Some(draft) = meta.guided_draft.as_ref() else {
        return;
    };
    let form = CommandFormState::open_guided_draft_edit(draft);
    state.status_line = String::from(
        "Édition brouillon Q-20 (Haut/Bas: champ · Entrée: modifier · Esc: fermer · w: enregistrer)",
    );
    state.command_drawer = Some(form);
}

fn queue_save_guided_draft(state: &mut TuiState) {
    let Some(draft) = state.spaces.overview_meta.guided_draft.clone() else {
        state.status_line =
            String::from("Créer d'abord un brouillon guidé ('n') avant de sauvegarder");
        return;
    };
    let Some(draft_id) = draft.draft_id else {
        state.status_line = String::from("Brouillon local non créé : presser 'n' pour créer");
        return;
    };
    if draft.goal.trim().is_empty() || draft.completion_criteria.is_empty() {
        state.status_line = String::from(
            "Objectif et critères de fin obligatoires avant SaveGuidedSetupDraft ('e')",
        );
        return;
    }
    let mut payload = Map::new();
    payload.insert(String::from("name"), Value::String(draft.name));
    payload.insert(String::from("goal"), Value::String(draft.goal));
    payload.insert(
        String::from("completion_criteria"),
        Value::Array(
            draft
                .completion_criteria
                .into_iter()
                .map(Value::String)
                .collect(),
        ),
    );
    payload.insert(
        String::from("sources"),
        Value::Array(draft.sources.into_iter().map(Value::String).collect()),
    );
    payload.insert(String::from("mode"), Value::String(draft.mode));
    payload.insert(
        String::from("model_policy"),
        Value::String(draft.model_policy),
    );

    let confirm = PendingConfirmation::new(
        OperationName::SaveGuidedSetupDraft,
        draft_id.to_string(),
        "Sauvegarder les modifications du brouillon guidé (invalide validation/aperçu)",
        draft.project_id,
        draft_id,
        draft.expected_revision,
        payload,
    )
    .with_tag("save_guided_draft");
    state.status_line = confirm.banner_line();
    state.spaces.overview_meta.pending_confirm = Some(confirm);
}

fn queue_validate_guided_setup(state: &mut TuiState) {
    let Some(draft) = state.spaces.overview_meta.guided_draft.clone() else {
        state.status_line = String::from("Créer d'abord un brouillon ('n') avant de valider");
        return;
    };
    let Some(draft_id) = draft.draft_id else {
        state.status_line = String::from("Créer d'abord le brouillon ('n') avant de valider");
        return;
    };
    if draft.dirty {
        state.status_line =
            String::from("Modifications locales non enregistrées : presser 'w' avant de valider");
        return;
    }
    let mut payload = Map::new();
    payload.insert(
        String::from("draft_id"),
        Value::String(draft_id.to_string()),
    );
    payload.insert(
        String::from("template_id"),
        Value::String(draft.template_id.clone()),
    );
    if let Some(tv) = draft.template_version_id {
        payload.insert(String::from("template_version_id"), Value::String(tv));
    }

    let confirm = PendingConfirmation::new(
        OperationName::ValidateGuidedSetup,
        draft.template_id,
        "Valider le brouillon guidé courant sans exécution ni appel modèle",
        draft.project_id,
        draft_id,
        draft.expected_revision,
        payload,
    )
    .with_tag("validate_guided_setup");
    state.status_line = confirm.banner_line();
    state.spaces.overview_meta.pending_confirm = Some(confirm);
}

fn request_guided_setup_preview(state: &mut TuiState, transport: Transport<'_>) {
    let Some(draft) = state.spaces.overview_meta.guided_draft.clone() else {
        state.status_line = String::from("Créer ('n') puis valider ('t') avant de prévisualiser");
        return;
    };
    let Some(draft_id) = draft.draft_id else {
        state.status_line = String::from("Créer ('n') puis valider ('t') avant de prévisualiser");
        return;
    };
    if draft.dirty {
        state.status_line = String::from(
            "Brouillon modifié localement : enregistrer ('w') puis valider ('t') avant aperçu",
        );
        return;
    }
    let mut payload = Map::new();
    payload.insert(
        String::from("draft_id"),
        Value::String(draft_id.to_string()),
    );
    payload.insert(
        String::from("template_id"),
        Value::String(draft.template_id),
    );
    payload.insert(
        String::from("draft_revision"),
        Value::from(draft.expected_revision.as_u64()),
    );
    if request_query(
        transport,
        OperationName::GetSetupPreview,
        draft.project_id,
        payload,
    ) {
        state.status_line = format!("Overview : lecture GetSetupPreview (draft {draft_id})...");
    } else {
        state.status_line = String::from("Transport indisponible : GetSetupPreview non émis");
    }
}

fn queue_apply_selected_template(state: &mut TuiState) {
    let Some(draft) = state.spaces.overview_meta.guided_draft.clone() else {
        state.status_line = String::from(APPLY_GUARD_MSG);
        return;
    };
    let Some((draft_id, validation_id, preview_digest)) = draft.ready_for_apply() else {
        state.status_line = String::from(APPLY_GUARD_MSG);
        return;
    };
    let mut payload = Map::new();
    payload.insert(
        String::from("draft_id"),
        Value::String(draft_id.to_string()),
    );
    payload.insert(
        String::from("template_id"),
        Value::String(draft.template_id.clone()),
    );
    payload.insert(
        String::from("draft_revision"),
        Value::from(draft.expected_revision.as_u64()),
    );
    if let Some(ch) = draft.content_hash {
        payload.insert(String::from("content_hash"), Value::String(ch));
    }
    payload.insert(String::from("validation_id"), Value::String(validation_id));
    payload.insert(
        String::from("preview_digest"),
        Value::String(preview_digest),
    );
    payload.insert(
        String::from("model_policy"),
        Value::String(draft.model_policy),
    );
    let confirm = PendingConfirmation::new(
        OperationName::ApplyGuidedSetup,
        format!("{} ({draft_id})", draft.template_id),
        "Préparer les agrégats locaux de façon idempotente sans StartRun ni probe",
        draft.project_id,
        draft_id,
        draft.expected_revision,
        payload,
    )
    .with_tag("apply_guided_setup");
    state.status_line = confirm.banner_line();
    state.spaces.overview_meta.pending_confirm = Some(confirm);
}

/// Dessine l'espace `Overview` : préserve `overview::draw` en vue Missions tout en affichant
/// l'état daemon / capacité `5/50` / `dead_letter_count` / alertes et `DashboardAndOnboarding`.
pub(crate) fn draw(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let meta = &state.spaces.overview_meta;
    if meta.sub_view == OverviewSubView::DashboardAndOnboarding {
        draw_dashboard(frame, area, state);
        return;
    }
    if area.height >= 26 {
        let split = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(2), Constraint::Min(10)])
            .split(area);
        if let (Some(strip), Some(body)) = (split.first().copied(), split.get(1).copied()) {
            draw_meta_strip(frame, strip, state);
            overview::draw(frame, body, state);
            return;
        }
    }
    overview::draw(frame, area, state);
}

fn draw_meta_strip(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let meta = &state.spaces.overview_meta;
    let caps = &state.capabilities;
    let (badge, badge_style) = status_badge(
        match &state.connection {
            ConnectionBanner::Connected { .. } => SemanticStatus::Ready,
            ConnectionBanner::Connecting => SemanticStatus::Attention,
            ConnectionBanner::Disconnected { .. } => SemanticStatus::Disconnected,
            ConnectionBanner::ResyncRequired { .. } => SemanticStatus::ResyncRequired,
        },
        caps.no_color,
    );
    let daemon_label = meta.daemon_mode.as_deref().unwrap_or("non lu");
    let raw_line1 = format_ui_text(
        &format!(
            " Daemon: {daemon_label} · {} · {} · Goals: {}",
            meta.capacity_summary(),
            meta.alerts_summary(),
            meta.goals.len()
        ),
        caps.ascii_only,
    );
    let line1 = Line::from(vec![Span::styled(badge, badge_style), Span::raw(raw_line1)]);
    let line2 = Line::from(Span::styled(
        fit(
            &format_ui_text(
                "g: Tableau daemon & Q-20 · c: Créer projet · G: Créer goal · p: pause mission · i: détail",
                caps.ascii_only,
            ),
            area.width,
            caps,
        ),
        ovpt_muted_style(caps.no_color),
    ));
    frame.render_widget(Paragraph::new(vec![line1, line2]), area);
}

fn draw_dashboard(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let meta = &state.spaces.overview_meta;
    let caps = &state.capabilities;
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(5),
            Constraint::Min(8),
            Constraint::Length(1),
        ])
        .split(area);
    let (Some(hdr), Some(summary), Some(body), Some(hints)) = (
        rows.first().copied(),
        rows.get(1).copied(),
        rows.get(2).copied(),
        rows.get(3).copied(),
    ) else {
        return;
    };

    draw_space_header_bar(
        frame,
        hdr,
        "Overview",
        "Statut Daemon, Capacité 5/50 & Démarrage guidé Q-20",
        &meta.load_state,
        caps,
    );
    draw_text_panel(
        frame,
        summary,
        " Synthèse Daemon, Goals & Alertes ",
        dashboard_summary_lines(meta),
        false,
        caps,
    );
    draw_dashboard_templates(frame, body, state, meta);
    draw_hints_bar(
        frame,
        hints,
        "n: Créer · e: Éditer · w: Save · t: Valider · p: Aperçu · a: ApplyGuidedSetup · r: Maj · g/Esc: Missions",
        caps,
    );
}

fn dashboard_summary_lines(meta: &OverviewMetaState) -> Vec<Line<'static>> {
    let daemon_label = meta.daemon_mode.as_deref().unwrap_or("non lu");
    let mut lines = vec![
        Line::from(format!(
            "Daemon : {daemon_label} | {} | {} | Goals : {}",
            meta.capacity_summary(),
            meta.alerts_summary(),
            meta.goals.len()
        )),
        Line::from(meta.tracked_command.as_ref().map_or_else(
            || {
                String::from(
                    "Cycle guidé : n Créer -> e/w Éditer -> t Valider -> p Aperçu -> a Apply (sans StartRun)",
                )
            },
            TrackedMutation::status_line,
        )),
    ];
    if let Some(confirm) = &meta.pending_confirm {
        lines.push(Line::from(confirm.banner_line()));
    } else if let Some(err) = meta
        .guided_draft
        .as_ref()
        .and_then(|d| d.last_error.as_deref())
    {
        lines.push(Line::from(format!("[BLOQUE] Brouillon guidé : {err}")));
    }
    if let Some(blocking) = meta.alerts.iter().find(|a| a.blocking) {
        lines.push(Line::from(format!(
            "[BLOQUE] Alerte hors filtre : {} — {}",
            blocking.id, blocking.message
        )));
    }
    lines
}

fn draw_dashboard_templates(
    frame: &mut Frame<'_>,
    body: Rect,
    state: &TuiState,
    meta: &OverviewMetaState,
) {
    let caps = &state.capabilities;
    let template_rows: Vec<String> = meta
        .templates
        .iter()
        .map(|t| {
            let rec = if t.recommended_default {
                "[RECOMMANDE] "
            } else {
                ""
            };
            let prereqs = if t.missing_prerequisites.is_empty() {
                String::from("prérequis OK")
            } else {
                format!("manque: {}", t.missing_prerequisites.join(", "))
            };
            format!("{rec}{} ({}) · {}", t.id, t.model_policy, prereqs)
        })
        .collect();
    let list = SelectableList {
        title: " Catalogue Q-20 (6 gabarits) ",
        rows: &template_rows,
        selected: meta.selected_template,
        focused: true,
        empty_label: "(aucun gabarit)",
    };

    if area_wide_with_inspector(body.width, state.inspector_open) {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(52), Constraint::Percentage(48)])
            .split(body);
        if let (Some(left), Some(right)) = (cols.first().copied(), cols.get(1).copied()) {
            crate::spaces::theme::draw_selectable_list(frame, left, &list, caps);
            draw_text_panel(
                frame,
                right,
                " Brouillon, Validation & Aperçu Q-20 ",
                selected_template_lines(meta),
                false,
                caps,
            );
        }
    } else if (state.inspector_open || meta.guided_draft.is_some()) && body.height >= 9 {
        let top_h = 4.max(body.height / 3);
        let stacked = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(top_h), Constraint::Min(5)])
            .split(body);
        if let (Some(top), Some(bot)) = (stacked.first().copied(), stacked.get(1).copied()) {
            crate::spaces::theme::draw_selectable_list(frame, top, &list, caps);
            draw_text_panel(
                frame,
                bot,
                " Brouillon, Validation & Aperçu Q-20 ",
                selected_template_lines(meta),
                false,
                caps,
            );
        }
    } else if meta.guided_draft.is_some() {
        draw_text_panel(
            frame,
            body,
            " Brouillon, Validation & Aperçu Q-20 ",
            selected_template_lines(meta),
            false,
            caps,
        );
    } else {
        crate::spaces::theme::draw_selectable_list(frame, body, &list, caps);
    }
}

const fn area_wide_with_inspector(width: u16, inspector_open: bool) -> bool {
    width >= 100 && inspector_open
}

fn selected_template_lines(meta: &OverviewMetaState) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if let Some(draft) = &meta.guided_draft {
        let draft_id_lbl = draft
            .draft_id
            .map_or_else(|| String::from("non créé"), |id| id.to_string());
        lines.push(Line::from(format!(
            "Brouillon : {} (rev {}, état: {}{})",
            draft_id_lbl,
            draft.expected_revision.as_u64(),
            draft.draft_state,
            if draft.dirty { ", modifié" } else { "" }
        )));
        lines.push(Line::from(format!(
            "Modèle : {} ({}) · Goal : {}",
            draft.template_id, draft.model_policy, draft.goal
        )));
        lines.push(Line::from(format!(
            "Validation : {} ({})",
            draft.validation_status.as_deref().unwrap_or("absente"),
            draft.validation_id.as_deref().unwrap_or("-")
        )));
        for err in &draft.validation_errors {
            lines.push(Line::from(format!("  [BLOQUE] {err}")));
        }
        if let Some(prev) = &draft.preview {
            lines.push(Line::from(format!(
                "Aperçu ({}, digest {}...) : {}",
                prev.source_mode,
                prev.preview_digest.chars().take(18).collect::<String>(),
                prev.steps.join(" -> ")
            )));
        } else {
            lines.push(Line::from(
                "Aperçu : absent ou invalidé (presser 'p' pour GetSetupPreview)",
            ));
        }
    } else if let Some(tpl) = meta.templates.get(meta.selected_template) {
        lines.push(Line::from(format!("ID : {}", tpl.id)));
        lines.push(Line::from(format!("Titre : {}", tpl.title)));
        lines.push(Line::from(format!(
            "Politique modèle : {}",
            tpl.model_policy
        )));
        lines.push(Line::from(format!(
            "Recommandé profil vierge : {}",
            if tpl.recommended_default {
                "oui"
            } else {
                "non"
            }
        )));
        lines.push(Line::from(
            "Presser 'n' pour créer un brouillon guidé avant validation/aperçu/apply.",
        ));
        if tpl.missing_prerequisites.is_empty() {
            lines.push(Line::from("Prérequis : tous satisfaits"));
        } else {
            lines.push(Line::from(format!(
                "Prérequis manquants : {}",
                tpl.missing_prerequisites.join(", ")
            )));
        }
    } else {
        lines.push(Line::from("Aucun gabarit sélectionné"));
    }
    if !meta.goals.is_empty() {
        lines.push(Line::from(format!("Goals actifs ({}) :", meta.goals.len())));
        for g in meta.goals.iter().take(3) {
            lines.push(Line::from(format!(
                "  • {} [{}] (rev {})",
                g.title,
                g.state,
                g.revision.as_u64()
            )));
        }
    }
    lines
}

/// Lignes complètes de `Overview` en mode lecture linéaire accessible.
pub(crate) fn linear_lines(state: &TuiState) -> Vec<Line<'static>> {
    let mut lines = overview::linear_lines(state);
    let meta = &state.spaces.overview_meta;
    lines.push(Line::from(format!(
        "Daemon : {} | {} | Dead-letters : {}",
        meta.daemon_mode.as_deref().unwrap_or("non lu"),
        meta.capacity_summary(),
        meta.dead_letter_count
    )));
    lines.push(Line::from(meta.alerts_summary()));
    for alert in &meta.alerts {
        lines.push(Line::from(format!(
            "Alerte [{}]{} : {}",
            alert.severity,
            if alert.blocking { " [BLOQUE]" } else { "" },
            alert.message
        )));
    }
    if !meta.goals.is_empty() {
        lines.push(Line::from(format!("Goals ({}) :", meta.goals.len())));
        for goal in &meta.goals {
            lines.push(Line::from(format!(
                "  {} [{}] ({}) rev {}",
                goal.title,
                goal.state,
                goal.completion_policy,
                goal.revision.as_u64()
            )));
        }
    }
    lines.push(Line::from(format!(
        "Catalogue Q-20 ({} gabarits) :",
        meta.templates.len()
    )));
    for (idx, tpl) in meta.templates.iter().enumerate() {
        let mark = if idx == meta.selected_template {
            "> "
        } else {
            "  "
        };
        lines.push(Line::from(format!(
            "{mark}{} ({}) — {}",
            tpl.id, tpl.model_policy, tpl.title
        )));
    }
    if let Some(draft) = &meta.guided_draft {
        lines.push(Line::from(format!(
            "Brouillon guidé : {} (rev {}, état {}) — {}",
            draft
                .draft_id
                .map_or_else(|| String::from("non créé"), |id| id.to_string()),
            draft.expected_revision.as_u64(),
            draft.draft_state,
            draft.goal
        )));
        lines.push(Line::from(format!(
            "Validation : {} ({}) | Preview : {}",
            draft.validation_status.as_deref().unwrap_or("absente"),
            draft.validation_id.as_deref().unwrap_or("-"),
            draft.preview_digest.as_deref().unwrap_or("absent")
        )));
        if let Some(prev) = &draft.preview {
            lines.push(Line::from(format!(
                "Plan aperçu ({}) : {}",
                prev.source_mode,
                prev.steps.join(" -> ")
            )));
        }
    }
    if let Some(confirm) = &meta.pending_confirm {
        lines.push(Line::from(confirm.banner_line()));
    }
    if let Some(tracked) = &meta.tracked_command {
        lines.push(Line::from(tracked.status_line()));
    }
    lines
}

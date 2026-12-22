// SPDX-License-Identifier: Apache-2.0
//! Volet complémentaire de l'espace `Overview` (`PAR-OVERVIEW-01..05`, `PAR-ONBOARDING-01`) :
//! statut du daemon, capacité globale d'admission (`5/50`), `dead_letter_count`, tâches et
//! approbations en attente, alertes actives (y compris hors filtre), goals (`ListGoals`), état de
//! connexion / resynchronisation et cycle complet de démarrage guidé `Q-20`
//! (`Create -> Edit/Save -> Validate -> Preview -> Apply`).
//!
//! Préserve intégralement `spaces/overview.rs` pour `Projects`/`Missions` et le suivi de `PauseMission`.

use std::collections::{BTreeMap, BTreeSet};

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
use crate::spaces::automations::{Q20_CATALOG, default_q20_templates, parse_guided_templates};
use crate::spaces::command_form::CommandFormState;
use crate::spaces::overview::CommandOutcome;
use crate::spaces::theme::{
    ConfirmStep, PendingConfirmation, SelectableList, SemanticStatus, SpaceLoadState,
    TrackedMutation, ascii_fold_opt, draw_hints_bar, draw_space_header_bar, draw_text_panel,
    format_ipc_error, ovpt_muted_style, request_query, status_badge, step_confirmation,
    step_list_vim_navigation,
};
use crate::spaces::{KeyFlow, Transport, fit, overview};
use crate::state::{ConnectionBanner, TuiState};

const APPLY_GUARD_MSG: &str =
    "Valider puis prévisualiser avant d'appliquer (t: Valider · p: Aperçu)";

/// Sous-vue active dans l'espace `Overview`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OverviewSubView {
    /// Vue historique Projets & Missions (`spaces/overview.rs`).
    #[default]
    Missions,
    /// Tableau de bord Daemon, capacité `5/50`, alertes et démarrage guidé `Q-20`.
    DashboardAndOnboarding,
}

/// Zone sélectionnable focalisée dans `DashboardAndOnboarding`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GuidedDraftFocus {
    /// Catalogue des 6 gabarits `Q-20`.
    #[default]
    Templates,
    /// Liste des brouillons enregistrés retournés par `GetOverview`.
    SavedDrafts,
}

/// Résumé d'un brouillon `Q-20` sauvegardé issu de `GetOverview.guided_setup_drafts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedGuidedDraftSummary {
    /// Identifiant unique du brouillon.
    pub draft_id: Uuid,
    /// Nom lisible du brouillon.
    pub name: String,
    /// Projet cible éventuel.
    pub project_id: Option<ProjectId>,
    /// Gabarit versionné utilisé (`template.reconcile-csv@1`, etc.).
    pub template_version_id: String,
    /// État courant (`draft`, `applied`, etc.).
    pub state: String,
    /// Révision serveur du brouillon.
    pub revision: Revision,
    /// Horodatage de sauvegarde en millisecondes UTC.
    pub saved_at_ms: i64,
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

/// Base serveur capturée lors du chargement d'un brouillon pour fusion sans perte CAS (`TUI-001`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GuidedDraftSnapshot {
    name: String,
    goal: String,
    completion_criteria: Vec<String>,
    sources: Vec<String>,
    parameters: Option<Map<String, Value>>,
    model_policy: String,
    provider_profile_ref: Option<String>,
    budget_micros: Option<u64>,
    policy_refs: Vec<String>,
}

impl GuidedDraftSnapshot {
    fn from_draft(d: &GuidedSetupDraftState) -> Self {
        Self {
            name: d.name.clone(),
            goal: d.goal.clone(),
            completion_criteria: d.completion_criteria.clone(),
            sources: d.sources.clone(),
            parameters: d.parameters.clone(),
            model_policy: d.model_policy.clone(),
            provider_profile_ref: d.provider_profile_ref.clone(),
            budget_micros: d.budget_micros,
            policy_refs: d.policy_refs.clone(),
        }
    }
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
    /// Paramètres structurés éventuels du template.
    pub parameters: Option<Map<String, Value>>,
    /// Mode d'exécution guidé (`forbidden`, `supervised`, `dev_workflow`).
    pub mode: String,
    /// Politique modèle (`forbidden` ou `allowed_bounded`).
    pub model_policy: String,
    /// Profil fournisseur référencé lorsque le modèle est autorisé.
    pub provider_profile_ref: Option<String>,
    /// Plafond de budget éventuel en micro-dollars.
    pub budget_micros: Option<u64>,
    /// Références de politiques associées.
    pub policy_refs: Vec<String>,
    /// Empreinte CAS courante lue via `GetGuidedSetupDraft`.
    pub content_hash: Option<String>,
    /// État serveur (`uncreated`, `draft`, `applied`).
    pub draft_state: String,
    /// Indique une édition locale non encore sauvegardée par `SaveGuidedSetupDraft`.
    pub dirty: bool,
    /// Champs précisément modifiés localement depuis le dernier chargement serveur (`TUI-001`).
    pub dirty_fields: BTreeSet<&'static str>,
    /// Champs modifiés à la fois localement et sur le serveur lors d'une fusion CAS (`TUI-001`).
    pub conflicting_fields: Vec<&'static str>,
    /// Indique qu'une relecture `GetGuidedSetupDraft` post-conflit CAS est attendue avant tout Save (`TUI-001`).
    pub awaiting_conflict_reload: bool,
    /// Cliché de base serveur avant édition locale (`TUI-001`).
    pub(crate) base_snapshot: Option<Box<GuidedDraftSnapshot>>,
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
    /// Empreinte d'aperçu signalée par `GetGuidedSetupDraft.preview_hash`.
    pub server_preview_hash: Option<String>,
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
        let mut st = Self {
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
            parameters: None,
            mode: tpl.mode.clone(),
            model_policy: tpl.model_policy.clone(),
            provider_profile_ref: None,
            budget_micros: None,
            policy_refs: Vec::new(),
            content_hash: None,
            draft_state: String::from("uncreated"),
            dirty: false,
            dirty_fields: BTreeSet::new(),
            conflicting_fields: Vec::new(),
            awaiting_conflict_reload: false,
            base_snapshot: None,
            validation_id: None,
            validation_status: None,
            validation_errors: Vec::new(),
            missing_prerequisites: tpl.missing_prerequisites.clone(),
            preview_digest: None,
            server_preview_hash: None,
            preview: None,
            last_error: None,
        };
        st.capture_base_snapshot();
        st
    }

    /// Capture l'état courant comme nouvelle base de comparaison CAS (`TUI-001`).
    pub fn capture_base_snapshot(&mut self) {
        self.base_snapshot = Some(Box::new(GuidedDraftSnapshot::from_draft(self)));
    }

    /// Invalide `validation_id` et `preview_digest` après toute édition ou refus périmé.
    pub fn invalidate_verification(&mut self) {
        self.validation_id = None;
        self.validation_status = None;
        self.validation_errors.clear();
        self.preview_digest = None;
        self.server_preview_hash = None;
        self.preview = None;
    }

    /// Applique une édition locale sur les 5 champs historiques et invalide validation/aperçu.
    pub fn mark_edited(
        &mut self,
        name: &str,
        goal: &str,
        completion_criteria: Vec<String>,
        sources: Vec<String>,
        model_policy: &str,
    ) {
        let params = self.parameters.clone();
        let pref = self.provider_profile_ref.clone();
        let budget = self.budget_micros;
        let pols = self.policy_refs.clone();
        self.mark_edited_cas(
            name,
            goal,
            completion_criteria,
            sources,
            params,
            model_policy,
            pref,
            budget,
            pols,
        );
    }

    /// Applique une édition locale complète des 9 champs éditables CAS (`TUI-001`, `TUI-003`).
    #[expect(
        clippy::too_many_arguments,
        reason = "Met à jour atomiquement les 9 champs CAS éditables de Q-20 et leur suivi dirty"
    )]
    pub fn mark_edited_cas(
        &mut self,
        name: &str,
        goal: &str,
        completion_criteria: Vec<String>,
        sources: Vec<String>,
        parameters: Option<Map<String, Value>>,
        model_policy: &str,
        provider_profile_ref: Option<String>,
        budget_micros: Option<u64>,
        policy_refs: Vec<String>,
    ) {
        if self.base_snapshot.is_none() {
            self.capture_base_snapshot();
        }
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
        self.parameters = parameters;
        self.model_policy = sanitize_single_line(model_policy);
        self.mode = if self.model_policy == "forbidden" {
            String::from("forbidden")
        } else {
            String::from("supervised")
        };
        self.provider_profile_ref = provider_profile_ref
            .map(|p| sanitize_single_line(&p))
            .filter(|p| !p.is_empty());
        self.budget_micros = budget_micros;
        self.policy_refs = policy_refs
            .into_iter()
            .map(|p| sanitize_single_line(&p))
            .filter(|p| !p.is_empty())
            .collect();

        if let Some(base) = &self.base_snapshot {
            let mut next_dirty = BTreeSet::new();
            if self.name != base.name {
                next_dirty.insert("name");
            }
            if self.goal != base.goal {
                next_dirty.insert("goal");
            }
            if self.completion_criteria != base.completion_criteria {
                next_dirty.insert("completion_criteria");
            }
            if self.sources != base.sources {
                next_dirty.insert("sources");
            }
            if self.parameters != base.parameters {
                next_dirty.insert("parameters");
            }
            if self.model_policy != base.model_policy {
                next_dirty.insert("model_policy");
            }
            if self.provider_profile_ref != base.provider_profile_ref {
                next_dirty.insert("provider_profile_ref");
            }
            if self.budget_micros != base.budget_micros {
                next_dirty.insert("budget_micros");
            }
            if self.policy_refs != base.policy_refs {
                next_dirty.insert("policy_refs");
            }
            self.dirty_fields.extend(next_dirty);
        }
        self.dirty = true;
        self.last_error = None;
        self.invalidate_verification();
    }

    /// Retourne `(draft_id, validation_id, preview_digest)` si le brouillon est prêt pour Apply.
    #[must_use]
    pub fn ready_for_apply(&self) -> Option<(Uuid, String, String)> {
        if self.dirty || self.draft_state == "applied" {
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

/// Retourne l'étape Q-20 courante (`1..=5`), le libellé d'action utilisateur français et le sous-titre.
pub(crate) fn guided_step_info(
    draft: Option<&GuidedSetupDraftState>,
) -> (u8, &'static str, &'static str) {
    let Some(draft) = draft else {
        return (
            1,
            "Préparer une automatisation ('n': Créer)",
            "Rapprocher deux fichiers CSV · choisir un gabarit puis 'n'",
        );
    };
    if draft.draft_id.is_none() || draft.draft_state == "uncreated" {
        return (
            1,
            "Préparer une automatisation ('n': Créer)",
            "Confirmer la création du brouillon ('n')",
        );
    }
    if draft.draft_state == "applied" {
        return (
            5,
            "Préparation appliquée · Le run restera à démarrer",
            "Agrégats préparés sans StartRun ni probe",
        );
    }
    if draft.dirty {
        return (
            2,
            "Enregistrer les modifications ('w')",
            "Des modifications locales attendent d'être enregistrées ('w')",
        );
    }
    if draft.validation_status.as_deref() != Some("valid") {
        return (
            3,
            "Valider le brouillon ('t')",
            "Contrôler les prérequis et contrats ('t')",
        );
    }
    if draft.preview_digest.is_none() || draft.preview.is_none() {
        return (
            4,
            "Prévisualiser le plan ('p')",
            "Calculer l'aperçu sans effet externe ni modèle ('p')",
        );
    }
    (
        5,
        "Appliquer la préparation ('a') · Le run restera à démarrer",
        "Validation et aperçu prêts · confirmer l'application ('a')",
    )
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
    /// Révision courante du daemon lue via `GetStateSnapshot` / `GetDaemonStatus` (`A05-019`).
    pub daemon_revision: Revision,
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
    /// Indique qu'une réponse `GetOverview` a déjà été reçue pour lister `saved_drafts` (`TUI-002`).
    pub overview_loaded: bool,
    /// Alertes lues depuis `ListAlerts`.
    pub alerts: Vec<AlertSummary>,
    /// Goals lus depuis `ListGoals`.
    pub goals: Vec<GoalSummary>,
    /// Références de définition des goals lues depuis `ListGoals`, indexées par `goal_id`.
    pub goal_definitions: BTreeMap<String, String>,
    /// Sélection dans `goals`.
    pub selected_goal: usize,
    /// Gabarits `Q-20` (`ListGuidedTemplates` ou socle partagé).
    pub templates: Vec<GuidedTemplateEntry>,
    /// Index du template `Q-20` sélectionné.
    pub selected_template: usize,
    /// Zone sélectionnée dans `DashboardAndOnboarding` (gabarits vs brouillons sauvegardés).
    pub draft_focus: GuidedDraftFocus,
    /// Brouillons sauvegardés listés dans `GetOverview.guided_setup_drafts`.
    pub saved_drafts: Vec<SavedGuidedDraftSummary>,
    /// Index du brouillon sauvegardé sélectionné pour reprise.
    pub selected_saved_draft: usize,
    /// Cache de session des brouillons édités/validés indexés par `draft_id`.
    pub draft_cache: BTreeMap<Uuid, GuidedSetupDraftState>,
    /// Projection serveur plus récente reçue pendant une édition locale `dirty`.
    pub server_draft_conflict: Option<GuidedSetupDraftState>,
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
            daemon_revision: Revision::INITIAL,
            active_slots: 0,
            effective_limit: 5,
            requested_limit: None,
            control_reserve: 1,
            dead_letter_count: 0,
            pending_tasks: 0,
            pending_approvals: 0,
            capacity_loaded: false,
            overview_loaded: false,
            alerts: Vec::new(),
            goals: Vec::new(),
            goal_definitions: BTreeMap::new(),
            selected_goal: 0,
            templates: default_q20_templates(),
            selected_template: 0,
            draft_focus: GuidedDraftFocus::Templates,
            saved_drafts: Vec::new(),
            selected_saved_draft: 0,
            draft_cache: BTreeMap::new(),
            server_draft_conflict: None,
            guided_draft: None,
            pending_confirm: None,
            tracked_command: None,
        }
    }
}

impl OverviewMetaState {
    /// Synchronise le brouillon courant dans le cache de session lorsqu'il possède un `draft_id`.
    pub(crate) fn sync_guided_draft_cache(&mut self) {
        if let Some(draft) = &self.guided_draft
            && let Some(did) = draft.draft_id
        {
            self.draft_cache.insert(did, draft.clone());
        }
    }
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
                if state.live_auto_fetch && !state.spaces.overview_meta.overview_loaded {
                    let project_id = state.spaces.overview.selected_project;
                    let _ = request_query(
                        transport,
                        OperationName::GetOverview,
                        project_id,
                        Map::new(),
                    );
                    let _ = request_query(
                        transport,
                        OperationName::ListGuidedTemplates,
                        None,
                        Map::new(),
                    );
                }
                state.status_line = ascii_fold_opt(
                    state.capabilities.ascii_only,
                    "Overview : tableau de bord daemon & démarrage guidé Q-20",
                );
                KeyFlow::Handled
            }
            (OverviewSubView::Missions, _) => {
                overview::handle_navigation_key(state, key, transport)
            }
            (OverviewSubView::DashboardAndOnboarding, _) if plain => {
                handle_dashboard_key(state, key.code, transport)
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
                self.overview_loaded = false;
                self.load_state.mark_disconnected(reason);
                None
            }
            BackendUpdate::QueryAnswered {
                operation, result, ..
            } => self.project_query(*operation, result, transport),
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
                        if *operation == OperationName::GetGuidedSetupDraft {
                            draft.awaiting_conflict_reload = false;
                        } else if matches!(
                            error.code,
                            ErrorCode::RevisionConflict | ErrorCode::StaleFence
                        ) || error.current_revision.is_none()
                        {
                            if draft.dirty {
                                draft.awaiting_conflict_reload = true;
                            }
                            if let Some(did) = draft.draft_id {
                                request_guided_draft_read(transport, draft.project_id, did);
                            }
                        }
                        if let Some(rev) = error.current_revision {
                            draft.expected_revision = rev;
                        }
                        if *operation == OperationName::GetGuidedSetupValidation
                            || matches!(
                                error.code,
                                ErrorCode::RevisionConflict | ErrorCode::StaleFence
                            )
                        {
                            draft.invalidate_verification();
                        } else if *operation == OperationName::GetSetupPreview {
                            draft.preview_digest = None;
                            draft.server_preview_hash = None;
                            draft.preview = None;
                        }
                        draft.last_error = Some(format!(
                            "{msg} — Revalider ('t') / Recalculer l'aperçu ('p')"
                        ));
                    }
                    self.sync_guided_draft_cache();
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
                self.sync_guided_draft_cache();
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
                let out = apply_blocked_guided_receipt(
                    self.guided_draft.as_mut(),
                    &tracked.operation,
                    receipt,
                    &status_line,
                    transport,
                );
                self.sync_guided_draft_cache();
                return Some(out);
            }
            CommandOutcome::OutcomeUnknown { reason } => {
                let out = apply_unknown_guided_outcome(
                    self.guided_draft.as_mut(),
                    &tracked.operation,
                    reason,
                    &status_line,
                );
                self.sync_guided_draft_cache();
                return Some(out);
            }
            CommandOutcome::Refused(error) => {
                let out = apply_refused_guided_command(
                    self.guided_draft.as_mut(),
                    &tracked.operation,
                    error,
                    status_line,
                    transport,
                );
                self.sync_guided_draft_cache();
                return Some(out);
            }
            _ => {}
        }
        Some(status_line)
    }

    fn project_query(
        &mut self,
        operation: OperationName,
        result: &Value,
        transport: Transport<'_>,
    ) -> Option<String> {
        match operation {
            OperationName::GetDaemonStatus | OperationName::GetHealth => {
                self.project_overview_status(result);
            }
            OperationName::GetOverview => {
                self.overview_loaded = true;
                self.project_overview_status(result);
            }
            OperationName::GetStateSnapshot => {
                if let Some(daemon) = result.get("daemon") {
                    if let Some(mode) = daemon.get("mode").and_then(Value::as_str) {
                        self.daemon_mode = Some(sanitize_single_line(mode));
                    }
                    if let Some(rev) = daemon.get("revision").and_then(Value::as_u64) {
                        self.daemon_revision = Revision::new(rev);
                    }
                }
                self.load_state = SpaceLoadState::Ready;
            }
            OperationName::ListAlerts => self.project_alerts(result),
            OperationName::ListGoals => self.project_goals(result),
            OperationName::ListGuidedTemplates => {
                if let Some(parsed) = parse_guided_templates(result) {
                    let prev_id = self
                        .templates
                        .get(self.selected_template)
                        .map(|t| t.id.clone());
                    self.templates = parsed;
                    self.selected_template = prev_id
                        .and_then(|id| self.templates.iter().position(|t| t.id == id))
                        .unwrap_or(0);
                    self.load_state = SpaceLoadState::Ready;
                }
            }
            OperationName::GetGuidedSetupDraft => self.project_guided_draft(result, transport),
            OperationName::GetGuidedSetupValidation => {
                self.project_guided_validation(result, transport);
            }
            OperationName::GetSetupPreview => self.project_setup_preview(result),
            _ => {}
        }
        None
    }

    fn project_overview_status(&mut self, result: &Value) {
        if let Some(mode) = result.get("mode").and_then(Value::as_str) {
            self.daemon_mode = Some(sanitize_single_line(mode));
        }
        if let Some(rev) = result
            .get("revision")
            .or_else(|| result.pointer("/daemon/revision"))
            .and_then(Value::as_u64)
        {
            self.daemon_revision = Revision::new(rev);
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
        // Forme réelle de GetOverviewResponse : champs top-level active_slots, configured_limit, tasks, alerts, guided_setup_drafts.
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
        if let Some(arr) = result.get("guided_setup_drafts").and_then(Value::as_array) {
            self.overview_loaded = true;
            self.project_guided_saved_drafts(arr);
        }
        if let Some(approvals) = result.get("pending_approvals").and_then(Value::as_u64) {
            self.pending_approvals = usize::try_from(approvals).unwrap_or(usize::MAX);
        }
        self.load_state = SpaceLoadState::Ready;
    }

    fn project_guided_saved_drafts(&mut self, arr: &[Value]) {
        let active_id = self
            .guided_draft
            .as_ref()
            .and_then(|d| d.draft_id)
            .or_else(|| {
                self.saved_drafts
                    .get(self.selected_saved_draft)
                    .map(|d| d.draft_id)
            });
        self.saved_drafts = arr
            .iter()
            .filter_map(|item| {
                let draft_id = item
                    .get("draft_id")
                    .and_then(Value::as_str)?
                    .parse::<Uuid>()
                    .ok()?;
                let name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .map_or_else(|| String::from("Brouillon guidé"), sanitize_single_line);
                let project_id = item
                    .get("project_id")
                    .and_then(Value::as_str)
                    .and_then(|s| s.parse::<Uuid>().ok())
                    .map(ProjectId::from_uuid);
                let template_version_id = item
                    .get("template_version_id")
                    .and_then(Value::as_str)
                    .map_or_else(
                        || String::from("template.reconcile-csv@1"),
                        sanitize_single_line,
                    );
                let state = item
                    .get("state")
                    .and_then(Value::as_str)
                    .map_or_else(|| String::from("draft"), sanitize_single_line);
                let revision =
                    Revision::new(item.get("revision").and_then(Value::as_u64).unwrap_or(1));
                let saved_at_ms = item.get("saved_at_ms").and_then(Value::as_i64).unwrap_or(0);
                Some(SavedGuidedDraftSummary {
                    draft_id,
                    name,
                    project_id,
                    template_version_id,
                    state,
                    revision,
                    saved_at_ms,
                })
            })
            .collect();
        self.selected_saved_draft = active_id
            .and_then(|id| self.saved_drafts.iter().position(|d| d.draft_id == id))
            .unwrap_or(0);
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
        let prev_goal_id = self
            .goals
            .get(self.selected_goal)
            .map(|g| g.goal_id.clone());
        let mut parsed_goals = Vec::with_capacity(arr.len());
        for item in arr {
            let Some(goal_id) = item.get("goal_id").and_then(Value::as_str) else {
                continue;
            };
            let clean_id = sanitize_single_line(goal_id);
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
            if let Some(dref) = item.get("definition_ref").and_then(Value::as_str) {
                self.goal_definitions
                    .insert(clean_id.clone(), sanitize_single_line(dref));
            }
            parsed_goals.push(GoalSummary {
                goal_id: clean_id,
                project_id,
                title: sanitize_single_line(title),
                state: sanitize_single_line(state),
                completion_policy: sanitize_single_line(policy),
                revision: Revision::new(rev),
            });
        }
        self.goals = parsed_goals;
        self.selected_goal = prev_goal_id
            .and_then(|id| self.goals.iter().position(|g| g.goal_id == id))
            .unwrap_or(0);
        self.load_state = SpaceLoadState::Ready;
    }

    fn build_template_fallback(&self, template_id: &str) -> GuidedSetupDraftState {
        let tpl = self
            .templates
            .iter()
            .find(|t| t.id == template_id)
            .cloned()
            .unwrap_or_else(|| GuidedTemplateEntry {
                id: template_id.to_owned(),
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
    }

    fn project_guided_draft(&mut self, result: &Value, transport: Transport<'_>) {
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
            .or_else(|| result.get("template_id").and_then(Value::as_str))
            .unwrap_or("template.reconcile-csv")
            .to_owned();

        let local_match = self
            .guided_draft
            .as_ref()
            .filter(|d| d.draft_id == Some(did));
        let local_dirty = local_match.is_some_and(|d| d.dirty);
        let awaiting_reload = local_match.is_some_and(|d| d.awaiting_conflict_reload);

        let mut server_draft = local_match
            .filter(|d| !d.dirty)
            .cloned()
            .or_else(|| self.draft_cache.get(&did).filter(|c| !c.dirty).cloned())
            .unwrap_or_else(|| self.build_template_fallback(&template_id));

        let prev_content_hash = server_draft.content_hash.clone();
        let prev_revision = server_draft.expected_revision;
        server_draft.draft_id = Some(did);
        server_draft.template_id = template_id;
        merge_guided_draft_fields(&mut server_draft, result, template_ver);

        let validation_receipt_id = result
            .get("validation_receipt_id")
            .and_then(Value::as_str)
            .map(sanitize_single_line)
            .filter(|s| !s.is_empty());
        let server_preview_hash = result
            .get("preview_hash")
            .and_then(Value::as_str)
            .map(sanitize_single_line)
            .filter(|s| !s.is_empty());
        let content_changed = prev_content_hash
            .as_deref()
            .zip(server_draft.content_hash.as_deref())
            .is_some_and(|(a, b)| a != b);
        let explicitly_unvalidated = result
            .get("validation_receipt_id")
            .is_some_and(Value::is_null)
            && prev_revision != server_draft.expected_revision;
        if content_changed || explicitly_unvalidated {
            server_draft.invalidate_verification();
        }
        server_draft
            .server_preview_hash
            .clone_from(&server_preview_hash);
        if let Some(ref prev_dig) = server_draft.preview_digest
            && server_preview_hash.as_deref() != Some(prev_dig.as_str())
            && result.get("preview_hash").is_some()
        {
            server_draft.preview_digest = None;
            server_draft.preview = None;
        }
        server_draft.dirty = false;
        server_draft.dirty_fields.clear();
        server_draft.conflicting_fields.clear();
        server_draft.awaiting_conflict_reload = false;
        server_draft.capture_base_snapshot();

        if awaiting_reload && let Some(local) = self.guided_draft.as_mut() {
            merge_cas_post_conflict(local, &server_draft);
            self.server_draft_conflict = Some(server_draft);
            self.sync_guided_draft_cache();
        } else if local_dirty {
            self.server_draft_conflict = Some(server_draft);
        } else {
            let needs_validation_read =
                validation_receipt_id.is_some() && server_draft.validation_id.is_none();
            let draft_proj = server_draft.project_id;
            let draft_rev = server_draft.expected_revision;
            self.server_draft_conflict = None;
            self.draft_cache.insert(did, server_draft.clone());
            self.guided_draft = Some(server_draft);
            if needs_validation_read {
                request_guided_validation_read(transport, draft_proj, did, draft_rev);
            }
        }
        self.load_state = SpaceLoadState::Ready;
    }

    fn project_guided_validation(&mut self, result: &Value, transport: Transport<'_>) {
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
        // Important : `GetGuidedSetupValidation` ne crée JAMAIS un `preview` à lui seul ;
        // on ne conserve un aperçu existant que si son digest coïncide toujours, et on ne
        // consomme `server_preview_hash` que lors d'une reprise froide (`GetGuidedSetupDraft`).
        let resume_preview_hash = draft.server_preview_hash.take();
        let resp_preview_dig = result
            .get("preview_digest")
            .and_then(Value::as_str)
            .map(sanitize_single_line);
        let preview_matches = draft.preview.as_ref().is_some_and(|p| {
            resp_preview_dig
                .as_deref()
                .or(resume_preview_hash.as_deref())
                .is_some_and(|expected| expected == p.preview_digest)
        });
        if preview_matches {
            draft.preview_digest = draft.preview.as_ref().map(|p| p.preview_digest.clone());
            draft.server_preview_hash = draft.preview_digest.clone();
        } else {
            draft.preview_digest = None;
            draft.preview = None;
        }
        if status.as_deref() == Some("valid") {
            draft.last_error = None;
            if draft.preview.is_none()
                && resume_preview_hash.is_some()
                && let Some(did) = draft.draft_id
            {
                let mut q = Map::new();
                q.insert(String::from("draft_id"), Value::String(did.to_string()));
                q.insert(
                    String::from("template_id"),
                    Value::String(draft.template_id.clone()),
                );
                q.insert(
                    String::from("draft_revision"),
                    Value::from(draft.expected_revision.as_u64()),
                );
                let _ = request_query(
                    transport,
                    OperationName::GetSetupPreview,
                    draft.project_id,
                    q,
                );
            }
        } else {
            draft.last_error = Some(format!(
                "Validation {} — corriger puis re-valider ('t') et prévisualiser ('p')",
                status.as_deref().unwrap_or("incomplète")
            ));
        }
        self.sync_guided_draft_cache();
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
        draft.server_preview_hash = Some(clean_digest.clone());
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
        self.sync_guided_draft_cache();
        self.load_state = SpaceLoadState::Ready;
    }
}

fn merge_cas_post_conflict(local: &mut GuidedSetupDraftState, server: &GuidedSetupDraftState) {
    let base = local.base_snapshot.as_deref();
    let mut conflicts = Vec::new();

    if !local.dirty_fields.contains("name") {
        local.name.clone_from(&server.name);
    } else if base.is_some_and(|b| b.name != server.name) && server.name != local.name {
        conflicts.push("name");
    }

    if !local.dirty_fields.contains("goal") {
        local.goal.clone_from(&server.goal);
    } else if base.is_some_and(|b| b.goal != server.goal) && server.goal != local.goal {
        conflicts.push("goal");
    }

    if !local.dirty_fields.contains("completion_criteria") {
        local
            .completion_criteria
            .clone_from(&server.completion_criteria);
    } else if base.is_some_and(|b| b.completion_criteria != server.completion_criteria)
        && server.completion_criteria != local.completion_criteria
    {
        conflicts.push("completion_criteria");
    }

    if !local.dirty_fields.contains("sources") {
        local.sources.clone_from(&server.sources);
    } else if base.is_some_and(|b| b.sources != server.sources) && server.sources != local.sources {
        conflicts.push("sources");
    }

    if !local.dirty_fields.contains("parameters") {
        local.parameters.clone_from(&server.parameters);
    } else if base.is_some_and(|b| b.parameters != server.parameters)
        && server.parameters != local.parameters
    {
        conflicts.push("parameters");
    }

    if !local.dirty_fields.contains("model_policy") {
        local.model_policy.clone_from(&server.model_policy);
        local.mode.clone_from(&server.mode);
    } else if base.is_some_and(|b| b.model_policy != server.model_policy)
        && server.model_policy != local.model_policy
    {
        conflicts.push("model_policy");
    }

    if !local.dirty_fields.contains("provider_profile_ref") {
        local
            .provider_profile_ref
            .clone_from(&server.provider_profile_ref);
    } else if base.is_some_and(|b| b.provider_profile_ref != server.provider_profile_ref)
        && server.provider_profile_ref != local.provider_profile_ref
    {
        conflicts.push("provider_profile_ref");
    }

    if !local.dirty_fields.contains("budget_micros") {
        local.budget_micros = server.budget_micros;
    } else if base.is_some_and(|b| b.budget_micros != server.budget_micros)
        && server.budget_micros != local.budget_micros
    {
        conflicts.push("budget_micros");
    }

    if !local.dirty_fields.contains("policy_refs") {
        local.policy_refs.clone_from(&server.policy_refs);
    } else if base.is_some_and(|b| b.policy_refs != server.policy_refs)
        && server.policy_refs != local.policy_refs
    {
        conflicts.push("policy_refs");
    }

    local.expected_revision = server.expected_revision;
    local.content_hash.clone_from(&server.content_hash);
    local.draft_state.clone_from(&server.draft_state);
    local
        .template_version_id
        .clone_from(&server.template_version_id);
    if local.project_id.is_none() {
        local.project_id = server.project_id;
    }
    local.base_snapshot.clone_from(&server.base_snapshot);
    local.conflicting_fields = conflicts;
    local.awaiting_conflict_reload = false;
    local.dirty = !local.dirty_fields.is_empty();
    local.invalidate_verification();
    if !local.conflicting_fields.is_empty() {
        local.last_error = Some(format!(
            "Conflit CAS rev {} ({}) — 'w': enregistrer fusion · 'u': recharger serveur",
            server.expected_revision.as_u64(),
            local.conflicting_fields.join(", ")
        ));
    } else if local.dirty {
        local.last_error = Some(format!(
            "Fusion serveur rev {} prête — pressez 'w' pour enregistrer vos modifications",
            server.expected_revision.as_u64()
        ));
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
        draft.dirty_fields.clear();
        draft.conflicting_fields.clear();
        draft.awaiting_conflict_reload = false;
        draft.capture_base_snapshot();
        request_guided_draft_read(transport, proj, did);
    } else if op == OperationName::SaveGuidedSetupDraft.as_str() {
        draft.dirty = false;
        draft.dirty_fields.clear();
        draft.conflicting_fields.clear();
        draft.awaiting_conflict_reload = false;
        draft.capture_base_snapshot();
        draft.invalidate_verification();
        request_guided_draft_read(transport, proj, did);
    } else if op == OperationName::ValidateGuidedSetup.as_str() {
        draft.preview_digest = None;
        draft.server_preview_hash = None;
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
    transport: Transport<'_>,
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
    } else if let Some(did) = draft.draft_id {
        request_guided_draft_read(transport, draft.project_id, did);
    }
    if op == OperationName::ValidateGuidedSetup.as_str()
        || op == OperationName::ApplyGuidedSetup.as_str()
    {
        draft.invalidate_verification();
        draft.last_error = Some(format!(
            "{status_line} — Revalider ('t') / Recalculer l'aperçu ('p') · Valider puis prévisualiser avant d'appliquer"
        ));
        return format!(
            "{op} : {status_line} — Revalider ('t') / Recalculer l'aperçu ('p') · Valider puis prévisualiser avant d'appliquer"
        );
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
            "Issue inconnue ({reason}) — Revalider ('t') / Recalculer l'aperçu ('p') · Valider puis prévisualiser avant d'appliquer"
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
    transport: Transport<'_>,
) -> String {
    let err_msg = format_ipc_error(error);
    let Some(draft) = draft else {
        return status_line;
    };
    let is_cas_conflict = matches!(
        error.code,
        ErrorCode::RevisionConflict | ErrorCode::StaleFence
    );
    if let Some(rev) = error.current_revision {
        draft.expected_revision = rev;
    }
    if (is_cas_conflict || error.current_revision.is_none())
        && let Some(did) = draft.draft_id
    {
        if is_cas_conflict && draft.dirty {
            draft.awaiting_conflict_reload = true;
            draft.conflicting_fields.clear();
        }
        request_guided_draft_read(transport, draft.project_id, did);
    }
    let stale_validation = matches!(
        error.reason_code,
        Some(ReasonCode::ValidationMissing | ReasonCode::AppliedDraftConflict)
    ) || is_cas_conflict
        || op == OperationName::ValidateGuidedSetup.as_str()
        || op == OperationName::ApplyGuidedSetup.as_str();
    if stale_validation {
        draft.invalidate_verification();
    }
    draft.last_error = Some(format!(
        "{err_msg} — Revalider ('t') / Recalculer l'aperçu ('p')"
    ));
    if stale_validation {
        format!(
            "{op} : {err_msg} — Revalider ('t') / Recalculer l'aperçu ('p') · Valider puis prévisualiser avant d'appliquer"
        )
    } else {
        status_line
    }
}

pub(crate) fn request_guided_draft_read(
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

fn request_guided_validation_read(
    transport: Transport<'_>,
    project_id: Option<ProjectId>,
    draft_id: Uuid,
    draft_revision: Revision,
) {
    let mut payload = Map::new();
    payload.insert(
        String::from("draft_id"),
        Value::String(draft_id.to_string()),
    );
    payload.insert(
        String::from("draft_revision"),
        Value::from(draft_revision.as_u64()),
    );
    let _ = request_query(
        transport,
        OperationName::GetGuidedSetupValidation,
        project_id,
        payload,
    );
}

fn merge_guided_draft_fields(
    server_draft: &mut GuidedSetupDraftState,
    result: &Value,
    template_ver: Option<String>,
) {
    if let Some(name) = result.get("name").and_then(Value::as_str) {
        server_draft.name = sanitize_single_line(name);
    }
    if let Some(goal) = result.get("goal").and_then(Value::as_str) {
        server_draft.goal = sanitize_single_line(goal);
    }
    if let Some(arr) = result.get("completion_criteria").and_then(Value::as_array) {
        let parsed: Vec<String> = arr
            .iter()
            .filter_map(Value::as_str)
            .map(sanitize_single_line)
            .filter(|s| !s.is_empty())
            .collect();
        if !parsed.is_empty() {
            server_draft.completion_criteria = parsed;
        }
    }
    if let Some(arr) = result.get("sources").and_then(Value::as_array) {
        server_draft.sources = arr
            .iter()
            .filter_map(Value::as_str)
            .map(sanitize_single_line)
            .filter(|s| !s.is_empty())
            .collect();
    }
    if let Some(obj) = result.get("parameters").and_then(Value::as_object) {
        server_draft.parameters = Some(obj.clone());
    } else if result.get("parameters").is_some_and(Value::is_null) {
        server_draft.parameters = None;
    }
    if let Some(mp) = result.get("model_policy").and_then(Value::as_str) {
        server_draft.model_policy = sanitize_single_line(mp);
        if result.get("mode").is_none() {
            server_draft.mode = if server_draft.model_policy == "forbidden" {
                String::from("forbidden")
            } else {
                String::from("supervised")
            };
        }
    }
    if let Some(mode) = result.get("mode").and_then(Value::as_str) {
        server_draft.mode = sanitize_single_line(mode);
    }
    if let Some(pref) = result.get("provider_profile_ref").and_then(Value::as_str) {
        server_draft.provider_profile_ref = Some(sanitize_single_line(pref));
    } else if result
        .get("provider_profile_ref")
        .is_some_and(Value::is_null)
    {
        server_draft.provider_profile_ref = None;
    }
    // Une lecture complète omet ce champ dès que le plafond a été retiré.
    server_draft.budget_micros = result.get("budget_micros").and_then(Value::as_u64);
    if let Some(arr) = result.get("policy_refs").and_then(Value::as_array) {
        server_draft.policy_refs = arr
            .iter()
            .filter_map(Value::as_str)
            .map(sanitize_single_line)
            .filter(|s| !s.is_empty())
            .collect();
    }
    if let Some(pid) = result
        .get("project_id")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<Uuid>().ok())
    {
        server_draft.project_id = Some(ProjectId::from_uuid(pid));
    }
    if let Some(tv) = template_ver {
        server_draft.template_version_id = Some(tv);
    }
    if let Some(ch) = result.get("content_hash").and_then(Value::as_str) {
        server_draft.content_hash = Some(sanitize_single_line(ch));
    }
    if let Some(st) = result.get("state").and_then(Value::as_str) {
        server_draft.draft_state = sanitize_single_line(st);
    }
    if let Some(rev) = result.get("revision").and_then(Value::as_u64) {
        server_draft.expected_revision = Revision::new(rev);
    }
}

fn handle_dashboard_key(state: &mut TuiState, code: KeyCode, transport: Transport<'_>) -> KeyFlow {
    let ascii = state.capabilities.ascii_only;
    match code {
        KeyCode::Char('g' | 'v') | KeyCode::Esc => {
            state.spaces.overview_meta.sync_guided_draft_cache();
            state.spaces.overview_meta.sub_view = OverviewSubView::Missions;
            state.status_line = ascii_fold_opt(ascii, "Overview : vue Projets & Missions");
        }
        KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right => {
            let need_overview = {
                let meta = &mut state.spaces.overview_meta;
                meta.draft_focus = match meta.draft_focus {
                    GuidedDraftFocus::Templates => GuidedDraftFocus::SavedDrafts,
                    GuidedDraftFocus::SavedDrafts => GuidedDraftFocus::Templates,
                };
                state.status_line = match meta.draft_focus {
                    GuidedDraftFocus::Templates => {
                        ascii_fold_opt(ascii, "Q-20 : focus catalogue de gabarits")
                    }
                    GuidedDraftFocus::SavedDrafts => ascii_fold_opt(
                        ascii,
                        "Q-20 : focus brouillons sauvegardés (j/k: choisir · Entrée: Reprendre)",
                    ),
                };
                meta.draft_focus == GuidedDraftFocus::SavedDrafts && !meta.overview_loaded
            };
            if need_overview {
                let project_id = state.spaces.overview.selected_project;
                let _ = request_query(
                    transport,
                    OperationName::GetOverview,
                    project_id,
                    Map::new(),
                );
                let _ = request_query(
                    transport,
                    OperationName::ListGuidedTemplates,
                    None,
                    Map::new(),
                );
            }
        }
        KeyCode::Down
        | KeyCode::Up
        | KeyCode::Home
        | KeyCode::End
        | KeyCode::PageDown
        | KeyCode::PageUp
        | KeyCode::Char('j' | 'k') => {
            let meta = &mut state.spaces.overview_meta;
            match meta.draft_focus {
                GuidedDraftFocus::Templates => {
                    let _ = step_list_vim_navigation(
                        &mut meta.selected_template,
                        meta.templates.len(),
                        code,
                    );
                }
                GuidedDraftFocus::SavedDrafts => {
                    let _ = step_list_vim_navigation(
                        &mut meta.selected_saved_draft,
                        meta.saved_drafts.len(),
                        code,
                    );
                }
            }
        }
        KeyCode::Enter
            if state.spaces.overview_meta.draft_focus == GuidedDraftFocus::SavedDrafts =>
        {
            resume_selected_saved_draft(state, transport);
        }
        KeyCode::Char('u') => reload_guided_draft(state, transport),
        KeyCode::Char('R') => {
            if let Some(drawer) = CommandFormState::open_operation(state, OperationName::ReviseGoal)
            {
                state.status_line = ascii_fold_opt(
                    ascii,
                    "Formulaire ReviseGoal (Ctrl+S: soumettre · Esc: fermer)",
                );
                state.command_drawer = Some(drawer);
            }
        }
        KeyCode::Char('r') => refresh_dashboard(state, transport),
        KeyCode::Char('n') => queue_create_guided_draft(state),
        KeyCode::Char('e') => open_guided_draft_editor(state),
        KeyCode::Char('w') => queue_save_guided_draft(state, transport),
        KeyCode::Char('t') => queue_validate_guided_setup(state),
        KeyCode::Char('p') => request_guided_setup_preview(state, transport),
        KeyCode::Char('a') => queue_apply_selected_template(state),
        _ => return KeyFlow::Unhandled,
    }
    KeyFlow::Handled
}

fn resume_selected_saved_draft(state: &mut TuiState, transport: Transport<'_>) {
    let ascii = state.capabilities.ascii_only;
    let meta = &mut state.spaces.overview_meta;
    meta.sync_guided_draft_cache();
    let Some(summary) = meta.saved_drafts.get(meta.selected_saved_draft).cloned() else {
        state.status_line = ascii_fold_opt(
            ascii,
            if meta.overview_loaded {
                "Aucun brouillon sauvegardé à reprendre"
            } else {
                "Chargement des brouillons sauvegardés en cours..."
            },
        );
        return;
    };
    let restored = if let Some(cached) = meta.draft_cache.get(&summary.draft_id).cloned() {
        cached
    } else {
        let template_id = summary
            .template_version_id
            .split('@')
            .next()
            .unwrap_or("template.reconcile-csv");
        let mut draft = meta.build_template_fallback(template_id);
        draft.draft_id = Some(summary.draft_id);
        draft.name.clone_from(&summary.name);
        draft.project_id = summary.project_id;
        draft.template_version_id = Some(summary.template_version_id.clone());
        draft.draft_state.clone_from(&summary.state);
        draft.expected_revision = summary.revision;
        draft.dirty = false;
        draft.dirty_fields.clear();
        draft.conflicting_fields.clear();
        draft.awaiting_conflict_reload = false;
        draft.capture_base_snapshot();
        meta.draft_cache.insert(summary.draft_id, draft.clone());
        draft
    };
    let proj = restored.project_id;
    let label = restored.name.clone();
    meta.server_draft_conflict = None;
    meta.guided_draft = Some(restored);
    request_guided_draft_read(transport, proj, summary.draft_id);
    state.status_line = format!(
        "Brouillon repris : {label} ({}, rev {})",
        summary.draft_id,
        summary.revision.as_u64()
    );
}

fn reload_guided_draft(state: &mut TuiState, transport: Transport<'_>) {
    let ascii = state.capabilities.ascii_only;
    let meta = &mut state.spaces.overview_meta;
    if let Some(mut server) = meta.server_draft_conflict.take() {
        server.dirty = false;
        server.dirty_fields.clear();
        server.conflicting_fields.clear();
        server.awaiting_conflict_reload = false;
        server.capture_base_snapshot();
        let rev = server.expected_revision.as_u64();
        let name = server.name.clone();
        meta.guided_draft = Some(server);
        meta.sync_guided_draft_cache();
        state.status_line = format!(
            "{} : {name} (rev {rev}, {})",
            ascii_fold_opt(ascii, "Version serveur rechargée"),
            ascii_fold_opt(ascii, "édition locale abandonnée")
        );
        return;
    }
    if let Some(draft) = meta.guided_draft.as_mut()
        && let Some(did) = draft.draft_id
    {
        draft.dirty = false;
        draft.dirty_fields.clear();
        draft.conflicting_fields.clear();
        draft.awaiting_conflict_reload = false;
        let proj = draft.project_id;
        meta.sync_guided_draft_cache();
        request_guided_draft_read(transport, proj, did);
        state.status_line = format!("Rechargement du brouillon {did} depuis le daemon...");
    } else {
        state.status_line = ascii_fold_opt(ascii, "Aucun brouillon serveur à recharger");
    }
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
    meta.sync_guided_draft_cache();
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
    if let Some(params) = draft.parameters {
        payload.insert(String::from("parameters"), Value::Object(params));
    }
    if let Some(pref) = draft.provider_profile_ref {
        payload.insert(String::from("provider_profile_ref"), Value::String(pref));
    }
    if let Some(budget) = draft.budget_micros {
        payload.insert(String::from("budget_micros"), Value::from(budget));
    }
    if !draft.policy_refs.is_empty() {
        payload.insert(
            String::from("policy_refs"),
            Value::Array(draft.policy_refs.into_iter().map(Value::String).collect()),
        );
    }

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
    let ascii = state.capabilities.ascii_only;
    let meta = &mut state.spaces.overview_meta;
    if meta.guided_draft.is_none() {
        let Some(tpl) = meta.templates.get(meta.selected_template).cloned() else {
            state.status_line = String::from("Aucun gabarit Q-20 à éditer");
            return;
        };
        let mut draft =
            GuidedSetupDraftState::from_template(&tpl, state.spaces.overview.selected_project);
        if ascii
            && crate::spaces::automations::Q20_CATALOG
                .iter()
                .any(|c| c.id == tpl.id && c.summary == tpl.title)
        {
            draft.name = ascii_fold_opt(true, &draft.name);
            draft.goal = ascii_fold_opt(true, &draft.goal);
            draft.capture_base_snapshot();
        }
        meta.guided_draft = Some(draft);
    }
    let Some(draft) = meta.guided_draft.as_ref() else {
        return;
    };
    let form = CommandFormState::open_guided_draft_edit(draft);
    state.status_line = ascii_fold_opt(
        ascii,
        "Édition brouillon Q-20 (Haut/Bas: champ · Entrée: modifier · Esc: fermer · w: enregistrer)",
    );
    state.command_drawer = Some(form);
}

fn queue_save_guided_draft(state: &mut TuiState, transport: Transport<'_>) {
    let ascii = state.capabilities.ascii_only;
    let Some(draft) = state.spaces.overview_meta.guided_draft.clone() else {
        state.status_line = ascii_fold_opt(
            ascii,
            "Créer d'abord un brouillon guidé ('n') avant de sauvegarder",
        );
        return;
    };
    let Some(draft_id) = draft.draft_id else {
        state.status_line =
            ascii_fold_opt(ascii, "Brouillon local non créé : presser 'n' pour créer");
        return;
    };
    if draft.awaiting_conflict_reload {
        request_guided_draft_read(transport, draft.project_id, draft_id);
        state.status_line = ascii_fold_opt(
            ascii,
            "Rechargement post-conflit en cours depuis le daemon : patienter ou presser 'u'",
        );
        return;
    }
    if draft.goal.trim().is_empty() || draft.completion_criteria.is_empty() {
        state.status_line = ascii_fold_opt(
            ascii,
            "Objectif et critères de fin obligatoires avant SaveGuidedSetupDraft ('e')",
        );
        return;
    }
    let send_all = draft.dirty_fields.is_empty();
    let rev_num = draft.expected_revision.as_u64();
    let conflict_snapshot = draft.conflicting_fields.clone();
    let project_id = draft.project_id;
    let expected_revision = draft.expected_revision;
    let (payload, edited_names) = build_save_guided_draft_payload(draft, send_all);

    let consequence = format_save_draft_consequence(rev_num, &conflict_snapshot, &edited_names);

    let confirm = PendingConfirmation::new(
        OperationName::SaveGuidedSetupDraft,
        draft_id.to_string(),
        ascii_fold_opt(ascii, &consequence),
        project_id,
        draft_id,
        expected_revision,
        payload,
    )
    .with_tag("save_guided_draft");
    state.status_line = confirm.banner_line();
    state.spaces.overview_meta.pending_confirm = Some(confirm);
}

fn build_save_guided_draft_payload(
    draft: GuidedSetupDraftState,
    send_all: bool,
) -> (Map<String, Value>, Vec<&'static str>) {
    let has = |field: &'static str| send_all || draft.dirty_fields.contains(field);
    let mut payload = Map::new();
    let mut edited_names = Vec::new();
    if has("name") {
        payload.insert(String::from("name"), Value::String(draft.name));
        edited_names.push("name");
    }
    if has("goal") {
        payload.insert(String::from("goal"), Value::String(draft.goal));
        edited_names.push("goal");
    }
    if has("completion_criteria") {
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
        edited_names.push("completion_criteria");
    }
    if has("sources") {
        payload.insert(
            String::from("sources"),
            Value::Array(draft.sources.into_iter().map(Value::String).collect()),
        );
        edited_names.push("sources");
    }
    if has("model_policy") {
        payload.insert(String::from("mode"), Value::String(draft.mode));
        payload.insert(
            String::from("model_policy"),
            Value::String(draft.model_policy),
        );
        edited_names.push("model_policy");
    }
    if has("parameters")
        && let Some(params) = draft.parameters
    {
        payload.insert(String::from("parameters"), Value::Object(params));
        edited_names.push("parameters");
    }
    if has("provider_profile_ref")
        && let Some(pref) = draft.provider_profile_ref
    {
        payload.insert(String::from("provider_profile_ref"), Value::String(pref));
        edited_names.push("provider_profile_ref");
    }
    if has("budget_micros")
        && (draft.budget_micros.is_some() || draft.dirty_fields.contains("budget_micros"))
    {
        payload.insert(
            String::from("budget_micros"),
            draft.budget_micros.map_or(Value::Null, Value::from),
        );
        edited_names.push("budget_micros");
    }
    if has("policy_refs")
        && (!draft.policy_refs.is_empty() || draft.dirty_fields.contains("policy_refs"))
    {
        payload.insert(
            String::from("policy_refs"),
            Value::Array(draft.policy_refs.into_iter().map(Value::String).collect()),
        );
        edited_names.push("policy_refs");
    }
    (payload, edited_names)
}

fn format_save_draft_consequence(
    rev_num: u64,
    conflicts: &[&str],
    edited_names: &[&'static str],
) -> String {
    if !conflicts.is_empty() {
        format!(
            "Sauvegarder sur rev {rev_num} (champs locaux conserves en conflit : {} ; maj : {})",
            conflicts.join(", "),
            edited_names.join(", ")
        )
    } else if !edited_names.is_empty() {
        format!(
            "Sauvegarder sur rev {rev_num} (champs modifies : {} ; invalide validation/apercu)",
            edited_names.join(", ")
        )
    } else {
        format!(
            "Sauvegarder les modifications du brouillon guidé sur rev {rev_num} (invalide validation/aperçu)"
        )
    }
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

fn catalog_text(ascii_only: bool, text: &str) -> String {
    if ascii_only
        && (Q20_CATALOG
            .iter()
            .any(|c| c.summary == text || c.details == text || c.default_missing.contains(&text)))
    {
        ascii_fold_opt(true, text)
    } else {
        text.to_owned()
    }
}

fn draw_meta_strip(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let meta = &state.spaces.overview_meta;
    let caps = &state.capabilities;
    let ascii = caps.ascii_only;
    let sep = if ascii { "|" } else { "·" };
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
    let raw_line1 = format!(
        " Daemon: {daemon_label} {sep} {} {sep} {} {sep} Goals: {}",
        ascii_fold_opt(ascii, &meta.capacity_summary()),
        ascii_fold_opt(ascii, &meta.alerts_summary()),
        meta.goals.len()
    );
    let line1 = Line::from(vec![Span::styled(badge, badge_style), Span::raw(raw_line1)]);
    let line2 = Line::from(Span::styled(
        fit(
            &ascii_fold_opt(
                ascii,
                "g: Tableau daemon & Q-20 · c: Créer projet · G: Créer goal · p: pause mission · i: détail",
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
    let (_, step_action, _) = guided_step_info(meta.guided_draft.as_ref());
    draw_text_panel(
        frame,
        summary,
        " Synthèse Daemon, Goals & Alertes ",
        dashboard_summary_lines(meta, summary.width.saturating_sub(2), caps),
        false,
        caps,
    );
    draw_dashboard_templates(frame, body, state, meta);
    let hints_txt = if meta.draft_focus == GuidedDraftFocus::SavedDrafts {
        "Entrée: Reprendre · Tab: Gabarits · j/k: choisir · u: Recharger · g/Esc: Retour"
    } else {
        "n: Créer · e: Éditer · w: Save · t: Valider · p: Aperçu · a: Appliquer · Tab: Brouillons"
    };
    draw_hints_bar(frame, hints, &format!("{step_action} | {hints_txt}"), caps);
}

fn dashboard_summary_lines(
    meta: &OverviewMetaState,
    inner_width: u16,
    caps: &crate::terminal::TerminalCapabilities,
) -> Vec<Line<'static>> {
    let ascii = caps.ascii_only;
    let sep = if ascii { "|" } else { "·" };
    let (guided_step, action, _) = guided_step_info(meta.guided_draft.as_ref());
    let daemon_label = meta.daemon_mode.as_deref().unwrap_or("non lu");
    let blocking_cnt = meta.alerts.iter().filter(|a| a.blocking).count();
    let slots_txt = if meta.capacity_loaded {
        format!("{}/{}", meta.active_slots, meta.effective_limit)
    } else {
        String::from("n/c")
    };
    let line1 = fit(
        &ascii_fold_opt(ascii, &format!("Étape {guided_step}/5 : {action}")),
        inner_width,
        caps,
    );
    let line2 = if let Some(confirm) = &meta.pending_confirm {
        fit(&confirm.banner_line_for(ascii), inner_width, caps)
    } else if meta.server_draft_conflict.is_some()
        && meta.guided_draft.as_ref().is_some_and(|d| d.dirty)
    {
        fit(
            &ascii_fold_opt(
                ascii,
                "Version serveur plus récente · 'u' Recharger la version enregistrée",
            ),
            inner_width,
            caps,
        )
    } else if let Some(err) = meta
        .guided_draft
        .as_ref()
        .and_then(|d| d.last_error.as_deref())
    {
        fit(
            &format!("[BLOQUE] {}", ascii_fold_opt(ascii, err)),
            inner_width,
            caps,
        )
    } else if let Some(blocking) = meta.alerts.iter().find(|a| a.blocking) {
        fit(
            &format!("[BLOQUE] Alerte : {} - {}", blocking.id, blocking.message),
            inner_width,
            caps,
        )
    } else {
        fit(
            &format!(
                "Daemon : {daemon_label} {sep} {slots_txt} slots {sep} Alrt {} ({blocking_cnt} blq) {sep} DL {} {sep} Goals {}",
                meta.alerts.len(),
                meta.dead_letter_count,
                meta.goals.len()
            ),
            inner_width,
            caps,
        )
    };
    let line3 = meta.tracked_command.as_ref().map_or_else(
        || {
            fit(
                &ascii_fold_opt(
                    ascii,
                    &format!(
                        "Gabarits {} · Brouillons {} · e: Éditer · w: Save · t: Valider · p: Aperçu · a: Appliquer",
                        meta.templates.len(),
                        meta.saved_drafts.len()
                    ),
                ),
                inner_width,
                caps,
            )
        },
        |t| fit(&t.status_line_for(ascii), inner_width, caps),
    );
    vec![Line::from(line1), Line::from(line2), Line::from(line3)]
}

fn draw_dashboard_templates(
    frame: &mut Frame<'_>,
    body: Rect,
    state: &TuiState,
    meta: &OverviewMetaState,
) {
    let caps = &state.capabilities;
    let ascii = caps.ascii_only;
    let template_rows = format_q20_template_rows(meta, ascii);
    let draft_rows = format_q20_draft_rows(meta, ascii);
    let (list_title, list_rows, list_selected, list_empty) =
        if meta.draft_focus == GuidedDraftFocus::SavedDrafts {
            let empty_msg = if meta.overview_loaded {
                "Aucun brouillon sauvegardé (n: Préparer une automatisation)"
            } else {
                "Chargement des brouillons sauvegardés..."
            };
            (
                " Brouillons sauvegardés Q-20 (Entrée: Reprendre · Tab: Gabarits) ",
                draft_rows.as_slice(),
                meta.selected_saved_draft,
                empty_msg,
            )
        } else {
            (
                " Catalogue Q-20 (6 gabarits · Tab: Brouillons) ",
                template_rows.as_slice(),
                meta.selected_template,
                "(aucun gabarit)",
            )
        };
    let list = SelectableList {
        title: list_title,
        rows: list_rows,
        selected: list_selected,
        focused: true,
        empty_label: list_empty,
    };

    render_dashboard_template_panes(frame, body, state, meta, &list, ascii);
}

fn format_q20_template_rows(meta: &OverviewMetaState, ascii: bool) -> Vec<String> {
    let sep = if ascii { "|" } else { "·" };
    meta.templates
        .iter()
        .map(|t| {
            let rec = if t.recommended_default { "[REC] " } else { "" };
            let prereqs = if t.missing_prerequisites.is_empty() {
                ascii_fold_opt(ascii, "prérequis OK")
            } else {
                let items: Vec<String> = t
                    .missing_prerequisites
                    .iter()
                    .map(|p| catalog_text(ascii, p))
                    .collect();
                format!("manque: {}", items.join(", "))
            };
            format!(
                "{rec}{} {sep} {} ({}) {sep} {}",
                catalog_text(ascii, &t.title),
                t.id,
                t.model_policy,
                prereqs
            )
        })
        .collect()
}

fn format_q20_draft_rows(meta: &OverviewMetaState, ascii: bool) -> Vec<String> {
    let sep = if ascii { "|" } else { "·" };
    meta.saved_drafts
        .iter()
        .map(|d| {
            let tpl_short = d.template_version_id.split('@').next().unwrap_or("-");
            format!(
                "{} {sep} {} [{}] rev {}",
                d.name,
                tpl_short,
                d.state,
                d.revision.as_u64()
            )
        })
        .collect()
}

fn render_dashboard_template_panes(
    frame: &mut Frame<'_>,
    body: Rect,
    state: &TuiState,
    meta: &OverviewMetaState,
    list: &SelectableList<'_>,
    ascii: bool,
) {
    let caps = &state.capabilities;
    if area_wide_with_inspector(body.width, state.inspector_open) {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(52), Constraint::Percentage(48)])
            .split(body);
        if let (Some(left), Some(right)) = (cols.first().copied(), cols.get(1).copied()) {
            crate::spaces::theme::draw_selectable_list(frame, left, list, caps);
            draw_text_panel(
                frame,
                right,
                " Brouillon, Validation & Aperçu Q-20 ",
                selected_template_lines(meta, ascii),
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
            crate::spaces::theme::draw_selectable_list(frame, top, list, caps);
            draw_text_panel(
                frame,
                bot,
                " Brouillon, Validation & Aperçu Q-20 ",
                selected_template_lines(meta, ascii),
                false,
                caps,
            );
        }
    } else if meta.guided_draft.is_some() {
        draw_text_panel(
            frame,
            body,
            " Brouillon, Validation & Aperçu Q-20 ",
            selected_template_lines(meta, ascii),
            false,
            caps,
        );
    } else {
        crate::spaces::theme::draw_selectable_list(frame, body, list, caps);
    }
}

const fn area_wide_with_inspector(width: u16, inspector_open: bool) -> bool {
    width >= 100 && inspector_open
}

fn append_guided_draft_detail_lines(
    meta: &OverviewMetaState,
    draft: &GuidedSetupDraftState,
    lines: &mut Vec<Line<'static>>,
    ascii: bool,
) {
    let sep = if ascii { "|" } else { "·" };
    if draft.dirty
        && let Some(server) = &meta.server_draft_conflict
    {
        lines.push(Line::from(ascii_fold_opt(
            ascii,
            &format!(
                "Conflit local : version serveur rev {} ('u': Recharger la version enregistrée)",
                server.expected_revision.as_u64()
            ),
        )));
    } else {
        let draft_id_lbl = draft
            .draft_id
            .map_or_else(|| ascii_fold_opt(ascii, "non créé"), |id| id.to_string());
        lines.push(Line::from(format!(
            "Brouillon : {} ({}, rev {}, {}{})",
            draft.name,
            draft_id_lbl,
            draft.expected_revision.as_u64(),
            draft.draft_state,
            if draft.dirty {
                ascii_fold_opt(ascii, ", modifié")
            } else {
                String::new()
            }
        )));
    }
    lines.push(Line::from(format!(
        "Validation : {} ({})",
        draft.validation_status.as_deref().unwrap_or("absente"),
        draft.validation_id.as_deref().unwrap_or("-")
    )));
    for err in &draft.validation_errors {
        lines.push(Line::from(format!(
            "  [BLOQUE] {}",
            ascii_fold_opt(ascii, err)
        )));
    }
    if let Some(prev) = &draft.preview {
        lines.push(Line::from(format!(
            "{} ({}, {}...) : {}",
            ascii_fold_opt(ascii, "Aperçu"),
            prev.source_mode,
            prev.preview_digest.chars().take(12).collect::<String>(),
            prev.steps.join(" -> ")
        )));
    } else {
        lines.push(Line::from(ascii_fold_opt(
            ascii,
            "Aperçu : absent ou invalidé ('p': Prévisualiser avant d'appliquer)",
        )));
    }
    lines.push(Line::from(format!(
        "{} : {} ({}) {sep} Sources : {}",
        ascii_fold_opt(ascii, "Modèle"),
        draft.template_id,
        draft.model_policy,
        if draft.sources.is_empty() {
            String::from("-")
        } else {
            draft.sources.join(", ")
        }
    )));
    lines.push(Line::from(format!("Objectif : {}", draft.goal)));
}

fn selected_template_lines(meta: &OverviewMetaState, ascii: bool) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let (step, action, _) = guided_step_info(meta.guided_draft.as_ref());
    if let Some(draft) = &meta.guided_draft {
        lines.push(Line::from(ascii_fold_opt(
            ascii,
            &format!("Étape {step}/5 : {action}"),
        )));
        append_guided_draft_detail_lines(meta, draft, &mut lines, ascii);
    } else if let Some(tpl) = meta.templates.get(meta.selected_template) {
        lines.push(Line::from(ascii_fold_opt(
            ascii,
            &format!("Étape {step}/5 : {action}"),
        )));
        lines.push(Line::from(format!(
            "Titre : {} ({})",
            catalog_text(ascii, &tpl.title),
            tpl.id
        )));
        lines.push(Line::from(format!(
            "{} : {}",
            ascii_fold_opt(ascii, "Politique modèle"),
            tpl.model_policy
        )));
        lines.push(Line::from(format!(
            "{} : {}",
            ascii_fold_opt(ascii, "Recommandé profil vierge"),
            if tpl.recommended_default {
                "oui"
            } else {
                "non"
            }
        )));
        lines.push(Line::from(ascii_fold_opt(
            ascii,
            "Presser 'n' pour Préparer une automatisation avant validation/aperçu/apply.",
        )));
        if tpl.missing_prerequisites.is_empty() {
            lines.push(Line::from(ascii_fold_opt(
                ascii,
                "Prérequis : tous satisfaits",
            )));
        } else {
            let items: Vec<String> = tpl
                .missing_prerequisites
                .iter()
                .map(|p| catalog_text(ascii, p))
                .collect();
            lines.push(Line::from(format!(
                "{} : {}",
                ascii_fold_opt(ascii, "Prérequis manquants"),
                items.join(", ")
            )));
        }
    } else {
        lines.push(Line::from(ascii_fold_opt(
            ascii,
            "Aucun gabarit sélectionné",
        )));
    }
    if !meta.saved_drafts.is_empty() {
        lines.push(Line::from(ascii_fold_opt(
            ascii,
            &format!(
                "Brouillons sauvegardés ({}, Tab pour sélectionner) :",
                meta.saved_drafts.len()
            ),
        )));
        for d in meta.saved_drafts.iter().take(2) {
            lines.push(Line::from(format!(
                "  - {} [{}] rev {}",
                d.name,
                d.state,
                d.revision.as_u64()
            )));
        }
    }
    if !meta.goals.is_empty() {
        lines.push(Line::from(ascii_fold_opt(
            ascii,
            &format!("Goals actifs ({}, 'R': Réviser goal) :", meta.goals.len()),
        )));
        for g in meta.goals.iter().take(3) {
            lines.push(Line::from(format!(
                "  - {} [{}] (rev {})",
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
    let ascii = state.capabilities.ascii_only;
    let mut lines = overview::linear_lines(state);
    let meta = &state.spaces.overview_meta;
    let (step, action, _) = guided_step_info(meta.guided_draft.as_ref());
    lines.push(Line::from(ascii_fold_opt(
        ascii,
        &format!("Q-20 Étape {step}/5 : {action}"),
    )));
    lines.push(Line::from(format!(
        "Daemon : {} | {} | Dead-letters : {}",
        meta.daemon_mode.as_deref().unwrap_or("non lu"),
        ascii_fold_opt(ascii, &meta.capacity_summary()),
        meta.dead_letter_count
    )));
    lines.push(Line::from(ascii_fold_opt(ascii, &meta.alerts_summary())));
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
            "{mark}{} ({}) - {}",
            tpl.id,
            tpl.model_policy,
            catalog_text(ascii, &tpl.title)
        )));
    }
    if let Some(draft) = &meta.guided_draft {
        lines.push(Line::from(format!(
            "{} : {} ({}, rev {}, {} {}) - {}",
            ascii_fold_opt(ascii, "Brouillon guidé"),
            draft.name,
            draft
                .draft_id
                .map_or_else(|| ascii_fold_opt(ascii, "non créé"), |id| id.to_string()),
            draft.expected_revision.as_u64(),
            ascii_fold_opt(ascii, "état"),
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
                "{} ({}) : {}",
                ascii_fold_opt(ascii, "Plan aperçu"),
                prev.source_mode,
                prev.steps.join(" -> ")
            )));
        }
        if draft.dirty && meta.server_draft_conflict.is_some() {
            lines.push(Line::from(ascii_fold_opt(
                ascii,
                "Version serveur plus récente disponible ('u': Recharger la version enregistrée)",
            )));
        }
    }
    if let Some(confirm) = &meta.pending_confirm {
        lines.push(Line::from(confirm.banner_line_for(ascii)));
    }
    if let Some(tracked) = &meta.tracked_command {
        lines.push(Line::from(tracked.status_line_for(ascii)));
    }
    lines
}

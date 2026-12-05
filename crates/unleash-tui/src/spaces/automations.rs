// SPDX-License-Identifier: Apache-2.0
//! Sous-vue `Automations` intégrée dans `Space::Workflows` (`PAR-AUTOMATION-01..04`,
//! `PAR-WORKFLOWS-01..04`) : catalogue `Q-20` partagé (6 templates dont `template.reconcile-csv`),
//! validation de données `CSV` immuables, évaluation `dry-run` explicite, cycle brouillon/validation/
//! publication workflow (`CreateWorkflowDraft`, `SaveWorkflowDraft`, `ValidateWorkflowDraft`,
//! `PublishWorkflowVersion`) et distinction stricte Replay sans modèle (`model_policy=forbidden`) vs
//! Supervision par blocs (`allowed_bounded` + checkpoints + `AcceptStep`).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;
use serde_json::{Map, Value, json};
use unleash_domain::{ProjectId, Revision};
use unleash_protocol::OperationName;
use uuid::Uuid;

use crate::backend::BackendUpdate;
use crate::editor::TuiEditor;
use crate::sanitize::sanitize_single_line;
use crate::spaces::csv_repair::CsvRepairModalState;
use crate::spaces::theme::{
    ConfirmStep, PendingConfirmation, SelectableList, SpaceLoadState, TrackedMutation,
    ascii_fold_opt, draw_hints_bar, draw_selectable_list, draw_space_header_bar, draw_text_panel,
    format_ipc_error, move_index, request_query, resolve_aggregate_id, split_space_frame,
    split_wide_columns, step_confirmation, step_list_navigation,
};
use crate::spaces::{KeyFlow, Transport};
use crate::state::{FocusPane, InputMode, TuiState};

/// Panneau actif dans la sous-vue `Automations`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AutomationsPane {
    /// Catalogue `Q-20` (6 gabarits dont `template.reconcile-csv`).
    #[default]
    TemplatesQ20,
    /// Brouillons workflow/automation et révisions de données `CSV`.
    DraftsAndCsv,
    /// Évaluation `dry-run`, mode Replay/Supervision et checkpoints humains.
    DryRunAndCheckpoints,
}

impl AutomationsPane {
    const fn next(self) -> Self {
        match self {
            Self::TemplatesQ20 => Self::DraftsAndCsv,
            Self::DraftsAndCsv => Self::DryRunAndCheckpoints,
            Self::DryRunAndCheckpoints => Self::TemplatesQ20,
        }
    }

    const fn prev(self) -> Self {
        match self {
            Self::TemplatesQ20 => Self::DryRunAndCheckpoints,
            Self::DraftsAndCsv => Self::TemplatesQ20,
            Self::DryRunAndCheckpoints => Self::DraftsAndCsv,
        }
    }
}

/// Politique modèle d'une procédure (`reusable-automations.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutomationModelPolicy {
    /// Replay déterministe sans appel modèle ni invocation d'agent (`model_policy=forbidden`).
    Forbidden,
    /// Supervision par blocs déclarés et checkpoints bornés (`model_policy=allowed_bounded`).
    AllowedBounded,
}

impl AutomationModelPolicy {
    /// Chaîne canonique du contrat.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Forbidden => "forbidden",
            Self::AllowedBounded => "allowed_bounded",
        }
    }

    /// Libellé produit explicite sans confusion avec « hors ligne ».
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Forbidden => "Replay sans modèle (model_policy=forbidden)",
            Self::AllowedBounded => "Supervision par blocs (model_policy=allowed_bounded)",
        }
    }

    /// Variante adaptée à `--ascii`.
    #[must_use]
    pub const fn label_for(self, ascii: bool) -> &'static str {
        match (self, ascii) {
            (Self::Forbidden, false) => "Replay sans modèle (model_policy=forbidden)",
            (Self::Forbidden, true) => "Replay sans modele (model_policy=forbidden)",
            (Self::AllowedBounded, _) => "Supervision par blocs (model_policy=allowed_bounded)",
        }
    }
}

/// Gabarit du catalogue `Q-20`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogTemplateQ20 {
    /// Identifiant exact (`template.reconcile-csv`, etc.).
    pub id: &'static str,
    /// Description courte.
    pub summary: &'static str,
    /// Politique de modèle associée.
    pub policy: AutomationModelPolicy,
    /// Recommandation par défaut sur profil vierge.
    pub default_recommended: bool,
    /// Détail des prérequis ou checkpoints.
    pub details: &'static str,
    /// Prérequis manquants par défaut sur un profil vierge.
    pub default_missing: &'static [&'static str],
}

/// Les 6 templates `Q-20` canoniques partagés entre `Overview` et `Workflows / Automations`.
pub const Q20_CATALOG: [CatalogTemplateQ20; 6] = [
    CatalogTemplateQ20 {
        id: "template.reconcile-csv",
        summary: "Rapprocher deux fichiers CSV · demo.reconcile.csv",
        policy: AutomationModelPolicy::Forbidden,
        default_recommended: true,
        details: "Recommandé par défaut · 0 dépôt, 0 agent, 0 appel modèle",
        default_missing: &[],
    },
    CatalogTemplateQ20 {
        id: "template.replay-rows",
        summary: "Rejouer une procédure publiée ligne par ligne (profil v1.2 for_each)",
        policy: AutomationModelPolicy::Forbidden,
        default_recommended: false,
        details: "Requiert procédure publiée (et runtime navigateur si cible web)",
        default_missing: &["Procédure publiée"],
    },
    CatalogTemplateQ20 {
        id: "template.supervised-report",
        summary: "Rapport avec revue de bloc (GEN-05) · demo.supervised.report",
        policy: AutomationModelPolicy::AllowedBounded,
        default_recommended: false,
        details: "Checkpoints déclarés · plafond 1 appel / 1 USD · requiert fournisseur",
        default_missing: &["Fournisseur actif"],
    },
    CatalogTemplateQ20 {
        id: "template.learn-browser",
        summary: "Apprentissage procédure navigateur (GEN-01/02) · LearnAutomation",
        policy: AutomationModelPolicy::AllowedBounded,
        default_recommended: false,
        details: "Budget conception 2 USD · requiert fournisseur et runtime navigateur",
        default_missing: &["Fournisseur actif", "Runtime navigateur"],
    },
    CatalogTemplateQ20 {
        id: "template.dev-merge-only",
        summary: "Développer puis intégrer (workflow.merge-only)",
        policy: AutomationModelPolicy::AllowedBounded,
        default_recommended: false,
        details: "Requiert dépôt enregistré · aucun test/audit non demandé",
        default_missing: &["Dépôt enregistré"],
    },
    CatalogTemplateQ20 {
        id: "template.dev-feature",
        summary: "Feature parallèle et intégration décidée (workflow.feature)",
        policy: AutomationModelPolicy::AllowedBounded,
        default_recommended: false,
        details: "Requiert dépôt enregistré",
        default_missing: &["Dépôt enregistré"],
    },
];

/// Entrée dynamique du catalogue `Q-20` alimentée par `ListGuidedTemplates`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuidedTemplateEntry {
    /// Identifiant canonique (`template.reconcile-csv`, etc.).
    pub id: String,
    /// Identifiant versionné du template (`template.reconcile-csv@1`).
    pub version_id: String,
    /// Empreinte SHA-256 du template si fournie par le catalogue daemon.
    pub digest: Option<String>,
    /// Titre lisible (`label` ou `title`).
    pub title: String,
    /// Politique de modèle (`forbidden` ou `allowed_bounded`).
    pub model_policy: String,
    /// Mode guidé d'origine (`forbidden`, `supervised`, `dev_workflow`).
    pub mode: String,
    /// Indique si ce template est recommandé par défaut sur un profil vierge.
    pub recommended_default: bool,
    /// Détail ou notes de politique/plafond.
    pub details: String,
    /// Prérequis éventuellement manquants (jamais masqués).
    pub missing_prerequisites: Vec<String>,
    /// Sources requises déclarées par le template.
    pub required_sources: Vec<String>,
}

/// Construit le catalogue `Q-20` initial à partir de l'unique table canonique [`Q20_CATALOG`].
#[must_use]
pub fn default_q20_templates() -> Vec<GuidedTemplateEntry> {
    Q20_CATALOG
        .iter()
        .map(|tpl| GuidedTemplateEntry {
            id: tpl.id.to_owned(),
            version_id: format!("{}@1", tpl.id),
            digest: None,
            title: tpl.summary.to_owned(),
            model_policy: tpl.policy.as_str().to_owned(),
            mode: if tpl.policy == AutomationModelPolicy::Forbidden {
                String::from("forbidden")
            } else {
                String::from("supervised")
            },
            recommended_default: tpl.default_recommended,
            details: tpl.details.to_owned(),
            missing_prerequisites: tpl
                .default_missing
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            required_sources: Vec::new(),
        })
        .collect()
}

fn str_list_field(item: &Value, key: &str) -> Vec<String> {
    item.get(key)
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(sanitize_single_line)
                .collect()
        })
        .unwrap_or_default()
}

/// Analyse la réponse `ListGuidedTemplates` sans jamais supposer d'éléments manquants.
pub(crate) fn parse_guided_templates(result: &Value) -> Option<Vec<GuidedTemplateEntry>> {
    let arr = result
        .get("items")
        .and_then(Value::as_array)
        .or_else(|| result.get("templates").and_then(Value::as_array))
        .or_else(|| result.as_array())?;
    let parsed: Vec<GuidedTemplateEntry> = arr
        .iter()
        .filter_map(|item| {
            let id = item.get("template_id").and_then(Value::as_str)?;
            let version = item.get("version").and_then(Value::as_u64).unwrap_or(1);
            let version_id = item
                .get("template_version_id")
                .and_then(Value::as_str)
                .map_or_else(|| format!("{id}@{version}"), sanitize_single_line);
            let digest = item
                .get("digest")
                .and_then(Value::as_str)
                .map(sanitize_single_line);
            let title = item
                .get("label")
                .or_else(|| item.get("title"))
                .and_then(Value::as_str)
                .unwrap_or(id);
            let mode = item
                .get("mode")
                .or_else(|| item.get("model_policy"))
                .and_then(Value::as_str)
                .unwrap_or("forbidden");
            let model_policy =
                item.get("model_policy")
                    .and_then(Value::as_str)
                    .unwrap_or(match mode {
                        "forbidden" | "replay_forbidden" | "replay" => "forbidden",
                        _ => "allowed_bounded",
                    });
            let recommended = item
                .get("recommended")
                .and_then(Value::as_bool)
                .unwrap_or(id == "template.reconcile-csv");
            let details = item
                .get("description")
                .or_else(|| item.get("details"))
                .and_then(Value::as_str)
                .unwrap_or("Catalogue Q-20 lu depuis le daemon");
            let status = item.get("status").and_then(Value::as_str).unwrap_or("");
            let missing = if item.get("missing_prerequisites").is_some() {
                str_list_field(item, "missing_prerequisites")
            } else if status == "needs_prerequisites" {
                str_list_field(item, "prerequisites")
            } else {
                Vec::new()
            };
            let required_sources = str_list_field(item, "required_sources");
            Some(GuidedTemplateEntry {
                id: sanitize_single_line(id),
                version_id,
                digest,
                title: sanitize_single_line(title),
                model_policy: sanitize_single_line(model_policy),
                mode: sanitize_single_line(mode),
                recommended_default: recommended,
                details: sanitize_single_line(details),
                missing_prerequisites: missing,
                required_sources,
            })
        })
        .collect();
    if parsed.is_empty() {
        None
    } else {
        Some(parsed)
    }
}

/// Résultat d'évaluation `dry-run` ou de validation de données `CSV`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DryRunSummary {
    /// Identifiant du draft évalué.
    pub draft_id: String,
    /// Identifiant de l'étape humaine suspendue (`step_instances.step_id`) si présent.
    pub step_id: Option<String>,
    /// Identifiant du run associé si présent.
    pub run_id: Option<String>,
    /// Cible déclarée (`fixture`, `test`, `live`).
    pub target: String,
    /// Verdict (`ready`, `invalid_csv`, `waiting_evidence`).
    pub verdict: String,
    /// Raison ou code (`AUTOMATION_HUMAN_STEP_REQUIRED`, etc.).
    pub detail: String,
    /// Révision attendue pour `EvaluateAutomationDraft` / `AcceptStep`.
    pub revision: Revision,
}

/// État courant d'un brouillon de workflow `F006` (`CreateWorkflowDraft`..`PublishWorkflowVersion`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowDraftState {
    /// Identifiant du draft créé (`DraftId`).
    pub draft_id: Option<String>,
    /// Révision courante du draft (`1+`).
    pub draft_revision: Revision,
    /// Texte YAML/JSON édité dans `TuiEditor`.
    pub draft_text: String,
    /// Identifiant logique cible pour publication (`workflow_id`).
    pub workflow_id: String,
    /// Dernier identifiant de rapport de validation valide (`validation_report_id`).
    pub validation_report_id: Option<String>,
    /// Digest normalisé du rapport de validation.
    pub normalized_digest: Option<String>,
    /// Statut de la validation (`valid`, `invalid`, `non validé`).
    pub validation_status: String,
}

impl Default for WorkflowDraftState {
    fn default() -> Self {
        Self {
            draft_id: None,
            draft_revision: Revision::INITIAL,
            draft_text: String::from("workflow_id: demo.workflow\nsteps: []\n"),
            workflow_id: String::from("demo.workflow"),
            validation_report_id: None,
            normalized_digest: None,
            validation_status: String::from("non validé"),
        }
    }
}

/// État complet de la sous-vue `Automations` (Q-20, CSV, Replay vs Supervision, Draft workflow).
#[derive(Debug)]
pub struct AutomationsState {
    /// État de projection.
    pub load_state: SpaceLoadState,
    /// Panneau focalisé.
    pub pane: AutomationsPane,
    /// Catalogue dynamique `Q-20` alimenté par `ListGuidedTemplates`.
    pub templates: Vec<GuidedTemplateEntry>,
    /// Index sélectionné dans `templates`.
    pub selected_template: usize,
    /// Procédures publiées lues par `SearchAutomations`.
    pub published_automations: Vec<String>,
    /// Identifiant immuable de la dernière révision de données `CSV` (`data_revision_id`, `GetAutomationDataRevision`).
    pub csv_revision_id: Option<String>,
    /// Résumé/empreinte de contenu de la révision de données `CSV` (`content_hash`).
    pub csv_revision_digest: Option<String>,
    /// Rapport CSV et liaison exacte observés dans la projection du daemon.
    pub csv_validation_report: Option<Value>,
    /// Diagnostics de lignes/colonnes `CSV` (sans correction LLM cachée).
    pub csv_diagnostics: Vec<String>,
    /// Dernière évaluation `dry-run` ou checkpoint humain en attente.
    pub dry_run: Option<DryRunSummary>,
    /// Brouillon workflow `F006` courant pour `Create`/`Save`/`Validate`/`PublishWorkflowVersion`.
    pub workflow_draft: WorkflowDraftState,
    /// Demande de confirmation explicite en attente (`y`/`Entrée`).
    pub pending_confirm: Option<PendingConfirmation>,
    /// Dernière commande suivie.
    pub tracked_command: Option<TrackedMutation>,
}

impl Default for AutomationsState {
    fn default() -> Self {
        Self {
            load_state: SpaceLoadState::Ready,
            pane: AutomationsPane::TemplatesQ20,
            templates: default_q20_templates(),
            selected_template: 0,
            published_automations: Vec::new(),
            csv_revision_id: None,
            csv_revision_digest: None,
            csv_validation_report: None,
            csv_diagnostics: Vec::new(),
            dry_run: None,
            workflow_draft: WorkflowDraftState {
                draft_id: None,
                draft_revision: Revision::INITIAL,
                draft_text: String::from("workflow_id: demo.workflow\nsteps: []\n"),
                workflow_id: String::from("demo.workflow"),
                validation_report_id: None,
                normalized_digest: None,
                validation_status: String::from("non validé"),
            },
            pending_confirm: None,
            tracked_command: None,
        }
    }
}

impl AutomationsState {
    /// Retourne le gabarit `Q-20` actuellement sélectionné sans indexation directe.
    #[must_use]
    pub fn current_template(&self) -> Option<&GuidedTemplateEntry> {
        self.templates
            .get(self.selected_template)
            .or_else(|| self.templates.first())
    }

    /// Synchronise le texte édité depuis `TuiEditor` au retour d'édition.
    pub(crate) fn sync_draft_from_editor(&mut self, text: String) {
        self.workflow_draft.draft_text = text;
    }

    /// Gère les touches propres à la sous-vue `Automations`.
    pub(crate) fn handle_key(
        state: &mut TuiState,
        key: KeyEvent,
        transport: Transport<'_>,
    ) -> KeyFlow {
        match step_confirmation(
            &mut state.spaces.automations.pending_confirm,
            key,
            &state.connection,
            state.authority_generation,
            &mut state.spaces.automations.tracked_command,
            transport,
            &mut state.status_line,
        ) {
            ConfirmStep::Confirmed { tag, tracked } => {
                if tag == "create_workflow_draft" {
                    state.spaces.automations.workflow_draft.draft_id =
                        Some(tracked.envelope.aggregate_id.to_string());
                }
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
        if !plain {
            return KeyFlow::Unhandled;
        }
        let auto = &mut state.spaces.automations;
        match key.code {
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Tab => {
                auto.pane = auto.pane.next();
                KeyFlow::Handled
            }
            KeyCode::Left | KeyCode::Char('h') | KeyCode::BackTab => {
                auto.pane = auto.pane.prev();
                KeyFlow::Handled
            }
            KeyCode::Down | KeyCode::Char('j') => {
                move_index(&mut auto.selected_template, auto.templates.len(), true);
                KeyFlow::Handled
            }
            KeyCode::Up | KeyCode::Char('k') => {
                move_index(&mut auto.selected_template, auto.templates.len(), false);
                KeyFlow::Handled
            }
            KeyCode::Home | KeyCode::End | KeyCode::PageUp | KeyCode::PageDown => {
                let _ = step_list_navigation(
                    &mut auto.selected_template,
                    auto.templates.len(),
                    key.code,
                );
                KeyFlow::Handled
            }
            KeyCode::Char('r') => {
                refresh_automations(state, transport);
                KeyFlow::Handled
            }
            KeyCode::Char('e') => {
                open_workflow_draft_editor(state);
                KeyFlow::Handled
            }
            KeyCode::Char('n') => {
                queue_create_or_save_draft(state, true);
                KeyFlow::Handled
            }
            KeyCode::Char('w') => {
                queue_create_or_save_draft(state, false);
                KeyFlow::Handled
            }
            KeyCode::Char('b') => {
                queue_validate_workflow_draft(state);
                KeyFlow::Handled
            }
            KeyCode::Char('p') => {
                queue_publish_workflow_version(state);
                KeyFlow::Handled
            }
            KeyCode::Char('d') => {
                queue_dry_run_evaluation(state);
                KeyFlow::Handled
            }
            KeyCode::Char('c') => {
                queue_accept_human_checkpoint(state);
                KeyFlow::Handled
            }
            KeyCode::Char('C') => {
                open_csv_repair_modal(state);
                KeyFlow::Handled
            }
            _ => KeyFlow::Unhandled,
        }
    }

    /// Projette les réponses backend dans `AutomationsState`.
    pub(crate) fn apply_update(&mut self, update: &BackendUpdate) -> Option<String> {
        if let Some(tracked) = self.tracked_command.as_mut()
            && tracked.apply_backend_update(update)
        {
            if let BackendUpdate::Receipt { receipt } = update {
                if tracked.operation == OperationName::CreateWorkflowDraft.as_str()
                    || tracked.operation == OperationName::SaveWorkflowDraft.as_str()
                {
                    self.workflow_draft.draft_id = Some(receipt.aggregate_id.to_string());
                    self.workflow_draft.draft_revision = receipt.new_revision;
                } else if tracked.operation == OperationName::ImportAutomationData.as_str()
                    && receipt.state == unleash_protocol::ReceiptState::Completed
                    && let Some(dr_id) = receipt
                        .result_ref
                        .as_deref()
                        .and_then(|r| r.strip_prefix("automation-data:"))
                        .filter(|s| !s.is_empty())
                {
                    let clean_dr = sanitize_single_line(dr_id);
                    self.csv_revision_id = Some(clean_dr.clone());
                    self.csv_revision_digest = Some(clean_dr);
                }
            }
            return Some(tracked.status_line());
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
                    OperationName::SearchAutomations
                        | OperationName::GetAutomationEvaluation
                        | OperationName::GetAutomationDataRevision
                        | OperationName::GetWorkflowDraft
                        | OperationName::GetWorkflowValidation
                ) =>
            {
                let msg = format_ipc_error(error);
                self.load_state = SpaceLoadState::Error(msg.clone());
                Some(format!("Automations ({}) : {msg}", operation.as_str()))
            }
            _ => None,
        }
    }

    fn project_query(&mut self, operation: OperationName, result: &Value) -> Option<String> {
        match operation {
            OperationName::ListGuidedTemplates => {
                if let Some(parsed) = parse_guided_templates(result) {
                    let prev_id = self.current_template().map(|t| t.id.clone());
                    self.templates = parsed;
                    self.selected_template = prev_id
                        .and_then(|id| self.templates.iter().position(|t| t.id == id))
                        .unwrap_or(0);
                    self.load_state = SpaceLoadState::Ready;
                }
            }
            OperationName::SearchAutomations => self.project_search_automations(result),
            OperationName::GetAutomationDataRevision => self.project_data_revision(result),
            OperationName::GetAutomationEvaluation => self.project_dry_run_evaluation(result),
            OperationName::GetWorkflowDraft => self.project_workflow_draft(result),
            OperationName::GetWorkflowValidation => self.project_workflow_validation(result),
            _ => {}
        }
        None
    }

    fn project_search_automations(&mut self, result: &Value) {
        if let Some(arr) = result
            .get("items")
            .or_else(|| result.get("automations"))
            .and_then(Value::as_array)
            .or_else(|| result.as_array())
        {
            self.published_automations = arr
                .iter()
                .filter_map(|item| item.get("automation_id").and_then(Value::as_str))
                .map(sanitize_single_line)
                .collect();
            self.load_state = if self.templates.is_empty() && self.published_automations.is_empty()
            {
                SpaceLoadState::Empty
            } else {
                SpaceLoadState::Ready
            };
        }
    }

    fn project_data_revision(&mut self, result: &Value) {
        self.csv_validation_report = result
            .get("validation_report")
            .filter(|value| value.is_object())
            .cloned();
        self.csv_revision_id = result
            .get("data_revision_id")
            .and_then(Value::as_str)
            .map(sanitize_single_line);
        self.csv_revision_digest = result
            .get("content_hash")
            .or_else(|| result.get("data_revision_id"))
            .and_then(Value::as_str)
            .map(sanitize_single_line);
        if let Some(errs) = result.get("errors").and_then(Value::as_array) {
            self.csv_diagnostics = errs
                .iter()
                .filter_map(Value::as_str)
                .map(sanitize_single_line)
                .collect();
        }
        self.load_state = SpaceLoadState::Ready;
    }

    fn project_dry_run_evaluation(&mut self, result: &Value) {
        self.dry_run = Some(DryRunSummary {
            draft_id: result
                .get("draft_id")
                .and_then(Value::as_str)
                .map_or_else(|| String::from("draft"), sanitize_single_line),
            step_id: result
                .get("step_id")
                .and_then(Value::as_str)
                .map(sanitize_single_line),
            run_id: result
                .get("run_id")
                .and_then(Value::as_str)
                .map(sanitize_single_line),
            target: result
                .get("target")
                .and_then(Value::as_str)
                .map_or_else(|| String::from("fixture"), sanitize_single_line),
            verdict: result
                .get("verdict")
                .and_then(Value::as_str)
                .map_or_else(|| String::from("pending"), sanitize_single_line),
            detail: result
                .get("detail")
                .and_then(Value::as_str)
                .map_or_else(String::new, sanitize_single_line),
            revision: Revision::new(result.get("revision").and_then(Value::as_u64).unwrap_or(0)),
        });
        self.load_state = SpaceLoadState::Ready;
    }

    fn project_workflow_draft(&mut self, result: &Value) {
        if let Some(id) = result.get("draft_id").and_then(Value::as_str) {
            self.workflow_draft.draft_id = Some(sanitize_single_line(id));
        }
        if let Some(rev) = result.get("revision").and_then(Value::as_u64) {
            self.workflow_draft.draft_revision = Revision::new(rev);
        }
        if let Some(text) = result.get("text").and_then(Value::as_str) {
            text.clone_into(&mut self.workflow_draft.draft_text);
        }
        self.load_state = SpaceLoadState::Ready;
    }

    fn project_workflow_validation(&mut self, result: &Value) {
        self.workflow_draft.validation_report_id = result
            .get("validation_report_id")
            .and_then(Value::as_str)
            .map(sanitize_single_line);
        self.workflow_draft.normalized_digest = result
            .get("normalized_digest")
            .and_then(Value::as_str)
            .map(sanitize_single_line);
        if let Some(st) = result.get("status").and_then(Value::as_str) {
            self.workflow_draft.validation_status = sanitize_single_line(st);
        }
        self.load_state = SpaceLoadState::Ready;
    }
}

fn refresh_automations(state: &mut TuiState, transport: Transport<'_>) {
    let project_id = state.spaces.overview.selected_project;
    let sent = request_query(
        transport,
        OperationName::SearchAutomations,
        project_id,
        Map::new(),
    );
    let _ = request_query(
        transport,
        OperationName::ListGuidedTemplates,
        None,
        Map::new(),
    );
    if sent {
        state.spaces.automations.load_state = SpaceLoadState::Loading;
        state.status_line = String::from("Automations : recherche du catalogue...");
    } else {
        state.status_line =
            String::from("Transport indisponible : recherche Automations non émise");
    }
}

fn queue_create_or_save_draft(state: &mut TuiState, create: bool) {
    let Some(project_id) = state.spaces.overview.selected_project else {
        state.status_line = String::from("Create/SaveWorkflowDraft requiert un projet sélectionné");
        return;
    };
    let draft = &state.spaces.automations.workflow_draft;
    if create || draft.draft_id.is_none() {
        let draft_id = crate::backend::fresh_uuid();
        let mut payload = Map::new();
        payload.insert(
            String::from("source"),
            json!({ "kind": "text", "text": draft.draft_text }),
        );
        let confirm = PendingConfirmation::new(
            OperationName::CreateWorkflowDraft,
            draft_id.to_string(),
            "Créer un brouillon de workflow manuel (texte brut conservé sans exécution)",
            Some(project_id),
            draft_id,
            Revision::INITIAL,
            payload,
        )
        .with_tag("create_workflow_draft");
        state.status_line = confirm.banner_line();
        state.spaces.automations.pending_confirm = Some(confirm);
        return;
    }

    let Some(draft_id_str) = draft.draft_id.clone() else {
        return;
    };
    let aggregate_id = resolve_aggregate_id(Some(&draft_id_str), Some(project_id));
    let mut payload = Map::new();
    payload.insert(
        String::from("text"),
        Value::String(draft.draft_text.clone()),
    );
    let confirm = PendingConfirmation::new(
        OperationName::SaveWorkflowDraft,
        draft_id_str,
        "Enregistrer la nouvelle révision du brouillon workflow",
        Some(project_id),
        aggregate_id,
        draft.draft_revision,
        payload,
    );
    state.status_line = confirm.banner_line();
    state.spaces.automations.pending_confirm = Some(confirm);
}

fn queue_validate_workflow_draft(state: &mut TuiState) {
    let Some(project_id) = state.spaces.overview.selected_project else {
        state.status_line =
            String::from("ValidateWorkflowDraft requiert un projet et un brouillon ('n')");
        return;
    };
    let draft = &state.spaces.automations.workflow_draft;
    let Some(draft_id) = draft.draft_id.clone() else {
        state.status_line =
            String::from("ValidateWorkflowDraft requiert d'abord CreateWorkflowDraft ('n')");
        return;
    };
    let aggregate_id = resolve_aggregate_id(Some(&draft_id), Some(project_id));
    let mut payload = Map::new();
    payload.insert(String::from("draft_id"), Value::String(draft_id.clone()));
    payload.insert(
        String::from("draft_revision"),
        Value::from(draft.draft_revision.as_u64().max(1)),
    );
    payload.insert(String::from("catalogue_snapshot_ref"), Value::Null);
    let confirm = PendingConfirmation::new(
        OperationName::ValidateWorkflowDraft,
        draft_id,
        "Compiler et produire un rapport WorkflowValidationProjection sans exécuter de run",
        Some(project_id),
        aggregate_id,
        draft.draft_revision,
        payload,
    );
    state.status_line = confirm.banner_line();
    state.spaces.automations.pending_confirm = Some(confirm);
}

fn queue_publish_workflow_version(state: &mut TuiState) {
    let Some(project_id) = state.spaces.overview.selected_project else {
        state.status_line = String::from("PublishWorkflowVersion requiert un projet sélectionné");
        return;
    };
    let draft = &state.spaces.automations.workflow_draft;
    let (Some(draft_id), Some(report_id), Some(digest)) = (
        draft.draft_id.clone(),
        draft.validation_report_id.clone(),
        draft.normalized_digest.clone(),
    ) else {
        state.status_line = String::from(
            "PublishWorkflowVersion requiert un rapport valide issu de ValidateWorkflowDraft ('b')",
        );
        return;
    };
    let aggregate_id = resolve_aggregate_id(Some(&draft_id), Some(project_id));
    let mut payload = Map::new();
    payload.insert(String::from("draft_id"), Value::String(draft_id));
    payload.insert(
        String::from("draft_revision"),
        Value::from(draft.draft_revision.as_u64().max(1)),
    );
    payload.insert(
        String::from("validation_report_id"),
        Value::String(report_id),
    );
    payload.insert(String::from("normalized_digest"), Value::String(digest));
    payload.insert(
        String::from("workflow_id"),
        Value::String(draft.workflow_id.clone()),
    );
    payload.insert(String::from("expected_previous_version"), Value::from(0u64));

    let confirm = PendingConfirmation::new(
        OperationName::PublishWorkflowVersion,
        draft.workflow_id.clone(),
        "Publier une version immuable du workflow validé",
        Some(project_id),
        aggregate_id,
        draft.draft_revision,
        payload,
    );
    state.status_line = confirm.banner_line();
    state.spaces.automations.pending_confirm = Some(confirm);
}

fn queue_dry_run_evaluation(state: &mut TuiState) {
    let Some(tpl) = state.spaces.automations.current_template().cloned() else {
        state.status_line = String::from("Aucun gabarit Q-20 sélectionné pour dry-run");
        return;
    };
    let project_id: Option<ProjectId> = state.spaces.overview.selected_project;
    let draft = &state.spaces.automations.workflow_draft;
    let draft_id_opt = draft
        .draft_id
        .as_deref()
        .and_then(|s| s.parse::<Uuid>().ok())
        .filter(|u| !u.is_nil());
    let aggregate_id = draft_id_opt.unwrap_or_else(|| resolve_aggregate_id(None, project_id));
    let expected_rev = if draft_id_opt.is_some() {
        draft.draft_revision
    } else {
        state.draft_base_revision
    };
    let automation_mode = if tpl.model_policy == AutomationModelPolicy::Forbidden.as_str() {
        "replay"
    } else {
        "supervised"
    };
    let mut payload = Map::new();
    payload.insert(
        String::from("draft_id"),
        Value::String(aggregate_id.to_string()),
    );
    payload.insert(
        String::from("draft_revision"),
        Value::from(expected_rev.as_u64().max(1)),
    );
    payload.insert(String::from("template_id"), Value::String(tpl.id.clone()));
    payload.insert(
        String::from("automation_mode"),
        Value::String(String::from(automation_mode)),
    );
    payload.insert(
        String::from("target"),
        Value::String(String::from("fixture")),
    );
    payload.insert(
        String::from("model_policy"),
        Value::String(tpl.model_policy),
    );
    let confirm = PendingConfirmation::new(
        OperationName::EvaluateAutomationDraft,
        tpl.id,
        "Évaluer en dry-run sur cible fixture sans effet réel ni StartRun",
        project_id,
        aggregate_id,
        expected_rev,
        payload,
    );
    state.status_line = confirm.banner_line();
    state.spaces.automations.pending_confirm = Some(confirm);
}

fn queue_accept_human_checkpoint(state: &mut TuiState) {
    let Some(eval) = state.spaces.automations.dry_run.clone() else {
        state.status_line =
            String::from("Aucun checkpoint humain en attente (AUTOMATION_HUMAN_STEP_REQUIRED)");
        return;
    };
    let Some(step_uuid) = eval
        .step_id
        .as_deref()
        .and_then(|s| s.parse::<Uuid>().ok())
        .filter(|u| !u.is_nil())
    else {
        state.status_line =
            String::from("AcceptStep bloqué : aucun step_id UUID valide dans le dernier dry-run");
        return;
    };
    let mut payload = Map::new();
    payload.insert(
        String::from("step_id"),
        Value::String(step_uuid.to_string()),
    );
    if let Some(rid) = eval
        .run_id
        .as_deref()
        .and_then(|s| s.parse::<Uuid>().ok())
        .filter(|u| !u.is_nil())
    {
        payload.insert(String::from("run_id"), Value::String(rid.to_string()));
    }
    payload.insert(String::from("step_attempt"), Value::from(1u64));
    payload.insert(
        String::from("reason"),
        Value::String(String::from("AUTOMATION_HUMAN_STEP_REQUIRED")),
    );
    let project_id: Option<ProjectId> = state.spaces.overview.selected_project;
    let confirm = PendingConfirmation::new(
        OperationName::AcceptStep,
        step_uuid.to_string(),
        "Accepter explicitement l'étape humaine suspendue (AcceptStep)",
        project_id,
        step_uuid,
        eval.revision,
        payload,
    );
    state.status_line = confirm.banner_line();
    state.spaces.automations.pending_confirm = Some(confirm);
}

fn open_workflow_draft_editor(state: &mut TuiState) {
    let mut ed = TuiEditor::new(&state.spaces.automations.workflow_draft.draft_text);
    ed.move_to_end();
    state.editor = ed;
    state.spaces.automations.pane = AutomationsPane::DraftsAndCsv;
    state.focus = FocusPane::Editor;
    state.mode = InputMode::Editing;
    state.status_line =
        String::from("Workflows : édition brouillon (Esc: retour, brouillon conservé sans envoi)");
}

fn open_csv_repair_modal(state: &mut TuiState) {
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
}

/// Dessine la sous-vue `Automations` (Q-20, Replay `forbidden` vs Supervision `allowed_bounded`, `CSV`).
pub(crate) fn draw(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let Some((hdr, body, hints)) = split_space_frame(area) else {
        return;
    };
    let auto = &state.spaces.automations;
    let caps = &state.capabilities;

    draw_space_header_bar(
        frame,
        hdr,
        "Workflows / Automations Q-20",
        "Replay forbidden vs Supervision par blocs & Brouillons",
        &auto.load_state,
        caps,
    );

    let tpl_rows: Vec<String> = auto
        .templates
        .iter()
        .map(|tpl| {
            let rec = if tpl.recommended_default {
                "[DEFAUT] "
            } else {
                ""
            };
            format!("{rec}{} [{}]", tpl.id, tpl.model_policy)
        })
        .collect();
    let csv_lines = draft_csv_lines(auto, caps.ascii_only);
    let eval_lines = dry_run_lines(auto, caps.ascii_only);

    if area.width >= 100 {
        draw_wide(frame, body, state, &tpl_rows, csv_lines, eval_lines);
    } else {
        draw_narrow(frame, body, state, &tpl_rows, csv_lines, eval_lines);
    }

    draw_hints_bar(
        frame,
        hints,
        "v/Esc: Runs · h/l/Tab: panneau · e: éditer · n/w/b/p: Draft/Save/Val/Pub · d: dry-run · c: AcceptStep · C: Corriger CSV",
        caps,
    );
}

fn draw_wide(
    frame: &mut Frame<'_>,
    body: Rect,
    state: &TuiState,
    tpl_rows: &[String],
    csv_lines: Vec<Line<'static>>,
    eval_lines: Vec<Line<'static>>,
) {
    let auto = &state.spaces.automations;
    let caps = &state.capabilities;
    let (left, center, right) =
        split_wide_columns(body, state.inspector_open, (36, 32, 32), (48, 52));
    if let Some(area) = left {
        draw_selectable_list(
            frame,
            area,
            &SelectableList {
                title: " Catalogue Q-20 (6 templates) ",
                rows: tpl_rows,
                selected: auto.selected_template,
                focused: auto.pane == AutomationsPane::TemplatesQ20,
                empty_label: "(catalogue vide)",
            },
            caps,
        );
    }
    if let Some(area) = center {
        draw_text_panel(
            frame,
            area,
            " Brouillon Workflow & Données CSV ",
            csv_lines,
            auto.pane == AutomationsPane::DraftsAndCsv,
            caps,
        );
    }
    if let Some(area) = right {
        draw_text_panel(
            frame,
            area,
            " Dry-Run & Checkpoints ",
            eval_lines,
            auto.pane == AutomationsPane::DryRunAndCheckpoints,
            caps,
        );
    }
}

fn draw_narrow(
    frame: &mut Frame<'_>,
    body: Rect,
    state: &TuiState,
    tpl_rows: &[String],
    csv_lines: Vec<Line<'static>>,
    eval_lines: Vec<Line<'static>>,
) {
    let auto = &state.spaces.automations;
    let caps = &state.capabilities;
    match auto.pane {
        AutomationsPane::TemplatesQ20 => draw_selectable_list(
            frame,
            body,
            &SelectableList {
                title: " Catalogue Q-20 (6 templates) ",
                rows: tpl_rows,
                selected: auto.selected_template,
                focused: true,
                empty_label: "(catalogue vide)",
            },
            caps,
        ),
        AutomationsPane::DraftsAndCsv => {
            draw_text_panel(
                frame,
                body,
                " Brouillon Workflow & Données CSV ",
                csv_lines,
                true,
                caps,
            );
        }
        AutomationsPane::DryRunAndCheckpoints => {
            draw_text_panel(
                frame,
                body,
                " Dry-Run & Checkpoints ",
                eval_lines,
                true,
                caps,
            );
        }
    }
}

fn format_q20_template_text(tpl: &GuidedTemplateEntry, ascii: bool) -> (String, String) {
    let builtin_title = Q20_CATALOG
        .iter()
        .any(|c| c.id == tpl.id && c.summary == tpl.title);
    let builtin_details = Q20_CATALOG
        .iter()
        .any(|c| c.id == tpl.id && c.details == tpl.details);
    let title = if builtin_title {
        ascii_fold_opt(ascii, &tpl.title)
    } else {
        tpl.title.clone()
    };
    let details = if builtin_details {
        ascii_fold_opt(ascii, &tpl.details)
    } else {
        tpl.details.clone()
    };
    (title, details)
}

fn draft_csv_lines(auto: &AutomationsState, ascii: bool) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if let Some(tpl) = auto.current_template() {
        let policy_desc = if tpl.model_policy == AutomationModelPolicy::Forbidden.as_str() {
            AutomationModelPolicy::Forbidden.label_for(ascii)
        } else {
            AutomationModelPolicy::AllowedBounded.label_for(ascii)
        };
        let (title, details) = format_q20_template_text(tpl, ascii);
        let mod_lbl = ascii_fold_opt(ascii, "Modèle");
        lines.push(Line::from(format!("{mod_lbl} : {}", tpl.id)));
        lines.push(Line::from(title));
        lines.push(Line::from(format!("Politique : {policy_desc}")));
        lines.push(Line::from(details));
    } else {
        lines.push(Line::from("Catalogue Q-20 vide"));
    }
    let val_status = if auto.workflow_draft.validation_status == "non validé" {
        ascii_fold_opt(ascii, "non validé")
    } else {
        auto.workflow_draft.validation_status.clone()
    };
    let not_created = ascii_fold_opt(ascii, "non créé");
    lines.push(Line::from(format!(
        "Draft F006 : {} (rev {}, validation: {val_status})",
        auto.workflow_draft
            .draft_id
            .as_deref()
            .unwrap_or(&not_created),
        auto.workflow_draft.draft_revision.as_u64(),
    )));
    let csv_lbl = ascii_fold_opt(ascii, "Révision CSV");
    let no_csv = ascii_fold_opt(ascii, "aucune donnée importée (zéro conversion LLM cachée)");
    lines.push(Line::from(format!(
        "{csv_lbl} : {}",
        auto.csv_revision_digest.as_deref().unwrap_or(&no_csv)
    )));
    lines.push(Line::from(format!(
        "ID révision CSV : {}",
        auto.csv_revision_id.as_deref().unwrap_or("non fourni")
    )));
    lines.extend(csv_validation_report_lines(
        auto.csv_validation_report.as_ref(),
        ascii,
    ));
    for err in auto.csv_diagnostics.iter().take(4) {
        lines.push(Line::from(format!("  CSV err: {err}")));
    }
    let pub_lbl = ascii_fold_opt(ascii, "Procédures publiées lues");
    lines.push(Line::from(format!(
        "{pub_lbl} : {}",
        auto.published_automations.len()
    )));
    lines
}

pub(crate) fn csv_validation_report_lines(
    report: Option<&Value>,
    ascii: bool,
) -> Vec<Line<'static>> {
    let Some(report) = report.filter(|value| value.is_object()) else {
        return vec![Line::from("Rapport CSV : non fourni")];
    };
    let text = |value: &Value, key| {
        value.get(key).map_or_else(
            || String::from("non fourni"),
            |value| {
                value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_owned)
            },
        )
    };
    let empty = Value::Null;
    let binding = report.get("validated_binding").unwrap_or(&empty);
    [
        format!("Rapport CSV : {}", text(report, "evaluation_report_id")),
        format!("Verdict natif : {}", text(report, "result")),
        format!(
            "Version automatisation : {}",
            text(binding, "automation_version_id")
        ),
        format!(
            "Mode du rapport : {} · modèle {}",
            text(binding, "automation_mode"),
            text(binding, "model_policy")
        ),
        format!("Politique validation : {}", text(report, "judge_policy")),
        format!(
            "Sujet : {} / {}",
            text(report, "subject_kind"),
            text(report, "subject_id")
        ),
        format!("Empreinte rapport : {}", text(report, "content_hash")),
        format!(
            "Rapport schéma {} · liaison schéma {} · date(ms) {}",
            text(report, "schema_version"),
            text(binding, "schema_version"),
            text(report, "created_at_ms")
        ),
    ]
    .into_iter()
    .map(|line| Line::from(ascii_fold_opt(ascii, &sanitize_single_line(&line))))
    .collect()
}

fn dry_run_lines(auto: &AutomationsState, ascii: bool) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if let Some(tpl) = auto.current_template() {
        let is_forbidden = tpl.model_policy == AutomationModelPolicy::Forbidden.as_str();
        lines.push(Line::from(format!(
            "Mode : {}",
            if is_forbidden {
                AutomationModelPolicy::Forbidden.label_for(ascii)
            } else {
                AutomationModelPolicy::AllowedBounded.label_for(ascii)
            }
        )));
        lines.push(Line::from(if is_forbidden {
            ascii_fold_opt(
                ascii,
                "Replay : 0 appel modèle, 0 agent requis, pool partagé 5/50",
            )
        } else {
            ascii_fold_opt(
                ascii,
                "Supervision : blocs bornés + ObservationReport + leader_decision + AcceptStep",
            )
        }));
    }
    let dash = if ascii { "--" } else { "—" };
    if let Some(eval) = &auto.dry_run {
        lines.push(Line::from(format!(
            "Dry-run {} (cible {}, step {}) : {} {dash} {}",
            eval.draft_id,
            eval.target,
            eval.step_id.as_deref().unwrap_or("-"),
            eval.verdict,
            eval.detail
        )));
    } else {
        lines.push(Line::from(ascii_fold_opt(
            ascii,
            "Dry-run : aucun résultat (d: EvaluateAutomationDraft)",
        )));
    }
    if let Some(confirm) = &auto.pending_confirm {
        lines.push(Line::from(confirm.banner_line_for(ascii)));
    }
    if let Some(tracked) = &auto.tracked_command {
        lines.push(Line::from(tracked.status_line_for(ascii)));
    }
    lines
}

/// Lignes de `Automations` en mode lecture linéaire accessible.
pub(crate) fn linear_lines(state: &TuiState) -> Vec<Line<'static>> {
    let auto = &state.spaces.automations;
    let ascii = state.capabilities.ascii_only;
    let dash = if ascii { "--" } else { "—" };
    let mut lines = vec![Line::from(format!(
        "Catalogue Q-20 : {} templates",
        auto.templates.len()
    ))];
    for (idx, tpl) in auto.templates.iter().enumerate() {
        let mark = if idx == auto.selected_template {
            "> "
        } else {
            "  "
        };
        let (title, _) = format_q20_template_text(tpl, ascii);
        lines.push(Line::from(format!(
            "{mark}{} [{}] {dash} {title}",
            tpl.id, tpl.model_policy
        )));
    }
    lines.extend(draft_csv_lines(auto, ascii));
    lines.extend(dry_run_lines(auto, ascii));
    lines
}

#[cfg(test)]
mod validation_report_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn t_v2_tui_csv_validation_report_is_observed_and_cleared() {
        let mut auto = AutomationsState::default();
        auto.project_data_revision(&json!({
            "data_revision_id":"dr-exact",
            "content_hash":"sha256:data",
            "validation_report":{
                "schema_version":1,
                "evaluation_report_id":"aer-data-exact",
                "subject_kind":"automation_data_revision",
                "subject_id":"dr-exact",
                "judge_policy":"deterministic.csv.v1",
                "result":"invalid",
                "content_hash":"sha256:report",
                "created_at_ms":42,
                "validated_binding":{
                    "schema_version":1,
                    "automation_version_id":"av-exact",
                    "automation_mode":"replay",
                    "model_policy":"forbidden"
                }
            }
        }));
        let backend = ratatui::backend::TestBackend::new(160, 28);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| {
                frame.render_widget(
                    ratatui::widgets::Paragraph::new(draft_csv_lines(&auto, false)),
                    frame.area(),
                );
            })
            .unwrap();
        let screen = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>();
        for expected in [
            "dr-exact",
            "aer-data-exact",
            "av-exact",
            "replay",
            "forbidden",
            "invalid",
            "sha256:report",
        ] {
            assert!(screen.contains(expected), "{expected}: {screen}");
        }
        auto.project_data_revision(&json!({
            "data_revision_id":"dr-other","content_hash":"sha256:other","validation_report":null
        }));
        let text = draft_csv_lines(&auto, false)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!text.contains("aer-data-exact"));
        assert!(text.contains("Rapport CSV : non fourni"));
    }
}

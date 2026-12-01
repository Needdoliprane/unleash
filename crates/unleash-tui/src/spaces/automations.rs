// SPDX-License-Identifier: Apache-2.0
//! Sous-vue `Automations` intégrée dans `Space::Workflows` (`PAR-AUTOMATION-01..04`,
//! `PAR-WORKFLOWS-01..04`) : catalogue `Q-20` (6 templates dont `template.reconcile-csv`),
//! validation de données `CSV` immuables, évaluation `dry-run` explicite et distinction stricte
//! entre Replay sans modèle (`model_policy=forbidden`) et Supervision par blocs (`allowed_bounded` +
//! checkpoints + reprise étape humaine via `AcceptStep`).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;
use serde_json::{Map, Value};
use unleash_domain::{ProjectId, Revision};
use unleash_protocol::OperationName;

use crate::backend::BackendUpdate;
use crate::sanitize::sanitize_single_line;
use crate::spaces::theme::{
    CommandTarget, DispatchAttempt, SelectableList, SpaceLoadState, TrackedMutation,
    dispatch_tracked_command, draw_hints_bar, draw_selectable_list, draw_space_header_bar,
    draw_text_panel, format_ipc_error, move_index, request_query, resolve_aggregate_id,
    split_space_frame, split_wide_columns,
};
use crate::spaces::{KeyFlow, Transport};
use crate::state::TuiState;

/// Panneau actif dans la sous-vue `Automations`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AutomationsPane {
    /// Catalogue `Q-20` (6 gabarits dont `template.reconcile-csv`).
    #[default]
    TemplatesQ20,
    /// Brouillons et révisions de données `CSV`.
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
}

/// Les 6 templates `Q-20` canoniques (`guided-automation-experience.md`).
pub const Q20_CATALOG: [CatalogTemplateQ20; 6] = [
    CatalogTemplateQ20 {
        id: "template.reconcile-csv",
        summary: "Rapprocher deux exports CSV (GEN-03) · demo.reconcile.csv",
        policy: AutomationModelPolicy::Forbidden,
        default_recommended: true,
        details: "Recommandé par défaut · 0 dépôt, 0 agent, 0 appel modèle",
    },
    CatalogTemplateQ20 {
        id: "template.replay-rows",
        summary: "Rejouer une procédure publiée ligne par ligne (profil v1.2 for_each)",
        policy: AutomationModelPolicy::Forbidden,
        default_recommended: false,
        details: "Requiert procédure publiée (et runtime navigateur si cible web)",
    },
    CatalogTemplateQ20 {
        id: "template.supervised-report",
        summary: "Rapport avec revue de bloc (GEN-05) · demo.supervised.report",
        policy: AutomationModelPolicy::AllowedBounded,
        default_recommended: false,
        details: "Checkpoints déclarés · plafond 1 appel / 1 USD · requiert fournisseur",
    },
    CatalogTemplateQ20 {
        id: "template.learn-browser",
        summary: "Apprentissage procédure navigateur (GEN-01/02) · LearnAutomation",
        policy: AutomationModelPolicy::AllowedBounded,
        default_recommended: false,
        details: "Budget conception 2 USD · requiert fournisseur et runtime navigateur",
    },
    CatalogTemplateQ20 {
        id: "template.dev-merge-only",
        summary: "Développer puis intégrer (workflow.merge-only)",
        policy: AutomationModelPolicy::AllowedBounded,
        default_recommended: false,
        details: "Requiert dépôt enregistré · aucun test/audit non demandé",
    },
    CatalogTemplateQ20 {
        id: "template.dev-feature",
        summary: "Feature parallèle et intégration décidée (workflow.feature)",
        policy: AutomationModelPolicy::AllowedBounded,
        default_recommended: false,
        details: "Requiert dépôt enregistré",
    },
];

/// Résultat d'évaluation `dry-run` ou de validation de données `CSV`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DryRunSummary {
    /// Identifiant du draft évalué.
    pub draft_id: String,
    /// Cible déclarée (`fixture`, `test`, `live`).
    pub target: String,
    /// Verdict (`ready`, `invalid_csv`, `waiting_evidence`).
    pub verdict: String,
    /// Raison ou code (`AUTOMATION_HUMAN_STEP_REQUIRED`, etc.).
    pub detail: String,
    /// Révision attendue pour `EvaluateAutomationDraft` / `AcceptStep`.
    pub revision: Revision,
}

/// État complet de la sous-vue `Automations` (Q-20, CSV, Replay vs Supervision).
#[derive(Debug)]
pub struct AutomationsState {
    /// État de projection.
    pub load_state: SpaceLoadState,
    /// Panneau focalisé.
    pub pane: AutomationsPane,
    /// Index sélectionné dans `Q20_CATALOG`.
    pub selected_template: usize,
    /// Procédures publiées lues par `SearchAutomations`.
    pub published_automations: Vec<String>,
    /// Résumé de révision de données `CSV` (`GetAutomationDataRevision`).
    pub csv_revision_digest: Option<String>,
    /// Diagnostics de lignes/colonnes `CSV` (sans correction LLM cachée).
    pub csv_diagnostics: Vec<String>,
    /// Dernière évaluation `dry-run` ou checkpoint humain en attente.
    pub dry_run: Option<DryRunSummary>,
    /// Dernière commande suivie.
    pub tracked_command: Option<TrackedMutation>,
}

impl Default for AutomationsState {
    fn default() -> Self {
        Self {
            load_state: SpaceLoadState::Ready,
            pane: AutomationsPane::TemplatesQ20,
            selected_template: 0,
            published_automations: Vec::new(),
            csv_revision_digest: None,
            csv_diagnostics: Vec::new(),
            dry_run: None,
            tracked_command: None,
        }
    }
}

impl AutomationsState {
    /// Gère les touches propres à la sous-vue `Automations`.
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
        let auto = &mut state.spaces.automations;
        match key.code {
            KeyCode::Right | KeyCode::Char('l') => {
                auto.pane = auto.pane.next();
                KeyFlow::Handled
            }
            KeyCode::Left | KeyCode::Char('h') => {
                auto.pane = auto.pane.prev();
                KeyFlow::Handled
            }
            KeyCode::Down | KeyCode::Char('j') => {
                move_index(&mut auto.selected_template, Q20_CATALOG.len(), true);
                KeyFlow::Handled
            }
            KeyCode::Up | KeyCode::Char('k') => {
                move_index(&mut auto.selected_template, Q20_CATALOG.len(), false);
                KeyFlow::Handled
            }
            KeyCode::Char('r') => {
                let project_id = state.spaces.overview.selected_project;
                let sent = request_query(
                    transport,
                    OperationName::SearchAutomations,
                    project_id,
                    Map::new(),
                );
                if sent {
                    state.spaces.automations.load_state = SpaceLoadState::Loading;
                    state.status_line = String::from("Automations : recherche du catalogue…");
                } else {
                    state.status_line =
                        String::from("Transport indisponible : recherche Automations non émise");
                }
                KeyFlow::Handled
            }
            KeyCode::Char('d') => {
                run_dry_run_evaluation(state, transport);
                KeyFlow::Handled
            }
            KeyCode::Char('c') => {
                accept_human_checkpoint(state, transport);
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
            OperationName::SearchAutomations => {
                if let Some(arr) = result
                    .get("items")
                    .and_then(Value::as_array)
                    .or_else(|| result.as_array())
                {
                    self.published_automations = arr
                        .iter()
                        .filter_map(|item| item.get("automation_id").and_then(Value::as_str))
                        .map(sanitize_single_line)
                        .collect();
                    self.load_state = SpaceLoadState::Ready;
                }
                None
            }
            OperationName::GetAutomationDataRevision => {
                self.csv_revision_digest = result
                    .get("digest")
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
                None
            }
            OperationName::GetAutomationEvaluation => {
                self.dry_run = Some(DryRunSummary {
                    draft_id: result
                        .get("draft_id")
                        .and_then(Value::as_str)
                        .map_or_else(|| String::from("draft"), sanitize_single_line),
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
                    revision: Revision::new(
                        result.get("revision").and_then(Value::as_u64).unwrap_or(0),
                    ),
                });
                self.load_state = SpaceLoadState::Ready;
                None
            }
            _ => None,
        }
    }
}

fn run_dry_run_evaluation(state: &mut TuiState, transport: Transport<'_>) {
    let tpl = Q20_CATALOG
        .get(state.spaces.automations.selected_template)
        .unwrap_or(&Q20_CATALOG[0]);
    let mut payload = Map::new();
    payload.insert(
        String::from("template_id"),
        Value::String(tpl.id.to_owned()),
    );
    payload.insert(
        String::from("target"),
        Value::String(String::from("fixture")),
    );
    payload.insert(
        String::from("model_policy"),
        Value::String(tpl.policy.as_str().to_owned()),
    );
    let project_id: Option<ProjectId> = state.spaces.overview.selected_project;
    let aggregate_id = resolve_aggregate_id(None, project_id);
    match dispatch_tracked_command(
        &state.connection,
        state.authority_generation,
        state.spaces.automations.tracked_command.as_ref(),
        transport,
        CommandTarget {
            operation: OperationName::EvaluateAutomationDraft,
            label: tpl.id.to_owned(),
            project_id,
            aggregate_id,
            expected_revision: state.draft_base_revision,
        },
        payload,
    ) {
        DispatchAttempt::Sent(tracked) => {
            state.status_line = tracked.status_line();
            state.spaces.automations.tracked_command = Some(*tracked);
        }
        DispatchAttempt::Blocked(reason) => state.status_line = reason,
    }
}

fn accept_human_checkpoint(state: &mut TuiState, transport: Transport<'_>) {
    let Some(eval) = state.spaces.automations.dry_run.clone() else {
        state.status_line =
            String::from("Aucun checkpoint humain en attente (AUTOMATION_HUMAN_STEP_REQUIRED)");
        return;
    };
    let mut payload = Map::new();
    payload.insert(
        String::from("step_reason"),
        Value::String(String::from("AUTOMATION_HUMAN_STEP_REQUIRED")),
    );
    let project_id: Option<ProjectId> = state.spaces.overview.selected_project;
    let aggregate_id = resolve_aggregate_id(Some(&eval.draft_id), project_id);
    match dispatch_tracked_command(
        &state.connection,
        state.authority_generation,
        state.spaces.automations.tracked_command.as_ref(),
        transport,
        CommandTarget {
            operation: OperationName::AcceptStep,
            label: eval.draft_id,
            project_id,
            aggregate_id,
            expected_revision: eval.revision,
        },
        payload,
    ) {
        DispatchAttempt::Sent(tracked) => {
            state.status_line = tracked.status_line();
            state.spaces.automations.tracked_command = Some(*tracked);
        }
        DispatchAttempt::Blocked(reason) => state.status_line = reason,
    }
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
        "Replay forbidden vs Supervision par blocs",
        &auto.load_state,
        caps,
    );

    let tpl_rows: Vec<String> = Q20_CATALOG
        .iter()
        .map(|tpl| {
            let rec = if tpl.default_recommended {
                "[DEFAUT] "
            } else {
                ""
            };
            format!("{rec}{} [{}]", tpl.id, tpl.policy.as_str())
        })
        .collect();
    let csv_lines = draft_csv_lines(auto);
    let eval_lines = dry_run_lines(auto);

    if area.width >= 100 {
        draw_wide(frame, body, state, &tpl_rows, csv_lines, eval_lines);
    } else {
        draw_narrow(frame, body, state, &tpl_rows, csv_lines, eval_lines);
    }

    draw_hints_bar(
        frame,
        hints,
        "v/Esc: Workflows Runs · h/l: panneau · j/k: gabarit · d: dry-run · c: AcceptStep · r: catalogue",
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
            " Données CSV & Catalogue ",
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
                " Données CSV & Catalogue ",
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

fn draft_csv_lines(auto: &AutomationsState) -> Vec<Line<'static>> {
    let tpl = Q20_CATALOG
        .get(auto.selected_template)
        .unwrap_or(&Q20_CATALOG[0]);
    let mut lines = vec![
        Line::from(format!("Modèle : {}", tpl.id)),
        Line::from(tpl.summary.to_owned()),
        Line::from(format!("Politique : {}", tpl.policy.label())),
        Line::from(tpl.details.to_owned()),
        Line::from(format!(
            "Révision CSV : {}",
            auto.csv_revision_digest
                .as_deref()
                .unwrap_or("aucune donnée importée (zéro conversion LLM cachée)")
        )),
    ];
    for err in auto.csv_diagnostics.iter().take(4) {
        lines.push(Line::from(format!("  CSV err: {err}")));
    }
    lines.push(Line::from(format!(
        "Procédures publiées lues : {}",
        auto.published_automations.len()
    )));
    lines
}

fn dry_run_lines(auto: &AutomationsState) -> Vec<Line<'static>> {
    let tpl = Q20_CATALOG
        .get(auto.selected_template)
        .unwrap_or(&Q20_CATALOG[0]);
    let mut lines = vec![
        Line::from(format!("Mode : {}", tpl.policy.label())),
        Line::from(if tpl.policy == AutomationModelPolicy::Forbidden {
            "Replay : 0 appel modèle, 0 agent requis, pool partagé 5/50"
        } else {
            "Supervision : blocs bornés + ObservationReport + leader_decision + AcceptStep"
        }),
    ];
    if let Some(eval) = &auto.dry_run {
        lines.push(Line::from(format!(
            "Dry-run {} (cible {}) : {} — {}",
            eval.draft_id, eval.target, eval.verdict, eval.detail
        )));
    } else {
        lines.push(Line::from(
            "Dry-run : aucun résultat (d: EvaluateAutomationDraft)",
        ));
    }
    if let Some(tracked) = &auto.tracked_command {
        lines.push(Line::from(tracked.status_line()));
    }
    lines
}

/// Lignes de `Automations` en mode lecture linéaire accessible.
pub(crate) fn linear_lines(state: &TuiState) -> Vec<Line<'static>> {
    let auto = &state.spaces.automations;
    let mut lines = vec![
        Line::from("Espace : Workflows / Automations Q-20"),
        Line::from(format!("Catalogue Q-20 : {} templates", Q20_CATALOG.len())),
    ];
    for (idx, tpl) in Q20_CATALOG.iter().enumerate() {
        let mark = if idx == auto.selected_template {
            "> "
        } else {
            "  "
        };
        lines.push(Line::from(format!(
            "{mark}{} [{}] — {}",
            tpl.id,
            tpl.policy.as_str(),
            tpl.summary
        )));
    }
    lines.extend(draft_csv_lines(auto));
    lines.extend(dry_run_lines(auto));
    lines
}

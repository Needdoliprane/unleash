// SPDX-License-Identifier: Apache-2.0
//! Espace `Reports` (`PAR-REPORTS-01..05`, `PAR-AUTOMATION-06`) : rapports hiérarchiques et
//! résultats par ligne d'automatisation, distinction stricte entre observations, déclarations et
//! jugements, coûts (`estimé` / `engagé` / `confirmé` + inconnu), provenance des preuves et
//! réparation séparée mandatée (`RepairAutomation`).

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
    ConfirmStep, PendingConfirmation, SelectableList, SpaceLoadState, TrackedMutation,
    ascii_fold_opt, draw_hints_bar, draw_selectable_list, draw_space_header_bar, draw_text_panel,
    format_ipc_error, move_index, request_query, resolve_aggregate_id, restore_selection_by_id,
    split_space_frame, split_wide_columns, step_confirmation, step_list_navigation,
};
use crate::spaces::{KeyFlow, Transport};
use crate::state::TuiState;

/// Panneau actif dans `Reports`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReportsPane {
    /// Catalogue des rapports.
    #[default]
    Catalog,
    /// Résultats par ligne, assertions vs logs vs appels modèles.
    RowsAndAssertions,
    /// Preuves, exports et réparation séparée.
    EvidenceAndRepair,
}

impl ReportsPane {
    const fn next(self) -> Self {
        match self {
            Self::Catalog => Self::RowsAndAssertions,
            Self::RowsAndAssertions => Self::EvidenceAndRepair,
            Self::EvidenceAndRepair => Self::Catalog,
        }
    }

    const fn prev(self) -> Self {
        match self {
            Self::Catalog => Self::EvidenceAndRepair,
            Self::RowsAndAssertions => Self::Catalog,
            Self::EvidenceAndRepair => Self::RowsAndAssertions,
        }
    }
}

/// Résumé d'un rapport projeté par `ListReports` / `GetReportSnapshot`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportSummary {
    /// Identifiant du rapport.
    pub report_id: String,
    /// Titre ou mission liée.
    pub title: String,
    /// Verdict (`ok`, `partial`, `ko`, `unknown`).
    pub verdict: String,
    /// Coût estimé / engagé / confirmé.
    pub cost_summary: String,
    /// Révision d'agrégat.
    pub revision: Revision,
}

/// Ligne de résultat d'automatisation (`PAR-AUTOMATION-06`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportRowResult {
    /// Index de la ligne d'entrée.
    pub row_index: usize,
    /// Clé d'entrée.
    pub input_key: String,
    /// Verdict d'assertion (`OK`, `KO`, `OutcomeUnknown`).
    pub verdict: String,
    /// Détail ou preuve associée.
    pub evidence_ref: String,
}

/// État complet de l'espace `Reports`.
#[derive(Debug, Default)]
pub struct ReportsState {
    /// État de projection.
    pub load_state: SpaceLoadState,
    /// Panneau focalisé.
    pub pane: ReportsPane,
    /// Liste des rapports lus.
    pub reports: Vec<ReportSummary>,
    /// Sélection dans `reports`.
    pub selected: usize,
    /// Résultats par ligne du rapport ouvert.
    pub rows: Vec<ReportRowResult>,
    /// Preuves et statuts de fraîcheur.
    pub evidence_notes: Vec<String>,
    /// Demande de confirmation explicite (`ExportReport`, `RepairAutomation`).
    pub pending_confirm: Option<PendingConfirmation>,
    /// Dernière commande suivie (`ExportReport`, `RepairAutomation`, etc.).
    pub tracked_command: Option<TrackedMutation>,
}

impl ReportsState {
    /// Gère les touches propres à `Reports`.
    pub(crate) fn handle_key(
        state: &mut TuiState,
        key: KeyEvent,
        transport: Transport<'_>,
    ) -> KeyFlow {
        if !matches!(
            step_confirmation(
                &mut state.spaces.reports.pending_confirm,
                key,
                &state.connection,
                state.authority_generation,
                &mut state.spaces.reports.tracked_command,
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
        let rep = &mut state.spaces.reports;
        match key.code {
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Tab => {
                rep.pane = rep.pane.next();
                KeyFlow::Handled
            }
            KeyCode::Left | KeyCode::Char('h') | KeyCode::BackTab => {
                rep.pane = rep.pane.prev();
                KeyFlow::Handled
            }
            KeyCode::Down | KeyCode::Char('j') => {
                move_index(&mut rep.selected, rep.reports.len(), true);
                KeyFlow::Handled
            }
            KeyCode::Up | KeyCode::Char('k') => {
                move_index(&mut rep.selected, rep.reports.len(), false);
                KeyFlow::Handled
            }
            KeyCode::Home | KeyCode::End | KeyCode::PageUp | KeyCode::PageDown => {
                let _ = step_list_navigation(&mut rep.selected, rep.reports.len(), key.code);
                KeyFlow::Handled
            }
            KeyCode::Char('r') => {
                let project_id = state.spaces.overview.selected_project;
                if request_query(
                    transport,
                    OperationName::ListReports,
                    project_id,
                    Map::new(),
                ) {
                    state.spaces.reports.load_state = SpaceLoadState::Loading;
                    state.status_line = String::from("Reports : lecture des rapports…");
                } else {
                    state.status_line =
                        String::from("Transport indisponible : lecture Reports non émise");
                }
                KeyFlow::Handled
            }
            KeyCode::Char('x') => {
                queue_report_command(
                    state,
                    OperationName::ExportReport,
                    "Exporter le rapport vers un artefact vérifié",
                );
                KeyFlow::Handled
            }
            KeyCode::Char('p') => {
                queue_report_command(
                    state,
                    OperationName::RepairAutomation,
                    "Créer un nouveau brouillon/job de réparation mandaté",
                );
                KeyFlow::Handled
            }
            _ => KeyFlow::Unhandled,
        }
    }

    /// Projette les réponses backend dans `ReportsState`.
    pub(crate) fn apply_update(&mut self, update: &BackendUpdate) -> Option<String> {
        if let Some(tracked) = self.tracked_command.as_mut()
            && tracked.apply_backend_update(update)
        {
            return Some(tracked.status_line());
        }
        match update {
            BackendUpdate::Connected { .. } => {
                if matches!(self.load_state, SpaceLoadState::Disconnected(_)) {
                    self.load_state = if self.reports.is_empty() {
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
                    OperationName::ListReports
                        | OperationName::GetReportSnapshot
                        | OperationName::CompareReports
                        | OperationName::ReadEvidence
                ) =>
            {
                let msg = format_ipc_error(error);
                self.load_state = SpaceLoadState::Error(msg.clone());
                Some(format!("Reports ({}) : {msg}", operation.as_str()))
            }
            _ => None,
        }
    }

    fn compute_load_state(&self) -> SpaceLoadState {
        if self.reports.is_empty() && self.rows.is_empty() && self.evidence_notes.is_empty() {
            SpaceLoadState::Empty
        } else {
            SpaceLoadState::Ready
        }
    }

    fn project_query(&mut self, operation: OperationName, result: &Value) -> Option<String> {
        match operation {
            OperationName::ListReports => {
                if let Some(arr) = result
                    .get("reports")
                    .or_else(|| result.get("items"))
                    .and_then(Value::as_array)
                    .or_else(|| result.as_array())
                {
                    let previous_id = self.reports.get(self.selected).map(|r| r.report_id.clone());
                    self.reports = arr
                        .iter()
                        .enumerate()
                        .map(|(i, item)| ReportSummary {
                            report_id: item
                                .get("report_id")
                                .and_then(Value::as_str)
                                .map_or_else(|| format!("rep-{i}"), sanitize_single_line),
                            title: item
                                .get("title")
                                .and_then(Value::as_str)
                                .map_or_else(|| format!("Rapport #{i}"), sanitize_single_line),
                            verdict: item
                                .get("verdict")
                                .and_then(Value::as_str)
                                .map_or_else(|| String::from("partial"), sanitize_single_line),
                            cost_summary: item
                                .get("cost_summary")
                                .and_then(Value::as_str)
                                .map_or_else(
                                    || String::from("est./eng./conf. non lus"),
                                    sanitize_single_line,
                                ),
                            revision: Revision::new(
                                item.get("revision").and_then(Value::as_u64).unwrap_or(0),
                            ),
                        })
                        .collect();
                    restore_selection_by_id(
                        &self.reports,
                        previous_id.as_deref(),
                        &mut self.selected,
                        |r| r.report_id.as_str(),
                    );
                    self.load_state = self.compute_load_state();
                }
                None
            }
            OperationName::GetReportSnapshot => {
                if let Some(arr) = result
                    .get("rows")
                    .or_else(|| result.get("items"))
                    .and_then(Value::as_array)
                {
                    self.rows = arr
                        .iter()
                        .enumerate()
                        .map(|(i, item)| ReportRowResult {
                            row_index: i + 1,
                            input_key: item
                                .get("key")
                                .and_then(Value::as_str)
                                .map_or_else(|| format!("ligne-{i}"), sanitize_single_line),
                            verdict: item.get("verdict").and_then(Value::as_str).map_or_else(
                                || String::from("OutcomeUnknown"),
                                sanitize_single_line,
                            ),
                            evidence_ref: item
                                .get("evidence_ref")
                                .and_then(Value::as_str)
                                .map_or_else(|| String::from("aucune"), sanitize_single_line),
                        })
                        .collect();
                    self.load_state = self.compute_load_state();
                }
                None
            }
            OperationName::ReadEvidence => {
                if let Some(summary) = result.get("summary").and_then(Value::as_str) {
                    self.evidence_notes.push(sanitize_single_line(summary));
                    self.load_state = self.compute_load_state();
                }
                None
            }
            _ => None,
        }
    }
}

fn queue_report_command(state: &mut TuiState, op: OperationName, consequence: &str) {
    let Some(rep) = state
        .spaces
        .reports
        .reports
        .get(state.spaces.reports.selected)
        .cloned()
    else {
        state.status_line = String::from("Aucun rapport sélectionné");
        return;
    };
    let report_field = match op {
        OperationName::RepairAutomation => "source_report_id",
        _ => "report_id",
    };
    let mut payload = Map::new();
    payload.insert(
        String::from(report_field),
        Value::String(rep.report_id.clone()),
    );
    let project_id: Option<ProjectId> = state.spaces.overview.selected_project;
    let aggregate_id = resolve_aggregate_id(Some(&rep.report_id), project_id);
    let confirm = PendingConfirmation::new(
        op,
        rep.report_id,
        consequence,
        project_id,
        aggregate_id,
        rep.revision,
        payload,
    );
    state.status_line = confirm.banner_line();
    state.spaces.reports.pending_confirm = Some(confirm);
}

/// Dessine l'espace `Reports` (`120x40` multi-panneaux, `80x24` compact).
pub(crate) fn draw(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let Some((hdr, body, hints)) = split_space_frame(area) else {
        return;
    };
    let rep = &state.spaces.reports;
    let caps = &state.capabilities;

    draw_space_header_bar(
        frame,
        hdr,
        "Reports",
        "Rapports, Résultats par ligne, Preuves & Réparations",
        &rep.load_state,
        caps,
    );

    let rep_rows: Vec<String> = rep
        .reports
        .iter()
        .map(|r| {
            format!(
                "{} [{}] {} ({})",
                r.report_id, r.verdict, r.title, r.cost_summary
            )
        })
        .collect();
    let row_lines = assertion_lines(rep, caps.ascii_only);
    let ev_lines = evidence_lines(rep, caps.ascii_only);

    if area.width >= 100 {
        draw_wide(frame, body, state, &rep_rows, row_lines, ev_lines);
    } else {
        draw_narrow(frame, body, state, &rep_rows, row_lines, ev_lines);
    }

    draw_hints_bar(
        frame,
        hints,
        "h/l: panneau · j/k: sélection · r: ListReports · x: ExportReport · p: RepairAutomation · i: détail",
        caps,
    );
}

fn draw_wide(
    frame: &mut Frame<'_>,
    body: Rect,
    state: &TuiState,
    rep_rows: &[String],
    row_lines: Vec<Line<'static>>,
    ev_lines: Vec<Line<'static>>,
) {
    let rep = &state.spaces.reports;
    let caps = &state.capabilities;
    let (left, center, right) =
        split_wide_columns(body, state.inspector_open, (34, 36, 30), (48, 52));
    if let Some(area) = left {
        draw_selectable_list(
            frame,
            area,
            &SelectableList {
                title: " Rapports ",
                rows: rep_rows,
                selected: rep.selected,
                focused: rep.pane == ReportsPane::Catalog,
                empty_label: "Aucun rapport disponible (r: ListReports)",
            },
            caps,
        );
    }
    if let Some(area) = center {
        draw_text_panel(
            frame,
            area,
            " Résultats par ligne & Assertions ",
            row_lines,
            rep.pane == ReportsPane::RowsAndAssertions,
            caps,
        );
    }
    if let Some(area) = right {
        draw_text_panel(
            frame,
            area,
            " Preuves, Export & Réparation ",
            ev_lines,
            rep.pane == ReportsPane::EvidenceAndRepair,
            caps,
        );
    }
}

fn draw_narrow(
    frame: &mut Frame<'_>,
    body: Rect,
    state: &TuiState,
    rep_rows: &[String],
    row_lines: Vec<Line<'static>>,
    ev_lines: Vec<Line<'static>>,
) {
    let rep = &state.spaces.reports;
    let caps = &state.capabilities;
    match rep.pane {
        ReportsPane::Catalog => draw_selectable_list(
            frame,
            body,
            &SelectableList {
                title: " Rapports ",
                rows: rep_rows,
                selected: rep.selected,
                focused: true,
                empty_label: "Aucun rapport disponible (r: ListReports)",
            },
            caps,
        ),
        ReportsPane::RowsAndAssertions => draw_text_panel(
            frame,
            body,
            " Résultats par ligne & Assertions ",
            row_lines,
            true,
            caps,
        ),
        ReportsPane::EvidenceAndRepair => {
            draw_text_panel(
                frame,
                body,
                " Preuves, Export & Réparation ",
                ev_lines,
                true,
                caps,
            );
        }
    }
}

fn assertion_lines(rep: &ReportsState, ascii: bool) -> Vec<Line<'static>> {
    if rep.rows.is_empty() {
        return vec![Line::from(ascii_fold_opt(
            ascii,
            "Aucune ligne chargée (les logs seuls ne valent jamais verdict).",
        ))];
    }
    rep.rows
        .iter()
        .take(20)
        .map(|row| {
            Line::from(format!(
                "#{} {} -> [{}] (preuve: {})",
                row.row_index, row.input_key, row.verdict, row.evidence_ref
            ))
        })
        .collect()
}

fn evidence_lines(rep: &ReportsState, ascii: bool) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if let Some(r) = rep.reports.get(rep.selected) {
        let cost_lbl = ascii_fold_opt(ascii, "Coûts");
        lines.push(Line::from(format!(
            "Rapport : {} [{}]",
            r.report_id, r.verdict
        )));
        lines.push(Line::from(format!("{cost_lbl} : {}", r.cost_summary)));
    }
    lines.push(Line::from(format!(
        "Preuves lues : {}",
        rep.evidence_notes.len()
    )));
    for ev in rep.evidence_notes.iter().take(4) {
        lines.push(Line::from(format!("  - {ev}")));
    }
    if let Some(confirm) = &rep.pending_confirm {
        lines.push(Line::from(confirm.banner_line()));
    }
    if let Some(tracked) = &rep.tracked_command {
        lines.push(Line::from(ascii_fold_opt(ascii, &tracked.status_line())));
    }
    lines
}

/// Lignes de `Reports` en mode lecture linéaire accessible.
pub(crate) fn linear_lines(state: &TuiState) -> Vec<Line<'static>> {
    let rep = &state.spaces.reports;
    let ascii = state.capabilities.ascii_only;
    let etat_lbl = ascii_fold_opt(ascii, "État Reports");
    let mut lines = vec![
        Line::from(format!(
            "{etat_lbl} : {}",
            rep.load_state.summary_for(ascii)
        )),
        Line::from(format!("Rapports lus : {}", rep.reports.len())),
    ];
    for (idx, r) in rep.reports.iter().enumerate() {
        let mark = if idx == rep.selected { "> " } else { "  " };
        lines.push(Line::from(format!(
            "{mark}{} [{}] {}",
            r.report_id, r.verdict, r.title
        )));
    }
    lines.extend(assertion_lines(rep, ascii));
    lines.extend(evidence_lines(rep, ascii));
    lines
}

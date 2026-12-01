// SPDX-License-Identifier: Apache-2.0
//! Espace `Reports` (`PAR-REPORTS-01..05`, `PAR-AUTOMATION-06`) : rapports hiérarchiques et
//! résultats par ligne d'automatisation, distinction stricte entre observations, déclarations et
//! jugements, coûts (`estimé` / `engagé` / `confirmé` + inconnu), provenance des preuves et
//! réparation séparée mandatée (`RepairAutomation`).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::text::Line;
use serde_json::{Map, Value};
use unleash_domain::{ProjectId, Revision};
use unleash_protocol::OperationName;
use uuid::Uuid;

use crate::backend::BackendUpdate;
use crate::sanitize::sanitize_single_line;
use crate::spaces::theme::{
    DispatchAttempt, SpaceLoadState, TrackedMutation, dispatch_tracked_command, draw_hints_bar,
    draw_selectable_list, draw_space_header_bar, draw_text_panel, format_ipc_error, move_index,
    request_query,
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
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if !plain {
            return KeyFlow::Unhandled;
        }
        let rep = &mut state.spaces.reports;
        match key.code {
            KeyCode::Right | KeyCode::Char('l') => {
                rep.pane = rep.pane.next();
                KeyFlow::Handled
            }
            KeyCode::Left | KeyCode::Char('h') => {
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
                trigger_report_command(state, OperationName::ExportReport, transport);
                KeyFlow::Handled
            }
            KeyCode::Char('p') => {
                trigger_report_command(state, OperationName::RepairAutomation, transport);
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

    fn project_query(&mut self, operation: OperationName, result: &Value) -> Option<String> {
        match operation {
            OperationName::ListReports => {
                if let Some(arr) = result
                    .get("reports")
                    .and_then(Value::as_array)
                    .or_else(|| result.as_array())
                {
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
                    self.selected = 0;
                    self.load_state = if self.reports.is_empty() {
                        SpaceLoadState::Empty
                    } else {
                        SpaceLoadState::Ready
                    };
                }
                None
            }
            OperationName::GetReportSnapshot => {
                if let Some(arr) = result.get("rows").and_then(Value::as_array) {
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
                    self.load_state = SpaceLoadState::Ready;
                }
                None
            }
            OperationName::ReadEvidence => {
                if let Some(summary) = result.get("summary").and_then(Value::as_str) {
                    self.evidence_notes.push(sanitize_single_line(summary));
                }
                None
            }
            _ => None,
        }
    }
}

fn trigger_report_command(state: &mut TuiState, op: OperationName, transport: Transport<'_>) {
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
    let mut payload = Map::new();
    payload.insert(
        String::from("report_id"),
        Value::String(rep.report_id.clone()),
    );
    let project_id: Option<ProjectId> = state.spaces.overview.selected_project;
    let aggregate_id = rep
        .report_id
        .parse::<Uuid>()
        .unwrap_or_else(|_| project_id.map_or_else(Uuid::nil, ProjectId::as_uuid));
    match dispatch_tracked_command(
        &state.connection,
        state.authority_generation,
        state.spaces.reports.tracked_command.as_ref(),
        transport,
        op,
        rep.report_id,
        project_id,
        aggregate_id,
        rep.revision,
        payload,
    ) {
        DispatchAttempt::Sent(tracked) => {
            state.status_line = tracked.status_line();
            state.spaces.reports.tracked_command = Some(tracked);
        }
        DispatchAttempt::Blocked(reason) => state.status_line = reason,
    }
}

/// Dessine l'espace `Reports` (`120x40` multi-panneaux, `80x24` compact).
pub(crate) fn draw(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let rep = &state.spaces.reports;
    let caps = &state.capabilities;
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
    let row_lines = assertion_lines(rep);
    let ev_lines = evidence_lines(rep);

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
                " Rapports ",
                &rep_rows,
                rep.selected,
                rep.pane == ReportsPane::Catalog,
                caps,
                "Aucun rapport disponible (r: ListReports)",
            );
        }
        if let Some(center) = cols.get(1).copied() {
            draw_text_panel(
                frame,
                center,
                " Résultats par ligne & Assertions ",
                row_lines,
                rep.pane == ReportsPane::RowsAndAssertions,
                caps,
            );
        }
        if state.inspector_open
            && let Some(right) = cols.get(2).copied()
        {
            draw_text_panel(
                frame,
                right,
                " Preuves, Export & Réparation ",
                ev_lines,
                rep.pane == ReportsPane::EvidenceAndRepair,
                caps,
            );
        }
    } else {
        match rep.pane {
            ReportsPane::Catalog => draw_selectable_list(
                frame,
                body,
                " Rapports ",
                &rep_rows,
                rep.selected,
                true,
                caps,
                "Aucun rapport disponible (r: ListReports)",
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

    draw_hints_bar(
        frame,
        hints,
        "h/l: panneau · j/k: sélection · r: ListReports · x: ExportReport · p: RepairAutomation · i: détail",
        caps,
    );
}

fn assertion_lines(rep: &ReportsState) -> Vec<Line<'static>> {
    if rep.rows.is_empty() {
        return vec![Line::from(
            "Aucune ligne chargée (les logs seuls ne valent jamais verdict).",
        )];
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

fn evidence_lines(rep: &ReportsState) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if let Some(r) = rep.reports.get(rep.selected) {
        lines.push(Line::from(format!(
            "Rapport : {} [{}]",
            r.report_id, r.verdict
        )));
        lines.push(Line::from(format!("Coûts : {}", r.cost_summary)));
    }
    lines.push(Line::from(format!(
        "Preuves lues : {}",
        rep.evidence_notes.len()
    )));
    for ev in rep.evidence_notes.iter().take(4) {
        lines.push(Line::from(format!("  - {ev}")));
    }
    if let Some(tracked) = &rep.tracked_command {
        lines.push(Line::from(tracked.status_line()));
    }
    lines
}

/// Lignes de `Reports` en mode lecture linéaire accessible.
pub(crate) fn linear_lines(state: &TuiState) -> Vec<Line<'static>> {
    let rep = &state.spaces.reports;
    let mut lines = vec![
        Line::from("Espace : Reports"),
        Line::from(format!("État Reports : {}", rep.load_state.summary())),
        Line::from(format!("Rapports lus : {}", rep.reports.len())),
    ];
    for (idx, r) in rep.reports.iter().enumerate() {
        let mark = if idx == rep.selected { "> " } else { "  " };
        lines.push(Line::from(format!(
            "{mark}{} [{}] {}",
            r.report_id, r.verdict, r.title
        )));
    }
    lines.extend(assertion_lines(rep));
    lines.extend(evidence_lines(rep));
    lines
}

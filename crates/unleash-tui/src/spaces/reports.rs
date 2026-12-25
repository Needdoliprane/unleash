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
use crate::spaces::command_form::CommandFormState;
use crate::spaces::theme::{
    ConfirmStep, PendingConfirmation, SelectableList, SpaceLoadState, TrackedMutation,
    ascii_fold_opt, draw_hints_bar, draw_selectable_list, draw_space_header_bar, draw_text_panel,
    format_ipc_error, move_index, request_query, resolve_aggregate_id, restore_selection_by_id,
    split_space_frame, split_wide_columns, step_confirmation, step_list_navigation,
    step_list_vim_navigation, visible_slice,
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
    /// Statut de complétude transmis par le daemon (`complete`, `partial`, `unknown`).
    pub status: String,
    /// Verdict agrégé facultatif (`ok`, `ko`, ou `verdict inconnu` si absent).
    pub verdict: String,
    /// Coût estimé / engagé / confirmé.
    pub cost_summary: String,
    /// Révision d'agrégat.
    pub revision: Revision,
}

impl ReportSummary {
    /// Formate distinctement la complétude (`status`) et le verdict facultatif (`verdict`).
    #[must_use]
    pub fn status_verdict_label(&self, ascii: bool) -> String {
        let sep = if ascii { "|" } else { "·" };
        if self.status.is_empty() || self.status == self.verdict {
            self.verdict.clone()
        } else {
            format!("{} {sep} {}", self.status, self.verdict)
        }
    }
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

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct ReportsCatalogScope {
    project_id: Option<ProjectId>,
    filter_query: String,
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
    /// Sélection / position de défilement dans `rows` (`RowsAndAssertions`).
    pub selected_row: usize,
    /// Preuves et statuts de fraîcheur.
    pub evidence_notes: Vec<String>,
    /// Sources manquantes déclarées par le dernier instantané sélectionné.
    missing_source_count: usize,
    /// Curseur opaque de page suivante retourné par `ListReports`.
    pub next_cursor: Option<String>,
    /// Clé `(project_id, report_id)` actuellement reflétée par `rows` / `evidence_notes`.
    loaded_report_key: Option<(Option<ProjectId>, String)>,
    /// Périmètre projet/filtre associé au catalogue et à `next_cursor`.
    catalog_scope: ReportsCatalogScope,
    /// Curseur en vol lorsqu'une lecture de page suivante `ListReports` est déjà émise.
    pending_page_cursor: Option<String>,
    /// Demande de confirmation explicite (`ExportReport`).
    pub pending_confirm: Option<PendingConfirmation>,
    /// Dernière commande suivie (`ExportReport`, `RepairAutomation`, etc.).
    pub tracked_command: Option<TrackedMutation>,
}

impl ReportsState {
    /// Réinitialise le catalogue et le détail lorsqu'un autre projet est sélectionné.
    pub(crate) fn on_project_changed(&mut self, next: Option<ProjectId>) {
        self.reports.clear();
        self.selected = 0;
        self.next_cursor = None;
        self.pending_page_cursor = None;
        self.catalog_scope.project_id = next;
        self.clear_report_detail();
        self.load_state = self.compute_load_state();
    }

    /// Marque qu'une requête de première page `ListReports` remplace le catalogue courant.
    pub(crate) fn note_fresh_list_requested(
        &mut self,
        project_id: Option<ProjectId>,
        filter_query: &str,
    ) {
        self.pending_page_cursor = None;
        self.catalog_scope = ReportsCatalogScope {
            project_id,
            filter_query: filter_query.trim().to_owned(),
        };
    }

    fn clear_report_detail(&mut self) {
        self.rows.clear();
        self.selected_row = 0;
        self.evidence_notes.clear();
        self.missing_source_count = 0;
        self.loaded_report_key = None;
    }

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
        if state.spaces.reports.pane == ReportsPane::RowsAndAssertions
            && step_list_vim_navigation(
                &mut state.spaces.reports.selected_row,
                state.spaces.reports.rows.len(),
                key.code,
            )
        {
            return KeyFlow::Handled;
        }
        match key.code {
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Tab => {
                state.spaces.reports.pane = state.spaces.reports.pane.next();
                KeyFlow::Handled
            }
            KeyCode::Left | KeyCode::Char('h') | KeyCode::BackTab => {
                state.spaces.reports.pane = state.spaces.reports.pane.prev();
                KeyFlow::Handled
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let rep = &mut state.spaces.reports;
                let old = rep.selected;
                move_index(&mut rep.selected, rep.reports.len(), true);
                if rep.selected != old {
                    rep.clear_report_detail();
                }
                KeyFlow::Handled
            }
            KeyCode::Up | KeyCode::Char('k') => {
                let rep = &mut state.spaces.reports;
                let old = rep.selected;
                move_index(&mut rep.selected, rep.reports.len(), false);
                if rep.selected != old {
                    rep.clear_report_detail();
                }
                KeyFlow::Handled
            }
            KeyCode::Home | KeyCode::End | KeyCode::PageUp | KeyCode::PageDown => {
                handle_catalog_page_nav(state, key.code, transport);
                KeyFlow::Handled
            }
            KeyCode::Char('r') => {
                request_fresh_reports_page(state, transport);
                KeyFlow::Handled
            }
            KeyCode::Char('n') => {
                request_next_reports_page(state, transport);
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
                open_repair_automation_form(state);
                KeyFlow::Handled
            }
            _ => KeyFlow::Unhandled,
        }
    }

    /// Projette les réponses backend dans `ReportsState`.
    pub(crate) fn apply_update(
        &mut self,
        update: &BackendUpdate,
        selected_project: Option<ProjectId>,
    ) -> Option<String> {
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
                self.pending_page_cursor = None;
                self.load_state.mark_disconnected(reason);
                None
            }
            BackendUpdate::QueryAnswered {
                operation,
                project_id,
                result,
                ..
            } => self.project_query(*operation, *project_id, selected_project, result),
            BackendUpdate::QueryRefused { operation, error }
                if matches!(
                    operation,
                    OperationName::ListReports
                        | OperationName::GetReportSnapshot
                        | OperationName::CompareReports
                        | OperationName::ReadEvidence
                ) =>
            {
                if *operation == OperationName::ListReports {
                    self.pending_page_cursor = None;
                }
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

    fn project_query(
        &mut self,
        operation: OperationName,
        project_id: Option<ProjectId>,
        selected_project: Option<ProjectId>,
        result: &Value,
    ) -> Option<String> {
        if project_id.is_some() && selected_project.is_some() && project_id != selected_project {
            return None;
        }
        match operation {
            OperationName::ListReports => {
                self.project_list_reports(project_id.or(selected_project), result);
                None
            }
            OperationName::GetReportSnapshot => {
                self.project_report_snapshot(project_id.or(selected_project), result);
                None
            }
            OperationName::ReadEvidence => {
                if let Some(resp_rid) = result.get("report_id").and_then(Value::as_str)
                    && self
                        .reports
                        .get(self.selected)
                        .map(|r| r.report_id.as_str())
                        != Some(resp_rid)
                {
                    return None;
                }
                if let Some(summary) = result.get("summary").and_then(Value::as_str) {
                    self.evidence_notes.push(sanitize_single_line(summary));
                    self.load_state = self.compute_load_state();
                }
                None
            }
            _ => None,
        }
    }

    fn project_list_reports(&mut self, effective_project: Option<ProjectId>, result: &Value) {
        let Some(arr) = result
            .get("reports")
            .or_else(|| result.get("items"))
            .and_then(Value::as_array)
            .or_else(|| result.as_array())
        else {
            return;
        };
        let next_cursor = result
            .get("next_cursor")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(sanitize_single_line);
        let is_append = self.pending_page_cursor.take().is_some()
            && self.catalog_scope.project_id == effective_project;
        let previous = self.reports.get(self.selected);
        let previous_id = previous.map(|r| r.report_id.clone());
        let previous_status = previous.map(|r| r.status.clone());
        let incoming: Vec<ReportSummary> = arr
            .iter()
            .enumerate()
            .map(|(i, item)| parse_report_summary(i, item))
            .collect();

        if is_append {
            for item in incoming {
                if let Some(existing) = self
                    .reports
                    .iter_mut()
                    .find(|r| r.report_id == item.report_id)
                {
                    *existing = item;
                } else {
                    self.reports.push(item);
                }
            }
        } else {
            self.catalog_scope.project_id = effective_project;
            let mut deduped: Vec<ReportSummary> = Vec::with_capacity(incoming.len());
            for item in incoming {
                if let Some(existing) = deduped.iter_mut().find(|r| r.report_id == item.report_id) {
                    *existing = item;
                } else {
                    deduped.push(item);
                }
            }
            self.reports = deduped;
        }
        self.next_cursor = next_cursor;
        restore_selection_by_id(
            &self.reports,
            previous_id.as_deref(),
            &mut self.selected,
            |r| r.report_id.as_str(),
        );
        let current_id = self
            .reports
            .get(self.selected)
            .map(|r| r.report_id.as_str());
        let current_status = self.reports.get(self.selected).map(|r| r.status.as_str());
        let detail_matches = current_id == previous_id.as_deref()
            && current_status == previous_status.as_deref()
            && self.loaded_report_key.as_ref().is_none_or(|(pid, id)| {
                *pid == effective_project && Some(id.as_str()) == current_id
            });
        if !detail_matches {
            self.clear_report_detail();
        }
        self.load_state = self.compute_load_state();
    }

    fn project_report_snapshot(&mut self, effective_project: Option<ProjectId>, result: &Value) {
        let selected_id = self
            .reports
            .get(self.selected)
            .map(|r| r.report_id.as_str());
        let response_id = result.get("report_id").and_then(Value::as_str);
        if selected_id != response_id {
            return;
        }
        let Some(arr) = result
            .get("rows")
            .or_else(|| result.get("items"))
            .and_then(Value::as_array)
        else {
            return;
        };
        // Les sources disponibles ont pu changer depuis la lecture du catalogue.
        if let Some(selected) = self.reports.get_mut(self.selected) {
            selected.status = report_status(result);
        }
        self.missing_source_count = result
            .get("missing_sources")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        self.selected_row = 0;
        self.rows = arr
            .iter()
            .enumerate()
            .map(|(i, item)| ReportRowResult {
                row_index: i + 1,
                input_key: item
                    .get("key")
                    .and_then(Value::as_str)
                    .map_or_else(|| format!("ligne-{i}"), sanitize_single_line),
                verdict: item
                    .get("verdict")
                    .and_then(Value::as_str)
                    .map_or_else(|| String::from("OutcomeUnknown"), sanitize_single_line),
                evidence_ref: item
                    .get("evidence_ref")
                    .and_then(Value::as_str)
                    .map_or_else(|| String::from("aucune"), sanitize_single_line),
            })
            .collect();
        self.loaded_report_key = response_id.map(|id| (effective_project, id.to_owned()));
        self.load_state = self.compute_load_state();
    }
}

fn report_status(item: &Value) -> String {
    item.get("status")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| String::from("unknown"), sanitize_single_line)
}

fn parse_report_summary(i: usize, item: &Value) -> ReportSummary {
    let status = report_status(item);
    let verdict = item
        .get("verdict")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| String::from("verdict inconnu"), sanitize_single_line);
    ReportSummary {
        report_id: item
            .get("report_id")
            .and_then(Value::as_str)
            .map_or_else(|| format!("rep-{i}"), sanitize_single_line),
        title: item
            .get("title")
            .and_then(Value::as_str)
            .map_or_else(|| format!("Rapport #{i}"), sanitize_single_line),
        status,
        verdict,
        cost_summary: item
            .get("cost_summary")
            .and_then(Value::as_str)
            .map_or_else(
                || String::from("est./eng./conf. non lus"),
                sanitize_single_line,
            ),
        revision: Revision::new(item.get("revision").and_then(Value::as_u64).unwrap_or(0)),
    }
}

fn handle_catalog_page_nav(state: &mut TuiState, code: KeyCode, transport: Transport<'_>) {
    let rep = &mut state.spaces.reports;
    let old = rep.selected;
    let at_end_before = !rep.reports.is_empty() && rep.selected + 1 >= rep.reports.len();
    let _ = step_list_navigation(&mut rep.selected, rep.reports.len(), code);
    if rep.selected != old {
        rep.clear_report_detail();
    }
    if code == KeyCode::PageDown
        && at_end_before
        && rep.next_cursor.is_some()
        && rep.pending_page_cursor.is_none()
    {
        request_next_reports_page(state, transport);
    }
}

fn request_fresh_reports_page(state: &mut TuiState, transport: Transport<'_>) {
    let project_id = state.spaces.overview.selected_project;
    state
        .spaces
        .reports
        .note_fresh_list_requested(project_id, &state.filter_query);
    if request_query(
        transport,
        OperationName::ListReports,
        project_id,
        Map::new(),
    ) {
        state.spaces.reports.load_state = SpaceLoadState::Loading;
        state.status_line = String::from("Reports : lecture des rapports…");
    } else {
        state.status_line = String::from("Transport indisponible : lecture Reports non émise");
    }
}

fn request_next_reports_page(state: &mut TuiState, transport: Transport<'_>) {
    let project_id = state.spaces.overview.selected_project;
    let current_scope = ReportsCatalogScope {
        project_id,
        filter_query: state.filter_query.trim().to_owned(),
    };
    let rep = &mut state.spaces.reports;
    if rep.catalog_scope != current_scope {
        rep.next_cursor = None;
        rep.pending_page_cursor = None;
        state.status_line =
            String::from("Reports : périmètre ou filtre modifié, relancez ListReports ('r')");
        return;
    }
    if rep.pending_page_cursor.is_some() {
        state.status_line = String::from("Reports : chargement de la page suivante déjà en cours…");
        return;
    }
    let Some(cursor) = rep.next_cursor.clone() else {
        state.status_line = String::from("Reports : aucune page suivante disponible");
        return;
    };
    let mut payload = Map::new();
    payload.insert(String::from("opaque_cursor"), Value::String(cursor.clone()));
    if request_query(transport, OperationName::ListReports, project_id, payload) {
        rep.pending_page_cursor = Some(cursor);
        state.status_line = String::from("Reports : chargement de la page suivante…");
    } else {
        state.status_line =
            String::from("Transport indisponible : page suivante Reports non émise");
    }
}

fn open_repair_automation_form(state: &mut TuiState) {
    if state
        .spaces
        .reports
        .reports
        .get(state.spaces.reports.selected)
        .is_none()
    {
        state.status_line = String::from("Aucun rapport sélectionné");
        return;
    }
    if let Some(drawer) = CommandFormState::open_operation(state, OperationName::RepairAutomation) {
        state.status_line = ascii_fold_opt(
            state.capabilities.ascii_only,
            "Formulaire RepairAutomation — Entrée: saisir version source · Ctrl+S: soumettre · Esc: fermer",
        );
        state.command_drawer = Some(drawer);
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
    let mut payload = Map::new();
    payload.insert(
        String::from("report_id"),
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

fn catalog_title(rep: &ReportsState) -> String {
    if rep.reports.is_empty() {
        return String::from(" Rapports ");
    }
    let rank = rep.selected.min(rep.reports.len().saturating_sub(1)) + 1;
    if rep.pending_page_cursor.is_some() {
        format!(" Rapports ({rank}/{}+ chargement...) ", rep.reports.len())
    } else if rep.next_cursor.is_some() {
        format!(" Rapports ({rank}/{}+ suite: n) ", rep.reports.len())
    } else {
        format!(" Rapports ({rank}/{}) ", rep.reports.len())
    }
}

fn rows_panel_title(rep: &ReportsState) -> String {
    if rep.rows.is_empty() {
        return String::from(" Résultats par ligne & Assertions ");
    }
    let rank = rep.selected_row.min(rep.rows.len().saturating_sub(1)) + 1;
    format!(
        " Résultats par ligne & Assertions ({rank}/{}) ",
        rep.rows.len()
    )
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
                r.report_id,
                r.status_verdict_label(caps.ascii_only),
                r.title,
                r.cost_summary
            )
        })
        .collect();
    let ev_lines = evidence_lines(rep, caps.ascii_only);

    if area.width >= 100 {
        draw_wide(frame, body, state, &rep_rows, ev_lines);
    } else {
        draw_narrow(frame, body, state, &rep_rows, ev_lines);
    }

    draw_hints_bar(
        frame,
        hints,
        "h/l: panneau · j/k: sélection · r: ListReports · n: page suiv. · x: ExportReport · p: RepairAutomation · i: détail",
        caps,
    );
}

fn draw_wide(
    frame: &mut Frame<'_>,
    body: Rect,
    state: &TuiState,
    rep_rows: &[String],
    ev_lines: Vec<Line<'static>>,
) {
    let rep = &state.spaces.reports;
    let caps = &state.capabilities;
    let cat_title = catalog_title(rep);
    let r_title = rows_panel_title(rep);
    let (left, center, right) =
        split_wide_columns(body, state.inspector_open, (34, 36, 30), (48, 52));
    if let Some(area) = left {
        draw_selectable_list(
            frame,
            area,
            &SelectableList {
                title: &cat_title,
                rows: rep_rows,
                selected: rep.selected,
                focused: rep.pane == ReportsPane::Catalog,
                empty_label: "Aucun rapport disponible (r: ListReports)",
            },
            caps,
        );
    }
    if let Some(area) = center {
        let visible_height = usize::from(area.height.saturating_sub(2)).max(1);
        let row_lines = assertion_lines(rep, Some(visible_height), caps.ascii_only);
        draw_text_panel(
            frame,
            area,
            &r_title,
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
    ev_lines: Vec<Line<'static>>,
) {
    let rep = &state.spaces.reports;
    let caps = &state.capabilities;
    let cat_title = catalog_title(rep);
    let r_title = rows_panel_title(rep);
    match rep.pane {
        ReportsPane::Catalog => draw_selectable_list(
            frame,
            body,
            &SelectableList {
                title: &cat_title,
                rows: rep_rows,
                selected: rep.selected,
                focused: true,
                empty_label: "Aucun rapport disponible (r: ListReports)",
            },
            caps,
        ),
        ReportsPane::RowsAndAssertions => {
            let visible_height = usize::from(body.height.saturating_sub(2)).max(1);
            let row_lines = assertion_lines(rep, Some(visible_height), caps.ascii_only);
            draw_text_panel(frame, body, &r_title, row_lines, true, caps);
        }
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

fn assertion_lines(
    rep: &ReportsState,
    visible_height: Option<usize>,
    ascii: bool,
) -> Vec<Line<'static>> {
    if rep.rows.is_empty() {
        let mut lines = Vec::new();
        if let Some(selected) = rep.reports.get(rep.selected) {
            let loaded_matches = rep
                .loaded_report_key
                .as_ref()
                .is_some_and(|(_, id)| id == &selected.report_id);
            if !loaded_matches {
                lines.push(Line::from(format!(
                    "{} : {}",
                    ascii_fold_opt(ascii, "Instantané à charger pour"),
                    selected.report_id
                )));
            }
        }
        lines.push(Line::from(ascii_fold_opt(
            ascii,
            "Aucune ligne chargée (les logs seuls ne valent jamais verdict).",
        )));
        return lines;
    }
    let format_row = |(idx, row): (usize, &ReportRowResult)| {
        let mark = if idx == rep.selected_row && rep.pane == ReportsPane::RowsAndAssertions {
            "> "
        } else {
            "  "
        };
        Line::from(format!(
            "{mark}#{} {} -> [{}] (preuve: {})",
            row.row_index, row.input_key, row.verdict, row.evidence_ref
        ))
    };
    match visible_height {
        Some(height) => visible_slice(&rep.rows, rep.selected_row, height)
            .map(format_row)
            .collect(),
        None => rep.rows.iter().enumerate().map(format_row).collect(),
    }
}

fn evidence_lines(rep: &ReportsState, ascii: bool) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if let Some(r) = rep.reports.get(rep.selected) {
        let cost_lbl = ascii_fold_opt(ascii, "Coûts");
        lines.push(Line::from(format!(
            "Rapport : {} [{}]",
            r.report_id,
            r.status_verdict_label(ascii)
        )));
        lines.push(Line::from(format!("{cost_lbl} : {}", r.cost_summary)));
    }
    if rep.missing_source_count > 0 {
        lines.push(Line::from(format!(
            "Sources manquantes : {}",
            rep.missing_source_count
        )));
    }
    lines.push(Line::from(format!(
        "Preuves lues : {}",
        rep.evidence_notes.len()
    )));
    for ev in rep.evidence_notes.iter().take(4) {
        lines.push(Line::from(format!("  - {ev}")));
    }
    if let Some(confirm) = &rep.pending_confirm {
        lines.push(Line::from(confirm.banner_line_for(ascii)));
    }
    if let Some(tracked) = &rep.tracked_command {
        lines.push(Line::from(tracked.status_line_for(ascii)));
    }
    lines
}

/// Lignes de `Reports` en mode lecture linéaire accessible.
pub(crate) fn linear_lines(state: &TuiState) -> Vec<Line<'static>> {
    let rep = &state.spaces.reports;
    let ascii = state.capabilities.ascii_only;
    let etat_lbl = ascii_fold_opt(ascii, "État Reports");
    let count_line = if rep.next_cursor.is_some() {
        format!(
            "Rapports lus : {}+ (page suivante disponible : n)",
            rep.reports.len()
        )
    } else {
        format!("Rapports lus : {}", rep.reports.len())
    };
    let mut lines = vec![
        Line::from(format!(
            "{etat_lbl} : {}",
            rep.load_state.summary_for(ascii)
        )),
        Line::from(count_line),
    ];
    // Put the focused pane and its selected item before rows outside the viewport.
    if rep.pane == ReportsPane::RowsAndAssertions {
        if let Some(report) = rep.reports.get(rep.selected) {
            lines.push(Line::from(format!("Rapport : {}", report.report_id)));
        }
        lines.extend(
            assertion_lines(rep, None, ascii)
                .into_iter()
                .skip(rep.selected_row),
        );
    }
    if rep.pane == ReportsPane::EvidenceAndRepair {
        lines.extend(evidence_lines(rep, ascii));
    }
    for (idx, r) in rep.reports.iter().enumerate().skip(rep.selected) {
        let mark = if idx == rep.selected { "> " } else { "  " };
        lines.push(Line::from(format!(
            "{mark}{} [{}] {}",
            r.report_id,
            r.status_verdict_label(ascii),
            r.title
        )));
    }
    if rep.pane != ReportsPane::RowsAndAssertions {
        lines.extend(assertion_lines(rep, None, ascii));
    }
    if rep.pane != ReportsPane::EvidenceAndRepair {
        lines.extend(evidence_lines(rep, ascii));
    }
    lines
}

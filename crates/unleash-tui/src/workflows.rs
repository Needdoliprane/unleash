// SPDX-License-Identifier: Apache-2.0
//! Navigation et projection des lectures Workflows (REQ-WF-001, PAR-WORKFLOWS-05).

use std::collections::BTreeMap;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use serde_json::{Map, Value};
use tokio::sync::mpsc;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;
use unleash_domain::{ProjectId, RunId};
use unleash_protocol::{EventCursor, OperationName, RunPage};

use crate::app::BackendCommand;
use crate::sanitize::sanitize_single_line;

type Transport<'a> = Option<&'a mpsc::Sender<BackendCommand>>;

#[derive(Debug)]
enum Read<T> {
    Pending,
    Ready(T),
    Failed(String),
}

impl<T> Read<T> {
    fn ready(&self) -> Option<&T> {
        match self {
            Self::Ready(value) => Some(value),
            Self::Pending | Self::Failed(_) => None,
        }
    }

    fn finish(&mut self, result: Result<(T, Option<EventCursor>), String>) -> Option<EventCursor> {
        if !matches!(self, Self::Pending) {
            return None;
        }
        match result {
            Ok((value, cursor)) => {
                *self = Self::Ready(value);
                cursor
            }
            Err(reason) => {
                *self = Self::Failed(reason);
                None
            }
        }
    }

    fn disconnect(&mut self, reason: &str) {
        if matches!(self, Self::Pending) {
            *self = Self::Failed(reason.to_owned());
        }
    }
}

#[derive(Clone, Debug)]
struct Project {
    id: ProjectId,
    name: String,
}

#[derive(Clone, Debug)]
struct RunDetailMeta {
    state: String,
    mission_id: String,
    version: String,
    cost_summary: Option<String>,
    last_observation: Option<String>,
    events: Vec<RunEventEntry>,
    step_lines: Vec<String>,
}

impl RunDetailMeta {
    fn line_count(&self) -> usize {
        self.step_lines.len().saturating_add(self.events.len())
    }
}

#[derive(Clone, Debug)]
struct RunEventEntry {
    sequence: u64,
    event_type: String,
    summary: String,
}

#[derive(Debug)]
struct Detail {
    id: RunId,
    ticket: u64,
    version: Read<String>,
    meta: Option<RunDetailMeta>,
    selected_line: usize,
}

#[derive(Debug)]
struct Page {
    project: Project,
    ticket: u64,
    runs: Read<RunPage>,
    selection: usize,
    detail: Option<Detail>,
}

#[derive(Debug, Default)]
pub(crate) struct Workflows {
    projects: Option<Read<Vec<Project>>>,
    project_selection: usize,
    remembered_project_id: Option<ProjectId>,
    remembered_run_id: Option<RunId>,
    page: Option<Page>,
    run_meta_cache: BTreeMap<RunId, RunDetailMeta>,
    ticket: u64,
}

impl Workflows {
    pub(crate) fn enter(&mut self, transport: Transport<'_>) {
        if self.projects.is_none() {
            self.request_projects(transport);
        }
    }

    fn request_projects(&mut self, transport: Transport<'_>) {
        self.projects = Some(send(
            transport,
            BackendCommand::ExecuteQuery {
                operation: OperationName::ListProjects,
            },
        ));
    }

    fn request_page(&mut self, project: Project, cursor: Option<String>, transport: Transport<'_>) {
        self.remembered_project_id = Some(project.id);
        self.ticket = self.ticket.saturating_add(1);
        let runs = send(
            transport,
            BackendCommand::ListRuns {
                project_id: project.id,
                cursor,
                ticket: self.ticket,
            },
        );
        self.page = Some(Page {
            project,
            ticket: self.ticket,
            runs,
            selection: 0,
            detail: None,
        });
    }

    fn request_detail(&mut self, id: RunId, transport: Transport<'_>) {
        let Some(page) = &mut self.page else {
            return;
        };
        self.remembered_run_id = Some(id);
        let list_seed = page
            .runs
            .ready()
            .and_then(|r| r.items.iter().find(|i| i.run_id == id))
            .map(|item| RunDetailMeta {
                state: item.state.to_string(),
                mission_id: item.mission_id.to_string(),
                version: sanitize_single_line(&item.workflow_version_id),
                cost_summary: None,
                last_observation: None,
                events: Vec::new(),
                step_lines: Vec::new(),
            });
        let cached = self.run_meta_cache.get(&id).cloned().or(list_seed);
        if let Some(meta) = &cached {
            self.run_meta_cache.insert(id, meta.clone());
        }
        self.ticket = self.ticket.saturating_add(1);
        let version = send(
            transport,
            BackendCommand::GetRun {
                project_id: page.project.id,
                run_id: id,
                ticket: self.ticket,
            },
        );
        page.detail = Some(Detail {
            id,
            ticket: self.ticket,
            version,
            meta: cached,
            selected_line: 0,
        });
    }

    fn request_run_events(project_id: ProjectId, run_id: RunId, transport: Transport<'_>) {
        let Some(tx) = transport else {
            return;
        };
        let mut payload = Map::new();
        payload.insert(
            String::from("aggregate_id"),
            Value::String(run_id.to_string()),
        );
        payload.insert(String::from("page_size"), Value::from(20u64));
        let _ = tx.try_send(BackendCommand::Query {
            operation: OperationName::SearchEvents,
            project_id: Some(project_id),
            payload,
        });
    }

    pub(crate) fn selected_run(&self) -> Option<(ProjectId, RunId, unleash_domain::Revision)> {
        let page = self.page.as_ref()?;
        let runs = page.runs.ready()?;
        let item = runs.items.get(page.selection)?;
        Some((page.project.id, item.run_id, item.revision))
    }

    pub(crate) fn projects_read(
        &mut self,
        result: Result<(Value, Option<EventCursor>), String>,
    ) -> Option<EventCursor> {
        let projects = self.projects.as_mut()?;
        let cursor =
            projects.finish(result.and_then(|(value, cursor)| {
                project_choices(&value).map(|choices| (choices, cursor))
            }));
        if let Some(choices) = projects.ready() {
            if let Some(id) = self.remembered_project_id
                && let Some(pos) = choices.iter().position(|p| p.id == id)
            {
                self.project_selection = pos;
            } else {
                self.project_selection =
                    self.project_selection.min(choices.len().saturating_sub(1));
            }
        }
        cursor
    }

    pub(crate) fn page_read(
        &mut self,
        ticket: u64,
        result: Result<(RunPage, EventCursor), String>,
    ) -> Option<EventCursor> {
        let page = self.page.as_mut().filter(|page| page.ticket == ticket)?;
        let cursor = page
            .runs
            .finish(result.map(|(page, cursor)| (page, Some(cursor))));
        if let Some(runs) = page.runs.ready()
            && let Some(run_id) = self.remembered_run_id
            && let Some(pos) = runs.items.iter().position(|r| r.run_id == run_id)
        {
            page.selection = pos;
        }
        cursor
    }

    pub(crate) fn detail_read_with_transport(
        &mut self,
        ticket: u64,
        result: Result<(String, EventCursor), String>,
        transport: Transport<'_>,
    ) -> Option<EventCursor> {
        let page = self.page.as_mut()?;
        let detail = page
            .detail
            .as_mut()
            .filter(|detail| detail.ticket == ticket)?;
        let cursor = detail
            .version
            .finish(result.map(|(version, cursor)| (version, Some(cursor))));
        if let Some(version) = detail.version.ready() {
            let meta = detail.meta.get_or_insert_with(|| RunDetailMeta {
                state: String::from("inconnu"),
                mission_id: String::from("-"),
                version: version.clone(),
                cost_summary: None,
                last_observation: None,
                events: Vec::new(),
                step_lines: Vec::new(),
            });
            meta.version = sanitize_single_line(version);
            self.run_meta_cache.insert(detail.id, meta.clone());
            Self::request_run_events(page.project.id, detail.id, transport);
        }
        cursor
    }

    pub(crate) fn apply_query_answered(&mut self, operation: OperationName, result: &Value) {
        match operation {
            OperationName::GetRun => self.apply_run_detail_query(result),
            OperationName::SearchEvents => self.apply_run_events_query(result),
            _ => {}
        }
    }

    fn apply_run_detail_query(&mut self, result: &Value) {
        let Some(rid) = result
            .get("run_id")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<RunId>().ok())
        else {
            return;
        };
        let existing = self.run_meta_cache.get(&rid).cloned();
        let mut meta = existing.unwrap_or_else(|| RunDetailMeta {
            state: String::from("inconnu"),
            mission_id: String::from("-"),
            version: String::from("-"),
            cost_summary: None,
            last_observation: None,
            events: Vec::new(),
            step_lines: Vec::new(),
        });
        if let Some(st) = result.get("state").and_then(Value::as_str) {
            meta.state = sanitize_single_line(st);
        }
        if let Some(mid) = result.get("mission_id").and_then(Value::as_str) {
            meta.mission_id = sanitize_single_line(mid);
        }
        if let Some(ver) = result.get("workflow_version_id").and_then(Value::as_str) {
            meta.version = sanitize_single_line(ver);
        }
        if let Some(cost) = result.get("cost_summary").and_then(Value::as_str) {
            meta.cost_summary = Some(sanitize_single_line(cost));
        }
        meta.step_lines = run_step_lines(result);
        self.run_meta_cache.insert(rid, meta.clone());
        if let Some(page) = &mut self.page
            && let Some(detail) = &mut page.detail
            && detail.id == rid
        {
            detail.meta = Some(meta);
        }
    }

    fn apply_run_events_query(&mut self, result: &Value) {
        let Some(arr) = result.get("items").and_then(Value::as_array) else {
            return;
        };
        let active_run = self
            .page
            .as_ref()
            .and_then(|p| p.detail.as_ref().map(|d| d.id));
        let mut grouped: BTreeMap<RunId, Vec<RunEventEntry>> = BTreeMap::new();
        let mut latest_costs: BTreeMap<RunId, (u64, String)> = BTreeMap::new();
        for ev in arr {
            let target_rid = ev
                .get("aggregate_id")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<RunId>().ok())
                .or(active_run);
            let Some(rid) = target_rid else {
                continue;
            };
            let seq = ev.get("sequence").and_then(Value::as_u64).unwrap_or(0);
            let event_type = ev
                .get("event_type")
                .and_then(Value::as_str)
                .map_or_else(|| String::from("Event"), sanitize_single_line);
            let summary = ev
                .get("payload")
                .and_then(|p| {
                    p.get("summary")
                        .or_else(|| p.get("message"))
                        .or_else(|| p.get("reason"))
                        .and_then(Value::as_str)
                })
                .map_or_else(String::new, sanitize_single_line);
            if let Some(cost) = ev
                .get("payload")
                .and_then(|p| p.get("cost_summary"))
                .and_then(Value::as_str)
                && latest_costs.get(&rid).is_none_or(|(s, _)| seq >= *s)
            {
                latest_costs.insert(rid, (seq, sanitize_single_line(cost)));
            }
            grouped.entry(rid).or_default().push(RunEventEntry {
                sequence: seq,
                event_type,
                summary,
            });
        }
        for (rid, (_, cost)) in latest_costs {
            let entry = self
                .run_meta_cache
                .entry(rid)
                .or_insert_with(|| RunDetailMeta {
                    state: String::from("inconnu"),
                    mission_id: String::from("-"),
                    version: String::from("-"),
                    cost_summary: None,
                    last_observation: None,
                    events: Vec::new(),
                    step_lines: Vec::new(),
                });
            entry.cost_summary = Some(cost);
        }
        for (rid, mut evs) in grouped {
            evs.sort_by_key(|e| std::cmp::Reverse(e.sequence));
            let last_obs = evs.iter().max_by_key(|e| e.sequence).map(|e| {
                if e.summary.is_empty() {
                    e.event_type.clone()
                } else {
                    format!("{} ({})", e.event_type, e.summary)
                }
            });
            let meta = self
                .run_meta_cache
                .entry(rid)
                .or_insert_with(|| RunDetailMeta {
                    state: String::from("inconnu"),
                    mission_id: String::from("-"),
                    version: String::from("-"),
                    cost_summary: None,
                    last_observation: None,
                    events: Vec::new(),
                    step_lines: Vec::new(),
                });
            meta.events = evs;
            if let Some(obs) = last_obs {
                meta.last_observation = Some(obs);
            }
            if let Some(page) = &mut self.page
                && let Some(detail) = &mut page.detail
                && detail.id == rid
            {
                detail.meta = Some(meta.clone());
            }
        }
    }

    pub(crate) fn disconnect(&mut self, reason: &str) {
        if let Some(projects) = &mut self.projects {
            projects.disconnect(reason);
        }
        if let Some(page) = &mut self.page {
            page.runs.disconnect(reason);
            if let Some(detail) = &mut page.detail {
                detail.version.disconnect(reason);
            }
        }
    }

    fn move_step(&mut self, delta: isize) {
        if let Some(page) = &mut self.page {
            if let Some(detail) = &mut page.detail {
                let length = detail.meta.as_ref().map_or(0, RunDetailMeta::line_count);
                move_index_delta(&mut detail.selected_line, length, delta);
            } else {
                let length = page.runs.ready().map_or(0, |value| value.items.len());
                move_index_delta(&mut page.selection, length, delta);
                if let Some(item) = page.runs.ready().and_then(|r| r.items.get(page.selection)) {
                    self.remembered_run_id = Some(item.run_id);
                }
            }
        } else {
            let length = self
                .projects
                .as_ref()
                .and_then(Read::ready)
                .map_or(0, Vec::len);
            move_index_delta(&mut self.project_selection, length, delta);
            if let Some(project) = self
                .projects
                .as_ref()
                .and_then(Read::ready)
                .and_then(|p| p.get(self.project_selection))
            {
                self.remembered_project_id = Some(project.id);
            }
        }
    }

    fn move_edge(&mut self, end: bool) {
        self.move_step(if end {
            isize::MAX / 2
        } else {
            -(isize::MAX / 2)
        });
    }

    fn open_selection(&mut self, transport: Transport<'_>) {
        if let Some(page) = &self.page {
            if page.detail.is_none()
                && let Some(item) = page
                    .runs
                    .ready()
                    .and_then(|value| value.items.get(page.selection))
            {
                self.request_detail(item.run_id, transport);
            }
        } else if let Some(project) = self
            .projects
            .as_ref()
            .and_then(Read::ready)
            .and_then(|projects| projects.get(self.project_selection))
        {
            self.request_page(project.clone(), None, transport);
        }
    }

    fn next_page(&mut self, transport: Transport<'_>) {
        if let Some(page) = &self.page
            && page.detail.is_none()
            && let Some(cursor) = page
                .runs
                .ready()
                .and_then(|value| value.next_cursor.clone())
        {
            self.request_page(page.project.clone(), Some(cursor), transport);
        }
    }

    fn reload(&mut self, transport: Transport<'_>) {
        if let Some(page) = &self.page {
            if let Some(detail) = &page.detail {
                if !matches!(detail.version, Read::Pending) {
                    self.request_detail(detail.id, transport);
                }
            } else if !matches!(page.runs, Read::Pending) {
                self.request_page(page.project.clone(), None, transport);
            }
        } else if !matches!(self.projects, Some(Read::Pending)) {
            self.request_projects(transport);
        }
    }

    pub(crate) fn handle_key(&mut self, key: KeyEvent, transport: Transport<'_>) -> bool {
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return false;
        }
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => self.move_step(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_step(-1),
            KeyCode::PageDown => self.move_step(10),
            KeyCode::PageUp => self.move_step(-10),
            KeyCode::Home => self.move_edge(false),
            KeyCode::End => self.move_edge(true),
            KeyCode::Enter => self.open_selection(transport),
            KeyCode::Char('n') => self.next_page(transport),
            KeyCode::Char('r') => self.reload(transport),
            KeyCode::Char('e' | 't') => {
                if let Some(page) = &self.page
                    && let Some(detail) = &page.detail
                {
                    Self::request_run_events(page.project.id, detail.id, transport);
                } else {
                    return false;
                }
            }
            KeyCode::Esc => {
                if let Some(page) = &mut self.page
                    && page.detail.take().is_none()
                {
                    self.page = None;
                }
            }
            _ => return false,
        }
        true
    }

    pub(crate) fn lines(&self, rows: usize, width: usize, ascii_only: bool) -> Vec<Line<'static>> {
        let chrome = |s: &str| crate::spaces::theme::ascii_fold_opt(ascii_only, s);
        if let Some(page) = &self.page {
            return page.lines(rows, width, ascii_only);
        }
        let mut lines = vec![Line::from(chrome("Choisir un projet"))];
        match &self.projects {
            None | Some(Read::Pending) => lines.push(Line::from(chrome("Lecture des projets..."))),
            Some(Read::Failed(reason)) => {
                lines.push(error_line(
                    &chrome("Lecture des projets impossible"),
                    reason,
                    width,
                    ascii_only,
                ));
                lines.push(Line::from(chrome("r : réessayer")));
            }
            Some(Read::Ready(projects)) if projects.is_empty() => {
                lines.push(Line::from(chrome("Aucun projet accessible.")));
                lines.push(Line::from(chrome("r : relire les projets")));
            }
            Some(Read::Ready(projects)) => {
                lines.push(Line::from(chrome(
                    "j/k : choisir · Entrée : lister les runs",
                )));
                for (index, project) in visible(projects, self.project_selection, rows) {
                    let mark = if index == self.project_selection {
                        ">"
                    } else {
                        " "
                    };
                    let row = format!(
                        "{mark} {} {} {}",
                        project.name,
                        if ascii_only { "|" } else { "·" },
                        project.id
                    );
                    lines.push(Line::from(fit(&row, width, ascii_only)));
                }
            }
        }
        lines
    }
}

impl Page {
    fn lines(&self, rows: usize, width: usize, ascii_only: bool) -> Vec<Line<'static>> {
        let chrome = |s: &str| crate::spaces::theme::ascii_fold_opt(ascii_only, s);
        let sep = if ascii_only { "|" } else { "·" };
        let mut lines = vec![Line::from(fit(
            &format!("{} : {}", chrome("Projet"), self.project.name),
            width,
            ascii_only,
        ))];
        if let Some(detail) = &self.detail {
            let detail_rows = rows.saturating_add(4).saturating_sub(lines.len());
            lines.extend(detail.lines(detail_rows, width, ascii_only));
            return lines;
        }

        lines.push(Line::from(chrome("Échap : projets · r : première page")));
        match &self.runs {
            Read::Pending => lines.push(Line::from(chrome("Lecture des runs..."))),
            Read::Failed(reason) => {
                lines.push(error_line(
                    &chrome("Lecture des runs impossible"),
                    reason,
                    width,
                    ascii_only,
                ));
            }
            Read::Ready(page) => {
                if page.next_cursor.is_some() {
                    lines.push(Line::from(chrome("n : page suivante")));
                } else {
                    lines.push(Line::from(chrome("Fin de la liste")));
                }
                if page.items.is_empty() {
                    lines.push(Line::from(chrome("Aucun run sur cette page.")));
                } else {
                    lines.push(Line::from(chrome("j/k : choisir · Entrée : ouvrir le run")));
                    for (index, run) in visible(&page.items, self.selection, rows) {
                        let mark = if index == self.selection { ">" } else { " " };
                        let version = sanitize_single_line(&run.workflow_version_id);
                        let row = format!("{mark} {} {sep} {version}", run.run_id);
                        lines.push(Line::from(fit(&row, width, ascii_only)));
                    }
                }
            }
        }
        lines
    }
}

impl Detail {
    fn lines(&self, rows: usize, width: usize, ascii_only: bool) -> Vec<Line<'static>> {
        let chrome = |s: &str| crate::spaces::theme::ascii_fold_opt(ascii_only, s);
        let sep = if ascii_only { "|" } else { "·" };
        let mut lines = vec![
            Line::from(format!("Run : {}", self.id)),
            Line::from(fit(
                &chrome("Échap : retour aux runs · e/t : SearchEvents · j/k : défiler"),
                width,
                ascii_only,
            )),
        ];
        let version = match &self.version {
            Read::Pending => {
                lines.push(Line::from(chrome("Lecture du run...")));
                return lines;
            }
            Read::Failed(reason) => {
                lines.push(error_line(
                    &chrome("Lecture du run impossible"),
                    reason,
                    width,
                    ascii_only,
                ));
                lines.push(Line::from(chrome("r : réessayer")));
                return lines;
            }
            Read::Ready(version) => version,
        };
        lines.push(Line::from(format!(
            "{} : {}",
            chrome("Version engagée"),
            sanitize_single_line(version)
        )));
        let Some(meta) = &self.meta else {
            lines.push(Line::from(chrome("Coût : Coût inconnu")));
            return lines;
        };
        let obs = meta
            .last_observation
            .as_deref()
            .unwrap_or("aucune observation lue");
        let unknown_cost = chrome("Coût inconnu");
        let cost = meta.cost_summary.as_deref().unwrap_or(&unknown_cost);
        lines.push(Line::from(format!(
            "{} {sep} mission {} {sep} version {}",
            meta.state, meta.mission_id, meta.version
        )));
        lines.push(Line::from(format!(
            "{} : {obs}",
            chrome("Dernière observation")
        )));
        lines.push(Line::from(fit(
            &format!("{} : {cost}", chrome("Coût")),
            width,
            ascii_only,
        )));

        // Les titres trop larges ne doivent pas déplacer la dernière observation
        // au-delà du nombre de lignes réservé par le défilement.
        for line in &mut lines {
            if line.width() > width {
                *line = Line::from(fit(&line.to_string(), width, ascii_only));
            }
        }
        let body_rows = rows.saturating_sub(lines.len()).max(1);
        let total = meta.line_count();
        let selected = self.selected_line.min(total.saturating_sub(1));
        let start = selected.min(total.saturating_sub(body_rows));
        let steps = meta
            .step_lines
            .iter()
            .map(|step| Line::from(fit(step, width, ascii_only)));
        let events = meta
            .events
            .iter()
            .map(|event| run_event_line(event, width, ascii_only));
        for (index, line) in steps.chain(events).enumerate().skip(start).take(body_rows) {
            let line = if total > body_rows && index == selected {
                line.style(Style::default().add_modifier(Modifier::REVERSED))
            } else {
                line
            };
            lines.push(line);
        }
        lines
    }
}

fn run_event_line(event: &RunEventEntry, width: usize, ascii_only: bool) -> Line<'static> {
    let sep = if ascii_only { "|" } else { "·" };
    let suffix = if event.summary.is_empty() {
        String::new()
    } else {
        format!(" {sep} {}", event.summary)
    };
    Line::from(fit(
        &format!("  #{} {}{suffix}", event.sequence, event.event_type),
        width,
        ascii_only,
    ))
}

fn send<T>(transport: Transport<'_>, command: BackendCommand) -> Read<T> {
    if let Some(tx) = transport
        && tx.try_send(command).is_ok()
    {
        Read::Pending
    } else {
        Read::Failed(String::from("Canal de lecture indisponible"))
    }
}

fn project_choices(result: &Value) -> Result<Vec<Project>, String> {
    result
        .as_array()
        .ok_or("Liste des projets illisible")?
        .iter()
        .map(|value| {
            let id = value
                .get("project_id")
                .and_then(Value::as_str)
                .and_then(|raw| raw.parse().ok())
                .ok_or("Identifiant de projet illisible")?;
            let name = value
                .get("name")
                .and_then(Value::as_str)
                .ok_or("Nom de projet illisible")?;
            Ok(Project {
                id,
                name: sanitize_single_line(name),
            })
        })
        .collect()
}

fn move_index_delta(index: &mut usize, length: usize, delta: isize) {
    if length == 0 {
        *index = 0;
        return;
    }
    let last = length.saturating_sub(1);
    *index = if delta >= 0 {
        index.saturating_add(delta.unsigned_abs()).min(last)
    } else {
        index.saturating_sub(delta.unsigned_abs())
    };
}

fn visible<T>(items: &[T], selection: usize, rows: usize) -> impl Iterator<Item = (usize, &T)> {
    let start = selection
        .saturating_add(1)
        .saturating_sub(rows)
        .min(items.len().saturating_sub(rows));
    items.iter().enumerate().skip(start).take(rows)
}

fn fit(text: &str, width: usize, ascii_only: bool) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    let budget = width.saturating_sub(1);
    let mut line = String::new();
    let mut used = 0;
    for grapheme in text.graphemes(true) {
        let length = grapheme.width();
        if used + length > budget {
            break;
        }
        line.push_str(grapheme);
        used += length;
    }
    line.push(if ascii_only { '~' } else { '…' });
    line
}

fn error_line(label: &str, reason: &str, width: usize, ascii_only: bool) -> Line<'static> {
    let sep = if ascii_only { "|" } else { "·" };
    Line::from(fit(
        &format!("{label} {sep} {}", sanitize_single_line(reason)),
        width,
        ascii_only,
    ))
}

// Keep the cached row count stable when the terminal is resized. Reserve four
// cells for the frame at the supported minimum width of 80 columns.
const RUN_DETAIL_CELLS: usize = 76;

fn push_run_field(lines: &mut Vec<String>, text: &str) {
    let text = sanitize_single_line(text);
    let (mut start, mut width) = (0, 0);
    for (offset, cluster) in text.grapheme_indices(true) {
        let cells = cluster.width();
        if width + cells > RUN_DETAIL_CELLS {
            lines.push(text[start..offset].to_owned());
            start = offset;
            width = 0;
        }
        width += cells;
    }
    lines.push(text[start..].to_owned());
}

fn run_step_lines(result: &Value) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(steps) = result.get("steps").and_then(Value::as_array) {
        let coverage = result.get("steps_coverage");
        let status = coverage
            .and_then(|c| c.get("status"))
            .and_then(Value::as_str)
            .unwrap_or("non fournie");
        lines.push(format!(
            "Étapes observées : {} · couverture {status}",
            steps.len()
        ));
        for step in steps {
            let text = |key| step.get(key).and_then(Value::as_str).unwrap_or("?");
            lines.push(sanitize_single_line(&format!(
                "Étape {} · {}",
                text("step_id"),
                text("state"),
            )));
            push_run_field(
                &mut lines,
                &format!("  nœud {}", text("definition_node_id")),
            );
            lines.push(format!(
                "  tentative {} · rév {}",
                step.get("step_attempt")
                    .map_or_else(|| "?".into(), Value::to_string),
                step.get("revision")
                    .map_or_else(|| "?".into(), Value::to_string),
            ));
            push_run_field(
                &mut lines,
                &format!(
                    "  itérations {}",
                    step.get("iteration_vector")
                        .map_or_else(|| "[]".into(), Value::to_string)
                ),
            );
            if let Some(duration) = step.get("duration_ms").and_then(Value::as_u64) {
                lines.push(format!("  Durée observée {duration} ms"));
            }
            if step.get("approval_required").and_then(Value::as_bool) == Some(true) {
                lines.push("  Approbation humaine requise".to_owned());
            }
            if let Some(code) = step.get("failure_code").and_then(Value::as_str) {
                lines.push(sanitize_single_line(&format!("  Erreur observée {code}")));
            }
        }
    }
    if let Some(actions) = result.get("replay_actions").and_then(Value::as_array) {
        for action in actions {
            let local_observation =
                action.get("action_type").and_then(Value::as_str) == Some("demo.data.observe");
            let outputs = action.get("outputs");
            if let Some(node) = action.get("definition_node_id").and_then(Value::as_str) {
                let state = action
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or("état non fourni");
                lines.push(sanitize_single_line(&format!(
                    "Action {}",
                    action
                        .get("action_id")
                        .and_then(Value::as_str)
                        .unwrap_or("?")
                )));
                let caption = sanitize_single_line(&format!("  nœud {node} · {state}"));
                if caption.width() <= RUN_DETAIL_CELLS {
                    lines.push(caption);
                } else {
                    push_run_field(&mut lines, &format!("  nœud {node}"));
                    lines.push(sanitize_single_line(&format!("  état {state}")));
                }
                if let Some(duration) = action.get("duration_ms").and_then(Value::as_u64) {
                    lines.push(format!("  Durée observée {duration} ms"));
                }
                if local_observation
                    && state == "observed_success"
                    && outputs.and_then(Value::as_object).is_some_and(|object| {
                        object.len() == 1
                            && object.get("mutation_count").and_then(Value::as_u64) == Some(0)
                    })
                {
                    lines.push("  Mutations observées : 0".to_owned());
                }
            }
            if !local_observation && let Some(outputs) = outputs {
                lines.extend(csv_report_output_lines(outputs));
            }
        }
    }
    if let Some(terminal) = result.get("terminal_observation").filter(|v| v.is_object()) {
        lines.push(sanitize_single_line(&format!(
            "Arrêt observé · nœud {} · {} · {}",
            terminal
                .get("definition_node_id")
                .and_then(Value::as_str)
                .unwrap_or("?"),
            terminal.get("state").and_then(Value::as_str).unwrap_or("?"),
            terminal
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("message non fourni")
        )));
    }
    lines
}

fn append_csv_totals(lines: &mut Vec<String>, column: &Value) {
    // ReconciliationSummary carries signed i128 totals as decimal strings.
    let amounts: Vec<_> = [
        ("left_total_minor", "Total à gauche"),
        ("right_total_minor", "Total à droite"),
        ("delta_minor", "Écart observé"),
    ]
    .into_iter()
    .filter_map(|(field, side)| {
        let amount = column.get(field)?.as_str()?;
        Some(sanitize_single_line(&format!("{side} : {amount}")))
    })
    .collect();
    let name = sanitize_single_line(column.get("column").and_then(Value::as_str).unwrap_or("?"));
    let mut prefix = format!("CSV {name} · ");
    // Long headings get their own rows. Keep every total intact at 80 columns.
    let width = prefix.width();
    if amounts.iter().any(|value| width + value.width() > 76) {
        let mut heading = String::from("CSV colonne : ");
        for cluster in name.graphemes(true) {
            if heading.width() + cluster.width() > 76 {
                lines.push(std::mem::take(&mut heading));
            }
            heading.push_str(cluster);
        }
        lines.push(heading);
        prefix = String::from("  ");
    }
    lines.extend(amounts.into_iter().map(|value| format!("{prefix}{value}")));
}

fn csv_report_output_lines(outputs: &Value) -> Vec<String> {
    if outputs.get("report_complete").is_none() {
        return Vec::new();
    }
    let mut lines = Vec::new();
    for (key, label) in [
        ("report_complete", "CSV rapport complet observé"),
        ("all_matched", "CSV correspondance totale observée"),
        ("mutation_count", "CSV mutations observées"),
        ("report_content_hash", "CSV contenu CAS"),
        ("report_digest", "CSV empreinte du rapport"),
        ("left_source_digest", "CSV source gauche"),
        ("right_source_digest", "CSV source droite"),
        ("data_revision_id", "CSV révision des données"),
    ] {
        if let Some(value) = outputs.get(key) {
            let text = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned);
            lines.push(sanitize_single_line(&format!("{label} : {text}")));
        }
    }
    if let Some(summary) = outputs.get("summary") {
        for (key, label) in [
            ("left_row_count", "Lignes à gauche"),
            ("right_row_count", "Lignes à droite"),
            ("matched_count", "Lignes concordantes"),
            ("missing_left_count", "Absentes à gauche"),
            ("missing_right_count", "Absentes à droite"),
            ("mismatch_count", "Écarts de colonnes ou de montants"),
            ("duplicate_count", "Groupes de clés en doublon"),
        ] {
            if let Some(count) = summary.get(key).and_then(Value::as_u64) {
                lines.push(format!("CSV {label} : {count}"));
            }
        }
        for (key, label) in [
            ("counts", "CSV décomptes"),
            ("amount_totals", "CSV montants exacts"),
        ] {
            if let Some(value) = summary.get(key) {
                if let Some(values) = value.as_object() {
                    for (name, value) in values {
                        let text = value
                            .as_str()
                            .map_or_else(|| value.to_string(), str::to_owned);
                        lines.push(sanitize_single_line(&format!("{label} · {name} : {text}")));
                    }
                } else if key == "amount_totals"
                    && let Some(columns) = value.as_array()
                {
                    if !columns.is_empty() {
                        lines.push("CSV montants exacts (unités mineures)".to_owned());
                    }
                    for column in columns {
                        append_csv_totals(&mut lines, column);
                    }
                } else {
                    lines.push(sanitize_single_line(&format!("{label} : {value}")));
                }
            }
        }
    }
    lines
}

#[cfg(test)]
mod v2_tests {
    #[test]
    fn t_v2_tui_run_detail_scroll_reaches_late_actions_and_events() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use unleash_protocol::OperationName;

        let run_id: unleash_domain::RunId = "11111111-1111-4111-8111-111111111111".parse().unwrap();
        let mut workflows = super::Workflows {
            page: Some(super::Page {
                project: super::Project {
                    id: "22222222-2222-4222-8222-222222222222".parse().unwrap(),
                    name: "Alpha".to_owned(),
                },
                ticket: 0,
                runs: super::Read::Pending,
                selection: 0,
                detail: None,
            }),
            ..super::Workflows::default()
        };
        let (tx, _rx) = tokio::sync::mpsc::channel(4);
        workflows.request_detail(run_id, Some(&tx));
        let actions = (0..24)
            .map(|index| {
                serde_json::json!({
                    "action_id": format!("00000000-0000-4000-8000-{index:012}"),
                    "definition_node_id": format!("moteur-{index}"),
                    "state": "observed_success",
                    "duration_ms": index,
                })
            })
            .collect::<Vec<_>>();
        workflows.apply_query_answered(
            OperationName::GetRun,
            &serde_json::json!({"run_id": run_id, "state": "succeeded", "replay_actions": actions}),
        );
        let cursor = serde_json::from_value(serde_json::json!({
            "stream_id": "33333333-3333-4333-8333-333333333333", "sequence": 87,
        }))
        .unwrap();
        workflows.detail_read_with_transport(
            workflows.ticket,
            Ok(("version-1".to_owned(), cursor)),
            Some(&tx),
        );
        workflows.apply_query_answered(
            OperationName::SearchEvents,
            &serde_json::json!({"items": [{
                "aggregate_id": run_id, "sequence": 87, "event_type": "RunTerminated",
                "payload": {"reason": "terminé"},
            }]}),
        );

        let draw = |workflows: &super::Workflows| {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 14)).unwrap();
            terminal
                .draw(|frame| {
                    frame.render_widget(
                        ratatui::widgets::Paragraph::new(workflows.lines(10, 80, false)),
                        frame.area(),
                    );
                })
                .unwrap();
            terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(ratatui::buffer::Cell::symbol)
                .collect::<String>()
        };
        let first = draw(&workflows);
        assert!(first.contains("nœud moteur-0"));
        assert!(!first.contains("nœud moteur-23"));
        assert!(!first.contains("#87 RunTerminated"));

        assert!(workflows.handle_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE), None));
        let page_down = draw(&workflows);
        assert!(!page_down.contains("nœud moteur-0"));
        assert!(page_down.contains(&format!("Run : {run_id}")));

        assert!(workflows.handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE), None));
        let end = draw(&workflows);
        assert!(end.contains("nœud moteur-23"));
        assert!(end.contains("Durée observée 23 ms"));
        assert!(end.contains("#87 RunTerminated"));
        assert!(end.contains("Version engagée : version-1"));

        assert!(workflows.handle_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE), None));
        assert_eq!(draw(&workflows), first);
    }

    #[test]
    fn t_v2_tui_run_steps_preserve_coordinates_and_report_partial_coverage() {
        let lines = super::run_step_lines(&serde_json::json!({
            "steps":[{"step_id":"step-7","definition_node_id":"csv-rows","state":"waiting","step_attempt":2,"revision":3,"iteration_vector":[4,1]}],
            "steps_coverage":{"status":"truncated","limit":1000},
            "replay_actions":[{"action_id":"action-leaf","definition_node_id":"csv-child","state":"observed"}],
            "terminal_observation":{"definition_node_id":"stop","state":"failed","message":"Arrêt explicite"}
        })).join("\n");
        for expected in [
            "step-7",
            "csv-rows",
            "waiting",
            "tentative 2",
            "rév 3",
            "[4,1]",
            "truncated",
            "stop",
            "Arrêt explicite",
            "action-leaf",
            "csv-child",
            "observed",
        ] {
            assert!(lines.contains(expected), "{expected}: {lines}");
        }
    }
    #[test]
    fn t_v2_tui_run_reports_only_retained_duration_and_approval() {
        let lines = super::run_step_lines(&serde_json::json!({
            "steps":[
                {"step_id":"step-7","definition_node_id":"csv-rows","state":"awaiting_decision"},
                {"step_id":"step-8","definition_node_id":"integrate","state":"waiting_evidence",
                    "approval_required":true},
                {"step_id":"step-9","definition_node_id":"check","state":"failed",
                    "duration_ms":0,"failure_code":"CONTRACT_VIOLATION"}
            ],
            "replay_actions":[{"action_id":"action-leaf","definition_node_id":"csv-child",
                "state":"observed_success","duration_ms":9}]
        }));
        let rendered = lines.join("\n");
        assert_eq!(rendered.matches("Approbation humaine requise").count(), 1);
        assert_eq!(rendered.matches("Durée observée").count(), 2);
        assert!(rendered.contains("Durée observée 0 ms"));
        assert!(rendered.contains("Durée observée 9 ms"));
        assert!(rendered.contains("Erreur observée CONTRACT_VIOLATION"));
        assert!(rendered.contains("awaiting_decision"));
    }

    #[test]
    fn t_v2_tui_run_renders_only_retained_local_observation_mutation_count() {
        let lines = super::run_step_lines(&serde_json::json!({
            "replay_actions": [
                {"definition_node_id":"valid","state":"observed_success",
                    "action_type":"demo.data.observe","outputs":{"mutation_count":0}},
                {"definition_node_id":"unknown","state":"outcome_unknown",
                    "action_type":"demo.data.observe","outputs":{"mutation_count":0}},
                {"definition_node_id":"unavailable","state":"observed_success",
                    "action_type":"demo.data.observe"},
                {"definition_node_id":"malformed","state":"observed_success",
                    "action_type":"demo.data.observe","outputs":{"mutation_count":1}},
                {"definition_node_id":"foreign","state":"observed_success",
                    "action_type":"demo.data.render","outputs":{"mutation_count":0}},
                {"definition_node_id":"private","state":"observed_success",
                    "action_type":"demo.data.observe",
                    "outputs":{"mutation_count":0,"unrecognised":"secret-content"}},
                {"state":"observed_success","action_type":"demo.data.observe",
                    "outputs":{"mutation_count":0}}
            ]
        }));
        let evidence = lines
            .windows(2)
            .filter(|pair| matches!(pair, [_, output] if output.contains("Mutations observées")))
            .collect::<Vec<_>>();
        let [first] = evidence.as_slice() else {
            panic!("Une seule observation authentifiée attendue : {lines:?}");
        };
        let [action, output] = *first else {
            panic!("L'observation doit rester rattachée à l'action : {first:?}");
        };
        assert!(action.contains("nœud valid · observed_success"));
        assert_eq!(output.trim(), "Mutations observées : 0");
        assert!(!lines.iter().any(|line| line.contains("secret-content")));
    }

    #[test]
    fn t_v2_tui_csv_outputs_render_exact_observations_without_float_conversion() {
        let amount = "170141183460469231731687303715884105727";
        let result = serde_json::json!({"replay_actions":[{
            "outputs":{"report_complete":true,"all_matched":false,"mutation_count":0,
                "report_content_hash":"cas-retained","report_digest":"digest-retained",
                "summary":{"counts":{"matched":2,"different":1},"amount_totals":{"left":amount,"right":"-9007199254740993"}}
            }
        }]});
        let lines = super::run_step_lines(&result);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(180, 24)).unwrap();
        terminal
            .draw(|frame| {
                frame.render_widget(
                    ratatui::widgets::Paragraph::new(lines.join("\n")),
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
            amount,
            "-9007199254740993",
            "rapport complet observé : true",
            "correspondance totale observée : false",
            "mutations observées : 0",
            "different : 1",
            "cas-retained",
            "digest-retained",
        ] {
            assert!(screen.contains(expected), "{expected}: {screen}");
        }
        assert!(super::csv_report_output_lines(&serde_json::json!({})).is_empty());
    }
}

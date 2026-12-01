// SPDX-License-Identifier: Apache-2.0
//! Navigation et projection des lectures Workflows (REQ-WF-001, PAR-WORKFLOWS-05).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::text::Line;
use serde_json::Value;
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

#[derive(Debug)]
struct Detail {
    id: RunId,
    ticket: u64,
    version: Read<String>,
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
    page: Option<Page>,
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
            self.project_selection = self.project_selection.min(choices.len().saturating_sub(1));
        }
        cursor
    }

    pub(crate) fn page_read(
        &mut self,
        ticket: u64,
        result: Result<(RunPage, EventCursor), String>,
    ) -> Option<EventCursor> {
        self.page
            .as_mut()
            .filter(|page| page.ticket == ticket)?
            .runs
            .finish(result.map(|(page, cursor)| (page, Some(cursor))))
    }

    pub(crate) fn detail_read(
        &mut self,
        ticket: u64,
        result: Result<(String, EventCursor), String>,
    ) -> Option<EventCursor> {
        self.page
            .as_mut()?
            .detail
            .as_mut()
            .filter(|detail| detail.ticket == ticket)?
            .version
            .finish(result.map(|(version, cursor)| (version, Some(cursor))))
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

    fn move_selection(&mut self, down: bool) {
        if let Some(page) = &mut self.page {
            if page.detail.is_none() {
                let length = page.runs.ready().map_or(0, |value| value.items.len());
                move_index(&mut page.selection, length, down);
            }
        } else {
            let length = self
                .projects
                .as_ref()
                .and_then(Read::ready)
                .map_or(0, Vec::len);
            move_index(&mut self.project_selection, length, down);
        }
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
            KeyCode::Down | KeyCode::Char('j') => self.move_selection(true),
            KeyCode::Up | KeyCode::Char('k') => self.move_selection(false),
            KeyCode::Enter => self.open_selection(transport),
            KeyCode::Char('n') => self.next_page(transport),
            KeyCode::Char('r') => self.reload(transport),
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

    pub(crate) fn lines(&self, rows: usize, width: usize) -> Vec<Line<'static>> {
        if let Some(page) = &self.page {
            return page.lines(rows, width);
        }
        let mut lines = vec![Line::from("Choisir un projet")];
        match &self.projects {
            None | Some(Read::Pending) => lines.push(Line::from("Lecture des projets…")),
            Some(Read::Failed(reason)) => {
                lines.push(error_line("Lecture des projets impossible", reason, width));
                lines.push(Line::from("r : réessayer"));
            }
            Some(Read::Ready(projects)) if projects.is_empty() => {
                lines.push(Line::from("Aucun projet accessible."));
                lines.push(Line::from("r : relire les projets"));
            }
            Some(Read::Ready(projects)) => {
                lines.push(Line::from("j/k : choisir · Entrée : lister les runs"));
                for (index, project) in visible(projects, self.project_selection, rows) {
                    let mark = if index == self.project_selection {
                        ">"
                    } else {
                        " "
                    };
                    let row = format!("{mark} {} · {}", project.name, project.id);
                    lines.push(Line::from(fit(&row, width)));
                }
            }
        }
        lines
    }
}

impl Page {
    fn lines(&self, rows: usize, width: usize) -> Vec<Line<'static>> {
        let mut lines = vec![Line::from(fit(
            &format!("Projet : {}", self.project.name),
            width,
        ))];
        if let Some(detail) = &self.detail {
            lines.push(Line::from(format!("Run : {}", detail.id)));
            lines.push(Line::from("Échap : retour aux runs"));
            match &detail.version {
                Read::Pending => lines.push(Line::from("Lecture du run…")),
                Read::Failed(reason) => {
                    lines.push(error_line("Lecture du run impossible", reason, width));
                    lines.push(Line::from("r : réessayer"));
                }
                Read::Ready(version) => lines.push(Line::from(format!(
                    "Version engagée : {}",
                    sanitize_single_line(version)
                ))),
            }
            return lines;
        }

        lines.push(Line::from("Échap : projets · r : première page"));
        match &self.runs {
            Read::Pending => lines.push(Line::from("Lecture des runs…")),
            Read::Failed(reason) => {
                lines.push(error_line("Lecture des runs impossible", reason, width));
            }
            Read::Ready(page) => {
                if page.next_cursor.is_some() {
                    lines.push(Line::from("n : page suivante"));
                } else {
                    lines.push(Line::from("Fin de la liste"));
                }
                if page.items.is_empty() {
                    lines.push(Line::from("Aucun run sur cette page."));
                } else {
                    lines.push(Line::from("j/k : choisir · Entrée : ouvrir le run"));
                    for (index, run) in visible(&page.items, self.selection, rows) {
                        let mark = if index == self.selection { ">" } else { " " };
                        let version = sanitize_single_line(&run.workflow_version_id);
                        let row = format!("{mark} {} · {version}", run.run_id);
                        lines.push(Line::from(fit(&row, width)));
                    }
                }
            }
        }
        lines
    }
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

fn move_index(index: &mut usize, length: usize, down: bool) {
    *index = if down {
        index.saturating_add(1).min(length.saturating_sub(1))
    } else {
        index.saturating_sub(1)
    };
}

fn visible<T>(items: &[T], selection: usize, rows: usize) -> impl Iterator<Item = (usize, &T)> {
    let start = selection
        .saturating_add(1)
        .saturating_sub(rows)
        .min(items.len().saturating_sub(rows));
    items.iter().enumerate().skip(start).take(rows)
}

fn fit(text: &str, width: usize) -> String {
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
    line.push('~');
    line
}

fn error_line(label: &str, reason: &str, width: usize) -> Line<'static> {
    Line::from(fit(
        &format!("{label} · {}", sanitize_single_line(reason)),
        width,
    ))
}

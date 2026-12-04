// SPDX-License-Identifier: Apache-2.0
//! Corps de la charge M0 de la TUI : arbre des agents, timeline paginée, diff, éditeur, PTY et
//! inspecteur. Il est rendu dans les dix espaces en mode fixture (banc `T-F015-015`) et dans tout
//! espace réel dont la vue dédiée n'est pas encore réalisée.

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, List, ListItem, Paragraph, Wrap};

use crate::sanitize::sanitize_single_line;
use crate::state::{FocusPane, InputMode, TuiState};
use crate::ui::{border_set, focus_style};

/// Dessine le corps de la charge M0 : trois colonnes à partir de 100×30, un panneau sinon.
pub(crate) fn draw(frame: &mut Frame<'_>, area: Rect, state: &mut TuiState) {
    let compact = area.width < 100 || area.height < 30;
    if compact {
        draw_compact_body(frame, area, state);
    } else {
        draw_standard_body(frame, area, state);
    }
}

fn draw_standard_body(frame: &mut Frame<'_>, area: Rect, state: &mut TuiState) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints(if state.inspector_open {
            vec![
                Constraint::Percentage(34),
                Constraint::Percentage(38),
                Constraint::Percentage(28),
            ]
        } else {
            vec![Constraint::Percentage(48), Constraint::Percentage(52)]
        })
        .split(area);

    if let Some(left) = cols.first().copied() {
        let left_split = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
            .split(left);
        if let Some(top_l) = left_split.first().copied() {
            draw_agent_tree(frame, top_l, state);
        }
        if let Some(bot_l) = left_split.get(1).copied() {
            draw_timeline(frame, bot_l, state);
        }
    }

    if let Some(center) = cols.get(1).copied() {
        let center_split = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Percentage(40),
                Constraint::Percentage(30),
                Constraint::Percentage(30),
            ])
            .split(center);
        if let Some(top_c) = center_split.first().copied() {
            draw_diff_viewer(frame, top_c, state);
        }
        if let Some(mid_c) = center_split.get(1).copied() {
            draw_editor(frame, mid_c, state);
        }
        if let Some(bot_c) = center_split.get(2).copied() {
            state.pty.render_into(
                bot_c,
                frame.buffer_mut(),
                state.capabilities.ascii_only,
                state.capabilities.no_color,
            );
        }
    }

    if state.inspector_open
        && let Some(right) = cols.get(2).copied()
    {
        draw_inspector(frame, right, state);
    }
}

fn draw_compact_body(frame: &mut Frame<'_>, area: Rect, state: &mut TuiState) {
    if state.inspector_open && state.mode == InputMode::Navigation {
        draw_inspector(frame, area, state);
        return;
    }
    match state.focus {
        FocusPane::AgentTree => draw_agent_tree(frame, area, state),
        FocusPane::Timeline => draw_timeline(frame, area, state),
        FocusPane::DiffViewer => draw_diff_viewer(frame, area, state),
        FocusPane::Editor => draw_editor(frame, area, state),
        FocusPane::Pty => state.pty.render_into(
            area,
            frame.buffer_mut(),
            state.capabilities.ascii_only,
            state.capabilities.no_color,
        ),
    }
}

/// Lignes de la charge M0 en lecture linéaire.
pub(crate) fn linear_lines(state: &TuiState) -> Vec<Line<'static>> {
    let agent_line = state.selected_agent().map_or_else(
        || String::from("Aucun agent sélectionné"),
        |a| format!("{} [{} / {}]", a.name, a.logical_state, a.invocation_state),
    );
    let event_line = state.selected_event().map_or_else(
        || String::from("Aucun événement sélectionné"),
        |e| e.summary.clone(),
    );
    vec![
        Line::from(format!(
            "Agents chargés: {} ({} visibles)",
            state.agents.len(),
            state.visible_agent_indices.len()
        )),
        Line::from(format!("Sélection agent: {agent_line}")),
        Line::from(format!("Événements chargés: {}", state.event_page.len())),
        Line::from(format!("Sélection événement: {event_line}")),
        Line::from(format!(
            "Lignes du diff chargées: {}",
            state.diff_window_cache.len()
        )),
    ]
}

fn draw_agent_tree(frame: &mut Frame<'_>, area: Rect, state: &mut TuiState) {
    let focused = state.focus == FocusPane::AgentTree;
    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(border_set(state.capabilities.ascii_only))
        .border_style(focus_style(focused, state.capabilities.no_color))
        .title(format!(
            " Agents ({}/{} visibles) ",
            state.visible_agent_indices.len(),
            state.agents.len()
        ));
    let inner = block.inner(area);
    let height = usize::from(inner.height).max(1);

    if state.selected_agent_pos < state.agent_scroll {
        state.agent_scroll = state.selected_agent_pos;
    } else if state.selected_agent_pos >= state.agent_scroll + height {
        state.agent_scroll = state.selected_agent_pos + 1 - height;
    }

    let items: Vec<ListItem<'_>> = state
        .visible_agent_indices
        .iter()
        .enumerate()
        .skip(state.agent_scroll)
        .take(height)
        .filter_map(|(vis_idx, &agent_idx)| {
            let agent = state.agents.get(agent_idx)?;
            let indent = "  ".repeat(usize::from(agent.depth));
            let marker = if agent.has_children {
                if state.collapsed_agent_ids.contains(&agent.id) {
                    "[+]"
                } else {
                    "[-]"
                }
            } else if state.capabilities.ascii_only {
                " - "
            } else {
                " · "
            };
            let selected_prefix = if vis_idx == state.selected_agent_pos {
                ">"
            } else {
                " "
            };
            let line = format!(
                "{selected_prefix}{indent}{marker} {} {} [{}|inv:{}]",
                agent.level, agent.name, agent.logical_state, agent.invocation_state
            );
            let style = if vis_idx == state.selected_agent_pos {
                crate::spaces::theme::ovpt_accent_style(state.capabilities.no_color)
            } else {
                Style::default()
            };
            Some(ListItem::new(line).style(style))
        })
        .collect();

    let list = List::new(items).block(block);
    frame.render_widget(list, area);
}

fn draw_timeline(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let focused = state.focus == FocusPane::Timeline;
    let sep = if state.capabilities.ascii_only {
        "|"
    } else {
        "·"
    };
    let dash = if state.capabilities.ascii_only {
        "-"
    } else {
        "–"
    };
    let title = if state.event_page.is_empty() {
        format!(" Activité {sep} aucun événement chargé ")
    } else {
        format!(
            " Activité (page {}{dash}{}) ",
            state.event_page_offset + 1,
            state.event_page_offset + state.event_page.len()
        )
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(border_set(state.capabilities.ascii_only))
        .border_style(focus_style(focused, state.capabilities.no_color))
        .title(title);
    let inner = block.inner(area);
    let height = usize::from(inner.height).max(1);
    let start = state.selected_event_pos.saturating_sub(height / 2);

    let items: Vec<ListItem<'_>> = state
        .event_page
        .iter()
        .enumerate()
        .skip(start)
        .take(height)
        .map(|(idx, ev)| {
            let prefix = if idx == state.selected_event_pos {
                ">"
            } else {
                " "
            };
            let line = format!("{prefix} {}", ev.summary);
            let style = if idx == state.selected_event_pos {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                Style::default()
            };
            ListItem::new(line).style(style)
        })
        .collect();

    let list = List::new(items).block(block);
    frame.render_widget(list, area);
}

fn draw_diff_viewer(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let focused = state.focus == FocusPane::DiffViewer;
    let sep = if state.capabilities.ascii_only {
        "|"
    } else {
        "·"
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(border_set(state.capabilities.ascii_only))
        .border_style(focus_style(focused, state.capabilities.no_color))
        .title(if state.diff_window_cache.is_empty() {
            format!(" Diff {sep} aucun fichier chargé ")
        } else {
            format!(
                " Diff ({} lignes {sep} ligne {}) ",
                state.total_diff_lines,
                state.diff_scroll_line + 1
            )
        });
    let lines: Vec<Line<'_>> = state
        .diff_window_cache
        .iter()
        .map(|l| Line::from(sanitize_single_line(l)))
        .collect();
    let p = Paragraph::new(lines).block(block);
    frame.render_widget(p, area);
}

fn draw_editor(frame: &mut Frame<'_>, area: Rect, state: &mut TuiState) {
    let focused = state.focus == FocusPane::Editor || state.mode == InputMode::Editing;
    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(border_set(state.capabilities.ascii_only))
        .border_style(focus_style(focused, state.capabilities.no_color))
        .title(format!(
            " Editeur integre ({} lignes) [e: editer, Esc: naviguer] ",
            state.editor.line_count()
        ));
    state.editor.render_into_with_ascii(
        area,
        frame.buffer_mut(),
        block,
        state.capabilities.ascii_only,
        state.capabilities.no_color,
    );
}

fn draw_inspector(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(border_set(state.capabilities.ascii_only))
        .title(" Inspecteur (i: masquer) ");

    let mut lines = Vec::new();
    lines.push(Line::from(format!(
        "Espace : {}",
        state.active_space.label()
    )));
    if let Some(agent) = state.selected_agent() {
        lines.push(Line::from("--- Agent ---"));
        lines.push(Line::from(format!("ID : {}", agent.id)));
        lines.push(Line::from(format!("Nom : {}", agent.name)));
        lines.push(Line::from(format!(
            "Etats : {} / inv:{}",
            agent.logical_state, agent.invocation_state
        )));
        lines.push(Line::from(format!("Modèle : {}", agent.model)));
    }
    if let Some(ev) = state.selected_event() {
        lines.push(Line::from("--- Evénement ---"));
        lines.push(Line::from(format!("Seq : {}", ev.sequence)));
        lines.push(Line::from(format!("Type : {}", ev.event_type)));
        lines.push(Line::from(format!("Cause : {}", ev.causation)));
        lines.push(Line::from(format!("Sensibilité : {}", ev.sensitivity)));
    }
    if !state.notification_queue.is_empty() {
        lines.push(Line::from("--- Notifications bornées ---"));
        for msg in state.notification_queue.iter().rev().take(4) {
            lines.push(Line::from(msg.clone()));
        }
    }

    let p = Paragraph::new(lines).block(block).wrap(Wrap { trim: true });
    frame.render_widget(p, area);
}

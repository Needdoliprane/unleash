// SPDX-License-Identifier: Apache-2.0
//! Rendu Ratatui adaptatif de la TUI OVPT Unleash (`120x40` référence, `80x24` compact,
//! `NO_COLOR`, `--ascii`, mode linéaire lecteur d'écran).
//!
//! Le shell dessine la barre de contexte, les onglets, le pied de page et les voiles. Le corps est
//! délégué à l'espace actif par [`crate::spaces`] ; en mode fixture, la charge M0 garde son corps
//! dans les dix espaces.

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Tabs, Wrap};

use crate::sanitize::sanitize_single_line;
use crate::spaces::{self, shell};
use crate::state::{ConnectionBanner, InputMode, Space, TuiState};

/// Dessine une frame complète de l'application TUI sans aucune allocation non bornée.
pub fn draw(frame: &mut Frame<'_>, state: &mut TuiState) {
    let area = frame.area();
    draw_inner(frame, state, area);
    if state.capabilities.ascii_only {
        scrub_ascii_buffer(frame.buffer_mut());
    }
}

fn draw_inner(frame: &mut Frame<'_>, state: &mut TuiState, area: Rect) {
    if area.width < 20 || area.height < 10 {
        let msg = Paragraph::new(spaces::theme::ascii_fold_opt(
            state.capabilities.ascii_only,
            "Terminal trop étroit (minimum 20x10)",
        ));
        frame.render_widget(msg, area);
        return;
    }

    if state.capabilities.linear_reader_mode {
        if state.mode == InputMode::Palette {
            draw_palette(frame, area, state);
        } else {
            draw_linear_accessible(frame, area, state);
        }
        return;
    }

    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(3),
            Constraint::Min(8),
            Constraint::Length(2),
        ])
        .split(area);

    let Some(header_area) = vertical.first().copied() else {
        return;
    };
    let Some(tabs_area) = vertical.get(1).copied() else {
        return;
    };
    let Some(body_area) = vertical.get(2).copied() else {
        return;
    };
    let Some(footer_area) = vertical.get(3).copied() else {
        return;
    };

    draw_context_bar(frame, header_area, state);
    draw_space_tabs(frame, tabs_area, state);

    if state.fixture {
        shell::draw(frame, body_area, state);
    } else {
        spaces::draw(frame, body_area, state);
    }

    draw_footer(frame, footer_area, state);

    if state.mode == InputMode::CsvRepair {
        if let Some(modal) = &state.csv_repair_modal {
            let palette = crate::spaces::theme::Palette::from_caps(&state.capabilities);
            modal.render(frame, area, &state.capabilities, &palette);
        }
    } else if state.mode == InputMode::Navigation && state.command_drawer.is_some() {
        spaces::command_form::CommandFormState::draw(frame, area, state);
    } else if state.mode == InputMode::Navigation
        && let Some((op, lines)) = &state.query_inspector
    {
        draw_query_inspector_overlay(frame, area, *op, lines, state);
    } else if state.mode == InputMode::Palette {
        draw_palette_overlay(frame, area, state);
    } else if state.mode == InputMode::Help {
        draw_help_overlay(frame, area, state);
    }
}

/// Jeu de bordures ASCII pur utilisé lorsque `--ascii` est actif.
const ASCII_BORDER_SET: ratatui::symbols::border::Set<'static> = ratatui::symbols::border::Set {
    top_left: "+",
    top_right: "+",
    bottom_left: "+",
    bottom_right: "+",
    vertical_left: "|",
    vertical_right: "|",
    horizontal_top: "-",
    horizontal_bottom: "-",
};

fn scrub_ascii_buffer(buf: &mut ratatui::buffer::Buffer) {
    let area = buf.area;
    for y in area.y..area.y.saturating_add(area.height) {
        for x in area.x..area.x.saturating_add(area.width) {
            if let Some(cell) = buf.cell_mut((x, y)) {
                let sym = cell.symbol();
                let replacement = match sym {
                    "·" | "│" | "┃" | "┆" | "┇" | "┊" | "┋" | "║" => Some("|"),
                    "…" => Some("~"),
                    "•" | "–" | "—" | "─" | "━" | "┄" | "┅" | "┈" | "┉" | "═" => {
                        Some("-")
                    }
                    _ => sym
                        .chars()
                        .next()
                        .filter(|ch| {
                            sym.len() == ch.len_utf8() && ('\u{2500}'..='\u{257F}').contains(ch)
                        })
                        .map(|_| "+"),
                };
                if let Some(ascii) = replacement {
                    cell.set_symbol(ascii);
                }
            }
        }
    }
}

/// Jeu de bordures : ASCII pur sur demande, arrondies sinon.
pub(crate) fn border_set(ascii_only: bool) -> ratatui::symbols::border::Set<'static> {
    if ascii_only {
        ASCII_BORDER_SET
    } else {
        ratatui::symbols::border::ROUNDED
    }
}

/// Style de bordure d'un panneau : le focus ne dépend jamais de la seule couleur.
pub(crate) fn focus_style(focused: bool, no_color: bool) -> Style {
    if no_color {
        if focused {
            Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED)
        } else {
            Style::default()
        }
    } else if focused {
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::Gray)
    }
}

fn connection_label(state: &TuiState) -> String {
    let ascii = state.capabilities.ascii_only;
    match &state.connection {
        ConnectionBanner::Connecting => String::from("Connexion au daemon en cours"),
        ConnectionBanner::Connected { cursor } => cursor.map_or_else(
            || spaces::theme::ascii_fold_opt(ascii, "IPC v2: connecté"),
            |c| format!("IPC v2: seq {}", c.sequence.as_u64()),
        ),
        ConnectionBanner::Disconnected { reason } => {
            format!("DECONNECTE: {}", sanitize_single_line(reason))
        }
        ConnectionBanner::ResyncRequired { reason } => {
            format!("RESYNC: {}", sanitize_single_line(reason))
        }
    }
}

fn in_flight_operation(state: &TuiState) -> Option<&str> {
    if let Some(followed) = &state.spaces.overview.followed
        && matches!(
            followed.outcome,
            crate::spaces::overview::CommandOutcome::AwaitingReceipt
        )
    {
        return Some(followed.action.command_type());
    }
    let candidates = [
        state.spaces.overview_meta.tracked_command.as_ref(),
        state.spaces.agents.tracked_command.as_ref(),
        state.spaces.conversations.tracked_command.as_ref(),
        state.spaces.automations.tracked_command.as_ref(),
        state.spaces.studio.tracked_command.as_ref(),
        state.spaces.workspaces.tracked_command.as_ref(),
        state.spaces.knowledge.tracked_command.as_ref(),
        state.spaces.terminals.tracked_command.as_ref(),
        state.spaces.reports.tracked_command.as_ref(),
        state.spaces.settings.tracked_command.as_ref(),
    ];
    candidates
        .into_iter()
        .flatten()
        .find(|t| t.is_awaiting_receipt())
        .map(|t| t.operation.as_str())
}

fn draw_context_bar(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let caps = &state.capabilities;
    let sep = if caps.ascii_only { "|" } else { "·" };
    let mut parts = vec![spaces::theme::format_ui_text(
        &connection_label(state),
        caps.ascii_only,
    )];
    if let Some(proj) = state.spaces.overview.selected_project.and_then(|pid| {
        state
            .spaces
            .overview
            .projects
            .iter()
            .find(|p| p.project_id == pid)
    }) {
        parts.push(format!("Proj:{}", sanitize_single_line(&proj.name)));
    }
    if let Some(prof) = state
        .spaces
        .settings
        .providers
        .get(state.spaces.settings.selected_provider)
    {
        parts.push(format!("Prof:{}", sanitize_single_line(&prof.profile_id)));
    }
    if let Some(op) = in_flight_operation(state) {
        parts.push(format!("Vol:{}", sanitize_single_line(op)));
    }
    parts.push(format!("Fil:{}", state.active_space.label()));
    let right_raw = parts.join(&format!(" {sep} "));
    let avail = area.width.saturating_sub(15);
    let right = crate::spaces::fit(&right_raw, avail, caps);
    let header_line = Line::from(vec![
        Span::styled(
            " OVPT Unleash ",
            crate::spaces::theme::ovpt_accent_style(caps.no_color),
        ),
        Span::raw(format!(" {sep} {right}")),
    ]);
    let p = Paragraph::new(header_line);
    frame.render_widget(p, area);
}

fn draw_space_tabs(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let compact = area.width < 100;
    let titles: Vec<Line<'_>> = Space::ALL
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let label = if compact { s.short_label() } else { s.label() };
            let clean = spaces::theme::ascii_fold_opt(state.capabilities.ascii_only, label);
            Line::from(format!("{}:{}", (i + 1) % 10, clean))
        })
        .collect();
    let selected = Space::ALL
        .iter()
        .position(|s| *s == state.active_space)
        .unwrap_or(0);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(border_set(state.capabilities.ascii_only))
        .title(" Espaces (10/10) ");
    let divider = if state.capabilities.ascii_only {
        "|"
    } else {
        "│"
    };
    let tabs = Tabs::new(titles)
        .block(block)
        .select(selected)
        .padding("", "")
        .divider(divider)
        .highlight_style(crate::spaces::theme::ovpt_accent_style(
            state.capabilities.no_color,
        ));
    frame.render_widget(tabs, area);
}

fn draw_linear_accessible(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let ascii = state.capabilities.ascii_only;
    let mut lines = vec![
        Line::from(spaces::theme::ascii_fold_opt(
            ascii,
            "OVPT Unleash (Mode lecture linéaire)",
        )),
        Line::from(connection_label(state)),
        Line::from(format!(
            "Espace: {}",
            spaces::theme::ascii_fold_opt(ascii, state.active_space.label())
        )),
    ];
    if state.mode == InputMode::Help {
        lines.extend(help_text().lines().map(|l| Line::from(l.to_owned())));
    } else if state.fixture {
        lines.extend(shell::linear_lines(state));
    } else {
        lines.extend(spaces::linear_lines(state, area));
        if state.mode == InputMode::Navigation
            && let Some(drawer) = &state.command_drawer
        {
            lines.extend(drawer.linear_lines());
        }
    }
    lines.push(Line::from(format!(
        "Statut: {}",
        sanitize_single_line(&state.status_line)
    )));
    let clean = spaces::theme::sanitize_lines(lines, ascii);
    let p = Paragraph::new(clean).wrap(Wrap { trim: false });
    frame.render_widget(p, area);
}

fn draw_footer(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let caps = &state.capabilities;
    let mode_label = match state.mode {
        InputMode::Navigation => "NAV",
        InputMode::Search => "FILTRE",
        InputMode::Palette => "PALETTE",
        InputMode::Editing => "EDITION",
        InputMode::PtyAttached => "PTY-ATTACHE",
        InputMode::SecretEntry => "SECRET-MASQUE",
        InputMode::CsvRepair => "REPAIR-CSV",
        InputMode::Help => "AIDE",
    };
    let line1_raw = if area.width >= 96 {
        format!(
            " Mode:{mode_label} | Filtre:\"{}\" | Notifications:{}/{} (drop:{}) ",
            spaces::theme::format_ui_text(&state.filter_query, caps.ascii_only),
            state.notification_queue.len(),
            crate::state::MAX_NOTIFICATION_QUEUE,
            state.dropped_notifications
        )
    } else {
        format!(
            " Mode:{mode_label} | Espace:{} | Notif:{}/{} ",
            state.active_space.short_label(),
            state.notification_queue.len(),
            crate::state::MAX_NOTIFICATION_QUEUE
        )
    };
    let line1 = crate::spaces::fit(&line1_raw, area.width, caps);
    let line2 = format!(
        " {} ",
        crate::spaces::fit(
            &spaces::theme::format_ui_text(&state.status_line, caps.ascii_only),
            area.width.saturating_sub(2),
            caps
        )
    );
    let p = Paragraph::new(vec![Line::from(line1), Line::from(line2)]);
    frame.render_widget(p, area);
}

fn draw_query_inspector_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    op: unleash_protocol::OperationName,
    lines: &[String],
    state: &TuiState,
) {
    let caps = &state.capabilities;
    let width = area.width.min(92);
    let height = area.height.min(20);
    let popup = Rect::new(
        area.x + (area.width.saturating_sub(width)) / 2,
        area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    );
    frame.render_widget(Clear, popup);
    let title = format!(" Lecture {} (Esc: fermer) ", op.as_str());
    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(border_set(caps.ascii_only))
        .border_style(focus_style(true, caps.no_color))
        .title(title);
    let rendered: Vec<Line<'static>> = lines
        .iter()
        .map(|l| Line::from(spaces::theme::format_ui_text(l, caps.ascii_only)))
        .collect();
    let para = Paragraph::new(rendered)
        .block(block)
        .wrap(Wrap { trim: false });
    frame.render_widget(para, popup);
}

fn draw_palette_overlay(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let width = area.width.min(76);
    let height = area.height.min(18);
    let popup = Rect::new(
        area.x + (area.width.saturating_sub(width)) / 2,
        area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    );
    frame.render_widget(Clear, popup);
    draw_palette(frame, popup, state);
}

fn draw_palette(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let filtered = state.filtered_palette_commands();
    let mut items = vec![ListItem::new(format!(
        "Recherche ({}/{}): {}_",
        filtered.len(),
        state.palette_commands.len(),
        sanitize_single_line(&state.palette_query)
    ))];
    let max_rows = usize::from(area.height.saturating_sub(4)).max(1);
    let start = state
        .palette_selected
        .saturating_add(1)
        .saturating_sub(max_rows)
        .min(filtered.len().saturating_sub(max_rows));
    for (idx, cmd) in filtered.iter().enumerate().skip(start).take(max_rows) {
        let marker = if idx == state.palette_selected {
            ">"
        } else {
            " "
        };
        let par_suffix = cmd
            .par_group
            .map_or_else(String::new, |par| format!(" [{par}]"));
        let label_clean = spaces::theme::ascii_fold_opt(state.capabilities.ascii_only, cmd.label);
        items.push(ListItem::new(format!(
            "{marker} [{}] {label_clean} ({}){par_suffix}",
            cmd.shortcut,
            cmd.operation.as_str()
        )));
    }
    let title = if state.capabilities.ascii_only {
        " Palette de commandes (Entree: executer | Esc: fermer) "
    } else {
        " Palette de commandes (Entree: executer · Esc: fermer) "
    };
    let block = Block::default().title(title);
    let block = if state.capabilities.linear_reader_mode {
        block
    } else {
        block
            .borders(Borders::ALL)
            .border_set(border_set(state.capabilities.ascii_only))
    };
    frame.render_widget(List::new(items).block(block), area);
}

const fn help_text() -> &'static str {
    "1..0 : changer d'espace (10 espaces OVPT)\n\
     h / l / Tab : changer de panneau dans l'espace\n\
     j / k / Haut / Bas : defiler / selectionner\n\
     n / p / r / Esc : page / pause / actualiser / retour\n\
     / : filtrer | Ctrl+P : palette de commandes (58 groupes PAR-*)\n\
     e : editer | g / v : demarrage guide Q-20 (Overview/Workflows)\n\
     i : ouvrir/fermer inspecteur | q : quitter sans arreter le daemon"
}

fn draw_help_overlay(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let width = area.width.min(72);
    let height = area.height.min(14);
    let popup = Rect::new(
        area.x + (area.width.saturating_sub(width)) / 2,
        area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    );
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(border_set(state.capabilities.ascii_only))
        .title(" Aide clavier OVPT Unleash (Esc pour fermer) ");
    let help_lines: Vec<Line<'static>> = help_text()
        .lines()
        .map(|line| {
            Line::from(spaces::theme::format_ui_text(
                line,
                state.capabilities.ascii_only,
            ))
        })
        .collect();
    let help = Paragraph::new(help_lines)
        .block(block)
        .wrap(Wrap { trim: false });
    frame.render_widget(help, popup);
}

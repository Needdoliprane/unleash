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
    if area.width < 20 || area.height < 10 {
        let msg = Paragraph::new("Terminal trop étroit (minimum 20x10)");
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

    if state.mode == InputMode::Palette {
        draw_palette_overlay(frame, area, state);
    } else if state.mode == InputMode::Help {
        draw_help_overlay(frame, area, state);
    }
}

/// Jeu de bordures : ASCII pur sur demande, arrondies sinon.
pub(crate) fn border_set(ascii_only: bool) -> ratatui::symbols::border::Set<'static> {
    if ascii_only {
        ratatui::symbols::border::PLAIN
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
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::DarkGray)
    }
}

fn connection_label(state: &TuiState) -> String {
    match &state.connection {
        ConnectionBanner::Connecting => String::from("Connexion au daemon en cours"),
        ConnectionBanner::Connected { cursor } => cursor.map_or_else(
            || String::from("IPC v2: connecté"),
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

fn draw_context_bar(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let header_line = Line::from(vec![
        Span::styled(
            " OVPT Unleash ",
            if state.capabilities.no_color {
                Style::default().add_modifier(Modifier::BOLD)
            } else {
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Cyan)
                    .add_modifier(Modifier::BOLD)
            },
        ),
        Span::raw(format!(" · {}", connection_label(state))),
    ]);
    let p = Paragraph::new(header_line);
    frame.render_widget(p, area);
}

fn draw_space_tabs(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let titles: Vec<Line<'_>> = Space::ALL
        .iter()
        .enumerate()
        .map(|(i, s)| Line::from(format!("{}:{}", (i + 1) % 10, s.label())))
        .collect();
    let selected = Space::ALL
        .iter()
        .position(|s| *s == state.active_space)
        .unwrap_or(0);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(border_set(state.capabilities.ascii_only))
        .title(" Espaces (10/10) ");
    let tabs = Tabs::new(titles)
        .block(block)
        .select(selected)
        .highlight_style(if state.capabilities.no_color {
            Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
        } else {
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD)
        });
    frame.render_widget(tabs, area);
}

fn draw_linear_accessible(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let mut lines = vec![
        Line::from("OVPT Unleash (Mode lecture linéaire)"),
        Line::from(connection_label(state)),
        Line::from(format!("Espace: {}", state.active_space.label())),
    ];
    if state.fixture {
        lines.extend(shell::linear_lines(state));
    } else {
        lines.extend(spaces::linear_lines(state, area));
    }
    lines.push(Line::from(format!(
        "Statut: {}",
        sanitize_single_line(&state.status_line)
    )));
    let p = Paragraph::new(lines).wrap(Wrap { trim: false });
    frame.render_widget(p, area);
}

fn draw_footer(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let mode_label = match state.mode {
        InputMode::Navigation => "NAV",
        InputMode::Search => "FILTRE",
        InputMode::Palette => "PALETTE",
        InputMode::Editing => "EDITION",
        InputMode::PtyAttached => "PTY-ATTACHE",
        InputMode::Help => "AIDE",
    };
    let line1 = format!(
        " Mode:{mode_label} | Filtre:\"{}\" | Notifications:{}/{} (drop:{}) ",
        sanitize_single_line(&state.filter_query),
        state.notification_queue.len(),
        crate::state::MAX_NOTIFICATION_QUEUE,
        state.dropped_notifications
    );
    let line2 = format!(" {} ", sanitize_single_line(&state.status_line));
    let p = Paragraph::new(vec![Line::from(line1), Line::from(line2)]);
    frame.render_widget(p, area);
}

fn draw_palette_overlay(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let width = area.width.min(68);
    let height = area.height.min(16);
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
        "Recherche : {}_",
        sanitize_single_line(&state.palette_query)
    ))];
    for (idx, cmd) in filtered.iter().enumerate() {
        let marker = if idx == state.palette_selected {
            ">"
        } else {
            " "
        };
        items.push(ListItem::new(format!(
            "{marker} [{}] {} ({})",
            cmd.shortcut,
            cmd.label,
            cmd.operation.as_str()
        )));
    }
    let block = Block::default().title(" Palette de commandes (Entree: executer · Esc: fermer) ");
    let block = if state.capabilities.linear_reader_mode {
        block
    } else {
        block
            .borders(Borders::ALL)
            .border_set(border_set(state.capabilities.ascii_only))
    };
    frame.render_widget(List::new(items).block(block), area);
}

fn draw_help_overlay(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let width = area.width.min(70);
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
    let help = Paragraph::new(
        "1..0 : changer d'espace (10 espaces)\n\
         Tab / Shift+Tab : panneau suivant / precedent\n\
         j / k / Haut / Bas : defiler / selectionner\n\
         n / p : page suivante / precedente de l'activite\n\
         / : filtrer agents et timeline · Ctrl+P : palette de commandes\n\
         e : editeur multiligne\n\
         i : ouvrir/fermer inspecteur · q : quitter sans arreter le daemon",
    )
    .block(block)
    .wrap(Wrap { trim: false });
    frame.render_widget(help, popup);
}

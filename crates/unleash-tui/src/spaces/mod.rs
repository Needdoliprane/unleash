// SPDX-License-Identifier: Apache-2.0
//! Délégation par espace (`F015`, dix espaces) et outils partagés de présentation.
//! Un espace expose ses touches, son rendu et la projection des réponses asynchrones :
//! - `handle_navigation_key(state, key, transport)` : les touches propres à l'espace en mode
//!   navigation ; il rend [`KeyFlow::Unhandled`] pour laisser le shell traiter la touche ;
//! - `draw(frame, area, state)` : le corps de l'espace en rendu plein écran (120×40 et 80×24) ;
//! - `linear_lines(state, area)` : le même contenu en lecture linéaire, construit par les mêmes
//!   fonctions que les panneaux ;
//! - `apply_update(state, update, transport)` : la projection des réponses du daemon dans l'état,
//!   quel que soit l'espace actif ;
//!
//! Les espaces non réalisés gardent le corps de la charge M0 ([`shell`]).

use crossterm::event::KeyEvent;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use tokio::sync::mpsc::{self, error::TrySendError};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::backend::{BackendCommand, BackendUpdate};
use crate::sanitize::sanitize_single_line;
use crate::state::{Space, TuiState};
use crate::terminal::TerminalCapabilities;
use crate::ui::border_set;

pub mod overview;
pub(crate) mod shell;

/// État de l'Overview, porté par `TuiState`.
#[derive(Debug, Default)]
pub struct Spaces {
    /// État de l'espace Overview.
    pub overview: overview::OverviewState,
}

/// Canal vers le worker I/O, absent hors boucle interactive (banc, tests sans transport).
pub(crate) type Transport<'a> = Option<&'a mpsc::Sender<BackendCommand>>;

/// Issue de l'offre d'une touche de navigation à l'espace actif.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyFlow {
    /// Touche consommée par l'espace.
    Handled,
    /// Touche laissée au shell (changements d'espace, aide, palette, sortie).
    Unhandled,
}

/// Issue de la tentative d'émission d'une commande vers le worker I/O.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Emission {
    /// Commande remise au worker.
    Sent,
    /// Aucun worker I/O relié : rien n'est parti.
    NoTransport,
    /// File bornée saturée ou fermée : rien n'est parti.
    QueueClosed,
}

/// Tente d'émettre une commande ; un échec n'est jamais silencieux pour l'appelant.
pub(crate) fn emit(transport: Transport<'_>, command: BackendCommand) -> Emission {
    let Some(tx) = transport else {
        return Emission::NoTransport;
    };
    match tx.try_send(command) {
        Ok(()) => Emission::Sent,
        Err(TrySendError::Full(_) | TrySendError::Closed(_)) => Emission::QueueClosed,
    }
}

/// Assainit et tronque une ligne issue du daemon à la largeur d'un panneau : le début, qui porte
/// l'identité, est conservé et la troncature est marquée (`~` en bordures ASCII).
pub(crate) fn fit(text: &str, width: u16, capabilities: &TerminalCapabilities) -> String {
    let clean = sanitize_single_line(text);
    let limit = usize::from(width);
    if limit == 0 || clean.width() <= limit {
        return clean;
    }
    let budget = limit - 1;
    let mut out = String::with_capacity(clean.len());
    let mut used = 0usize;
    for grapheme in clean.graphemes(true) {
        let grapheme_width = grapheme.width();
        if used + grapheme_width > budget {
            break;
        }
        out.push_str(grapheme);
        used += grapheme_width;
    }
    out.push_str(if capabilities.ascii_only { "~" } else { "…" });
    out
}

/// Offre une touche de navigation à l'espace actif (hors charge M0).
pub(crate) fn handle_navigation_key(
    state: &mut TuiState,
    key: KeyEvent,
    transport: Transport<'_>,
) -> KeyFlow {
    match state.active_space {
        Space::Overview => overview::handle_navigation_key(state, key, transport),
        Space::Workflows if state.workflows.handle_key(key, transport) => KeyFlow::Handled,
        _ => KeyFlow::Unhandled,
    }
}

/// Dessine le corps de l'espace actif ; les espaces non réalisés gardent le corps de la charge M0.
pub(crate) fn draw(frame: &mut Frame<'_>, area: Rect, state: &mut TuiState) {
    match state.active_space {
        Space::Overview => overview::draw(frame, area, state),
        Space::Workflows => draw_workflows(frame, area, state),
        _ => shell::draw(frame, area, state),
    }
}

/// Lignes de l'espace actif en lecture linéaire.
pub(crate) fn linear_lines(state: &TuiState, area: Rect) -> Vec<Line<'static>> {
    match state.active_space {
        Space::Overview => overview::linear_lines(state),
        Space::Workflows => state.workflows.lines(
            usize::from(area.height.saturating_sub(7)),
            usize::from(area.width),
        ),
        _ => shell::linear_lines(state),
    }
}

fn draw_workflows(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let block = Block::default()
        .title(" Workflows ")
        .borders(Borders::ALL)
        .border_set(border_set(state.capabilities.ascii_only));
    let inner = block.inner(area);
    let lines = state.workflows.lines(
        usize::from(inner.height.saturating_sub(4)),
        usize::from(inner.width),
    );
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .wrap(Wrap { trim: false }),
        area,
    );
}

/// Projette les réponses de l'Overview même quand un autre espace est actif.
pub(crate) fn apply_update(state: &mut TuiState, update: BackendUpdate, transport: Transport<'_>) {
    match update {
        BackendUpdate::QueryResult { operation, summary } => {
            state.push_notification(&format!("{}: {summary}", operation.as_str()));
        }
        other => overview::apply_update(state, other, transport),
    }
}

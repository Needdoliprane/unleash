// SPDX-License-Identifier: Apache-2.0
//! Jetons du design system OVPT adaptés au terminal (`visual-design-system.md`, `cli-tui-design.md`)
//! et composants partagés de présentation pour les dix espaces TUI (`REQ-CLI-009`, `REQ-CLI-013`).
//!
//! Chaque rôle sémantique associe systématiquement un badge textuel explicite à la couleur afin de
//! rester intégralement lisible en mode `NO_COLOR`, monochrome, `--ascii` et lecture linéaire.

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, Paragraph, Wrap};
use serde_json::{Map, Value};
use tokio::sync::mpsc;
use unleash_domain::{AuthorityGeneration, CommandId, ProjectId, RequestId, Revision};
use unleash_protocol::{CommandEnvelope, IpcError, OperationName, ProtocolVersion, ReceiptState};
use uuid::Uuid;

use crate::backend::{BackendCommand, BackendUpdate};
use crate::sanitize::sanitize_single_line;
use crate::spaces::overview::CommandOutcome;
use crate::spaces::{Emission, Transport, emit, fit};
use crate::state::ConnectionBanner;
use crate::terminal::TerminalCapabilities;
use crate::ui::{border_set, focus_style};

/// Rôle sémantique OVPT : toujours doublé d'un repère textuel non chromatique.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SemanticStatus {
    /// État prêt, sain ou confirmé (`--ovpt-text` / vert).
    Ready,
    /// Attente, avertissement, action acceptée en cours ou validation partielle (`--ovpt-accent` / jaune).
    Attention,
    /// Blocage, refus ou erreur explicite (rouge).
    Blocked,
    /// Issue inconnue : ni succès ni échec, aucun retry automatique autorisé (magenta).
    OutcomeUnknown,
    /// Information secondaire ou repos (`--ovpt-muted`).
    Muted,
    /// Transport daemon interrompu.
    Disconnected,
    /// Rattrapage snapshot obligatoire (`ResyncRequired`).
    ResyncRequired,
}

/// Retourne le couple `(badge_textuel, Style)` conforme à `NO_COLOR` et aux contrastes OVPT.
#[must_use]
pub fn status_badge(status: SemanticStatus, no_color: bool) -> (&'static str, Style) {
    let label = match status {
        SemanticStatus::Ready => "[OK]",
        SemanticStatus::Attention => "[ATTENTE]",
        SemanticStatus::Blocked => "[BLOQUE]",
        SemanticStatus::OutcomeUnknown => "[ISSUE INCONNUE]",
        SemanticStatus::Muted => "[INFO]",
        SemanticStatus::Disconnected => "[DECONNECTE]",
        SemanticStatus::ResyncRequired => "[RESYNC]",
    };
    let style = if no_color {
        match status {
            SemanticStatus::Blocked
            | SemanticStatus::OutcomeUnknown
            | SemanticStatus::ResyncRequired => {
                Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED)
            }
            SemanticStatus::Attention | SemanticStatus::Disconnected => {
                Style::default().add_modifier(Modifier::BOLD)
            }
            SemanticStatus::Ready | SemanticStatus::Muted => Style::default(),
        }
    } else {
        match status {
            SemanticStatus::Ready => Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD),
            SemanticStatus::Attention => Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
            SemanticStatus::Blocked | SemanticStatus::Disconnected => {
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
            }
            SemanticStatus::OutcomeUnknown | SemanticStatus::ResyncRequired => Style::default()
                .fg(Color::Magenta)
                .add_modifier(Modifier::BOLD),
            SemanticStatus::Muted => Style::default().fg(Color::DarkGray),
        }
    };
    (label, style)
}

/// Style d'accentuation OVPT (`--ovpt-accent` `#E2F471` / `--ovpt-accent-text` `#171B07`).
#[must_use]
pub fn ovpt_accent_style(no_color: bool) -> Style {
    if no_color {
        Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
    } else {
        Style::default()
            .fg(Color::Black)
            .bg(Color::Yellow)
            .add_modifier(Modifier::BOLD)
    }
}

/// Style secondaire atténué OVPT (`--ovpt-muted`).
#[must_use]
pub fn ovpt_muted_style(no_color: bool) -> Style {
    if no_color {
        Style::default()
    } else {
        Style::default().fg(Color::DarkGray)
    }
}

/// État de cycle de vie de projection d'un espace TUI (`REQ-CLI-009`, `REQ-CLI-016`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SpaceLoadState {
    /// Chargement initial ou lecture en cours.
    #[default]
    Loading,
    /// Lecture réussie sans élément dans le périmètre courant.
    Empty,
    /// Projection chargée et inspectable.
    Ready,
    /// Lecture refusée ou réponse invalide du daemon.
    Error(String),
    /// Liaison IPC interrompue (les brouillons locaux restent préservés).
    Disconnected(String),
    /// Débordement ou écart de séquence imposant une resynchronisation snapshot.
    ResyncRequired(String),
}

impl SpaceLoadState {
    /// Associe le rôle sémantique OVPT correspondant à cet état.
    #[must_use]
    pub const fn semantic_status(&self) -> SemanticStatus {
        match self {
            Self::Loading => SemanticStatus::Attention,
            Self::Empty => SemanticStatus::Muted,
            Self::Ready => SemanticStatus::Ready,
            Self::Error(_) => SemanticStatus::Blocked,
            Self::Disconnected(_) => SemanticStatus::Disconnected,
            Self::ResyncRequired(_) => SemanticStatus::ResyncRequired,
        }
    }

    /// Libellé textuel synthétique de l'état de chargement.
    #[must_use]
    pub fn summary(&self) -> String {
        match self {
            Self::Loading => String::from("Chargement en cours…"),
            Self::Empty => String::from("Aucun élément dans le périmètre courant"),
            Self::Ready => String::from("Projection à jour"),
            Self::Error(detail) => format!("Erreur : {}", sanitize_single_line(detail)),
            Self::Disconnected(reason) => {
                format!(
                    "Déconnecté : {} (brouillons préservés)",
                    sanitize_single_line(reason)
                )
            }
            Self::ResyncRequired(reason) => {
                format!("Resync requise : {}", sanitize_single_line(reason))
            }
        }
    }

    /// Met à jour l'état de chargement lors d'une coupure transport.
    pub fn mark_disconnected(&mut self, reason: &str) {
        *self = Self::Disconnected(sanitize_single_line(reason));
    }

    /// Met à jour l'état de chargement sur demande de resynchronisation.
    pub fn mark_resync_required(&mut self, reason: &str) {
        *self = Self::ResyncRequired(sanitize_single_line(reason));
    }
}

/// Suivi d'une mutation émise par un espace : distingue `accepted`, `completed`, `blocked`,
/// `rejected` et `OutcomeUnknown` (sans jamais réémettre automatiquement sur `OutcomeUnknown`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedMutation {
    /// Nom canonique de l'opération (`command_type`).
    pub operation: String,
    /// Cible humaine affichée au moment de l'intention.
    pub target_label: String,
    /// Enveloppe d'origine conservée telle quelle (`command_id`, `authority_generation`, `expected_revision`).
    pub envelope: CommandEnvelope,
    /// Dernier statut observé pour cette intention.
    pub outcome: CommandOutcome,
}

impl TrackedMutation {
    /// Indique si un reçu est encore attendu (interdit une seconde émission du même geste).
    #[must_use]
    pub const fn is_awaiting_receipt(&self) -> bool {
        matches!(self.outcome, CommandOutcome::AwaitingReceipt)
    }

    /// Indique si l'issue est inconnue (aucun retry automatique autorisé).
    #[must_use]
    pub const fn is_outcome_unknown(&self) -> bool {
        matches!(self.outcome, CommandOutcome::OutcomeUnknown { .. })
    }

    /// Libellé textuel complet de l'état courant du reçu.
    #[must_use]
    pub fn status_line(&self) -> String {
        let outcome_text = match &self.outcome {
            CommandOutcome::AwaitingReceipt => String::from("[ATTENTE] reçu en attente"),
            CommandOutcome::Receipted(receipt) => match receipt.state {
                ReceiptState::Accepted => format!(
                    "[ATTENTE] reçu accepted (rev {} — état final non encore atteint)",
                    receipt.new_revision.as_u64()
                ),
                ReceiptState::Completed => {
                    format!(
                        "[OK] reçu completed (rev {})",
                        receipt.new_revision.as_u64()
                    )
                }
                ReceiptState::Blocked => {
                    format!(
                        "[BLOQUE] reçu blocked (rev {})",
                        receipt.new_revision.as_u64()
                    )
                }
                ReceiptState::Rejected => {
                    format!(
                        "[BLOQUE] reçu rejected (rev {})",
                        receipt.new_revision.as_u64()
                    )
                }
                _ => String::from("[INFO] reçu d'état inconnu"),
            },
            CommandOutcome::Refused(err) => format!(
                "[BLOQUE] refus {} ({}, retry {}) : {}",
                err.code,
                err.reason_code
                    .map_or_else(|| String::from("sans_raison"), |r| r.to_string()),
                err.retry_class,
                sanitize_single_line(&err.message)
            ),
            CommandOutcome::OutcomeUnknown { reason } => format!(
                "[ISSUE INCONNUE] {} — réconciliation requise, aucun retry automatique",
                sanitize_single_line(reason)
            ),
            CommandOutcome::NotSent { reason } => {
                format!("[INFO] non émise : {}", sanitize_single_line(reason))
            }
        };
        format!(
            "{} ({}) : {outcome_text}",
            sanitize_single_line(&self.operation),
            sanitize_single_line(&self.target_label)
        )
    }

    /// Applique une mise à jour backend si elle correspond à `command_id`.
    pub fn apply_backend_update(&mut self, update: &BackendUpdate) -> bool {
        match update {
            BackendUpdate::Receipt { receipt }
                if receipt.command_id == self.envelope.command_id =>
            {
                self.outcome = CommandOutcome::Receipted(receipt.clone());
                true
            }
            BackendUpdate::CommandRefused { command_id, error }
                if *command_id == self.envelope.command_id =>
            {
                self.outcome = CommandOutcome::Refused(error.clone());
                true
            }
            BackendUpdate::CommandNotSent { command_id, reason }
                if *command_id == self.envelope.command_id =>
            {
                self.outcome = CommandOutcome::NotSent {
                    reason: reason.clone(),
                };
                true
            }
            BackendUpdate::CommandOutcomeUnknown { command_id, reason }
                if *command_id == self.envelope.command_id =>
            {
                self.outcome = CommandOutcome::OutcomeUnknown {
                    reason: reason.clone(),
                };
                true
            }
            _ => false,
        }
    }
}

/// Paramètres de construction d'une enveloppe de commande IPC.
#[derive(Debug, Clone)]
pub struct CommandEnvelopeSpec<'a> {
    /// Nom canonique de l'opération (`OperationName::as_str`).
    pub command_type: &'a str,
    /// Projet ciblé si applicable.
    pub project_id: Option<ProjectId>,
    /// Identifiant d'agrégat cible.
    pub aggregate_id: Uuid,
    /// Révision attendue pour détection de conflit.
    pub expected_revision: Revision,
    /// Lignée d'autorité épinglée par la session.
    pub authority_generation: AuthorityGeneration,
    /// Charge utile JSON.
    pub payload: Map<String, Value>,
    /// Identifiant unique de commande (idempotence).
    pub command_id: CommandId,
    /// Identifiant de corrélation de requête.
    pub request_id: RequestId,
}

/// Construit une enveloppe canonique avec identifiants frais, lignée épinglée et révision cible.
#[must_use]
pub fn build_command_envelope(spec: CommandEnvelopeSpec<'_>) -> CommandEnvelope {
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: spec.request_id,
        command_id: spec.command_id,
        authority_generation: spec.authority_generation,
        actor_ref: None,
        project_id: spec.project_id,
        aggregate_id: spec.aggregate_id,
        expected_revision: spec.expected_revision,
        command_type: spec.command_type.to_owned(),
        payload: spec.payload,
    }
}

/// Résout l'identifiant d'agrégat cible depuis une chaîne UUID ou le projet actif.
#[must_use]
pub(crate) fn resolve_aggregate_id(raw: Option<&str>, project_id: Option<ProjectId>) -> Uuid {
    raw.and_then(|value| value.parse::<Uuid>().ok())
        .unwrap_or_else(|| project_id.map_or_else(Uuid::nil, |id| id.as_uuid()))
}

/// Cible d'une mutation émise depuis un espace TUI.
pub(crate) struct CommandTarget {
    /// Opération canonique du contrat IPC.
    pub operation: OperationName,
    /// Libellé court affiché dans la ligne de statut.
    pub label: String,
    /// Projet ciblé si applicable.
    pub project_id: Option<ProjectId>,
    /// Identifiant d'agrégat cible.
    pub aggregate_id: Uuid,
    /// Révision attendue.
    pub expected_revision: Revision,
}

/// Résultat du déclenchement d'une commande depuis un espace TUI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DispatchAttempt {
    /// Commande remise au worker I/O et suivie.
    Sent(Box<TrackedMutation>),
    /// Non émise (hors ligne, lignée absente, file saturée ou mutation déjà en vol / inconnue).
    Blocked(String),
}

/// Vérifie connexion et lignée puis émet exactement une fois `CommandEnvelope`.
pub(crate) fn dispatch_tracked_command(
    connection: &ConnectionBanner,
    authority_generation: Option<AuthorityGeneration>,
    existing: Option<&TrackedMutation>,
    transport: Transport<'_>,
    target: CommandTarget,
    payload: Map<String, Value>,
) -> DispatchAttempt {
    if !matches!(connection, ConnectionBanner::Connected { .. }) {
        return DispatchAttempt::Blocked(String::from(
            "Hors connexion : commande non émise, brouillons préservés",
        ));
    }
    if let Some(prev) = existing {
        if prev.is_awaiting_receipt() {
            return DispatchAttempt::Blocked(format!(
                "Reçu déjà en attente pour {} ({})",
                prev.operation, prev.envelope.command_id
            ));
        }
        if prev.is_outcome_unknown() {
            return DispatchAttempt::Blocked(format!(
                "Issue inconnue pour {} : réconciliation manuelle requise avant toute nouvelle commande",
                prev.operation
            ));
        }
    }
    let Some(lineage) = authority_generation else {
        return DispatchAttempt::Blocked(String::from(
            "Lignée d'autorité absente (Hello non reçu) : commande non émise",
        ));
    };

    let (command_id, request_id) = crate::backend::fresh_ids();
    let envelope = build_command_envelope(CommandEnvelopeSpec {
        command_type: target.operation.as_str(),
        project_id: target.project_id,
        aggregate_id: target.aggregate_id,
        expected_revision: target.expected_revision,
        authority_generation: lineage,
        payload,
        command_id,
        request_id,
    });
    match emit(
        transport,
        BackendCommand::SendCommand {
            envelope: envelope.clone(),
        },
    ) {
        Emission::Sent => DispatchAttempt::Sent(Box::new(TrackedMutation {
            operation: target.operation.as_str().to_owned(),
            target_label: target.label,
            envelope,
            outcome: CommandOutcome::AwaitingReceipt,
        })),
        Emission::NoTransport => {
            DispatchAttempt::Blocked(String::from("Aucun worker I/O relié : commande non émise"))
        }
        Emission::QueueClosed => DispatchAttempt::Blocked(String::from(
            "File I/O saturée ou fermée : commande non émise",
        )),
    }
}

/// Émet une requête typée `BackendCommand::Query` vers le daemon si un transport est présent.
pub(crate) fn request_query(
    transport: Option<&mpsc::Sender<BackendCommand>>,
    operation: OperationName,
    project_id: Option<ProjectId>,
    payload: Map<String, Value>,
) -> bool {
    let command = BackendCommand::Query {
        operation,
        project_id,
        payload,
    };
    emit(transport, command) == Emission::Sent
}

/// Déplace une sélection dans `[0..len)` sans débordement.
pub fn move_index(index: &mut usize, len: usize, down: bool) {
    if len == 0 {
        *index = 0;
        return;
    }
    if down {
        *index = index.saturating_add(1).min(len.saturating_sub(1));
    } else {
        *index = index.saturating_sub(1);
    }
}

/// Calcule la fenêtre visible d'une liste virtualisée centrée sur `selection`.
pub fn visible_slice<T>(
    items: &[T],
    selection: usize,
    rows: usize,
) -> impl Iterator<Item = (usize, &T)> {
    let clamped = rows.max(1);
    let start = selection
        .saturating_add(1)
        .saturating_sub(clamped)
        .min(items.len().saturating_sub(clamped));
    items.iter().enumerate().skip(start).take(clamped)
}

/// Dessine la barre d'en-tête OVPT d'un espace (`Espace : <label> · <badge> <état>`).
pub fn draw_space_header_bar(
    frame: &mut Frame<'_>,
    area: Rect,
    space_label: &str,
    subtitle: &str,
    load_state: &SpaceLoadState,
    caps: &TerminalCapabilities,
) {
    let (badge, badge_style) = status_badge(load_state.semantic_status(), caps.no_color);
    let line = Line::from(vec![
        Span::styled(
            format!("Espace : {space_label}"),
            ovpt_accent_style(caps.no_color),
        ),
        Span::raw(" "),
        Span::styled(badge, badge_style),
        Span::raw(format!(
            " {} · {}",
            fit(subtitle, area.width.saturating_sub(28), caps),
            fit(&load_state.summary(), area.width.saturating_sub(20), caps)
        )),
    ]);
    frame.render_widget(Paragraph::new(line), area);
}

/// Descripteur d'une liste sélectionnable à rendre dans un panneau OVPT.
#[derive(Debug, Clone, Copy)]
pub struct SelectableList<'a> {
    /// Titre du bloc encadré.
    pub title: &'a str,
    /// Lignes déjà assainies à afficher.
    pub rows: &'a [String],
    /// Index actuellement sélectionné.
    pub selected: usize,
    /// Vrai si ce panneau détient le focus clavier.
    pub focused: bool,
    /// Libellé affiché lorsque `rows` est vide.
    pub empty_label: &'a str,
}

/// Découpe verticale standard d'un espace TUI : en-tête (1), corps, barre d'aide (1).
#[must_use]
pub(crate) fn split_space_frame(area: Rect) -> Option<(Rect, Rect, Rect)> {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(8),
            Constraint::Length(1),
        ])
        .split(area);
    Some((
        rows.first().copied()?,
        rows.get(1).copied()?,
        rows.get(2).copied()?,
    ))
}

/// Découpe horizontale d'un corps large en 2 ou 3 colonnes selon l'état de l'inspecteur.
#[must_use]
pub(crate) fn split_wide_columns(
    body: Rect,
    inspector_open: bool,
    three: (u16, u16, u16),
    two: (u16, u16),
) -> (Option<Rect>, Option<Rect>, Option<Rect>) {
    let constraints = if inspector_open {
        vec![
            Constraint::Percentage(three.0),
            Constraint::Percentage(three.1),
            Constraint::Percentage(three.2),
        ]
    } else {
        vec![Constraint::Percentage(two.0), Constraint::Percentage(two.1)]
    };
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints(constraints)
        .split(body);
    (
        cols.first().copied(),
        cols.get(1).copied(),
        inspector_open.then(|| cols.get(2).copied()).flatten(),
    )
}

/// Dessine une liste sélectionnable avec focus visible et respect de `NO_COLOR`/`--ascii`.
pub fn draw_selectable_list(
    frame: &mut Frame<'_>,
    area: Rect,
    list: &SelectableList<'_>,
    caps: &TerminalCapabilities,
) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(border_set(caps.ascii_only))
        .border_style(focus_style(list.focused, caps.no_color))
        .title(list.title.to_owned());
    let inner = block.inner(area);
    let height = usize::from(inner.height).max(1);

    let items: Vec<ListItem<'_>> = if list.rows.is_empty() {
        vec![ListItem::new(fit(list.empty_label, inner.width, caps))]
    } else {
        visible_slice(list.rows, list.selected, height)
            .map(|(idx, row)| {
                let is_sel = idx == list.selected;
                let prefix = if is_sel { "> " } else { "  " };
                let style = if is_sel && list.focused {
                    ovpt_accent_style(caps.no_color)
                } else if is_sel {
                    Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED)
                } else {
                    Style::default()
                };
                ListItem::new(fit(&format!("{prefix}{row}"), inner.width, caps)).style(style)
            })
            .collect()
    };
    frame.render_widget(List::new(items).block(block), area);
}

/// Dessine un panneau de lignes textuelles bornées avec encadrement OVPT.
pub fn draw_text_panel(
    frame: &mut Frame<'_>,
    area: Rect,
    title: &str,
    lines: Vec<Line<'static>>,
    focused: bool,
    caps: &TerminalCapabilities,
) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(border_set(caps.ascii_only))
        .border_style(focus_style(focused, caps.no_color))
        .title(title.to_owned());
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .wrap(Wrap { trim: false }),
        area,
    );
}

/// Dessine la ligne d'aide contextuelle en bas d'espace.
pub fn draw_hints_bar(frame: &mut Frame<'_>, area: Rect, hints: &str, caps: &TerminalCapabilities) {
    let line = Line::from(Span::styled(
        fit(hints, area.width, caps),
        ovpt_muted_style(caps.no_color),
    ));
    frame.render_widget(Paragraph::new(line), area);
}

/// Convertit un résultat d'erreur IPC en texte lisible sans dissimuler le code ni la classe retry.
#[must_use]
pub fn format_ipc_error(error: &IpcError) -> String {
    let reason = error
        .reason_code
        .map_or_else(|| String::from("sans_raison"), |r| r.to_string());
    format!(
        "{} ({reason}, retry {}) : {}",
        error.code,
        error.retry_class,
        sanitize_single_line(&error.message)
    )
}

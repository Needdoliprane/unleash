// SPDX-License-Identifier: Apache-2.0
//! Jetons du design system OVPT adaptés au terminal (`visual-design-system.md`, `cli-tui-design.md`)
//! et composants partagés de présentation pour les dix espaces TUI (`REQ-CLI-009`, `REQ-CLI-013`).
//!
//! Chaque rôle sémantique associe systématiquement un badge textuel explicite à la couleur afin de
//! rester intégralement lisible en mode `NO_COLOR`, monochrome, `--ascii` et lecture linéaire.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Wrap};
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
        Style::default().fg(Color::Gray)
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
        self.summary_for(false)
    }

    /// Libellé textuel synthétique adapté à `--ascii`.
    #[must_use]
    pub fn summary_for(&self, ascii_only: bool) -> String {
        match self {
            Self::Loading => String::from(if ascii_only {
                "Chargement en cours..."
            } else {
                "Chargement en cours…"
            }),
            Self::Empty => ascii_fold_opt(ascii_only, "Aucun élément dans le périmètre courant"),
            Self::Ready => ascii_fold_opt(ascii_only, "Projection à jour"),
            Self::Error(detail) => format!(
                "{} : {}",
                ascii_fold_opt(ascii_only, "Erreur"),
                ascii_fold_opt(ascii_only, detail)
            ),
            Self::Disconnected(reason) => {
                format!(
                    "{} : {} ({})",
                    ascii_fold_opt(ascii_only, "Déconnecté"),
                    ascii_fold_opt(ascii_only, reason),
                    ascii_fold_opt(ascii_only, "brouillons préservés")
                )
            }
            Self::ResyncRequired(reason) => {
                format!(
                    "{} : {}",
                    ascii_fold_opt(ascii_only, "Resync requise"),
                    ascii_fold_opt(ascii_only, reason)
                )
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
        self.status_line_for(false)
    }

    /// Libellé textuel du reçu adapté à `--ascii` (chrome replié sans altérer `target_label`).
    #[must_use]
    pub fn status_line_for(&self, ascii_only: bool) -> String {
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
            "{} ({}) : {}",
            sanitize_single_line(&self.operation),
            sanitize_single_line(&self.target_label),
            ascii_fold_opt(ascii_only, &outcome_text),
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
#[derive(Debug, Clone, PartialEq, Eq)]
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

/// Demande de confirmation explicite avant émission d'une mutation ou action sensible (`E6`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingConfirmation {
    /// Cible et métadonnées de la commande préparée.
    pub(crate) target: CommandTarget,
    /// Charge utile prête à envoyer (jamais recalculée à l'approbation).
    pub payload: Map<String, Value>,
    /// Conséquence humaine affichée dans la modale de confirmation.
    pub consequence: String,
    /// Étiquette optionnelle pour post-traitement après envoi.
    pub tag: &'static str,
}

impl PendingConfirmation {
    /// Construit une demande de confirmation explicite (`y`/`Entrée` confirme, `n`/`Esc` annule).
    pub(crate) fn new(
        operation: OperationName,
        label: impl Into<String>,
        consequence: impl Into<String>,
        project_id: Option<ProjectId>,
        aggregate_id: Uuid,
        expected_revision: Revision,
        payload: Map<String, Value>,
    ) -> Self {
        Self {
            target: CommandTarget {
                operation,
                label: label.into(),
                project_id,
                aggregate_id,
                expected_revision,
            },
            payload,
            consequence: consequence.into(),
            tag: "",
        }
    }

    /// Attache une étiquette de suivi optionnelle.
    #[must_use]
    pub(crate) const fn with_tag(mut self, tag: &'static str) -> Self {
        self.tag = tag;
        self
    }

    /// Résumé synthétique `Opération sur cible — conséquence`.
    #[must_use]
    pub fn banner_line(&self) -> String {
        self.banner_line_for(false)
    }

    /// Résumé synthétique adapté à `--ascii` (chrome replié sans altérer `target.label`).
    #[must_use]
    pub fn banner_line_for(&self, ascii_only: bool) -> String {
        let sep = if ascii_only { "-" } else { "—" };
        format!(
            "[CONFIRMATION] {} sur {} ({}) {sep} y/Entree: executer | n/Esc: annuler",
            self.target.operation.as_str(),
            sanitize_single_line(&self.target.label),
            ascii_fold_opt(ascii_only, &self.consequence),
        )
    }
}

/// Résultat du traitement clavier sur une confirmation explicite en attente.
pub(crate) enum ConfirmStep {
    /// Aucune confirmation en attente.
    NonePending,
    /// Annulée par `n`/`Esc`.
    Cancelled,
    /// Confirmée et envoyée au transport.
    Confirmed {
        tracked: Box<TrackedMutation>,
        tag: &'static str,
    },
    /// Confirmée mais bloquée par garde-fou (hors ligne, reçu en attente, etc.).
    Blocked,
    /// Touche ignorée tant que la modale attend `y`/`Entrée`/`n`/`Esc`.
    AwaitingDecision,
}

/// Traite `y`/`Entrée`/`n`/`Esc` lorsqu'une confirmation est ouverte.
pub(crate) fn step_confirmation(
    pending: &mut Option<PendingConfirmation>,
    key: KeyEvent,
    connection: &ConnectionBanner,
    authority_generation: Option<AuthorityGeneration>,
    tracked_slot: &mut Option<TrackedMutation>,
    transport: Transport<'_>,
    status_line: &mut String,
) -> ConfirmStep {
    if pending.is_none() {
        return ConfirmStep::NonePending;
    }
    let plain = !key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
    if !plain {
        return ConfirmStep::AwaitingDecision;
    }
    match key.code {
        KeyCode::Esc | KeyCode::Char('n' | 'N') => {
            if let Some(dropped) = pending.take() {
                *status_line = format!(
                    "Confirmation annulée ({} sur {})",
                    dropped.target.operation.as_str(),
                    sanitize_single_line(&dropped.target.label)
                );
            }
            ConfirmStep::Cancelled
        }
        KeyCode::Enter | KeyCode::Char('y' | 'Y') => {
            let Some(confirm) = pending.take() else {
                return ConfirmStep::NonePending;
            };
            let tag = confirm.tag;
            match dispatch_tracked_command(
                connection,
                authority_generation,
                tracked_slot.as_ref(),
                transport,
                confirm.target,
                confirm.payload,
            ) {
                DispatchAttempt::Sent(tracked) => {
                    *status_line = tracked.status_line();
                    *tracked_slot = Some(*tracked.clone());
                    ConfirmStep::Confirmed { tracked, tag }
                }
                DispatchAttempt::Blocked(reason) => {
                    *status_line = reason;
                    ConfirmStep::Blocked
                }
            }
        }
        _ => {
            if let Some(active) = pending.as_ref() {
                *status_line = active.banner_line();
            }
            ConfirmStep::AwaitingDecision
        }
    }
}

/// Résultat du déclenchement d'une commande depuis un espace TUI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DispatchAttempt {
    /// Commande remise au worker I/O et suivie.
    Sent(Box<TrackedMutation>),
    /// Non émise (hors ligne, lignée absente, file saturée ou mutation déjà en vol / inconnue).
    Blocked(String),
}

const fn is_reconciliation_operation(op: OperationName) -> bool {
    matches!(
        op,
        OperationName::ReconcileAction
            | OperationName::ReconcileProcess
            | OperationName::ResolveActionOutcome
    )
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
        if prev.is_outcome_unknown() && !is_reconciliation_operation(target.operation) {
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

/// Déplace un curseur de liste via `Up`/`Down`/`Home`/`End`/`PageUp`/`PageDown` (`A05-014`).
pub fn step_list_navigation(index: &mut usize, len: usize, code: KeyCode) -> bool {
    const PAGE_STEP: usize = 10;
    match code {
        KeyCode::Down => {
            move_index(index, len, true);
            true
        }
        KeyCode::Up => {
            move_index(index, len, false);
            true
        }
        KeyCode::Home => {
            *index = 0;
            true
        }
        KeyCode::End => {
            *index = len.saturating_sub(1);
            true
        }
        KeyCode::PageDown => {
            if len == 0 {
                *index = 0;
            } else {
                *index = index.saturating_add(PAGE_STEP).min(len.saturating_sub(1));
            }
            true
        }
        KeyCode::PageUp => {
            *index = index.saturating_sub(PAGE_STEP);
            true
        }
        _ => false,
    }
}

/// Déplace un curseur de liste avec flèches, `j`/`k`, `Home`/`End`, `PageUp`/`PageDown` (`A05-014`).
pub fn step_list_vim_navigation(index: &mut usize, len: usize, code: KeyCode) -> bool {
    match code {
        KeyCode::Char('j') => step_list_navigation(index, len, KeyCode::Down),
        KeyCode::Char('k') => step_list_navigation(index, len, KeyCode::Up),
        other => step_list_navigation(index, len, other),
    }
}

/// Restaure `index` sur l'élément possédant le même identifiant après relecture d'une liste.
pub(crate) fn restore_selection_by_id<T>(
    items: &[T],
    previous_id: Option<&str>,
    index: &mut usize,
    id_of: impl Fn(&T) -> &str,
) {
    if items.is_empty() {
        *index = 0;
        return;
    }
    *index = previous_id
        .and_then(|prev| items.iter().position(|item| id_of(item) == prev))
        .unwrap_or(0);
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

/// Palette sémantique résolue selon `NO_COLOR` pour les modales et panneaux (`UX-CSV-001`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    /// Couleur d'accentuation de bordure et de focus actif.
    pub accent: Color,
    /// Couleur de premier plan standard.
    pub fg: Color,
    /// Couleur d'arrière-plan de surface modale.
    pub surface: Color,
    /// Couleur d'erreur bloquante.
    pub danger: Color,
    /// Couleur d'avertissement / attente.
    pub warning: Color,
    /// Couleur de validation confirmée.
    pub ok: Color,
}

impl Palette {
    /// Construit la palette adaptée aux capacités du terminal (`no_color`).
    #[must_use]
    pub const fn from_caps(caps: &TerminalCapabilities) -> Self {
        if caps.no_color {
            Self {
                accent: Color::Reset,
                fg: Color::Reset,
                surface: Color::Reset,
                danger: Color::Reset,
                warning: Color::Reset,
                ok: Color::Reset,
            }
        } else {
            Self {
                accent: Color::Yellow,
                fg: Color::White,
                surface: Color::Black,
                danger: Color::Red,
                warning: Color::Yellow,
                ok: Color::Green,
            }
        }
    }
}

/// Type de bordure Ratatui : ASCII pur (`Plain`) ou arrondi (`Rounded`).
#[must_use]
pub const fn border_type(ascii_only: bool) -> ratatui::widgets::BorderType {
    if ascii_only {
        ratatui::widgets::BorderType::Plain
    } else {
        ratatui::widgets::BorderType::Rounded
    }
}

/// Replie les accents français et la ponctuation typographique d'un libellé de chrome UI en ASCII
/// strict (`TUI-005`, `A05-006`) ; à ne jamais appliquer sur des données métier utilisateur.
#[must_use]
pub(crate) fn ascii_fold_str(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            'à' | 'á' | 'â' | 'ä' | 'ã' | 'å' => out.push('a'),
            'À' | 'Á' | 'Â' | 'Ä' | 'Ã' | 'Å' => out.push('A'),
            'é' | 'è' | 'ê' | 'ë' => out.push('e'),
            'É' | 'È' | 'Ê' | 'Ë' => out.push('E'),
            'î' | 'ï' | 'ì' | 'í' => out.push('i'),
            'Î' | 'Ï' | 'Ì' | 'Í' => out.push('I'),
            'ô' | 'ö' | 'ò' | 'ó' | 'õ' | 'ø' => out.push('o'),
            'Ô' | 'Ö' | 'Ò' | 'Ó' | 'Õ' | 'Ø' => out.push('O'),
            'ù' | 'û' | 'ü' | 'ú' => out.push('u'),
            'Ù' | 'Û' | 'Ü' | 'Ú' => out.push('U'),
            'ç' => out.push('c'),
            'Ç' => out.push('C'),
            'ÿ' | 'ý' => out.push('y'),
            'Ÿ' | 'Ý' => out.push('Y'),
            'ñ' => out.push('n'),
            'Ñ' => out.push('N'),
            'œ' => out.push_str("oe"),
            'Œ' => out.push_str("OE"),
            'æ' => out.push_str("ae"),
            'Æ' => out.push_str("AE"),
            '’' | '‘' | '`' => out.push('\''),
            '«' | '»' | '“' | '”' => out.push('"'),
            '·' | '│' | '┃' | '║' => out.push('|'),
            '…' => out.push_str("..."),
            '•' | '–' | '—' => out.push('-'),
            '\u{00a0}' | '\u{202f}' => out.push(' '),
            other if other.is_ascii() => out.push(other),
            _ => out.push('?'),
        }
    }
    out
}

/// Assainit une ligne unique et replie les caractères de chrome UI en ASCII lorsque `ascii_only` est actif.
#[must_use]
pub(crate) fn ascii_fold_opt(ascii_only: bool, text: &str) -> String {
    let clean = sanitize_single_line(text);
    if ascii_only {
        ascii_fold_str(&clean)
    } else {
        clean
    }
}

/// Assainit toutes les lignes et leurs spans avant rendu Ratatui (`B1`, `REQ-CLI-007`) sans
/// jamais modifier les caractères UTF-8 des données métier.
pub(crate) fn sanitize_lines(lines: Vec<Line<'static>>, _ascii_only: bool) -> Vec<Line<'static>> {
    lines
        .into_iter()
        .map(|line| {
            let clean_spans: Vec<Span<'static>> = line
                .spans
                .into_iter()
                .map(|span| Span::styled(sanitize_single_line(&span.content), span.style))
                .collect();
            Line::from(clean_spans).style(line.style)
        })
        .collect()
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
    let sep = if caps.ascii_only { "|" } else { "·" };
    let clean_label = ascii_fold_opt(caps.ascii_only, space_label);
    let clean_sub = fit(
        &ascii_fold_opt(caps.ascii_only, subtitle),
        area.width.saturating_sub(28),
        caps,
    );
    let clean_state = fit(
        &load_state.summary_for(caps.ascii_only),
        area.width.saturating_sub(20),
        caps,
    );
    let line = Line::from(vec![
        Span::styled(
            format!("Espace : {clean_label}"),
            ovpt_accent_style(caps.no_color),
        ),
        Span::raw(" "),
        Span::styled(badge, badge_style),
        Span::raw(format!(" {clean_sub} {sep} {clean_state}")),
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
    let base_title = ascii_fold_opt(caps.ascii_only, list.title);
    let title = if !list.rows.is_empty() && !base_title.contains('/') {
        let trimmed = base_title.trim_end();
        let rank = list.selected.min(list.rows.len().saturating_sub(1)) + 1;
        format!("{trimmed} ({rank}/{}) ", list.rows.len())
    } else {
        base_title
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(border_set(caps.ascii_only))
        .border_style(focus_style(list.focused, caps.no_color))
        .title(title);
    let inner = block.inner(area);
    let height = usize::from(inner.height).max(1);

    let items: Vec<ListItem<'_>> = if list.rows.is_empty() {
        vec![ListItem::new(fit(
            &ascii_fold_opt(caps.ascii_only, list.empty_label),
            inner.width,
            caps,
        ))]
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
                let clean = sanitize_single_line(row);
                ListItem::new(fit(&format!("{prefix}{clean}"), inner.width, caps)).style(style)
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
        .title(ascii_fold_opt(caps.ascii_only, title));
    let clean_lines = sanitize_lines(lines, caps.ascii_only);
    frame.render_widget(
        Paragraph::new(clean_lines)
            .block(block)
            .wrap(Wrap { trim: false }),
        area,
    );
}

/// Dessine la ligne d'aide contextuelle en bas d'espace.
pub fn draw_hints_bar(frame: &mut Frame<'_>, area: Rect, hints: &str, caps: &TerminalCapabilities) {
    let line = Line::from(Span::styled(
        fit(&ascii_fold_opt(caps.ascii_only, hints), area.width, caps),
        ovpt_muted_style(caps.no_color),
    ));
    frame.render_widget(Paragraph::new(line), area);
}

/// Dessine une modale centrée de confirmation explicite (`y`/`Entrée` confirme, `n`/`Esc` annule).
pub fn draw_confirmation_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    confirm: &PendingConfirmation,
    caps: &TerminalCapabilities,
) {
    let width = area.width.saturating_sub(4).clamp(20, 76);
    let height = area.height.saturating_sub(4).clamp(6, 9);
    let popup = Rect::new(
        area.x + (area.width.saturating_sub(width)) / 2,
        area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    );
    frame.render_widget(Clear, popup);
    let lines = vec![
        Line::from(format!(
            "Operation : {} (rev {})",
            confirm.target.operation.as_str(),
            confirm.target.expected_revision.as_u64()
        )),
        Line::from(format!(
            "Cible : {}",
            sanitize_single_line(&confirm.target.label)
        )),
        Line::from(format!(
            "Consequence : {}",
            ascii_fold_opt(caps.ascii_only, &confirm.consequence)
        )),
        Line::from("Touches : [y / Entree] Confirmer l'envoi | [n / Esc] Annuler"),
    ];
    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(border_set(caps.ascii_only))
        .border_style(ovpt_accent_style(caps.no_color))
        .title(" Confirmation explicite requise ");
    frame.render_widget(
        Paragraph::new(sanitize_lines(lines, caps.ascii_only))
            .block(block)
            .wrap(Wrap { trim: false }),
        popup,
    );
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

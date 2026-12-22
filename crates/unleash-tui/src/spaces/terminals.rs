// SPDX-License-Identifier: Apache-2.0
//! Espace `Activity` (`PAR-ACTIVITY-01..05`, `PAR-AUTOMATION-05`) : timeline causale, pool de
//! terminaux et processus `PTY` (`AcquireTerminal`, `ResizeTerminal`, `ReleaseTerminal`,
//! `SendTerminalInput`, `ReconcileProcess`), journaux paginés assainis (`ReadTerminalLog`),
//! checkpoints de supervision (`leader_decision`), sauvegardes/restauration et **réconciliation
//! explicite des actions `OutcomeUnknown`** sans aucun retry automatique ni deadlock.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::text::Line;
use ratatui::widgets::Widget;
use serde_json::{Map, Value};
use unleash_domain::{CommandId, ProjectId, Revision};
use unleash_protocol::{CommandReceipt, OperationName, ReasonCode, ReceiptState};
use uuid::Uuid;

use crate::backend::BackendUpdate;
use crate::pty_view::PtyPanel;
use crate::sanitize::sanitize_single_line;
use crate::spaces::command_form::CommandFormState;
use crate::spaces::overview::CommandOutcome;
use crate::spaces::theme::{
    ConfirmStep, PendingConfirmation, SelectableList, SpaceLoadState, TrackedMutation,
    ascii_fold_opt, draw_hints_bar, draw_selectable_list, draw_space_header_bar, draw_text_panel,
    format_ipc_error, move_index, request_query, resolve_aggregate_id, split_space_frame,
    split_wide_columns, step_confirmation, step_list_navigation,
};
use crate::spaces::{KeyFlow, Transport};
use crate::state::{FocusPane, InputMode, TuiState};

const MAX_LOG_READ_BYTES: usize = 65_536;
const MAX_CACHED_LOG_LINES: usize = 10_000;

/// Panneau actif dans `Activity / Terminals`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TerminalsPane {
    /// Pool de terminaux / processus `PTY` et baux d'écriture.
    #[default]
    ProcessesAndPty,
    /// Journaux paginés assainis (`ReadTerminalLog`).
    PaginatedLogs,
    /// Timeline causale et checkpoints de supervision `leader_decision`.
    TimelineAndCheckpoints,
    /// Réconciliation explicite des issues inconnues (`OutcomeUnknown`) et sauvegardes.
    ReconciliationAndBackups,
}

impl TerminalsPane {
    const fn next(self) -> Self {
        match self {
            Self::ProcessesAndPty => Self::PaginatedLogs,
            Self::PaginatedLogs => Self::TimelineAndCheckpoints,
            Self::TimelineAndCheckpoints => Self::ReconciliationAndBackups,
            Self::ReconciliationAndBackups => Self::ProcessesAndPty,
        }
    }

    const fn prev(self) -> Self {
        match self {
            Self::ProcessesAndPty => Self::ReconciliationAndBackups,
            Self::PaginatedLogs => Self::ProcessesAndPty,
            Self::TimelineAndCheckpoints => Self::PaginatedLogs,
            Self::ReconciliationAndBackups => Self::TimelineAndCheckpoints,
        }
    }
}

/// Processus / terminal `PTY` projeté (`GetStateSnapshot.terminals` / `ListProcesses` / `DiscoverTerminals`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalProcessEntry {
    /// Identifiant du terminal (`TerminalId`).
    pub terminal_id: String,
    /// Identifiant de génération `process_run_uuid`.
    pub process_run_uuid: String,
    /// Projet propriétaire si connu.
    pub project_id: Option<ProjectId>,
    /// Numéro de génération monotone.
    pub generation: u64,
    /// État (`running`, `live/ready`, `stopped`, `outcome_unknown`, `exited`).
    pub state: String,
    /// Horodatage UTC de la dernière observation du processus dans `ListProcesses`.
    pub last_observed_at_ms: Option<i64>,
    /// État du bail (`none`, `held`, `released`, `suspect`).
    pub lease_state: String,
    /// Propriétaire / lease actif éventuel.
    pub lease_id: Option<String>,
    /// Fence courant associé au lease.
    pub fence: u64,
    /// Worktree associé.
    pub worktree: String,
    /// Révision de contrôle ou d'agrégat (`control_revision`).
    pub revision: Revision,
    /// Prochaine séquence d'entrée PTY (`SendTerminalInput`).
    pub input_seq: u64,
}

/// Statut strict d'une action à issue inconnue (`OutcomeUnknown`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconciliationStatus {
    /// Issue inconnue : ne jamais réessayer automatiquement !
    OutcomeUnknown,
    /// Réconciliation explicite (`ReconcileAction` / `ResolveActionOutcome`) émise, attente du reçu.
    ReconcilingAwaitingReceipt,
    /// Résolue par observation ou décision explicite.
    Resolved(String),
}

/// Origine exacte d'une entrée d'action incertaine (`OutcomeUnknown`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UncertainEntryKind {
    /// Action domaine / courtier (`InspectRecovery`) réconciliable par `ReconcileAction` / `ResolveActionOutcome`.
    BrokerAction,
    /// Commande IPC dont le reçu a été perdu après émission (`GetCommandReceipt` requis).
    CommandReceipt(CommandId),
}

/// Entrée d'action à réconcilier explicitement (`PAR-AUTOMATION-05`, `PAR-ACTIVITY-04`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UncertainActionEntry {
    /// Identifiant de l'action externe, dispatch ou commande incertaine.
    pub action_id: String,
    /// Nature exacte de l'incertitude (reçu de commande IPC vs action durable du courtier).
    pub kind: UncertainEntryKind,
    /// Description de l'effet engagé.
    pub description: String,
    /// Raison de l'incertitude (`timeout`, `disconnect`, `crash`).
    pub reason: String,
    /// Révision attendue conservée telle quelle.
    pub revision: Revision,
    /// Agrégat d'origine conservé (permet de cibler le bon agrégat lors de la réconciliation).
    pub aggregate_id: Option<Uuid>,
    /// Projet d'origine éventuel.
    pub project_id: Option<ProjectId>,
    /// Classification retournée par `InspectRecovery` (`unknown`, `in_flight`, etc.).
    pub classification: String,
    /// Stratégie déclarée (`attest`, ...).
    pub reconcile_strategy: String,
    /// Dernier identifiant de dispatch éventuel (pour `ReconcileProcess`).
    pub last_dispatch_id: Option<String>,
    /// État courant de réconciliation.
    pub status: ReconciliationStatus,
}

/// Sauvegarde connue issue de `GetBackupManifest` ou `RequestBackup`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupEntry {
    /// Identifiant UUID de la sauvegarde.
    pub backup_id: String,
    /// Statut de validation lisible (`valide`, `non validée`, etc.).
    pub validation_status: String,
    /// Statut de lignée (`current`, `historical`, `unknown`).
    pub lineage_status: String,
    /// État de cycle de vie (`completed`, `pending`, etc.).
    pub state: String,
    /// Chemin du manifeste s'il est connu.
    pub manifest_path: Option<String>,
    /// Empreinte SHA-256 du manifeste si connue.
    pub manifest_digest: Option<String>,
}

/// Approbation humaine `AI-Guard` (`approval_required`) issue d'`InspectRecovery`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalItem {
    /// Identifiant de l'action externe en attente d'approbation.
    pub action_id: String,
    /// Identifiant de run associé si connu.
    pub run_id: Option<String>,
    /// Projet propriétaire si connu.
    pub project_id: Option<ProjectId>,
    /// Cible fonctionnelle (`github:push:main`, etc.).
    pub scope_key: String,
    /// Portée exacte d'approbation (`external_git_push`, etc.).
    pub approval_scope: String,
    /// Empreinte SHA-256 exacte de la charge utile.
    pub payload_digest: String,
    /// Dernière preuve ou empreinte de reçu connue.
    pub last_receipt_hash: Option<String>,
    /// Raison humaine expliquant la demande d'approbation.
    pub reason: String,
    /// Conséquence lisible en cas d'approbation ou de refus.
    pub consequence: String,
    /// Issue/état courant (`en attente`, `approved`, `denied`, `issue inconnue`).
    pub outcome_label: String,
    /// Révision attendue pour `ResolveActionApproval`.
    pub revision: Revision,
}

/// Événement projeté depuis `SearchEvents` dans la timeline causale d'Activité.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityEventEntry {
    /// Numéro de séquence monotone dans le journal.
    pub sequence: u64,
    /// Type d'événement durable.
    pub event_type: String,
    /// Identifiant d'agrégat associé.
    pub aggregate_id: String,
    /// Résumé assaini.
    pub summary: String,
    /// Horodatage d'occurrence assaini.
    pub occurred_at: String,
}

/// État complet de l'espace `Activity` (Terminals, Logs paginés, Checkpoints, Réconciliation).
#[derive(Debug, Default)]
pub struct TerminalsState {
    /// État de projection.
    pub load_state: SpaceLoadState,
    /// Panneau focalisé.
    pub pane: TerminalsPane,
    /// Processus et terminaux `PTY`.
    pub processes: Vec<TerminalProcessEntry>,
    /// Sélection dans `processes`.
    pub selected_process: usize,
    /// Saisie terminal conservée entre erreurs/refus/annulations.
    pub terminal_input_draft: String,
    /// Charge utile d'entrée actuellement en attente de confirmation ou en vol.
    pub pending_sent_input: Option<Vec<u8>>,
    /// Vrai lorsque l'opérateur édite la saisie rapide `terminal_input_draft`.
    pub editing_input: bool,
    /// Lignes de journal paginées (toutes séquences ANSI/OSC neutralisées).
    pub log_lines: Vec<String>,
    /// Position de défilement (ligne) dans `log_lines`.
    pub log_scroll_line: usize,
    /// Curseur d'octets atteint pour les lectures incrémentales `ReadTerminalLog`.
    pub log_byte_offset: u64,
    /// Identifiant du terminal actuellement reflété par le tampon de journal.
    log_terminal_id: Option<String>,
    /// Identifiant de génération processus actuellement reflété par le tampon de journal.
    log_process_run_uuid: Option<String>,
    /// Octets UTF-8 incomplets (0..=3) conservés en fin de page contiguë (`FIAB-598`).
    log_pending_utf8: Vec<u8>,
    /// Vrai si le dernier morceau de texte reçu ne se terminait pas par un saut de ligne.
    log_tail_incomplete: bool,
    /// Nombre de lignes de journal actuellement en mémoire (`FIAB-599`).
    pub log_total: usize,
    /// Checkpoints de supervision (`leader_decision`, assertions).
    pub checkpoints: Vec<String>,
    /// Événements durables lus via `SearchEvents`.
    pub timeline_events: Vec<ActivityEventEntry>,
    /// Dernière observation factuelle connue dans Activité.
    pub last_observation: Option<String>,
    /// Projection autorisée de dépense si présente (`None` => `Coût inconnu`).
    pub cost_summary: Option<String>,
    /// Identifiants de sauvegardes connues (`GetBackupManifest`).
    pub backups: Vec<String>,
    /// Métadonnées complètes des sauvegardes connues (`GetBackupManifest`).
    pub backup_entries: Vec<BackupEntry>,
    /// Index de la sauvegarde sélectionnée pour validation/restauration.
    pub selected_backup: usize,
    /// Runs bloqués ou scopes gelés signalés par `InspectRecovery`.
    pub recovery_notes: Vec<String>,
    /// Actions en attente d'approbation humaine (`approval_required`).
    pub approvals: Vec<ApprovalItem>,
    /// Sélection dans `approvals`.
    pub selected_approval: usize,
    /// Vrai lorsque la navigation verticale cible la liste des approbations plutôt que `uncertain_actions`.
    pub approval_focus: bool,
    /// Actions en état `OutcomeUnknown` attendant réconciliation explicite.
    pub uncertain_actions: Vec<UncertainActionEntry>,
    /// Sélection dans `uncertain_actions`.
    pub selected_uncertain: usize,
    /// Commande en attente de confirmation clavier (`y`/`Entrée`).
    pub pending_confirm: Option<PendingConfirmation>,
    /// Dernière commande suivie (`AcquireTerminal`, `ReleaseTerminal`, `ReconcileAction`, etc.).
    pub tracked_command: Option<TrackedMutation>,
}

impl TerminalsState {
    /// Retourne la sauvegarde actuellement sélectionnée si connue.
    #[must_use]
    pub fn selected_backup_entry(&self) -> Option<&BackupEntry> {
        self.backup_entries.get(self.selected_backup)
    }

    /// Retourne l'approbation `AI-Guard` actuellement sélectionnée si connue.
    #[must_use]
    pub fn selected_approval_entry(&self) -> Option<&ApprovalItem> {
        self.approvals.get(self.selected_approval)
    }

    /// Met à jour localement le statut d'une sauvegarde après `ValidateBackup` terminé.
    pub(crate) fn mark_backup_validated(&mut self, backup_id: Uuid) {
        let bid = backup_id.to_string();
        if let Some(existing) = self.backup_entries.iter_mut().find(|b| b.backup_id == bid) {
            existing.validation_status = String::from("valide");
        } else {
            self.backup_entries.push(BackupEntry {
                backup_id: bid.clone(),
                validation_status: String::from("valide"),
                lineage_status: String::from("unknown"),
                state: String::from("validated"),
                manifest_path: None,
                manifest_digest: None,
            });
            if !self.backups.contains(&bid) {
                self.backups.push(bid);
            }
        }
    }

    /// Met à jour localement une approbation après `ResolveActionApproval`.
    pub(crate) fn mark_approval_decided(&mut self, action_id: Uuid, decision: &str, rev: Revision) {
        let aid = action_id.to_string();
        if let Some(item) = self.approvals.iter_mut().find(|a| a.action_id == aid) {
            item.outcome_label = sanitize_single_line(decision);
            item.revision = rev;
        }
    }
    /// Réinitialise le tampon et le curseur d'octets du journal terminal sélectionné.
    pub fn reset_log_stream(&mut self) {
        self.log_lines.clear();
        self.log_scroll_line = 0;
        self.log_byte_offset = 0;
        self.log_terminal_id = None;
        self.log_process_run_uuid = None;
        self.log_pending_utf8.clear();
        self.log_tail_incomplete = false;
        self.log_total = 0;
    }

    /// Enregistre une action `OutcomeUnknown` à réconcilier manuellement (jamais réessayée).
    pub fn record_outcome_unknown(
        &mut self,
        action_id: impl Into<String>,
        description: impl Into<String>,
        reason: impl Into<String>,
        revision: Revision,
    ) {
        self.record_outcome_unknown_with_coords(
            action_id,
            UncertainEntryKind::BrokerAction,
            description,
            reason,
            revision,
            None,
            None,
            "unknown",
            "manual",
            None,
        );
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Conserve exactement toutes les coordonnées réelles de RecoveryItem et CommandOutcomeUnknown"
    )]
    fn record_outcome_unknown_with_coords(
        &mut self,
        action_id: impl Into<String>,
        kind: UncertainEntryKind,
        description: impl Into<String>,
        reason: impl Into<String>,
        revision: Revision,
        aggregate_id: Option<Uuid>,
        project_id: Option<ProjectId>,
        classification: &str,
        reconcile_strategy: &str,
        last_dispatch_id: Option<String>,
    ) {
        let id = sanitize_single_line(&action_id.into());
        if let Some(existing) = self
            .uncertain_actions
            .iter_mut()
            .find(|item| item.action_id == id)
        {
            existing.kind = kind;
            existing.revision = revision;
            if aggregate_id.is_some() {
                existing.aggregate_id = aggregate_id;
            }
            if project_id.is_some() {
                existing.project_id = project_id;
            }
            return;
        }
        self.uncertain_actions.push(UncertainActionEntry {
            action_id: id,
            kind,
            description: sanitize_single_line(&description.into()),
            reason: sanitize_single_line(&reason.into()),
            revision,
            aggregate_id,
            project_id,
            classification: sanitize_single_line(classification),
            reconcile_strategy: sanitize_single_line(reconcile_strategy),
            last_dispatch_id: last_dispatch_id.map(|d| sanitize_single_line(&d)),
            status: ReconciliationStatus::OutcomeUnknown,
        });
        if matches!(
            self.load_state,
            SpaceLoadState::Empty | SpaceLoadState::Loading
        ) {
            self.load_state = SpaceLoadState::Ready;
        }
    }

    /// Gère les touches propres à `Activity / Terminals`.
    pub(crate) fn handle_key(
        state: &mut TuiState,
        key: KeyEvent,
        transport: Transport<'_>,
    ) -> KeyFlow {
        match step_confirmation(
            &mut state.spaces.terminals.pending_confirm,
            key,
            &state.connection,
            state.authority_generation,
            &mut state.spaces.terminals.tracked_command,
            transport,
            &mut state.status_line,
        ) {
            ConfirmStep::Confirmed { tag, .. } => {
                apply_confirmation_side_effect(state, tag);
                return KeyFlow::Handled;
            }
            ConfirmStep::Cancelled | ConfirmStep::Blocked | ConfirmStep::AwaitingDecision => {
                return KeyFlow::Handled;
            }
            ConfirmStep::NonePending => {}
        }

        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if !plain {
            return KeyFlow::Unhandled;
        }
        let term = &mut state.spaces.terminals;
        if handle_terminals_nav_key(term, key.code) {
            return KeyFlow::Handled;
        }
        handle_terminals_action_key(state, key.code, transport)
    }

    /// Projette les réponses backend dans `TerminalsState` sans jamais réessayer `OutcomeUnknown`.
    pub(crate) fn apply_update(&mut self, update: &BackendUpdate) -> Option<String> {
        if let Some(status) = self.apply_tracked_update(update) {
            return Some(status);
        }
        match update {
            BackendUpdate::Connected { .. } => {
                // Invariant : la reconnexion ne réessaie JAMAIS les actions OutcomeUnknown !
                if matches!(self.load_state, SpaceLoadState::Disconnected(_)) {
                    self.load_state =
                        if self.processes.is_empty() && self.uncertain_actions.is_empty() {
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
            BackendUpdate::CommandOutcomeUnknown { command_id, reason } => {
                self.record_outcome_unknown_with_coords(
                    command_id.to_string(),
                    UncertainEntryKind::CommandReceipt(*command_id),
                    "Mutation IPC interrompue",
                    reason.clone(),
                    Revision::INITIAL,
                    None,
                    None,
                    "command_receipt_unknown",
                    "get_command_receipt",
                    None,
                );
                None
            }
            BackendUpdate::QueryAnswered {
                operation, result, ..
            } => self.project_query(*operation, result),
            BackendUpdate::QueryRefused { operation, error }
                if matches!(
                    operation,
                    OperationName::ListProcesses
                        | OperationName::DiscoverTerminals
                        | OperationName::ReadTerminalLog
                        | OperationName::InspectRecovery
                        | OperationName::GetBackupManifest
                        | OperationName::SearchEvents
                        | OperationName::GetCommandReceipt
                ) =>
            {
                if *operation == OperationName::ReadTerminalLog
                    && (error.reason_code == Some(ReasonCode::CursorExpired)
                        || error.message.to_ascii_lowercase().contains("expir"))
                {
                    self.reset_log_stream();
                }
                if *operation == OperationName::GetCommandReceipt {
                    for item in &mut self.uncertain_actions {
                        if matches!(item.kind, UncertainEntryKind::CommandReceipt(_))
                            && item.status == ReconciliationStatus::ReconcilingAwaitingReceipt
                        {
                            item.status = ReconciliationStatus::OutcomeUnknown;
                        }
                    }
                }
                let msg = format_ipc_error(error);
                self.load_state = SpaceLoadState::Error(msg.clone());
                Some(format!("Activity ({}) : {msg}", operation.as_str()))
            }
            _ => None,
        }
    }

    fn apply_tracked_update(&mut self, update: &BackendUpdate) -> Option<String> {
        let tracked = self.tracked_command.as_mut()?;
        let tracked_cmd_id = tracked.envelope.command_id;
        let tracked_agg_id = tracked.envelope.aggregate_id;
        let tracked_rev = tracked.envelope.expected_revision;
        let tracked_proj = tracked.envelope.project_id;
        let tracked_op = tracked.operation.clone();
        let tracked_label = tracked.target_label.clone();

        if !tracked.apply_backend_update(update) {
            return None;
        }
        let status_out = tracked.status_line();
        let outcome = tracked.outcome.clone();
        let sent_seq = tracked
            .envelope
            .payload
            .get("input_seq")
            .and_then(Value::as_u64);
        if tracked_op == OperationName::SendTerminalInput.as_str() {
            self.settle_pending_terminal_input(&outcome, sent_seq);
        }
        let is_reconcile_op = matches!(
            tracked_op.as_str(),
            "ReconcileAction" | "ReconcileProcess" | "ResolveActionOutcome"
        );
        let updated_reconciliation = if is_reconcile_op {
            self.update_reconciling_items(update, tracked_cmd_id)
        } else {
            false
        };
        if !updated_reconciliation
            && let BackendUpdate::CommandOutcomeUnknown { command_id, reason } = update
            && *command_id == tracked_cmd_id
        {
            self.record_outcome_unknown_with_coords(
                command_id.to_string(),
                UncertainEntryKind::CommandReceipt(*command_id),
                format!("{tracked_op} ({tracked_label})"),
                reason.clone(),
                tracked_rev,
                Some(tracked_agg_id),
                tracked_proj,
                "command_receipt_unknown",
                "get_command_receipt",
                None,
            );
        }
        Some(status_out)
    }

    fn settle_pending_terminal_input(&mut self, outcome: &CommandOutcome, sent_seq: Option<u64>) {
        match outcome {
            CommandOutcome::Receipted(receipt) if receipt.state == ReceiptState::Completed => {
                self.pending_sent_input = None;
                self.terminal_input_draft.clear();
                let tid = receipt.aggregate_id.to_string();
                let seq = sent_seq.unwrap_or(1);
                if let Some(p) = self.processes.iter_mut().find(|p| p.terminal_id == tid) {
                    p.input_seq = p.input_seq.max(seq).saturating_add(1);
                    p.revision = receipt.new_revision;
                }
            }
            CommandOutcome::Receipted(receipt)
                if matches!(
                    receipt.state,
                    ReceiptState::Blocked | ReceiptState::Rejected
                ) =>
            {
                if let Some(bytes) = self.pending_sent_input.take() {
                    self.terminal_input_draft = String::from_utf8_lossy(&bytes).into_owned();
                }
            }
            CommandOutcome::Refused(_)
            | CommandOutcome::NotSent { .. }
            | CommandOutcome::OutcomeUnknown { .. } => {
                if let Some(bytes) = self.pending_sent_input.take() {
                    self.terminal_input_draft = String::from_utf8_lossy(&bytes).into_owned();
                }
            }
            _ => {}
        }
    }

    fn update_reconciling_items(
        &mut self,
        update: &BackendUpdate,
        tracked_cmd_id: CommandId,
    ) -> bool {
        let mut updated = false;
        for item in &mut self.uncertain_actions {
            if item.status != ReconciliationStatus::ReconcilingAwaitingReceipt {
                continue;
            }
            updated = true;
            match update {
                BackendUpdate::Receipt { receipt } if receipt.command_id == tracked_cmd_id => {
                    item.status = match receipt.state {
                        ReceiptState::Accepted => ReconciliationStatus::ReconcilingAwaitingReceipt,
                        ReceiptState::Completed => {
                            ReconciliationStatus::Resolved(String::from("completed"))
                        }
                        _ => ReconciliationStatus::OutcomeUnknown,
                    };
                }
                BackendUpdate::CommandOutcomeUnknown { command_id, .. }
                | BackendUpdate::CommandRefused { command_id, .. }
                    if *command_id == tracked_cmd_id =>
                {
                    item.status = ReconciliationStatus::OutcomeUnknown;
                }
                _ => {}
            }
        }
        updated
    }

    fn project_query(&mut self, operation: OperationName, result: &Value) -> Option<String> {
        match operation {
            OperationName::GetStateSnapshot => {
                if self.processes.is_empty() {
                    self.project_terminal_metadata(result.get("terminals"));
                }
                None
            }
            OperationName::ListProcesses | OperationName::DiscoverTerminals => {
                let container = result.get("processes").or_else(|| result.get("items"));
                self.project_terminal_metadata(container.or(Some(result)));
                None
            }
            OperationName::ReadTerminalLog => {
                self.project_read_terminal_log(result);
                None
            }
            OperationName::InspectRecovery => {
                self.project_inspect_recovery(result);
                None
            }
            OperationName::GetBackupManifest => {
                self.project_backup_manifest(result);
                None
            }
            OperationName::SearchEvents => {
                self.project_search_events(result);
                None
            }
            OperationName::GetCommandReceipt => {
                self.project_command_receipt(result);
                None
            }
            _ => None,
        }
    }

    fn project_backup_manifest(&mut self, result: &Value) {
        let Some(id_raw) = result.get("backup_id").and_then(Value::as_str) else {
            return;
        };
        let backup_id = sanitize_single_line(id_raw);
        let prev_selected_id = self.selected_backup_entry().map(|b| b.backup_id.clone());
        let raw_val = result
            .get("action_state")
            .or_else(|| result.get("validation_status"))
            .and_then(Value::as_str)
            .unwrap_or("pending_validation");
        let validation_status = match raw_val {
            "validated" | "valid" | "valide" => String::from("valide"),
            "pending_validation" | "pending" | "unvalidated" => String::from("non validée"),
            other => sanitize_single_line(other),
        };
        let lineage_status = result
            .get("lineage_status")
            .and_then(Value::as_str)
            .map_or_else(|| String::from("unknown"), sanitize_single_line);
        let state = result
            .get("state")
            .and_then(Value::as_str)
            .map_or_else(|| String::from("unknown"), sanitize_single_line);
        let manifest_path = result
            .get("manifest")
            .and_then(|m| m.get("path").and_then(Value::as_str).or_else(|| m.as_str()))
            .or_else(|| result.get("manifest_path").and_then(Value::as_str))
            .map(sanitize_single_line);
        let manifest_digest = result
            .get("manifest_digest")
            .and_then(Value::as_str)
            .map(sanitize_single_line);
        let entry = BackupEntry {
            backup_id: backup_id.clone(),
            validation_status,
            lineage_status,
            state,
            manifest_path,
            manifest_digest,
        };
        if let Some(existing) = self
            .backup_entries
            .iter_mut()
            .find(|b| b.backup_id == backup_id)
        {
            *existing = entry;
        } else {
            self.backup_entries.push(entry);
        }
        if !self.backups.contains(&backup_id) {
            self.backups.push(backup_id);
        }
        self.selected_backup = prev_selected_id
            .and_then(|id| self.backup_entries.iter().position(|b| b.backup_id == id))
            .unwrap_or(0);
        self.load_state = self.compute_load_state();
    }

    fn compute_load_state(&self) -> SpaceLoadState {
        if self.processes.is_empty()
            && self.uncertain_actions.is_empty()
            && self.approvals.is_empty()
            && self.timeline_events.is_empty()
            && self.log_lines.is_empty()
            && self.backup_entries.is_empty()
            && self.recovery_notes.is_empty()
        {
            SpaceLoadState::Empty
        } else {
            SpaceLoadState::Ready
        }
    }

    fn project_search_events(&mut self, result: &Value) {
        let Some(arr) = result.get("items").and_then(Value::as_array) else {
            return;
        };
        self.cost_summary = None;
        self.last_observation = None;
        let mut latest_cost: Option<(u64, String)> = None;
        self.timeline_events = arr
            .iter()
            .map(|ev| {
                let seq = ev.get("sequence").and_then(Value::as_u64).unwrap_or(0);
                let event_type = ev
                    .get("event_type")
                    .and_then(Value::as_str)
                    .map_or_else(|| String::from("Event"), sanitize_single_line);
                let aggregate_id = ev
                    .get("aggregate_id")
                    .and_then(Value::as_str)
                    .map_or_else(|| String::from("-"), sanitize_single_line);
                let summary = ev
                    .get("payload")
                    .and_then(|p| {
                        p.get("summary")
                            .or_else(|| p.get("message"))
                            .or_else(|| p.get("reason"))
                            .and_then(Value::as_str)
                    })
                    .map_or_else(String::new, sanitize_single_line);
                let occurred_at = ev
                    .get("occurred_at")
                    .and_then(Value::as_str)
                    .map_or_else(String::new, sanitize_single_line);
                if let Some(cost) = ev
                    .get("payload")
                    .and_then(|p| p.get("cost_summary"))
                    .and_then(Value::as_str)
                    && latest_cost.as_ref().is_none_or(|(s, _)| seq >= *s)
                {
                    latest_cost = Some((seq, sanitize_single_line(cost)));
                }
                ActivityEventEntry {
                    sequence: seq,
                    event_type,
                    aggregate_id,
                    summary,
                    occurred_at,
                }
            })
            .collect();
        if let Some((_, cost)) = latest_cost {
            self.cost_summary = Some(cost);
        }
        self.timeline_events
            .sort_by_key(|ev| std::cmp::Reverse(ev.sequence));
        if let Some(latest) = self.timeline_events.iter().max_by_key(|e| e.sequence) {
            self.last_observation = Some(if latest.summary.is_empty() {
                latest.event_type.clone()
            } else {
                format!("{} ({})", latest.event_type, latest.summary)
            });
        }
        self.load_state = self.compute_load_state();
    }

    fn project_command_receipt(&mut self, result: &Value) {
        let receipt_val = result.get("receipt").unwrap_or(result);
        if let Ok(receipt) = serde_json::from_value::<CommandReceipt>(receipt_val.clone())
            && self
                .tracked_command
                .as_ref()
                .is_some_and(|tracked| tracked.envelope.command_id == receipt.command_id)
        {
            let _ = self.apply_tracked_update(&BackendUpdate::Receipt {
                receipt: receipt.clone(),
            });
        }
        let Some(cmd_id_str) = receipt_val.get("command_id").and_then(Value::as_str) else {
            return;
        };
        let state_str = receipt_val
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("");
        for item in &mut self.uncertain_actions {
            let matches_cmd = match item.kind {
                UncertainEntryKind::CommandReceipt(id) => id.to_string() == cmd_id_str,
                UncertainEntryKind::BrokerAction => false,
            };
            if !matches_cmd {
                continue;
            }
            item.status = match state_str {
                "completed" => ReconciliationStatus::Resolved(String::from("completed")),
                "blocked" => ReconciliationStatus::Resolved(String::from("blocked")),
                "rejected" => ReconciliationStatus::Resolved(String::from("rejected")),
                "accepted" => ReconciliationStatus::Resolved(String::from(
                    "reçu accepted (InspectRecovery 'r')",
                )),
                _ => ReconciliationStatus::OutcomeUnknown,
            };
        }
        self.load_state = self.compute_load_state();
    }

    fn append_log_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let ends_with_nl = text.ends_with('\n');
        let mut iter = text.lines().map(sanitize_single_line);
        if self.log_tail_incomplete
            && let (Some(last), Some(first)) = (self.log_lines.last_mut(), iter.next())
        {
            last.push_str(&first);
        }
        self.log_lines.extend(iter);
        self.log_tail_incomplete = !ends_with_nl;
    }

    fn sync_log_stream_identity(&mut self, result: &Value) -> bool {
        if let Some(resp_tid) = result.get("terminal_id").and_then(Value::as_str) {
            if let Some(selected) = self.processes.get(self.selected_process)
                && selected.terminal_id != resp_tid
            {
                return false;
            }
            if self.log_terminal_id.as_deref() != Some(resp_tid) {
                if self.log_terminal_id.is_some() {
                    self.reset_log_stream();
                }
                self.log_terminal_id = Some(resp_tid.to_owned());
            }
        }
        if let Some(resp_run) = result.get("process_run_uuid").and_then(Value::as_str)
            && self.log_process_run_uuid.as_deref() != Some(resp_run)
        {
            if self.log_process_run_uuid.is_some() {
                let kept_tid = self.log_terminal_id.clone();
                self.reset_log_stream();
                self.log_terminal_id = kept_tid;
            }
            self.log_process_run_uuid = Some(resp_run.to_owned());
        }
        true
    }

    fn project_read_terminal_log(&mut self, result: &Value) {
        if !self.sync_log_stream_identity(result) {
            return;
        }
        let log_meta = result.get("log");
        let segments = log_meta
            .and_then(|l| l.get("segments"))
            .and_then(Value::as_array);
        let seg_min_start = segments.and_then(|arr| {
            arr.iter()
                .filter_map(|s| s.get("start_offset").and_then(Value::as_u64))
                .min()
        });
        let seg_max_end = segments.and_then(|arr| {
            arr.iter()
                .filter_map(|s| s.get("end_offset").and_then(Value::as_u64))
                .max()
        });
        let oldest_available = log_meta
            .and_then(|l| l.get("oldest_available_offset"))
            .and_then(Value::as_u64);
        let incremental = self.log_byte_offset > 0
            && seg_min_start.is_none_or(|start| start >= self.log_byte_offset);

        if let Some(raw_segments) = extract_raw_log_segments(segments) {
            if !incremental {
                self.log_lines.clear();
                self.log_pending_utf8.clear();
                self.log_tail_incomplete = false;
                self.log_byte_offset = 0;
            }
            let mut expected_offset = if incremental {
                Some(self.log_byte_offset)
            } else {
                seg_min_start
            };
            for seg in raw_segments {
                if let (Some(exp), Some(st)) = (expected_offset, seg.start_offset)
                    && st != exp
                {
                    self.log_pending_utf8.clear();
                    self.log_tail_incomplete = false;
                }
                let decoded = decode_utf8_streaming(&mut self.log_pending_utf8, &seg.bytes);
                self.append_log_text(&decoded);
                expected_offset = seg.end_offset.or_else(|| {
                    expected_offset.map(|e| {
                        e.saturating_add(u64::try_from(seg.bytes.len()).unwrap_or(u64::MAX))
                    })
                });
            }
        } else if let Some(text) = result.get("text").and_then(Value::as_str) {
            self.log_pending_utf8.clear();
            if !incremental {
                self.log_lines.clear();
                self.log_tail_incomplete = false;
            } else if seg_min_start.is_some_and(|start| start > self.log_byte_offset) {
                self.log_tail_incomplete = false;
            }
            self.append_log_text(text);
        } else if let Some(arr) = result.get("lines").and_then(Value::as_array) {
            self.log_pending_utf8.clear();
            let lines: Vec<String> = arr
                .iter()
                .filter_map(Value::as_str)
                .map(sanitize_single_line)
                .collect();
            if incremental {
                self.log_lines.extend(lines);
            } else {
                self.log_lines = lines;
            }
            self.log_tail_incomplete = false;
        } else {
            return;
        }

        if let Some(end_off) = seg_max_end {
            self.log_byte_offset = self.log_byte_offset.max(end_off);
        } else if let Some(oldest) = oldest_available {
            self.log_byte_offset = self.log_byte_offset.max(oldest);
        }
        if self.log_lines.len() > MAX_CACHED_LOG_LINES {
            let overflow = self.log_lines.len() - MAX_CACHED_LOG_LINES;
            self.log_lines.drain(..overflow);
            self.log_scroll_line = self.log_scroll_line.saturating_sub(overflow);
        }
        self.log_scroll_line = self
            .log_scroll_line
            .min(self.log_lines.len().saturating_sub(1));
        self.log_total = self.log_lines.len();
        self.load_state = self.compute_load_state();
    }

    fn project_inspect_recovery(&mut self, result: &Value) {
        let items = result
            .get("items")
            .and_then(Value::as_array)
            .or_else(|| result.get("uncertain_actions").and_then(Value::as_array));
        let Some(arr) = items else {
            return;
        };
        let prev_approval_id = self.selected_approval_entry().map(|a| a.action_id.clone());
        let prev_uncertain_id = self
            .uncertain_actions
            .get(self.selected_uncertain)
            .map(|u| u.action_id.clone());
        let mut seen_approval_ids = Vec::with_capacity(arr.len());
        let mut resolved_action_ids: Vec<String> = Vec::new();
        for item in arr {
            self.ingest_recovery_item(item, &mut seen_approval_ids, &mut resolved_action_ids);
        }
        self.uncertain_actions
            .retain(|u| !resolved_action_ids.iter().any(|rid| rid == &u.action_id));
        self.approvals
            .retain(|a| seen_approval_ids.contains(&a.action_id));
        if self.approvals.is_empty() {
            self.approval_focus = false;
        }
        self.selected_approval = prev_approval_id
            .and_then(|id| self.approvals.iter().position(|a| a.action_id == id))
            .unwrap_or(0);
        self.selected_uncertain = prev_uncertain_id
            .and_then(|id| {
                self.uncertain_actions
                    .iter()
                    .position(|u| u.action_id == id)
            })
            .unwrap_or(0);
        self.ingest_recovery_notes(result);
        self.load_state = self.compute_load_state();
    }

    fn ingest_recovery_item(
        &mut self,
        item: &Value,
        seen_approval_ids: &mut Vec<String>,
        resolved_action_ids: &mut Vec<String>,
    ) {
        let id = item
            .get("action_id")
            .and_then(Value::as_str)
            .unwrap_or("act-unknown");
        let state_str = item.get("state").and_then(Value::as_str).unwrap_or("");
        let strategy = item
            .get("reconcile_strategy")
            .and_then(Value::as_str)
            .unwrap_or("manual");
        let classification = item
            .get("classification")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let reason = item
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("issue inconnue");
        let rev = Revision::new(item.get("revision").and_then(Value::as_u64).unwrap_or(0));
        let agg = id.parse::<Uuid>().ok();
        let proj = item
            .get("project_id")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<ProjectId>().ok());
        // TUI-007 : un succès confirmé/observé ou une action déjà résolue ne doit JAMAIS
        // être ajoutée à `uncertain_actions` ni rester affichée comme ISSUE INCONNUE.
        let is_confirmed_or_resolved = matches!(
            classification,
            "confirmed_success" | "observed_success" | "confirmed_failure_no_effect" | "resolved"
        ) || matches!(
            state_str,
            "confirmed_success"
                | "observed_success"
                | "observed_failure"
                | "denied"
                | "cancelled"
                | "resolved"
        ) || state_str.starts_with("resolved_")
            || classification.starts_with("resolved_");
        if is_confirmed_or_resolved {
            resolved_action_ids.push(sanitize_single_line(id));
            return;
        }
        let allowed_approval = item
            .get("allowed_operations")
            .and_then(Value::as_array)
            .is_some_and(|ops| {
                ops.iter()
                    .any(|o| o.as_str() == Some("ResolveActionApproval"))
            });
        if state_str == "approval_required"
            || classification == "approval_pending"
            || allowed_approval
        {
            let approval = parse_approval_item(item, id, proj, reason, rev);
            seen_approval_ids.push(approval.action_id.clone());
            if let Some(existing) = self
                .approvals
                .iter_mut()
                .find(|a| a.action_id == approval.action_id)
            {
                *existing = approval;
            } else {
                self.approvals.push(approval);
            }
            return;
        }
        let desc = item
            .get("description")
            .and_then(Value::as_str)
            .map_or_else(|| format!("{classification} ({strategy})"), str::to_owned);
        let dispatch_id = item
            .get("last_dispatch_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        self.record_outcome_unknown_with_coords(
            id,
            UncertainEntryKind::BrokerAction,
            desc,
            reason,
            rev,
            agg,
            proj,
            classification,
            strategy,
            dispatch_id,
        );
    }

    fn ingest_recovery_notes(&mut self, result: &Value) {
        self.recovery_notes.clear();
        if let Some(blocked) = result.get("blocked_runs").and_then(Value::as_array)
            && !blocked.is_empty()
        {
            self.recovery_notes
                .push(format!("Runs bloqués : {}", blocked.len()));
        }
        if let Some(frozen) = result.get("frozen_scopes").and_then(Value::as_array)
            && !frozen.is_empty()
        {
            self.recovery_notes
                .push(format!("Scopes gelés : {}", frozen.len()));
        }
        if let Some(warning) = result.get("truncation_warning").and_then(Value::as_str)
            && !warning.trim().is_empty()
        {
            self.recovery_notes.push(sanitize_single_line(warning));
        }
    }

    fn project_terminal_metadata(&mut self, value: Option<&Value>) {
        let Some(val) = value else {
            return;
        };
        let Some(arr) = val
            .get("items")
            .and_then(Value::as_array)
            .or_else(|| val.as_array())
        else {
            return;
        };
        let prev_id = self
            .processes
            .get(self.selected_process)
            .map(|p| p.terminal_id.clone());
        let prev_seqs: std::collections::BTreeMap<String, u64> = self
            .processes
            .iter()
            .map(|p| (p.terminal_id.clone(), p.input_seq))
            .collect();
        self.processes = arr
            .iter()
            .enumerate()
            .map(|(i, item)| parse_terminal_process_entry(i, item, &prev_seqs))
            .collect();
        self.selected_process = prev_id
            .and_then(|id| self.processes.iter().position(|p| p.terminal_id == id))
            .unwrap_or(0);
        let next_tid = self
            .processes
            .get(self.selected_process)
            .map(|p| p.terminal_id.as_str());
        if self.log_terminal_id.is_some() && self.log_terminal_id.as_deref() != next_tid {
            self.reset_log_stream();
        }
        self.load_state = self.compute_load_state();
    }
}

struct RawLogSegment {
    start_offset: Option<u64>,
    end_offset: Option<u64>,
    bytes: Vec<u8>,
}

fn extract_raw_log_segments(segments: Option<&Vec<Value>>) -> Option<Vec<RawLogSegment>> {
    let arr = segments?;
    if arr.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(arr.len());
    for seg in arr {
        let byte_arr = seg.get("bytes").and_then(Value::as_array)?;
        let mut bytes = Vec::with_capacity(byte_arr.len());
        for val in byte_arr {
            let b = val.as_u64().and_then(|v| u8::try_from(v).ok())?;
            bytes.push(b);
        }
        out.push(RawLogSegment {
            start_offset: seg.get("start_offset").and_then(Value::as_u64),
            end_offset: seg.get("end_offset").and_then(Value::as_u64),
            bytes,
        });
    }
    Some(out)
}

fn decode_utf8_streaming(pending: &mut Vec<u8>, chunk: &[u8]) -> String {
    let mut buf = std::mem::take(pending);
    buf.extend_from_slice(chunk);
    let mut out = String::with_capacity(buf.len());
    let mut slice = buf.as_slice();
    while !slice.is_empty() {
        match std::str::from_utf8(slice) {
            Ok(valid) => {
                out.push_str(valid);
                break;
            }
            Err(err) => {
                let (valid_bytes, rest) = slice.split_at(err.valid_up_to());
                if let Ok(valid) = std::str::from_utf8(valid_bytes) {
                    out.push_str(valid);
                }
                if let Some(error_len) = err.error_len() {
                    out.push('\u{FFFD}');
                    slice = rest.get(error_len..).unwrap_or_default();
                } else {
                    pending.extend_from_slice(rest);
                    break;
                }
            }
        }
    }
    out
}

fn parse_terminal_process_entry(
    i: usize,
    item: &Value,
    prev_seqs: &std::collections::BTreeMap<String, u64>,
) -> TerminalProcessEntry {
    let run_uuid = item
        .get("process_run_uuid")
        .and_then(Value::as_str)
        .map_or_else(|| format!("proc-{i}"), sanitize_single_line);
    let terminal_id = item
        .get("terminal_id")
        .and_then(Value::as_str)
        .map_or_else(|| run_uuid.clone(), sanitize_single_line);
    let state = match (
        item.get("process_state").and_then(Value::as_str),
        item.get("terminal_state").and_then(Value::as_str),
    ) {
        (Some(p), Some(t)) => sanitize_single_line(&format!("{p}/{t}")),
        _ => item
            .get("state")
            .and_then(Value::as_str)
            .map_or_else(|| String::from("unknown"), sanitize_single_line),
    };
    let rev = item
        .get("control_revision")
        .or_else(|| item.get("revision"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let input_seq = item
        .get("next_input_seq")
        .and_then(Value::as_u64)
        .or_else(|| {
            item.get("input_seq")
                .and_then(Value::as_u64)
                .map(|s| s.saturating_add(1))
        })
        .or_else(|| prev_seqs.get(&terminal_id).copied())
        .unwrap_or(1);
    let fence = item
        .get("resource_fence")
        .or_else(|| item.get("fence"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    TerminalProcessEntry {
        terminal_id,
        process_run_uuid: run_uuid,
        project_id: item
            .get("project_id")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<ProjectId>().ok()),
        generation: item.get("generation").and_then(Value::as_u64).unwrap_or(1),
        state,
        last_observed_at_ms: item.get("last_observed_at_ms").and_then(Value::as_i64),
        lease_state: item
            .get("lease_state")
            .and_then(Value::as_str)
            .map_or_else(|| String::from("none"), sanitize_single_line),
        lease_id: item
            .get("lease_id")
            .and_then(Value::as_str)
            .map(sanitize_single_line),
        fence,
        worktree: item
            .get("worktree")
            .and_then(Value::as_str)
            .map_or_else(|| String::from("."), sanitize_single_line),
        revision: Revision::new(rev),
        input_seq,
    }
}

fn apply_confirmation_side_effect(state: &mut TuiState, tag: &str) {
    if tag == "reconcile_action"
        && let Some(target) = state
            .spaces
            .terminals
            .uncertain_actions
            .get_mut(state.spaces.terminals.selected_uncertain)
    {
        target.status = ReconciliationStatus::ReconcilingAwaitingReceipt;
    } else if tag == "send_terminal_input" {
        let drained = state.pty.drain_pending_input();
        if !drained.is_empty() {
            state.spaces.terminals.pending_sent_input = Some(drained);
        } else if state.spaces.terminals.pending_sent_input.is_none()
            && !state.spaces.terminals.terminal_input_draft.is_empty()
        {
            state.spaces.terminals.pending_sent_input = Some(
                state
                    .spaces
                    .terminals
                    .terminal_input_draft
                    .as_bytes()
                    .to_vec(),
            );
        }
    }
}

fn parse_approval_item(
    item: &Value,
    id: &str,
    proj: Option<ProjectId>,
    reason: &str,
    rev: Revision,
) -> ApprovalItem {
    ApprovalItem {
        action_id: sanitize_single_line(id),
        run_id: item
            .get("run_id")
            .and_then(Value::as_str)
            .map(sanitize_single_line),
        project_id: proj,
        scope_key: item
            .get("scope_key")
            .and_then(Value::as_str)
            .map_or_else(|| String::from("action externe"), sanitize_single_line),
        approval_scope: item
            .get("approval_scope")
            .and_then(Value::as_str)
            .map_or_else(|| String::from("external_dispatch"), sanitize_single_line),
        payload_digest: item
            .get("payload_digest")
            .or_else(|| item.get("payload_hash"))
            .and_then(Value::as_str)
            .map_or_else(String::new, sanitize_single_line),
        last_receipt_hash: item
            .get("last_receipt_hash")
            .and_then(Value::as_str)
            .map(sanitize_single_line),
        reason: sanitize_single_line(reason),
        consequence: String::from("Décision humaine AI-Guard requise"),
        outcome_label: String::from("en attente"),
        revision: rev,
    }
}

fn move_terminals_selection(term: &mut TerminalsState, down: bool) {
    match term.pane {
        TerminalsPane::ProcessesAndPty => {
            let prev = term.selected_process;
            move_index(&mut term.selected_process, term.processes.len(), down);
            if term.selected_process != prev {
                term.reset_log_stream();
            }
        }
        TerminalsPane::PaginatedLogs => {
            move_index(&mut term.log_scroll_line, term.log_lines.len(), down);
        }
        TerminalsPane::ReconciliationAndBackups => {
            if term.uncertain_actions.is_empty() {
                term.approval_focus = !term.approvals.is_empty();
                move_index(&mut term.selected_approval, term.approvals.len(), down);
            } else if term.approvals.is_empty() {
                term.approval_focus = false;
                move_index(
                    &mut term.selected_uncertain,
                    term.uncertain_actions.len(),
                    down,
                );
            } else if term.approval_focus {
                if !down && term.selected_approval == 0 {
                    term.approval_focus = false;
                    term.selected_uncertain = term.uncertain_actions.len().saturating_sub(1);
                } else {
                    move_index(&mut term.selected_approval, term.approvals.len(), down);
                }
            } else if down && term.selected_uncertain + 1 >= term.uncertain_actions.len() {
                term.approval_focus = true;
                term.selected_approval = 0;
            } else {
                move_index(
                    &mut term.selected_uncertain,
                    term.uncertain_actions.len(),
                    down,
                );
            }
        }
        TerminalsPane::TimelineAndCheckpoints => {}
    }
}

fn step_terminals_page_nav(term: &mut TerminalsState, code: KeyCode) {
    match term.pane {
        TerminalsPane::ProcessesAndPty => {
            let prev = term.selected_process;
            let _ = step_list_navigation(&mut term.selected_process, term.processes.len(), code);
            if term.selected_process != prev {
                term.reset_log_stream();
            }
        }
        TerminalsPane::PaginatedLogs => {
            let _ = step_list_navigation(&mut term.log_scroll_line, term.log_lines.len(), code);
        }
        TerminalsPane::ReconciliationAndBackups => {
            if term.approval_focus && !term.approvals.is_empty() {
                let _ =
                    step_list_navigation(&mut term.selected_approval, term.approvals.len(), code);
            } else if !term.uncertain_actions.is_empty() {
                let _ = step_list_navigation(
                    &mut term.selected_uncertain,
                    term.uncertain_actions.len(),
                    code,
                );
            } else if !term.approvals.is_empty() {
                term.approval_focus = true;
                let _ =
                    step_list_navigation(&mut term.selected_approval, term.approvals.len(), code);
            }
        }
        TerminalsPane::TimelineAndCheckpoints => {}
    }
}

pub(crate) fn cycle_selected_approval(state: &mut TuiState, forward: bool) {
    let term = &mut state.spaces.terminals;
    if term.approvals.is_empty() {
        state.status_line = String::from("Aucune approbation AI-Guard en attente");
        return;
    }
    term.approval_focus = true;
    let count = term.approvals.len();
    term.selected_approval = if forward {
        (term.selected_approval + 1) % count
    } else {
        (term.selected_approval + count - 1) % count
    };
    if let Some(a) = term.selected_approval_entry() {
        state.status_line = format!(
            "Approbation sélectionnée ({}/{}): {} · {}",
            term.selected_approval + 1,
            count,
            a.action_id,
            a.scope_key
        );
    }
}

fn refresh_terminals(state: &mut TuiState, transport: Transport<'_>) {
    let project_id = state.spaces.overview.selected_project;
    let sent = request_query(
        transport,
        OperationName::ListProcesses,
        project_id,
        Map::new(),
    );
    let _ = request_query(transport, OperationName::InspectRecovery, None, Map::new());
    if let Some(proc_entry) = state
        .spaces
        .terminals
        .processes
        .get(state.spaces.terminals.selected_process)
    {
        let mut log_payload = Map::new();
        log_payload.insert(
            String::from("terminal_id"),
            Value::String(proc_entry.terminal_id.clone()),
        );
        log_payload.insert(
            String::from("after_offset"),
            Value::from(state.spaces.terminals.log_byte_offset),
        );
        log_payload.insert(
            String::from("max_bytes"),
            Value::from(MAX_LOG_READ_BYTES as u64),
        );
        let _ = request_query(
            transport,
            OperationName::ReadTerminalLog,
            proc_entry.project_id.or(project_id),
            log_payload,
        );
    }
    refresh_timeline_events(state, transport);
    if sent {
        state.spaces.terminals.load_state = SpaceLoadState::Loading;
        state.status_line = String::from("Activity : lecture terminaux, logs et reprises...");
    } else {
        state.status_line = String::from("Transport indisponible : lecture Activity non émise");
    }
}

fn refresh_timeline_events(state: &mut TuiState, transport: Transport<'_>) {
    let project_id = state.spaces.overview.selected_project;
    let mut payload = Map::new();
    payload.insert(String::from("page_size"), Value::from(20u64));
    if let Some(proc_entry) = state
        .spaces
        .terminals
        .processes
        .get(state.spaces.terminals.selected_process)
        && let Ok(uuid) = proc_entry.process_run_uuid.parse::<Uuid>()
    {
        payload.insert(
            String::from("aggregate_id"),
            Value::String(uuid.to_string()),
        );
    } else if let Some((_, run_id, _)) = state.workflows.selected_run() {
        payload.insert(
            String::from("aggregate_id"),
            Value::String(run_id.to_string()),
        );
    }
    if request_query(transport, OperationName::SearchEvents, project_id, payload) {
        state.status_line =
            String::from("Activity : recherche événements causaux (SearchEvents)...");
    }
}

pub(crate) fn cycle_selected_backup(state: &mut TuiState) {
    let term = &mut state.spaces.terminals;
    if term.backup_entries.is_empty() {
        state.status_line =
            String::from("Aucune sauvegarde connue (GetBackupManifest / RequestBackup)");
        return;
    }
    term.selected_backup = (term.selected_backup + 1) % term.backup_entries.len();
    if let Some(b) = term.selected_backup_entry() {
        state.status_line = format!(
            "Sauvegarde sélectionnée : {} (validation: {} · lignée: {})",
            b.backup_id, b.validation_status, b.lineage_status
        );
    }
}

pub(crate) fn open_selected_approval_form(state: &mut TuiState) {
    if state.spaces.terminals.approvals.is_empty() {
        state.status_line = String::from("Aucune approbation AI-Guard en attente");
        return;
    }
    if let Some(drawer) =
        CommandFormState::open_operation(state, OperationName::ResolveActionApproval)
    {
        state.status_line = String::from(
            "Examiner approbation AI-Guard (Tab: champ · Espace: approve/deny · Ctrl+S: décider)",
        );
        state.command_drawer = Some(drawer);
    }
}

fn open_terminal_input_form(state: &mut TuiState) {
    if let Some(drawer) = CommandFormState::open_operation(state, OperationName::SendTerminalInput)
    {
        state.status_line = String::from(
            "Formulaire SendTerminalInput (Ctrl+S: envoyer · Esc: conserver brouillon)",
        );
        state.command_drawer = Some(drawer);
    }
}

fn attach_selected_pty(state: &mut TuiState) {
    let Some(proc_entry) = state
        .spaces
        .terminals
        .processes
        .get(state.spaces.terminals.selected_process)
        .cloned()
    else {
        state.status_line = String::from("Aucune session PTY sélectionnée");
        return;
    };
    let Some(lease_id) = proc_entry.lease_id else {
        state.status_line = format!(
            "Lecture seule sur {} : acquérir d'abord un lease ('b' AcquireTerminal)",
            proc_entry.process_run_uuid
        );
        return;
    };
    state.pty.attach(lease_id, proc_entry.fence);
    state.focus = FocusPane::Pty;
    state.mode = InputMode::PtyAttached;
    state.status_line = format!(
        "PTY attaché sur {} (Ctrl+] pour détacher · 'w' après détachement pour SendTerminalInput)",
        proc_entry.process_run_uuid
    );
}

fn queue_acquire_or_release_lease(state: &mut TuiState) {
    let Some(proc_entry) = state
        .spaces
        .terminals
        .processes
        .get(state.spaces.terminals.selected_process)
        .cloned()
    else {
        state.status_line = String::from("Aucun processus sélectionné pour lease PTY");
        return;
    };
    let project_id = proc_entry
        .project_id
        .or(state.spaces.overview.selected_project);
    let scope_revision = project_id
        .and_then(|pid| {
            state
                .spaces
                .overview
                .projects
                .iter()
                .find(|p| p.project_id == pid)
                .map(|p| p.revision)
        })
        .unwrap_or(state.draft_base_revision);
    let aggregate_id = resolve_aggregate_id(Some(&proc_entry.terminal_id), project_id);

    let (op, payload, consequence) = if let Some(lease_id) = proc_entry.lease_id {
        let mut map = Map::new();
        map.insert(
            String::from("terminal_id"),
            Value::String(proc_entry.terminal_id.clone()),
        );
        map.insert(
            String::from("process_run_uuid"),
            Value::String(proc_entry.process_run_uuid.clone()),
        );
        map.insert(String::from("lease_id"), Value::String(lease_id));
        map.insert(String::from("fence"), Value::from(proc_entry.fence.max(1)));
        (
            OperationName::ReleaseTerminal,
            map,
            "Libérer le contrôle exclusif sans arrêter le processus backend",
        )
    } else {
        let mut map = Map::new();
        map.insert(
            String::from("terminal_id"),
            Value::String(proc_entry.terminal_id.clone()),
        );
        map.insert(
            String::from("process_run_uuid"),
            Value::String(proc_entry.process_run_uuid.clone()),
        );
        map.insert(
            String::from("scope_revision"),
            Value::from(scope_revision.as_u64()),
        );
        map.insert(
            String::from("control_mode"),
            Value::String(String::from("exclusive")),
        );
        (
            OperationName::AcquireTerminal,
            map,
            "Demander un lease exclusif sous fence sur ce terminal enregistré",
        )
    };
    let confirm = PendingConfirmation::new(
        op,
        proc_entry.terminal_id,
        consequence,
        project_id,
        aggregate_id,
        proc_entry.revision,
        payload,
    );
    state.status_line = confirm.banner_line();
    state.spaces.terminals.pending_confirm = Some(confirm);
}

fn queue_resize_terminal(state: &mut TuiState) {
    let Some(proc_entry) = state
        .spaces
        .terminals
        .processes
        .get(state.spaces.terminals.selected_process)
        .cloned()
    else {
        state.status_line = String::from("Aucun processus sélectionné pour ResizeTerminal");
        return;
    };
    let Some(lease_id) = proc_entry.lease_id else {
        state.status_line = String::from("ResizeTerminal exige un lease détenu ('b' d'abord)");
        return;
    };
    let project_id = proc_entry
        .project_id
        .or(state.spaces.overview.selected_project);
    let aggregate_id = resolve_aggregate_id(Some(&proc_entry.terminal_id), project_id);
    let mut payload = Map::new();
    payload.insert(
        String::from("terminal_id"),
        Value::String(proc_entry.terminal_id.clone()),
    );
    payload.insert(
        String::from("process_run_uuid"),
        Value::String(proc_entry.process_run_uuid),
    );
    payload.insert(String::from("lease_id"), Value::String(lease_id));
    payload.insert(String::from("fence"), Value::from(proc_entry.fence.max(1)));
    payload.insert(String::from("rows"), Value::from(24u64));
    payload.insert(String::from("cols"), Value::from(100u64));

    let confirm = PendingConfirmation::new(
        OperationName::ResizeTerminal,
        format!("{} (24x100)", proc_entry.terminal_id),
        "Redimensionner le PTY distant sous lease et fence détenus",
        project_id,
        aggregate_id,
        proc_entry.revision,
        payload,
    );
    state.status_line = confirm.banner_line();
    state.spaces.terminals.pending_confirm = Some(confirm);
}

fn queue_send_pty_input(state: &mut TuiState) {
    let pty_pending = state.pty.peek_pending_input();
    let bytes = if !pty_pending.is_empty() {
        pty_pending.to_vec()
    } else if !state.spaces.terminals.terminal_input_draft.is_empty() {
        state
            .spaces
            .terminals
            .terminal_input_draft
            .as_bytes()
            .to_vec()
    } else {
        state.status_line =
            String::from("Aucune frappe en attente pour SendTerminalInput ('a' puis saisie)");
        return;
    };
    state.spaces.terminals.terminal_input_draft = String::from_utf8_lossy(&bytes).into_owned();
    let Some(proc_entry) = state
        .spaces
        .terminals
        .processes
        .get(state.spaces.terminals.selected_process)
        .cloned()
    else {
        state.status_line =
            String::from("Aucun terminal sélectionné pour SendTerminalInput (saisie conservée)");
        return;
    };
    let Some(lease_id) = proc_entry.lease_id else {
        state.status_line = String::from(
            "SendTerminalInput exige un lease détenu ('b' d'abord — saisie conservée)",
        );
        return;
    };
    let project_id = proc_entry
        .project_id
        .or(state.spaces.overview.selected_project);
    let aggregate_id = resolve_aggregate_id(Some(&proc_entry.terminal_id), project_id);
    let byte_len = bytes.len();
    state.spaces.terminals.pending_sent_input = Some(bytes.clone());
    let mut payload = Map::new();
    payload.insert(
        String::from("terminal_id"),
        Value::String(proc_entry.terminal_id.clone()),
    );
    payload.insert(
        String::from("process_run_uuid"),
        Value::String(proc_entry.process_run_uuid),
    );
    payload.insert(String::from("lease_id"), Value::String(lease_id));
    payload.insert(String::from("fence"), Value::from(proc_entry.fence.max(1)));
    payload.insert(
        String::from("input_seq"),
        Value::from(proc_entry.input_seq.max(1)),
    );
    payload.insert(String::from("payload_bytes"), Value::from(bytes));

    let confirm = PendingConfirmation::new(
        OperationName::SendTerminalInput,
        format!("{} ({byte_len} octets)", proc_entry.terminal_id),
        "Envoyer l'entrée PTY mise en file sous lease et fence (aucun retry auto)",
        project_id,
        aggregate_id,
        proc_entry.revision,
        payload,
    )
    .with_tag("send_terminal_input");
    state.status_line = confirm.banner_line();
    state.spaces.terminals.pending_confirm = Some(confirm);
}

fn queue_reconcile_action(state: &mut TuiState, transport: Transport<'_>) {
    let Some(entry) = state
        .spaces
        .terminals
        .uncertain_actions
        .get(state.spaces.terminals.selected_uncertain)
        .cloned()
    else {
        state.status_line = String::from("Aucune action OutcomeUnknown à réconcilier");
        return;
    };
    if entry.status == ReconciliationStatus::ReconcilingAwaitingReceipt {
        state.status_line = format!(
            "Réconciliation déjà en attente pour {} (aucun retry aveugle)",
            entry.action_id
        );
        return;
    }
    if let UncertainEntryKind::CommandReceipt(cmd_id) = entry.kind {
        let mut payload = Map::new();
        payload.insert(
            String::from("command_id"),
            Value::String(cmd_id.to_string()),
        );
        let project_id = entry.project_id.or(state.spaces.overview.selected_project);
        if request_query(
            transport,
            OperationName::GetCommandReceipt,
            project_id,
            payload,
        ) {
            if let Some(target) = state
                .spaces
                .terminals
                .uncertain_actions
                .get_mut(state.spaces.terminals.selected_uncertain)
            {
                target.status = ReconciliationStatus::ReconcilingAwaitingReceipt;
            }
            state.status_line = format!(
                "Vérification du reçu via GetCommandReceipt pour {cmd_id} (aucun retry aveugle)",
            );
        } else {
            state.status_line = String::from(
                "Transport indisponible : GetCommandReceipt non émis (aucun retry aveugle)",
            );
        }
        return;
    }
    let mut payload = Map::new();
    payload.insert(
        String::from("action_id"),
        Value::String(entry.action_id.clone()),
    );
    payload.insert(
        String::from("outcome"),
        Value::String(String::from("observation_unavailable")),
    );
    payload.insert(
        String::from("reason"),
        Value::String(String::from("Réconciliation explicite demandée via TUI")),
    );
    let project_id = entry.project_id.or(state.spaces.overview.selected_project);
    let aggregate_id = entry
        .aggregate_id
        .unwrap_or_else(|| resolve_aggregate_id(Some(&entry.action_id), project_id));
    let confirm = PendingConfirmation::new(
        OperationName::ReconcileAction,
        entry.action_id,
        "Soumettre une réconciliation factuelle sans jamais réessayer l'effet incertain",
        project_id,
        aggregate_id,
        entry.revision,
        payload,
    )
    .with_tag("reconcile_action");
    state.status_line = confirm.banner_line();
    state.spaces.terminals.pending_confirm = Some(confirm);
}

fn queue_resolve_action_outcome(state: &mut TuiState) {
    let Some(entry) = state
        .spaces
        .terminals
        .uncertain_actions
        .get(state.spaces.terminals.selected_uncertain)
        .cloned()
    else {
        state.status_line = String::from("Aucune action OutcomeUnknown pour ResolveActionOutcome");
        return;
    };
    if matches!(entry.kind, UncertainEntryKind::CommandReceipt(_)) {
        state.status_line = format!(
            "Commande {} sans action courtier : vérifier le reçu via 'c' (GetCommandReceipt) ou 'r' (InspectRecovery)",
            entry.action_id
        );
        return;
    }
    let mut payload = Map::new();
    payload.insert(
        String::from("action_id"),
        Value::String(entry.action_id.clone()),
    );
    payload.insert(
        String::from("disposition"),
        Value::String(String::from("abandon")),
    );
    payload.insert(
        String::from("reason"),
        Value::String(String::from("Décision humaine explicite TUI (abandon sûr)")),
    );
    payload.insert(String::from("evidence_ref"), Value::Null);
    let project_id = entry.project_id.or(state.spaces.overview.selected_project);
    let aggregate_id = entry
        .aggregate_id
        .unwrap_or_else(|| resolve_aggregate_id(Some(&entry.action_id), project_id));
    let confirm = PendingConfirmation::new(
        OperationName::ResolveActionOutcome,
        entry.action_id,
        "Enregistrer disposition humaine explicite (l'action reste outcome_unknown)",
        project_id,
        aggregate_id,
        entry.revision,
        payload,
    )
    .with_tag("resolve_action");
    state.status_line = confirm.banner_line();
    state.spaces.terminals.pending_confirm = Some(confirm);
}

fn queue_reconcile_process(state: &mut TuiState) {
    let Some(proc_entry) = state
        .spaces
        .terminals
        .processes
        .get(state.spaces.terminals.selected_process)
        .cloned()
    else {
        state.status_line = String::from("Aucun terminal sélectionné pour ReconcileProcess");
        return;
    };
    let Some((action_id, dispatch_id)) = state
        .spaces
        .terminals
        .uncertain_actions
        .get(state.spaces.terminals.selected_uncertain)
        .filter(|u| u.kind == UncertainEntryKind::BrokerAction)
        .and_then(|u| {
            u.last_dispatch_id
                .as_ref()
                .map(|d| (u.action_id.clone(), d.clone()))
        })
    else {
        state.status_line = String::from(
            "ReconcileProcess requiert un source_action_id et source_dispatch_id issus d'InspectRecovery",
        );
        return;
    };
    let project_id = proc_entry
        .project_id
        .or(state.spaces.overview.selected_project);
    let aggregate_id = resolve_aggregate_id(Some(&proc_entry.terminal_id), project_id);
    let mut payload = Map::new();
    payload.insert(
        String::from("kind"),
        Value::String(String::from("attest_terminal_release")),
    );
    payload.insert(
        String::from("terminal_id"),
        Value::String(proc_entry.terminal_id.clone()),
    );
    payload.insert(
        String::from("process_run_uuid"),
        Value::String(proc_entry.process_run_uuid),
    );
    payload.insert(String::from("source_action_id"), Value::String(action_id));
    payload.insert(
        String::from("source_dispatch_id"),
        Value::String(dispatch_id),
    );

    let confirm = PendingConfirmation::new(
        OperationName::ReconcileProcess,
        proc_entry.terminal_id,
        "Attester une libération historique de terminal observée",
        project_id,
        aggregate_id,
        proc_entry.revision,
        payload,
    );
    state.status_line = confirm.banner_line();
    state.spaces.terminals.pending_confirm = Some(confirm);
}

fn handle_terminals_nav_key(term: &mut TerminalsState, code: KeyCode) -> bool {
    match code {
        KeyCode::Right | KeyCode::Char('l') | KeyCode::Tab => {
            term.pane = term.pane.next();
            true
        }
        KeyCode::Left | KeyCode::Char('h') | KeyCode::BackTab => {
            term.pane = term.pane.prev();
            true
        }
        KeyCode::Down | KeyCode::Char('j') => {
            move_terminals_selection(term, true);
            true
        }
        KeyCode::Up | KeyCode::Char('k') => {
            move_terminals_selection(term, false);
            true
        }
        KeyCode::Home | KeyCode::End | KeyCode::PageUp | KeyCode::PageDown => {
            step_terminals_page_nav(term, code);
            true
        }
        _ => false,
    }
}

fn handle_terminals_action_key(
    state: &mut TuiState,
    code: KeyCode,
    transport: Transport<'_>,
) -> KeyFlow {
    match code {
        KeyCode::Char('r') => refresh_terminals(state, transport),
        KeyCode::Char('t') => refresh_timeline_events(state, transport),
        KeyCode::Char('B') => cycle_selected_backup(state),
        KeyCode::Char('A') => open_selected_approval_form(state),
        KeyCode::Char('{') => cycle_selected_approval(state, false),
        KeyCode::Char('}') => cycle_selected_approval(state, true),
        KeyCode::Char('I') => open_terminal_input_form(state),
        KeyCode::Char('c') => queue_reconcile_action(state, transport),
        KeyCode::Char('o') => queue_resolve_action_outcome(state),
        KeyCode::Char('p') => queue_reconcile_process(state),
        KeyCode::Char('b') => queue_acquire_or_release_lease(state),
        KeyCode::Char('z') => queue_resize_terminal(state),
        KeyCode::Char('w') => queue_send_pty_input(state),
        KeyCode::Char('a') => attach_selected_pty(state),
        _ => return KeyFlow::Unhandled,
    }
    KeyFlow::Handled
}

fn process_state_label(state: &str) -> &str {
    match state {
        "running" | "live" => "En cours",
        "exited" => "Terminé",
        "stopped" => "Arrêté",
        "prepared" => "Préparé",
        "suspect" => "Identité à vérifier",
        "lost" => "Processus perdu",
        "identity_mismatch" => "Identité incompatible",
        "unknown" => "État inconnu",
        other => other,
    }
}

fn format_observation_utc(timestamp_ms: i64) -> String {
    const DAY_MS: i64 = 86_400_000;
    // Conversion grégorienne de Howard Hinnant, par cycles de 400 ans débutant en mars.
    let days = timestamp_ms.div_euclid(DAY_MS) + 719_468;
    let era = days.div_euclid(146_097);
    let day_in_era = days.rem_euclid(146_097);
    let year_in_era =
        (day_in_era - day_in_era / 1_460 + day_in_era / 36_524 - day_in_era / 146_096) / 365;
    let day_in_year = day_in_era - (365 * year_in_era + year_in_era / 4 - year_in_era / 100);
    let month_from_march = (5 * day_in_year + 2) / 153;
    let day = day_in_year - (153 * month_from_march + 2) / 5 + 1;
    let month = (month_from_march + 2) % 12 + 1;
    let year = 400 * era + year_in_era + i64::from(month <= 2);
    let ms_in_day = timestamp_ms.rem_euclid(DAY_MS);
    let hour = ms_in_day / 3_600_000;
    let minute = ms_in_day / 60_000 % 60;
    let second = ms_in_day / 1_000 % 60;
    let ms = ms_in_day % 1_000;
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}.{ms:03} UTC")
}

fn process_observation_lines(term: &TerminalsState, ascii: bool) -> Option<Vec<Line<'static>>> {
    let process = term.processes.get(term.selected_process)?;
    let selected = ascii_fold_opt(ascii, "Processus sélectionné");
    let status = ascii_fold_opt(ascii, "Dernier état observé");
    let state = ascii_fold_opt(ascii, process_state_label(&process.state));
    let observed_at = process.last_observed_at_ms.map_or_else(
        || ascii_fold_opt(ascii, "Heure d’observation inconnue"),
        |at| {
            let observed = ascii_fold_opt(ascii, "Observé le");
            format!("{observed} {}", format_observation_utc(at))
        },
    );
    Some(vec![
        Line::from(format!("{selected} : {}", process.terminal_id)),
        Line::from(format!("{status} : {state}")),
        Line::from(observed_at),
    ])
}

/// Dessine l'espace `Activity / Terminals` (`120x40` multi-panneaux, `80x24` compact).
pub(crate) fn draw(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let Some((hdr, body, hints)) = split_space_frame(area) else {
        return;
    };
    let term = &state.spaces.terminals;
    let caps = &state.capabilities;

    draw_space_header_bar(
        frame,
        hdr,
        "Activity",
        "Terminaux PTY, Logs paginés & Réconciliation OutcomeUnknown",
        &term.load_state,
        caps,
    );

    let body = if state.mode != InputMode::PtyAttached
        && (area.width >= 100 || term.pane == TerminalsPane::ProcessesAndPty)
        && body.height >= 8
        && let Some(lines) = process_observation_lines(term, caps.ascii_only)
    {
        let [observation, rest] =
            Layout::vertical([Constraint::Length(5), Constraint::Min(3)]).areas(body);
        draw_text_panel(
            frame,
            observation,
            " Observation du processus ",
            lines,
            false,
            caps,
        );
        rest
    } else {
        body
    };

    let proc_rows: Vec<String> = term
        .processes
        .iter()
        .map(|p| {
            let lease = p.lease_id.as_deref().unwrap_or(p.lease_state.as_str());
            let gen_lbl = ascii_fold_opt(caps.ascii_only, "gén");
            let state = ascii_fold_opt(caps.ascii_only, process_state_label(&p.state));
            format!(
                "{} ({gen_lbl} {}) [{state}] lease={lease} rev={}",
                p.terminal_id,
                p.generation,
                p.revision.as_u64()
            )
        })
        .collect();
    let log_view = paginated_log_lines(term, caps.ascii_only);
    let rec_lines = reconciliation_lines(term, caps.ascii_only);

    if area.width >= 100 {
        draw_wide(frame, body, state, &proc_rows, log_view, rec_lines);
    } else {
        draw_narrow(frame, body, state, &proc_rows, log_view, rec_lines);
    }

    draw_hints_bar(
        frame,
        hints,
        "h/l/Tab: panneau · b: Lease · a/w/I: PTY/Saisie · A: Approuver · B: Backup · c/o: Réconcilier · r/t: Maj",
        caps,
    );
}

fn paginated_log_lines(term: &TerminalsState, ascii: bool) -> Vec<Line<'static>> {
    if term.log_lines.is_empty() {
        return vec![Line::from(ascii_fold_opt(
            ascii,
            "Aucun journal PTY chargé (séquences ANSI neutralisées).",
        ))];
    }
    term.log_lines
        .iter()
        .skip(term.log_scroll_line)
        .take(25)
        .map(|l| Line::from(sanitize_single_line(l)))
        .collect()
}

struct PtyPanelWidget<'a> {
    panel: &'a PtyPanel,
    ascii_only: bool,
    no_color: bool,
}

impl Widget for PtyPanelWidget<'_> {
    fn render(self, area: Rect, buf: &mut ratatui::buffer::Buffer) {
        self.panel
            .render_into(area, buf, self.ascii_only, self.no_color);
    }
}

fn draw_wide(
    frame: &mut Frame<'_>,
    body: Rect,
    state: &TuiState,
    proc_rows: &[String],
    log_view: Vec<Line<'static>>,
    rec_lines: Vec<Line<'static>>,
) {
    let term = &state.spaces.terminals;
    let caps = &state.capabilities;
    let (left, center, right) =
        split_wide_columns(body, state.inspector_open, (34, 34, 32), (48, 52));
    if let Some(area) = left {
        draw_selectable_list(
            frame,
            area,
            &SelectableList {
                title: " Pool Terminaux & Processus ",
                rows: proc_rows,
                selected: term.selected_process,
                focused: term.pane == TerminalsPane::ProcessesAndPty,
                empty_label: "Aucun processus terminal actif",
            },
            caps,
        );
    }
    if let Some(area) = center {
        if state.mode == InputMode::PtyAttached {
            frame.render_widget(
                PtyPanelWidget {
                    panel: &state.pty,
                    ascii_only: caps.ascii_only,
                    no_color: caps.no_color,
                },
                area,
            );
        } else {
            draw_text_panel(
                frame,
                area,
                &format!(
                    " Logs paginés (ligne {}, lignes en mémoire {}, {} o) ",
                    term.log_scroll_line, term.log_total, term.log_byte_offset
                ),
                log_view,
                term.pane == TerminalsPane::PaginatedLogs,
                caps,
            );
        }
    }
    if let Some(area) = right {
        let stacked = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(40), Constraint::Percentage(60)])
            .split(area);
        if let Some(top) = stacked.first().copied() {
            draw_text_panel(
                frame,
                top,
                " Timeline & Checkpoints ",
                checkpoint_lines(term, caps.ascii_only),
                term.pane == TerminalsPane::TimelineAndCheckpoints,
                caps,
            );
        }
        if let Some(bottom) = stacked.get(1).copied() {
            draw_text_panel(
                frame,
                bottom,
                " Réconciliation OutcomeUnknown & Sauvegardes ",
                rec_lines,
                term.pane == TerminalsPane::ReconciliationAndBackups,
                caps,
            );
        }
    }
}

fn draw_narrow(
    frame: &mut Frame<'_>,
    body: Rect,
    state: &TuiState,
    proc_rows: &[String],
    log_view: Vec<Line<'static>>,
    rec_lines: Vec<Line<'static>>,
) {
    let term = &state.spaces.terminals;
    let caps = &state.capabilities;
    if state.mode == InputMode::PtyAttached {
        frame.render_widget(
            PtyPanelWidget {
                panel: &state.pty,
                ascii_only: caps.ascii_only,
                no_color: caps.no_color,
            },
            body,
        );
        return;
    }
    match term.pane {
        TerminalsPane::ProcessesAndPty => draw_selectable_list(
            frame,
            body,
            &SelectableList {
                title: " Pool Terminaux & Processus ",
                rows: proc_rows,
                selected: term.selected_process,
                focused: true,
                empty_label: "Aucun processus terminal actif",
            },
            caps,
        ),
        TerminalsPane::PaginatedLogs => draw_text_panel(
            frame,
            body,
            " Logs paginés (ANSI neutralisé) ",
            log_view,
            true,
            caps,
        ),
        TerminalsPane::TimelineAndCheckpoints => draw_text_panel(
            frame,
            body,
            " Timeline & Checkpoints ",
            checkpoint_lines(term, caps.ascii_only),
            true,
            caps,
        ),
        TerminalsPane::ReconciliationAndBackups => draw_text_panel(
            frame,
            body,
            " Réconciliation OutcomeUnknown & Sauvegardes ",
            rec_lines,
            true,
            caps,
        ),
    }
}

/// Formate les approbations humaines en attente de façon lisible (`S-02`).
pub(crate) fn approval_lines(
    approvals: &[ApprovalItem],
    selected: usize,
    ascii: bool,
) -> Vec<Line<'static>> {
    if approvals.is_empty() {
        return Vec::new();
    }
    let sep = if ascii { "|" } else { "·" };
    let portee_lbl = ascii_fold_opt(ascii, "Portée");
    let cons_lbl = ascii_fold_opt(ascii, "Conséquence");
    let mut lines = vec![Line::from(format!(
        "Approbations Guard ({}, 'A': voir) :",
        approvals.len()
    ))];
    for (idx, item) in approvals.iter().enumerate() {
        let mark = if idx == selected { "> " } else { "  " };
        let proof_short: String = item
            .last_receipt_hash
            .as_deref()
            .unwrap_or(&item.payload_digest)
            .chars()
            .take(18)
            .collect();
        lines.push(Line::from(format!(
            "{mark}Action ({} {sep} rev {}):",
            item.outcome_label,
            item.revision.as_u64()
        )));
        lines.push(Line::from(item.action_id.clone()));
        lines.push(Line::from(format!("Cible : {}", item.scope_key)));
        lines.push(Line::from(format!(
            "{portee_lbl} : {}",
            item.approval_scope
        )));
        lines.push(Line::from(format!("Raison : {}", item.reason)));
        lines.push(Line::from(format!(
            "{cons_lbl} : {}",
            ascii_fold_opt(ascii, &item.consequence)
        )));
        lines.push(Line::from(format!("Preuve : {proof_short}...")));
    }
    lines
}

fn checkpoint_lines(term: &TerminalsState, ascii: bool) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let obs = term
        .last_observation
        .as_deref()
        .unwrap_or("aucune observation lue");
    let unknown_cost = ascii_fold_opt(ascii, "Coût inconnu");
    let cost = term.cost_summary.as_deref().unwrap_or(&unknown_cost);
    let last_obs_lbl = ascii_fold_opt(ascii, "Dernière observation");
    let cost_lbl = ascii_fold_opt(ascii, "Coût");
    lines.push(Line::from(format!("{last_obs_lbl} : {obs}")));
    lines.push(Line::from(format!("{cost_lbl} : {cost}")));
    if !term.timeline_events.is_empty() {
        let ev_lbl = ascii_fold_opt(ascii, "Événements SearchEvents");
        lines.push(Line::from(format!(
            "{ev_lbl} ({}) :",
            term.timeline_events.len()
        )));
        for ev in term.timeline_events.iter().take(6) {
            let suffix = if ev.summary.is_empty() {
                String::new()
            } else {
                format!(" - {}", ev.summary)
            };
            lines.push(Line::from(format!(
                "  #{} {}{suffix}",
                ev.sequence, ev.event_type
            )));
        }
    }
    if term.checkpoints.is_empty()
        && term.recovery_notes.is_empty()
        && term.timeline_events.is_empty()
    {
        lines.push(Line::from(ascii_fold_opt(
            ascii,
            "Aucun checkpoint supervisé en attente ('t': SearchEvents)",
        )));
    }
    for c in &term.checkpoints {
        lines.push(Line::from(format!(
            "Checkpoint : {}",
            sanitize_single_line(c)
        )));
    }
    for note in &term.recovery_notes {
        lines.push(Line::from(format!(
            "Reprise : {}",
            ascii_fold_opt(ascii, note)
        )));
    }
    lines
}

fn reconciliation_lines(term: &TerminalsState, ascii: bool) -> Vec<Line<'static>> {
    let zero_lbl = ascii_fold_opt(ascii, "(zéro retry auto)");
    let dash = if ascii { "--" } else { "—" };
    let sep = if ascii { "|" } else { "·" };
    let mut lines = vec![Line::from(format!(
        "Actions OutcomeUnknown : {} {zero_lbl}",
        term.uncertain_actions.len()
    ))];
    for (idx, item) in term.uncertain_actions.iter().enumerate() {
        let mark = if idx == term.selected_uncertain {
            "> "
        } else {
            "  "
        };
        let status_lbl = match &item.status {
            ReconciliationStatus::OutcomeUnknown => "[ISSUE INCONNUE]",
            ReconciliationStatus::ReconcilingAwaitingReceipt => "[ATTENTE RECONCILIATION]",
            ReconciliationStatus::Resolved(res) => res.as_str(),
        };
        lines.push(Line::from(format!(
            "{mark}{} {status_lbl} (rev {}) {dash} {} ({})",
            item.action_id,
            item.revision.as_u64(),
            item.description,
            item.reason
        )));
    }
    if let Some(b) = term.selected_backup_entry() {
        lines.push(Line::from(ascii_fold_opt(
            ascii,
            "Sauvegarde sélectionnée ('B': changer) :",
        )));
        lines.push(Line::from(b.backup_id.clone()));
        let val_lbl = if b.validation_status == "non validée" {
            ascii_fold_opt(ascii, "non validée")
        } else {
            b.validation_status.clone()
        };
        let lin_lbl = ascii_fold_opt(ascii, "lignée");
        lines.push(Line::from(format!(
            "validation: {val_lbl} {sep} {lin_lbl}: {}",
            b.lineage_status
        )));
    } else {
        lines.push(Line::from(format!(
            "Sauvegardes disponibles : {}",
            term.backups.len()
        )));
    }
    lines.extend(approval_lines(
        &term.approvals,
        term.selected_approval,
        ascii,
    ));
    if !term.terminal_input_draft.is_empty() {
        let kept_lbl = ascii_fold_opt(ascii, "Saisie terminal conservée");
        lines.push(Line::from(format!(
            "{kept_lbl} : {}",
            sanitize_single_line(&term.terminal_input_draft)
        )));
    }
    if let Some(confirm) = &term.pending_confirm {
        lines.push(Line::from(confirm.banner_line_for(ascii)));
    }
    if let Some(tracked) = &term.tracked_command {
        lines.push(Line::from(tracked.status_line_for(ascii)));
    }
    lines
}

/// Lignes de `Activity / Terminals` en mode lecture linéaire accessible.
pub(crate) fn linear_lines(state: &TuiState) -> Vec<Line<'static>> {
    let term = &state.spaces.terminals;
    let ascii = state.capabilities.ascii_only;
    let etat_lbl = ascii_fold_opt(ascii, "État Activity/Terminals");
    let gen_lbl = ascii_fold_opt(ascii, "gén");
    let mut lines = vec![
        Line::from(format!(
            "{etat_lbl} : {}",
            term.load_state.summary_for(ascii)
        )),
        Line::from(format!("Processus PTY : {}", term.processes.len())),
    ];
    if let Some(observation) = process_observation_lines(term, ascii) {
        lines.extend(observation);
    }
    for (idx, p) in term.processes.iter().enumerate() {
        let mark = if idx == term.selected_process {
            "> "
        } else {
            "  "
        };
        let state = ascii_fold_opt(ascii, process_state_label(&p.state));
        lines.push(Line::from(format!(
            "{mark}{} ({gen_lbl} {}) [{state}] rev={}",
            p.terminal_id,
            p.generation,
            p.revision.as_u64()
        )));
    }
    let mem_lbl = ascii_fold_opt(ascii, "lignes en mémoire");
    lines.push(Line::from(format!(
        "Extrait logs (ligne {}, {mem_lbl} {}, {} o) :",
        term.log_scroll_line, term.log_total, term.log_byte_offset
    )));
    for l in term.log_lines.iter().skip(term.log_scroll_line).take(8) {
        lines.push(Line::from(format!("  | {}", sanitize_single_line(l))));
    }
    lines.extend(checkpoint_lines(term, ascii).into_iter().take(6));
    lines.extend(reconciliation_lines(term, ascii));
    lines
}

#[cfg(test)]
mod observation_tests {
    use super::*;
    use crate::{BackendCommand, Space, TerminalCapabilities, render_once};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use serde_json::json;

    fn terminal_fixture() -> TuiState {
        let mut state = TuiState::new(TerminalCapabilities::default());
        state.active_space = Space::Activity;
        let _ = state.spaces.terminals.project_query(
            OperationName::ListProcesses,
            &json!({
                "items": [
                    {"terminal_id":"pty-live", "state":"live", "last_observed_at_ms":1_709_210_096_789_i64},
                    {"terminal_id":"pty-exited", "state":"exited"},
                    {"terminal_id":"pty-future", "state":"unrecognized_state", "last_observed_at_ms":0},
                ]
            }),
        );
        state
    }

    fn terminal_screen(state: &mut TuiState, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        render_once(&mut terminal, state).unwrap();
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect()
    }

    #[test]
    fn t_v2_tui_process_observed_state_and_utc_time() {
        let mut state = terminal_fixture();
        for (width, height, linear) in [(80, 24, false), (120, 40, false), (80, 24, true)] {
            state.capabilities.linear_reader_mode = linear;
            let screen = terminal_screen(&mut state, width, height);
            assert!(
                screen.contains("Dernier état observé : En cours"),
                "{screen}"
            );
            assert!(
                screen.contains("Observé le 2024-02-29 12:34:56.789 UTC"),
                "{screen}"
            );
        }
    }

    #[test]
    fn t_v2_tui_process_observation_missing_and_unknown_state() {
        let mut state = terminal_fixture();
        state.spaces.terminals.selected_process = 1;
        for linear in [false, true] {
            state.capabilities.linear_reader_mode = linear;
            let screen = terminal_screen(&mut state, 80, 24);
            assert!(
                screen.contains("Dernier état observé : Terminé"),
                "{screen}"
            );
            assert!(screen.contains("Heure d’observation inconnue"), "{screen}");
            assert!(!screen.contains("12:34:56.789"), "{screen}");
        }
        state.spaces.terminals.selected_process = 2;
        state.capabilities.ascii_only = true;
        let screen = terminal_screen(&mut state, 80, 24);
        assert!(
            screen.contains("Dernier etat observe : unrecognized_state"),
            "{screen}"
        );
        assert!(
            screen.contains("Observe le 1970-01-01 00:00:00.000 UTC"),
            "{screen}"
        );
    }

    #[test]
    fn bug_p1_9_log_scroll_decoupled_from_byte_offset_and_incremental_append() {
        let mut state = TuiState::new(TerminalCapabilities::default());
        state.active_space = Space::Activity;
        let _ = state.spaces.terminals.project_query(
            OperationName::ListProcesses,
            &json!({
                "items": [
                    {"terminal_id": "pty-1", "state": "live"},
                    {"terminal_id": "pty-2", "state": "live"}
                ]
            }),
        );

        let _ = state.spaces.terminals.project_query(
            OperationName::ReadTerminalLog,
            &json!({
                "terminal_id": "pty-1",
                "text": "ligne 1\nligne 2\nligne 3\n",
                "durable_log_seq": 1,
                "log": {
                    "segments": [{"start_offset": 0, "end_offset": 24}],
                    "volatile_head_offset": 24
                }
            }),
        );
        assert_eq!(state.spaces.terminals.log_byte_offset, 24);
        assert_eq!(state.spaces.terminals.log_scroll_line, 0);
        assert_eq!(
            state.spaces.terminals.log_lines,
            vec!["ligne 1", "ligne 2", "ligne 3"]
        );

        state.spaces.terminals.pane = TerminalsPane::PaginatedLogs;
        move_terminals_selection(&mut state.spaces.terminals, true);
        move_terminals_selection(&mut state.spaces.terminals, true);
        assert_eq!(state.spaces.terminals.log_scroll_line, 2);
        assert_eq!(state.spaces.terminals.log_byte_offset, 24);

        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        refresh_terminals(&mut state, Some(&tx));
        let cmds: Vec<BackendCommand> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(
            cmds.iter().any(|cmd| matches!(
                cmd,
                BackendCommand::Query { operation: OperationName::ReadTerminalLog, payload, .. }
                if payload.get("after_offset").and_then(Value::as_u64) == Some(24)
            )),
            "after_offset doit utiliser log_byte_offset=24, jamais log_scroll_line=2 : {cmds:?}"
        );

        let _ = state.spaces.terminals.project_query(
            OperationName::ReadTerminalLog,
            &json!({
                "terminal_id": "pty-1",
                "text": "",
                "durable_log_seq": 1,
                "log": { "segments": [], "volatile_head_offset": 24 }
            }),
        );
        assert_eq!(
            state.spaces.terminals.log_lines,
            vec!["ligne 1", "ligne 2", "ligne 3"]
        );

        let _ = state.spaces.terminals.project_query(
            OperationName::ReadTerminalLog,
            &json!({
                "terminal_id": "pty-1",
                "text": "ligne 4\n",
                "durable_log_seq": 1,
                "log": {
                    "segments": [{"start_offset": 24, "end_offset": 32}],
                    "volatile_head_offset": 32
                }
            }),
        );
        assert_eq!(
            state.spaces.terminals.log_lines,
            vec!["ligne 1", "ligne 2", "ligne 3", "ligne 4"]
        );
        assert_eq!(state.spaces.terminals.log_byte_offset, 32);

        state.spaces.terminals.pane = TerminalsPane::ProcessesAndPty;
        move_terminals_selection(&mut state.spaces.terminals, true);
        assert_eq!(state.spaces.terminals.selected_process, 1);
        assert_eq!(state.spaces.terminals.log_byte_offset, 0);
        assert_eq!(state.spaces.terminals.log_scroll_line, 0);
        assert!(state.spaces.terminals.log_lines.is_empty());
    }

    #[test]
    fn bug_p1_9_cursor_expired_resets_log_stream() {
        let mut state = TuiState::new(TerminalCapabilities::default());
        state.active_space = Space::Activity;
        let _ = state.spaces.terminals.project_query(
            OperationName::ReadTerminalLog,
            &json!({
                "terminal_id": "pty-2",
                "text": "autre\n",
                "log": { "segments": [{"start_offset": 0, "end_offset": 6}], "volatile_head_offset": 6 }
            }),
        );
        assert_eq!(state.spaces.terminals.log_byte_offset, 6);
        let _ = state
            .spaces
            .terminals
            .apply_update(&BackendUpdate::QueryRefused {
                operation: OperationName::ReadTerminalLog,
                error: unleash_protocol::IpcError::from_reason(
                    ReasonCode::CursorExpired,
                    "curseur expiré",
                ),
            });
        assert_eq!(state.spaces.terminals.log_byte_offset, 0);
        assert!(state.spaces.terminals.log_lines.is_empty());
    }

    #[test]
    fn bug_p0_4_command_receipt_never_prefills_reconcile_action_and_refusal_unblocks() {
        let mut state = TuiState::new(TerminalCapabilities::default());
        let cmd_id = CommandId::from_u128(0xABCD_0001);
        let _ = state
            .spaces
            .terminals
            .apply_update(&BackendUpdate::CommandOutcomeUnknown {
                command_id: cmd_id,
                reason: String::from("EOF transport"),
            });
        let drawer = CommandFormState::open_operation(&state, OperationName::ReconcileAction)
            .expect("drawer ReconcileAction");
        assert!(
            drawer
                .fields
                .iter()
                .find(|f| f.key == "action_id")
                .is_some_and(|f| f.value.is_empty()),
            "ReconcileAction ne doit jamais pré-remplir action_id avec un command_id IPC"
        );

        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        queue_reconcile_action(&mut state, Some(&tx));
        assert!(matches!(
            rx.try_recv(),
            Ok(BackendCommand::Query {
                operation: OperationName::GetCommandReceipt,
                ..
            })
        ));
        assert_eq!(
            state
                .spaces
                .terminals
                .uncertain_actions
                .first()
                .map(|a| &a.status),
            Some(&ReconciliationStatus::ReconcilingAwaitingReceipt)
        );
        let _ = state
            .spaces
            .terminals
            .apply_update(&BackendUpdate::QueryRefused {
                operation: OperationName::GetCommandReceipt,
                error: unleash_protocol::IpcError::new(
                    unleash_protocol::ErrorCode::NotFoundOrHidden,
                    None,
                    "absent",
                    unleash_protocol::RetryClass::Never,
                ),
            });
        assert_eq!(
            state
                .spaces
                .terminals
                .uncertain_actions
                .first()
                .map(|a| &a.status),
            Some(&ReconciliationStatus::OutcomeUnknown)
        );
    }
}

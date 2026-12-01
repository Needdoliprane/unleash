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
use unleash_protocol::{OperationName, ReceiptState};
use uuid::Uuid;

use crate::backend::BackendUpdate;
use crate::pty_view::PtyPanel;
use crate::sanitize::sanitize_single_line;
use crate::spaces::theme::{
    ConfirmStep, PendingConfirmation, SelectableList, SpaceLoadState, TrackedMutation,
    draw_hints_bar, draw_selectable_list, draw_space_header_bar, draw_text_panel, format_ipc_error,
    move_index, request_query, resolve_aggregate_id, split_space_frame, split_wide_columns,
    step_confirmation,
};
use crate::spaces::{KeyFlow, Transport};
use crate::state::{FocusPane, InputMode, TuiState};

const MAX_LOG_READ_BYTES: usize = 65_536;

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

/// Entrée d'action à réconcilier explicitement (`PAR-AUTOMATION-05`, `PAR-ACTIVITY-04`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UncertainActionEntry {
    /// Identifiant de l'action externe, dispatch ou commande incertaine.
    pub action_id: String,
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
    /// Lignes de journal paginées (toutes séquences ANSI/OSC neutralisées).
    pub log_lines: Vec<String>,
    /// Offset de pagination du journal.
    pub log_offset: usize,
    /// Total estimé de lignes ou séquence durable côté daemon.
    pub log_total: usize,
    /// Checkpoints de supervision (`leader_decision`, assertions).
    pub checkpoints: Vec<String>,
    /// Sauvegardes / restaurations disponibles (`GetBackupManifest`).
    pub backups: Vec<String>,
    /// Runs bloqués ou scopes gelés signalés par `InspectRecovery`.
    pub recovery_notes: Vec<String>,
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
        match key.code {
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Tab => {
                term.pane = term.pane.next();
                KeyFlow::Handled
            }
            KeyCode::Left | KeyCode::Char('h') | KeyCode::BackTab => {
                term.pane = term.pane.prev();
                KeyFlow::Handled
            }
            KeyCode::Down | KeyCode::Char('j') => {
                move_terminals_selection(term, true);
                KeyFlow::Handled
            }
            KeyCode::Up | KeyCode::Char('k') => {
                move_terminals_selection(term, false);
                KeyFlow::Handled
            }
            KeyCode::Char('r') => {
                refresh_terminals(state, transport);
                KeyFlow::Handled
            }
            KeyCode::Char('c') => {
                queue_reconcile_action(state);
                KeyFlow::Handled
            }
            KeyCode::Char('o') => {
                queue_resolve_action_outcome(state);
                KeyFlow::Handled
            }
            KeyCode::Char('p') => {
                queue_reconcile_process(state);
                KeyFlow::Handled
            }
            KeyCode::Char('b') => {
                queue_acquire_or_release_lease(state);
                KeyFlow::Handled
            }
            KeyCode::Char('z') => {
                queue_resize_terminal(state);
                KeyFlow::Handled
            }
            KeyCode::Char('w') => {
                queue_send_pty_input(state);
                KeyFlow::Handled
            }
            KeyCode::Char('a') => {
                attach_selected_pty(state);
                KeyFlow::Handled
            }
            _ => KeyFlow::Unhandled,
        }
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
                self.record_outcome_unknown(
                    command_id.to_string(),
                    "Mutation IPC interrompue",
                    reason.clone(),
                    Revision::INITIAL,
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
                ) =>
            {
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
                format!("{tracked_op} ({tracked_label})"),
                reason.clone(),
                tracked_rev,
                Some(tracked_agg_id),
                tracked_proj,
                "unknown",
                "reconcile_action",
                None,
            );
        }
        Some(status_out)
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
                self.project_terminal_metadata(result.get("terminals"));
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
                if let Some(id) = result.get("backup_id").and_then(Value::as_str) {
                    self.backups.push(sanitize_single_line(id));
                }
                None
            }
            _ => None,
        }
    }

    fn project_read_terminal_log(&mut self, result: &Value) {
        let mut lines: Vec<String> = if let Some(text) = result.get("text").and_then(Value::as_str)
        {
            text.lines().map(sanitize_single_line).collect()
        } else if let Some(arr) = result.get("lines").and_then(Value::as_array) {
            arr.iter()
                .filter_map(Value::as_str)
                .map(sanitize_single_line)
                .collect()
        } else {
            return;
        };
        if lines.is_empty() && result.get("text").is_some() {
            lines.push(String::new());
        }
        self.log_lines = lines;
        self.log_total = usize::try_from(
            result
                .get("durable_log_seq")
                .or_else(|| result.get("total"))
                .and_then(Value::as_u64)
                .unwrap_or(0),
        )
        .unwrap_or(self.log_lines.len());
        self.load_state = SpaceLoadState::Ready;
    }

    fn project_inspect_recovery(&mut self, result: &Value) {
        let items = result
            .get("items")
            .and_then(Value::as_array)
            .or_else(|| result.get("uncertain_actions").and_then(Value::as_array));
        let Some(arr) = items else {
            return;
        };
        for item in arr {
            let id = item
                .get("action_id")
                .and_then(Value::as_str)
                .unwrap_or("act-unknown");
            let strategy = item
                .get("reconcile_strategy")
                .and_then(Value::as_str)
                .unwrap_or("manual");
            let classification = item
                .get("classification")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let desc = item
                .get("description")
                .and_then(Value::as_str)
                .map_or_else(|| format!("{classification} ({strategy})"), str::to_owned);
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
            let dispatch_id = item
                .get("last_dispatch_id")
                .and_then(Value::as_str)
                .map(str::to_owned);
            self.record_outcome_unknown_with_coords(
                id,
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
        self.load_state = SpaceLoadState::Ready;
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
        if arr.is_empty() && self.processes.is_empty() {
            return;
        }
        self.processes = arr
            .iter()
            .enumerate()
            .map(|(i, item)| {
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
                TerminalProcessEntry {
                    terminal_id,
                    process_run_uuid: run_uuid,
                    project_id: item
                        .get("project_id")
                        .and_then(Value::as_str)
                        .and_then(|s| s.parse::<ProjectId>().ok()),
                    generation: item.get("generation").and_then(Value::as_u64).unwrap_or(1),
                    state,
                    lease_state: item
                        .get("lease_state")
                        .and_then(Value::as_str)
                        .map_or_else(|| String::from("none"), sanitize_single_line),
                    lease_id: item
                        .get("lease_id")
                        .and_then(Value::as_str)
                        .map(sanitize_single_line),
                    fence: item.get("fence").and_then(Value::as_u64).unwrap_or(0),
                    worktree: item
                        .get("worktree")
                        .and_then(Value::as_str)
                        .map_or_else(|| String::from("."), sanitize_single_line),
                    revision: Revision::new(rev),
                    input_seq: 1,
                }
            })
            .collect();
        self.selected_process = 0;
        self.load_state = if self.processes.is_empty() && self.uncertain_actions.is_empty() {
            SpaceLoadState::Empty
        } else {
            SpaceLoadState::Ready
        };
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
    } else if tag == "send_terminal_input"
        && let Some(proc_entry) = state
            .spaces
            .terminals
            .processes
            .get_mut(state.spaces.terminals.selected_process)
    {
        proc_entry.input_seq = proc_entry.input_seq.saturating_add(1);
    }
}

fn move_terminals_selection(term: &mut TerminalsState, down: bool) {
    match term.pane {
        TerminalsPane::ProcessesAndPty => {
            move_index(&mut term.selected_process, term.processes.len(), down);
        }
        TerminalsPane::PaginatedLogs => {
            move_index(&mut term.log_offset, term.log_lines.len(), down);
        }
        TerminalsPane::ReconciliationAndBackups => {
            move_index(
                &mut term.selected_uncertain,
                term.uncertain_actions.len(),
                down,
            );
        }
        TerminalsPane::TimelineAndCheckpoints => {}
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
            Value::from(state.spaces.terminals.log_offset as u64),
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
    if sent {
        state.spaces.terminals.load_state = SpaceLoadState::Loading;
        state.status_line = String::from("Activity : lecture terminaux, logs et reprises...");
    } else {
        state.status_line = String::from("Transport indisponible : lecture Activity non émise");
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
    let bytes = state.pty.drain_pending_input();
    if bytes.is_empty() {
        state.status_line =
            String::from("Aucune frappe en attente pour SendTerminalInput ('a' puis saisie)");
        return;
    }
    let Some(proc_entry) = state
        .spaces
        .terminals
        .processes
        .get(state.spaces.terminals.selected_process)
        .cloned()
    else {
        state.status_line = String::from("Aucun terminal sélectionné pour SendTerminalInput");
        return;
    };
    let Some(lease_id) = proc_entry.lease_id else {
        state.status_line = String::from("SendTerminalInput exige un lease détenu ('b' d'abord)");
        return;
    };
    let project_id = proc_entry
        .project_id
        .or(state.spaces.overview.selected_project);
    let aggregate_id = resolve_aggregate_id(Some(&proc_entry.terminal_id), project_id);
    let byte_len = bytes.len();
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

fn queue_reconcile_action(state: &mut TuiState) {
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

    let proc_rows: Vec<String> = term
        .processes
        .iter()
        .map(|p| {
            let lease = p.lease_id.as_deref().unwrap_or(p.lease_state.as_str());
            format!(
                "{} (gén {}) [{}] lease={lease} rev={}",
                p.terminal_id,
                p.generation,
                p.state,
                p.revision.as_u64()
            )
        })
        .collect();
    let log_view = paginated_log_lines(term);
    let rec_lines = reconciliation_lines(term);

    if area.width >= 100 {
        draw_wide(frame, body, state, &proc_rows, log_view, rec_lines);
    } else {
        draw_narrow(frame, body, state, &proc_rows, log_view, rec_lines);
    }

    draw_hints_bar(
        frame,
        hints,
        "h/l/Tab: panneau · b: Acquire/Release · a: PTY · c: ReconcileAction · o: ResolveOutcome · r: relire",
        caps,
    );
}

fn paginated_log_lines(term: &TerminalsState) -> Vec<Line<'static>> {
    if term.log_lines.is_empty() {
        return vec![Line::from(
            "Aucun journal PTY chargé (séquences ANSI neutralisées).",
        )];
    }
    term.log_lines
        .iter()
        .skip(term.log_offset)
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
                    " Logs paginés (offset {}, total {}) ",
                    term.log_offset, term.log_total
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
                checkpoint_lines(term),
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
            checkpoint_lines(term),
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

fn checkpoint_lines(term: &TerminalsState) -> Vec<Line<'static>> {
    if term.checkpoints.is_empty() && term.recovery_notes.is_empty() {
        return vec![Line::from("Aucun checkpoint supervisé en attente")];
    }
    let mut lines: Vec<Line<'static>> = term
        .checkpoints
        .iter()
        .map(|c| Line::from(format!("Checkpoint : {}", sanitize_single_line(c))))
        .collect();
    for note in &term.recovery_notes {
        lines.push(Line::from(format!(
            "Reprise : {}",
            sanitize_single_line(note)
        )));
    }
    lines
}

fn reconciliation_lines(term: &TerminalsState) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from(format!(
        "Actions OutcomeUnknown : {} (zéro retry auto)",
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
            "{mark}{} {status_lbl} (rev {}) — {} ({})",
            item.action_id,
            item.revision.as_u64(),
            item.description,
            item.reason
        )));
    }
    if let Some(confirm) = &term.pending_confirm {
        lines.push(Line::from(confirm.banner_line()));
    }
    if let Some(tracked) = &term.tracked_command {
        lines.push(Line::from(tracked.status_line()));
    }
    lines.push(Line::from(format!(
        "Sauvegardes disponibles : {}",
        term.backups.len()
    )));
    lines
}

/// Lignes de `Activity / Terminals` en mode lecture linéaire accessible.
pub(crate) fn linear_lines(state: &TuiState) -> Vec<Line<'static>> {
    let term = &state.spaces.terminals;
    let mut lines = vec![
        Line::from(format!(
            "État Activity/Terminals : {}",
            term.load_state.summary()
        )),
        Line::from(format!("Processus PTY : {}", term.processes.len())),
    ];
    for (idx, p) in term.processes.iter().enumerate() {
        let mark = if idx == term.selected_process {
            "> "
        } else {
            "  "
        };
        lines.push(Line::from(format!(
            "{mark}{} (gén {}) [{}] rev={}",
            p.terminal_id,
            p.generation,
            p.state,
            p.revision.as_u64()
        )));
    }
    lines.push(Line::from(format!(
        "Extrait logs (offset {}, total {}) :",
        term.log_offset, term.log_total
    )));
    for l in term.log_lines.iter().skip(term.log_offset).take(8) {
        lines.push(Line::from(format!("  | {}", sanitize_single_line(l))));
    }
    lines.extend(checkpoint_lines(term).into_iter().take(6));
    lines.extend(reconciliation_lines(term));
    lines
}

// SPDX-License-Identifier: Apache-2.0
//! Espace `Activity` (`PAR-ACTIVITY-01..05`, `PAR-AUTOMATION-05`) : timeline causale, pool de
//! terminaux et processus `PTY` (`AcquireTerminal`, `ResizeTerminal`, `ReleaseTerminal`,
//! `SendTerminalInput`, `StopProcess`), journaux paginés assainis (`ReadTerminalLog`),
//! checkpoints de supervision (`leader_decision`), sauvegardes/restauration et **réconciliation
//! explicite des actions `OutcomeUnknown`** sans aucun retry automatique.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;
use serde_json::{Map, Value};
use unleash_domain::{ProjectId, Revision};
use unleash_protocol::{OperationName, ReceiptState};

use crate::backend::BackendUpdate;
use crate::sanitize::sanitize_single_line;
use crate::spaces::theme::{
    CommandTarget, DispatchAttempt, SelectableList, SpaceLoadState, TrackedMutation,
    dispatch_tracked_command, draw_hints_bar, draw_selectable_list, draw_space_header_bar,
    draw_text_panel, format_ipc_error, move_index, request_query, resolve_aggregate_id,
    split_space_frame, split_wide_columns,
};
use crate::spaces::{KeyFlow, Transport};
use crate::state::{FocusPane, InputMode, TuiState};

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

/// Processus / terminal `PTY` projeté (`ListProcesses` / `DiscoverTerminals`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalProcessEntry {
    /// Identifiant de génération `process_run_uuid`.
    pub process_run_uuid: String,
    /// Numéro de génération monotone.
    pub generation: u64,
    /// État (`running`, `stopped`, `outcome_unknown`, `exited`).
    pub state: String,
    /// Propriétaire / lease actif éventuel.
    pub lease_id: Option<String>,
    /// Fence courant associé au lease.
    pub fence: u64,
    /// Worktree associé.
    pub worktree: String,
    /// Révision d'agrégat.
    pub revision: Revision,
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
    /// Identifiant de l'action externe ou processus incertain.
    pub action_id: String,
    /// Description de l'effet engagé.
    pub description: String,
    /// Raison de l'incertitude (`timeout`, `disconnect`, `crash`).
    pub reason: String,
    /// Révision attendue.
    pub revision: Revision,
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
    /// Total estimé de lignes côté daemon.
    pub log_total: usize,
    /// Checkpoints de supervision (`leader_decision`, assertions).
    pub checkpoints: Vec<String>,
    /// Sauvegardes / restaurations disponibles (`GetBackupManifest`).
    pub backups: Vec<String>,
    /// Actions en état `OutcomeUnknown` attendant réconciliation explicite.
    pub uncertain_actions: Vec<UncertainActionEntry>,
    /// Sélection dans `uncertain_actions`.
    pub selected_uncertain: usize,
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
        let id = sanitize_single_line(&action_id.into());
        if self
            .uncertain_actions
            .iter()
            .any(|item| item.action_id == id)
        {
            return;
        }
        self.uncertain_actions.push(UncertainActionEntry {
            action_id: id,
            description: sanitize_single_line(&description.into()),
            reason: sanitize_single_line(&reason.into()),
            revision,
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
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if !plain {
            return KeyFlow::Unhandled;
        }
        let term = &mut state.spaces.terminals;
        match key.code {
            KeyCode::Right | KeyCode::Char('l') => {
                term.pane = term.pane.next();
                KeyFlow::Handled
            }
            KeyCode::Left | KeyCode::Char('h') => {
                term.pane = term.pane.prev();
                KeyFlow::Handled
            }
            KeyCode::Down | KeyCode::Char('j') => {
                match term.pane {
                    TerminalsPane::ProcessesAndPty => {
                        move_index(&mut term.selected_process, term.processes.len(), true);
                    }
                    TerminalsPane::PaginatedLogs => {
                        move_index(&mut term.log_offset, term.log_lines.len(), true);
                    }
                    TerminalsPane::ReconciliationAndBackups => {
                        move_index(
                            &mut term.selected_uncertain,
                            term.uncertain_actions.len(),
                            true,
                        );
                    }
                    TerminalsPane::TimelineAndCheckpoints => {}
                }
                KeyFlow::Handled
            }
            KeyCode::Up | KeyCode::Char('k') => {
                match term.pane {
                    TerminalsPane::ProcessesAndPty => {
                        move_index(&mut term.selected_process, term.processes.len(), false);
                    }
                    TerminalsPane::PaginatedLogs => {
                        move_index(&mut term.log_offset, term.log_lines.len(), false);
                    }
                    TerminalsPane::ReconciliationAndBackups => {
                        move_index(
                            &mut term.selected_uncertain,
                            term.uncertain_actions.len(),
                            false,
                        );
                    }
                    TerminalsPane::TimelineAndCheckpoints => {}
                }
                KeyFlow::Handled
            }
            KeyCode::Char('r') => {
                let project_id = state.spaces.overview.selected_project;
                let sent = request_query(
                    transport,
                    OperationName::ListProcesses,
                    project_id,
                    Map::new(),
                );
                let _ = request_query(
                    transport,
                    OperationName::InspectRecovery,
                    project_id,
                    Map::new(),
                );
                if sent {
                    state.spaces.terminals.load_state = SpaceLoadState::Loading;
                    state.status_line =
                        String::from("Activity : lecture des terminaux, logs et reprises…");
                } else {
                    state.status_line =
                        String::from("Transport indisponible : lecture Activity non émise");
                }
                KeyFlow::Handled
            }
            KeyCode::Char('c') => {
                reconcile_selected_uncertain(state, transport);
                KeyFlow::Handled
            }
            KeyCode::Char('b') => {
                acquire_or_release_lease(state, transport);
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
        if let Some(tracked) = self.tracked_command.as_mut()
            && tracked.apply_backend_update(update)
        {
            // Mettre à jour l'entrée incertaine correspondante si la réconciliation s'est achevée.
            for item in &mut self.uncertain_actions {
                if item.status == ReconciliationStatus::ReconcilingAwaitingReceipt {
                    match update {
                        BackendUpdate::Receipt { receipt }
                            if receipt.command_id == tracked.envelope.command_id =>
                        {
                            item.status = match receipt.state {
                                ReceiptState::Accepted => {
                                    ReconciliationStatus::ReconcilingAwaitingReceipt
                                }
                                ReceiptState::Completed => {
                                    ReconciliationStatus::Resolved(String::from("completed"))
                                }
                                // Blocked, Rejected ou tout état non terminal : reste OutcomeUnknown.
                                _ => ReconciliationStatus::OutcomeUnknown,
                            };
                        }
                        BackendUpdate::CommandOutcomeUnknown { command_id, .. }
                            if *command_id == tracked.envelope.command_id =>
                        {
                            item.status = ReconciliationStatus::OutcomeUnknown;
                        }
                        BackendUpdate::CommandRefused { command_id, .. }
                            if *command_id == tracked.envelope.command_id =>
                        {
                            item.status = ReconciliationStatus::OutcomeUnknown;
                        }
                        _ => {}
                    }
                }
            }
            return Some(tracked.status_line());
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

    fn project_query(&mut self, operation: OperationName, result: &Value) -> Option<String> {
        match operation {
            OperationName::ListProcesses | OperationName::DiscoverTerminals => {
                if let Some(arr) = result
                    .get("processes")
                    .and_then(Value::as_array)
                    .or_else(|| result.as_array())
                {
                    self.processes = arr
                        .iter()
                        .enumerate()
                        .map(|(i, item)| TerminalProcessEntry {
                            process_run_uuid: item
                                .get("process_run_uuid")
                                .and_then(Value::as_str)
                                .map_or_else(|| format!("proc-{i}"), sanitize_single_line),
                            generation: item.get("generation").and_then(Value::as_u64).unwrap_or(1),
                            state: item
                                .get("state")
                                .and_then(Value::as_str)
                                .map_or_else(|| String::from("running"), sanitize_single_line),
                            lease_id: item
                                .get("lease_id")
                                .and_then(Value::as_str)
                                .map(sanitize_single_line),
                            fence: item.get("fence").and_then(Value::as_u64).unwrap_or(0),
                            worktree: item
                                .get("worktree")
                                .and_then(Value::as_str)
                                .map_or_else(|| String::from("."), sanitize_single_line),
                            revision: Revision::new(
                                item.get("revision").and_then(Value::as_u64).unwrap_or(0),
                            ),
                        })
                        .collect();
                    self.selected_process = 0;
                    self.load_state =
                        if self.processes.is_empty() && self.uncertain_actions.is_empty() {
                            SpaceLoadState::Empty
                        } else {
                            SpaceLoadState::Ready
                        };
                }
                None
            }
            OperationName::ReadTerminalLog => {
                if let Some(lines) = result.get("lines").and_then(Value::as_array) {
                    self.log_lines = lines
                        .iter()
                        .filter_map(Value::as_str)
                        .map(sanitize_single_line)
                        .collect();
                    self.log_total =
                        usize::try_from(result.get("total").and_then(Value::as_u64).unwrap_or(0))
                            .unwrap_or(self.log_lines.len());
                    self.load_state = SpaceLoadState::Ready;
                }
                None
            }
            OperationName::InspectRecovery => {
                if let Some(arr) = result.get("uncertain_actions").and_then(Value::as_array) {
                    for item in arr {
                        let id = item
                            .get("action_id")
                            .and_then(Value::as_str)
                            .unwrap_or("act-unknown");
                        let desc = item
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or("Action externe");
                        let reason = item
                            .get("reason")
                            .and_then(Value::as_str)
                            .unwrap_or("issue inconnue");
                        let rev = Revision::new(
                            item.get("revision").and_then(Value::as_u64).unwrap_or(0),
                        );
                        self.record_outcome_unknown(id, desc, reason, rev);
                    }
                    self.load_state = SpaceLoadState::Ready;
                }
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
        "PTY attaché sur {} (Ctrl+] pour détacher sans stopper)",
        proc_entry.process_run_uuid
    );
}

fn acquire_or_release_lease(state: &mut TuiState, transport: Transport<'_>) {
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
    let (op, mut payload) = if let Some(lease_id) = proc_entry.lease_id.clone() {
        let mut map = Map::new();
        map.insert(String::from("lease_id"), Value::String(lease_id));
        map.insert(String::from("fence"), Value::from(proc_entry.fence));
        (OperationName::ReleaseTerminal, map)
    } else {
        let mut map = Map::new();
        map.insert(
            String::from("process_run_uuid"),
            Value::String(proc_entry.process_run_uuid.clone()),
        );
        map.insert(
            String::from("generation"),
            Value::from(proc_entry.generation),
        );
        (OperationName::AcquireTerminal, map)
    };
    payload.insert(
        String::from("target"),
        Value::String(proc_entry.process_run_uuid.clone()),
    );
    let project_id: Option<ProjectId> = state.spaces.overview.selected_project;
    let aggregate_id = resolve_aggregate_id(Some(&proc_entry.process_run_uuid), project_id);
    match dispatch_tracked_command(
        &state.connection,
        state.authority_generation,
        state.spaces.terminals.tracked_command.as_ref(),
        transport,
        CommandTarget {
            operation: op,
            label: proc_entry.process_run_uuid,
            project_id,
            aggregate_id,
            expected_revision: proc_entry.revision,
        },
        payload,
    ) {
        DispatchAttempt::Sent(tracked) => {
            state.status_line = tracked.status_line();
            state.spaces.terminals.tracked_command = Some(*tracked);
        }
        DispatchAttempt::Blocked(reason) => state.status_line = reason,
    }
}

fn reconcile_selected_uncertain(state: &mut TuiState, transport: Transport<'_>) {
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
    let project_id: Option<ProjectId> = state.spaces.overview.selected_project;
    let aggregate_id = resolve_aggregate_id(Some(&entry.action_id), project_id);
    match dispatch_tracked_command(
        &state.connection,
        state.authority_generation,
        state.spaces.terminals.tracked_command.as_ref(),
        transport,
        CommandTarget {
            operation: OperationName::ReconcileAction,
            label: entry.action_id,
            project_id,
            aggregate_id,
            expected_revision: entry.revision,
        },
        payload,
    ) {
        DispatchAttempt::Sent(tracked) => {
            if let Some(target) = state
                .spaces
                .terminals
                .uncertain_actions
                .get_mut(state.spaces.terminals.selected_uncertain)
            {
                target.status = ReconciliationStatus::ReconcilingAwaitingReceipt;
            }
            state.status_line = tracked.status_line();
            state.spaces.terminals.tracked_command = Some(*tracked);
        }
        DispatchAttempt::Blocked(reason) => state.status_line = reason,
    }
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
            let lease = p.lease_id.as_deref().unwrap_or("lecture seule");
            format!(
                "{} (gén {}) [{}] lease={lease} fence={}",
                p.process_run_uuid, p.generation, p.state, p.fence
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
        "h/l: panneau · j/k: sélection · b: Acquire/Release lease · a: attacher PTY · c: ReconcileAction · r: relire",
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
        .map(|l| Line::from(l.clone()))
        .collect()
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
    if let Some(area) = right {
        draw_text_panel(
            frame,
            area,
            " Réconciliation OutcomeUnknown & Sauvegardes ",
            rec_lines,
            term.pane == TerminalsPane::ReconciliationAndBackups,
            caps,
        );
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
    if term.checkpoints.is_empty() {
        return vec![Line::from("Aucun checkpoint supervisé en attente")];
    }
    term.checkpoints
        .iter()
        .map(|c| Line::from(format!("Checkpoint : {c}")))
        .collect()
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
            "{mark}{} {status_lbl} — {} ({})",
            item.action_id, item.description, item.reason
        )));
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
        Line::from("Espace : Activity"),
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
            "{mark}{} (gén {}) [{}]",
            p.process_run_uuid, p.generation, p.state
        )));
    }
    lines.extend(reconciliation_lines(term));
    lines
}

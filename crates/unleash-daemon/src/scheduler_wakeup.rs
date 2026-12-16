// SPDX-License-Identifier: Apache-2.0
//! Worker d'invocation empaqueté et réveil automatique du tour d'ordonnancement.
//!
//! Le daemon conduit lui-même le tour (`REQ-AGENT-005`) : il prépare les comptes du
//! candidat exact, laisse la politique classer le pool entier et confie au writer
//! l'admission et ses réservations (`REQ-AGENT-003`, `REQ-AGENT-009`). Trois faits le
//! réveillent, sans sollicitation extérieure : l'attestation d'une affectation mise en
//! file, le passage en `ready` qui clôt une reprise, et tout événement engagé que le
//! circuit commun du daemon publie — dont la place rendue par un exécuteur. Un réveil
//! n'est jamais une autorisation : chaque tour relit l'état durable et le writer
//! vérifie à nouveau éligibilité, révision et capacité. Sans worker empaqueté
//! sélectionné, le daemon n'engage aucune admission automatique.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use tokio::sync::{mpsc, watch};
use unleash_domain::{AgentLevel, DaemonMode, InvocationId};
use unleash_harness::orchestration::progress as orch_progress;
use unleash_protocol::{EventCursor, ReasonCode};
use unleash_store::decisions::{
    DecisionChainPolicyState, DecisionChainProgressKind, DecisionChainStateKind,
    DecisionProgressPolicyPort, PolicyFinishDecision, PolicyFinishRequest, PolicyProgressDecision,
    PolicyReserveDecision, PolicyStallDecision, WakeupCoalesceDecision, WakeupCoalesceInput,
    WakeupCoalesceKind, register_decision_progress_policy,
};
use unleash_store::{AdmissionUnit, StoreError, UnleashStore};
use uuid::Uuid;

use crate::broker_activity::{BrokerActivity, BrokerActivityGuard};
use crate::execution_scheduler::{
    CheckpointExecutorPort, ExecutionSchedulingInputs, consume_checkpoint_proposal,
    populate_checkpoint_inputs, schedule_prepared_invocations,
};
use crate::ipc::DaemonRuntimeState;
use crate::managed_workers::{ManagedWorkers, ScheduledTurn};
use crate::worker_launch::{InvocationWorkerStep, WorkerLaunchError};
use unleash_scheduler::Decision;

/// Nombre maximal d'admissions d'un même tour : la borne dure du pool.
const MAX_ADMISSIONS_PER_TURN: usize = 50;
/// Nombre maximal de tours périmés consécutifs avant de rendre la main au prochain réveil.
const MAX_STALE_TURNS: u8 = 16;
/// Nombre maximal de paliers de backoff après une erreur transitoire (`20..=80` ms).
const MAX_TRANSIENT_RETRIES: u8 = 4;

/// Délai borné avant un nouvel essai automatique d'observation ou de tour.
fn retry_backoff(attempt: u8) -> Duration {
    Duration::from_millis(20 * u64::from(attempt))
}

/// Vrai pour une erreur transitoire de stockage ou de concurrence sur laquelle
/// une nouvelle observation ou un nouvel essai borné peut aboutir.
pub(crate) const fn is_retryable_observation_error(error: &StoreError) -> bool {
    matches!(
        error,
        StoreError::StorageBusy(_)
            | StoreError::Backpressure { .. }
            | StoreError::RevisionConflict { .. }
            | StoreError::ReadTimeout { .. }
            | StoreError::Io(_)
            | StoreError::CutpointInjected { .. }
    )
}

#[derive(Default)]
struct WakeupState {
    packaged_worker: Option<PathBuf>,
    active_loop_id: u64,
    /// Canal borné vers la boucle courante ; retiré si la boucle s'arrête ou est interrompue.
    sender: Option<mpsc::Sender<u64>>,
    #[cfg(test)]
    abort_handle: Option<tokio::task::AbortHandle>,
    /// Dernier ticket de réveil accepté ; chaque ticket porte un tour achevé.
    sent: u64,
}

/// Réveil du tour d'ordonnancement pour une incarnation du daemon.
///
/// La bibliothèque ne sélectionne aucun worker : le runtime hôte qui embarque le
/// daemon le désigne en Rust, sans chemin piloté par l'IPC ou l'environnement.
pub(crate) struct SchedulerWakeup {
    state: Mutex<WakeupState>,
    /// Dernier ticket de tour achevé ; les témoins y attendent la fin d'un tour déclenché.
    turns: watch::Sender<u64>,
}

impl Default for SchedulerWakeup {
    fn default() -> Self {
        let (turns, _) = watch::channel(0);
        Self {
            state: Mutex::new(WakeupState::default()),
            turns,
        }
    }
}

/// Adaptateur officiel injectant [`orch_progress::Policy`] (`unleash-harness`)
/// dans `unleash-store::decisions`.
pub(crate) struct HarnessDecisionProgressPolicy;

pub(crate) static HARNESS_PROGRESS_POLICY: HarnessDecisionProgressPolicy =
    HarnessDecisionProgressPolicy;

/// Enregistre la politique de progression et de coalescence du harness dans `unleash-store`.
pub(crate) fn ensure_harness_progress_policy_registered() {
    register_decision_progress_policy(&HARNESS_PROGRESS_POLICY);
}

fn progress_error_to_store(err: &orch_progress::ProgressError) -> StoreError {
    let message = err.to_string();
    match err {
        orch_progress::ProgressError::InvalidThreshold { .. } => StoreError::InvalidArgument {
            reason: Some(ReasonCode::InvalidRuleParameters),
            message,
        },
        orch_progress::ProgressError::ChainClosed { .. } => StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            message,
        },
        orch_progress::ProgressError::InvalidState { .. } => {
            StoreError::InvariantViolation(message)
        }
    }
}

const fn to_harness_lifecycle(state: DecisionChainStateKind) -> orch_progress::ChainLifecycleState {
    match state {
        DecisionChainStateKind::Open => orch_progress::ChainLifecycleState::Open,
        DecisionChainStateKind::Stalled => orch_progress::ChainLifecycleState::Stalled,
        DecisionChainStateKind::Closed => orch_progress::ChainLifecycleState::Closed,
    }
}

const fn from_harness_lifecycle(
    state: orch_progress::ChainLifecycleState,
) -> DecisionChainStateKind {
    match state {
        orch_progress::ChainLifecycleState::Open => DecisionChainStateKind::Open,
        orch_progress::ChainLifecycleState::Stalled => DecisionChainStateKind::Stalled,
        orch_progress::ChainLifecycleState::Closed => DecisionChainStateKind::Closed,
    }
}

const fn to_harness_progress_kind(kind: DecisionChainProgressKind) -> orch_progress::ProgressKind {
    match kind {
        DecisionChainProgressKind::StepTransitionWithEvidence => {
            orch_progress::ProgressKind::StepTransitionWithEvidence
        }
        DecisionChainProgressKind::RequiredObservableResult => {
            orch_progress::ProgressKind::RequiredObservableResult
        }
        DecisionChainProgressKind::ExternalEffectResolved => {
            orch_progress::ProgressKind::ExternalEffectResolved
        }
        DecisionChainProgressKind::HumanMandateRevision => {
            orch_progress::ProgressKind::HumanMandateRevision
        }
        DecisionChainProgressKind::NonAdmissible => {
            orch_progress::ProgressKind::MessageOrParaphrase
        }
    }
}

const fn to_harness_wakeup_kind(kind: WakeupCoalesceKind) -> orch_progress::WakeupEventKind {
    match kind {
        WakeupCoalesceKind::HumanMessage => orch_progress::WakeupEventKind::HumanMessage,
        WakeupCoalesceKind::BlockingIncident => orch_progress::WakeupEventKind::BlockingIncident,
        WakeupCoalesceKind::CorrectionAvailable => {
            orch_progress::WakeupEventKind::CorrectionAvailable
        }
        WakeupCoalesceKind::PriorityConflict => orch_progress::WakeupEventKind::PriorityConflict,
        WakeupCoalesceKind::MandateRevision => orch_progress::WakeupEventKind::MandateRevision,
        WakeupCoalesceKind::OrdinaryLog => orch_progress::WakeupEventKind::OrdinaryLog,
    }
}

fn to_harness_chain_state(state: &DecisionChainPolicyState) -> orch_progress::ChainState {
    orch_progress::ChainState {
        decision_chain_id: state.decision_chain_id.to_string(),
        policy_version: state.policy_version.clone(),
        consecutive_turns: state.consecutive_turns,
        cumulative_turns: state.cumulative_turns,
        reserved_turns: state.reserved_turns,
        cumulative_cost_micros: state.cumulative_cost_micros,
        last_progress_event_id: state.last_progress_event_id.map(|id| id.to_string()),
        state: to_harness_lifecycle(state.state),
        revision: state.revision,
        reserved_invocation_ids: state.reserved_invocation_ids.clone(),
    }
}

impl DecisionProgressPolicyPort for HarnessDecisionProgressPolicy {
    fn is_harness_backed(&self) -> bool {
        true
    }

    fn check_stall(
        &self,
        state: &DecisionChainPolicyState,
    ) -> Result<PolicyStallDecision, StoreError> {
        let policy = orch_progress::Policy::new(state.max_no_progress_turns)
            .map_err(|e| progress_error_to_store(&e))?;
        let mut chain = to_harness_chain_state(state);
        match policy
            .check_stall(&mut chain)
            .map_err(|e| progress_error_to_store(&e))?
        {
            Some(notice) => Ok(PolicyStallDecision::Stalled {
                newly_stalled: notice.newly_stalled,
                next_revision: chain.revision,
            }),
            None => Ok(PolicyStallDecision::Open),
        }
    }

    fn try_reserve_turn(
        &self,
        state: &DecisionChainPolicyState,
        invocation_id: InvocationId,
        leader_level: AgentLevel,
    ) -> Result<PolicyReserveDecision, StoreError> {
        let policy = orch_progress::Policy::new(state.max_no_progress_turns)
            .map_err(|e| progress_error_to_store(&e))?;
        let mut chain = to_harness_chain_state(state);
        let outcome = policy
            .try_reserve_turn(
                &mut chain,
                &orch_progress::TurnReservationRequest {
                    invocation_id,
                    leader_level,
                },
            )
            .map_err(|e| progress_error_to_store(&e))?;
        match outcome {
            orch_progress::TurnReservationOutcome::AlreadyReserved => {
                Ok(PolicyReserveDecision::AlreadyReserved)
            }
            orch_progress::TurnReservationOutcome::Reserved => {
                Ok(PolicyReserveDecision::Reserved {
                    next_reserved_turns: chain.reserved_turns,
                    next_revision: chain.revision,
                })
            }
            orch_progress::TurnReservationOutcome::Stalled(notice) => {
                Ok(PolicyReserveDecision::Stalled {
                    newly_stalled: notice.newly_stalled,
                    next_revision: chain.revision,
                })
            }
        }
    }

    fn finish_turn(
        &self,
        state: &DecisionChainPolicyState,
        req: &PolicyFinishRequest,
    ) -> Result<PolicyFinishDecision, StoreError> {
        let policy = orch_progress::Policy::new(state.max_no_progress_turns)
            .map_err(|e| progress_error_to_store(&e))?;
        let mut chain = to_harness_chain_state(state);
        let progress = req
            .progress_event_id
            .map(|ev_id| orch_progress::AdmissibleProgress {
                event_id: ev_id.to_string(),
                kind: to_harness_progress_kind(
                    req.progress_kind
                        .unwrap_or(DecisionChainProgressKind::NonAdmissible),
                ),
            });
        let outcome = policy
            .finish_turn(
                &mut chain,
                &orch_progress::TurnCompletion {
                    invocation_id: req.invocation_id,
                    release_reservation: req.release_reservation,
                    cost_micros: req.cost_micros,
                    progress,
                },
            )
            .map_err(|e| progress_error_to_store(&e))?;
        let next_last_progress_event_id = chain
            .last_progress_event_id
            .as_deref()
            .map(Uuid::parse_str)
            .transpose()
            .map_err(|err| {
                StoreError::InvariantViolation(format!(
                    "identifiant last_progress_event_id invalide retourné par le harness : {err}"
                ))
            })?;
        Ok(PolicyFinishDecision {
            progressed: outcome.progressed,
            rearmed: outcome.rearmed,
            threshold_reached: outcome.threshold_reached,
            next_consecutive_turns: chain.consecutive_turns,
            next_cumulative_turns: chain.cumulative_turns,
            next_reserved_turns: chain.reserved_turns,
            next_cumulative_cost_micros: chain.cumulative_cost_micros,
            next_last_progress_event_id,
            next_state: from_harness_lifecycle(chain.state),
            next_revision: chain.revision,
        })
    }

    fn apply_admissible_progress(
        &self,
        state: &DecisionChainPolicyState,
        event_id: Uuid,
        kind: DecisionChainProgressKind,
    ) -> Result<PolicyProgressDecision, StoreError> {
        let policy = orch_progress::Policy::new(state.max_no_progress_turns)
            .map_err(|e| progress_error_to_store(&e))?;
        let mut chain = to_harness_chain_state(state);
        let outcome = policy
            .apply_admissible_progress(
                &mut chain,
                &orch_progress::AdmissibleProgress {
                    event_id: event_id.to_string(),
                    kind: to_harness_progress_kind(kind),
                },
            )
            .map_err(|e| progress_error_to_store(&e))?;
        match outcome {
            orch_progress::ProgressApplicationOutcome::AlreadyApplied => {
                Ok(PolicyProgressDecision::AlreadyApplied)
            }
            orch_progress::ProgressApplicationOutcome::IgnoredNonAdmissible => {
                Ok(PolicyProgressDecision::IgnoredNonAdmissible)
            }
            orch_progress::ProgressApplicationOutcome::Applied { rearmed } => {
                let parsed_id = chain
                    .last_progress_event_id
                    .as_deref()
                    .map(Uuid::parse_str)
                    .transpose()
                    .map_err(|err| {
                        StoreError::InvariantViolation(format!(
                            "last_progress_event_id invalide retourné par le harness : {err}"
                        ))
                    })?
                    .unwrap_or(event_id);
                Ok(PolicyProgressDecision::Applied {
                    rearmed,
                    next_consecutive_turns: chain.consecutive_turns,
                    next_last_progress_event_id: parsed_id,
                    next_state: from_harness_lifecycle(chain.state),
                    next_revision: chain.revision,
                })
            }
        }
    }

    fn coalesce_wakeups(
        &self,
        events: &[WakeupCoalesceInput],
    ) -> Result<WakeupCoalesceDecision, StoreError> {
        let refs: Vec<orch_progress::WakeupEventRef> = events
            .iter()
            .map(|ev| orch_progress::WakeupEventRef {
                event_id: ev.event_id.to_string(),
                kind: to_harness_wakeup_kind(ev.kind),
                coalescing_key: ev.coalescing_key.clone(),
            })
            .collect();
        let batch = orch_progress::Policy::coalesce_wakeups(&refs);
        let urgent_event_ids = batch
            .urgent_event_ids
            .iter()
            .map(String::as_str)
            .map(Uuid::parse_str)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|err| {
                StoreError::InvariantViolation(format!(
                    "identifiant d'événement urgent invalide retourné par le harness : {err}"
                ))
            })?;
        let coalesced_log_event_ids = batch
            .coalesced_log_event_ids
            .iter()
            .map(String::as_str)
            .map(Uuid::parse_str)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|err| {
                StoreError::InvariantViolation(format!(
                    "identifiant de log coalescé invalide retourné par le harness : {err}"
                ))
            })?;
        Ok(WakeupCoalesceDecision {
            urgent_event_ids,
            coalesced_log_event_ids,
            requires_immediate_wake: batch.requires_immediate_wake,
        })
    }
}

impl SchedulerWakeup {
    /// Retient le worker empaqueté choisi par le runtime hôte.
    pub(crate) fn select_packaged_worker(&self, executable: PathBuf) {
        ensure_harness_progress_policy_registered();
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .packaged_worker = Some(executable);
    }

    fn packaged_worker(&self) -> Option<PathBuf> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .packaged_worker
            .clone()
    }

    /// Réveille la boucle active ou la redémarre proprement si elle n'est pas lancée
    /// ou a été interrompue.
    fn wake_or_restart(
        &self,
        spawn: impl FnOnce(mpsc::Receiver<u64>, u64) -> Option<tokio::task::JoinHandle<()>>,
    ) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.packaged_worker.is_none() {
            return;
        }
        if let Some(sender) = state.sender.as_ref() {
            let next_ticket = state.sent.wrapping_add(1);
            match sender.try_send(next_ticket) {
                Ok(()) => {
                    state.sent = next_ticket;
                    return;
                }
                Err(mpsc::error::TrySendError::Full(_)) => return,
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    state.sender = None;
                    #[cfg(test)]
                    {
                        state.abort_handle = None;
                    }
                }
            }
        }
        let (tx, rx) = mpsc::channel(1);
        let next_loop_id = state.active_loop_id.wrapping_add(1);
        let next_ticket = state.sent.wrapping_add(1);
        if tx.try_send(next_ticket).is_err() {
            return;
        }
        let Some(handle) = spawn(rx, next_loop_id) else {
            return;
        };
        #[cfg(test)]
        {
            state.abort_handle = Some(handle.abort_handle());
        }
        drop(handle);
        state.active_loop_id = next_loop_id;
        state.sent = next_ticket;
        state.sender = Some(tx);
    }

    fn schedule_retry_wake(&self, loop_id: u64) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.active_loop_id != loop_id {
            return;
        }
        if let Some(sender) = state.sender.as_ref() {
            let next_ticket = state.sent.wrapping_add(1);
            if sender.try_send(next_ticket).is_ok() {
                state.sent = next_ticket;
            }
        }
    }

    fn mark_loop_stopped(&self, loop_id: u64) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.active_loop_id == loop_id {
            state.sender = None;
            #[cfg(test)]
            {
                state.abort_handle = None;
            }
        }
    }

    fn turn_done(&self, ticket: u64) {
        self.turns.send_modify(|done| {
            if ticket > *done {
                *done = ticket;
            }
        });
    }

    #[cfg(test)]
    fn progress(&self) -> (u64, watch::Receiver<u64>) {
        let sent = self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .sent;
        (sent, self.turns.subscribe())
    }

    #[cfg(test)]
    fn interrupt_loop(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.sender = None;
        if let Some(handle) = state.abort_handle.take() {
            handle.abort();
            return true;
        }
        false
    }

    #[cfg(test)]
    fn loop_active(&self) -> bool {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state
            .sender
            .as_ref()
            .is_some_and(|sender| !sender.is_closed())
    }
}

/// Ports que la tâche du tour retient pour une incarnation du daemon.
struct SchedulerTask {
    store: Arc<UnleashStore>,
    subscriptions: Arc<crate::subscriptions::SubscriptionHub>,
    last_published_seq: Arc<tokio::sync::Mutex<Option<(unleash_domain::StreamId, u64)>>>,
    activity: Arc<BrokerActivity>,
    checkpoint_port: Arc<dyn CheckpointExecutorPort>,
    draining: watch::Receiver<bool>,
    mode: Arc<RwLock<DaemonMode>>,
    /// Chemin inutilisable déjà journalisé afin d'éviter un journal par réveil.
    unusable_reported: Option<PathBuf>,
}

/// Libère l'état de boucle active lors d'une sortie normale ou d'une interruption.
struct SchedulerLoopGuard {
    workers: ManagedWorkers,
    loop_id: u64,
}

impl Drop for SchedulerLoopGuard {
    fn drop(&mut self) {
        self.workers.wakeup().mark_loop_stopped(self.loop_id);
    }
}

struct PreparedTurn {
    turn: Option<ScheduledTurn>,
    retry_needed: bool,
    wakeup_cursors: Vec<EventCursor>,
}

struct TurnOutcome {
    keep_running: bool,
    retry_needed: bool,
}

/// Vrai pour un worker empaqueté que le daemon peut lancer : chemin absolu, fichier exécutable.
/// Un voisin présent mais inutilisable ne doit engager aucune admission.
pub(crate) fn launchable(executable: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(executable) else {
        return false;
    };
    if !executable.is_absolute() || !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

impl SchedulerTask {
    /// Vrai quand le daemon est `ready` et n'a pas commencé son arrêt.
    fn accepting(&self) -> bool {
        !*self.draining.borrow()
            && *self.mode.read().unwrap_or_else(PoisonError::into_inner) == DaemonMode::Ready
    }
}

impl DaemonRuntimeState {
    /// Signale au tour automatique un fait durable nouveau.
    ///
    /// Sans worker empaqueté sélectionné, ou hors du mode `ready`, le signal est
    /// sans objet : la sélection et le passage en `ready` réveillent eux-mêmes le tour.
    /// Un réveil survenu pendant un tour en déclenche un autre ; si la boucle a été
    /// interrompue, elle est redémarrée proprement. Un réveil ne porte aucun droit.
    pub(crate) fn wake_scheduler(&self) {
        ensure_harness_progress_policy_registered();
        if self.current_mode() != DaemonMode::Ready || *self.drain_started_tx.borrow() {
            return;
        }
        crate::ipc::wake_mechanical_replays(self);
        let wakeup = self.invocation_workers.wakeup();
        wakeup.wake_or_restart(|wakes, loop_id| {
            let runtime = tokio::runtime::Handle::try_current().ok()?;
            let task = SchedulerTask {
                store: Arc::clone(&self.store),
                subscriptions: Arc::clone(&self.subscriptions),
                last_published_seq: Arc::clone(&self.last_published_seq),
                activity: Arc::clone(&self.broker_activity),
                checkpoint_port: self.invocation_workers.checkpoint_port(),
                draining: self.drain_started_tx.subscribe(),
                mode: Arc::clone(&self.mode),
                unusable_reported: None,
            };
            let workers = self.invocation_workers.clone();
            // La tâche est bornée par le signal de drainage : elle rend la main à l'arrêt.
            Some(runtime.spawn(run_scheduler(task, workers, wakes, loop_id)))
        });
    }

    /// Réveils acceptés et tours achevés du tour automatique ; borne d'attente des témoins.
    #[cfg(test)]
    pub(crate) fn scheduler_progress(&self) -> (u64, watch::Receiver<u64>) {
        self.invocation_workers.wakeup().progress()
    }

    /// Interrompt la boucle de réveil courante pour éprouver son redémarrage propre (`T-F003-005`).
    #[cfg(test)]
    pub(crate) fn interrupt_scheduler_loop(&self) -> bool {
        self.invocation_workers.wakeup().interrupt_loop()
    }

    /// Vrai lorsque la boucle de réveil possède un récepteur actif (`T-F003-005`).
    #[cfg(test)]
    pub(crate) fn scheduler_loop_active(&self) -> bool {
        self.invocation_workers.wakeup().loop_active()
    }
}

/// Attend un réveil ou l'arrêt, puis conduit un tour.
///
/// La tâche ne rend la main qu'au drainage ou quand le daemon ferme ses travaux en
/// processus. En cas d'erreur transitoire d'observation ou de concurrence, elle programme
/// un nouvel essai borné, annulé immédiatement par le drainage ou un nouveau réveil.
async fn run_scheduler(
    mut task: SchedulerTask,
    workers: ManagedWorkers,
    mut wakes: mpsc::Receiver<u64>,
    loop_id: u64,
) {
    let _guard = SchedulerLoopGuard {
        workers: workers.clone(),
        loop_id,
    };
    let mut pending_ticket: Option<u64> = None;
    let mut transient_retries = 0_u8;
    loop {
        let ticket = if let Some(ticket) = pending_ticket.take() {
            ticket
        } else {
            let next = tokio::select! {
                biased;
                changed = task.draining.changed() => {
                    let _ = changed;
                    None
                }
                signal = wakes.recv() => signal,
            };
            let Some(ticket) = next else {
                return;
            };
            ticket
        };
        if *task.draining.borrow() {
            return;
        }
        let outcome = run_turn(&mut task, &workers).await;
        workers.wakeup().turn_done(ticket);
        if !outcome.keep_running {
            return;
        }
        if !outcome.retry_needed {
            transient_retries = 0;
            continue;
        }
        if !task.accepting() {
            return;
        }
        transient_retries = transient_retries
            .saturating_add(1)
            .min(MAX_TRANSIENT_RETRIES);
        let delay = retry_backoff(transient_retries);
        let next = tokio::select! {
            biased;
            changed = task.draining.changed() => {
                let _ = changed;
                return;
            }
            signal = wakes.recv() => signal,
            () = tokio::time::sleep(delay) => {
                workers.wakeup().schedule_retry_wake(loop_id);
                continue;
            }
        };
        match next {
            Some(ticket) => pending_ticket = Some(ticket),
            None => return,
        }
    }
}

fn current_launchable_worker(
    task: &mut SchedulerTask,
    workers: &ManagedWorkers,
) -> Option<PathBuf> {
    let executable = workers.wakeup().packaged_worker()?;
    // REQ-AGENT-005 : sans worker lançable, aucune admission n'est engagée — l'affectation
    // attendrait une place qu'elle tiendrait sans pouvoir démarrer. Journalisé une fois par chemin.
    if !launchable(&executable) {
        if task.unusable_reported.as_ref() != Some(&executable) {
            tracing::warn!(
                worker = %executable.display(),
                "Worker d'invocation empaqueté absent ou non exécutable ; le tour automatique n'engage aucune admission"
            );
            task.unusable_reported = Some(executable);
        }
        return None;
    }
    task.unusable_reported = None;
    Some(executable)
}

/// Conduit les tours jusqu'à ce que le pool ne donne plus d'unité à ce contrôleur.
async fn run_turn(task: &mut SchedulerTask, workers: &ManagedWorkers) -> TurnOutcome {
    if !task.accepting() || current_launchable_worker(task, workers).is_none() {
        return TurnOutcome {
            keep_running: true,
            retry_needed: false,
        };
    }
    let Some(activity) = task.activity.admit() else {
        return TurnOutcome {
            keep_running: false,
            retry_needed: false,
        };
    };
    let retry_needed = execute_turn_loop(task, workers, Arc::new(activity)).await;
    TurnOutcome {
        keep_running: true,
        retry_needed,
    }
}

async fn fetch_prepared_turn(
    task: &SchedulerTask,
    activity: &Arc<BrokerActivityGuard>,
    retry_needed: &mut bool,
) -> (Option<ScheduledTurn>, Vec<EventCursor>) {
    let store = Arc::clone(&task.store);
    let guard = Arc::clone(activity);
    let broker = Arc::clone(&task.activity);
    let checkpoint_port = Arc::clone(&task.checkpoint_port);
    let prepared = tokio::task::spawn_blocking(move || {
        let _guard = guard;
        prepare_turn(&store, &broker, checkpoint_port.as_ref())
    })
    .await;
    match prepared {
        Ok(Ok(prepared)) => {
            *retry_needed |= prepared.retry_needed;
            (prepared.turn, prepared.wakeup_cursors)
        }
        Ok(Err(error)) => {
            if is_retryable_observation_error(&error) {
                *retry_needed = true;
            }
            tracing::debug!(
                code = %error.error_code(),
                reason = ?error.reason_code(),
                retry_needed = *retry_needed,
                "Préparation du tour automatique refusée"
            );
            (None, Vec::new())
        }
        Err(error) => {
            *retry_needed = true;
            tracing::warn!(%error, "Préparation du tour automatique interrompue");
            (None, Vec::new())
        }
    }
}

async fn publish_latest_store_cursor(
    task: &SchedulerTask,
    cursor: EventCursor,
    num_events_hint: usize,
) {
    crate::ipc::publish_committed_events_ordered_with(
        &task.store,
        &task.subscriptions,
        &task.last_published_seq,
        cursor.stream_id,
        cursor.sequence.as_u64(),
        num_events_hint.max(1),
        &[],
    )
    .await;
}

async fn publish_latest_store_cursors(task: &SchedulerTask, cursors: &[EventCursor]) {
    if cursors.is_empty() {
        return;
    }
    let mut per_stream: BTreeMap<unleash_domain::StreamId, (EventCursor, usize)> = BTreeMap::new();
    for cursor in cursors {
        per_stream
            .entry(cursor.stream_id)
            .and_modify(|(max_cur, count)| {
                *count = count.saturating_add(1);
                if cursor.sequence > max_cur.sequence {
                    *max_cur = *cursor;
                }
            })
            .or_insert((*cursor, 1));
    }
    for (_, (cursor, count)) in per_stream {
        publish_latest_store_cursor(task, cursor, count).await;
    }
}

async fn execute_turn_loop(
    task: &mut SchedulerTask,
    workers: &ManagedWorkers,
    activity: Arc<BrokerActivityGuard>,
) -> bool {
    let mut admissions = 0_usize;
    let mut stale = 0_u8;
    let mut retry_needed = false;
    while admissions < MAX_ADMISSIONS_PER_TURN && stale < MAX_STALE_TURNS {
        if !task.accepting() {
            break;
        }
        let (prepared_opt, wakeup_cursors) =
            fetch_prepared_turn(task, &activity, &mut retry_needed).await;
        let Some(prepared) = prepared_opt else {
            publish_latest_store_cursors(task, &wakeup_cursors).await;
            break;
        };
        let Some(executable) = current_launchable_worker(task, workers) else {
            publish_latest_store_cursors(task, &wakeup_cursors).await;
            break;
        };
        let candidats: Vec<_> = prepared
            .inputs
            .budgets
            .keys()
            .copied()
            .map(AdmissionUnit::id)
            .collect();
        let prepared_pool = prepared.pool;
        let step = workers
            .schedule_with(
                prepared,
                Arc::clone(&task.store),
                &executable,
                task.draining.clone(),
            )
            .await;
        publish_latest_store_cursors(task, &wakeup_cursors).await;
        match step {
            Ok(InvocationWorkerStep::Admitted { admission, start }) => {
                admissions += 1;
                publish_admitted_step_events(task, admission.event_cursor, &start).await;
                if let Err(error) = start {
                    tracing::warn!(
                        unit = %admission.unit.id(),
                        %error,
                        "Worker d'une invocation admise non démarré ; admission conservée pour réconciliation"
                    );
                    break;
                }
                tracing::debug!(
                    unit = %admission.unit.id(),
                    "Tour automatique : worker démarré"
                );
            }
            Ok(InvocationWorkerStep::Deferred(decision)) => {
                if let Decision::Wait {
                    checkpoint: Some(req),
                    ..
                } = decision
                {
                    let cp_store = Arc::clone(&task.store);
                    let cp_port = Arc::clone(&task.checkpoint_port);
                    if let Ok(Ok(Some(cp_cursor))) = tokio::task::spawn_blocking(move || {
                        consume_checkpoint_proposal(&cp_store, prepared_pool, req, cp_port.as_ref())
                    })
                    .await
                    {
                        publish_latest_store_cursor(task, cp_cursor, 2).await;
                    }
                }
                // Une tentative de réservation contrôle peut avoir émis `DecisionStalled`
                // tout en retournant `AdmissionOutcome::Unchanged`.
                let latest_store = Arc::clone(&task.store);
                if let Ok(Ok(cursor)) =
                    tokio::task::spawn_blocking(move || latest_store.latest_event_cursor()).await
                {
                    publish_latest_store_cursor(task, cursor, 2).await;
                }
                break;
            }
            Err(WorkerLaunchError::Admission(StoreError::RevisionConflict { .. })) => {
                stale += 1;
                tokio::task::yield_now().await;
            }
            Err(error) => {
                if let WorkerLaunchError::Admission(ref refusal) = error
                    && is_retryable_observation_error(refusal)
                {
                    retry_needed = true;
                }
                // Un réveil n'est jamais une autorisation : le refus est visible sans niveau `debug`.
                log_refusal(&error, &candidats);
                break;
            }
        }
    }
    if stale >= MAX_STALE_TURNS {
        retry_needed = true;
    }
    retry_needed
}

async fn publish_admitted_step_events(
    task: &SchedulerTask,
    admission_cursor: unleash_protocol::EventCursor,
    start: &Result<
        (
            unleash_protocol::EventCursor,
            unleash_platform::OsProcessIdentity,
        ),
        WorkerLaunchError,
    >,
) {
    let cursor = crate::worker_launch::resolve_admitted_cursor(
        &task.store,
        admission_cursor,
        start.as_ref().map(|(cursor, _)| *cursor),
    )
    .await;
    let hint = crate::worker_launch::event_hint_span(admission_cursor, cursor);
    crate::ipc::publish_committed_events_ordered_with(
        &task.store,
        &task.subscriptions,
        &task.last_published_seq,
        cursor.stream_id,
        cursor.sequence.as_u64(),
        hint,
        &[],
    )
    .await;
}

/// Prépare les comptes durables de chaque affectation en file et renouvelle les attestations.
///
/// Une affectation retient une politique à zéro appel : son plan est explicitement vide
/// et le writer vérifie sa preuve avant le bail. Après une reprise, une expiration ou un
/// changement de ses entrées, l'attestation manque : le tour la renouvelle par
/// l'observateur interne, sauf lorsque l'observateur propre à l'affectation travaille
/// déjà. Les autres unités restent sans plan : ce contrôleur ne les admet pas, leur
/// classe et leur rang sont conservés par la politique.
fn observe_turn_candidate(
    store: &UnleashStore,
    activity: &BrokerActivity,
    candidate: &unleash_store::AdmissionCandidate,
    renewed: &mut bool,
    retry_needed: &mut bool,
) {
    let AdmissionUnit::Invocation(invocation) = candidate.unit else {
        return;
    };
    if candidate.eligibility_evidence.is_some()
        || activity.assignment_observation_pending(invocation)
    {
        return;
    }
    match store.observe_invocation_admission_eligibility(invocation) {
        Ok(Some(_)) => *renewed = true,
        Ok(None) => match store.observe_manager_wakeup_eligibility(invocation) {
            Ok(Some(_)) => *renewed = true,
            Ok(None) => {}
            Err(error) => {
                if is_retryable_observation_error(&error) {
                    *retry_needed = true;
                }
                tracing::debug!(
                    %invocation,
                    code = %error.error_code(),
                    reason = ?error.reason_code(),
                    retry_needed = *retry_needed,
                    "Observation d'un réveil manager en attente impossible"
                );
            }
        },
        Err(error) => {
            if is_retryable_observation_error(&error) {
                *retry_needed = true;
            }
            tracing::debug!(
                %invocation,
                code = %error.error_code(),
                reason = ?error.reason_code(),
                retry_needed = *retry_needed,
                "Observation d'une invocation en attente impossible"
            );
        }
    }
}

fn prepare_turn(
    store: &UnleashStore,
    activity: &BrokerActivity,
    checkpoint_port: &dyn CheckpointExecutorPort,
) -> Result<PreparedTurn, StoreError> {
    ensure_harness_progress_policy_registered();
    let wakeup_batch = store.consume_pending_manager_wakeups_with(&HARNESS_PROGRESS_POLICY)?;
    let pool = store.global_execution_pool_id()?;
    let before = store.execution_admission_snapshot(pool)?;
    let mut renewed = false;
    let mut retry_needed = false;
    let has_control = before.queued.iter().any(|c| {
        matches!(c.unit, AdmissionUnit::Invocation(_))
            && c.class == unleash_domain::AdmissionClass::Control
    });
    let has_work = before
        .queued
        .iter()
        .any(|c| c.class == unleash_domain::AdmissionClass::Work);
    let burst_limit = u64::try_from(before.settings.control_burst_limit).unwrap_or(0);
    let control_first = has_control && (!has_work || before.consecutive_controls < burst_limit);
    // Observer d'abord la classe contrôle afin de ne jamais retarder un réveil urgent par le
    // montage CAS des affectations de travail en file.
    for candidate in &before.queued {
        if candidate.class == unleash_domain::AdmissionClass::Control {
            observe_turn_candidate(store, activity, candidate, &mut renewed, &mut retry_needed);
        }
    }
    if !control_first {
        for candidate in &before.queued {
            if candidate.class != unleash_domain::AdmissionClass::Control {
                observe_turn_candidate(store, activity, candidate, &mut renewed, &mut retry_needed);
            }
        }
    }
    let mut assignments = store.queued_task_assignments()?;
    assignments.extend(store.queued_manager_wakeup_invocations()?);
    let mut wakeup_cursors = wakeup_batch.emitted_event_cursors;
    if wakeup_cursors.is_empty()
        && let Some(cursor) = wakeup_batch.latest_event_cursor
    {
        wakeup_cursors.push(cursor);
    }
    if assignments.is_empty() {
        return Ok(PreparedTurn {
            turn: None,
            retry_needed,
            wakeup_cursors,
        });
    }
    let snapshot = if renewed {
        store.execution_admission_snapshot(pool)?
    } else {
        before
    };
    let mut inputs = ExecutionSchedulingInputs::default();
    for invocation in assignments {
        inputs
            .budgets
            .insert(AdmissionUnit::Invocation(invocation), Vec::new());
    }
    populate_checkpoint_inputs(store, &snapshot, checkpoint_port, &mut inputs)?;
    Ok(PreparedTurn {
        turn: Some(ScheduledTurn {
            turn: schedule_prepared_invocations,
            pool,
            token: snapshot.token,
            inputs,
        }),
        retry_needed,
        wakeup_cursors,
    })
}

/// Journal motivé d'un tour qui s'arrête sans admission : raison du writer quand l'erreur
/// de lancement la porte, sinon l'erreur de lancement elle-même.
fn log_refusal(error: &WorkerLaunchError, candidats: &[uuid::Uuid]) {
    match error {
        WorkerLaunchError::Admission(refusal) => tracing::info!(
            code = %refusal.error_code(),
            reason = ?refusal.reason_code(),
            candidats = ?candidats,
            "Tour automatique refusé par le writer ; aucun worker démarré"
        ),
        other => tracing::info!(
            error = %other,
            candidats = ?candidats,
            "Tour automatique arrêté ; aucun worker démarré"
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, RwLock};
    use std::time::Duration;

    use tokio::sync::{Mutex as AsyncMutex, watch};
    use unleash_domain::DaemonMode;
    use unleash_platform::{current_boot_identity, effective_uid};
    use unleash_protocol::EventEnvelope;
    use unleash_store::{
        AdmissionOutcome, StoreConfig, UnleashStore, WorkerProcessObservation, WriteCriticality,
    };
    use unleash_testkit::local_test_dir;

    use super::{SchedulerTask, publish_admitted_step_events};
    use crate::admission_fixture::{POOL, observe, unit};
    use crate::broker_activity::BrokerActivity;
    use crate::execution_scheduler::{ExecutionSchedulingInputs, schedule_execution};
    use crate::subscriptions::{InternalEventSubscription, SubscriptionHub};
    use crate::worker_launch::{
        WorkerLaunchError, prepare_frame, spawn_paused_shell_pending_worker,
    };
    use crate::worker_shutdown_tests::worker_admission_fixture::admit_worker_fixture;

    async fn blocking<T: Send + 'static>(task: impl FnOnce() -> T + Send + 'static) -> T {
        tokio::task::spawn_blocking(task).await.unwrap()
    }

    async fn collect_until(
        sub: &mut InternalEventSubscription,
        target_seq: u64,
    ) -> Vec<EventEnvelope> {
        let mut received = Vec::new();
        loop {
            let batch = tokio::time::timeout(Duration::from_secs(5), sub.next_events())
                .await
                .unwrap()
                .unwrap();
            received.extend(batch);
            if received
                .last()
                .is_some_and(|ev| ev.sequence.as_u64() >= target_seq)
            {
                return received;
            }
        }
    }

    async fn open_e1_test_store(
        path: std::path::PathBuf,
    ) -> (
        Arc<UnleashStore>,
        unleash_store::AdmissionCommit,
        unleash_domain::Sha256Digest,
    ) {
        blocking(move || {
            let observed_boot = current_boot_identity().unwrap().to_string();
            let mut config = StoreConfig::new(&path);
            config.owner_uid = effective_uid();
            config.boot_identity = observed_boot.clone();
            let store = Arc::new(UnleashStore::open(config).unwrap());
            store
                .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
                    assert_eq!(
                        tx.execute(
                            "UPDATE daemon_state SET boot_identity=?1 WHERE singleton=1",
                            [&observed_boot],
                        )?,
                        1
                    );
                    Ok(())
                })
                .unwrap();
            let (admission, object) = admit_worker_fixture(&store);
            (store, admission, object)
        })
        .await
    }

    async fn verify_continuation_unknown_case(
        store: &Arc<UnleashStore>,
        task: &SchedulerTask,
        sub: &mut InternalEventSubscription,
        last_published_seq: &AsyncMutex<Option<(unleash_domain::StreamId, u64)>>,
        admission_1: unleash_store::AdmissionCommit,
    ) {
        let (prep_1, header_1) = blocking({
            let store = Arc::clone(store);
            let admission = admission_1.clone();
            move || {
                let (prep, header, _) = prepare_frame(&store, admission).unwrap();
                (prep, header)
            }
        })
        .await;
        let pending_1 = spawn_paused_shell_pending_worker(prep_1, header_1).unwrap();
        let err_1 = match pending_1
            .activate_until_shutdown(Arc::clone(store), std::future::ready(()))
            .await
        {
            Err(error @ WorkerLaunchError::ContinuationUnknown { .. }) => error,
            Err(other) => unreachable!("ContinuationUnknown attendu : {other:?}"),
            Ok(_) => unreachable!("ContinuationUnknown attendu, worker démarré"),
        };
        let reconcile_1 = blocking({
            let store = Arc::clone(store);
            move || store.latest_event_cursor().unwrap()
        })
        .await;
        publish_admitted_step_events(task, admission_1.event_cursor, &Err(err_1)).await;

        let batch_1 = collect_until(sub, reconcile_1.sequence.as_u64()).await;
        let types_1: Vec<_> = batch_1
            .iter()
            .filter(|ev| ev.aggregate_id == admission_1.unit.id())
            .map(|ev| ev.event_type.as_str())
            .collect();
        assert_eq!(
            types_1,
            [
                "InvocationAdmitted",
                "InvocationWorkerLaunchPrepared",
                "InvocationStarted",
                "InvocationReconciling",
            ]
        );
        assert_eq!(
            *last_published_seq.lock().await,
            Some((reconcile_1.stream_id, reconcile_1.sequence.as_u64()))
        );
    }

    async fn verify_unconfirmed_exit_case(
        store: &Arc<UnleashStore>,
        task: &SchedulerTask,
        sub: &mut InternalEventSubscription,
        last_published_seq: &AsyncMutex<Option<(unleash_domain::StreamId, u64)>>,
        object: unleash_domain::Sha256Digest,
    ) {
        let (admission_2, reconcile_2) = blocking({
            let store = Arc::clone(store);
            move || {
                observe(&store, object);
                let snap = store.execution_admission_snapshot(POOL).unwrap();
                let mut inputs = ExecutionSchedulingInputs::default();
                inputs.budgets.insert(unit(2), Vec::new());
                let (AdmissionOutcome::Admitted(admission_2), _) =
                    schedule_execution(&store, POOL, snap.token, inputs).unwrap()
                else {
                    unreachable!("unit(2) doit être admise");
                };
                let (prep_2, _) = store
                    .claim_invocation_worker((*admission_2).clone())
                    .unwrap();
                let daemon = store.daemon_state().unwrap();
                let obs_2 = WorkerProcessObservation {
                    pid: std::process::id(),
                    owner_uid: effective_uid(),
                    boot_identity: daemon.boot_identity,
                    start_identity: "e1-unconfirmed-exit".to_owned(),
                };
                let start_2 = store
                    .commit_invocation_worker_running(prep_2.clone(), obs_2.clone())
                    .unwrap();
                let reconcile_2 = store
                    .record_invocation_worker_continuation_lost(prep_2, start_2, obs_2, false)
                    .unwrap();
                (admission_2, reconcile_2)
            }
        })
        .await;
        publish_admitted_step_events(
            task,
            admission_2.event_cursor,
            &Err(WorkerLaunchError::ProcessExitUnconfirmed),
        )
        .await;

        let batch_2 = collect_until(sub, reconcile_2.sequence.as_u64()).await;
        let rec_2: Vec<_> = batch_2
            .iter()
            .filter(|ev| ev.aggregate_id == admission_2.unit.id())
            .collect();
        assert_eq!(
            rec_2
                .iter()
                .map(|ev| ev.event_type.as_str())
                .collect::<Vec<_>>(),
            [
                "InvocationAdmitted",
                "InvocationWorkerLaunchPrepared",
                "InvocationStarted",
                "InvocationReconciling",
            ]
        );
        assert_eq!(
            rec_2.last().unwrap().payload.get("process_exit_observed"),
            Some(&serde_json::json!(false))
        );
        assert_eq!(
            *last_published_seq.lock().await,
            Some((reconcile_2.stream_id, reconcile_2.sequence.as_u64()))
        );
    }

    #[tokio::test]
    async fn t_e1_post_start_continuation_lost_publishes_invocation_reconciling() {
        let dir = local_test_dir("e1-continuation-lost-publish").unwrap();
        let (store, admission_1, object) = open_e1_test_store(dir.path().to_path_buf()).await;
        let floor = admission_1.event_cursor.sequence.as_u64().saturating_sub(1);

        let subscriptions = SubscriptionHub::new(32);
        let mut sub = subscriptions.observe_internal();
        let last_published_seq = Arc::new(AsyncMutex::new(Some((
            admission_1.event_cursor.stream_id,
            floor,
        ))));
        let (_drain_tx, draining) = watch::channel(false);
        let task = SchedulerTask {
            store: Arc::clone(&store),
            subscriptions: Arc::clone(&subscriptions),
            last_published_seq: Arc::clone(&last_published_seq),
            activity: BrokerActivity::new(),
            draining,
            mode: Arc::new(RwLock::new(DaemonMode::Ready)),
            unusable_reported: None,
            checkpoint_port: Arc::new(
                crate::execution_scheduler::DefaultCheckpointExecutorPort::default(),
            ),
        };

        verify_continuation_unknown_case(&store, &task, &mut sub, &last_published_seq, admission_1)
            .await;
        verify_unconfirmed_exit_case(&store, &task, &mut sub, &last_published_seq, object).await;

        drop(task);
        drop(sub);
        blocking(move || {
            Arc::try_unwrap(store).ok().unwrap().shutdown().unwrap();
        })
        .await;
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Témoin live daemon FUN-007 vérifiant checkpoint + wake_scheduler + réadmission unique worker 2"
    )]
    mod fun007_live_tests {
        use crate::workflow_run;

        use std::os::unix::fs::PermissionsExt;
        use std::path::{Path, PathBuf};
        use std::time::Duration;

        use rusqlite::Connection;
        use serde::Deserialize;
        use serde_json::{Map, Value, json};
        use unleash_client::{ClientConfig, UnleashClient};
        use unleash_domain::{
            ActorId, AgentId, AgentLevel, AuthorityGeneration, CommandId, DaemonEpoch, DaemonMode,
            Fence, InvocationId, LeaseId, MissionId, ProjectId, RequestId, ReservationId, Revision,
            RunId, Sha256Digest, WaitReason,
        };
        use unleash_platform::{
            PlatformError, current_boot_identity, effective_uid, inspect_process_identity,
        };
        use unleash_protocol::dto::GetOverviewResponse;
        use unleash_protocol::{
            ClientKind, CommandEnvelope, ProtocolVersion, QueryEnvelope, ReceiptState,
        };
        use unleash_store::{
            AdmissionUnit, ExecutionCheckpointObservation, ExecutionPoolParams,
            PrepareObjectRequest, PublishObjectReferenceRequest, StoreConfig, UnleashStore,
            WriteCriticality,
        };
        use unleash_testkit::local_test_dir;
        use uuid::Uuid;

        use crate::{DaemonConfig, DaemonStartOutcome, UnleashDaemon};

        const WORKER_1: AgentId = AgentId::from_u128(0xF707_0001);
        const WORKER_2: AgentId = AgentId::from_u128(0xF707_0002);
        const MISSION_1: MissionId = MissionId::from_u128(0xF707_1001);
        const MISSION_2: MissionId = MissionId::from_u128(0xF707_2001);
        const RUN_2: RunId = RunId::from_u128(0xF707_2002);
        const PROFILE_ID: Uuid = Uuid::from_u128(0xF707_3001);
        const OP_TIMEOUT: Duration = Duration::from_secs(12);

        #[derive(Debug, Deserialize)]
        struct InvAttemptView {
            state: String,
            daemon_epoch: u64,
            fence: u64,
        }

        #[derive(Debug, Deserialize)]
        struct InvView {
            state: String,
            revision: u64,
            attempts: Vec<InvAttemptView>,
        }

        struct PidCleanupGuard {
            marker_file: PathBuf,
        }

        impl Drop for PidCleanupGuard {
            fn drop(&mut self) {
                if let Ok(raw) = std::fs::read_to_string(&self.marker_file)
                    && let Ok(pid) = raw.trim().parse::<u32>()
                    && let Ok(id) = inspect_process_identity(pid)
                    && unleash_platform::verify_process_identity(&id).is_ok()
                {
                    let _ = std::process::Command::new("/bin/kill")
                        .args(["-KILL", &pid.to_string()])
                        .status();
                }
            }
        }

        fn find_python3() -> PathBuf {
            for candidate in [
                "/usr/bin/python3",
                "/usr/local/bin/python3",
                "/bin/python3",
                "python3",
            ] {
                let p = Path::new(candidate);
                if p.is_absolute() && p.is_file() {
                    return p.to_path_buf();
                }
            }
            PathBuf::from("python3")
        }

        fn write_worker_script(path: &Path, eof_immediately: bool, started_marker: &Path) {
            let py = find_python3();
            let mode_str = if eof_immediately {
                "eof_exit_0"
            } else {
                "wait_drain"
            };
            let script = format!(
                r#"#!{py}
import hashlib, json, os, struct, sys

MODE = {mode:?}
STARTED_MARKER = {started:?}

def read_frame():
    hdr = sys.stdin.buffer.read(4)
    if not hdr or len(hdr) < 4:
        return None
    (length,) = struct.unpack(">I", hdr)
    payload = sys.stdin.buffer.read(length)
    return None if len(payload) < length else json.loads(payload.decode("utf-8"))

def write_frame(obj):
    data = json.dumps(obj, separators=(",", ":")).encode("utf-8")
    sys.stdout.buffer.write(struct.pack(">I", len(data)) + data)
    sys.stdout.buffer.flush()

def canonical_digest(obj):
    raw = json.dumps(obj, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode("utf-8")
    return "sha256:" + hashlib.sha256(raw).hexdigest()

bootstrap = read_frame()
if bootstrap is None:
    sys.exit(0)
wv = bootstrap["wire_version"]
binding = bootstrap["binding"]
pid = os.getpid()
write_frame({{"wire_version": wv, "kind": "ready", "pid": pid, "binding": binding}})
permit = read_frame()
if permit is None:
    sys.exit(0)
ack = {{"wire_version": wv, "kind": "activated", "pid": pid, "binding": binding}}
if "workflow_task" in permit:
    ack["workflow_task_digest"] = canonical_digest(permit["workflow_task"])
if "entry_skill" in permit:
    ack["entry_skill_pin_digest"] = canonical_digest(permit["entry_skill"]["pin"])
write_frame(ack)

tmp = STARTED_MARKER + ".tmp"
with open(tmp, "w") as f:
    f.write(str(pid))
os.replace(tmp, STARTED_MARKER)

if MODE == "eof_exit_0":
    sys.stdout.buffer.close()
    sys.exit(0)
while sys.stdin.buffer.read(1):
    pass
sys.exit(0)
"#,
                py = py.display(),
                mode = mode_str,
                started = started_marker.to_string_lossy().as_ref(),
            );
            std::fs::write(path, script).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }

        fn store_cfg(data: &Path) -> StoreConfig {
            let mut config = StoreConfig::new(data);
            config.owner_uid = effective_uid();
            current_boot_identity()
                .unwrap()
                .as_str()
                .clone_into(&mut config.boot_identity);
            config
        }

        fn cmd_env(
            auth: AuthorityGeneration,
            seq: &mut u128,
            project_id: Option<ProjectId>,
            aggregate_id: Uuid,
            expected_revision: Revision,
            verb: &str,
            payload: Value,
        ) -> CommandEnvelope {
            *seq += 1;
            let id = *seq;
            CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(id),
                command_id: CommandId::from_u128(id),
                authority_generation: auth,
                actor_ref: None,
                project_id,
                aggregate_id,
                expected_revision,
                command_type: verb.to_owned(),
                payload: match payload {
                    Value::Object(m) => m,
                    _ => Map::new(),
                },
            }
        }

        fn qry_env(
            seq: &mut u128,
            project_id: Option<ProjectId>,
            query_type: &str,
            payload: Value,
        ) -> QueryEnvelope {
            *seq += 1;
            QueryEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(*seq),
                query_type: query_type.to_owned(),
                project_id,
                payload: match payload {
                    Value::Object(m) => m,
                    _ => Map::new(),
                },
            }
        }

        async fn wait_inv_state(
            client: &mut UnleashClient,
            project_id: ProjectId,
            inv_id: InvocationId,
            expected_state: &str,
            seq: &mut u128,
        ) -> InvView {
            tokio::time::timeout(OP_TIMEOUT, async {
                loop {
                    let res = client
                        .query(&qry_env(
                            seq,
                            Some(project_id),
                            "GetInvocation",
                            json!({ "invocation_id": inv_id }),
                        ))
                        .await
                        .unwrap();
                    let proj: InvView = serde_json::from_value(res.result).unwrap();
                    if proj.state == expected_state {
                        return proj;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap()
        }

        async fn wait_marker(marker: &Path) -> u32 {
            tokio::time::timeout(OP_TIMEOUT, async {
                loop {
                    if let Ok(raw) = std::fs::read_to_string(marker)
                        && let Ok(pid) = raw.trim().parse::<u32>()
                    {
                        return pid;
                    }
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }
            })
            .await
            .unwrap()
        }

        fn seed_single_seat_store(data: &Path) -> (ProjectId, String) {
            let actor = ActorId::new(format!("uid:{}", effective_uid())).unwrap();
            let (fixture, _, _) = workflow_run::prepare_with_role(
                store_cfg(data),
                actor,
                AgentLevel::N,
                |_, _, _| {},
                |role| {
                    *role.pointer_mut("/scope_policy/worktree_required").unwrap() = json!(false);
                },
            );
            let ids = std::sync::Arc::clone(&fixture.store.config().id_generator);
            fixture
                .store
                .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
                    unleash_store::ensure_global_execution_pool_tx(tx, ids.as_ref())
                })
                .unwrap();
            let pool_id = fixture.store.global_execution_pool_id().unwrap();
            fixture
                .store
                .configure_execution_pool(ExecutionPoolParams {
                    pool_id,
                    requested_limit: 1,
                    ..ExecutionPoolParams::default()
                })
                .unwrap();
            let def_hash: String = fixture
                .store
                .read_snapshot(|db, _| {
                    Ok(db.query_row(
                        "SELECT content_hash FROM workflow_versions WHERE workflow_version_id = ?1",
                        [workflow_run::PUBLISHED],
                        |r| r.get(0),
                    )?)
                })
                .unwrap();
            let proj = fixture
                .envelope(
                    21,
                    workflow_run::RUN.as_uuid(),
                    Revision::INITIAL,
                    "CreateRun",
                )
                .project_id
                .unwrap();
            fixture.store.shutdown().unwrap();
            (proj, def_hash)
        }

        async fn assign_and_start_mission_agent(
            client: &mut UnleashClient,
            store: &UnleashStore,
            auth: AuthorityGeneration,
            seq: &mut u128,
            project_id: ProjectId,
            def_digest: &str,
            ids: (MissionId, RunId, AgentId),
        ) -> InvocationId {
            let (mission_id, run_id, agent_id) = ids;
            let mandate = client
                .send_command(&cmd_env(
                    auth,
                    seq,
                    Some(project_id),
                    mission_id.as_uuid(),
                    Revision::INITIAL,
                    "AssignMission",
                    json!({
                        "completion_policy": "mechanical",
                        "scopes": { "implementation": { "kind": "project", "revision": 1 } }
                    }),
                ))
                .await
                .unwrap();
            let scope_ref = mandate
                .result_ref
                .unwrap()
                .strip_prefix("mission-scope:")
                .unwrap()
                .to_owned();
            let cr = client
                .send_command(&cmd_env(
                    auth,
                    seq,
                    Some(project_id),
                    run_id.as_uuid(),
                    Revision::INITIAL,
                    "CreateRun",
                    json!({
                        "mission_id": mission_id,
                        "scope_ref": scope_ref,
                        "source": {
                            "kind": "workflow_version",
                            "id": "workflow.merge-only",
                            "version": 1,
                            "digest": def_digest,
                        },
                        "purpose": "operational",
                        "selection_reason": "fun007 live wakeup check"
                    }),
                ))
                .await
                .unwrap();
            assert_eq!(cr.state, ReceiptState::Completed);
            client
                .send_command(&cmd_env(
                    auth,
                    seq,
                    Some(project_id),
                    run_id.as_uuid(),
                    Revision::new(1),
                    "StartRun",
                    json!({}),
                ))
                .await
                .unwrap();
            let task_id_str: String = store
                .read_snapshot(|db, _| {
                    Ok(db.query_row(
                        "SELECT task_id FROM tasks WHERE run_id = ?1 LIMIT 1",
                        [run_id.to_string()],
                        |r| r.get(0),
                    )?)
                })
                .unwrap();
            let task_id: Uuid = task_id_str.parse().unwrap();
            client
                .send_command(&cmd_env(
                    auth,
                    seq,
                    Some(project_id),
                    agent_id.as_uuid(),
                    Revision::INITIAL,
                    "CreateAgent",
                    json!({
                        "mission_id": mission_id,
                        "mission_revision": mandate.new_revision,
                        "task_id": task_id,
                        "task_revision": 1
                    }),
                ))
                .await
                .unwrap();
            let assign = client
                .send_command(&cmd_env(
                    auth,
                    seq,
                    Some(project_id),
                    task_id,
                    Revision::new(1),
                    "AssignTask",
                    json!({ "agent_id": agent_id }),
                ))
                .await
                .unwrap();
            assign
                .result_ref
                .unwrap()
                .strip_prefix("invocation:")
                .unwrap()
                .parse()
                .unwrap()
        }

        async fn configure_zero_call_settings(
            client: &mut UnleashClient,
            auth: AuthorityGeneration,
            seq: &mut u128,
            project_id: ProjectId,
        ) {
            client
                .send_command(&cmd_env(
                    auth,
                    seq,
                    Some(project_id),
                    PROFILE_ID,
                    Revision::INITIAL,
                    "SetProviderProfile",
                    json!({
                        "provider_kind": "lmstudio",
                        "dialect": { "kind": "openai_chat_completions", "version": 1 },
                        "endpoint": "http://127.0.0.1:9/v1",
                        "model": "workflow-fixture-local-1",
                        "locality": "local_only",
                        "server_management": "user_managed",
                        "auth": { "kind": "none" },
                        "pricing": { "kind": "none_local" },
                        "limits": {
                            "max_inflight": 1, "connect_timeout_ms": 2000, "queue_timeout_ms": 1000,
                            "load_timeout_ms": 180_000, "first_token_timeout_ms": 60_000,
                            "generation_timeout_ms": 300_000
                        },
                        "declared_capabilities": ["text"]
                    }),
                ))
                .await
                .unwrap();
            let prof_q = client
                .query(&qry_env(
                    seq,
                    Some(project_id),
                    "GetProviderProfile",
                    json!({ "profile_id": PROFILE_ID, "profile_version": 1 }),
                ))
                .await
                .unwrap()
                .result;
            let pref = json!({
                "profile_id": PROFILE_ID,
                "profile_version": 1,
                "digest": prof_q.get("configuration_digest").cloned().unwrap_or(Value::Null),
            });
            let scope = json!({ "kind": "project", "owner_id": project_id });
            client
                .send_command(&cmd_env(
                    auth,
                    seq,
                    Some(project_id),
                    project_id.as_uuid(),
                    Revision::INITIAL,
                    "SetSettings",
                    json!({
                        "scope_kind": "project",
                        "scope_id": project_id,
                        "patch": {
                            "model_selection_binding": {
                                "operation": "upsert",
                                "configuration_scope": scope,
                                "skill_ref": { "skill_id": "skill.fixture", "skill_version": 1, "skill_scope": scope },
                                "preferred_profile_ref": pref,
                            },
                            "model_policy_version": {
                                "operation": "publish",
                                "policy_id": "policy.fixture",
                                "allowed_profiles": [pref],
                                "allowed_capabilities": ["text"],
                                "fallback_profiles": [],
                                "limits": { "max_llm_calls": 0, "max_output_tokens": 0, "max_cost_microusd": 0, "max_duration_seconds": 60 },
                            }
                        }
                    }),
                ))
                .await
                .unwrap();
        }

        fn record_four_checkpoint_proofs(
            store: &UnleashStore,
            inv_id: InvocationId,
            inv_proj: &InvView,
            auth: AuthorityGeneration,
        ) -> ReservationId {
            let (res_id, lease_id, boot_identity): (ReservationId, LeaseId, String) = store
                .read_snapshot(|conn, _| {
                    let res_s: String = conn.query_row(
                        "SELECT c.reservation_id
                         FROM capacity_reservations c
                         JOIN execution_reservation_owners o ON o.reservation_id = c.reservation_id
                         WHERE o.invocation_id = ?1 AND c.state IN ('held', 'reconciling')
                         ORDER BY c.created_at_ms DESC LIMIT 1",
                        [inv_id.to_string()],
                        |r| r.get(0),
                    )?;
                    let lease_s: String = conn.query_row(
                        "SELECT lease_id FROM resource_leases
                         WHERE owner_type = 'agent_invocation' AND owner_id = ?1 AND state != 'released'
                         ORDER BY rowid DESC LIMIT 1",
                        [inv_id.to_string()],
                        |r| r.get(0),
                    )?;
                    let boot: String = conn.query_row(
                        "SELECT boot_identity FROM daemon_state WHERE singleton = 1",
                        [],
                        |r| r.get(0),
                    )?;
                    Ok((res_s.parse()?, lease_s.parse()?, boot))
                })
                .unwrap();
            let ev_bytes = br#"{"proof":"fun007-live"}"#;
            let ev_hash = Sha256Digest::from_bytes(ev_bytes);
            let prep = store
                .prepare_object(PrepareObjectRequest {
                    object_hash: ev_hash,
                    byte_length: ev_bytes.len() as u64,
                    media_type: "application/json".to_owned(),
                    owner_kind: "evidence".to_owned(),
                    owner_id: "audit:fun007-live".to_owned(),
                })
                .unwrap();
            store.write_prepared_object_bytes(&prep, ev_bytes).unwrap();
            store
                .publish_object_reference(PublishObjectReferenceRequest {
                    object_hash: ev_hash,
                    pin_id: prep.pin_id,
                    object_generation: prep.object_generation,
                    owner_kind: "evidence".to_owned(),
                    owner_id: "audit:fun007-live".to_owned(),
                    source_field: "proof".to_owned(),
                })
                .unwrap();
            let first_attempt = inv_proj.attempts.first().unwrap();
            let obs = ExecutionCheckpointObservation {
                reservation_id: res_id,
                unit: AdmissionUnit::Invocation(inv_id),
                unit_revision: Revision::new(inv_proj.revision),
                lease_id,
                authority_generation: auth,
                daemon_epoch: DaemonEpoch::new(first_attempt.daemon_epoch),
                fence: Fence::new(first_attempt.fence),
                boot_identity,
                checkpoint_published: Uuid::from_u128(0xF707_E001),
                local_model_quiescent: Uuid::from_u128(0xF707_E002),
                continuation_neutralized: Uuid::from_u128(0xF707_E003),
                resources_disposed: Uuid::from_u128(0xF707_E004),
            };
            let obs_c = obs.clone();
            store
                .execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
                    tx.execute(
                        "INSERT OR IGNORE INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
                         VALUES('audit-fun007-live', 'service', 'service:audit-fun007-live', 'active', ?1)",
                        [now.as_i64()],
                    )?;
                    for (role, ev_id) in [
                        ("checkpoint-published", obs_c.checkpoint_published),
                        ("local-model-quiescent", obs_c.local_model_quiescent),
                        ("continuation-neutralized", obs_c.continuation_neutralized),
                        ("resources-disposed", obs_c.resources_disposed),
                    ] {
                        tx.execute(
                            "INSERT INTO evidence(evidence_id, kind, snapshot_ref, object_hash, producer_id, observed_at_ms, schema_version, availability)
                             VALUES(?1, 'observation', ?2, ?3, 'audit-fun007-live', ?4, 1, 'available')",
                            rusqlite::params![ev_id.to_string(), obs_c.evidence_binding(role), ev_hash.to_string(), now.as_i64()],
                        )?;
                    }
                    Ok(())
                })
                .unwrap();
            store.record_execution_checkpoint(obs).unwrap();
            res_id
        }

        #[tokio::test]
        async fn t_fun007_live_daemon_eof_reconciling_checkpoint_release_wakes_queued_worker_once()
        {
            let dir = local_test_dir("fun007-live-wake").unwrap();
            let data = dir.path().join("data");
            let rdv = dir.path().join("rdv");
            std::fs::create_dir_all(&data).unwrap();
            std::fs::create_dir_all(&rdv).unwrap();
            std::fs::set_permissions(&rdv, std::fs::Permissions::from_mode(0o700)).unwrap();

            let started1 = dir.path().join("w1.started");
            let started2 = dir.path().join("w2.started");
            let script1 = dir.path().join("w1_eof.py");
            let script2 = dir.path().join("w2_drain.py");
            write_worker_script(&script1, true, &started1);
            write_worker_script(&script2, false, &started2);
            let _g1 = PidCleanupGuard {
                marker_file: started1.clone(),
            };
            let _g2 = PidCleanupGuard {
                marker_file: started2.clone(),
            };

            let data_seed = data.clone();
            let (project_id, def_digest) =
                tokio::task::spawn_blocking(move || seed_single_seat_store(&data_seed))
                    .await
                    .unwrap();

            let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(DaemonConfig {
                data_root: Some(data),
                rendezvous_dir: Some(rdv),
                ..DaemonConfig::default()
            })
            .await
            .unwrap() else {
                panic!("expected daemon started");
            };
            handle.wait_ready().await.unwrap();

            let mut cli = UnleashClient::connect(ClientConfig::new(
                handle.socket_path().to_path_buf(),
                ClientKind::Cli,
                "fun007-live",
            ))
            .await
            .unwrap();
            let auth = cli.hello().authority_generation;
            let mut seq = 0x9000_u128;
            let runtime = handle.test_runtime_state();
            let store = std::sync::Arc::clone(&runtime.store);

            configure_zero_call_settings(&mut cli, auth, &mut seq, project_id).await;
            let inv1 = assign_and_start_mission_agent(
                &mut cli,
                &store,
                auth,
                &mut seq,
                project_id,
                &def_digest,
                (MISSION_1, workflow_run::RUN, WORKER_1),
            )
            .await;
            let inv2 = assign_and_start_mission_agent(
                &mut cli,
                &store,
                auth,
                &mut seq,
                project_id,
                &def_digest,
                (MISSION_2, RUN_2, WORKER_2),
            )
            .await;

            assert!(handle.select_packaged_worker(script1));
            let _p1 = wait_marker(&started1).await;
            let inv1_rec =
                wait_inv_state(&mut cli, project_id, inv1, "reconciling", &mut seq).await;
            assert_eq!(inv1_rec.attempts.len(), 1);
            assert_eq!(inv1_rec.attempts.first().unwrap().state, "reconciling");

            // While inv1 is reconciling in the 1-seat pool, switching script and waking scheduler MUST NOT admit inv2!
            assert!(handle.select_packaged_worker(script2));
            let (sent_after_switch, mut done_rx) = runtime.scheduler_progress();
            tokio::time::timeout(
                OP_TIMEOUT,
                done_rx.wait_for(|done| *done >= sent_after_switch),
            )
            .await
            .unwrap()
            .unwrap();
            assert!(
                !started2.exists(),
                "inv2 must stay queued while inv1 holds the seat reconciling"
            );
            let inv2_queued = wait_inv_state(&mut cli, project_id, inv2, "queued", &mut seq).await;
            assert!(inv2_queued.attempts.is_empty());

            let (res_id, missing_proof_err) = {
                let s = std::sync::Arc::clone(&store);
                tokio::task::spawn_blocking(move || {
                    let conn = Connection::open(s.config().db_path.clone()).unwrap();
                    let rs: String = conn
                        .query_row(
                            "SELECT reservation_id FROM execution_reservation_owners WHERE invocation_id = ?1 ORDER BY rowid DESC LIMIT 1",
                            [inv1.to_string()],
                            |r| r.get(0),
                        )
                        .unwrap();
                    let rid: ReservationId = rs.parse().unwrap();
                    let err = s
                        .complete_execution_checkpoint(rid, WaitReason::WaitingOwner)
                        .is_err();
                    (rid, err)
                })
                .await
                .unwrap()
            };
            assert!(missing_proof_err, "checkpoint without 4 proofs must fail");

            let recorded_res = {
                let s = std::sync::Arc::clone(&store);
                tokio::task::spawn_blocking(move || {
                    record_four_checkpoint_proofs(&s, inv1, &inv1_rec, auth)
                })
                .await
                .unwrap()
            };
            assert_eq!(recorded_res, res_id);

            // COMPLETE CHECKPOINT IN THE LIVE DAEMON -> wake_scheduler MUST admit queued Worker 2 ONCE!
            handle
                .complete_execution_checkpoint(res_id, WaitReason::WaitingOwner)
                .await
                .unwrap();

            let inv1_done =
                wait_inv_state(&mut cli, project_id, inv1, "waiting_durable", &mut seq).await;
            assert_eq!(inv1_done.attempts.len(), 1, "inv1 must never retry");
            let p2 = wait_marker(&started2).await;
            assert!(matches!(
                inspect_process_identity(p2),
                Ok(_) | Err(PlatformError::ProcessNotFound { .. })
            ));
            let inv2_running =
                wait_inv_state(&mut cli, project_id, inv2, "running", &mut seq).await;
            assert_eq!(
                inv2_running.attempts.len(),
                1,
                "inv2 must be admitted once by live wake_scheduler"
            );

            let ov: GetOverviewResponse = serde_json::from_value(
                cli.query(&qry_env(&mut seq, None, "GetOverview", json!({})))
                    .await
                    .unwrap()
                    .result,
            )
            .unwrap();
            assert_eq!(ov.mode, DaemonMode::Ready);
            assert_eq!(ov.active_slots, 1);

            drop(store);
            drop(runtime);
            drop(cli);
            let report = handle
                .shutdown_graceful("fun007 live wake ok")
                .await
                .unwrap();
            assert_eq!(report.outcome, unleash_domain::StopOutcome::Complete);
        }
    }
}

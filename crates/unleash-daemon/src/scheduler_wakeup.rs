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

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use tokio::sync::{mpsc, watch};
use unleash_domain::DaemonMode;
use unleash_store::{AdmissionUnit, StoreError, UnleashStore};

use crate::broker_activity::{BrokerActivity, BrokerActivityGuard};
use crate::execution_scheduler::{ExecutionSchedulingInputs, schedule_prepared_invocations};
use crate::ipc::DaemonRuntimeState;
use crate::managed_workers::{ManagedWorkers, ScheduledTurn};
use crate::worker_launch::{InvocationWorkerStep, WorkerLaunchError};

/// Nombre maximal d'admissions d'un même tour : la borne dure du pool.
const MAX_ADMISSIONS_PER_TURN: usize = 50;
/// Nombre maximal de tours périmés consécutifs avant de rendre la main au prochain réveil.
const MAX_STALE_TURNS: u8 = 8;
/// Nombre maximal de nouveaux essais automatiques après une erreur transitoire.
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

impl SchedulerWakeup {
    /// Retient le worker empaqueté choisi par le runtime hôte.
    pub(crate) fn select_packaged_worker(&self, executable: PathBuf) {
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
        if self.current_mode() != DaemonMode::Ready || *self.drain_started_tx.borrow() {
            return;
        }
        let wakeup = self.invocation_workers.wakeup();
        wakeup.wake_or_restart(|wakes, loop_id| {
            let runtime = tokio::runtime::Handle::try_current().ok()?;
            let task = SchedulerTask {
                store: Arc::clone(&self.store),
                subscriptions: Arc::clone(&self.subscriptions),
                last_published_seq: Arc::clone(&self.last_published_seq),
                activity: Arc::clone(&self.broker_activity),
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
        if transient_retries >= MAX_TRANSIENT_RETRIES || !task.accepting() {
            transient_retries = 0;
            continue;
        }
        transient_retries += 1;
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

/// Conduit les tours jusqu'à ce que le pool ne donne plus d'unité à ce contrôleur.
async fn run_turn(task: &mut SchedulerTask, workers: &ManagedWorkers) -> TurnOutcome {
    if !task.accepting() {
        return TurnOutcome {
            keep_running: true,
            retry_needed: false,
        };
    }
    let Some(executable) = workers.wakeup().packaged_worker() else {
        return TurnOutcome {
            keep_running: true,
            retry_needed: false,
        };
    };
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
        return TurnOutcome {
            keep_running: true,
            retry_needed: false,
        };
    }
    task.unusable_reported = None;
    let Some(activity) = task.activity.admit() else {
        return TurnOutcome {
            keep_running: false,
            retry_needed: false,
        };
    };
    let retry_needed = execute_turn_loop(task, workers, &executable, Arc::new(activity)).await;
    TurnOutcome {
        keep_running: true,
        retry_needed,
    }
}

async fn fetch_prepared_turn(
    task: &SchedulerTask,
    activity: &Arc<BrokerActivityGuard>,
    retry_needed: &mut bool,
) -> Option<ScheduledTurn> {
    let store = Arc::clone(&task.store);
    let guard = Arc::clone(activity);
    let broker = Arc::clone(&task.activity);
    let prepared = tokio::task::spawn_blocking(move || {
        let _guard = guard;
        prepare_turn(&store, &broker)
    })
    .await;
    match prepared {
        Ok(Ok(prepared)) => {
            *retry_needed |= prepared.retry_needed;
            prepared.turn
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
            None
        }
        Err(error) => {
            *retry_needed = true;
            tracing::warn!(%error, "Préparation du tour automatique interrompue");
            None
        }
    }
}

async fn execute_turn_loop(
    task: &SchedulerTask,
    workers: &ManagedWorkers,
    executable: &Path,
    activity: Arc<BrokerActivityGuard>,
) -> bool {
    let mut admissions = 0_usize;
    let mut stale = 0_u8;
    let mut retry_needed = false;
    while admissions < MAX_ADMISSIONS_PER_TURN && stale < MAX_STALE_TURNS {
        if !task.accepting() {
            break;
        }
        let Some(prepared) = fetch_prepared_turn(task, &activity, &mut retry_needed).await else {
            break;
        };
        let candidats: Vec<_> = prepared
            .inputs
            .budgets
            .keys()
            .copied()
            .map(AdmissionUnit::id)
            .collect();
        let step = workers
            .schedule_with(
                prepared,
                Arc::clone(&task.store),
                executable,
                task.draining.clone(),
            )
            .await;
        match step {
            Ok(InvocationWorkerStep::Admitted { admission, start }) => {
                admissions += 1;
                let cursor = match &start {
                    Ok((cursor, _)) => *cursor,
                    Err(
                        WorkerLaunchError::ContinuationUnknown { start_cursor }
                        | WorkerLaunchError::ContinuationNotRecorded { start_cursor },
                    ) => *start_cursor,
                    Err(_) => admission.event_cursor,
                };
                crate::ipc::publish_committed_events_ordered_with(
                    &task.store,
                    &task.subscriptions,
                    &task.last_published_seq,
                    cursor.stream_id,
                    cursor.sequence.as_u64(),
                    1,
                    &[],
                )
                .await;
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
            Ok(InvocationWorkerStep::Deferred(_)) => break,
            Err(WorkerLaunchError::Admission(StoreError::RevisionConflict { .. })) => {
                stale += 1;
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

/// Prépare les comptes durables de chaque affectation en file et renouvelle les attestations.
///
/// Une affectation retient une politique à zéro appel : son plan est explicitement vide
/// et le writer vérifie sa preuve avant le bail. Après une reprise, une expiration ou un
/// changement de ses entrées, l'attestation manque : le tour la renouvelle par
/// l'observateur interne, sauf lorsque l'observateur propre à l'affectation travaille
/// déjà. Les autres unités restent sans plan : ce contrôleur ne les admet pas, leur
/// classe et leur rang sont conservés par la politique.
fn prepare_turn(
    store: &UnleashStore,
    activity: &BrokerActivity,
) -> Result<PreparedTurn, StoreError> {
    let pool = store.global_execution_pool_id()?;
    let before = store.execution_admission_snapshot(pool)?;
    let mut renewed = false;
    let mut retry_needed = false;
    for candidate in &before.queued {
        let AdmissionUnit::Invocation(invocation) = candidate.unit else {
            continue;
        };
        if candidate.eligibility_evidence.is_some()
            || activity.assignment_observation_pending(invocation)
        {
            continue;
        }
        match store.observe_invocation_admission_eligibility(invocation) {
            Ok(Some(_)) => renewed = true,
            Ok(None) => {}
            Err(error) => {
                if is_retryable_observation_error(&error) {
                    retry_needed = true;
                }
                tracing::debug!(
                    %invocation,
                    code = %error.error_code(),
                    reason = ?error.reason_code(),
                    retry_needed,
                    "Observation d'une invocation en attente impossible"
                );
            }
        }
    }
    let assignments = store.queued_task_assignments()?;
    if assignments.is_empty() {
        return Ok(PreparedTurn {
            turn: None,
            retry_needed,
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
    Ok(PreparedTurn {
        turn: Some(ScheduledTurn {
            turn: schedule_prepared_invocations,
            pool,
            token: snapshot.token,
            inputs,
        }),
        retry_needed,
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

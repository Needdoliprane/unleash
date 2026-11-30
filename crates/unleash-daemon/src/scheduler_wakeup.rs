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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use tokio::sync::{mpsc, watch};
use unleash_domain::DaemonMode;
use unleash_store::{AdmissionUnit, StoreError, UnleashStore};

use crate::broker_activity::BrokerActivity;
use crate::execution_scheduler::{ExecutionSchedulingInputs, schedule_prepared_invocations};
use crate::ipc::DaemonRuntimeState;
use crate::managed_workers::{ManagedWorkers, ScheduledTurn};
use crate::worker_launch::{InvocationWorkerStep, WorkerLaunchError};

/// Nombre maximal d'admissions d'un même tour : la borne dure du pool.
const MAX_ADMISSIONS_PER_TURN: usize = 50;
/// Nombre maximal de tours périmés consécutifs avant de rendre la main au prochain réveil.
const MAX_STALE_TURNS: u8 = 8;

/// Réveil du tour d'ordonnancement pour une incarnation du daemon.
///
/// La bibliothèque ne sélectionne aucun worker : le runtime hôte qui embarque le
/// daemon le désigne en Rust, sans chemin piloté par l'IPC ou l'environnement.
pub(crate) struct SchedulerWakeup {
    packaged_worker: Mutex<Option<PathBuf>>,
    /// Récepteur des réveils, remis à la tâche du tour lors de son seul lancement.
    receiver: Mutex<Option<mpsc::Receiver<()>>>,
    /// Signal borné à un réveil en attente : les signaux concurrents se confondent,
    /// aucun n'est perdu quand un tour est déjà en cours.
    wakes: mpsc::Sender<()>,
    /// Réveils acceptés ; chacun porte exactement un tour.
    sent: AtomicU64,
    /// Nombre de tours achevés ; les témoins y attendent la fin d'un tour déclenché.
    turns: watch::Sender<u64>,
}

impl Default for SchedulerWakeup {
    fn default() -> Self {
        let (wakes, receiver) = mpsc::channel(1);
        let (turns, _) = watch::channel(0);
        Self {
            packaged_worker: Mutex::new(None),
            receiver: Mutex::new(Some(receiver)),
            wakes,
            sent: AtomicU64::new(0),
            turns,
        }
    }
}

impl SchedulerWakeup {
    /// Retient le worker empaqueté choisi par le runtime hôte.
    pub(crate) fn select_packaged_worker(&self, executable: PathBuf) {
        *self
            .packaged_worker
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(executable);
    }

    fn packaged_worker(&self) -> Option<PathBuf> {
        self.packaged_worker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Vrai dès que la tâche du tour a reçu le récepteur des réveils de cette incarnation.
    fn launched(&self) -> bool {
        self.receiver
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_none()
    }

    /// Remet le récepteur à une nouvelle tâche du tour, s'il n'a pas déjà été remis.
    fn start(&self, spawn: impl FnOnce(mpsc::Receiver<()>)) {
        let mut slot = self.receiver.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(wakes) = slot.take() {
            spawn(wakes);
        }
    }

    fn wake(&self) {
        if self.wakes.try_send(()).is_ok() {
            self.sent.fetch_add(1, Ordering::AcqRel);
        }
    }

    fn turn_done(&self) {
        self.turns
            .send_modify(|count| *count = count.wrapping_add(1));
    }
}

/// Ports que la tâche du tour retient pour une incarnation du daemon.
struct SchedulerTask {
    store: Arc<UnleashStore>,
    activity: Arc<BrokerActivity>,
    draining: watch::Receiver<bool>,
    mode: Arc<RwLock<DaemonMode>>,
    executable: PathBuf,
    /// L'absence d'un worker lançable est journalisée une fois par incarnation, pas par réveil.
    unusable_reported: AtomicBool,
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
    /// Un réveil survenu pendant un tour en déclenche un autre ; il ne porte aucun droit.
    pub(crate) fn wake_scheduler(&self) {
        let wakeup = self.invocation_workers.wakeup();
        let Some(executable) = wakeup.packaged_worker() else {
            return;
        };
        if self.current_mode() != DaemonMode::Ready {
            return;
        }
        if !wakeup.launched() {
            let Ok(runtime) = tokio::runtime::Handle::try_current() else {
                return;
            };
            let task = SchedulerTask {
                store: Arc::clone(&self.store),
                activity: Arc::clone(&self.broker_activity),
                draining: self.drain_started_tx.subscribe(),
                mode: Arc::clone(&self.mode),
                executable,
                unusable_reported: AtomicBool::new(false),
            };
            let workers = self.invocation_workers.clone();
            // La tâche est bornée par le signal de drainage : elle rend la main à l'arrêt.
            wakeup.start(|wakes| drop(runtime.spawn(run_scheduler(task, workers, wakes))));
        }
        wakeup.wake();
    }

    /// Réveils acceptés et tours achevés du tour automatique ; borne d'attente des témoins.
    #[cfg(test)]
    pub(crate) fn scheduler_progress(&self) -> (u64, watch::Receiver<u64>) {
        let wakeup = self.invocation_workers.wakeup();
        (
            wakeup.sent.load(Ordering::Acquire),
            wakeup.turns.subscribe(),
        )
    }
}

/// Attend un réveil ou l'arrêt, puis conduit un tour.
///
/// La tâche ne rend la main qu'au drainage ou quand le daemon ferme ses travaux en
/// processus : un réveil accepté trouve donc toujours sa tâche pour le porter.
async fn run_scheduler(
    mut task: SchedulerTask,
    workers: ManagedWorkers,
    mut wakes: mpsc::Receiver<()>,
) {
    loop {
        let woken = tokio::select! {
            biased;
            changed = task.draining.changed() => {
                let _ = changed;
                false
            }
            signal = wakes.recv() => signal.is_some(),
        };
        if !woken || *task.draining.borrow() {
            return;
        }
        let again = run_turn(&task, &workers).await;
        workers.wakeup().turn_done();
        if !again {
            return;
        }
    }
}

/// Conduit les tours jusqu'à ce que le pool ne donne plus d'unité à ce contrôleur.
///
/// Retourne `false` quand le daemon a fermé ses travaux en processus.
async fn run_turn(task: &SchedulerTask, workers: &ManagedWorkers) -> bool {
    if !task.accepting() {
        return true;
    }
    // REQ-AGENT-005 : sans worker lançable, aucune admission n'est engagée — l'affectation
    // attendrait une place qu'elle tiendrait sans pouvoir démarrer. Journalisé une fois.
    if !launchable(&task.executable) {
        if !task.unusable_reported.swap(true, Ordering::AcqRel) {
            tracing::warn!(
                worker = %task.executable.display(),
                "Worker d'invocation empaqueté absent ou non exécutable ; le tour automatique n'engage aucune admission"
            );
        }
        return true;
    }
    let Some(activity) = task.activity.admit() else {
        return false;
    };
    let activity = Arc::new(activity);
    let mut admissions = 0_usize;
    let mut stale = 0_u8;
    while admissions < MAX_ADMISSIONS_PER_TURN && stale < MAX_STALE_TURNS {
        if !task.accepting() {
            break;
        }
        let store = Arc::clone(&task.store);
        let guard = Arc::clone(&activity);
        let broker = Arc::clone(&task.activity);
        let prepared = tokio::task::spawn_blocking(move || {
            let _guard = guard;
            prepare_turn(&store, &broker)
        })
        .await;
        let prepared = match prepared {
            Ok(Ok(Some(prepared))) => prepared,
            Ok(Ok(None)) => break,
            Ok(Err(error)) => {
                tracing::debug!(
                    code = %error.error_code(),
                    reason = ?error.reason_code(),
                    "Préparation du tour automatique refusée"
                );
                break;
            }
            Err(error) => {
                tracing::warn!(%error, "Préparation du tour automatique interrompue");
                break;
            }
        };
        let candidats: Vec<_> = prepared
            .inputs
            .budgets
            .keys()
            .map(|unit| unit.id())
            .collect();
        let step = workers
            .schedule_with(
                prepared,
                Arc::clone(&task.store),
                &task.executable,
                task.draining.clone(),
            )
            .await;
        match step {
            Ok(InvocationWorkerStep::Admitted { admission, start }) => {
                admissions += 1;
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
                // Un réveil n'est jamais une autorisation : le refus est visible sans niveau `debug`.
                log_refusal(&error, &candidats);
                break;
            }
        }
    }
    true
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
) -> Result<Option<ScheduledTurn>, StoreError> {
    let pool = store.global_execution_pool_id()?;
    let before = store.execution_admission_snapshot(pool)?;
    let mut renewed = false;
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
            Err(error) => tracing::debug!(
                %invocation,
                code = %error.error_code(),
                reason = ?error.reason_code(),
                "Observation d'une invocation en attente impossible"
            ),
        }
    }
    let assignments = store.queued_task_assignments()?;
    if assignments.is_empty() {
        return Ok(None);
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
    Ok(Some(ScheduledTurn {
        turn: schedule_prepared_invocations,
        pool,
        token: snapshot.token,
        inputs,
    }))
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


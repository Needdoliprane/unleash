// SPDX-License-Identifier: Apache-2.0
//! Composition of the pure scheduling policy and the transactional admission port.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use unleash_domain::{
    AdmissionClass, AuthorityGeneration, DaemonEpoch, Fence, InvocationId, PoolId, ReservationId,
};
use unleash_protocol::{CommandEnvelope, EventCursor};
use unleash_scheduler::{
    ActiveExecution, AdmissionSnapshot, CheckpointEligibility, CheckpointRequest,
    ControlReserveMode, Decision, ExecutionUnit, ObservedCheckpoint, ProjectFairness,
    QueuedExecution, SchedulingSettings,
};
use unleash_store::{
    AdmissionDecision, AdmissionOutcome, AdmissionSnapshotToken, AdmissionUnit, AdmissionUrgency,
    BudgetReservationRequest, CallerAuthority, ExecutionAdmissionSnapshot, ExecutionContinuation,
    ManagedGenerationAdmission, RemoteGenerationAdmission,
    RemoteGenerationPreDispatchRefusalReason, StoreError, UnleashStore,
};
use uuid::Uuid;

/// Frontière sûre préemptible observée par un exécuteur sous son identité exacte (`ASTRA-033`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedSafeBoundary {
    /// Réservation exacte détenue.
    pub reservation_id: ReservationId,
    /// Lignée d'autorité observée.
    pub authority_generation: AuthorityGeneration,
    /// Époque daemon observée.
    pub daemon_epoch: DaemonEpoch,
    /// Fence monotone observé.
    pub fence: Fence,
    /// Éligibilité de checkpoint à cette frontière.
    pub eligibility: CheckpointEligibility,
}

/// Port d'observation des frontières préemptibles et de remise des demandes de checkpoint
/// au tour automatique (`ASTRA-033`).
pub trait CheckpointExecutorPort: Send + Sync {
    /// Retourne les frontières sûres actuellement observées pour les exécuteurs actifs.
    fn observe_safe_boundaries(&self) -> Vec<ObservedSafeBoundary>;

    /// Retourne la durée monotone écoulée depuis la demande de checkpoint si et seulement si
    /// elle a été journalisée dans la même `(authority_generation, daemon_epoch)`.
    fn observed_request_elapsed(
        &self,
        waiting_control: InvocationId,
        target: ReservationId,
        requested_authority: AuthorityGeneration,
        requested_epoch: DaemonEpoch,
        current_authority: AuthorityGeneration,
        current_epoch: DaemonEpoch,
    ) -> Option<Duration>;

    /// Remet à l'exécuteur cible une demande de checkpoint déjà journalisée dans `SQLite`.
    fn deliver_checkpoint_request(
        &self,
        request: CheckpointRequest,
        continuation: &ExecutionContinuation,
    );
}

/// Adaptateur monotone par défaut du daemon pour le suivi des frontières sûres et des
/// demandes de checkpoint dans l'incarnation courante (`ASTRA-033`).
#[derive(Debug, Default)]
pub struct DefaultCheckpointExecutorPort {
    /// Frontières sûres effectivement observées par les exécuteurs actifs de cette incarnation.
    safe_boundaries: Mutex<BTreeMap<ReservationId, ObservedSafeBoundary>>,
    /// Horodatages monotones en RAM des demandes remises dans cette époque exacte.
    delivered_at: Mutex<BTreeMap<(InvocationId, ReservationId, Uuid, DaemonEpoch), Instant>>,
    /// Dernière demande de checkpoint remise par réservation dans l'époque courante.
    delivered_requests: Mutex<BTreeMap<(ReservationId, Uuid, DaemonEpoch), CheckpointRequest>>,
}

impl DefaultCheckpointExecutorPort {
    /// Enregistre une frontière sûre effectivement observée pour une réservation active.
    pub fn report_safe_boundary(&self, boundary: ObservedSafeBoundary) {
        let mut guard = self
            .safe_boundaries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = guard.insert(boundary.reservation_id, boundary);
    }

    /// Retire l'observation de frontière sûre à la sortie ou à la libération de l'exécuteur.
    pub fn clear_safe_boundary(&self, reservation_id: ReservationId) {
        let mut guard = self
            .safe_boundaries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = guard.remove(&reservation_id);
    }

    /// Retourne la demande de checkpoint remise à une réservation dans cette époque exacte.
    #[must_use]
    pub fn delivered_request_for(
        &self,
        reservation_id: ReservationId,
        authority_generation: AuthorityGeneration,
        daemon_epoch: DaemonEpoch,
    ) -> Option<CheckpointRequest> {
        let guard = self
            .delivered_requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .get(&(reservation_id, authority_generation.as_uuid(), daemon_epoch))
            .copied()
    }
}

impl CheckpointExecutorPort for DefaultCheckpointExecutorPort {
    fn observe_safe_boundaries(&self) -> Vec<ObservedSafeBoundary> {
        let guard = self
            .safe_boundaries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.values().cloned().collect()
    }

    fn observed_request_elapsed(
        &self,
        waiting_control: InvocationId,
        target: ReservationId,
        requested_authority: AuthorityGeneration,
        requested_epoch: DaemonEpoch,
        current_authority: AuthorityGeneration,
        current_epoch: DaemonEpoch,
    ) -> Option<Duration> {
        if requested_authority != current_authority || requested_epoch != current_epoch {
            return None;
        }
        let guard = self
            .delivered_at
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .get(&(
                waiting_control,
                target,
                requested_authority.as_uuid(),
                requested_epoch,
            ))
            .map(Instant::elapsed)
    }

    fn deliver_checkpoint_request(
        &self,
        request: CheckpointRequest,
        continuation: &ExecutionContinuation,
    ) {
        let mut guard = self
            .delivered_at
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = guard
            .entry((
                request.waiting_control,
                request.target,
                continuation.authority_generation.as_uuid(),
                continuation.daemon_epoch,
            ))
            .or_insert_with(Instant::now);
        drop(guard);
        let mut req_guard = self
            .delivered_requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = req_guard.insert(
            (
                request.target,
                continuation.authority_generation.as_uuid(),
                continuation.daemon_epoch,
            ),
            request,
        );
    }
}

/// Résultat d'un tour automatique relié au port de checkpoint (`ASTRA-033`).
#[derive(Debug, Clone)]
pub struct AutomaticCheckpointTurnOutcome {
    /// Résultat d'admission transactionnelle.
    pub admission: AdmissionOutcome,
    /// Décision pure rendue sur le snapshot.
    pub decision: Decision,
    /// Curseur de l'événement `*CheckpointRequested` si une demande a été journalisée et remise.
    pub checkpoint_cursor: Option<EventCursor>,
}

/// Alimente [`ExecutionSchedulingInputs`] avec les frontières sûres validées (identité de
/// réservation, autorité, époque et fence exactes) et les durées monotones de la même époque
/// (`ASTRA-033`).
///
/// # Errors
/// Retourne [`StoreError`] si la lecture des continuations actives échoue.
pub fn populate_checkpoint_inputs(
    store: &UnleashStore,
    snapshot: &ExecutionAdmissionSnapshot,
    port: &dyn CheckpointExecutorPort,
    inputs: &mut ExecutionSchedulingInputs,
) -> Result<(), StoreError> {
    let active_ids: BTreeSet<ReservationId> = snapshot
        .active
        .iter()
        .map(|entry| entry.reservation_id)
        .collect();
    for obs in port.observe_safe_boundaries() {
        if !active_ids.contains(&obs.reservation_id) {
            continue;
        }
        let Some(cont) = store.active_execution_continuation(obs.reservation_id)? else {
            continue;
        };
        if cont.authority_generation == snapshot.authority_generation
            && cont.daemon_epoch == snapshot.daemon_epoch
            && cont.authority_generation == obs.authority_generation
            && cont.daemon_epoch == obs.daemon_epoch
            && cont.fence == obs.fence
        {
            let _ = inputs
                .checkpoint_eligibility
                .insert(obs.reservation_id, obs.eligibility);
        }
    }
    for rec in &snapshot.checkpoints {
        if rec.authority_generation != snapshot.authority_generation
            || rec.daemon_epoch != snapshot.daemon_epoch
        {
            continue;
        }
        if let Some(elapsed) = port.observed_request_elapsed(
            rec.waiting_control,
            rec.reservation_id,
            rec.authority_generation,
            rec.daemon_epoch,
            snapshot.authority_generation,
            snapshot.daemon_epoch,
        ) {
            let _ = inputs
                .checkpoint_elapsed
                .insert((rec.waiting_control, rec.reservation_id), elapsed);
        }
    }
    Ok(())
}

/// Revalide et persiste une proposition de checkpoint du tour, puis la remet à l'exécuteur cible
/// sans jamais libérer de capacité (`ASTRA-033`).
///
/// # Errors
/// Retourne [`StoreError`] en cas d'erreur de stockage inattendue ; les refus d'état périmé
/// (contrôle disparu, cible libérée, délai non atteint, autre époque) retournent `Ok(None)`.
pub fn consume_checkpoint_proposal(
    store: &UnleashStore,
    pool: PoolId,
    request: CheckpointRequest,
    port: &dyn CheckpointExecutorPort,
) -> Result<Option<EventCursor>, StoreError> {
    let snapshot = store.execution_admission_snapshot(pool)?;
    let Some(continuation) = store.active_execution_continuation(request.target)? else {
        return Ok(None);
    };
    let boundary_confirmed = port.observe_safe_boundaries().iter().any(|obs| {
        obs.reservation_id == request.target
            && obs.eligibility == CheckpointEligibility::SafeBoundary
            && obs.authority_generation == continuation.authority_generation
            && obs.daemon_epoch == continuation.daemon_epoch
            && obs.fence == continuation.fence
    });
    if !boundary_confirmed {
        return Ok(None);
    }
    let mut prior_elapsed = BTreeMap::new();
    for rec in &snapshot.checkpoints {
        if rec.waiting_control != request.waiting_control {
            continue;
        }
        if rec.authority_generation != snapshot.authority_generation
            || rec.daemon_epoch != snapshot.daemon_epoch
        {
            continue;
        }
        if let Some(elapsed) = port.observed_request_elapsed(
            rec.waiting_control,
            rec.reservation_id,
            rec.authority_generation,
            rec.daemon_epoch,
            snapshot.authority_generation,
            snapshot.daemon_epoch,
        ) {
            let _ = prior_elapsed.insert(rec.reservation_id, elapsed);
        }
    }
    match store.request_execution_checkpoint_with_elapsed(
        request.waiting_control,
        continuation.clone(),
        prior_elapsed,
    ) {
        Ok(cursor) => {
            port.deliver_checkpoint_request(request, &continuation);
            Ok(Some(cursor))
        }
        Err(
            StoreError::InvalidArgument { .. }
            | StoreError::StaleFence { .. }
            | StoreError::RevisionConflict { .. }
            | StoreError::NotFound(_),
        ) => Ok(None),
        Err(other) => Err(other),
    }
}

/// Exécute un tour d'ordonnancement complet alimenté par [`CheckpointExecutorPort`] et consomme
/// immédiatement toute proposition de checkpoint émise à capacité pleine (`ASTRA-033`).
///
/// # Errors
/// Retourne [`StoreError`] si la lecture, l'admission ou le stockage échoue.
pub fn schedule_turn_with_checkpoint_port(
    store: &UnleashStore,
    pool: PoolId,
    budgets: BTreeMap<AdmissionUnit, Vec<BudgetReservationRequest>>,
    port: &dyn CheckpointExecutorPort,
) -> Result<AutomaticCheckpointTurnOutcome, StoreError> {
    let snapshot = store.execution_admission_snapshot(pool)?;
    let mut inputs = ExecutionSchedulingInputs {
        budgets,
        ..ExecutionSchedulingInputs::default()
    };
    populate_checkpoint_inputs(store, &snapshot, port, &mut inputs)?;
    let (admission, decision) = schedule_execution(store, pool, snapshot.token, inputs)?;
    let checkpoint_cursor = match decision {
        Decision::Wait {
            checkpoint: Some(req),
            ..
        } => consume_checkpoint_proposal(store, pool, req, port)?,
        _ => None,
    };
    Ok(AutomaticCheckpointTurnOutcome {
        admission,
        decision,
        checkpoint_cursor,
    })
}

/// Trusted scheduling inputs prepared for an admission snapshot.
#[derive(Debug, Default)]
pub struct ExecutionSchedulingInputs {
    /// Plan by unit. An empty plan is explicit and the writer still verifies its adequacy.
    pub budgets: BTreeMap<AdmissionUnit, Vec<BudgetReservationRequest>>,
    /// Observed capability of the exact active reservation, supplied by its executor.
    pub checkpoint_eligibility: BTreeMap<ReservationId, CheckpointEligibility>,
    /// Observed monotonic duration of a pending request in the same authority epoch.
    pub checkpoint_elapsed: BTreeMap<(InvocationId, ReservationId), Duration>,
}

/// Compute policy on the writer's current snapshot and commit one admission if possible.
///
/// The token must match the durable inputs, observations, authority generation and epoch used by
/// the caller. The returned policy retains wait reasons and any proposed checkpoint.
/// The caller requests a checkpoint separately through the execution continuation
/// port. No policy proposal itself frees capacity or runs an executor.
///
/// # Errors
///
/// Returns the writer's error on stale or invalid evidence or when the selected
/// unit has no prepared budget plan.
pub fn schedule_execution(
    store: &UnleashStore,
    pool: PoolId,
    token: AdmissionSnapshotToken,
    inputs: ExecutionSchedulingInputs,
) -> Result<(AdmissionOutcome, Decision), StoreError> {
    schedule_where(store, pool, token, inputs, |_, _| true)
}

/// Schedule the exact staged probe for its waiting managed generation executor.
///
/// # Errors
/// Refuses stale evidence, an unavailable admission writer or divergent scheduling inputs.
pub(crate) fn schedule_managed_generation(
    store: &UnleashStore,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
    evidence: Uuid,
) -> Result<(Option<ManagedGenerationAdmission>, Decision), StoreError> {
    store.admit_staged_managed_generation(command, caller, evidence, |snapshot, own_unit| {
        let mut inputs = ExecutionSchedulingInputs::default();
        // The writer verifies the local profile's applicable accounts even for a zero-cost probe.
        inputs.budgets.insert(own_unit, Vec::new());
        decision_for_executor(snapshot, &mut inputs, |selected| selected == own_unit)
    })
}

/// Admet une sonde `user_managed + local_only + ollama_chat` déjà placée dans le pool global
/// partagé sans réclamer de budget de coût fournisseur.
///
/// # Errors
/// Refuse une preuve périmée ou divergente, un writer indisponible ou une admission divergente.
pub(crate) fn schedule_user_managed_local_generation(
    store: &UnleashStore,
    command: &CommandEnvelope,
    caller: &CallerAuthority,
) -> Result<(Option<ManagedGenerationAdmission>, Decision), StoreError> {
    let own_unit = AdmissionUnit::Probe(unleash_domain::ProviderProbeId::from_uuid(
        command.aggregate_id,
    ));
    store.admit_user_managed_local_generation(command, caller, move |snapshot| {
        let mut inputs = ExecutionSchedulingInputs::default();
        inputs.budgets.insert(own_unit, Vec::new());
        decision_for_executor(snapshot, &mut inputs, |selected| selected == own_unit)
    })
}

/// Admet une sonde distante déjà placée : la proposition de budget figé est réservée avec la
/// place, par le writer, dans la même transaction et avant tout réseau (REQ-MODEL-006).
///
/// Sans proposition applicable (compte obligatoire absent), rien n'est admis et la sonde attend.
///
/// # Errors
/// Refuse un budget dépassé, une place insuffisante ou une admission divergente.
pub(crate) fn schedule_remote_generation(
    store: &UnleashStore,
    command: &CommandEnvelope,
) -> Result<(Option<RemoteGenerationAdmission>, Decision), StoreError> {
    let probe = unleash_domain::ProviderProbeId::from_uuid(command.aggregate_id);
    let unit = AdmissionUnit::Probe(probe);
    let Some(proposal) = store.provider_probe_budget_proposal(probe)? else {
        return Ok((None, Decision::Idle));
    };
    let pool = store.global_execution_pool_id()?;
    let token = store.execution_admission_snapshot(pool)?.token;
    let (outcome, decision) =
        store.commit_execution_admission_with_report(pool, token, move |snapshot| {
            let mut inputs = ExecutionSchedulingInputs::default();
            inputs.budgets.insert(unit, vec![proposal]);
            decision_for_executor(snapshot, &mut inputs, |selected| selected == unit)
        })?;
    let admitted = match outcome {
        AdmissionOutcome::Admitted(commit) => match store.read_admitted_remote_probe(&commit) {
            Ok(inputs) => Some(RemoteGenerationAdmission { commit, inputs }),
            Err(error) => {
                // REQ-MODEL-006/016 : aucune fuite de place, bail ni budget avant dispatch.
                if let Err(dispose_error) = store
                    .dispose_remote_generation_admission_without_dispatch(
                        &commit,
                        RemoteGenerationPreDispatchRefusalReason::AdmissionInvalidated,
                    )
                {
                    tracing::warn!(
                        code = %dispose_error.error_code(),
                        reason = ?dispose_error.reason_code(),
                        "Libération pré-dispatch d'une admission distante non confirmée",
                    );
                }
                return Err(error);
            }
        },
        AdmissionOutcome::Unchanged => None,
    };
    Ok((admitted, decision))
}

/// Admet un worker mécanique de replay sans modèle dans le pool global partagé (5/50)
/// en rafraîchissant d'abord les réveils de contrôle en attente et son éligibilité dans la
/// même transaction writer.
///
/// L'unité garde son rang dans la file : si un autre candidat prioritaire ou de contrôle
/// doit passer avant elle (ou si le pool est plein), retourne `Ok((None, decision, wakeups))`.
///
/// # Errors
/// Refuse une snapshot expirée ou une incohérence du writer d'admission.
pub(crate) fn schedule_replay_worker_with_wakeups(
    store: &UnleashStore,
    replay_worker_id: unleash_domain::ReplayWorkerId,
) -> Result<
    (
        Option<unleash_store::AdmissionCommit>,
        Decision,
        unleash_store::decisions::ManagerWakeupBatchSummary,
    ),
    StoreError,
> {
    crate::scheduler_wakeup::ensure_harness_progress_policy_registered();
    let wakeup_batch = store
        .consume_pending_manager_wakeups_with(&crate::scheduler_wakeup::HARNESS_PROGRESS_POLICY)?;
    let unit = AdmissionUnit::Replay(replay_worker_id);
    let pool = store.global_execution_pool_id()?;
    let (outcome, decision) =
        store.commit_replay_worker_admission(pool, replay_worker_id, move |snapshot| {
            let mut inputs = ExecutionSchedulingInputs::default();
            inputs.budgets.insert(unit, Vec::new());
            decision_for_executor(snapshot, &mut inputs, |selected| selected == unit)
        })?;
    let admitted = match outcome {
        AdmissionOutcome::Admitted(commit) => Some(*commit),
        AdmissionOutcome::Unchanged => None,
    };
    Ok((admitted, decision, wakeup_batch))
}

#[cfg(test)]
#[allow(
    dead_code,
    reason = "Helper existant pour les témoins d'ordonnancement replay"
)]
pub(crate) fn schedule_replay_worker(
    store: &UnleashStore,
    replay_worker_id: unleash_domain::ReplayWorkerId,
) -> Result<(Option<unleash_store::AdmissionCommit>, Decision), StoreError> {
    let (admitted, decision, _) = schedule_replay_worker_with_wakeups(store, replay_worker_id)?;
    Ok((admitted, decision))
}

pub(crate) fn schedule_invocation_execution(
    store: &UnleashStore,
    pool: PoolId,
    token: AdmissionSnapshotToken,
    inputs: ExecutionSchedulingInputs,
) -> Result<(AdmissionOutcome, Decision), StoreError> {
    schedule_where(store, pool, token, inputs, |_, unit| {
        matches!(unit, AdmissionUnit::Invocation(_))
    })
}

/// Admet une sonde connect/inventory précise dans le pool global partagé (`5`/`50`)
/// en conservant son rang lorsqu'une autre unité prioritaire est sélectionnée.
///
/// # Errors
/// Refuse une snapshot périmée, une indisponibilité de stockage ou un dépassement de capacité.
pub(crate) fn schedule_probe_execution(
    store: &UnleashStore,
    pool: PoolId,
    token: AdmissionSnapshotToken,
    probe_id: unleash_domain::ProviderProbeId,
    inputs: ExecutionSchedulingInputs,
) -> Result<(AdmissionOutcome, Decision), StoreError> {
    let target = AdmissionUnit::Probe(probe_id);
    schedule_where(store, pool, token, inputs, move |_, unit| unit == target)
}

/// Run one automatic turn for the invocation units whose exact accounts are prepared.
///
/// The policy still ranks the whole pool under the same order. A selected unit that has
/// no prepared plan — another executor's family, or an invocation whose accounts nobody
/// attested — keeps its rank and stays queued: the writer commits nothing.
///
/// # Errors
///
/// Refuses stale evidence and an unavailable admission writer.
pub(crate) fn schedule_prepared_invocations(
    store: &UnleashStore,
    pool: PoolId,
    token: AdmissionSnapshotToken,
    mut inputs: ExecutionSchedulingInputs,
) -> Result<(AdmissionOutcome, Decision), StoreError> {
    let prepared: BTreeSet<AdmissionUnit> = inputs.budgets.keys().copied().collect();
    store.commit_scheduler_turn_admission(pool, token, move |snapshot| {
        let decision = decide(snapshot, &inputs)?;
        let mutation = match &decision {
            Decision::Idle => AdmissionDecision::Idle,
            Decision::Wait { .. } => AdmissionDecision::Wait,
            Decision::Admit(plan) => {
                let unit = store_unit(plan.unit);
                if !prepared.contains(&unit) {
                    return Ok((AdmissionDecision::Wait, decision));
                }
                let budgets = inputs.budgets.remove(&unit).ok_or_else(|| {
                    StoreError::InvariantViolation("Plan budgétaire de l’admission absent".into())
                })?;
                AdmissionDecision::Admit {
                    unit,
                    deficit_deltas: plan.deficit_deltas.clone(),
                    consecutive_controls: plan.consecutive_controls_with_work,
                    budgets,
                }
            }
        };
        Ok((mutation, decision))
    })
}

fn schedule_where(
    store: &UnleashStore,
    pool: PoolId,
    token: AdmissionSnapshotToken,
    mut inputs: ExecutionSchedulingInputs,
    owns: impl Fn(&ExecutionAdmissionSnapshot, AdmissionUnit) -> bool + Send + 'static,
) -> Result<(AdmissionOutcome, Decision), StoreError> {
    store.commit_scheduled_execution_admission(pool, token, move |snapshot| {
        let decision = decide(snapshot, &inputs)?;
        let mutation = match &decision {
            Decision::Idle => AdmissionDecision::Idle,
            Decision::Wait { .. } => AdmissionDecision::Wait,
            Decision::Admit(plan) => {
                let unit = store_unit(plan.unit);
                // Keep global ordering when this executor cannot run the selected unit.
                if !owns(snapshot, unit) {
                    return Ok((AdmissionDecision::Wait, decision));
                }
                let budgets = inputs.budgets.remove(&unit).ok_or_else(|| {
                    StoreError::InvariantViolation("Plan budgétaire de l’admission absent".into())
                })?;
                AdmissionDecision::Admit {
                    unit,
                    deficit_deltas: plan.deficit_deltas.clone(),
                    consecutive_controls: plan.consecutive_controls_with_work,
                    budgets,
                }
            }
        };
        Ok((mutation, decision))
    })
}

pub(crate) fn decision_for_executor(
    snapshot: &ExecutionAdmissionSnapshot,
    inputs: &mut ExecutionSchedulingInputs,
    owns: impl FnOnce(AdmissionUnit) -> bool,
) -> Result<(AdmissionDecision, Decision), StoreError> {
    let decision = decide(snapshot, inputs)?;
    let mutation = match &decision {
        Decision::Idle => AdmissionDecision::Idle,
        Decision::Wait { .. } => AdmissionDecision::Wait,
        Decision::Admit(plan) => {
            let unit = store_unit(plan.unit);
            // Keep global ordering when this executor cannot run the selected unit.
            if !owns(unit) {
                return Ok((AdmissionDecision::Wait, decision));
            }
            let budgets = inputs.budgets.remove(&unit).ok_or_else(|| {
                StoreError::InvariantViolation("Plan budgétaire de l’admission absent".into())
            })?;
            AdmissionDecision::Admit {
                unit,
                deficit_deltas: plan.deficit_deltas.clone(),
                consecutive_controls: plan.consecutive_controls_with_work,
                budgets,
            }
        }
    };
    Ok((mutation, decision))
}

fn decide(
    snapshot: &ExecutionAdmissionSnapshot,
    inputs: &ExecutionSchedulingInputs,
) -> Result<Decision, StoreError> {
    let settings = scheduling_settings(snapshot)?;
    let active = snapshot
        .active
        .iter()
        .map(|active| {
            Ok(ActiveExecution {
                unit: scheduling_unit(active.unit, active.class)?,
                reservation_id: active.reservation_id,
                project_id: active.project_id,
                admitted_at: active.admitted_at,
                checkpoint: inputs
                    .checkpoint_eligibility
                    .get(&active.reservation_id)
                    .copied()
                    .unwrap_or(CheckpointEligibility::Unavailable),
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;
    let eligible = snapshot
        .queued
        .iter()
        .filter_map(|candidate| {
            candidate.eligibility_evidence?;
            let queued_at = candidate.queued_at?;
            Some(
                scheduling_unit(candidate.unit, candidate.class).map(|unit| QueuedExecution {
                    unit,
                    project_id: candidate.project_id,
                    queued_at,
                    urgent: candidate.urgency == AdmissionUrgency::UrgentControl,
                }),
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    let projects = snapshot
        .fairness
        .iter()
        .map(|(&project, &(weight, deficit))| (project, ProjectFairness { weight, deficit }))
        .collect();
    let checkpoints: Vec<_> = snapshot
        .checkpoints
        .iter()
        .map(|record| ObservedCheckpoint {
            request: CheckpointRequest {
                waiting_control: record.waiting_control,
                target: record.reservation_id,
            },
            elapsed: inputs
                .checkpoint_elapsed
                .get(&(record.waiting_control, record.reservation_id))
                .copied(),
            pending: true,
        })
        .collect();
    unleash_scheduler::decide(&AdmissionSnapshot {
        settings,
        admissions_frozen: snapshot.pool.admissions_frozen,
        active: &active,
        eligible: &eligible,
        projects: &projects,
        consecutive_controls_with_work: snapshot.consecutive_controls,
        checkpoints: &checkpoints,
    })
    .map_err(|error| StoreError::InvariantViolation(error.to_string()))
}

fn scheduling_settings(
    snapshot: &ExecutionAdmissionSnapshot,
) -> Result<SchedulingSettings, StoreError> {
    fn invalid_limit(_: std::num::TryFromIntError) -> StoreError {
        StoreError::InvariantViolation("Limites d’admission hors plage".into())
    }

    let settings = &snapshot.settings;
    Ok(SchedulingSettings {
        effective_limit: u8::try_from(snapshot.pool.effective_limit).map_err(invalid_limit)?,
        control_reserve_mode: match settings.control_reserve_mode {
            unleash_store::ControlReserveMode::Soft => ControlReserveMode::Soft,
            unleash_store::ControlReserveMode::Hard => ControlReserveMode::Hard,
        },
        control_reserved_units: u8::try_from(settings.control_reserved_units)
            .map_err(invalid_limit)?,
        control_burst_limit: u64::try_from(settings.control_burst_limit).map_err(invalid_limit)?,
        checkpoint_escalation_s: u16::try_from(settings.checkpoint_escalation_s)
            .map_err(invalid_limit)?,
    })
}

fn scheduling_unit(
    unit: AdmissionUnit,
    class: AdmissionClass,
) -> Result<ExecutionUnit, StoreError> {
    match (unit, class) {
        (AdmissionUnit::Invocation(id), AdmissionClass::Control) => Ok(ExecutionUnit::Control(id)),
        (AdmissionUnit::Invocation(id), AdmissionClass::Work) => Ok(ExecutionUnit::AgentWork(id)),
        (AdmissionUnit::Replay(id), AdmissionClass::Work) => Ok(ExecutionUnit::ReplayWorker(id)),
        (AdmissionUnit::Probe(id), AdmissionClass::Work) => Ok(ExecutionUnit::ProviderProbe(id)),
        _ => Err(StoreError::InvariantViolation(
            "Classe de contrôle incompatible avec l’unité d’admission".into(),
        )),
    }
}

fn store_unit(unit: ExecutionUnit) -> AdmissionUnit {
    match unit {
        ExecutionUnit::Control(id) | ExecutionUnit::AgentWork(id) => AdmissionUnit::Invocation(id),
        ExecutionUnit::ReplayWorker(id) => AdmissionUnit::Replay(id),
        ExecutionUnit::ProviderProbe(id) => AdmissionUnit::Probe(id),
    }
}

// SPDX-License-Identifier: Apache-2.0
//! Barrière de démarrage déterministe et classification de récupération (`starting -> recovering -> ready`).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::Notify;
use unleash_domain::{DaemonInstanceId, DaemonMode, InvocationId, RunId, WaitReason};
use unleash_platform::{
    BootIdentity, OsProcessIdentity, PlatformError, ProcessVerification, StartIdentity,
    current_boot_identity, inspect_process_identity, verify_process_identity,
    verify_process_termination,
};
use unleash_protocol::{EventCursor, EventEnvelope};
use unleash_store::{
    DaemonStateRow, ReconcilingInvocationTarget, RecoveryProcessVerdict, StoreError, UnleashStore,
    VerifiedWorkerNeutralization, WorkerNeutralizationOutcome,
};
use uuid::Uuid;

use crate::error::DaemonError;

/// Barrière déterministe injectable permettant aux tests d'observer le daemon en mode `recovering`
/// sans aucun `sleep` de synchronisation (`T-F001-006`).
#[derive(Debug, Default)]
pub struct RecoveryGate {
    entered: AtomicBool,
    released: AtomicBool,
    entered_notify: Notify,
    release_notify: Notify,
}

impl RecoveryGate {
    /// Crée une barrière fermée par défaut jusqu'à l'appel à [`Self::release`].
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Signale que le daemon est entré dans le mode `recovering` et attend la libération.
    pub async fn enter_and_wait(&self) {
        self.entered.store(true, Ordering::Release);
        self.entered_notify.notify_waiters();
        while !self.released.load(Ordering::Acquire) {
            self.release_notify.notified().await;
        }
    }

    /// Attend que le daemon ait atteint l'état `recovering`.
    pub async fn wait_until_entered(&self) {
        while !self.entered.load(Ordering::Acquire) {
            self.entered_notify.notified().await;
        }
    }

    /// Libère la barrière afin que la classification de récupération se termine vers `ready`.
    pub fn release(&self) {
        self.released.store(true, Ordering::Release);
        self.release_notify.notify_waiters();
    }
}

/// Fait entrer atomiquement le daemon en mode `recovering`, incrémente `daemon_epoch` si
/// ce n'est pas le tout premier démarrage, enregistre l'instance et journalise `DaemonRecoveryStarted`.
///
/// # Errors
/// Retourne [`DaemonError::Store`] si la transaction échoue.
pub fn enter_recovering_and_emit_event(
    store: &UnleashStore,
    boot_identity: &str,
    new_instance_id: DaemonInstanceId,
) -> Result<(DaemonStateRow, DaemonMode, EventEnvelope), DaemonError> {
    store
        .enter_daemon_recovery(boot_identity, new_instance_id)
        .map_err(DaemonError::Store)
}

/// Classifie les baux, actions en vol, invocations et processus après redémarrage puis
/// fait transiter le daemon de `recovering` vers `ready` (ou `read_only_recovery` si requis).
///
/// # Errors
/// Retourne [`DaemonError`] en cas d'échec de réconciliation ou de transition domaine.
pub fn classify_and_finish_recovery(
    store: &UnleashStore,
    previous_mode: DaemonMode,
    started_event_id: Uuid,
) -> Result<(DaemonStateRow, Vec<EventEnvelope>), DaemonError> {
    // Vérifier les processus vivants avant d'ouvrir la transaction writer SQLite.
    let process_verdicts = inspect_live_processes_read_only(store)?;
    let (row, emitted) =
        store.finish_daemon_recovery(previous_mode, started_event_id, process_verdicts)?;

    // Chat: consume completed receipts or classify uncertainty; never resend an old prompt.
    let _chat_events = store.recover_conversation_turns()?;

    // Réconcilier les pins et suppressions d'objets interrompus
    let _obj_report = store.reconcile_objects_and_deletions()?;

    Ok((row, emitted))
}

fn inspect_live_processes_read_only(
    store: &UnleashStore,
) -> Result<Vec<(String, RecoveryProcessVerdict)>, DaemonError> {
    let entries = store.read_live_processes_for_recovery()?;

    let mut verdicts = Vec::with_capacity(entries.len());
    for entry in entries {
        let verdict = match (entry.pid, entry.boot_identity, entry.start_identity) {
            (Some(pid_i64), Some(boot), Some(start)) if pid_i64 > 0 => {
                let pid = u32::try_from(pid_i64).unwrap_or(0);
                match inspect_process_identity(pid) {
                    Ok(observed) => {
                        let expected_uid = u32::try_from(entry.owner_uid).unwrap_or(0);
                        let (Ok(boot_identity), Ok(start_identity)) = (
                            unleash_platform::BootIdentity::new(boot),
                            unleash_platform::StartIdentity::new(start),
                        ) else {
                            verdicts.push((entry.process_id, RecoveryProcessVerdict::Suspect));
                            continue;
                        };
                        let expected = unleash_platform::OsProcessIdentity {
                            pid,
                            pgid: observed.pgid,
                            owner_uid: expected_uid,
                            boot_identity,
                            start_identity,
                            backend: observed.backend,
                        };
                        match verify_process_identity(&expected) {
                            Ok(ProcessVerification::Exited | ProcessVerification::BootChanged) => {
                                RecoveryProcessVerdict::Lost
                            }
                            Ok(ProcessVerification::IdentityMismatch { .. }) => {
                                RecoveryProcessVerdict::IdentityMismatch
                            }
                            Ok(_) | Err(_) => RecoveryProcessVerdict::Suspect,
                        }
                    }
                    Err(_) => RecoveryProcessVerdict::Lost,
                }
            }
            _ => RecoveryProcessVerdict::Suspect,
        };
        verdicts.push((entry.process_id, verdict));
    }
    Ok(verdicts)
}

/// Vérifie s'il reste des actions en vol non résolues (distinctes de `outcome_unknown` déjà classifiées).
///
/// # Errors
/// Retourne [`DaemonError`] en cas d'erreur de lecture.
pub fn has_unresolved_inflight_actions(store: &UnleashStore) -> Result<Vec<String>, DaemonError> {
    let rows = store.read_snapshot(|conn, _ctx| {
        let mut stmt = conn.prepare(
            "SELECT action_id FROM actions WHERE state IN ('dispatching', 'in_flight', 'cancel_requested')",
        )?;
        let iter = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for item in iter {
            out.push(item?);
        }
        Ok(out)
    })?;
    Ok(rows)
}

fn verify_reconciling_target_dead(
    target: &ReconcilingInvocationTarget,
    allow_no_process: bool,
    _current_boot: Option<&str>,
) -> Option<&'static str> {
    if target.exit_observed_in_ledger && target.start_sequence.is_some() {
        return Some("reaped_child");
    }
    if let (Some(pid), Some(uid), Some(boot), Some(start)) = (
        target.pid,
        target.owner_uid,
        target.process_boot_identity.as_deref(),
        target.start_identity.as_deref(),
    ) {
        return match inspect_process_identity(pid) {
            Err(PlatformError::ProcessNotFound { .. }) => Some("os_process_not_found"),
            Err(_) => None,
            Ok(observed) => {
                let (Ok(boot_identity), Ok(start_identity)) = (
                    BootIdentity::new(boot.to_owned()),
                    StartIdentity::new(start.to_owned()),
                ) else {
                    return None;
                };
                let expected = OsProcessIdentity {
                    pid,
                    pgid: observed.pgid,
                    owner_uid: uid,
                    boot_identity,
                    start_identity,
                    backend: observed.backend,
                };
                verify_process_identity(&expected).ok().and_then(|verdict| {
                    worker_exit_verdict(&expected, verdict).or_else(|| {
                        // Reuse the qualified physical-termination observer, which
                        // never mistakes an ownership change for a dead kernel process.
                        verify_process_termination(&expected)
                            .ok()
                            .filter(|terminated| *terminated)
                            .map(|_| "os_process_terminated")
                    })
                })
            }
        };
    }
    (allow_no_process
        && target.never_started
        && target.start_sequence.is_none()
        && target.pid.is_none())
    .then_some("prior_epoch_never_started")
}

fn worker_exit_verdict(
    expected: &OsProcessIdentity,
    verdict: ProcessVerification,
) -> Option<&'static str> {
    match verdict {
        ProcessVerification::Exited => Some("os_process_exited"),
        ProcessVerification::BootChanged => Some("boot_changed"),
        ProcessVerification::IdentityMismatch { observed }
            if observed.pid == expected.pid
                && observed.boot_identity == expected.boot_identity
                && observed.start_identity == expected.start_identity =>
        {
            None
        }
        ProcessVerification::IdentityMismatch { .. } => Some("pid_reused"),
        _ => None,
    }
}

fn neutralize_target_blocking(
    store: &UnleashStore,
    target: &ReconcilingInvocationTarget,
    allow_prior_epoch: bool,
    explicit_signal: Option<i32>,
    reason: &str,
    current_boot: Option<&str>,
) -> Result<Option<EventCursor>, StoreError> {
    let Some(verification) =
        verify_reconciling_target_dead(target, allow_prior_epoch, current_boot)
    else {
        return Ok(None);
    };
    let signal = explicit_signal.or(target.exit_signal);
    let outcome = store.record_verified_worker_neutralization(
        VerifiedWorkerNeutralization {
            expected_target: target.clone(),
            invocation_id: target.invocation_id,
            reservation_id: Some(target.reservation_id),
            process_exit_observed: target.exit_observed_in_ledger || signal.is_some(),
            exit_code: target.exit_code,
            exit_signal: signal,
            verification: verification.to_owned(),
            reason: reason.to_owned(),
        },
        WaitReason::WaitingOwner,
        allow_prior_epoch,
    )?;
    match outcome {
        WorkerNeutralizationOutcome::ProofsRecordedSameEpoch { reservation_id } => store
            .complete_execution_checkpoint(reservation_id, WaitReason::WaitingOwner)
            .map(Some),
        WorkerNeutralizationOutcome::CompletedPriorEpoch { event_cursor } => Ok(Some(event_cursor)),
        WorkerNeutralizationOutcome::Skipped => Ok(None),
    }
}

/// Vérifie côté OS et neutralise par 4 preuves CAS les invocations `reconciling` dont le worker
/// n'existe plus, libérant leurs places et retournant les curseurs `InvocationCheckpointed` émis.
///
/// # Errors
/// Retourne [`StoreError`] si la lecture du ledger ou l'engagement du checkpoint échoue.
pub(crate) fn neutralize_reconciling_invocations_blocking(
    store: &UnleashStore,
    prior_epoch_only: bool,
    run_filter: Option<RunId>,
    reason: &str,
) -> Result<Vec<EventCursor>, StoreError> {
    let targets =
        store.read_reconciling_invocations_for_neutralization(prior_epoch_only, run_filter)?;
    if targets.is_empty() {
        return Ok(Vec::new());
    }
    let current_boot = current_boot_identity().ok().map(|b| b.as_str().to_owned());
    let mut emitted = Vec::new();
    for target in targets {
        match neutralize_target_blocking(
            store,
            &target,
            prior_epoch_only,
            None,
            reason,
            current_boot.as_deref(),
        ) {
            Ok(Some(cursor)) => emitted.push(cursor),
            Ok(None) => {}
            Err(StoreError::CapacityBlocked(_)) => {
                tracing::debug!(
                    invocation_id = %target.invocation_id,
                    "Appel modèle encore actif : place conservée en réconciliation"
                );
            }
            Err(err) => return Err(err),
        }
    }
    Ok(emitted)
}

/// Neutralise une invocation vivante précise après observation explicite d'une mort par signal.
///
/// # Errors
/// Retourne [`StoreError`] en cas d'échec de persistance non transitoire.
pub(crate) fn neutralize_single_reconciling_invocation_blocking(
    store: &UnleashStore,
    invocation_id: InvocationId,
    exit_signal: Option<i32>,
    reason: &str,
) -> Result<Option<EventCursor>, StoreError> {
    let targets = store.read_reconciling_invocations_for_neutralization(false, None)?;
    let Some(target) = targets
        .into_iter()
        .find(|item| item.invocation_id == invocation_id)
    else {
        return Ok(None);
    };
    let current_boot = current_boot_identity().ok().map(|b| b.as_str().to_owned());
    match neutralize_target_blocking(
        store,
        &target,
        false,
        exit_signal,
        reason,
        current_boot.as_deref(),
    ) {
        Ok(cursor) => Ok(cursor),
        Err(StoreError::CapacityBlocked(_)) => Ok(None),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::verify_reconciling_target_dead;
    use unleash_domain::{
        AttemptId, AuthorityGeneration, DaemonEpoch, Fence, InvocationId, LeaseId, ReservationId,
        Revision,
    };
    use unleash_platform::effective_uid;
    use unleash_store::ReconcilingInvocationTarget;

    #[test]
    fn t_g0011_corrupt_ledger_process_identity_returns_none_conservatively() {
        let target = ReconcilingInvocationTarget {
            invocation_id: InvocationId::from_u128(1),
            attempt_id: AttemptId::from_u128(2),
            reservation_id: ReservationId::from_u128(3),
            lease_id: LeaseId::from_u128(4),
            authority_generation: AuthorityGeneration::from_u128(5),
            daemon_epoch: DaemonEpoch::new(1),
            fence: Fence::new(1),
            boot_identity: "boot-1".to_owned(),
            unit_revision: Revision::new(1),
            start_sequence: None,
            never_started: false,
            pid: Some(std::process::id()),
            owner_uid: Some(effective_uid()),
            process_boot_identity: Some(String::new()),
            start_identity: Some("start-ok".to_owned()),
            exit_observed_in_ledger: false,
            exit_code: None,
            exit_signal: None,
        };
        assert_eq!(verify_reconciling_target_dead(&target, false, None), None);
    }
    #[test]
    fn t_g0011_uid_change_alone_is_not_worker_termination() {
        let expected = unleash_platform::OsProcessIdentity {
            pid: 42,
            pgid: 42,
            owner_uid: 1000,
            boot_identity: unleash_platform::BootIdentity::new("fixture-boot").unwrap(),
            start_identity: unleash_platform::StartIdentity::new("fixture-start").unwrap(),
            backend: unleash_platform::IdentityBackend::LinuxProcfs,
        };
        let mut observed = expected.clone();
        observed.owner_uid = 1001;
        assert_eq!(
            super::worker_exit_verdict(
                &expected,
                unleash_platform::ProcessVerification::IdentityMismatch {
                    observed: observed.clone()
                }
            ),
            None
        );
        observed.start_identity = unleash_platform::StartIdentity::new("different-start").unwrap();
        assert_eq!(
            super::worker_exit_verdict(
                &expected,
                unleash_platform::ProcessVerification::IdentityMismatch { observed }
            ),
            Some("pid_reused")
        );
    }
}

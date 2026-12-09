// SPDX-License-Identifier: Apache-2.0
//! Vérification durable et complétion de checkpoint pour workers d'invocation neutralisés (`B8-WORKER-CHECKPOINT`, `A01-001`).

use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::json;
use unleash_domain::{
    AttemptId, AuthorityGeneration, DaemonEpoch, DaemonMode, Fence, InvocationId, LeaseId,
    ProjectId, ReservationId, Revision, RunId, Sha256Digest, TimestampMs, WaitReason,
};
use unleash_protocol::{EventCursor, canonicalize_to_vec};

#[path = "neutralization/process_identity.rs"]
mod process_identity;

use crate::admission::{
    AdmissionUnit, ExecutionCheckpointObservation, append_event,
    ensure_no_inflight_local_model_call, record_checkpoint,
};
use crate::budgets::tx_release_capacity_reservation_verified;
use crate::commands::read_daemon_state_tx;
use crate::leases::tx_release_lease;
use crate::objects::{
    PublishObjectReferenceRequest, tx_publish_object_reference, verify_object_file_before_publish,
};
use crate::{PrepareObjectRequest, StoreError, UnleashStore, WriteCriticality};

/// Principal système interne attestant la neutralisation et la quiescence d'un worker.
pub const WORKER_NEUTRALIZER_PRINCIPAL: &str = "system:worker-neutralizer";

/// Cible d'invocation en réconciliation détenant encore une réservation active.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconcilingInvocationTarget {
    /// Identifiant de l'invocation en `reconciling`.
    pub invocation_id: InvocationId,
    /// Identifiant de la tentative en cours de réconciliation.
    pub attempt_id: AttemptId,
    /// Réservation détenue dans le pool d'exécution global.
    pub reservation_id: ReservationId,
    /// Bail d'exécution associé à cette tentative.
    pub lease_id: LeaseId,
    /// Génération d'autorité de la tentative.
    pub authority_generation: AuthorityGeneration,
    /// Époque daemon de la tentative.
    pub daemon_epoch: DaemonEpoch,
    /// Barrière monotone de la tentative.
    pub fence: Fence,
    /// Identité de boot associée au bail.
    pub boot_identity: String,
    /// Révision courante de l'invocation.
    pub unit_revision: Revision,
    /// Authenticated durable start, when its full launch chain remains attributable.
    pub start_sequence: Option<unleash_domain::Sequence>,
    /// A complete admission history proves no launch preparation or native start happened.
    pub never_started: bool,
    /// PID OS observé sur les événements d'exécution, s'il existe.
    pub pid: Option<u32>,
    /// UID propriétaire observé, s'il existe.
    pub owner_uid: Option<u32>,
    /// Identité de boot OS enregistrée au démarrage du processus.
    pub process_boot_identity: Option<String>,
    /// Identité de démarrage du processus enregistrée.
    pub start_identity: Option<String>,
    /// Sortie OS déjà observée dans `InvocationReconciling`.
    pub exit_observed_in_ledger: bool,
    /// Code de sortie OS éventuellement consigné.
    pub exit_code: Option<i32>,
    /// Signal OS éventuellement consigné.
    pub exit_signal: Option<i32>,
}

/// Preuve vérifiée fournie par le daemon après contrôle OS de la neutralisation.
#[derive(Debug, Clone)]
pub struct VerifiedWorkerNeutralization {
    /// Exact target observed before the OS verification; checked again transactionally.
    pub expected_target: ReconcilingInvocationTarget,
    /// Invocation cible en `reconciling`.
    pub invocation_id: InvocationId,
    /// Réservation cible attendue (optionnelle pour les chemins par `invocation_id`).
    pub reservation_id: Option<ReservationId>,
    /// Sortie OS explicitement observée.
    pub process_exit_observed: bool,
    /// Code de sortie observé, le cas échéant.
    pub exit_code: Option<i32>,
    /// Signal fatal observé, le cas échéant.
    pub exit_signal: Option<i32>,
    /// Constat OS ou d'époque qualifiant la neutralisation.
    pub verification: String,
    /// Motif humain/système consigné dans l'observation CAS.
    pub reason: String,
}

/// Résultat durable du dépôt des 4 preuves de neutralisation.
#[derive(Debug, Clone)]
pub enum WorkerNeutralizationOutcome {
    /// Les 4 preuves d'époque courante sont enregistrées ; l'appelant doit finaliser
    /// [`UnleashStore::complete_execution_checkpoint`] sur `reservation_id`.
    ProofsRecordedSameEpoch {
        /// Réservation prête pour complétion immédiate du checkpoint.
        reservation_id: ReservationId,
    },
    /// L'invocation issue d'une époque/incarnation antérieure a été checkpointée et rendue.
    CompletedPriorEpoch {
        /// Curseur de l'événement `InvocationCheckpointed` publié.
        event_cursor: EventCursor,
    },
    /// L'invocation était déjà neutralisée ou bloquée par un appel modèle local en vol.
    Skipped,
}

struct LiveReconcilingRow {
    invocation_id: InvocationId,
    attempt_id: AttemptId,
    reservation_id: ReservationId,
    lease_id: LeaseId,
    authority_generation: AuthorityGeneration,
    daemon_epoch: DaemonEpoch,
    fence: Fence,
    boot_identity: String,
    unit_revision: Revision,
    project_id: Option<ProjectId>,
}

struct StagedNeutralizationCas {
    object_hash: Sha256Digest,
    pin_id: String,
    publish_req: PublishObjectReferenceRequest,
}

impl UnleashStore {
    /// Liste en lecture seule les invocations `reconciling` retenant encore une place,
    /// avec leur identité OS enregistrée dans le journal.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la lecture `SQLite` ou le décodage échoue.
    pub fn read_reconciling_invocations_for_neutralization(
        &self,
        prior_epoch_only: bool,
        run_filter: Option<RunId>,
    ) -> Result<Vec<ReconcilingInvocationTarget>, StoreError> {
        let run_str = run_filter.map(|id| id.to_string());
        self.read_snapshot(move |conn, _| {
            let daemon = crate::commands::read_daemon_state_conn(conn)?;
            let mut stmt = conn.prepare(
                "SELECT i.invocation_id, t.attempt_id, c.reservation_id, l.lease_id,
                        t.authority_generation, t.daemon_epoch, t.fence, l.boot_identity,
                        i.revision
                 FROM invocations i
                 JOIN execution_reservation_owners o ON o.invocation_id = i.invocation_id
                 JOIN capacity_reservations c ON c.reservation_id = o.reservation_id
                 JOIN invocation_attempts t ON t.attempt_id = o.attempt_id AND t.invocation_id = i.invocation_id
                 JOIN resource_leases l ON l.owner_type = 'agent_invocation'
                      AND l.owner_id = i.invocation_id
                      AND l.resource_kind = 'execution'
                      AND l.resource_key = 'agent_invocation:' || i.invocation_id
                      AND l.authority_generation = t.authority_generation
                      AND l.daemon_epoch = t.daemon_epoch
                      AND l.fence = t.fence
                      AND l.state IN ('held', 'suspect', 'reconciling')
                 WHERE i.state = 'reconciling'
                   AND c.owner_type = 'agent_invocation'
                   AND c.owner_id = i.invocation_id
                   AND c.state IN ('held', 'reconciling')
                   AND t.state IN ('admitted', 'running', 'checkpointing', 'reconciling')
                   AND (?1 IS NULL OR i.run_id = ?1)
                 ORDER BY i.created_at_ms ASC, i.invocation_id ASC",
            )?;
            let rows = stmt.query_map([run_str], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, i64>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, i64>(8)?,
                ))
            })?;
            let mut targets = Vec::new();
            for item in rows {
                let (inv_s, att_s, res_s, lease_s, auth_s, epoch_i, fence_i, boot_id, rev_i) = item?;
                let attempt_auth: AuthorityGeneration = auth_s.parse()?;
                let attempt_epoch = DaemonEpoch::new(u64::try_from(epoch_i).unwrap_or(0));
                let is_prior = attempt_auth != daemon.authority_generation
                    || attempt_epoch < daemon.daemon_epoch
                    || boot_id != daemon.boot_identity;
                if prior_epoch_only && !is_prior {
                    continue;
                }
                let invocation_id: InvocationId = inv_s.parse()?;
                let id_info = process_identity::load(conn, &process_identity::Binding {
                    invocation: invocation_id, attempt: att_s.parse()?, reservation: res_s.parse()?,
                    lease: lease_s.parse()?, authority: attempt_auth, epoch: attempt_epoch,
                    fence: Fence::new(u64::try_from(fence_i).unwrap_or(0)), boot: &boot_id,
                })?;
                targets.push(ReconcilingInvocationTarget {
                    invocation_id,
                    attempt_id: att_s.parse()?,
                    reservation_id: res_s.parse()?,
                    lease_id: lease_s.parse()?,
                    authority_generation: attempt_auth,
                    daemon_epoch: attempt_epoch,
                    fence: Fence::new(u64::try_from(fence_i).unwrap_or(0)),
                    boot_identity: boot_id,
                    unit_revision: Revision::new(u64::try_from(rev_i).unwrap_or(0)),
                    start_sequence: id_info.start_sequence,
                    never_started: id_info.never_started,
                    pid: id_info.pid,
                    owner_uid: id_info.owner_uid,
                    process_boot_identity: id_info.process_boot_identity,
                    start_identity: id_info.start_identity,
                    exit_observed_in_ledger: id_info.exit_observed_in_ledger,
                    exit_code: id_info.exit_code,
                    exit_signal: id_info.exit_signal,
                });
            }
            Ok(targets)
        })
    }

    /// Enregistre les 4 preuves CAS vérifiées de neutralisation pour une invocation `reconciling`
    /// sans appel modèle en vol. Pour l'époque courante, prépare la complétion via
    /// [`Self::complete_execution_checkpoint`] ; pour une époque antérieure en reprise, complète
    /// atomiquement le checkpoint et libère bail et réservation.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la préparation CAS ou la transaction `SQLite` échoue.
    pub fn record_verified_worker_neutralization(
        &self,
        input: VerifiedWorkerNeutralization,
        reason: WaitReason,
        allow_prior_epoch: bool,
    ) -> Result<WorkerNeutralizationOutcome, StoreError> {
        let Some(row) = self.read_snapshot(|conn, _| {
            load_live_reconciling_row(conn, input.invocation_id, input.reservation_id)
        })?
        else {
            return Ok(WorkerNeutralizationOutcome::Skipped);
        };

        require_expected_target(&row, &input)?;
        let is_inflight = self.read_snapshot(|conn, _| {
            has_inflight_model_or_action_conn(conn, input.invocation_id)
        })?;
        if is_inflight {
            return Ok(WorkerNeutralizationOutcome::Skipped);
        }

        let staged = stage_neutralization_evidence(self, &row, &input)?;
        let cfg = self.config().clone();
        let pin_id = staged.pin_id.clone();

        let commit = self.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            commit_neutralization_tx(tx, &cfg, now, &input, &staged, reason, allow_prior_epoch)
        });
        if matches!(commit, Err(_) | Ok(WorkerNeutralizationOutcome::Skipped))
            && let Err(err) = self.release_pin(&pin_id)
        {
            tracing::warn!(code = %err.error_code(), "Pin de neutralisation conservé pour réconciliation");
        }
        commit
    }
}

#[derive(Default)]
struct LedgerProcessIdentity {
    start_sequence: Option<unleash_domain::Sequence>,
    never_started: bool,
    pid: Option<u32>,
    owner_uid: Option<u32>,
    process_boot_identity: Option<String>,
    start_identity: Option<String>,
    exit_observed_in_ledger: bool,
    exit_code: Option<i32>,
    exit_signal: Option<i32>,
}

fn load_live_reconciling_row(
    conn: &rusqlite::Connection,
    invocation_id: InvocationId,
    reservation_filter: Option<ReservationId>,
) -> Result<Option<LiveReconcilingRow>, StoreError> {
    let row = conn
        .query_row(
            "SELECT i.invocation_id, t.attempt_id, c.reservation_id, l.lease_id,
                    t.authority_generation, t.daemon_epoch, t.fence, l.boot_identity,
                    i.revision, a.project_id
             FROM invocations i
             JOIN agents a ON a.agent_id = i.agent_id
             JOIN execution_reservation_owners o ON o.invocation_id = i.invocation_id
             JOIN capacity_reservations c ON c.reservation_id = o.reservation_id
             JOIN invocation_attempts t ON t.attempt_id = o.attempt_id AND t.invocation_id = i.invocation_id
             JOIN resource_leases l ON l.owner_type = 'agent_invocation'
                  AND l.owner_id = i.invocation_id
                  AND l.resource_kind = 'execution'
                  AND l.resource_key = 'agent_invocation:' || i.invocation_id
                  AND l.authority_generation = t.authority_generation
                  AND l.daemon_epoch = t.daemon_epoch
                  AND l.fence = t.fence
                  AND l.state IN ('held', 'suspect', 'reconciling')
             WHERE i.invocation_id = ?1
               AND i.state = 'reconciling'
               AND c.owner_type = 'agent_invocation'
               AND c.owner_id = i.invocation_id
               AND c.state IN ('held', 'reconciling')
               AND t.state IN ('admitted', 'running', 'checkpointing', 'reconciling')
               AND (?2 IS NULL OR c.reservation_id = ?2)
             ORDER BY c.created_at_ms DESC LIMIT 1",
            params![
                invocation_id.to_string(),
                reservation_filter.map(|r| r.to_string()),
            ],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, i64>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, i64>(8)?,
                    r.get::<_, Option<String>>(9)?,
                ))
            },
        )
        .optional()?;
    let Some((inv_s, att_s, res_s, lease_s, auth_s, ep_i, fence_i, boot, rev_i, proj_opt)) = row
    else {
        return Ok(None);
    };
    Ok(Some(LiveReconcilingRow {
        invocation_id: inv_s.parse()?,
        attempt_id: att_s.parse()?,
        reservation_id: res_s.parse()?,
        lease_id: lease_s.parse()?,
        authority_generation: auth_s.parse()?,
        daemon_epoch: DaemonEpoch::new(u64::try_from(ep_i).unwrap_or(0)),
        fence: Fence::new(u64::try_from(fence_i).unwrap_or(0)),
        boot_identity: boot,
        unit_revision: Revision::new(u64::try_from(rev_i).unwrap_or(0)),
        project_id: proj_opt.as_deref().map(str::parse).transpose()?,
    }))
}

fn require_expected_target(
    row: &LiveReconcilingRow,
    input: &VerifiedWorkerNeutralization,
) -> Result<(), StoreError> {
    let target = &input.expected_target;
    if input.invocation_id != target.invocation_id
        || input
            .reservation_id
            .is_some_and(|id| id != target.reservation_id)
        || row.invocation_id != target.invocation_id
        || row.attempt_id != target.attempt_id
        || row.reservation_id != target.reservation_id
        || row.lease_id != target.lease_id
        || row.authority_generation != target.authority_generation
        || row.daemon_epoch != target.daemon_epoch
        || row.fence != target.fence
        || row.boot_identity != target.boot_identity
        || row.unit_revision != target.unit_revision
    {
        return Err(super::continuation::stale());
    }
    Ok(())
}

fn has_inflight_model_or_action_conn(
    conn: &rusqlite::Connection,
    invocation_id: InvocationId,
) -> Result<bool, StoreError> {
    let inv_s = invocation_id.to_string();
    let inflight: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM model_calls m
            JOIN actions a ON a.action_id = m.action_id
            WHERE m.invocation_id = ?1
              AND (m.state IN ('dispatching', 'in_flight', 'streaming', 'running', 'outcome_unknown')
                   OR a.state IN ('dispatching', 'in_flight', 'cancel_requested', 'outcome_unknown'))
        )",
        [&inv_s],
        |r| r.get(0),
    )?;
    Ok(inflight)
}

fn stage_neutralization_evidence(
    store: &UnleashStore,
    row: &LiveReconcilingRow,
    input: &VerifiedWorkerNeutralization,
) -> Result<StagedNeutralizationCas, StoreError> {
    let payload = json!({
        "schema_version": 1,
        "kind": "worker_checkpoint_neutralization",
        "invocation_id": row.invocation_id,
        "attempt_id": row.attempt_id,
        "reservation_id": row.reservation_id,
        "lease_id": row.lease_id,
        "authority_generation": row.authority_generation,
        "daemon_epoch": row.daemon_epoch,
        "fence": row.fence,
        "boot_identity": row.boot_identity,
        "start_sequence": input.expected_target.start_sequence,
        "never_started": input.expected_target.never_started,
        "process_identity": {
            "pid": input.expected_target.pid, "owner_uid": input.expected_target.owner_uid,
            "boot_identity": input.expected_target.process_boot_identity,
            "start_identity": input.expected_target.start_identity,
        },
        "process_exit_observed": input.process_exit_observed,
        "exit_code": input.exit_code,
        "exit_signal": input.exit_signal,
        "verification": input.verification,
        "local_model_quiescent": true,
        "reason": input.reason,
    });
    let bytes = canonicalize_to_vec(&payload)?;
    let hash = Sha256Digest::from_bytes(&bytes);
    let len =
        u64::try_from(bytes.len()).map_err(|_| crate::admission::invalid("preuve hors plage"))?;
    let owner_id = row.reservation_id.to_string();
    let prep = store.prepare_object(PrepareObjectRequest {
        object_hash: hash,
        byte_length: len,
        media_type: "application/json".to_owned(),
        owner_kind: "evidence".to_owned(),
        owner_id: owner_id.clone(),
    })?;
    if !prep.already_live
        && prep.is_physical_writer
        && let Err(err) = (|| -> Result<(), StoreError> {
            store.write_prepared_object_bytes(&prep, &bytes)?;
            verify_object_file_before_publish(store.config(), &prep.relative_path, hash)
        })()
    {
        let _ = store.release_pin(&prep.pin_id);
        return Err(err);
    }
    Ok(StagedNeutralizationCas {
        object_hash: hash,
        publish_req: PublishObjectReferenceRequest {
            pin_id: prep.pin_id.clone(),
            object_hash: hash,
            object_generation: prep.object_generation,
            owner_kind: "evidence".to_owned(),
            owner_id,
            source_field: "neutralization".to_owned(),
        },
        pin_id: prep.pin_id,
    })
}

fn ensure_neutralizer_principal_tx(
    tx: &Transaction<'_>,
    now_ms: TimestampMs,
) -> Result<(), StoreError> {
    let exists: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM principals
             WHERE principal_id = ?1
               AND principal_kind = 'system'
               AND actor_id = ?1
               AND state = 'active'
         )",
        [WORKER_NEUTRALIZER_PRINCIPAL],
        |r| r.get(0),
    )?;
    if exists {
        return Ok(());
    }
    tx.execute(
        "INSERT INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
         VALUES(?1, 'system', ?1, 'active', ?2)
         ON CONFLICT(principal_id) DO UPDATE SET
           principal_kind = 'system',
           actor_id = ?1,
           state = 'active'",
        params![WORKER_NEUTRALIZER_PRINCIPAL, now_ms.as_i64()],
    )?;
    Ok(())
}

fn insert_four_checkpoint_proofs_tx(
    tx: &Transaction<'_>,
    config: &crate::StoreConfig,
    now: TimestampMs,
    row: &LiveReconcilingRow,
    object_hash: Sha256Digest,
) -> Result<ExecutionCheckpointObservation, StoreError> {
    let obs = ExecutionCheckpointObservation {
        reservation_id: row.reservation_id,
        unit: AdmissionUnit::Invocation(row.invocation_id),
        unit_revision: row.unit_revision,
        lease_id: row.lease_id,
        authority_generation: row.authority_generation,
        daemon_epoch: row.daemon_epoch,
        fence: row.fence,
        boot_identity: row.boot_identity.clone(),
        checkpoint_published: config.id_generator.new_uuid(),
        local_model_quiescent: config.id_generator.new_uuid(),
        continuation_neutralized: config.id_generator.new_uuid(),
        resources_disposed: config.id_generator.new_uuid(),
    };
    for (role, ev_id) in [
        ("checkpoint-published", obs.checkpoint_published),
        ("local-model-quiescent", obs.local_model_quiescent),
        ("continuation-neutralized", obs.continuation_neutralized),
        ("resources-disposed", obs.resources_disposed),
    ] {
        tx.execute(
            "INSERT INTO evidence(
                evidence_id, kind, snapshot_ref, object_hash, producer_id,
                observed_at_ms, schema_version, availability
             ) VALUES(?1, 'observation', ?2, ?3, ?4, ?5, 1, 'available')",
            params![
                ev_id.to_string(),
                obs.evidence_binding(role),
                object_hash.to_string(),
                WORKER_NEUTRALIZER_PRINCIPAL,
                now.as_i64(),
            ],
        )?;
    }
    Ok(obs)
}

fn commit_neutralization_tx(
    tx: &Transaction<'_>,
    config: &crate::StoreConfig,
    now: TimestampMs,
    input: &VerifiedWorkerNeutralization,
    staged: &StagedNeutralizationCas,
    reason: WaitReason,
    allow_prior_epoch: bool,
) -> Result<WorkerNeutralizationOutcome, StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    if !matches!(
        daemon.mode,
        DaemonMode::Ready | DaemonMode::Draining | DaemonMode::Degraded
    ) {
        return Ok(WorkerNeutralizationOutcome::Skipped);
    }
    let Some(row) = load_live_reconciling_row(tx, input.invocation_id, input.reservation_id)?
    else {
        return Ok(WorkerNeutralizationOutcome::Skipped);
    };
    require_expected_target(&row, input)?;
    let current_identity = process_identity::load(
        tx,
        &process_identity::Binding {
            invocation: row.invocation_id,
            attempt: row.attempt_id,
            reservation: row.reservation_id,
            lease: row.lease_id,
            authority: row.authority_generation,
            epoch: row.daemon_epoch,
            fence: row.fence,
            boot: &row.boot_identity,
        },
    )?;
    if !current_identity.matches(&input.expected_target) {
        return Err(super::continuation::stale());
    }
    if ensure_no_inflight_local_model_call(tx, AdmissionUnit::Invocation(row.invocation_id))
        .is_err()
    {
        return Ok(WorkerNeutralizationOutcome::Skipped);
    }

    let same_epoch = row.authority_generation == daemon.authority_generation
        && row.daemon_epoch == daemon.daemon_epoch
        && row.boot_identity == daemon.boot_identity;
    if !same_epoch && !allow_prior_epoch {
        return Ok(WorkerNeutralizationOutcome::Skipped);
    }

    let already_recorded: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM execution_checkpoint_observations WHERE reservation_id = ?1)",
        [row.reservation_id.to_string()],
        |r| r.get(0),
    )?;
    if already_recorded {
        crate::objects::tx_release_pin(tx, now, &staged.pin_id)?;
        return if same_epoch {
            Ok(WorkerNeutralizationOutcome::ProofsRecordedSameEpoch {
                reservation_id: row.reservation_id,
            })
        } else {
            Ok(WorkerNeutralizationOutcome::Skipped)
        };
    }

    ensure_neutralizer_principal_tx(tx, now)?;
    tx_publish_object_reference(tx, config.id_generator.as_ref(), now, &staged.publish_req)?;

    let obs = insert_four_checkpoint_proofs_tx(tx, config, now, &row, staged.object_hash)?;
    if same_epoch {
        record_checkpoint(tx, now, &obs)?;
        return Ok(WorkerNeutralizationOutcome::ProofsRecordedSameEpoch {
            reservation_id: row.reservation_id,
        });
    }

    complete_prior_epoch_checkpoint_tx(tx, config, &daemon, now, &row, &obs, reason)
}

fn complete_prior_epoch_checkpoint_tx(
    tx: &Transaction<'_>,
    config: &crate::StoreConfig,
    daemon: &crate::commands::DaemonStateRow,
    now: TimestampMs,
    row: &LiveReconcilingRow,
    obs: &ExecutionCheckpointObservation,
    reason: WaitReason,
) -> Result<WorkerNeutralizationOutcome, StoreError> {
    let raw = serde_json::to_string(obs)?;
    tx.execute(
        "INSERT INTO execution_checkpoint_observations(reservation_id, observation_json, recorded_at_ms)
         VALUES(?1, ?2, ?3)",
        params![row.reservation_id.to_string(), raw, now.as_i64()],
    )?;

    let next_rev = row.unit_revision.next();
    let inv_changed = tx.execute(
        "UPDATE invocations
            SET state = 'waiting_durable',
                wait_reason = ?1,
                revision = ?2
          WHERE invocation_id = ?3
            AND revision = ?4
            AND state = 'reconciling'",
        params![
            reason.to_string(),
            crate::admission::integer(next_rev.as_u64())?,
            row.invocation_id.to_string(),
            crate::admission::integer(row.unit_revision.as_u64())?,
        ],
    )?;
    let att_changed = tx.execute(
        "UPDATE invocation_attempts
            SET state = 'ended',
                ended_at_ms = COALESCE(ended_at_ms, ?1)
          WHERE attempt_id = ?2
            AND invocation_id = ?3
            AND state IN ('admitted', 'running', 'checkpointing', 'reconciling')",
        params![
            now.as_i64(),
            row.attempt_id.to_string(),
            row.invocation_id.to_string(),
        ],
    )?;
    if inv_changed != 1 || att_changed != 1 {
        return Err(StoreError::StaleFence {
            message: "tentative d'invocation antérieure modifiée pendant la neutralisation"
                .to_owned(),
        });
    }

    tx_release_lease(tx, row.lease_id)?;
    tx_release_capacity_reservation_verified(tx, now, row.reservation_id)?;
    let cursor = append_event(
        tx,
        config,
        daemon,
        now,
        AdmissionUnit::Invocation(row.invocation_id),
        next_rev,
        row.project_id,
        "InvocationCheckpointed",
        &json!({
            "reservation_id": row.reservation_id,
            "checkpoint_evidence": obs.checkpoint_published,
            "neutralization_evidence": obs.continuation_neutralized,
            "wait_reason": reason,
            "recovered_prior_epoch": row.daemon_epoch.as_u64(),
        }),
    )?;
    Ok(WorkerNeutralizationOutcome::CompletedPriorEpoch {
        event_cursor: cursor,
    })
}

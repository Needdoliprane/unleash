// SPDX-License-Identifier: Apache-2.0
//! Persistance de la récupération du daemon.

use chrono::{DateTime, Utc};
use rusqlite::{Transaction, params};
use serde_json::{Map, Value};
use unleash_domain::{
    DaemonInstanceId, DaemonMode, Revision, Sequence, TimestampMs, transition_daemon_mode,
};
use unleash_protocol::{
    CommandReceipt, EventCausation, EventCausationKind, EventCursor, EventEnvelope, ReceiptState,
    Sensitivity, canonical_sha256,
};
use uuid::Uuid;

use crate::{
    DaemonStateRow, StoreConfig, StoreError, UnleashStore, WriteCriticality,
    commands::read_daemon_state_tx,
    ensure_global_execution_pool_tx,
    restore::{
        MaintenanceRestoreManifest, read_restore_barrier_manifest, remove_restore_barrier_file,
    },
    terminal_allocations::recover_undispatched_terminal_releases_tx,
};

mod classification;
mod invocations;
mod system_events;

pub use classification::RecoveryProcessVerdict;
use system_events::insert_system_event_tx;

const RECOVERY_STARTED_EVENT: &str = "DaemonRecoveryStarted";
const RECOVERY_READY_EVENT: &str = "DaemonReady";

/// Phase d'arrêt persistée dans le journal du daemon.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DaemonShutdownPhase {
    /// Début du drainage des exécuteurs.
    Draining,
    /// Fin du drainage et arrêt du daemon.
    Stopped,
}

impl DaemonShutdownPhase {
    /// Type de l'événement durable de cette phase.
    #[must_use]
    pub const fn event_type(self) -> &'static str {
        match self {
            Self::Draining => "DaemonStopRequested",
            Self::Stopped => "DaemonStopped",
        }
    }
}

/// Identité persistée d'un processus à vérifier pendant la récupération.
#[derive(Debug)]
pub struct RecoveryProcessRow {
    /// Identifiant de la ligne du processus.
    pub process_id: String,
    /// PID enregistré, si disponible.
    pub pid: Option<i64>,
    /// Identité de démarrage de l'OS enregistrée, si disponible.
    pub boot_identity: Option<String>,
    /// Identité de lancement du processus enregistrée, si disponible.
    pub start_identity: Option<String>,
    /// UID enregistré, conservé sous sa forme signée.
    pub owner_uid: i64,
}

impl UnleashStore {
    /// Lit les processus enregistrés comme `live` dans un snapshot du Store.
    ///
    /// # Errors
    /// Retourne une erreur si le snapshot ou le décodage d'une ligne échoue.
    pub fn read_live_processes_for_recovery(&self) -> Result<Vec<RecoveryProcessRow>, StoreError> {
        self.read_snapshot(|conn, _ctx| {
            let mut stmt = conn.prepare(
                "SELECT process_id, pid, boot_identity, start_identity, owner_uid
                 FROM processes WHERE state = 'live'",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(RecoveryProcessRow {
                    process_id: row.get(0)?,
                    pid: row.get(1)?,
                    boot_identity: row.get(2)?,
                    start_identity: row.get(3)?,
                    owner_uid: row.get(4)?,
                })
            })?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(StoreError::from_rusqlite)
        })
    }

    /// Engage l'entrée en récupération et son événement dans la même transaction.
    ///
    /// Retourne l'état engagé, le mode précédent et l'événement avec son curseur.
    /// Le premier démarrage conserve l'époque initiale. Les démarrages suivants
    /// l'incrémentent.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si l'état ou l'événement ne peuvent pas être engagés.
    pub fn enter_daemon_recovery(
        &self,
        boot_identity: &str,
        new_instance_id: DaemonInstanceId,
    ) -> Result<(DaemonStateRow, DaemonMode, EventEnvelope), StoreError> {
        let boot_identity = boot_identity.to_owned();
        let event_id = self.config().id_generator.new_uuid();

        self.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now_ms| {
            let mut row = read_daemon_state_tx(tx)?;
            let prior_recovery_count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM events WHERE event_type = ?1",
                [RECOVERY_STARTED_EVENT],
                |row| row.get(0),
            )?;
            let previous_mode = row.mode;
            if prior_recovery_count > 0 {
                row.daemon_epoch = row.daemon_epoch.next();
            }
            row.daemon_instance_id = new_instance_id;
            row.boot_identity = boot_identity;
            row.mode = DaemonMode::Recovering;
            row.revision = row.revision.next();
            row.started_at_ms = now_ms;

            tx.execute(
                "UPDATE daemon_state
                 SET daemon_epoch = ?1,
                     daemon_instance_id = ?2,
                     boot_identity = ?3,
                     mode = 'recovering',
                     revision = ?4,
                     started_at_ms = ?5
                 WHERE singleton = 1",
                params![
                    i64::try_from(row.daemon_epoch.as_u64()).unwrap_or(1),
                    row.daemon_instance_id.to_string(),
                    row.boot_identity,
                    i64::try_from(row.revision.as_u64()).unwrap_or(1),
                    now_ms.as_i64(),
                ],
            )?;
            let event = append_recovery_event(
                tx,
                &row,
                event_id,
                RecoveryEvent::Started { previous_mode },
                row.started_at_ms,
            )?;
            Ok((row, previous_mode, event))
        })
    }

    /// Engage le mode et l'événement de la phase d'arrêt dans la même transaction.
    /// Renvoie `None` si la phase est déjà engagée ou si le daemon est arrêté.
    ///
    /// # Errors
    /// Retourne une erreur si la transition ou l'engagement échoue.
    pub fn persist_daemon_shutdown_phase(
        &self,
        phase: DaemonShutdownPhase,
        payload: Map<String, Value>,
    ) -> Result<Option<EventEnvelope>, StoreError> {
        let target_mode = match phase {
            DaemonShutdownPhase::Draining => DaemonMode::Draining,
            DaemonShutdownPhase::Stopped => DaemonMode::Stopped,
        };
        let event_id = self.config().id_generator.new_uuid();
        self.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now_ms| {
            let row = read_daemon_state_tx(tx)?;
            if row.mode == target_mode || row.mode == DaemonMode::Stopped {
                return Ok(None);
            }
            let next_mode = transition_daemon_mode(row.mode, target_mode)?;
            let next_revision = row.revision.next();
            tx.execute(
                "UPDATE daemon_state SET mode = ?1, revision = ?2 WHERE singleton = 1",
                params![
                    next_mode.to_string(),
                    i64::try_from(next_revision.as_u64()).unwrap_or(1)
                ],
            )?;

            let event = insert_system_event_tx(
                tx,
                event_id,
                row.stream_id,
                "daemon",
                row.authority_generation.as_uuid(),
                next_revision,
                0,
                phase.event_type(),
                None,
                &format!("uid:{}", row.owner_uid),
                event_id,
                EventCausationKind::External,
                "daemon_shutdown",
                payload,
                Sensitivity::Public,
                now_ms,
            )?;
            Ok(Some(event))
        })
    }

    /// Classifie la reprise puis engage son mode final et les événements dans
    /// le writer unique. Les verdicts de processus proviennent d'une observation
    /// faite avant la transaction.
    ///
    /// # Errors
    /// Retourne une erreur si la classification, la transition ou sa
    /// persistance échoue.
    pub fn finish_daemon_recovery(
        &self,
        previous_mode: DaemonMode,
        started_event_id: Uuid,
        process_verdicts: Vec<(String, RecoveryProcessVerdict)>,
    ) -> Result<(DaemonStateRow, Vec<EventEnvelope>), StoreError> {
        let config = self.config().clone();
        let ready_event_id = config.id_generator.new_uuid();

        let (row, events) =
            self.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now_ms| {
                let row = read_daemon_state_tx(tx)?;
                let mut events = classification::classify_recovery_tx(
                    tx,
                    &config,
                    &row,
                    started_event_id,
                    process_verdicts,
                    now_ms,
                )?;
                let (barrier_events, keep_read_only_recovery) =
                    reconcile_interrupted_restore_barrier_tx(tx, &config, &row, now_ms)?;
                events.extend(barrier_events);
                let (row, completed) = Self::finish_daemon_recovery_tx(
                    tx,
                    &config,
                    row,
                    previous_mode,
                    keep_read_only_recovery,
                    ready_event_id,
                    started_event_id,
                    now_ms,
                )?;
                events.extend(completed);
                Ok((row, events))
            })?;
        // Retirer le fichier barrière uniquement après l'engagement durable en SQLite.
        remove_restore_barrier_file(&self.config().maintenance_dir)?;
        Ok((row, events))
    }

    /// Termine la récupération dans la transaction de classification en cours.
    /// Prend l'état lu dans cette transaction et retourne l'état résultant
    /// ainsi que les événements dans leur ordre d'insertion.
    ///
    /// # Errors
    /// Retourne une erreur si la transition ou la persistance échoue. L'appelant
    /// doit propager cette erreur pour annuler la transaction de classification.
    #[expect(
        clippy::too_many_arguments,
        reason = "Conserve la signature interne de transition finale enrichie par la barrière restore"
    )]
    fn finish_daemon_recovery_tx(
        tx: &Transaction<'_>,
        config: &StoreConfig,
        mut row: DaemonStateRow,
        previous_mode: DaemonMode,
        keep_read_only_recovery: bool,
        ready_event_id: Uuid,
        started_event_id: Uuid,
        now_ms: TimestampMs,
    ) -> Result<(DaemonStateRow, Vec<EventEnvelope>), StoreError> {
        let target_mode =
            if previous_mode == DaemonMode::ReadOnlyRecovery || keep_read_only_recovery {
                DaemonMode::ReadOnlyRecovery
            } else {
                DaemonMode::Ready
            };
        let next_mode = transition_daemon_mode(row.mode, target_mode)?;
        let next_revision = row.revision.next();

        let mut events = Vec::new();
        if next_mode == DaemonMode::Ready {
            events = recover_undispatched_terminal_releases_tx(tx, config, now_ms)?;
            ensure_global_execution_pool_tx(tx, config.id_generator.as_ref())?;
            let ready_daemon = DaemonStateRow {
                mode: next_mode,
                ..row.clone()
            };
            events.extend(recover_prior_epoch_provider_probes_tx(
                tx,
                config,
                &ready_daemon,
                started_event_id,
                now_ms,
            )?);
            events.extend(
                crate::provider_probes::expire_overdue_provider_probes_in_recovery_tx(
                    tx,
                    config,
                    &ready_daemon,
                    started_event_id,
                    now_ms,
                )?,
            );
            crate::mechanical_replay::recover_stuck_paused_or_cancelling_runs_tx(
                tx,
                config,
                &ready_daemon,
                now_ms,
            )?;
        }

        tx.execute(
            "UPDATE daemon_state SET mode = ?1, revision = ?2 WHERE singleton = 1",
            params![
                next_mode.to_string(),
                i64::try_from(next_revision.as_u64()).unwrap_or(1)
            ],
        )?;

        row.mode = next_mode;
        row.revision = next_revision;
        events.push(append_recovery_event(
            tx,
            &row,
            ready_event_id,
            RecoveryEvent::Ready { started_event_id },
            now_ms,
        )?);
        Ok((row, events))
    }
}

pub(crate) fn release_probe_capacity_and_leases_tx(
    tx: &Transaction<'_>,
    probe_id_str: &str,
    now_ms: TimestampMs,
) -> Result<(), StoreError> {
    let res_ids: Vec<String> = {
        let mut stmt = tx.prepare(
            "SELECT reservation_id FROM capacity_reservations
             WHERE owner_type = 'provider_probe' AND owner_id = ?1
               AND state IN ('held', 'reconciling')",
        )?;
        let iter = stmt.query_map([probe_id_str], |r| r.get(0))?;
        iter.collect::<Result<Vec<_>, _>>()?
    };
    for res_str in res_ids {
        let res_id: unleash_domain::ReservationId = res_str.parse()?;
        crate::budgets::tx_release_capacity_reservation_verified(tx, now_ms, res_id)?;
    }

    let lease_ids: Vec<String> = {
        let mut stmt = tx.prepare(
            "SELECT lease_id FROM resource_leases
             WHERE owner_type = 'provider_probe' AND owner_id = ?1
               AND state IN ('held', 'suspect', 'reconciling')",
        )?;
        let iter = stmt.query_map([probe_id_str], |r| r.get(0))?;
        iter.collect::<Result<Vec<_>, _>>()?
    };
    for lease_str in lease_ids {
        let lease_id: unleash_domain::LeaseId = lease_str.parse()?;
        crate::leases::tx_release_lease(tx, lease_id)?;
    }
    Ok(())
}

struct PriorEpochProbeRow {
    probe_id: String,
    probe_rev: i64,
    action_id: Option<String>,
    project_id: Option<String>,
    deadline_ms: Option<i64>,
}

pub(crate) fn probe_has_dispatch_tx(
    tx: &Transaction<'_>,
    action_id: Option<&str>,
) -> Result<bool, StoreError> {
    let Some(aid_str) = action_id else {
        return Ok(false);
    };
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM action_dispatches WHERE action_id = ?1)
             OR EXISTS(SELECT 1 FROM broker_dispatches WHERE action_id = ?1)
             OR EXISTS(
                 SELECT 1 FROM broker_phase_records
                 WHERE action_id = ?1
                   AND (phase_key = 'dispatch' OR phase_key LIKE 'observation:%')
             )",
        [aid_str],
        |r| r.get(0),
    )?)
}

pub(crate) struct RecoveryProbeRefusalSpec<'a> {
    pub(crate) probe_id: &'a str,
    pub(crate) next_probe_rev: u64,
    pub(crate) action_id: Option<&'a str>,
    pub(crate) project_id: Option<&'a str>,
    pub(crate) reason: &'a str,
}

pub(crate) fn append_recovery_probe_refused_event_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    ready_daemon: &DaemonStateRow,
    started_event_id: Uuid,
    now_ms: TimestampMs,
    spec: &RecoveryProbeRefusalSpec<'_>,
) -> Result<Option<EventEnvelope>, StoreError> {
    let Ok(probe_uuid) = spec.probe_id.parse::<Uuid>() else {
        return Ok(None);
    };
    let project_id = spec
        .project_id
        .and_then(|s| s.parse::<unleash_domain::ProjectId>().ok());
    let event_id = config.id_generator.new_uuid();
    let mut payload = Map::new();
    payload.insert(
        "probe_id".to_owned(),
        Value::String(spec.probe_id.to_owned()),
    );
    if let Some(aid_str) = spec.action_id {
        payload.insert("action_id".to_owned(), Value::String(aid_str.to_owned()));
    }
    payload.insert("reason".to_owned(), Value::String(spec.reason.to_owned()));
    let env = insert_system_event_tx(
        tx,
        event_id,
        ready_daemon.stream_id,
        "provider_probe",
        probe_uuid,
        Revision::new(spec.next_probe_rev),
        0,
        "ProviderProbeQueuedRefused",
        project_id,
        "system:scheduler",
        probe_uuid,
        EventCausationKind::Event,
        &started_event_id.to_string(),
        payload,
        Sensitivity::Restricted,
        now_ms,
    )?;
    for destination in ["clients", "harness"] {
        tx.execute(
            "INSERT INTO outbox(event_id,destination,state,next_attempt_at_ms,authority_generation,consumer_version,delivery_key)
             VALUES(?1,?2,'pending',?3,?4,?5,?6)",
            params![
                event_id.to_string(),
                destination,
                now_ms.as_i64(),
                ready_daemon.authority_generation.to_string(),
                config.consumer_version,
                format!("{event_id}:{destination}")
            ],
        )?;
    }
    Ok(Some(env))
}

fn finalize_undispatched_prior_epoch_probe_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    ready_daemon: &DaemonStateRow,
    started_event_id: Uuid,
    now_ms: TimestampMs,
    probe: &PriorEpochProbeRow,
) -> Result<Option<EventEnvelope>, StoreError> {
    release_probe_capacity_and_leases_tx(tx, &probe.probe_id, now_ms)?;
    if let Some(ref aid_str) = probe.action_id {
        tx.execute(
            "UPDATE actions
             SET state = 'cancelled', revision = revision + 1, updated_at_ms = ?1
             WHERE action_id = ?2
               AND state IN ('prepared', 'authorizing', 'authorized', 'approval_required')",
            params![now_ms.as_i64(), aid_str],
        )?;
        let action_id: unleash_domain::ActionId = aid_str.parse()?;
        crate::budgets::tx_release_action_budget_if_open(tx, action_id)?;
    }
    tx.execute(
        "UPDATE model_calls SET state = 'failed', revision = revision + 1
         WHERE provider_probe_id = ?1 AND state = 'prepared'",
        [&probe.probe_id],
    )?;
    let reason = if probe.deadline_ms.is_some_and(|d| d <= now_ms.as_i64()) {
        "deadline_expired"
    } else {
        "prior_epoch_aborted"
    };
    let next_probe_rev = u64::try_from(probe.probe_rev)
        .unwrap_or(0)
        .saturating_add(1);
    let next_rev_i64 = i64::try_from(next_probe_rev).unwrap_or(1);
    tx.execute(
        "UPDATE provider_probes
         SET state = 'failed', wait_reason = ?1, admission_class = NULL, revision = ?2
         WHERE probe_id = ?3 AND revision = ?4",
        params![reason, next_rev_i64, &probe.probe_id, probe.probe_rev],
    )?;
    append_recovery_probe_refused_event_tx(
        tx,
        config,
        ready_daemon,
        started_event_id,
        now_ms,
        &RecoveryProbeRefusalSpec {
            probe_id: &probe.probe_id,
            next_probe_rev,
            action_id: probe.action_id.as_deref(),
            project_id: probe.project_id.as_deref(),
            reason,
        },
    )
}

fn recover_prior_epoch_provider_probes_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    ready_daemon: &DaemonStateRow,
    started_event_id: Uuid,
    now_ms: TimestampMs,
) -> Result<Vec<EventEnvelope>, StoreError> {
    use rusqlite::OptionalExtension;

    let cur_epoch = i64::try_from(ready_daemon.daemon_epoch.as_u64()).unwrap_or(i64::MAX);
    let auth_str = ready_daemon.authority_generation.to_string();

    let rows: Vec<PriorEpochProbeRow> = {
        let mut stmt = tx.prepare(
            "SELECT p.probe_id,
                    p.revision,
                    COALESCE(tc.action_id, gc.action_id),
                    COALESCE(tc.project_id, gc.project_id),
                    COALESCE(
                        json_extract(tc.context_json, '$.deadline'),
                        json_extract(gc.context_json, '$.deadline')
                    )
             FROM provider_probes p
             LEFT JOIN provider_probe_transport_contexts tc ON tc.probe_id = p.probe_id
             LEFT JOIN provider_probe_contexts gc ON gc.probe_id = p.probe_id
             WHERE p.authority_generation = ?1
               AND p.daemon_epoch < ?2
               AND p.state IN ('queued', 'admitted', 'running', 'reconciling')
             ORDER BY p.queued_at_ms ASC, p.probe_id ASC",
        )?;
        let iter = stmt.query_map(params![auth_str, cur_epoch], |r| {
            Ok(PriorEpochProbeRow {
                probe_id: r.get(0)?,
                probe_rev: r.get(1)?,
                action_id: r.get(2)?,
                project_id: r.get(3)?,
                deadline_ms: r.get(4)?,
            })
        })?;
        iter.collect::<Result<Vec<_>, _>>()?
    };

    let mut emitted = Vec::new();
    for probe in rows {
        let has_dispatch = probe_has_dispatch_tx(tx, probe.action_id.as_deref())?;

        if !has_dispatch {
            if let Some(ev) = finalize_undispatched_prior_epoch_probe_tx(
                tx,
                config,
                ready_daemon,
                started_event_id,
                now_ms,
                &probe,
            )? {
                emitted.push(ev);
            }
            continue;
        }

        let action_state: Option<String> = if let Some(ref aid_str) = probe.action_id {
            tx.query_row(
                "SELECT state FROM actions WHERE action_id = ?1",
                [aid_str],
                |r| r.get(0),
            )
            .optional()?
        } else {
            None
        };

        if matches!(
            action_state.as_deref(),
            Some("observed_success" | "observed_failure" | "denied" | "cancelled")
        ) {
            release_probe_capacity_and_leases_tx(tx, &probe.probe_id, now_ms)?;
            let next_rev_i64 = probe.probe_rev.saturating_add(1);
            tx.execute(
                "UPDATE provider_probes
                 SET state = 'ended', wait_reason = NULL, admission_class = NULL, revision = ?1
                 WHERE probe_id = ?2 AND revision = ?3",
                params![next_rev_i64, &probe.probe_id, probe.probe_rev],
            )?;
        }
        // Any dispatched probe whose action is `outcome_unknown` (or still un-reconciled) keeps its conservative slot/lease lock.
    }
    Ok(emitted)
}

fn reconcile_interrupted_restore_barrier_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    row: &DaemonStateRow,
    now_ms: TimestampMs,
) -> Result<(Vec<EventEnvelope>, bool), StoreError> {
    let barrier_opt = read_restore_barrier_manifest(&config.maintenance_dir)?;
    let has_active_restore_row: bool = tx.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM restore_requests
             WHERE state IN ('requested', 'neutralizing', 'capsule_ready', 'handed_over')
         )",
        [],
        |r| r.get(0),
    )?;
    tx.execute(
        "UPDATE restore_requests
         SET state = 'blocked',
             blocked_reason = COALESCE(blocked_reason, 'restauration interrompue pendant la reprise'),
             capsule_object_hash = NULL,
             revision = revision + 1
         WHERE state IN ('requested', 'neutralizing', 'capsule_ready')",
        [],
    )?;
    let keep_read_only_recovery = barrier_opt.is_some() || has_active_restore_row;
    let mut events = Vec::new();
    if let Some(ref barrier) = barrier_opt
        && barrier.source_authority_generation == row.authority_generation
        && let Some(ev) = record_interrupted_barrier_blocked_tx(tx, config, row, barrier, now_ms)?
    {
        events.push(ev);
    }
    Ok((events, keep_read_only_recovery))
}

fn insert_interrupted_barrier_receipt_and_request_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    row: &DaemonStateRow,
    barrier: &MaintenanceRestoreManifest,
    seq: Sequence,
    blocked_reason: &str,
    now_ms: TimestampMs,
) -> Result<(), StoreError> {
    let restore_id_str = barrier.restore_id.to_string();
    let receipt_id_str = barrier.command_receipt_id.to_string();
    let cmd_id_str = barrier.command_id.to_string();
    let auth_str = row.authority_generation.to_string();
    let ts =
        DateTime::<Utc>::from_timestamp_millis(now_ms.as_i64()).unwrap_or(DateTime::UNIX_EPOCH);
    let receipt = CommandReceipt {
        receipt_id: barrier.command_receipt_id,
        command_id: barrier.command_id,
        accepted_at: ts,
        aggregate_id: barrier.restore_id.as_uuid(),
        new_revision: Revision::new(1),
        operation_id: None,
        state: ReceiptState::Blocked,
        event_cursor: EventCursor::new(row.stream_id, seq),
        result_ref: Some(format!("restore:{restore_id_str}")),
    };
    let receipt_json = serde_json::to_string(&receipt)?;
    let retained_until_ms = now_ms.as_i64().saturating_add(
        i64::from(config.default_receipt_retention_days).saturating_mul(86_400_000),
    );
    let seq_i64 = i64::try_from(seq.as_u64()).unwrap_or(0);
    tx.execute(
        "INSERT INTO command_receipts
         (actor_id, command_id, authority_generation, receipt_id, request_id,
          command_type, command_digest, aggregate_id, state, response_state,
          response_json, response_retained_until_ms, first_event_seq, last_event_seq,
          committed_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, 'RestoreBackup', ?6, ?7, 'blocked', 'full',
                 ?8, ?9, ?10, ?10, ?11)",
        params![
            barrier.actor_id,
            cmd_id_str,
            auth_str,
            receipt_id_str,
            restore_id_str,
            barrier.command_digest.as_prefixed_str(),
            restore_id_str,
            receipt_json,
            retained_until_ms,
            seq_i64,
            now_ms.as_i64(),
        ],
    )?;
    tx.execute(
        "INSERT INTO restore_requests
         (restore_id, command_receipt_id, backup_id, source_authority_generation,
          state, blocked_reason, capsule_object_hash, revision)
         VALUES (?1, ?2, ?3, ?4, 'blocked', ?5, NULL, 1)",
        params![
            restore_id_str,
            receipt_id_str,
            barrier.backup_id.to_string(),
            auth_str,
            blocked_reason,
        ],
    )?;
    Ok(())
}

fn insert_interrupted_barrier_event_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    row: &DaemonStateRow,
    barrier: &MaintenanceRestoreManifest,
    blocked_reason: &str,
    now_ms: TimestampMs,
) -> Result<EventEnvelope, StoreError> {
    let restore_id_str = barrier.restore_id.to_string();
    let cmd_id_str = barrier.command_id.to_string();
    let receipt_id_str = barrier.command_receipt_id.to_string();
    let payload = serde_json::Map::from_iter([
        (
            "restore_id".to_owned(),
            Value::String(restore_id_str.clone()),
        ),
        (
            "backup_id".to_owned(),
            Value::String(barrier.backup_id.to_string()),
        ),
        (
            "source_authority_generation".to_owned(),
            Value::String(row.authority_generation.to_string()),
        ),
        (
            "blocked_reason".to_owned(),
            Value::String(blocked_reason.to_owned()),
        ),
    ]);
    let payload_val = Value::Object(payload.clone());
    let payload_json = serde_json::to_string(&payload_val)?;
    let payload_hash = canonical_sha256(&payload_val)?;
    let event_id = config.id_generator.new_uuid();
    let event_rev: i64 = tx.query_row(
        "SELECT COALESCE(MAX(aggregate_revision), 0) + 1
         FROM events WHERE aggregate_type = 'restore_request' AND aggregate_id = ?1",
        [&restore_id_str],
        |r| r.get(0),
    )?;
    tx.execute(
        "INSERT INTO events
         (event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision, event_ordinal,
          event_type, schema_version, project_id, actor_ref, actor_id, occurred_at_ms,
          recorded_at_ms, payload_json, payload_state, payload_hash, sensitivity,
          command_actor_id, command_id, causation_kind, causation_id, causation_receipt_id,
          correlation_id)
         VALUES (?1, ?2, 'restore_request', ?3, ?4, 0, 'RestorationBlocked', 1, NULL, ?5, ?5,
                 ?6, ?6, ?7, 'full', ?8, 'restricted', ?5, ?9, 'command', ?10, ?10, ?3)",
        params![
            event_id.to_string(),
            row.stream_id.to_string(),
            restore_id_str,
            event_rev,
            barrier.actor_id,
            now_ms.as_i64(),
            payload_json,
            payload_hash.as_prefixed_str(),
            cmd_id_str,
            receipt_id_str,
        ],
    )?;
    let seq = Sequence::new(u64::try_from(tx.last_insert_rowid()).unwrap_or(0));
    let ts =
        DateTime::<Utc>::from_timestamp_millis(now_ms.as_i64()).unwrap_or(DateTime::UNIX_EPOCH);
    Ok(EventEnvelope {
        event_id,
        stream_id: row.stream_id,
        sequence: seq,
        event_type: String::from("RestorationBlocked"),
        schema_version: 1,
        occurred_at: ts,
        recorded_at: ts,
        project_id: None,
        aggregate_id: barrier.restore_id.as_uuid(),
        aggregate_revision: Revision::new(u64::try_from(event_rev).unwrap_or(1)),
        actor_ref: barrier.actor_id.clone(),
        correlation_id: barrier.restore_id.as_uuid(),
        causation: EventCausation {
            kind: EventCausationKind::Command,
            id: receipt_id_str,
        },
        command_id: Some(barrier.command_id),
        payload_hash,
        payload,
        sensitivity: Sensitivity::Restricted,
    })
}

fn record_interrupted_barrier_blocked_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    row: &DaemonStateRow,
    barrier: &MaintenanceRestoreManifest,
    now_ms: TimestampMs,
) -> Result<Option<EventEnvelope>, StoreError> {
    let cmd_id_str = barrier.command_id.to_string();
    let restore_id_str = barrier.restore_id.to_string();
    let rcpt_already: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM command_receipts WHERE actor_id = ?1 AND command_id = ?2)",
        params![barrier.actor_id, cmd_id_str],
        |r| r.get(0),
    )?;
    let req_already: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM restore_requests WHERE restore_id = ?1)",
        [&restore_id_str],
        |r| r.get(0),
    )?;
    if rcpt_already || req_already {
        return Ok(None);
    }

    let blocked_reason = "restauration interrompue pendant la neutralisation avant complétion";
    let ev = insert_interrupted_barrier_event_tx(tx, config, row, barrier, blocked_reason, now_ms)?;
    insert_interrupted_barrier_receipt_and_request_tx(
        tx,
        config,
        row,
        barrier,
        ev.sequence,
        blocked_reason,
        now_ms,
    )?;
    Ok(Some(ev))
}

#[derive(Clone, Copy)]
enum RecoveryEvent {
    Started { previous_mode: DaemonMode },
    Ready { started_event_id: Uuid },
}

fn append_recovery_event(
    tx: &Transaction<'_>,
    row: &DaemonStateRow,
    event_id: Uuid,
    event: RecoveryEvent,
    now_ms: TimestampMs,
) -> Result<EventEnvelope, StoreError> {
    let instance_id = row.daemon_instance_id.to_string();
    let aggregate_id = row.authority_generation.as_uuid();
    let actor_ref = format!("uid:{}", row.owner_uid);
    let epoch_entry = (
        "daemon_epoch".to_owned(),
        Value::from(row.daemon_epoch.as_u64()),
    );
    let instance_entry = (
        "daemon_instance_id".to_owned(),
        Value::String(instance_id.clone()),
    );
    let (event_type, payload, causation, sql_causation_kind, correlation_id) = match event {
        RecoveryEvent::Started { previous_mode } => (
            RECOVERY_STARTED_EVENT,
            Map::from_iter([
                epoch_entry,
                instance_entry,
                (
                    "previous_mode".to_owned(),
                    Value::String(previous_mode.to_string()),
                ),
            ]),
            EventCausation {
                kind: EventCausationKind::External,
                id: instance_id,
            },
            "external",
            event_id,
        ),
        RecoveryEvent::Ready { started_event_id } => (
            RECOVERY_READY_EVENT,
            Map::from_iter([
                ("mode".to_owned(), Value::String(row.mode.to_string())),
                epoch_entry,
                instance_entry,
            ]),
            EventCausation {
                kind: EventCausationKind::Event,
                id: started_event_id.to_string(),
            },
            "event",
            started_event_id,
        ),
    };
    let payload_json = serde_json::to_string(&payload)?;
    let payload_hash = canonical_sha256(&payload)?;

    tx.execute(
        "INSERT INTO events
         (event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision, event_ordinal,
          event_type, schema_version, project_id, actor_ref, actor_id, occurred_at_ms, recorded_at_ms,
          payload_json, payload_state, payload_hash, sensitivity, command_actor_id, command_id,
          causation_kind, causation_id, causation_receipt_id, correlation_id)
         VALUES (?1, ?2, 'daemon', ?3, ?4, 0, ?5, 1, NULL, ?6, ?6, ?7, ?7,
                 ?8, 'full', ?9, 'public', NULL, NULL, ?10, ?11, NULL, ?12)",
        params![
            event_id.to_string(),
            row.stream_id.to_string(),
            aggregate_id.to_string(),
            i64::try_from(row.revision.as_u64()).unwrap_or(1),
            event_type,
            actor_ref,
            now_ms.as_i64(),
            payload_json,
            payload_hash.as_prefixed_str(),
            sql_causation_kind,
            causation.id,
            correlation_id.to_string(),
        ],
    )?;
    let sequence = Sequence::new(u64::try_from(tx.last_insert_rowid()).unwrap_or(1));
    let timestamp =
        DateTime::<Utc>::from_timestamp_millis(now_ms.as_i64()).unwrap_or(DateTime::UNIX_EPOCH);
    Ok(EventEnvelope {
        event_id,
        stream_id: row.stream_id,
        sequence,
        event_type: event_type.to_owned(),
        schema_version: 1,
        occurred_at: timestamp,
        recorded_at: timestamp,
        project_id: None,
        aggregate_id,
        aggregate_revision: row.revision,
        actor_ref,
        correlation_id,
        causation,
        command_id: None,
        payload_hash,
        payload,
        sensitivity: Sensitivity::Public,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::ReceiptInspectionOutcome;
    use crate::restore::{
        RESTORE_BARRIER_FILENAME, RestoreRequestState, write_restore_barrier_manifest,
    };
    use unleash_domain::{ActorId, BackupId, CommandId, ReceiptId, RestoreId, Sha256Digest};

    fn bootstrap_ready_store(dir: &std::path::Path) -> (UnleashStore, DaemonStateRow) {
        let store = UnleashStore::open(StoreConfig::new(dir)).unwrap();
        let (_, prev, ev) = store
            .enter_daemon_recovery("boot-0", DaemonInstanceId::from_u128(0xD001))
            .unwrap();
        let (row, _) = store
            .finish_daemon_recovery(prev, ev.event_id, Vec::new())
            .unwrap();
        assert_eq!(row.mode, DaemonMode::Ready);
        (store, row)
    }

    fn make_test_barrier(
        auth: unleash_domain::AuthorityGeneration,
        actor: &str,
        seed: u128,
    ) -> MaintenanceRestoreManifest {
        MaintenanceRestoreManifest {
            restore_id: RestoreId::from_uuid(Uuid::from_u128(seed + 1)),
            command_receipt_id: ReceiptId::from_uuid(Uuid::from_u128(seed + 2)),
            actor_id: actor.to_owned(),
            command_id: CommandId::from_u128(seed + 3),
            command_digest: Sha256Digest::from_bytes(b"restore-cmd-digest"),
            backup_id: BackupId::from_uuid(Uuid::from_u128(seed + 4)),
            source_authority_generation: auth,
            state: RestoreRequestState::Neutralizing,
            blocked_reason: None,
            updated_at_ms: TimestampMs::new(1_000),
            history: Vec::new(),
        }
    }

    #[test]
    fn interrupted_draining_restore_barrier_recovers_into_read_only_recovery_with_blocked_receipt()
    {
        let dir = unleash_testkit::local_test_dir("draining-barrier-recovery").unwrap();
        let (store, ready_row) = bootstrap_ready_store(dir.path());
        let actor_id = ActorId::new("user:crash-restore").unwrap();
        let barrier = make_test_barrier(
            ready_row.authority_generation,
            actor_id.as_str(),
            0xABCD_0000,
        );

        store
            .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
                tx.execute(
                    "UPDATE daemon_state SET mode = 'draining', revision = revision + 1 WHERE singleton = 1",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
        write_restore_barrier_manifest(&store.config().maintenance_dir, &barrier).unwrap();
        assert!(
            store
                .config()
                .maintenance_dir
                .join(RESTORE_BARRIER_FILENAME)
                .exists()
        );

        let (_, prev1, ev1) = store
            .enter_daemon_recovery("boot-1", DaemonInstanceId::from_u128(0xD002))
            .unwrap();
        assert_eq!(prev1, DaemonMode::Draining);
        let (final_row, recovery_events) = store
            .finish_daemon_recovery(prev1, ev1.event_id, Vec::new())
            .unwrap();
        assert_eq!(
            final_row.mode,
            DaemonMode::ReadOnlyRecovery,
            "crashed restore barrier MUST recover into ReadOnlyRecovery, NEVER Ready"
        );
        assert!(
            recovery_events
                .iter()
                .any(|e| e.event_type == "RestorationBlocked")
        );

        let ReceiptInspectionOutcome::Full(ins) = store
            .inspect_command_receipt(&actor_id, barrier.command_id)
            .unwrap()
        else {
            panic!("expected full blocked receipt after interrupted restore recovery");
        };
        assert_eq!(ins.receipt.state, ReceiptState::Blocked);
        assert_eq!(ins.receipt.receipt_id, barrier.command_receipt_id);

        let rr_state: String = store
            .read_snapshot(|conn, _| {
                Ok(conn.query_row(
                    "SELECT state FROM restore_requests WHERE restore_id = ?1",
                    [barrier.restore_id.to_string()],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(rr_state, "blocked");
        assert!(
            read_restore_barrier_manifest(&store.config().maintenance_dir)
                .unwrap()
                .is_none()
        );
        store.shutdown().unwrap();
    }

    #[test]
    fn handed_over_restore_with_stale_barrier_stays_read_only_without_overwriting() {
        let dir = unleash_testkit::local_test_dir("handed-over-barrier-recovery").unwrap();
        let (store, ready_row) = bootstrap_ready_store(dir.path());
        let actor_id = ActorId::new("user:handed").unwrap();
        let barrier = make_test_barrier(
            ready_row.authority_generation,
            actor_id.as_str(),
            0xEEEE_0000,
        );

        let rcpt = CommandReceipt {
            receipt_id: barrier.command_receipt_id,
            command_id: barrier.command_id,
            accepted_at: DateTime::UNIX_EPOCH,
            aggregate_id: barrier.restore_id.as_uuid(),
            new_revision: Revision::new(1),
            operation_id: None,
            state: ReceiptState::Accepted,
            event_cursor: EventCursor::new(ready_row.stream_id, Sequence::new(1)),
            result_ref: Some(format!("restore:{}", barrier.restore_id)),
        };
        let rcpt_json = serde_json::to_string(&rcpt).unwrap();
        let b_clone = barrier.clone();
        store
            .execute_in_writer_tx(WriteCriticality::Critical, move |tx, now_ms| {
                tx.execute(
                    "INSERT INTO command_receipts
                     (actor_id, command_id, authority_generation, receipt_id, request_id,
                      command_type, command_digest, aggregate_id, state, response_state,
                      response_json, response_retained_until_ms, first_event_seq, last_event_seq,
                      committed_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, 'RestoreBackup', ?6, ?7, 'accepted', 'full',
                             ?8, ?9, 1, 1, ?10)",
                    params![
                        b_clone.actor_id,
                        b_clone.command_id.to_string(),
                        ready_row.authority_generation.to_string(),
                        b_clone.command_receipt_id.to_string(),
                        b_clone.restore_id.to_string(),
                        b_clone.command_digest.as_prefixed_str(),
                        b_clone.restore_id.to_string(),
                        rcpt_json,
                        now_ms.as_i64() + 1_000_000,
                        now_ms.as_i64(),
                    ],
                )?;
                tx.execute(
                    "INSERT INTO restore_requests
                     (restore_id, command_receipt_id, backup_id, source_authority_generation,
                      state, blocked_reason, capsule_object_hash, revision)
                     VALUES (?1, ?2, ?3, ?4, 'handed_over', NULL, NULL, 1)",
                    params![
                        b_clone.restore_id.to_string(),
                        b_clone.command_receipt_id.to_string(),
                        b_clone.backup_id.to_string(),
                        ready_row.authority_generation.to_string(),
                    ],
                )?;
                tx.execute(
                    "UPDATE daemon_state SET mode = 'read_only_recovery', revision = revision + 1 WHERE singleton = 1",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
        write_restore_barrier_manifest(&store.config().maintenance_dir, &barrier).unwrap();

        let (_, prev1, ev1) = store
            .enter_daemon_recovery("boot-1", DaemonInstanceId::from_u128(0xE002))
            .unwrap();
        let (final_row, recovery_events) = store
            .finish_daemon_recovery(prev1, ev1.event_id, Vec::new())
            .unwrap();
        assert_eq!(final_row.mode, DaemonMode::ReadOnlyRecovery);
        assert!(
            !recovery_events
                .iter()
                .any(|e| e.event_type == "RestorationBlocked")
        );
        let rr_state: String = store
            .read_snapshot(|conn, _| {
                Ok(conn.query_row(
                    "SELECT state FROM restore_requests WHERE restore_id = ?1",
                    [barrier.restore_id.to_string()],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(rr_state, "handed_over");
        assert!(
            read_restore_barrier_manifest(&store.config().maintenance_dir)
                .unwrap()
                .is_none()
        );
        store.shutdown().unwrap();
    }
}

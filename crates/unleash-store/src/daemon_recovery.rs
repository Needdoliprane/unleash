// SPDX-License-Identifier: Apache-2.0
//! Persistance de la récupération du daemon.

use chrono::{DateTime, Utc};
use rusqlite::{Transaction, params};
use serde_json::{Map, Value};
use unleash_domain::{DaemonInstanceId, DaemonMode, Sequence, TimestampMs, transition_daemon_mode};
use unleash_protocol::{
    EventCausation, EventCausationKind, EventEnvelope, Sensitivity, canonical_sha256,
};
use uuid::Uuid;

use crate::{
    DaemonStateRow, StoreConfig, StoreError, UnleashStore, WriteCriticality,
    commands::read_daemon_state_tx, ensure_global_execution_pool_tx,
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
            let (row, completed) = Self::finish_daemon_recovery_tx(
                tx,
                &config,
                row,
                previous_mode,
                ready_event_id,
                started_event_id,
                now_ms,
            )?;
            events.extend(completed);
            Ok((row, events))
        })
    }

    /// Termine la récupération dans la transaction de classification en cours.
    /// Prend l'état lu dans cette transaction et retourne l'état résultant
    /// ainsi que les événements dans leur ordre d'insertion.
    ///
    /// # Errors
    /// Retourne une erreur si la transition ou la persistance échoue. L'appelant
    /// doit propager cette erreur pour annuler la transaction de classification.
    fn finish_daemon_recovery_tx(
        tx: &Transaction<'_>,
        config: &StoreConfig,
        mut row: DaemonStateRow,
        previous_mode: DaemonMode,
        ready_event_id: Uuid,
        started_event_id: Uuid,
        now_ms: TimestampMs,
    ) -> Result<(DaemonStateRow, Vec<EventEnvelope>), StoreError> {
        let target_mode = if previous_mode == DaemonMode::ReadOnlyRecovery {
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

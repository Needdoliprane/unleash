// SPDX-License-Identifier: Apache-2.0
//! Persistance de l'entrée du daemon en mode de récupération.

use chrono::{DateTime, Utc};
use rusqlite::{Transaction, params};
use serde_json::{Map, Value};
use unleash_domain::{DaemonInstanceId, DaemonMode, Sequence};
use unleash_protocol::{
    EventCausation, EventCausationKind, EventEnvelope, Sensitivity, canonical_sha256,
};
use uuid::Uuid;

use crate::{
    DaemonStateRow, StoreError, UnleashStore, WriteCriticality, commands::read_daemon_state_tx,
};

const RECOVERY_STARTED_EVENT: &str = "DaemonRecoveryStarted";

impl UnleashStore {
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
            let event = append_recovery_started_event(tx, &row, previous_mode, event_id)?;
            Ok((row, previous_mode, event))
        })
    }
}

fn append_recovery_started_event(
    tx: &Transaction<'_>,
    row: &DaemonStateRow,
    previous_mode: DaemonMode,
    event_id: Uuid,
) -> Result<EventEnvelope, StoreError> {
    let instance_id = row.daemon_instance_id.to_string();
    let aggregate_id = row.authority_generation.as_uuid();
    let actor_ref = format!("uid:{}", row.owner_uid);
    let payload = Map::from_iter([
        (
            "daemon_epoch".to_owned(),
            Value::from(row.daemon_epoch.as_u64()),
        ),
        (
            "daemon_instance_id".to_owned(),
            Value::String(instance_id.clone()),
        ),
        (
            "previous_mode".to_owned(),
            Value::String(previous_mode.to_string()),
        ),
    ]);
    let payload_json = serde_json::to_string(&payload)?;
    let payload_hash = canonical_sha256(&payload)?;

    tx.execute(
        "INSERT INTO events
         (event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision, event_ordinal,
          event_type, schema_version, project_id, actor_ref, actor_id, occurred_at_ms, recorded_at_ms,
          payload_json, payload_state, payload_hash, sensitivity, command_actor_id, command_id,
          causation_kind, causation_id, causation_receipt_id, correlation_id)
         VALUES (?1, ?2, 'daemon', ?3, ?4, 0, ?5, 1, NULL, ?6, ?6, ?7, ?7,
                 ?8, 'full', ?9, 'public', NULL, NULL, 'external', ?10, NULL, ?1)",
        params![
            event_id.to_string(),
            row.stream_id.to_string(),
            aggregate_id.to_string(),
            i64::try_from(row.revision.as_u64()).unwrap_or(1),
            RECOVERY_STARTED_EVENT,
            actor_ref,
            row.started_at_ms.as_i64(),
            payload_json,
            payload_hash.as_prefixed_str(),
            instance_id,
        ],
    )?;
    let sequence = Sequence::new(u64::try_from(tx.last_insert_rowid()).unwrap_or(1));
    let timestamp = DateTime::<Utc>::from_timestamp_millis(row.started_at_ms.as_i64())
        .unwrap_or(DateTime::UNIX_EPOCH);
    Ok(EventEnvelope {
        event_id,
        stream_id: row.stream_id,
        sequence,
        event_type: RECOVERY_STARTED_EVENT.to_owned(),
        schema_version: 1,
        occurred_at: timestamp,
        recorded_at: timestamp,
        project_id: None,
        aggregate_id,
        aggregate_revision: row.revision,
        actor_ref,
        correlation_id: event_id,
        causation: EventCausation {
            kind: EventCausationKind::External,
            id: instance_id,
        },
        command_id: None,
        payload_hash,
        payload,
        sensitivity: Sensitivity::Public,
    })
}

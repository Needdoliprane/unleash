use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use sqlx::MySqlConnection;
use unleash_domain::{
    ClockPort, DaemonEpoch, DaemonInstanceId, DaemonMode, Revision, Sequence, TimestampMs,
};
use unleash_protocol::{
    EventCausation, EventCausationKind, EventEnvelope, MAX_WIRE_REVISION, Sensitivity,
    canonical_sha256,
};

use super::{LedgerState, advance_event_sequence, next_event_sequence, unavailable};
use crate::{DaemonStateRow, StoreError, SystemUtcClock};

pub(super) const RECOVERY_STARTED: &str = "DaemonRecoveryStarted";

type DaemonRow = (
    u32,
    String,
    u64,
    String,
    String,
    String,
    i64,
    String,
    u64,
    i64,
);

pub(super) async fn read_daemon_state(
    connection: &mut MySqlConnection,
) -> Result<DaemonStateRow, StoreError> {
    let row: DaemonRow = sqlx::query_as(
        "SELECT owner_uid, authority_generation, daemon_epoch, daemon_instance_id, boot_identity,
                stream_id, schema_version, daemon_mode, daemon_revision, daemon_started_at_ms
         FROM mysql_project_ledger WHERE singleton = 1",
    )
    .fetch_one(connection)
    .await
    .map_err(|_| unavailable("lecture de l'état daemon"))?;
    let (owner_uid, authority, epoch, instance, boot, stream, version, mode, revision, started) =
        row;
    let mode = match mode.as_str() {
        "ready" => DaemonMode::Ready,
        "recovering" => DaemonMode::Recovering,
        _ => {
            return Err(StoreError::InvariantViolation(
                "mode du daemon MySQL divergent".into(),
            ));
        }
    };
    Ok(DaemonStateRow {
        owner_uid,
        authority_generation: authority.parse()?,
        daemon_epoch: DaemonEpoch::new(epoch),
        daemon_instance_id: instance.parse()?,
        boot_identity: boot,
        stream_id: stream.parse()?,
        schema_version: version,
        mode,
        revision: Revision::new(revision),
        started_at_ms: TimestampMs::new(started),
    })
}

pub(super) async fn enter(
    connection: &mut MySqlConnection,
    ledger: &LedgerState,
    boot_identity: &str,
    instance: DaemonInstanceId,
) -> Result<(DaemonStateRow, DaemonMode, EventEnvelope), StoreError> {
    let sequence = next_event_sequence(ledger.cursor.sequence)?;
    let mut state = read_daemon_state(connection).await?;
    if state.authority_generation != ledger.authority_generation
        || state.stream_id != ledger.cursor.stream_id
    {
        return Err(StoreError::StaleFence {
            message: "état daemon et flux MySQL divergents".into(),
        });
    }
    let previous_entry: i64 = sqlx::query_scalar(
        "SELECT CAST(EXISTS(
            SELECT 1 FROM events WHERE stream_id = ? AND event_type = ?
         ) AS SIGNED)",
    )
    .bind(state.stream_id.to_string())
    .bind(RECOVERY_STARTED)
    .fetch_one(&mut *connection)
    .await
    .map_err(|_| unavailable("vérification de la reprise précédente"))?;
    if previous_entry != 0 {
        state.daemon_epoch = state.daemon_epoch.next();
    }
    let previous_revision = state.revision;
    let previous_mode = state.mode;
    state.revision = state.revision.next();
    if state.daemon_epoch.as_u64() > MAX_WIRE_REVISION
        || state.revision.as_u64() > MAX_WIRE_REVISION
    {
        return Err(StoreError::InvariantViolation(
            "compteurs du daemon MySQL saturés".into(),
        ));
    }
    state.daemon_instance_id = instance;
    state.boot_identity = boot_identity.to_owned();
    state.mode = DaemonMode::Recovering;
    state.started_at_ms = SystemUtcClock.now_ms();

    let event = recovery_started_event(connection, &state, previous_mode, sequence).await?;
    persist_state(connection, ledger, &state, previous_revision).await?;
    append_event(connection, &event).await?;
    advance_event_sequence(connection, ledger, sequence).await?;
    Ok((state, previous_mode, event))
}

async fn persist_state(
    connection: &mut MySqlConnection,
    ledger: &LedgerState,
    state: &DaemonStateRow,
    previous_revision: Revision,
) -> Result<(), StoreError> {
    let updated = sqlx::query(
        "UPDATE mysql_project_ledger
         SET daemon_epoch = ?, daemon_instance_id = ?, boot_identity = ?,
             daemon_mode = 'recovering', daemon_revision = ?, daemon_started_at_ms = ?
         WHERE singleton = 1 AND writer_epoch = ? AND daemon_revision = ?",
    )
    .bind(state.daemon_epoch.as_u64())
    .bind(state.daemon_instance_id.to_string())
    .bind(&state.boot_identity)
    .bind(state.revision.as_u64())
    .bind(state.started_at_ms.as_i64())
    .bind(ledger.epoch)
    .bind(previous_revision.as_u64())
    .execute(connection)
    .await
    .map_err(|_| unavailable("mise à jour de l'état daemon"))?;
    if updated.rows_affected() != 1 {
        return Err(StoreError::StaleFence {
            message: "révision du daemon ou époque d'écriture MySQL divergente".into(),
        });
    }
    Ok(())
}

async fn recovery_started_event(
    connection: &mut MySqlConnection,
    state: &DaemonStateRow,
    previous_mode: DaemonMode,
    sequence: Sequence,
) -> Result<EventEnvelope, StoreError> {
    let event_id: String = sqlx::query_scalar("SELECT UUID()")
        .fetch_one(connection)
        .await
        .map_err(|_| unavailable("allocation de l'identifiant de reprise"))?;
    let event_id = event_id.parse().map_err(|_| {
        StoreError::InvariantViolation("identifiant d'événement de reprise MySQL divergent".into())
    })?;
    let timestamp = DateTime::<Utc>::from_timestamp_millis(state.started_at_ms.as_i64())
        .ok_or_else(|| {
            StoreError::InvariantViolation("horodatage de reprise MySQL invalide".into())
        })?;
    let instance = state.daemon_instance_id.to_string();
    let payload = Map::from_iter([
        (
            "daemon_epoch".into(),
            Value::from(state.daemon_epoch.as_u64()),
        ),
        ("daemon_instance_id".into(), Value::from(instance.clone())),
        (
            "previous_mode".into(),
            Value::from(previous_mode.to_string()),
        ),
    ]);
    Ok(EventEnvelope {
        event_id,
        stream_id: state.stream_id,
        sequence,
        event_type: RECOVERY_STARTED.to_owned(),
        schema_version: 1,
        occurred_at: timestamp,
        recorded_at: timestamp,
        project_id: None,
        aggregate_id: state.authority_generation.as_uuid(),
        aggregate_revision: state.revision,
        actor_ref: format!("uid:{}", state.owner_uid),
        correlation_id: event_id,
        causation: EventCausation {
            kind: EventCausationKind::External,
            id: instance,
        },
        command_id: None,
        payload_hash: canonical_sha256(&payload)?,
        payload,
        sensitivity: Sensitivity::Public,
    })
}

async fn append_event(
    connection: &mut MySqlConnection,
    event: &EventEnvelope,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO events
         (stream_id, sequence_number, event_id, event_type, causation_instance_id, recorded_at_ms,
          envelope_json)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(event.stream_id.to_string())
    .bind(event.sequence.as_u64())
    .bind(event.event_id.to_string())
    .bind(&event.event_type)
    .bind(&event.causation.id)
    .bind(event.recorded_at.timestamp_millis())
    .bind(serde_json::to_string(event)?)
    .execute(connection)
    .await
    .map_err(|_| unavailable("insertion du journal de reprise"))?;
    Ok(())
}

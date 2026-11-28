use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use sqlx::MySqlConnection;
use unleash_domain::{
    ClockPort, DaemonEpoch, DaemonInstanceId, DaemonMode, Revision, Sequence, TimestampMs,
    transition_daemon_mode,
};
use unleash_protocol::{
    EventCausation, EventCausationKind, EventEnvelope, MAX_WIRE_REVISION, Sensitivity,
    canonical_sha256,
};
use uuid::Uuid;

use super::{LedgerState, advance_event_sequence, next_event_sequence, unavailable};
use crate::{DaemonStateRow, StoreError, SystemUtcClock};

pub(super) const RECOVERY_STARTED: &str = "DaemonRecoveryStarted";
pub(super) const RECOVERY_READY: &str = "DaemonReady";

enum RecoveryEvent {
    Started { previous_mode: DaemonMode },
    Ready { started_event_id: Uuid },
}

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
    let mut state = read_locked_daemon_state(connection, ledger).await?;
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
    let previous_mode = state.mode;
    let previous_revision = advance_daemon_revision(&mut state)?;
    state.daemon_instance_id = instance;
    state.boot_identity = boot_identity.to_owned();
    state.mode = DaemonMode::Recovering;
    state.started_at_ms = SystemUtcClock.now_ms();

    let event = recovery_event(
        connection,
        &state,
        RecoveryEvent::Started { previous_mode },
        sequence,
        state.started_at_ms,
    )
    .await?;
    persist_transition(connection, ledger, &state, previous_revision, &event).await?;
    Ok((state, previous_mode, event))
}

pub(super) async fn finish(
    connection: &mut MySqlConnection,
    ledger: &LedgerState,
    started_event_id: Uuid,
) -> Result<(DaemonStateRow, EventEnvelope), StoreError> {
    let mut state = read_locked_daemon_state(connection, ledger).await?;
    if state.mode != DaemonMode::Recovering {
        return Err(StoreError::ContractViolation {
            reason: None,
            message: "la fin de reprise MySQL exige le mode recovering".into(),
        });
    }
    require_current_start(connection, ledger, &state, started_event_id).await?;
    let sequence = next_event_sequence(ledger.cursor.sequence)?;
    let previous_revision = advance_daemon_revision(&mut state)?;
    state.mode = transition_daemon_mode(state.mode, DaemonMode::Ready)?;
    let event = recovery_event(
        connection,
        &state,
        RecoveryEvent::Ready { started_event_id },
        sequence,
        SystemUtcClock.now_ms(),
    )
    .await?;
    sqlx::query(
        "UPDATE resource_leases SET state = 'suspect'
         WHERE authority_generation = ? AND state = 'held'",
    )
    .bind(state.authority_generation.to_string())
    .execute(&mut *connection)
    .await
    .map_err(|_| unavailable("classification des baux en reprise"))?;
    persist_transition(connection, ledger, &state, previous_revision, &event).await?;
    Ok((state, event))
}

async fn read_locked_daemon_state(
    connection: &mut MySqlConnection,
    ledger: &LedgerState,
) -> Result<DaemonStateRow, StoreError> {
    let state = read_daemon_state(connection).await?;
    if state.authority_generation != ledger.authority_generation
        || state.stream_id != ledger.cursor.stream_id
    {
        return Err(StoreError::StaleFence {
            message: "état daemon et flux MySQL divergents".into(),
        });
    }
    Ok(state)
}

async fn require_current_start(
    connection: &mut MySqlConnection,
    ledger: &LedgerState,
    state: &DaemonStateRow,
    started_event_id: Uuid,
) -> Result<(), StoreError> {
    let row: Option<(u64, String, String)> = sqlx::query_as(
        "SELECT sequence_number, causation_instance_id, envelope_json
         FROM events WHERE stream_id = ? AND event_id = ? AND event_type = ?",
    )
    .bind(state.stream_id.to_string())
    .bind(started_event_id.to_string())
    .bind(RECOVERY_STARTED)
    .fetch_optional(connection)
    .await
    .map_err(|_| unavailable("lecture du début de reprise"))?;
    let (sequence, instance, envelope) = row.ok_or_else(|| {
        StoreError::NotFound("début de reprise MySQL dans le flux courant".into())
    })?;
    let started: EventEnvelope = serde_json::from_str(&envelope).map_err(|_| {
        StoreError::InvariantViolation("événement de début de reprise MySQL invalide".into())
    })?;
    let current_instance = state.daemon_instance_id.to_string();
    let payload_instance = started
        .payload
        .get("daemon_instance_id")
        .and_then(Value::as_str);
    let payload_epoch = started.payload.get("daemon_epoch").and_then(Value::as_u64);
    if started.event_id != started_event_id
        || started.stream_id != state.stream_id
        || started.sequence.as_u64() != sequence
        || started.sequence > ledger.cursor.sequence
        || started.event_type != RECOVERY_STARTED
        || started.aggregate_id != state.authority_generation.as_uuid()
        || started.aggregate_revision != state.revision
        || started.project_id.is_some()
        || started.command_id.is_some()
        || started.causation.kind != EventCausationKind::External
        || started.causation.id != instance
        || started.correlation_id != started_event_id
        || instance != current_instance
        || payload_instance != Some(current_instance.as_str())
        || payload_epoch != Some(state.daemon_epoch.as_u64())
        || started.recorded_at.timestamp_millis() != state.started_at_ms.as_i64()
    {
        return Err(StoreError::StaleFence {
            message: "début de reprise MySQL différent de l'état courant".into(),
        });
    }
    Ok(())
}

fn advance_daemon_revision(state: &mut DaemonStateRow) -> Result<Revision, StoreError> {
    let previous_revision = state.revision;
    let next = previous_revision.next();
    if state.daemon_epoch.as_u64() > MAX_WIRE_REVISION || next.as_u64() > MAX_WIRE_REVISION {
        return Err(StoreError::InvariantViolation(
            "compteurs du daemon MySQL saturés".into(),
        ));
    }
    state.revision = next;
    Ok(previous_revision)
}

async fn persist_transition(
    connection: &mut MySqlConnection,
    ledger: &LedgerState,
    state: &DaemonStateRow,
    previous_revision: Revision,
    event: &EventEnvelope,
) -> Result<(), StoreError> {
    let updated = sqlx::query(
        "UPDATE mysql_project_ledger
         SET daemon_epoch = ?, daemon_instance_id = ?, boot_identity = ?,
             daemon_mode = ?, daemon_revision = ?, daemon_started_at_ms = ?
         WHERE singleton = 1 AND writer_epoch = ? AND daemon_revision = ?",
    )
    .bind(state.daemon_epoch.as_u64())
    .bind(state.daemon_instance_id.to_string())
    .bind(&state.boot_identity)
    .bind(state.mode.to_string())
    .bind(state.revision.as_u64())
    .bind(state.started_at_ms.as_i64())
    .bind(ledger.epoch)
    .bind(previous_revision.as_u64())
    .execute(&mut *connection)
    .await
    .map_err(|_| unavailable("mise à jour de l'état daemon"))?;
    if updated.rows_affected() != 1 {
        return Err(StoreError::StaleFence {
            message: "révision du daemon ou époque d'écriture MySQL divergente".into(),
        });
    }
    append_event(connection, event).await?;
    advance_event_sequence(connection, ledger, event.sequence).await
}

async fn recovery_event(
    connection: &mut MySqlConnection,
    state: &DaemonStateRow,
    event: RecoveryEvent,
    sequence: Sequence,
    now: TimestampMs,
) -> Result<EventEnvelope, StoreError> {
    let event_id: String = sqlx::query_scalar("SELECT UUID()")
        .fetch_one(connection)
        .await
        .map_err(|_| unavailable("allocation de l'identifiant de reprise"))?;
    let event_id = event_id.parse().map_err(|_| {
        StoreError::InvariantViolation("identifiant d'événement de reprise MySQL divergent".into())
    })?;
    let timestamp = DateTime::<Utc>::from_timestamp_millis(now.as_i64()).ok_or_else(|| {
        StoreError::InvariantViolation("horodatage de reprise MySQL invalide".into())
    })?;
    let instance = state.daemon_instance_id.to_string();
    let (event_type, correlation_id, causation, (phase_key, phase_value)) = match event {
        RecoveryEvent::Started { previous_mode } => (
            RECOVERY_STARTED,
            event_id,
            EventCausation {
                kind: EventCausationKind::External,
                id: instance.clone(),
            },
            ("previous_mode", previous_mode.to_string()),
        ),
        RecoveryEvent::Ready { started_event_id } => (
            RECOVERY_READY,
            started_event_id,
            EventCausation {
                kind: EventCausationKind::Event,
                id: started_event_id.to_string(),
            },
            ("mode", state.mode.to_string()),
        ),
    };
    let payload = Map::from_iter([
        (
            "daemon_epoch".into(),
            Value::from(state.daemon_epoch.as_u64()),
        ),
        ("daemon_instance_id".into(), Value::from(instance)),
        (phase_key.into(), Value::from(phase_value)),
    ]);
    Ok(EventEnvelope {
        event_id,
        stream_id: state.stream_id,
        sequence,
        event_type: event_type.to_owned(),
        schema_version: 1,
        occurred_at: timestamp,
        recorded_at: timestamp,
        project_id: None,
        aggregate_id: state.authority_generation.as_uuid(),
        aggregate_revision: state.revision,
        actor_ref: format!("uid:{}", state.owner_uid),
        correlation_id,
        causation,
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
    let cause = event.causation.id.as_str();
    let (instance, parent) = match event.causation.kind {
        EventCausationKind::External => (Some(cause), None),
        EventCausationKind::Event => (None, Some(cause)),
        _ => {
            return Err(StoreError::InvariantViolation(
                "cause d'événement de reprise MySQL invalide".into(),
            ));
        }
    };
    sqlx::query(
        "INSERT INTO events
         (stream_id, sequence_number, event_id, event_type, causation_instance_id,
          causation_event_id, recorded_at_ms, envelope_json)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(event.stream_id.to_string())
    .bind(event.sequence.as_u64())
    .bind(event.event_id.to_string())
    .bind(&event.event_type)
    .bind(instance)
    .bind(parent)
    .bind(event.recorded_at.timestamp_millis())
    .bind(serde_json::to_string(event)?)
    .execute(connection)
    .await
    .map_err(|_| unavailable("insertion du journal de reprise"))?;
    Ok(())
}

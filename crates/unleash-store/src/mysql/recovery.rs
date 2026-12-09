// SPDX-License-Identifier: Apache-2.0
use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use sqlx::MySqlConnection;
use unleash_domain::{
    ActionId, ClockPort, DaemonEpoch, DaemonInstanceId, DaemonMode, Revision, Sequence,
    TimestampMs, transition_daemon_mode,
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
pub(super) const ACTION_UNKNOWN: &str = "ActionOutcomeUnknown";

enum RecoveryEvent {
    Started {
        previous_mode: DaemonMode,
    },
    Ready {
        started_event_id: Uuid,
    },
    ActionUnknown {
        started_event_id: Uuid,
        action_id: ActionId,
        revision: Revision,
    },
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
    let previous_revision = advance_daemon_revision(&mut state)?;
    state.mode = transition_daemon_mode(state.mode, DaemonMode::Ready)?;
    let now = SystemUtcClock.now_ms();
    sqlx::query(
        "UPDATE resource_leases SET state = 'suspect'
         WHERE authority_generation = ? AND state = 'held'",
    )
    .bind(state.authority_generation.to_string())
    .execute(&mut *connection)
    .await
    .map_err(|_| unavailable("classification des baux en reprise"))?;
    let progress = classify_actions(connection, ledger, &state, started_event_id, now).await?;
    let event = recovery_event(
        connection,
        &state,
        RecoveryEvent::Ready { started_event_id },
        next_event_sequence(progress.cursor.sequence)?,
        now,
    )
    .await?;
    persist_transition(connection, &progress, &state, previous_revision, &event).await?;
    Ok((state, event))
}

async fn classify_actions(
    connection: &mut MySqlConnection,
    ledger: &LedgerState,
    state: &DaemonStateRow,
    started_event_id: Uuid,
    now: TimestampMs,
) -> Result<LedgerState, StoreError> {
    let authority = state.authority_generation.to_string();
    let interrupted: Vec<(String, String, u64)> = sqlx::query_as(
        "SELECT action_id, state, revision FROM actions WHERE authority_generation = ?
         AND state IN ('dispatching','in_flight','cancel_requested') ORDER BY action_id FOR UPDATE",
    )
    .bind(&authority)
    .fetch_all(&mut *connection)
    .await
    .map_err(|_| unavailable("lecture des actions interrompues"))?;
    let mut progress = LedgerState {
        cursor: ledger.cursor,
        ..*ledger
    };
    for (id, previous_state, previous_revision) in interrupted {
        let action_id: ActionId = id.parse()?;
        if action_id.to_string() != id || previous_revision >= MAX_WIRE_REVISION {
            return Err(StoreError::InvariantViolation(
                "identité ou révision d'action MySQL invalide".into(),
            ));
        }
        let revision = Revision::new(previous_revision + 1);
        let updated = sqlx::query(
            "UPDATE actions SET state = 'outcome_unknown', revision = ?
             WHERE authority_generation = ? AND action_id = ? AND state = ? AND revision = ?",
        )
        .bind(revision.as_u64())
        .bind(&authority)
        .bind(&id)
        .bind(previous_state)
        .bind(previous_revision)
        .execute(&mut *connection)
        .await
        .map_err(|_| unavailable("classification d'une action interrompue"))?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::StaleFence {
                message: "état ou révision de l'action MySQL divergents".into(),
            });
        }
        sqlx::query(
            "UPDATE budget_reservations SET state = 'unknown' WHERE action_id = ? AND state = 'held'",
        )
        .bind(&id)
        .execute(&mut *connection)
        .await
        .map_err(|_| unavailable("classification des réservations de l'action"))?;
        let sequence = next_event_sequence(progress.cursor.sequence)?;
        let event = recovery_event(
            connection,
            state,
            RecoveryEvent::ActionUnknown {
                started_event_id,
                action_id,
                revision,
            },
            sequence,
            now,
        )
        .await?;
        append_event(connection, &event).await?;
        advance_event_sequence(connection, &progress, sequence).await?;
        progress.cursor.sequence = sequence;
    }
    Ok(progress)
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
    let row: Option<(u64, String, String, i64)> = sqlx::query_as(
        "SELECT sequence_number, causation_instance_id, envelope_json, recorded_at_ms
         FROM events WHERE stream_id = ? AND event_id = ? AND event_type = ?",
    )
    .bind(state.stream_id.to_string())
    .bind(started_event_id.to_string())
    .bind(RECOVERY_STARTED)
    .fetch_optional(connection)
    .await
    .map_err(|_| unavailable("lecture du début de reprise"))?;
    let (sequence, instance, envelope, recorded_at_ms) = row.ok_or_else(|| {
        StoreError::NotFound("début de reprise MySQL dans le flux courant".into())
    })?;
    let started: EventEnvelope = serde_json::from_str(&envelope).map_err(|_| {
        StoreError::InvariantViolation("événement de début de reprise MySQL invalide".into())
    })?;
    let current_instance = state.daemon_instance_id.to_string();
    let payload_epoch = started.payload.get("daemon_epoch").and_then(Value::as_u64);
    if started.event_id != started_event_id
        || started.stream_id != state.stream_id
        || started.sequence.as_u64() != sequence
        || started.sequence > ledger.cursor.sequence
        || started.aggregate_id != state.authority_generation.as_uuid()
        || started.aggregate_revision != state.revision
        || started.causation.id != instance
        || instance != current_instance
        || payload_epoch != Some(state.daemon_epoch.as_u64())
        || recorded_at_ms != state.started_at_ms.as_i64()
        || started.recorded_at.timestamp_millis() != recorded_at_ms
        || !valid_started_envelope(&started, state.owner_uid)?
    {
        return Err(StoreError::StaleFence {
            message: "début de reprise MySQL différent de l'état courant".into(),
        });
    }
    Ok(())
}

pub(super) fn valid_started_envelope(
    event: &EventEnvelope,
    owner_uid: u32,
) -> Result<bool, StoreError> {
    Ok(event.event_type == RECOVERY_STARTED
        && event.schema_version == 1
        && event.sensitivity == Sensitivity::Public
        && event.project_id.is_none()
        && event.command_id.is_none()
        && event.actor_ref == format!("uid:{owner_uid}")
        && event.correlation_id == event.event_id
        && event.causation.kind == EventCausationKind::External
        && event.recorded_at == event.occurred_at
        && (1..=MAX_WIRE_REVISION).contains(&event.aggregate_revision.as_u64())
        && event.payload.len() == 3
        && matches!(
            event.payload.get("previous_mode").and_then(Value::as_str),
            Some("ready" | "recovering")
        )
        && event
            .payload
            .get("daemon_epoch")
            .and_then(Value::as_u64)
            .is_some_and(|epoch| (1..=MAX_WIRE_REVISION).contains(&epoch))
        && event
            .payload
            .get("daemon_instance_id")
            .and_then(Value::as_str)
            == Some(event.causation.id.as_str())
        && event.payload_hash == canonical_sha256(&event.payload)?)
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
    let (aggregate_id, aggregate_revision, sensitivity) = match &event {
        RecoveryEvent::ActionUnknown {
            action_id,
            revision,
            ..
        } => (action_id.as_uuid(), *revision, Sensitivity::Project),
        RecoveryEvent::Started { .. } | RecoveryEvent::Ready { .. } => (
            state.authority_generation.as_uuid(),
            state.revision,
            Sensitivity::Public,
        ),
    };
    let (event_type, parent, payload) = match event {
        RecoveryEvent::Started { previous_mode } => (
            RECOVERY_STARTED,
            None,
            daemon_payload(state, "previous_mode", previous_mode),
        ),
        RecoveryEvent::Ready { started_event_id } => (
            RECOVERY_READY,
            Some(started_event_id),
            daemon_payload(state, "mode", state.mode),
        ),
        RecoveryEvent::ActionUnknown {
            started_event_id,
            action_id,
            ..
        } => (
            ACTION_UNKNOWN,
            Some(started_event_id),
            action_payload(action_id),
        ),
    };
    let causation = if let Some(started_event_id) = parent {
        EventCausation {
            kind: EventCausationKind::Event,
            id: started_event_id.to_string(),
        }
    } else {
        EventCausation {
            kind: EventCausationKind::External,
            id: state.daemon_instance_id.to_string(),
        }
    };
    Ok(EventEnvelope {
        event_id,
        stream_id: state.stream_id,
        sequence,
        event_type: event_type.to_owned(),
        schema_version: 1,
        occurred_at: timestamp,
        recorded_at: timestamp,
        project_id: None,
        aggregate_id,
        aggregate_revision,
        actor_ref: format!("uid:{}", state.owner_uid),
        correlation_id: parent.unwrap_or(event_id),
        causation,
        command_id: None,
        payload_hash: canonical_sha256(&payload)?,
        payload,
        sensitivity,
    })
}

fn daemon_payload(state: &DaemonStateRow, mode_key: &str, mode: DaemonMode) -> Map<String, Value> {
    Map::from_iter([
        (
            "daemon_epoch".into(),
            Value::from(state.daemon_epoch.as_u64()),
        ),
        (
            "daemon_instance_id".into(),
            Value::from(state.daemon_instance_id.to_string()),
        ),
        (mode_key.into(), Value::from(mode.to_string())),
    ])
}

pub(super) fn action_payload(id: ActionId) -> Map<String, Value> {
    Map::from_iter([
        ("action_id".into(), Value::from(id.to_string())),
        (
            "reason".into(),
            Value::from("daemon_recovery_classification"),
        ),
    ])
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

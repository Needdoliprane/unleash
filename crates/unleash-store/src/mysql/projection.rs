// SPDX-License-Identifier: Apache-2.0
use serde_json::Value;
use sqlx::{Connection, MySqlConnection};
use unleash_domain::{
    ActionId, ActorId, ClockPort, CommandId, DaemonInstanceId, ProjectId, Revision, Sequence,
    StreamId, TimestampMs,
};
use unleash_protocol::{
    EventCausation, EventCausationKind, EventCursor, EventEnvelope, MAX_WIRE_REVISION, Sensitivity,
    canonical_sha256,
};

use super::{
    LedgerState, command, read_state,
    recovery::{
        ACTION_UNKNOWN, RECOVERY_READY, RECOVERY_STARTED, action_payload, valid_started_envelope,
    },
    unavailable,
};
use crate::{
    EVENT_AND_INBOX_MIN_RETENTION_MS, ProjectRecord, ReadEventsOutcome, ReceiptInspectionOutcome,
    SnapshotProjection, StoreError, SystemUtcClock,
};

type EventRow = (
    u64,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<u64>,
    Option<String>,
    Option<String>,
    Option<i64>,
    String,
    Option<u64>,
    i64,
);

pub(super) async fn inspect_receipt(
    connection: &mut MySqlConnection,
    actor: &ActorId,
    id: CommandId,
) -> Result<ReceiptInspectionOutcome, StoreError> {
    let mut tx = connection
        .begin()
        .await
        .map_err(|_| unavailable("snapshot du reçu"))?;
    let state = read_state(&mut tx, false).await?;
    let row = command::read_receipt(&mut tx, actor, id)
        .await?
        .ok_or_else(|| StoreError::NotFound("reçu de commande MySQL".into()))?;
    let inspection = row.inspect(state.authority_generation, SystemUtcClock.now_ms());
    tx.commit()
        .await
        .map_err(|_| unavailable("fermeture du snapshot du reçu"))?;
    Ok(inspection)
}

pub(super) async fn get_project(
    connection: &mut MySqlConnection,
    id: ProjectId,
) -> Result<SnapshotProjection<ProjectRecord>, StoreError> {
    let mut tx = connection
        .begin()
        .await
        .map_err(|_| unavailable("snapshot du projet"))?;
    let state = read_state(&mut tx, false).await?;
    let (name, weight, revision, created_at, updated_at): (String, i64, u64, i64, i64) =
        sqlx::query_as(
            "SELECT name, weight, revision, created_at_ms, updated_at_ms FROM projects
             WHERE project_id = ?",
        )
        .bind(id.to_string())
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| unavailable("lecture du projet"))?
        .ok_or_else(|| StoreError::NotFound("projet MySQL".into()))?;
    tx.commit()
        .await
        .map_err(|_| unavailable("fermeture du snapshot du projet"))?;
    Ok(SnapshotProjection {
        value: project_record(id, name, weight, revision, created_at, updated_at),
        cursor: state.cursor,
    })
}

pub(super) async fn list_projects(
    connection: &mut MySqlConnection,
) -> Result<SnapshotProjection<Vec<ProjectRecord>>, StoreError> {
    let mut tx = connection
        .begin()
        .await
        .map_err(|_| unavailable("snapshot des projets"))?;
    let state = read_state(&mut tx, false).await?;
    let rows: Vec<(String, String, i64, u64, i64, i64)> = sqlx::query_as(
        "SELECT project_id, name, weight, revision, created_at_ms, updated_at_ms FROM projects
         ORDER BY created_at_ms ASC, project_id ASC",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(|_| unavailable("lecture des projets"))?;
    let mut projects = Vec::with_capacity(rows.len());
    for (id, name, weight, revision, created_at, updated_at) in rows {
        projects.push(project_record(
            id.parse()?,
            name,
            weight,
            revision,
            created_at,
            updated_at,
        ));
    }
    tx.commit()
        .await
        .map_err(|_| unavailable("fermeture du snapshot des projets"))?;
    Ok(SnapshotProjection {
        value: projects,
        cursor: state.cursor,
    })
}

fn project_record(
    id: ProjectId,
    name: String,
    weight: i64,
    revision: u64,
    created_at: i64,
    updated_at: i64,
) -> ProjectRecord {
    ProjectRecord {
        project_id: id,
        name,
        description: String::new(),
        weight,
        state: "active".into(),
        primary_root_path: None,
        sources: Vec::new(),
        repositories: Vec::new(),
        settings_json: serde_json::json!({}),
        revision: Revision::new(revision),
        created_at_ms: TimestampMs::new(created_at),
        updated_at_ms: TimestampMs::new(updated_at),
    }
}

pub(super) async fn read_events(
    connection: &mut MySqlConnection,
    stream: StreamId,
    after: Sequence,
    limit: u32,
    cursor_recorded_at: Option<TimestampMs>,
) -> Result<ReadEventsOutcome, StoreError> {
    let mut tx = connection
        .begin()
        .await
        .map_err(|_| unavailable("snapshot du journal"))?;
    let state = read_state(&mut tx, false).await?;
    let page = read_page(&mut tx, &state, stream, after, limit, cursor_recorded_at).await?;
    tx.commit()
        .await
        .map_err(|_| unavailable("fermeture du snapshot du journal"))?;
    Ok(page)
}

async fn read_page(
    connection: &mut MySqlConnection,
    state: &LedgerState,
    stream: StreamId,
    after: Sequence,
    limit: u32,
    cursor_recorded_at: Option<TimestampMs>,
) -> Result<ReadEventsOutcome, StoreError> {
    let watermark = state.cursor;
    if stream != watermark.stream_id {
        return Ok(resync(watermark, "flux du journal différent"));
    }
    let now = SystemUtcClock.now_ms().as_i64();
    let is_old = |recorded: i64| now.saturating_sub(recorded) > EVENT_AND_INBOX_MIN_RETENTION_MS;
    if cursor_recorded_at.is_some_and(|timestamp| is_old(timestamp.as_i64())) {
        return Ok(resync(
            watermark,
            "curseur antérieur à la fenêtre garantie de 7 jours",
        ));
    }
    let stream_key = stream.to_string();
    if after.as_u64() > 0 {
        let retained: Option<i64> = sqlx::query_scalar(
            "SELECT recorded_at_ms FROM events WHERE stream_id = ? AND sequence_number = ?",
        )
        .bind(&stream_key)
        .bind(after.as_u64())
        .fetch_optional(&mut *connection)
        .await
        .map_err(|_| unavailable("âge du curseur du journal"))?;
        if retained.is_some_and(is_old) {
            return Ok(resync(watermark, "curseur du journal dépassé"));
        }
    }
    let rows: Vec<EventRow> = sqlx::query_as(
        "SELECT journal.sequence_number, journal.event_id, journal.event_type, journal.project_id,
                journal.command_id, journal.causation_receipt_id, journal.causation_instance_id,
                journal.causation_event_id, parent.event_type, parent.sequence_number,
                parent.causation_instance_id, parent.envelope_json, parent.recorded_at_ms,
                journal.envelope_json, classified.revision, journal.recorded_at_ms
         FROM events AS journal
         LEFT JOIN events AS parent ON parent.stream_id = journal.stream_id
               AND parent.event_id = journal.causation_event_id
               AND parent.sequence_number < journal.sequence_number
               AND (journal.event_type <> ? OR NOT EXISTS (
                    SELECT 1 FROM events AS barrier WHERE barrier.stream_id = journal.stream_id
                      AND barrier.sequence_number > parent.sequence_number
                      AND barrier.sequence_number < journal.sequence_number
                      AND barrier.event_type IN (?, ?)))
         LEFT JOIN actions AS classified ON journal.event_type = ?
               AND classified.authority_generation = ?
               AND classified.action_id = CAST(JSON_UNQUOTE(
                   JSON_EXTRACT(journal.envelope_json, '$.payload.action_id')) AS BINARY)
         WHERE journal.stream_id = ? AND journal.sequence_number > ?
         ORDER BY journal.sequence_number ASC LIMIT ?",
    )
    .bind(ACTION_UNKNOWN)
    .bind(RECOVERY_STARTED)
    .bind(RECOVERY_READY)
    .bind(ACTION_UNKNOWN)
    .bind(state.authority_generation.to_string())
    .bind(&stream_key)
    .bind(after.as_u64())
    .bind(u64::from(limit.max(1)))
    .fetch_all(connection)
    .await
    .map_err(|_| unavailable("lecture du journal"))?;
    let mut events = Vec::with_capacity(rows.len());
    for row in rows {
        events.push(decode_event(row, state)?);
    }
    let cursor = events
        .last()
        .map_or(watermark, |event| EventCursor::new(stream, event.sequence));
    Ok(ReadEventsOutcome::Events { events, cursor })
}

fn decode_event(row: EventRow, state: &LedgerState) -> Result<EventEnvelope, StoreError> {
    let (
        sequence,
        id,
        kind,
        project,
        command,
        receipt,
        instance,
        parent,
        parent_type,
        parent_sequence,
        parent_instance,
        parent_json,
        parent_recorded_at_ms,
        json,
        action_revision,
        recorded_at_ms,
    ) = row;
    let event: EventEnvelope = serde_json::from_str(&json)?;
    let cause = match (
        kind.as_str(),
        receipt,
        instance,
        parent,
        parent_type.as_deref(),
    ) {
        ("ProjectCreated", Some(receipt), None, None, None) => {
            Some(EventCausation::from_command_receipt(receipt.parse()?))
        }
        (RECOVERY_STARTED, None, Some(instance), None, None)
            if valid_stored_start(&event, state.owner_uid, recorded_at_ms)? =>
        {
            Some(EventCausation {
                kind: EventCausationKind::External,
                id: instance.parse::<DaemonInstanceId>()?.to_string(),
            })
        }
        (RECOVERY_READY | ACTION_UNKNOWN, None, None, Some(parent), Some(RECOVERY_STARTED)) => {
            let (Some(sequence), Some(instance), Some(document), Some(parent_time_ms)) = (
                parent_sequence,
                parent_instance.as_deref(),
                parent_json.as_deref(),
                parent_recorded_at_ms,
            ) else {
                return Err(recovery_parent_mismatch());
            };
            verify_recovery_parent(
                &event,
                &parent,
                sequence,
                instance,
                document,
                parent_time_ms,
                state,
            )?;
            Some(EventCausation {
                kind: EventCausationKind::Event,
                id: parent,
            })
        }
        _ => None,
    };
    let project = project.map(|id| id.parse::<ProjectId>()).transpose()?;
    let command = command.map(|id| id.parse::<CommandId>()).transpose()?;
    let aggregate_id = if kind == ACTION_UNKNOWN {
        verified_action(&event, action_revision, recorded_at_ms, state)?.as_uuid()
    } else {
        project
            .as_ref()
            .map_or(state.authority_generation.as_uuid(), ProjectId::as_uuid)
    };
    if event.stream_id != state.cursor.stream_id
        || event.sequence > state.cursor.sequence
        || event.sequence.as_u64() != sequence
        || event.event_id.to_string() != id
        || event.event_type != kind
        || event.project_id != project
        || event.command_id != command
        || event.aggregate_id != aggregate_id
        || cause.as_ref() != Some(&event.causation)
    {
        return Err(StoreError::InvariantViolation(
            "identité de l'événement MySQL divergente".into(),
        ));
    }
    Ok(event)
}

fn verified_action(
    event: &EventEnvelope,
    revision: Option<u64>,
    recorded_at_ms: i64,
    state: &LedgerState,
) -> Result<ActionId, StoreError> {
    let mismatch = || {
        StoreError::InvariantViolation(
            "événement de classification d'action MySQL divergent".into(),
        )
    };
    // The join supplies a revision only for this exact ID in the stream's authority.
    let revision = revision.ok_or_else(mismatch)?;
    let id = event
        .payload
        .get("action_id")
        .and_then(Value::as_str)
        .ok_or_else(mismatch)?;
    let action_id: ActionId = id.parse().map_err(|_| mismatch())?;
    // Later reconciliation may advance the action beyond the retained event.
    if action_id.to_string() != id
        || !(1..=MAX_WIRE_REVISION).contains(&event.aggregate_revision.as_u64())
        || event.aggregate_revision.as_u64() > revision
        || event.schema_version != 1
        || event.project_id.is_some()
        || event.command_id.is_some()
        || event.sensitivity != Sensitivity::Project
        || event.actor_ref != format!("uid:{}", state.owner_uid)
        || event.occurred_at != event.recorded_at
        || chrono::DateTime::from_timestamp_millis(recorded_at_ms) != Some(event.recorded_at)
        || event.payload != action_payload(action_id)
        || event.payload_hash != canonical_sha256(&event.payload)?
    {
        return Err(mismatch());
    }
    Ok(action_id)
}

fn valid_stored_start(
    event: &EventEnvelope,
    owner_uid: u32,
    recorded_at_ms: i64,
) -> Result<bool, StoreError> {
    Ok(event.recorded_at.timestamp_millis() == recorded_at_ms
        && valid_started_envelope(event, owner_uid)?)
}

fn verify_recovery_parent(
    child: &EventEnvelope,
    parent_id: &str,
    parent_sequence: u64,
    parent_instance: &str,
    parent_document: &str,
    parent_recorded_at_ms: i64,
    state: &LedgerState,
) -> Result<(), StoreError> {
    let started: EventEnvelope =
        serde_json::from_str(parent_document).map_err(|_| recovery_parent_mismatch())?;
    let instance = parent_instance
        .parse::<DaemonInstanceId>()
        .map_err(|_| recovery_parent_mismatch())?
        .to_string();
    if started.event_id.to_string() != parent_id
        || child.correlation_id != started.event_id
        || started.stream_id != child.stream_id
        || started.sequence.as_u64() != parent_sequence
        || started.sequence >= child.sequence
        || started.aggregate_id != state.authority_generation.as_uuid()
        || started.causation.id != instance
        || !valid_stored_start(&started, state.owner_uid, parent_recorded_at_ms)?
    {
        return Err(recovery_parent_mismatch());
    }
    if child.event_type == RECOVERY_READY
        && (started.aggregate_id != child.aggregate_id
            || started.aggregate_revision.next() != child.aggregate_revision
            || child.aggregate_revision.as_u64() > MAX_WIRE_REVISION
            || child
                .payload
                .get("daemon_instance_id")
                .and_then(Value::as_str)
                != Some(instance.as_str())
            || child.payload.get("daemon_epoch").and_then(Value::as_u64)
                != started.payload.get("daemon_epoch").and_then(Value::as_u64))
    {
        return Err(recovery_parent_mismatch());
    }
    Ok(())
}

fn recovery_parent_mismatch() -> StoreError {
    StoreError::InvariantViolation("parent de fin de reprise MySQL divergent".into())
}

fn resync(watermark: EventCursor, reason: &str) -> ReadEventsOutcome {
    ReadEventsOutcome::ResyncRequired {
        stream_id: watermark.stream_id,
        current_watermark: watermark,
        reason: reason.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use unleash_domain::{AuthorityGeneration, Sha256Digest};
    use uuid::Uuid;

    fn retained_events(
        state: &LedgerState,
        action: ActionId,
        instance: DaemonInstanceId,
        start_id: Uuid,
    ) -> Result<(EventEnvelope, EventEnvelope), StoreError> {
        let payload = serde_json::Map::from_iter([
            ("previous_mode".into(), Value::from("ready")),
            ("daemon_epoch".into(), Value::from(2)),
            (
                "daemon_instance_id".into(),
                Value::from(instance.to_string()),
            ),
        ]);
        let started = EventEnvelope {
            event_id: start_id,
            stream_id: state.cursor.stream_id,
            sequence: Sequence::new(3),
            event_type: RECOVERY_STARTED.into(),
            schema_version: 1,
            occurred_at: chrono::DateTime::UNIX_EPOCH,
            recorded_at: chrono::DateTime::UNIX_EPOCH,
            project_id: None,
            aggregate_id: state.authority_generation.as_uuid(),
            aggregate_revision: Revision::new(3),
            actor_ref: "uid:12".into(),
            correlation_id: start_id,
            causation: EventCausation {
                kind: EventCausationKind::External,
                id: instance.to_string(),
            },
            command_id: None,
            payload_hash: canonical_sha256(&payload)?,
            payload,
            sensitivity: Sensitivity::Public,
        };
        let payload = action_payload(action);
        let child = EventEnvelope {
            event_id: Uuid::from_u128(13),
            sequence: Sequence::new(4),
            event_type: ACTION_UNKNOWN.into(),
            aggregate_id: action.as_uuid(),
            aggregate_revision: Revision::new(6),
            causation: EventCausation {
                kind: EventCausationKind::Event,
                id: start_id.to_string(),
            },
            payload_hash: canonical_sha256(&payload)?,
            payload,
            sensitivity: Sensitivity::Project,
            ..started.clone()
        };
        Ok((started, child))
    }

    #[test]
    fn action_history_checks_digest_identity_and_parent_lineage() -> Result<(), StoreError> {
        let action = ActionId::from_u128(7);
        let instance = DaemonInstanceId::from_u128(8);
        let start_id = Uuid::from_u128(9);
        let state = LedgerState {
            authority_generation: AuthorityGeneration::from_u128(10),
            cursor: EventCursor::new(StreamId::from_u128(11), Sequence::new(4)),
            epoch: 2,
            owner_uid: 12,
        };
        let (mut started, mut child) = retained_events(&state, action, instance, start_id)?;
        let read =
            |parent: &EventEnvelope, event: &EventEnvelope, durable_revision, parent_time| {
                decode_event(
                    (
                        4,
                        event.event_id.to_string(),
                        ACTION_UNKNOWN.to_owned(),
                        None,
                        None,
                        None,
                        None,
                        Some(start_id.to_string()),
                        Some(RECOVERY_STARTED.to_owned()),
                        Some(3),
                        Some(instance.to_string()),
                        Some(serde_json::to_string(parent)?),
                        Some(parent_time),
                        serde_json::to_string(event)?,
                        durable_revision,
                        0,
                    ),
                    &state,
                )
            };
        assert_eq!(read(&started, &child, Some(7), 0)?, child);
        assert!(matches!(
            read(&started, &child, Some(7), 1),
            Err(StoreError::InvariantViolation(_))
        ));
        assert!(matches!(
            read(&started, &child, None, 0),
            Err(StoreError::InvariantViolation(_))
        ));
        child.payload_hash = Sha256Digest::from_bytes(b"other");
        assert!(matches!(
            read(&started, &child, Some(7), 0),
            Err(StoreError::InvariantViolation(_))
        ));
        child.payload_hash = canonical_sha256(&child.payload)?;
        child.aggregate_id = start_id;
        assert!(matches!(
            read(&started, &child, Some(7), 0),
            Err(StoreError::InvariantViolation(_))
        ));
        child.aggregate_id = action.as_uuid();
        started.aggregate_id = AuthorityGeneration::from_u128(14).as_uuid();
        assert!(matches!(
            read(&started, &child, Some(7), 0),
            Err(StoreError::InvariantViolation(_))
        ));
        Ok(())
    }
}

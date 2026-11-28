use sqlx::{Connection, MySqlConnection};
use unleash_domain::{
    ActorId, ClockPort, CommandId, ProjectId, Revision, Sequence, StreamId, TimestampMs,
};
use unleash_protocol::{EventCausation, EventCursor, EventEnvelope};

use super::{LedgerState, command, read_state, unavailable};
use crate::{
    EVENT_AND_INBOX_MIN_RETENTION_MS, ProjectRecord, ReadEventsOutcome, ReceiptInspectionOutcome,
    SnapshotProjection, StoreError, SystemUtcClock,
};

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
        value: ProjectRecord {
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
        },
        cursor: state.cursor,
    })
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
    let rows: Vec<(u64, String, String, String)> = sqlx::query_as(
        "SELECT sequence_number, event_id, causation_receipt_id, envelope_json
         FROM events WHERE stream_id = ? AND sequence_number > ?
         ORDER BY sequence_number ASC LIMIT ?",
    )
    .bind(&stream_key)
    .bind(after.as_u64())
    .bind(u64::from(limit.max(1)))
    .fetch_all(connection)
    .await
    .map_err(|_| unavailable("lecture du journal"))?;
    let mut events = Vec::with_capacity(rows.len());
    for (sequence, id, receipt, json) in rows {
        let event: EventEnvelope = serde_json::from_str(&json)?;
        if event.stream_id != stream
            || event.sequence.as_u64() != sequence
            || event.event_id.to_string() != id
            || event.causation != EventCausation::from_command_receipt(receipt.parse()?)
        {
            return Err(StoreError::InvariantViolation(
                "identité de l'événement MySQL divergente".into(),
            ));
        }
        events.push(event);
    }
    let cursor = events
        .last()
        .map_or(watermark, |event| EventCursor::new(stream, event.sequence));
    Ok(ReadEventsOutcome::Events { events, cursor })
}

fn resync(watermark: EventCursor, reason: &str) -> ReadEventsOutcome {
    ReadEventsOutcome::ResyncRequired {
        stream_id: watermark.stream_id,
        current_watermark: watermark,
        reason: reason.into(),
    }
}

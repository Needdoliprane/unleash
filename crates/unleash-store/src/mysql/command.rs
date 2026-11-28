use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;
use sqlx::MySqlConnection;
use unleash_domain::{
    ActorId, AuthorityGeneration, ClockPort, CommandId, ProjectId, ReceiptId, Revision, Sequence,
    Sha256Digest, TimestampMs,
};
use unleash_protocol::{
    CommandReceipt, CommandReceiptInspection, EventCausation, EventCausationKind, EventCursor,
    EventEnvelope, LineageStatus, MAX_WIRE_REVISION, ReceiptState, Sensitivity, canonical_sha256,
    compute_command_digest_v2,
};

use super::{LedgerState, unavailable};
use crate::commands::ensure_creation_rev;
use crate::{
    AggregateKind, CommandMutation, CommitCommandRequest, CommitOutcome,
    DEFAULT_RECEIPT_RETENTION_DAYS, EventAppendSpec, ReceiptInspectionOutcome, StoreError,
    SystemUtcClock,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateProjectPayload {
    name: Option<String>,
    weight: Option<i64>,
}

pub(super) struct CreateProject<'a> {
    project_id: ProjectId,
    name: &'a str,
    weight: i64,
    event: &'a EventAppendSpec,
    digest: Sha256Digest,
    retention_days: u32,
}

impl<'a> CreateProject<'a> {
    pub(super) fn validate(request: &'a CommitCommandRequest) -> Result<Self, StoreError> {
        let CommandMutation::CreateProject {
            project_id,
            name,
            weight,
        } = &request.mutation
        else {
            return Err(invalid("seule la création de projet est prise en charge"));
        };
        let [event] = request.events.as_slice() else {
            return Err(invalid("un événement ProjectCreated est requis"));
        };
        let envelope = &request.envelope;
        if envelope.command_type != "CreateProject"
            || envelope.aggregate_id != project_id.as_uuid()
            || envelope.project_id.is_some_and(|id| id != *project_id)
            || request.target_aggregate != AggregateKind::Project
            || request.receipt_state != ReceiptState::Accepted
            || request.operation_id.is_some()
            || request.result_ref.is_some()
            || request.fence_assertion.is_some()
            || !request.capacity_reservations.is_empty()
            || !request.budget_reservations.is_empty()
            || !event.outbox_destinations.is_empty()
            || request.actor_id.as_str().trim().is_empty()
        {
            return Err(invalid("requête hors du périmètre CreateProject"));
        }
        let payload: CreateProjectPayload =
            serde_json::from_value(Value::Object(envelope.payload.clone()))
                .map_err(|_| invalid("payload CreateProject invalide"))?;
        let payload_name = payload
            .name
            .unwrap_or_else(|| format!("project-{project_id}"));
        if name.trim().is_empty()
            || payload_name != *name
            || payload.weight.unwrap_or(1) != *weight
            || !(1..=10).contains(weight)
        {
            return Err(invalid("payload de projet et mutation divergents"));
        }
        let retention_days = request
            .retention_days_override
            .unwrap_or(DEFAULT_RECEIPT_RETENTION_DAYS);
        if !(1..=90).contains(&retention_days) {
            return Err(invalid("fenêtre de rétention hors de [1..=90] jours"));
        }
        Ok(Self {
            project_id: *project_id,
            name,
            weight: *weight,
            event,
            digest: compute_command_digest_v2(envelope)?,
            retention_days,
        })
    }

    fn validate_event(&self, request: &CommitCommandRequest) -> Result<(), StoreError> {
        let event = self.event;
        if event.event_type != "ProjectCreated"
            || event.aggregate_type != AggregateKind::Project
            || event.aggregate_id != self.project_id.as_uuid()
            || event.aggregate_revision != Revision::new(1)
            || event.project_id != Some(self.project_id)
            || event.correlation_id != request.envelope.request_id.as_uuid()
            || event.causation_kind != EventCausationKind::Command
            || event.causation_id.is_some()
            || event.sensitivity != Sensitivity::Project
            || event.payload.len() != 2
            || event.payload.get("name").and_then(Value::as_str) != Some(self.name)
            || event.payload.get("weight").and_then(Value::as_i64) != Some(self.weight)
        {
            return Err(invalid("événement ProjectCreated divergent"));
        }
        Ok(())
    }
}

pub(super) async fn apply(
    connection: &mut MySqlConnection,
    state: &LedgerState,
    request: &CommitCommandRequest,
    project: &CreateProject<'_>,
) -> Result<CommitOutcome, StoreError> {
    let envelope = &request.envelope;
    let command_id = envelope.command_id;
    if envelope.authority_generation != state.authority_generation {
        return Err(StoreError::StaleAuthorityGeneration {
            expected: state.authority_generation,
            actual: envelope.authority_generation,
            command_id: Some(command_id),
        });
    }
    let now = SystemUtcClock.now_ms();
    if let Some(retained) = read_receipt(connection, &request.actor_id, command_id).await? {
        if retained.authority != state.authority_generation || retained.digest != project.digest {
            return Err(StoreError::IdempotencyConflict { command_id });
        }
        if retained.is_expired(now) {
            return Err(StoreError::IdempotencyWindowExpired {
                command_id,
                receipt_id: retained.receipt.receipt_id,
            });
        }
        return Ok(CommitOutcome::IdempotentReplay(retained.receipt));
    }
    ensure_creation_rev(envelope.expected_revision, command_id)?;
    project.validate_event(request)?;
    let prior_revision: Option<u64> =
        sqlx::query_scalar("SELECT revision FROM projects WHERE project_id = ?")
            .bind(project.project_id.to_string())
            .fetch_optional(&mut *connection)
            .await
            .map_err(|_| unavailable("lecture de la révision projet"))?;
    if let Some(revision) = prior_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: Revision::new(revision),
            expected_revision: envelope.expected_revision,
            command_id: Some(command_id),
        });
    }
    let receipt = create_project(connection, state, request, project, now).await?;
    Ok(CommitOutcome::Committed(receipt))
}

async fn create_project(
    connection: &mut MySqlConnection,
    state: &LedgerState,
    request: &CommitCommandRequest,
    project: &CreateProject<'_>,
    now: TimestampMs,
) -> Result<CommandReceipt, StoreError> {
    let sequence = next_event_sequence(state.cursor.sequence)?;
    let (receipt_id, event_id): (String, String) = sqlx::query_as("SELECT UUID(), UUID()")
        .fetch_one(&mut *connection)
        .await
        .map_err(|_| unavailable("allocation des identifiants"))?;
    let receipt = CommandReceipt {
        receipt_id: receipt_id.parse()?,
        command_id: request.envelope.command_id,
        accepted_at: DateTime::<Utc>::from_timestamp_millis(now.as_i64())
            .unwrap_or(DateTime::UNIX_EPOCH),
        aggregate_id: project.project_id.as_uuid(),
        new_revision: Revision::new(1),
        operation_id: None,
        state: ReceiptState::Accepted,
        event_cursor: EventCursor::new(state.cursor.stream_id, sequence),
        result_ref: None,
    };
    let event = EventEnvelope {
        event_id: event_id
            .parse()
            .map_err(|_| invalid_data("identifiant d'événement"))?,
        stream_id: receipt.event_cursor.stream_id,
        sequence: receipt.event_cursor.sequence,
        event_type: project.event.event_type.clone(),
        schema_version: 1,
        occurred_at: receipt.accepted_at,
        recorded_at: receipt.accepted_at,
        project_id: Some(project.project_id),
        aggregate_id: receipt.aggregate_id,
        aggregate_revision: receipt.new_revision,
        actor_ref: request.actor_id.as_str().to_owned(),
        correlation_id: project.event.correlation_id,
        causation: EventCausation::from_command_receipt(receipt.receipt_id),
        command_id: Some(receipt.command_id),
        payload_hash: canonical_sha256(&project.event.payload)?,
        payload: project.event.payload.clone(),
        sensitivity: Sensitivity::Project,
    };
    persist_decision(
        connection,
        state,
        &request.actor_id,
        project,
        &receipt,
        &event,
    )
    .await?;
    Ok(receipt)
}

fn next_event_sequence(current: Sequence) -> Result<Sequence, StoreError> {
    let current = current.as_u64();
    // Event envelopes use the same exact JSON integer limit as wire revisions.
    if current >= MAX_WIRE_REVISION {
        return Err(StoreError::InvariantViolation(
            "séquence MySQL saturée".into(),
        ));
    }
    Ok(Sequence::new(current + 1))
}

async fn persist_decision(
    connection: &mut MySqlConnection,
    state: &LedgerState,
    actor: &ActorId,
    project: &CreateProject<'_>,
    receipt: &CommandReceipt,
    event: &EventEnvelope,
) -> Result<(), StoreError> {
    let id = project.project_id.to_string();
    let committed_at = receipt.accepted_at.timestamp_millis();
    let retain_until = committed_at.saturating_add(i64::from(project.retention_days) * 86_400_000);
    sqlx::query(
        "INSERT INTO projects (project_id, name, weight, revision, created_at_ms, updated_at_ms)
         VALUES (?, ?, ?, 1, ?, ?)",
    )
    .bind(&id)
    .bind(project.name)
    .bind(project.weight)
    .bind(committed_at)
    .bind(committed_at)
    .execute(&mut *connection)
    .await
    .map_err(|_| unavailable("insertion du projet"))?;

    let actor_key = Sha256Digest::from_bytes(actor.as_str().as_bytes());
    let command_id = receipt.command_id.to_string();
    let receipt_id = receipt.receipt_id.to_string();
    sqlx::query(
        "INSERT INTO command_receipts
         (actor_key, actor_id, command_id, receipt_id, authority_generation, command_digest,
          committed_at_ms, response_retained_until_ms, response_json)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(actor_key.as_raw_bytes().as_slice())
    .bind(actor.as_str())
    .bind(&command_id)
    .bind(&receipt_id)
    .bind(state.authority_generation.to_string())
    .bind(project.digest.as_prefixed_str())
    .bind(committed_at)
    .bind(retain_until)
    .bind(serde_json::to_string(receipt)?)
    .execute(&mut *connection)
    .await
    .map_err(|_| unavailable("insertion du reçu"))?;

    let sequence = event.sequence.as_u64();
    sqlx::query(
        "INSERT INTO events
         (stream_id, sequence_number, event_id, event_type, project_id, actor_key, command_id,
          causation_receipt_id, recorded_at_ms, envelope_json)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(event.stream_id.to_string())
    .bind(sequence)
    .bind(event.event_id.to_string())
    .bind(&event.event_type)
    .bind(&id)
    .bind(actor_key.as_raw_bytes().as_slice())
    .bind(&command_id)
    .bind(&receipt_id)
    .bind(committed_at)
    .bind(serde_json::to_string(event)?)
    .execute(&mut *connection)
    .await
    .map_err(|_| unavailable("insertion du journal"))?;
    let update = sqlx::query(
        "UPDATE mysql_project_ledger SET last_sequence = ?
         WHERE singleton = 1 AND writer_epoch = ? AND last_sequence = ?",
    )
    .bind(sequence)
    .bind(state.epoch)
    .bind(state.cursor.sequence.as_u64())
    .execute(connection)
    .await
    .map_err(|_| unavailable("mise à jour de la séquence"))?;
    if update.rows_affected() != 1 {
        return Err(StoreError::StaleFence {
            message: "séquence ou époque MySQL divergente".into(),
        });
    }
    Ok(())
}

pub(super) struct RetainedReceipt {
    receipt: CommandReceipt,
    authority: AuthorityGeneration,
    digest: Sha256Digest,
    committed_at: TimestampMs,
    retain_until: i64,
}

impl RetainedReceipt {
    fn is_expired(&self, now: TimestampMs) -> bool {
        now.as_i64() >= self.retain_until
    }

    pub(super) fn inspect(
        self,
        active: AuthorityGeneration,
        now: TimestampMs,
    ) -> ReceiptInspectionOutcome {
        let lineage_status = if self.authority == active {
            LineageStatus::Current
        } else {
            LineageStatus::Historical
        };
        if self.is_expired(now) {
            return ReceiptInspectionOutcome::Tombstone {
                receipt_id: self.receipt.receipt_id,
                command_id: self.receipt.command_id,
                authority_generation: self.authority,
                lineage_status,
                command_digest: self.digest,
                state: self.receipt.state,
                committed_at_ms: self.committed_at,
            };
        }
        ReceiptInspectionOutcome::Full(CommandReceiptInspection {
            provenance_ref: Some(format!(
                "mysql:command_receipts:{}",
                self.receipt.receipt_id
            )),
            receipt: self.receipt,
            authority_generation: self.authority,
            lineage_status,
        })
    }
}

type ReceiptRow = (String, String, String, String, i64, i64, String);

pub(super) async fn read_receipt(
    connection: &mut MySqlConnection,
    actor: &ActorId,
    command_id: CommandId,
) -> Result<Option<RetainedReceipt>, StoreError> {
    let actor_key = Sha256Digest::from_bytes(actor.as_str().as_bytes());
    let row: Option<ReceiptRow> = sqlx::query_as(
        "SELECT actor_id, receipt_id, authority_generation, command_digest, committed_at_ms,
                response_retained_until_ms, response_json FROM command_receipts
         WHERE actor_key = ? AND command_id = ?",
    )
    .bind(actor_key.as_raw_bytes().as_slice())
    .bind(command_id.to_string())
    .fetch_optional(connection)
    .await
    .map_err(|_| unavailable("lecture du reçu"))?;
    let Some((actor_id, receipt_id, authority, digest, committed, expiry, json)) = row else {
        return Ok(None);
    };
    let receipt: CommandReceipt = serde_json::from_str(&json)?;
    if actor_id != actor.as_str()
        || receipt.command_id != command_id
        || receipt.receipt_id != receipt_id.parse::<ReceiptId>()?
        || receipt.accepted_at.timestamp_millis() != committed
    {
        return Err(invalid_data("identité du reçu"));
    }
    Ok(Some(RetainedReceipt {
        receipt,
        authority: authority.parse()?,
        digest: digest.parse()?,
        committed_at: TimestampMs::new(committed),
        retain_until: expiry,
    }))
}

fn invalid(message: &str) -> StoreError {
    StoreError::InvalidArgument {
        reason: None,
        message: message.into(),
    }
}

fn invalid_data(field: &str) -> StoreError {
    StoreError::InvariantViolation(format!("{field} MySQL divergent"))
}

#[cfg(test)]
mod tests {
    use super::{Sequence, StoreError, next_event_sequence};

    #[test]
    fn event_sequence_stops_at_the_json_wire_limit() -> Result<(), StoreError> {
        let last = Sequence::new(9_007_199_254_740_991);
        assert_eq!(next_event_sequence(Sequence::new(last.as_u64() - 1))?, last);
        assert!(matches!(
            next_event_sequence(last),
            Err(StoreError::InvariantViolation(_))
        ));
        Ok(())
    }
}

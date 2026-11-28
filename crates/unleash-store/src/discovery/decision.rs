// SPDX-License-Identifier: Apache-2.0
//! Décision humaine avant création dans le registre technique de projet (REQ-KNOW-009).

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Map, Value, json};
use unleash_domain::{
    ActorId, DaemonEpoch, ProjectId, ReceiptId, Sequence, Sha256Digest, StreamId, TimestampMs,
};
use unleash_protocol::{
    CommandEnvelope, EventCausationKind, EventCursor, ReasonCode, ReceiptState,
    RecordDiscoveryDecisionPayload, Sensitivity, canonicalize_to_vec, compute_command_digest_v2,
};
use uuid::Uuid;

use super::{CREATED_REVISION, query};
use crate::commands::{
    AggregateKind, CommandMutation, CommitCommandRequest, CommitOutcome, DaemonStateRow,
    EventAppendSpec, classify_command_replay, ensure_command_lineage, ensure_command_write_mode,
    ensure_creation_rev, read_daemon_state_conn,
};
use crate::objects::{
    PrepareObjectRequest, PreparedObjectHandle, PublishObjectReferenceRequest,
    has_owned_preparation_pin, read_object_record_conn, tx_publish_object_reference,
};
use crate::policies_secrets::{SubjectKind, ensure_subject_not_blocked_tx};
use crate::{StoreConfig, StoreError, UnleashStore};

pub(crate) const SCHEMA_VERSION: i64 = 30;
pub(crate) const COMMAND: &str = "RecordDiscoveryDecision";
const POLICY_VERSION: &str = "discovery-policy:project-registry-pre-creation@1";
const VALIDATOR_VERSION: &str = "discovery-validator:project-registry-pre-creation@1";
const MAX_AGE_MS: i64 = 300_000;
const MEDIA_TYPE: &str = "application/json";
const OBJECT_FIELD: &str = "content_hash";

#[derive(Debug, Clone, PartialEq, Eq)]
struct DecisionInput {
    project: ProjectId,
    payload: RecordDiscoveryDecisionPayload,
}

impl DecisionInput {
    fn parse(envelope: &CommandEnvelope) -> Result<Self, StoreError> {
        let project = envelope
            .project_id
            .filter(|id| !id.as_uuid().is_nil())
            .ok_or_else(invalid_decision)?;
        ensure_creation_rev(envelope.expected_revision, envelope.command_id)?;
        let payload: RecordDiscoveryDecisionPayload =
            serde_json::from_value(Value::Object(envelope.payload.clone()))
                .map_err(|_| invalid_decision())?;
        if envelope.aggregate_id.is_nil()
            || envelope.aggregate_id == payload.intent_id
            || envelope.aggregate_id == payload.query_id
        {
            return Err(invalid_decision());
        }
        Ok(Self { project, payload })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Evidence {
    principal_id: String,
    scope_revision: i64,
    current_scope_revision: i64,
    catalog_revision: i64,
    coverage_ref: String,
    observed_at_ms: i64,
    deadline_at_ms: Option<i64>,
    actor_suspensions_json: String,
    query_sequence: i64,
}

#[derive(Debug, Clone)]
struct Validation {
    evidence: Evidence,
    daemon_epoch: DaemonEpoch,
    checked_at: TimestampMs,
    valid_until: TimestampMs,
}

/// Objet de décision préparé sous pin par le Store pour un engagement unique.
#[derive(Debug, Clone)]
pub struct PreparedDiscoveryDecision {
    command_receipt_id: ReceiptId,
    receipt_id: Uuid,
    input: DecisionInput,
    validation: Validation,
    cursor: EventCursor,
    object: PreparedObjectHandle,
    byte_length: u64,
}

impl PreparedDiscoveryDecision {
    pub(crate) const fn command_receipt_id(&self) -> ReceiptId {
        self.command_receipt_id
    }
}

impl UnleashStore {
    /// Engage la décision et son artefact, ou rend le reçu déjà engagé par cet acteur.
    ///
    /// # Errors
    /// Refuse une recherche hors portée, périmée ou dont les preuves ont changé,
    /// ainsi que les erreurs de lignée, d'idempotence et de stockage.
    pub fn record_discovery_decision(
        &self,
        envelope: CommandEnvelope,
        actor: ActorId,
    ) -> Result<CommitOutcome, StoreError> {
        if envelope.command_type != COMMAND {
            return Err(invalid_decision());
        }
        let digest = compute_command_digest_v2(&envelope)?;
        let replay = || {
            self.read_snapshot(|conn, _| {
                let daemon = read_daemon_state_conn(conn)?;
                classify_command_replay(conn, &daemon, &actor, &envelope, digest)
            })
        };
        if let Some(receipt) = replay()? {
            return Ok(CommitOutcome::IdempotentReplay(receipt));
        }
        let prepared = match self.prepare_discovery_decision(&envelope, &actor) {
            Ok(prepared) => prepared,
            Err(error) => {
                return replay()?.map_or(Err(error), |receipt| {
                    Ok(CommitOutcome::IdempotentReplay(receipt))
                });
            }
        };
        let pin = prepared.object.pin_id.clone();
        let result = self.commit_command(CommitCommandRequest {
            actor_id: actor,
            envelope,
            target_aggregate: AggregateKind::DiscoveryReceipt,
            operation_id: None,
            receipt_state: ReceiptState::Completed,
            result_ref: Some(prepared.receipt_id.to_string()),
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::RecordDiscoveryDecision(Box::new(prepared)),
            events: Vec::new(),
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        });
        if !matches!(result, Ok(CommitOutcome::Committed(_))) {
            release_preparation_pin(self, &pin);
        }
        result
    }

    fn prepare_discovery_decision(
        &self,
        envelope: &CommandEnvelope,
        actor: &ActorId,
    ) -> Result<PreparedDiscoveryDecision, StoreError> {
        let input = DecisionInput::parse(envelope)?;
        let snapshot = self.project_snapshot(|conn| {
            let daemon = read_daemon_state_conn(conn)?;
            ensure_command_lineage(&daemon, envelope)?;
            ensure_command_write_mode(&daemon)?;
            require_schema(&daemon)?;
            let evidence = read_evidence(conn, &daemon, actor, &input)?;
            require_new_decision(conn, envelope, input.project, &evidence.principal_id)?;
            let checked_at = self.config().clock.now_ms();
            let valid_until = observation_expiry(evidence.observed_at_ms, evidence.deadline_at_ms)?;
            require_valid_at(
                TimestampMs::new(evidence.observed_at_ms),
                valid_until,
                checked_at,
            )?;
            Ok(Validation {
                evidence,
                daemon_epoch: daemon.daemon_epoch,
                checked_at,
                valid_until,
            })
        })?;
        let ids = &self.config().id_generator;
        let command_receipt_id = ReceiptId::from_uuid(ids.new_uuid());
        let receipt_id = ids.new_uuid();
        if command_receipt_id.as_uuid().is_nil()
            || receipt_id.is_nil()
            || receipt_id == command_receipt_id.as_uuid()
        {
            return Err(inconsistent_evidence());
        }
        let receipt = receipt_json(
            &input,
            &snapshot.value,
            snapshot.cursor,
            receipt_id,
            command_receipt_id,
        )?;
        let bytes = canonicalize_to_vec(&receipt)?;
        let byte_length = u64::try_from(bytes.len()).map_err(|_| inconsistent_evidence())?;
        let command = envelope.clone();
        let stream_id = snapshot.cursor.stream_id;
        let daemon_epoch = snapshot.value.daemon_epoch;
        let object = self.prepare_object_with_guard(
            PrepareObjectRequest {
                object_hash: Sha256Digest::from_bytes(&bytes),
                byte_length,
                media_type: MEDIA_TYPE.to_owned(),
                owner_kind: AggregateKind::DiscoveryReceipt.as_str().to_owned(),
                owner_id: receipt_id.to_string(),
            },
            move |daemon| {
                ensure_command_lineage(daemon, &command)?;
                ensure_command_write_mode(daemon)?;
                require_snapshot_lineage(daemon, stream_id, daemon_epoch)
            },
        )?;
        if let Err(error) = self.write_prepared_object_bytes(&object, &bytes) {
            release_preparation_pin(self, &object.pin_id);
            return Err(error);
        }
        Ok(PreparedDiscoveryDecision {
            command_receipt_id,
            receipt_id,
            input,
            validation: snapshot.value,
            cursor: snapshot.cursor,
            object,
            byte_length,
        })
    }
}

pub(crate) fn validate_identity(req: &CommitCommandRequest) -> Result<(), StoreError> {
    let CommandMutation::RecordDiscoveryDecision(prepared) = &req.mutation else {
        return if req.envelope.command_type == COMMAND {
            Err(invalid_decision())
        } else {
            Ok(())
        };
    };
    if req.envelope.command_type != COMMAND
        || req.target_aggregate != AggregateKind::DiscoveryReceipt
        || req.receipt_state != ReceiptState::Completed
        || req.result_ref.as_deref() != Some(prepared.receipt_id.to_string().as_str())
        || DecisionInput::parse(&req.envelope)? != prepared.input
    {
        return Err(invalid_decision());
    }
    Ok(())
}

pub(crate) fn commit_tx(
    tx: &Transaction<'_>,
    (config, daemon, now): (&StoreConfig, &DaemonStateRow, TimestampMs),
    command_receipt_id: ReceiptId,
    envelope: &CommandEnvelope,
    actor: &ActorId,
    prepared: &PreparedDiscoveryDecision,
) -> Result<EventAppendSpec, StoreError> {
    require_schema(daemon)?;
    if prepared.command_receipt_id != command_receipt_id {
        return Err(stale_evidence());
    }
    require_snapshot_lineage(
        daemon,
        prepared.cursor.stream_id,
        prepared.validation.daemon_epoch,
    )?;
    let input = &prepared.input;
    ensure_subject_not_blocked_tx(tx, SubjectKind::Actor, actor.as_str(), Some(input.project))?;
    let evidence = read_evidence(tx, daemon, actor, input)?;
    if evidence != prepared.validation.evidence {
        return Err(stale_evidence());
    }
    require_new_decision(tx, envelope, input.project, &evidence.principal_id)?;
    require_valid_at(
        prepared.validation.checked_at,
        prepared.validation.valid_until,
        now,
    )?;
    publish_receipt_object(tx, config, daemon, now, prepared)?;
    tx.execute(
        "INSERT INTO discovery_receipts
           (discovery_receipt_id, authority_generation, decision, content_hash, created_at_ms)
         VALUES (?1, ?2, 'create', ?3, ?4)",
        params![
            prepared.receipt_id.to_string(),
            daemon.authority_generation.to_string(),
            prepared.object.object_hash.as_prefixed_str(),
            prepared.validation.checked_at.as_i64(),
        ],
    )?;
    tx.execute(
        "INSERT INTO discovery_receipt_details
           (discovery_receipt_id, decision_id, command_receipt_id, project_id, query_id,
            owner_principal_id, object_generation, valid_until_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            prepared.receipt_id.to_string(),
            envelope.aggregate_id.to_string(),
            command_receipt_id.to_string(),
            input.project.to_string(),
            input.payload.query_id.to_string(),
            evidence.principal_id,
            prepared.object.object_generation,
            prepared.validation.valid_until.as_i64(),
        ],
    )?;
    Ok(EventAppendSpec {
        event_type: "DiscoveryReceiptRecorded".to_owned(),
        aggregate_type: AggregateKind::DiscoveryReceipt,
        aggregate_id: envelope.aggregate_id,
        aggregate_revision: CREATED_REVISION,
        project_id: Some(input.project),
        correlation_id: envelope.request_id.as_uuid(),
        causation_kind: EventCausationKind::Command,
        causation_id: None,
        payload: Map::from_iter([
            ("receipt_id".to_owned(), json!(prepared.receipt_id)),
            ("intent_id".to_owned(), json!(input.payload.intent_id)),
            ("query_id".to_owned(), json!(input.payload.query_id)),
            (
                "catalog_revision".to_owned(),
                json!(evidence.catalog_revision),
            ),
        ]),
        sensitivity: Sensitivity::Project,
        outbox_destinations: Vec::new(),
    })
}

fn read_evidence(
    conn: &Connection,
    daemon: &DaemonStateRow,
    actor: &ActorId,
    input: &DecisionInput,
) -> Result<Evidence, StoreError> {
    let payload = &input.payload;
    let project_key = input.project.to_string();
    let intent_revision = i64::try_from(payload.intent_revision).map_err(|_| invalid_decision())?;
    let evidence = conn
        .query_row(
            "SELECT p.principal_id, q.project_revision, s.revision, q.catalog_revision,
                    q.coverage_ref, q.observed_at_ms, i.deadline_at_ms,
                    a.actor_suspensions_json, e.sequence
             FROM discovery_queries q
             JOIN discovery_query_access_observations a ON a.query_id=q.query_id
             JOIN work_intents i ON i.intent_id=q.intent_id AND i.project_id=q.project_id
                  AND i.revision=q.intent_revision AND i.owner_principal_id=q.owner_principal_id
                  AND i.authority_generation=q.authority_generation AND i.mission_id IS NULL
             JOIN projects s ON s.project_id=q.project_id AND s.state='active'
             JOIN principals p ON p.principal_id=q.owner_principal_id AND p.state='active'
                  AND p.principal_kind='user'
             JOIN command_receipts r ON r.receipt_id=q.command_receipt_id AND r.actor_id=p.actor_id
                  AND r.command_id=q.command_id AND r.aggregate_id=q.query_id
                  AND r.authority_generation=q.authority_generation
                  AND r.command_type='DiscoverResources' AND r.state='completed'
                  AND r.committed_at_ms=q.observed_at_ms
             JOIN events e ON e.sequence=r.last_event_seq AND e.stream_id=?7
                  AND e.project_id=q.project_id AND e.aggregate_type='discovery_query'
                  AND e.aggregate_id=q.query_id AND e.event_type='DiscoveryQueryRecorded'
                  AND e.causation_kind='command' AND e.causation_receipt_id=r.receipt_id
                  AND e.command_id=q.command_id AND e.actor_id=r.actor_id
             WHERE q.query_id=?1 AND q.project_id=?2 AND q.intent_id=?3 AND q.intent_revision=?4
               AND q.authority_generation=?5 AND p.actor_id=?6 AND q.mission_id IS NULL
               AND q.coverage_ref='coverage:' || q.query_id
               AND json_extract(q.page_json,'$.query_id')=q.query_id
               AND json_extract(q.page_json,'$.coverage_ref')=q.coverage_ref
               AND json_extract(q.page_json,'$.catalog_revision')=q.catalog_revision
               AND json_extract(q.page_json,'$.coverage.status')='complete'
               AND json_type(q.page_json,'$.results')='array'
               AND json_array_length(q.page_json,'$.results')=0
               AND json_array_length(q.page_json,'$.coverage.registry_observations')=1
               AND json_extract(q.page_json,'$.coverage.registry_observations[0].entry_kind')
                   ='technical_resource'
               AND json_extract(q.page_json,'$.coverage.registry_observations[0].scope_kind')
                   ='project'
               AND json_extract(q.page_json,'$.coverage.registry_observations[0].scope_owner_key')
                   =q.project_id",
            params![
                payload.query_id.to_string(),
                project_key,
                payload.intent_id.to_string(),
                intent_revision,
                daemon.authority_generation.to_string(),
                actor.as_str(),
                daemon.stream_id.to_string(),
            ],
            |row| {
                Ok(Evidence {
                    principal_id: row.get(0)?,
                    scope_revision: row.get(1)?,
                    current_scope_revision: row.get(2)?,
                    catalog_revision: row.get(3)?,
                    coverage_ref: row.get(4)?,
                    observed_at_ms: row.get(5)?,
                    deadline_at_ms: row.get(6)?,
                    actor_suspensions_json: row.get(7)?,
                    query_sequence: row.get(8)?,
                })
            },
        )
        .optional()?
        .ok_or_else(hidden_scope)?;
    require_current_evidence(conn, actor, payload, &project_key, &evidence)?;
    Ok(evidence)
}

fn require_current_evidence(
    conn: &Connection,
    actor: &ActorId,
    payload: &RecordDiscoveryDecisionPayload,
    project_key: &str,
    evidence: &Evidence,
) -> Result<(), StoreError> {
    if evidence.scope_revision != evidence.current_scope_revision
        || u64::try_from(evidence.catalog_revision).ok() != Some(payload.expected_catalog_revision)
        || query::read_actor_access_observation(conn, actor, project_key)?
            != evidence.actor_suspensions_json
    {
        return Err(stale_evidence());
    }
    let current_catalog = query::visit_empty_registry(conn, project_key).map_err(|error| {
        if matches!(
            error,
            StoreError::InvalidArgument {
                reason: Some(ReasonCode::CapabilityUnavailable),
                ..
            }
        ) {
            stale_evidence()
        } else {
            error
        }
    })?;
    if current_catalog != evidence.catalog_revision {
        return Err(stale_evidence());
    }
    Ok(())
}

fn require_new_decision(
    conn: &Connection,
    envelope: &CommandEnvelope,
    project: ProjectId,
    principal: &str,
) -> Result<(), StoreError> {
    let existing = conn
        .query_row(
            "SELECT d.project_id=?2 AND d.owner_principal_id=?3 AND r.authority_generation=?4
             FROM discovery_receipt_details d
             JOIN discovery_receipts r USING (discovery_receipt_id)
             WHERE d.decision_id=?1",
            params![
                envelope.aggregate_id.to_string(),
                project.to_string(),
                principal,
                envelope.authority_generation.to_string(),
            ],
            |row| row.get::<_, bool>(0),
        )
        .optional()?;
    match existing {
        None => Ok(()),
        Some(false) => Err(hidden_scope()),
        Some(true) => Err(StoreError::RevisionConflict {
            current_revision: CREATED_REVISION,
            expected_revision: envelope.expected_revision,
            command_id: Some(envelope.command_id),
        }),
    }
}

fn receipt_json(
    input: &DecisionInput,
    validation: &Validation,
    cursor: EventCursor,
    receipt_id: Uuid,
    command_receipt_id: ReceiptId,
) -> Result<Value, StoreError> {
    let evidence = &validation.evidence;
    let query_sequence =
        Sequence::new(u64::try_from(evidence.query_sequence).map_err(|_| inconsistent_evidence())?);
    if query_sequence == Sequence::new(0) || cursor.sequence < query_sequence {
        return Err(inconsistent_evidence());
    }
    let query_cursor = EventCursor::new(cursor.stream_id, query_sequence);
    let checked_at = timestamp(validation.checked_at)?;
    let valid_until = timestamp(validation.valid_until)?;
    Ok(json!({
        "schema_version": "unleash.discovery.v1",
        "receipt_id": receipt_id,
        "intent_id": input.payload.intent_id,
        "origin": {
            "origin_kind": "control_plane",
            "principal_id": evidence.principal_id,
            "control_principal_id": evidence.principal_id,
            "cause": { "kind": "command_receipt", "id": command_receipt_id },
        },
        "query_ids": [input.payload.query_id],
        "catalog_revision": evidence.catalog_revision,
        "purpose": "pre_creation",
        "decision": "create",
        "strategy": "new",
        "candidate_ids": [],
        "target_resource_id": null,
        "target_version_ref": null,
        "justification": input.payload.justification,
        "source_refs": [],
        "freshness": "valid",
        "temporal_relation": "before_creation",
        "validation_basis": {
            "intent_revision": input.payload.intent_revision,
            "scope_ref": input.project,
            "scope_revision": evidence.scope_revision,
            "policy_version_ref": POLICY_VERSION,
            "validator_version": VALIDATOR_VERSION,
            "event_cursor": query_cursor,
            "checked_at": checked_at,
            "valid_until": valid_until,
            "max_age_ms": MAX_AGE_MS,
        },
        "recorded_at": checked_at,
        "supersedes_receipt_id": null,
        "creation_use_id": null,
        "coverage_ref": evidence.coverage_ref,
    }))
}

fn publish_receipt_object(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    prepared: &PreparedDiscoveryDecision,
) -> Result<(), StoreError> {
    let object = &prepared.object;
    let reference = PublishObjectReferenceRequest {
        pin_id: object.pin_id.clone(),
        object_hash: object.object_hash,
        object_generation: object.object_generation,
        owner_kind: AggregateKind::DiscoveryReceipt.as_str().to_owned(),
        owner_id: prepared.receipt_id.to_string(),
        source_field: OBJECT_FIELD.to_owned(),
    };
    let record = read_object_record_conn(tx, object.object_hash)?;
    if !has_owned_preparation_pin(tx, &reference, daemon.authority_generation)?
        || record.relative_path != object.relative_path
        || record.object_generation != object.object_generation
        || record.byte_length != prepared.byte_length
        || record.media_type != MEDIA_TYPE
    {
        return Err(inconsistent_evidence());
    }
    tx_publish_object_reference(tx, config.id_generator.as_ref(), now, &reference)
}

fn observation_expiry(
    observed_at_ms: i64,
    deadline_at_ms: Option<i64>,
) -> Result<TimestampMs, StoreError> {
    let observation_limit = observed_at_ms
        .checked_add(MAX_AGE_MS)
        .ok_or_else(inconsistent_evidence)?;
    let limit = deadline_at_ms.map_or(observation_limit, |deadline| {
        observation_limit.min(deadline)
    });
    Ok(TimestampMs::new(limit))
}

fn require_valid_at(
    earliest: TimestampMs,
    valid_until: TimestampMs,
    now: TimestampMs,
) -> Result<(), StoreError> {
    if now < earliest {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DiscoveryHistoryUnknown),
            message: "Horloge antérieure à l'observation de découverte".to_owned(),
        });
    }
    if now >= valid_until {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ReceiptValidationExpired),
            message: "L'observation ou l'intention de découverte a expiré".to_owned(),
        });
    }
    Ok(())
}

fn timestamp(value: TimestampMs) -> Result<DateTime<Utc>, StoreError> {
    DateTime::from_timestamp_millis(value.as_i64()).ok_or_else(inconsistent_evidence)
}

fn require_snapshot_lineage(
    daemon: &DaemonStateRow,
    stream_id: StreamId,
    daemon_epoch: DaemonEpoch,
) -> Result<(), StoreError> {
    if daemon.stream_id != stream_id || daemon.daemon_epoch != daemon_epoch {
        return Err(stale_evidence());
    }
    Ok(())
}

fn require_schema(daemon: &DaemonStateRow) -> Result<(), StoreError> {
    if daemon.schema_version < SCHEMA_VERSION {
        return Err(StoreError::RecoveryInProgress(
            "La décision de découverte requiert la migration V030".to_owned(),
        ));
    }
    Ok(())
}

fn release_preparation_pin(store: &UnleashStore, pin: &str) {
    if let Err(error) = store.release_pin(pin) {
        tracing::warn!(%error, "Libération du pin du reçu de découverte en attente");
    }
}

fn hidden_scope() -> StoreError {
    StoreError::NotFound("Recherche ou décision de découverte indisponible".to_owned())
}

fn inconsistent_evidence() -> StoreError {
    StoreError::InvariantViolation("Coordonnées de preuve de découverte incohérentes".to_owned())
}

fn stale_evidence() -> StoreError {
    StoreError::ContractViolation {
        reason: Some(ReasonCode::ReceiptStale),
        message: "La portée, le catalogue ou les droits observés ont changé".to_owned(),
    }
}

fn invalid_decision() -> StoreError {
    StoreError::InvalidArgument {
        reason: None,
        message: "Décision de découverte hors du profil pre_creation/create/new".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_registry_policy_limits_observation_and_intent() -> Result<(), StoreError> {
        let observed = TimestampMs::new(1_000);
        let observation_limit = observation_expiry(observed.as_i64(), None)?;
        assert_eq!(observation_limit, TimestampMs::new(301_000));
        require_valid_at(observed, observation_limit, TimestampMs::new(300_999))?;
        assert!(matches!(
            require_valid_at(observed, observation_limit, observation_limit),
            Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ReceiptValidationExpired),
                ..
            })
        ));

        let deadline = TimestampMs::new(20_000);
        let intent_limit = observation_expiry(observed.as_i64(), Some(deadline.as_i64()))?;
        assert_eq!(intent_limit, deadline);
        require_valid_at(observed, intent_limit, TimestampMs::new(19_999))?;
        assert!(matches!(
            require_valid_at(observed, intent_limit, deadline),
            Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ReceiptValidationExpired),
                ..
            })
        ));
        assert!(matches!(
            require_valid_at(observed, intent_limit, TimestampMs::new(999)),
            Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::DiscoveryHistoryUnknown),
                ..
            })
        ));
        Ok(())
    }
}

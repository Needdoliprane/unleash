// SPDX-License-Identifier: Apache-2.0
//! Déclaration durable d'une intention de travail avant découverte (REQ-KNOW-005).

use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Map, Value};
use unleash_domain::{ActorId, ReceiptId, Revision, TimestampMs};
use unleash_protocol::{
    CommandEnvelope, DeclareWorkIntentPayload, EventCausationKind, ReceiptState, Sensitivity,
};

use crate::commands::{
    AggregateKind, CommandMutation, CommitCommandRequest, DaemonStateRow, EventAppendSpec,
    ensure_creation_rev,
};
use crate::error::StoreError;

pub(crate) mod decision;
pub(crate) mod query;
pub(crate) mod receipt_read;

pub(crate) const SCHEMA_VERSION: i64 = 26;
const COMMAND: &str = "DeclareWorkIntent";
const CREATED_REVISION: Revision = Revision::new(1);

/// Lie la proposition préparée à la commande dont le reçu sera engagé ou rejoué.
pub(crate) fn validate_identity(req: &CommitCommandRequest) -> Result<(), StoreError> {
    let envelope = &req.envelope;
    let CommandMutation::DeclareWorkIntent(payload) = &req.mutation else {
        return if envelope.command_type == COMMAND {
            Err(inconsistent_intent())
        } else {
            Ok(())
        };
    };
    if envelope.command_type != COMMAND
        || envelope
            .project_id
            .is_none_or(|project| project.as_uuid().is_nil())
        || envelope.aggregate_id.is_nil()
        || req.target_aggregate != AggregateKind::DiscoveryIntent
        || req.receipt_state != ReceiptState::Completed
        || req.operation_id.is_some()
        || req.result_ref.is_some()
        || !req.events.is_empty()
        || !req.capacity_reservations.is_empty()
        || !req.budget_reservations.is_empty()
    {
        return Err(inconsistent_intent());
    }
    let proposed: DeclareWorkIntentPayload =
        serde_json::from_value(Value::Object(envelope.payload.clone()))
            .map_err(|_| inconsistent_intent())?;
    if &proposed != payload.as_ref() {
        return Err(inconsistent_intent());
    }
    Ok(())
}

/// Engage l'intention et prépare son événement dans la transaction qui écrit aussi le reçu.
pub(crate) fn declare_intent_tx(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    now_ms: TimestampMs,
    receipt: ReceiptId,
    envelope: &CommandEnvelope,
    actor: &ActorId,
    payload: &DeclareWorkIntentPayload,
) -> Result<EventAppendSpec, StoreError> {
    if daemon.schema_version < SCHEMA_VERSION {
        return Err(StoreError::RecoveryInProgress(
            "La déclaration d'intention requiert la migration V026".to_owned(),
        ));
    }
    ensure_creation_rev(envelope.expected_revision, envelope.command_id)?;
    let project = envelope.project_id.ok_or_else(inconsistent_intent)?;
    let project_key = project.to_string();
    let mission = payload.mission_id.map(|mission| mission.to_string());
    let in_scope: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects p WHERE p.project_id=?1
             AND (?2 IS NULL OR EXISTS(SELECT 1 FROM missions m
                 WHERE m.mission_id=?2 AND m.project_id=p.project_id)))",
        params![project_key, mission],
        |row| row.get(0),
    )?;
    if !in_scope {
        return Err(hidden_scope());
    }

    let intent = envelope.aggregate_id.to_string();
    let existing_project: Option<String> = tx
        .query_row(
            "SELECT project_id FROM work_intents WHERE intent_id=?1",
            [&intent],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(existing_project) = existing_project {
        return Err(if existing_project == project_key {
            StoreError::RevisionConflict {
                current_revision: CREATED_REVISION,
                expected_revision: envelope.expected_revision,
                command_id: Some(envelope.command_id),
            }
        } else {
            hidden_scope()
        });
    }

    let principal: String = tx.query_row(
        "SELECT principal_id FROM principals WHERE actor_id=?1 AND state='active'",
        [actor.as_str()],
        |row| row.get(0),
    )?;
    let category = payload.category.as_str();
    tx.execute(
        "INSERT INTO work_intents
         (intent_id, project_id, mission_id, category, objective, constraints_json, deadline_at_ms,
          owner_principal_id, authority_generation, command_receipt_id, revision, created_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 1, ?11)",
        params![
            intent,
            project_key,
            mission,
            category,
            payload.objective,
            serde_json::to_string(&payload.constraints)?,
            payload
                .deadline_at
                .as_ref()
                .map(chrono::DateTime::timestamp_millis),
            principal,
            daemon.authority_generation.to_string(),
            receipt.to_string(),
            now_ms.as_i64(),
        ],
    )?;
    Ok(EventAppendSpec {
        event_type: "WorkIntentDeclared".to_owned(),
        aggregate_type: AggregateKind::DiscoveryIntent,
        aggregate_id: envelope.aggregate_id,
        aggregate_revision: CREATED_REVISION,
        project_id: Some(project),
        correlation_id: envelope.request_id.as_uuid(),
        causation_kind: EventCausationKind::Command,
        causation_id: None,
        payload: Map::from_iter([
            ("category".to_owned(), Value::String(category.to_owned())),
            (
                "objective".to_owned(),
                Value::String(payload.objective.clone()),
            ),
        ]),
        sensitivity: Sensitivity::Project,
        outbox_destinations: Vec::new(),
    })
}

fn inconsistent_intent() -> StoreError {
    StoreError::InvalidArgument {
        reason: None,
        message: "Proposition d'intention incohérente avec la commande".to_owned(),
    }
}

fn hidden_scope() -> StoreError {
    StoreError::NotFound("Périmètre d'intention introuvable ou masqué".to_owned())
}

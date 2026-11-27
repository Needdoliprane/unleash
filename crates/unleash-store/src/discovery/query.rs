// SPDX-License-Identifier: Apache-2.0
//! Engagement d'une observation du registre technique d'un projet (REQ-KNOW-005).

use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Map, Value, json};
use unleash_domain::{ActorId, ReceiptId, Revision, Sha256Digest, TimestampMs};
use unleash_protocol::{
    CommandEnvelope, DiscoverResourcesPayload, DiscoveryResourceKind, EventCausationKind,
    ReasonCode, ReceiptState, RegistryScope, Sensitivity, discovery_query_result_ref,
};

use super::CREATED_REVISION;
use crate::commands::{
    AggregateKind, CommandMutation, CommitCommandRequest, DaemonStateRow, EventAppendSpec,
    ensure_creation_rev,
};
use crate::error::StoreError;

pub(crate) const SCHEMA_VERSION: i64 = 27;
const COMMAND: &str = "DiscoverResources";
const ENTRY_KIND: &str = DiscoveryResourceKind::TechnicalResource.as_str();
const SCOPE_KIND: &str = "project";

/// Lie la recherche préparée à la commande et à la référence qui seront engagées ou rejouées.
pub(crate) fn validate_identity(req: &CommitCommandRequest) -> Result<(), StoreError> {
    let envelope = &req.envelope;
    let CommandMutation::DiscoverResources(payload) = &req.mutation else {
        return if envelope.command_type == COMMAND {
            Err(inconsistent_query())
        } else {
            Ok(())
        };
    };
    let result_ref = discovery_query_result_ref(envelope.aggregate_id);
    if envelope.command_type != COMMAND
        || envelope.project_id != Some(payload.scope.project_id)
        || envelope.aggregate_id.is_nil()
        || envelope.aggregate_id == payload.intent_id
        || req.target_aggregate != AggregateKind::DiscoveryQuery
        || req.receipt_state != ReceiptState::Completed
        || req.operation_id.is_some()
        || req.result_ref.as_deref() != Some(result_ref.as_str())
        || !req.events.is_empty()
        || !req.capacity_reservations.is_empty()
        || !req.budget_reservations.is_empty()
    {
        return Err(inconsistent_query());
    }
    let proposed: DiscoverResourcesPayload =
        serde_json::from_value(Value::Object(envelope.payload.clone()))
            .map_err(|_| inconsistent_query())?;
    if &proposed != payload.as_ref() {
        return Err(inconsistent_query());
    }
    Ok(())
}

/// Visite le registre et conserve sa page dans la transaction du reçu et de l'événement.
pub(crate) fn commit_tx(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    now_ms: TimestampMs,
    receipt: ReceiptId,
    envelope: &CommandEnvelope,
    actor: &ActorId,
    payload: &DiscoverResourcesPayload,
) -> Result<EventAppendSpec, StoreError> {
    if daemon.schema_version < SCHEMA_VERSION {
        return Err(StoreError::RecoveryInProgress(
            "La recherche de ressources requiert la migration V027".to_owned(),
        ));
    }
    ensure_creation_rev(envelope.expected_revision, envelope.command_id)?;
    let project = payload.scope.project_id;
    let project_key = project.to_string();
    let authority = daemon.authority_generation.to_string();
    let (intent_revision, principal) = require_intent(tx, envelope, payload, &authority, actor)?;
    require_supported_scope(payload)?;
    require_new_query(tx, envelope, &project_key, &principal, &authority)?;
    let catalog_revision = visit_empty_registry(tx, &project_key)?;
    let observed_at = DateTime::<Utc>::from_timestamp_millis(now_ms.as_i64())
        .ok_or_else(|| StoreError::InvariantViolation("Date de visite invalide".to_owned()))?;
    let query_id = envelope.aggregate_id;
    let result_ref = discovery_query_result_ref(query_id);
    let coverage_ref = format!("coverage:{query_id}");
    let page = json!({
        "project_id": project,
        "command_id": envelope.command_id,
        "result_ref": result_ref,
        "query_id": query_id,
        "intent_id": payload.intent_id,
        "intent_revision": payload.intent_revision,
        "catalog_revision": catalog_revision,
        "coverage_ref": coverage_ref,
        "coverage": {
            "status": "complete",
            "scope": payload.scope,
            "registry_observations": [{
                "entry_kind": ENTRY_KIND,
                "scope_kind": SCOPE_KIND,
                "scope_owner_key": project_key,
                "observed_at": observed_at,
            }],
            "limitations": [],
        },
        "results": [],
        "warnings": [],
        "next_cursor": null,
    });
    tx.execute(
        "INSERT INTO discovery_queries
         (query_id, project_id, intent_id, intent_revision, command_id, owner_principal_id,
          authority_generation, command_receipt_id, request_json, page_json, coverage_ref,
          catalog_revision, observed_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            query_id.to_string(),
            project_key,
            payload.intent_id.to_string(),
            intent_revision,
            envelope.command_id.to_string(),
            principal,
            authority,
            receipt.to_string(),
            serde_json::to_string(&envelope.payload)?,
            serde_json::to_string(&page)?,
            coverage_ref,
            catalog_revision,
            now_ms.as_i64(),
        ],
    )?;
    Ok(EventAppendSpec {
        event_type: "DiscoveryQueryRecorded".to_owned(),
        aggregate_type: AggregateKind::DiscoveryQuery,
        aggregate_id: query_id,
        aggregate_revision: CREATED_REVISION,
        project_id: Some(project),
        correlation_id: envelope.request_id.as_uuid(),
        causation_kind: EventCausationKind::Command,
        causation_id: None,
        payload: Map::from_iter([
            ("intent_id".to_owned(), json!(payload.intent_id)),
            ("intent_revision".to_owned(), json!(payload.intent_revision)),
            ("resource_kinds".to_owned(), json!(payload.resource_kinds)),
            ("catalog_revision".to_owned(), json!(catalog_revision)),
            ("coverage_ref".to_owned(), json!(coverage_ref)),
        ]),
        sensitivity: Sensitivity::Project,
        outbox_destinations: Vec::new(),
    })
}

fn require_intent(
    tx: &Transaction<'_>,
    envelope: &CommandEnvelope,
    payload: &DiscoverResourcesPayload,
    authority: &str,
    actor: &ActorId,
) -> Result<(i64, String), StoreError> {
    let (stored_revision, principal): (i64, String) = tx
        .query_row(
            "SELECT i.revision, p.principal_id
             FROM work_intents i JOIN principals p ON p.principal_id=i.owner_principal_id
             WHERE i.intent_id=?1 AND i.project_id=?2 AND i.authority_generation=?3
               AND p.actor_id=?4 AND p.state='active'",
            params![
                payload.intent_id.to_string(),
                payload.scope.project_id.to_string(),
                authority,
                actor.as_str(),
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or_else(hidden_scope)?;
    let revision = u64::try_from(stored_revision)
        .map_err(|_| StoreError::InvariantViolation("Révision d'intention invalide".to_owned()))?;
    if revision != payload.intent_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: Revision::new(revision),
            expected_revision: Revision::new(payload.intent_revision),
            command_id: Some(envelope.command_id),
        });
    }
    Ok((stored_revision, principal))
}

fn require_new_query(
    tx: &Transaction<'_>,
    envelope: &CommandEnvelope,
    project_key: &str,
    principal: &str,
    authority: &str,
) -> Result<(), StoreError> {
    let same_scope = tx
        .query_row(
            "SELECT project_id=?2 AND owner_principal_id=?3 AND authority_generation=?4
             FROM discovery_queries WHERE query_id=?1",
            params![envelope.aggregate_id.to_string(), project_key, principal, authority],
            |row| row.get::<_, bool>(0),
        )
        .optional()?;
    match same_scope {
        None => Ok(()),
        Some(true) => Err(StoreError::RevisionConflict {
            current_revision: CREATED_REVISION,
            expected_revision: envelope.expected_revision,
            command_id: Some(envelope.command_id),
        }),
        Some(false) => Err(hidden_scope()),
    }
}

fn require_supported_scope(payload: &DiscoverResourcesPayload) -> Result<(), StoreError> {
    if payload.scope.registry_scopes.as_slice() != [RegistryScope::Project]
        || payload.resource_kinds.as_slice() != [DiscoveryResourceKind::TechnicalResource]
        || !payload.scope.repo_ids.is_empty()
        || !payload.scope.source_binding_ids.is_empty()
        || payload.consumer_context_ref.is_some()
        || payload.include_unmerged
        || payload.opaque_cursor.is_some()
    {
        return Err(unavailable("Portée ou option de recherche non prise en charge"));
    }
    Ok(())
}

fn visit_empty_registry(tx: &Transaction<'_>, project_key: &str) -> Result<i64, StoreError> {
    let populated: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM registry_entries
         WHERE entry_kind=?1 AND scope_kind=?2 AND scope_owner_key=?3)",
        params![ENTRY_KIND, SCOPE_KIND, project_key],
        |row| row.get(0),
    )?;
    if populated {
        return Err(unavailable(
            "La recherche dans un registre technique de projet non vide est indisponible",
        ));
    }

    // Identité de l'unique état projetable, dérivée de la portée et de l'état observé.
    // Une entrée ajoutée rend cet état inapplicable. Les événements sans effet sur le
    // catalogue et les nouvelles visites d'un registre toujours vide gardent la même révision.
    let state = format!("catalog.v1/{ENTRY_KIND}/{SCOPE_KIND}/{project_key}/empty");
    let digest = Sha256Digest::from_bytes(state.as_bytes());
    // Restreint l'identifiant aux entiers représentables exactement sur le wire.
    let [a, b, c, d, e, f, g, ..] = *digest.as_raw_bytes();
    Ok(i64::from_be_bytes([0, a & 0x1f, b, c, d, e, f, g]))
}

fn inconsistent_query() -> StoreError {
    StoreError::InvalidArgument {
        reason: None,
        message: "Recherche incohérente avec la commande".to_owned(),
    }
}

fn hidden_scope() -> StoreError {
    StoreError::NotFound("Périmètre de découverte introuvable ou masqué".to_owned())
}

fn unavailable(message: &str) -> StoreError {
    StoreError::InvalidArgument {
        reason: Some(ReasonCode::CapabilityUnavailable),
        message: message.to_owned(),
    }
}

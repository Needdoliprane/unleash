// SPDX-License-Identifier: Apache-2.0
//! Engagement et relecture d'une observation du registre technique d'un projet (REQ-KNOW-005).

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Map, Value, json};
use unleash_domain::{
    ActorId, CommandId, ProjectId, ReceiptId, Revision, Sha256Digest, TimestampMs,
};
use unleash_protocol::{
    CommandEnvelope, DiscoverResourcesPayload, DiscoveryResourceKind, EventCausationKind,
    ReasonCode, ReceiptState, RegistryScope, Sensitivity, canonicalize_to_string,
    discovery_query_result_ref,
};
use uuid::Uuid;

use super::CREATED_REVISION;
use crate::commands::{
    AggregateKind, CommandMutation, CommitCommandRequest, DaemonStateRow, EventAppendSpec,
    ensure_creation_rev, read_daemon_state_conn,
};
use crate::error::StoreError;
use crate::policies_secrets::{SubjectKind, ensure_subject_not_blocked_tx};
use crate::{SnapshotProjection, UnleashStore};

pub(crate) const SCHEMA_VERSION: i64 = 27;
pub(crate) const ACCESS_OBSERVATION_SCHEMA_VERSION: i64 = 29;
const COMMAND: &str = "DiscoverResources";
const ENTRY_KIND: &str = DiscoveryResourceKind::TechnicalResource.as_str();
const SCOPE_KIND: &str = "project";

impl UnleashStore {
    /// Relit la page engagée pour l'acteur, la commande et le projet exacts.
    ///
    /// # Errors
    /// Masque les pages absentes ou hors portée et propage les erreurs de lecture du Store.
    pub fn inspect_discovery_query_result(
        &self,
        actor: &ActorId,
        command: CommandId,
        query_id: Uuid,
        project: ProjectId,
    ) -> Result<SnapshotProjection<Value>, StoreError> {
        self.project_snapshot(|conn| {
            let daemon = read_daemon_state_conn(conn)?;
            if daemon.schema_version < SCHEMA_VERSION {
                return Err(hidden_scope());
            }
            let page_json: String = conn
                .query_row(
                    "SELECT q.page_json FROM discovery_queries q
                     JOIN command_receipts r ON r.receipt_id=q.command_receipt_id
                         AND r.command_id=q.command_id AND r.aggregate_id=q.query_id
                         AND r.authority_generation=q.authority_generation
                         AND r.command_type=?7 AND r.state='completed'
                     JOIN work_intents i ON i.intent_id=q.intent_id AND i.project_id=q.project_id
                         AND i.revision=q.intent_revision AND i.owner_principal_id=q.owner_principal_id
                         AND i.authority_generation=q.authority_generation AND i.mission_id IS q.mission_id
                     JOIN principals p ON p.principal_id=q.owner_principal_id
                         AND p.actor_id=r.actor_id AND p.state='active'
                     JOIN events e ON e.sequence=r.last_event_seq AND e.stream_id=?5
                         AND e.project_id=q.project_id AND e.aggregate_type='discovery_query'
                         AND e.aggregate_id=q.query_id AND e.event_type='DiscoveryQueryRecorded'
                         AND e.causation_kind='command' AND e.causation_receipt_id=r.receipt_id
                         AND e.command_id=q.command_id AND e.actor_id=r.actor_id
                     WHERE q.query_id=?1 AND q.project_id=?2 AND q.command_id=?3 AND p.actor_id=?4
                       AND q.authority_generation=?6
                       AND (q.mission_id IS NULL OR EXISTS(SELECT 1 FROM missions m
                           WHERE m.mission_id=q.mission_id AND m.project_id=q.project_id))
                       AND json_extract(q.page_json,'$.result_ref')=?8
                       AND json_extract(q.page_json,'$.query_id')=q.query_id
                       AND json_extract(q.page_json,'$.project_id')=q.project_id
                       AND json_extract(q.page_json,'$.command_id')=q.command_id
                       AND json_extract(q.page_json,'$.intent_id')=q.intent_id
                       AND json_extract(q.page_json,'$.intent_revision')=q.intent_revision",
                    params![
                        query_id.to_string(),
                        project.to_string(),
                        command.to_string(),
                        actor.as_str(),
                        daemon.stream_id.to_string(),
                        daemon.authority_generation.to_string(),
                        COMMAND,
                        discovery_query_result_ref(query_id),
                    ],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or_else(hidden_scope)?;
            serde_json::from_str(&page_json).map_err(StoreError::from)
        })
    }
}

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

/// Engage la visite et l'observation des droits avec le reçu et l'événement.
pub(crate) fn commit_tx(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    now_ms: TimestampMs,
    receipt: ReceiptId,
    envelope: &CommandEnvelope,
    actor: &ActorId,
    payload: &DiscoverResourcesPayload,
) -> Result<EventAppendSpec, StoreError> {
    if daemon.schema_version < ACCESS_OBSERVATION_SCHEMA_VERSION {
        return Err(StoreError::RecoveryInProgress(
            "La recherche de ressources requiert la migration V029".to_owned(),
        ));
    }
    ensure_creation_rev(envelope.expected_revision, envelope.command_id)?;
    let project = payload.scope.project_id;
    let project_key = project.to_string();
    let authority = daemon.authority_generation.to_string();
    let visit = read_visit_scope(tx, envelope, payload, &authority, actor)?;
    require_supported_scope(payload)?;
    require_new_query(tx, envelope, &project_key, &visit.principal_id, &authority)?;
    ensure_subject_not_blocked_tx(tx, SubjectKind::Actor, actor.as_str(), Some(project))?;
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
         (query_id, project_id, project_revision, intent_id, intent_revision, mission_id,
          mission_revision, command_id, owner_principal_id, authority_generation,
          command_receipt_id, request_json, page_json, coverage_ref, catalog_revision,
          observed_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
        params![
            query_id.to_string(),
            project_key,
            visit.project_revision,
            payload.intent_id.to_string(),
            visit.intent_revision,
            visit.mission_id,
            visit.mission_revision,
            envelope.command_id.to_string(),
            visit.principal_id,
            authority,
            receipt.to_string(),
            serde_json::to_string(&envelope.payload)?,
            serde_json::to_string(&page)?,
            coverage_ref,
            catalog_revision,
            now_ms.as_i64(),
        ],
    )?;
    retain_actor_access_observation(tx, query_id, actor, &project_key)?;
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

fn retain_actor_access_observation(
    tx: &Transaction<'_>,
    query_id: Uuid,
    actor: &ActorId,
    project_key: &str,
) -> Result<(), StoreError> {
    tx.execute(
        "INSERT INTO discovery_query_access_observations (query_id, actor_suspensions_json)
         VALUES (?1, ?2)",
        params![
            query_id.to_string(),
            read_actor_access_observation(tx, actor, project_key)?
        ],
    )?;
    Ok(())
}

pub(super) fn read_actor_access_observation(
    conn: &Connection,
    actor: &ActorId,
    project_key: &str,
) -> Result<String, StoreError> {
    // Les portées sont celles de la garde d'acteur.
    let mut statement = conn.prepare(
        "SELECT scope_kind, scope_id, revision FROM subject_suspensions
         WHERE subject_kind=?1 AND subject_id=?2
           AND (scope_kind='global' OR (scope_kind='project' AND scope_id=?3))
         ORDER BY scope_kind, scope_id",
    )?;
    let revisions = statement
        .query_map(
            params![SubjectKind::Actor.as_str(), actor.as_str(), project_key],
            |row| {
                Ok(json!({
                    "scope_kind": row.get::<_, String>(0)?,
                    "scope_id": row.get::<_, String>(1)?,
                    "revision": row.get::<_, i64>(2)?,
                }))
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(canonicalize_to_string(&revisions)?)
}

struct VisitScope {
    principal_id: String,
    project_revision: i64,
    intent_revision: i64,
    mission_id: Option<String>,
    mission_revision: Option<i64>,
}

fn read_visit_scope(
    tx: &Transaction<'_>,
    envelope: &CommandEnvelope,
    payload: &DiscoverResourcesPayload,
    authority: &str,
    actor: &ActorId,
) -> Result<VisitScope, StoreError> {
    let visit = tx
        .query_row(
            "SELECT p.principal_id, project.revision, i.revision, m.mission_id, m.revision
             FROM work_intents i
             JOIN principals p ON p.principal_id=i.owner_principal_id
             JOIN projects project ON project.project_id=i.project_id
             LEFT JOIN missions m ON m.mission_id=i.mission_id AND m.project_id=i.project_id
             WHERE i.intent_id=?1 AND i.project_id=?2 AND i.authority_generation=?3
               AND p.actor_id=?4 AND p.state='active'
               AND (i.mission_id IS NULL OR m.mission_id IS NOT NULL)",
            params![
                payload.intent_id.to_string(),
                payload.scope.project_id.to_string(),
                authority,
                actor.as_str(),
            ],
            |row| {
                Ok(VisitScope {
                    principal_id: row.get(0)?,
                    project_revision: row.get(1)?,
                    intent_revision: row.get(2)?,
                    mission_id: row.get(3)?,
                    mission_revision: row.get(4)?,
                })
            },
        )
        .optional()?
        .ok_or_else(hidden_scope)?;
    let revision = u64::try_from(visit.intent_revision)
        .map_err(|_| StoreError::InvariantViolation("Révision d'intention invalide".to_owned()))?;
    if revision != payload.intent_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: Revision::new(revision),
            expected_revision: Revision::new(payload.intent_revision),
            command_id: Some(envelope.command_id),
        });
    }
    Ok(visit)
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
            params![
                envelope.aggregate_id.to_string(),
                project_key,
                principal,
                authority
            ],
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
        return Err(unavailable(
            "Portée ou option de recherche non prise en charge",
        ));
    }
    Ok(())
}

pub(super) fn visit_empty_registry(
    conn: &Connection,
    project_key: &str,
) -> Result<i64, StoreError> {
    let populated: bool = conn.query_row(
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
    let mut revision_bytes = [0; 8];
    revision_bytes[1..].copy_from_slice(&digest.as_raw_bytes()[..7]);
    let wire_integer_mask = (1_i64 << 53) - 1;
    Ok(i64::from_be_bytes(revision_bytes) & wire_integer_mask)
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

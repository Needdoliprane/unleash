// SPDX-License-Identifier: Apache-2.0
//! Producteur de découverte (F009) : intentions de travail, recherches et reçus durables
//! (`REQ-KNOW-005`, `REQ-KNOW-008`).
//!
//! Chaque ligne est engagée dans la transaction du reçu de commande qui la décide, avec son
//! événement. Le registre n'est pas encore indexé : une recherche qui trouve des entrées est
//! engagée avec une couverture `unavailable` et ses limites, jamais comme complète. Les lectures
//! ne reconstruisent rien : elles restituent les octets engagés.

use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use unleash_domain::{
    ActorId, CommandId, ProjectId, ReceiptId, Revision, Sha256Digest, TimestampMs,
};
use unleash_protocol::{
    CommandEnvelope, DeclareWorkIntentPayload, DiscoverResourcesPayload, DiscoveryDecision,
    DiscoveryPurpose, EventCausationKind, ReasonCode, RecordDiscoveryDecisionPayload,
    RegistryScope, RequiredFreshness, Sensitivity, canonicalize_to_vec,
};
use uuid::Uuid;

use crate::commands::{AggregateKind, DaemonStateRow, EventAppendSpec};
use crate::error::StoreError;

/// Version de schéma qui crée les tables du producteur.
pub(crate) const SCHEMA_VERSION: i64 = 24;
/// Préfixe de la référence de résultat d'une page de recherche engagée.
pub const QUERY_RESULT_PREFIX: &str = "discovery-query:";

const POLICY_VERSION_REF: &str = "unleash.discovery.policy.v1";
const VALIDATOR_VERSION: &str = "unleash-store.discovery.v1";
/// Borne de validité d'une décision, choix de la politique serveur.
const VALIDATION_MAX_AGE_MS: i64 = 300_000;
const EVENT_INTENT_DECLARED: &str = "WorkIntentDeclared";
const EVENT_QUERY_RECORDED: &str = "DiscoveryQueryRecorded";
const EVENT_RECEIPT_RECORDED: &str = "DiscoveryReceiptRecorded";

/// Mutation de découverte décidée par le daemon et exécutée par la transaction du reçu.
#[derive(Debug, Clone)]
pub enum DiscoveryMutation {
    /// Crée une intention de travail.
    DeclareIntent {
        /// Identité de l'intention, égale à l'agrégat de la commande.
        intent_id: Uuid,
        /// Projet de la commande.
        project_id: ProjectId,
        /// Charge utile fermée validée.
        payload: DeclareWorkIntentPayload,
    },
    /// Engage une recherche et la visite de ses registres.
    Discover {
        /// Identité de la recherche, égale à l'agrégat de la commande.
        query_id: Uuid,
        /// Projet de la commande.
        project_id: ProjectId,
        /// Charge utile fermée validée.
        payload: DiscoverResourcesPayload,
    },
    /// Engage une décision et le reçu immuable qui la décrit.
    Decide {
        /// Identité du reçu de découverte, attribuée à cette commande.
        receipt_id: Uuid,
        /// Projet de la commande.
        project_id: ProjectId,
        /// Charge utile fermée validée.
        payload: RecordDiscoveryDecisionPayload,
    },
}

/// Contexte exact de la commande dont la mutation est exécutée.
pub struct DiscoveryCommit<'a> {
    /// État d'autorité lu dans la transaction.
    pub daemon: &'a DaemonStateRow,
    /// Horloge de la transaction.
    pub now_ms: TimestampMs,
    /// Révision attendue par l'enveloppe.
    pub expected_revision: Revision,
    /// Reçu de commande engagé avec la mutation ; il est la cause du reçu de découverte.
    pub receipt_id: ReceiptId,
    /// Enveloppe validée.
    pub envelope: &'a CommandEnvelope,
    /// Acteur authentifié, résolu par la session.
    pub actor_id: &'a ActorId,
    /// Mutation à exécuter.
    pub mutation: &'a DiscoveryMutation,
}

/// Lecture d'un reçu de découverte et de sa projection courante.
pub struct ReceiptReading {
    /// Résultat fermé `discovery_receipt_response` sans le projet, à rendre sous watermark.
    pub result: Value,
    /// L'historique visible dépasse la page demandée : aucune suite de lecture n'est servie.
    pub history_truncated: bool,
}

fn hidden(what: &str) -> StoreError {
    // Aucun détail ne révèle si la cible est absente, masquée ou hors de la portée.
    StoreError::NotFound(format!("{what} de découverte introuvable ou masqué"))
}

fn rfc3339(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .unwrap_or(DateTime::UNIX_EPOCH)
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn creation_revision(expected: Revision, command: CommandId) -> Result<Revision, StoreError> {
    if expected != Revision::INITIAL {
        return Err(StoreError::RevisionConflict {
            current_revision: Revision::INITIAL,
            expected_revision: expected,
            command_id: Some(command),
        });
    }
    Ok(Revision::new(1))
}

fn revision_conflict(current: u64, expected: u64, command: CommandId) -> StoreError {
    StoreError::RevisionConflict {
        current_revision: Revision::new(current),
        expected_revision: Revision::new(expected),
        command_id: Some(command),
    }
}

fn project_revision(tx: &Transaction<'_>, project: ProjectId) -> Result<Revision, StoreError> {
    let revision: i64 = tx.query_row(
        "SELECT revision FROM projects WHERE project_id = ?1",
        [project.to_string()],
        |row| row.get(0),
    )?;
    Ok(Revision::new(u64::try_from(revision).unwrap_or(0)))
}

/// Révision courante de l'intention, pourvu qu'elle appartienne au projet de la commande.
fn read_intent(
    tx: &Transaction<'_>,
    intent: Uuid,
    project: ProjectId,
) -> Result<Revision, StoreError> {
    let revision: Option<i64> = tx
        .query_row(
            "SELECT revision FROM work_intents WHERE intent_id = ?1 AND project_id = ?2",
            params![intent.to_string(), project.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    let Some(revision) = revision else {
        return Err(hidden("intention"));
    };
    Ok(Revision::new(u64::try_from(revision).unwrap_or(0)))
}

/// Révision courante du catalogue des registres : nombre de versions publiées ou retirées.
fn catalog_revision(tx: &Transaction<'_>) -> Result<u64, StoreError> {
    let revision: i64 = tx.query_row(
        "SELECT COUNT(*) FROM registry_versions",
        [],
        |row| row.get(0),
    )?;
    Ok(u64::try_from(revision).unwrap_or(0))
}

fn record(
    command: &DiscoveryCommit<'_>,
    generated_events: &mut Vec<EventAppendSpec>,
    kind: AggregateKind,
    id: Uuid,
    project: ProjectId,
    event_type: &'static str,
    payload: &Value,
) -> Result<(), StoreError> {
    let Some(payload) = payload.as_object().cloned() else {
        return Err(StoreError::InvariantViolation(
            "le payload d'événement de découverte doit être un objet".to_owned(),
        ));
    };
    generated_events.push(EventAppendSpec {
        event_type: event_type.to_owned(),
        aggregate_type: kind,
        aggregate_id: id,
        aggregate_revision: Revision::new(1),
        project_id: Some(project),
        correlation_id: command.envelope.request_id.as_uuid(),
        causation_kind: EventCausationKind::Command,
        causation_id: None,
        payload,
        sensitivity: Sensitivity::Project,
        outbox_destinations: Vec::new(),
    });
    Ok(())
}

fn declare_intent(
    tx: &Transaction<'_>,
    command: &DiscoveryCommit<'_>,
    intent_id: Uuid,
    project: ProjectId,
    payload: &DeclareWorkIntentPayload,
) -> Result<(), StoreError> {
    project_revision(tx, project)?;
    if let Some(mission) = payload.mission_id {
        let owner: Option<String> = tx
            .query_row(
                "SELECT project_id FROM missions WHERE mission_id = ?1",
                [mission.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        let project_key = project.to_string();
        if owner.as_deref() != Some(project_key.as_str()) {
            return Err(hidden("mission"));
        }
    }
    tx.execute(
        "INSERT INTO work_intents
         (intent_id, project_id, mission_id, category, objective, constraints_json, deadline_at_ms,
          owner_principal_id, authority_generation, command_receipt_id, revision, created_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 1, ?11)",
        params![
            intent_id.to_string(),
            project.to_string(),
            payload.mission_id.map(ToString::to_string),
            payload.category.as_str(),
            payload.objective,
            serde_json::to_string(&payload.constraints)?,
            payload.deadline_at.map(DateTime::timestamp_millis),
            command.actor_id.as_str(),
            command.daemon.authority_generation.to_string(),
            command.receipt_id.to_string(),
            command.now_ms.as_i64(),
        ],
    )?;
    Ok(())
}

/// Visite les registres demandés et rend la couverture observée.
///
/// Sans index ni profil d'annotation, des entrées présentes ne donnent aucun candidat : la
/// couverture le dit explicitement au lieu de se dire complète, et une recherche qui exige une
/// source courante est refusée.
fn visit_registries(
    tx: &Transaction<'_>,
    payload: &DiscoverResourcesPayload,
    project: ProjectId,
    observed_at: &str,
) -> Result<Value, StoreError> {
    let mut observations = Vec::new();
    let mut visited = 0_i64;
    for scope in &payload.scope.registry_scopes {
        let owners: Vec<String> = match scope {
            RegistryScope::Global => vec![String::from("global")],
            RegistryScope::Project => vec![project.to_string()],
            RegistryScope::Repository => payload.scope.repo_ids.clone(),
        };
        for owner in owners {
            for kind in &payload.resource_kinds {
                let entries: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM registry_entries
                     WHERE entry_kind = ?1 AND scope_kind = ?2 AND scope_owner_key = ?3",
                    params![kind.as_str(), scope.as_str(), owner],
                    |row| row.get(0),
                )?;
                visited += entries;
                observations.push(json!({
                    "entry_kind": kind,
                    "scope_kind": scope,
                    "scope_owner_key": owner,
                    "observed_at": observed_at,
                }));
            }
        }
    }
    let (status, limitation) = if observations.is_empty() {
        ("unavailable", "registry_scope_empty")
    } else if visited > 0 {
        ("unavailable", "index_unavailable")
    } else {
        ("complete", "")
    };
    if visited > 0 && payload.required_freshness == RequiredFreshness::Current {
        return Err(StoreError::InvalidArgument {
            reason: Some(ReasonCode::IndexStale),
            message: "le registre visé n'est pas indexé : aucune recherche complète n'est possible"
                .to_owned(),
        });
    }
    let limitations: Vec<&str> = if limitation.is_empty() {
        Vec::new()
    } else {
        vec![limitation]
    };
    Ok(json!({
        "status": status,
        "scope": serde_json::to_value(&payload.scope)?,
        "registry_observations": observations,
        "limitations": limitations,
    }))
}

fn discover(
    tx: &Transaction<'_>,
    command: &DiscoveryCommit<'_>,
    query_id: Uuid,
    project: ProjectId,
    payload: &DiscoverResourcesPayload,
) -> Result<Value, StoreError> {
    let intent = read_intent(tx, payload.intent_id, project)?;
    if intent != Revision::new(payload.intent_revision) {
        return Err(revision_conflict(
            intent.as_u64(),
            payload.intent_revision,
            command.envelope.command_id,
        ));
    }
    if payload.opaque_cursor.is_some() {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DiscoveryCursorExpired),
            message: "la collecte de ce curseur de découverte n'est plus servie".to_owned(),
        });
    }
    let observed_at = rfc3339(command.now_ms.as_i64());
    let coverage = visit_registries(tx, payload, project, &observed_at)?;
    let catalog_revision = catalog_revision(tx)?;
    let coverage_ref = format!("coverage:{query_id}");
    tx.execute(
        "INSERT INTO discovery_queries
         (query_id, project_id, intent_id, intent_revision, command_id, actor_id, command_receipt_id,
          request_json, coverage_json, coverage_ref, catalog_revision, observed_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            query_id.to_string(),
            project.to_string(),
            payload.intent_id.to_string(),
            i64::try_from(payload.intent_revision).unwrap_or(i64::MAX),
            command.envelope.command_id.to_string(),
            command.actor_id.as_str(),
            command.receipt_id.to_string(),
            serde_json::to_string(payload)?,
            serde_json::to_string(&coverage)?,
            coverage_ref,
            i64::try_from(catalog_revision).unwrap_or(i64::MAX),
            command.now_ms.as_i64(),
        ],
    )?;
    Ok(json!({
        "intent_id": payload.intent_id.to_string(),
        "intent_revision": payload.intent_revision,
        "resource_kinds": payload.resource_kinds,
        "catalog_revision": catalog_revision,
        "coverage_ref": coverage_ref,
    }))
}

/// Vérifie que chaque recherche citée appartient à la même intention, à sa révision, au projet
/// et au catalogue attendus ; un écart ne révèle rien.
fn check_cited_queries(
    tx: &Transaction<'_>,
    command: &DiscoveryCommit<'_>,
    project: ProjectId,
    payload: &RecordDiscoveryDecisionPayload,
) -> Result<(), StoreError> {
    let intent_revision = i64::try_from(payload.intent_revision).unwrap_or(i64::MAX);
    let catalog = i64::try_from(payload.expected_catalog_revision).unwrap_or(i64::MAX);
    for query_id in &payload.query_ids {
        let cited: Option<(String, String, i64, i64)> = tx
            .query_row(
                "SELECT project_id, intent_id, intent_revision, catalog_revision
                 FROM discovery_queries WHERE query_id = ?1",
                [query_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let belongs = cited.is_some_and(|(owner, intent, revision, revision_of_catalog)| {
            owner == project.to_string()
                && intent == payload.intent_id.to_string()
                && revision == intent_revision
                && revision_of_catalog == catalog
        });
        if !belongs {
            return Err(hidden("recherche"));
        }
    }
    Ok(())
}

/// Reçu de découverte `unleash.discovery.v1` sous forme d'octets canoniques RFC 8785 et de leur
/// empreinte.
fn canonical_receipt(
    tx: &Transaction<'_>,
    command: &DiscoveryCommit<'_>,
    receipt_id: Uuid,
    project: ProjectId,
    payload: &RecordDiscoveryDecisionPayload,
) -> Result<(String, Sha256Digest), StoreError> {
    let now_ms = command.now_ms.as_i64();
    let watermark: i64 = tx.query_row(
        "SELECT COALESCE(MAX(sequence), 0) FROM events WHERE stream_id = ?1",
        [command.daemon.stream_id.to_string()],
        |row| row.get(0),
    )?;
    let temporal_relation = match payload.purpose {
        DiscoveryPurpose::PreCreation => "before_creation",
        _ => "observed_after_creation",
    };
    let receipt = json!({
        "schema_version": "unleash.discovery.v1",
        "receipt_id": receipt_id.to_string(),
        "intent_id": payload.intent_id.to_string(),
        "origin": {
            "origin_kind": "control_plane",
            "principal_id": command.actor_id.as_str(),
            "control_principal_id": command.actor_id.as_str(),
            "cause": {"kind": "command_receipt", "id": command.receipt_id.to_string()},
        },
        "query_ids": payload.query_ids.iter().map(ToString::to_string).collect::<Vec<_>>(),
        "catalog_revision": payload.expected_catalog_revision,
        "purpose": payload.purpose,
        "decision": payload.decision,
        "strategy": payload.strategy,
        "candidate_ids": &payload.candidate_ids,
        "target_resource_id": &payload.target_resource_id,
        "target_version_ref": &payload.target_version_ref,
        "justification": &payload.justification,
        "source_refs": [],
        "freshness": "valid",
        "temporal_relation": temporal_relation,
        "validation_basis": {
            "intent_revision": payload.intent_revision,
            "scope_ref": format!("scope:{project}"),
            "scope_revision": project_revision(tx, project)?.as_u64(),
            "policy_version_ref": POLICY_VERSION_REF,
            "validator_version": VALIDATOR_VERSION,
            "event_cursor": {
                "stream_id": command.daemon.stream_id.to_string(),
                "sequence": u64::try_from(watermark).unwrap_or(0),
            },
            "checked_at": rfc3339(now_ms),
            "valid_until": rfc3339(now_ms.saturating_add(VALIDATION_MAX_AGE_MS)),
            "max_age_ms": VALIDATION_MAX_AGE_MS,
        },
        "recorded_at": rfc3339(now_ms),
        "supersedes_receipt_id": &payload.supersedes_receipt_id,
        "creation_use_id": &payload.creation_use_id,
        "coverage_ref": payload
            .query_ids
            .iter()
            .map(|query_id| format!("coverage:{query_id}"))
            .collect::<Vec<_>>()
            .join("+"),
    });
    let canonical = String::from_utf8(canonicalize_to_vec(&receipt)?)
        .map_err(|error| {
            StoreError::InvariantViolation(format!("reçu de découverte non UTF-8 : {error}"))
        })?;
    let content_hash = Sha256Digest::from_bytes(canonical.as_bytes());
    Ok((canonical, content_hash))
}

fn decide(
    tx: &Transaction<'_>,
    command: &DiscoveryCommit<'_>,
    receipt_id: Uuid,
    project: ProjectId,
    payload: &RecordDiscoveryDecisionPayload,
) -> Result<(), StoreError> {
    let intent = read_intent(tx, payload.intent_id, project)?;
    if intent != Revision::new(payload.intent_revision) {
        return Err(revision_conflict(
            intent.as_u64(),
            payload.intent_revision,
            command.envelope.command_id,
        ));
    }
    check_cited_queries(tx, command, project, payload)?;
    let current_catalog = catalog_revision(tx)?;
    if current_catalog != payload.expected_catalog_revision {
        return Err(revision_conflict(
            current_catalog,
            payload.expected_catalog_revision,
            command.envelope.command_id,
        ));
    }
    let (canonical, content_hash) = canonical_receipt(tx, command, receipt_id, project, payload)?;
    let now_ms = command.now_ms.as_i64();
    tx.execute(
        "INSERT INTO discovery_receipts
         (discovery_receipt_id, authority_generation, decision, content_hash, created_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            receipt_id.to_string(),
            command.daemon.authority_generation.to_string(),
            match payload.decision {
                DiscoveryDecision::Reuse => "reuse",
                DiscoveryDecision::Create => "create",
            },
            content_hash.as_prefixed_str(),
            now_ms,
        ],
    )?;
    tx.execute(
        "INSERT INTO discovery_receipt_documents
         (discovery_receipt_id, project_id, intent_id, command_receipt_id, receipt_json,
          valid_until_ms, recorded_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            receipt_id.to_string(),
            project.to_string(),
            payload.intent_id.to_string(),
            command.receipt_id.to_string(),
            canonical,
            now_ms.saturating_add(VALIDATION_MAX_AGE_MS),
            now_ms,
        ],
    )?;
    Ok(())
}

/// Exécute la mutation de découverte dans la transaction du reçu et journalise son événement.
///
/// # Errors
/// Retourne `NotFound` pour toute cible absente ou hors de la portée de la commande, un conflit
/// de révision pour une intention ou un catalogue périmé, et l'erreur de contrat d'un curseur
/// dont la collecte n'est plus servie.
pub fn commit_tx(
    tx: &Transaction<'_>,
    command: &DiscoveryCommit<'_>,
    generated_events: &mut Vec<EventAppendSpec>,
) -> Result<Revision, StoreError> {
    let created = creation_revision(command.expected_revision, command.envelope.command_id)?;
    match command.mutation {
        DiscoveryMutation::DeclareIntent {
            intent_id,
            project_id,
            payload,
        } => {
            declare_intent(tx, command, *intent_id, *project_id, payload)?;
            record(
                command,
                generated_events,
                AggregateKind::DiscoveryIntent,
                *intent_id,
                *project_id,
                EVENT_INTENT_DECLARED,
                &json!({"category": payload.category, "objective": &payload.objective}),
            )?;
        }
        DiscoveryMutation::Discover {
            query_id,
            project_id,
            payload,
        } => {
            let event = discover(tx, command, *query_id, *project_id, payload)?;
            record(
                command,
                generated_events,
                AggregateKind::DiscoveryQuery,
                *query_id,
                *project_id,
                EVENT_QUERY_RECORDED,
                &event,
            )?;
        }
        DiscoveryMutation::Decide {
            receipt_id,
            project_id,
            payload,
        } => {
            decide(tx, command, *receipt_id, *project_id, payload)?;
            record(
                command,
                generated_events,
                AggregateKind::DiscoveryReceipt,
                *receipt_id,
                *project_id,
                EVENT_RECEIPT_RECORDED,
                &json!({
                    "intent_id": payload.intent_id.to_string(),
                    "decision": payload.decision,
                    "query_ids": payload.query_ids.iter().map(ToString::to_string).collect::<Vec<_>>(),
                }),
            )?;
        }
    }
    Ok(created)
}

/// Relit la page de recherche engagée par une commande, pour l'acteur et le projet exacts.
///
/// # Errors
/// Retourne `NotFound` si la commande, sa page ou la référence ne concordent pas.
pub fn read_query_page_conn(
    conn: &Connection,
    actor_id: &ActorId,
    command_id: CommandId,
    query_id: &str,
    project: ProjectId,
) -> Result<Value, StoreError> {
    let receipt: Option<String> = conn
        .query_row(
            "SELECT receipt_id FROM command_receipts
             WHERE actor_id = ?1 AND command_id = ?2 AND response_state = 'full'",
            params![actor_id.as_str(), command_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    let Some(receipt) = receipt else {
        return Err(hidden("reçu de commande"));
    };
    let page: Option<(String, i64, String, i64, String)> = conn
        .query_row(
            "SELECT intent_id, intent_revision, coverage_json, catalog_revision, coverage_ref
             FROM discovery_queries
             WHERE query_id = ?1 AND command_receipt_id = ?2 AND project_id = ?3",
            params![query_id, receipt, project.to_string()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()?;
    let Some((intent_id, intent_revision, coverage_json, catalog_revision, coverage_ref)) = page
    else {
        return Err(hidden("recherche"));
    };
    let coverage: Value = serde_json::from_str(&coverage_json)?;
    Ok(json!({
        "project_id": project.to_string(),
        "command_id": command_id.to_string(),
        "result_ref": format!("{QUERY_RESULT_PREFIX}{query_id}"),
        "query_id": query_id,
        "intent_id": intent_id,
        "intent_revision": u64::try_from(intent_revision).unwrap_or(0),
        "catalog_revision": u64::try_from(catalog_revision).unwrap_or(0),
        "coverage_ref": coverage_ref,
        "coverage": coverage,
        "results": [],
        "warnings": [],
        "next_cursor": null,
    }))
}

/// Relit un reçu de découverte engagé, sa fraîcheur courante et sa page d'historique visible.
///
/// # Errors
/// Retourne `NotFound` si le reçu n'existe pas dans le projet demandé.
pub fn read_receipt_conn(
    conn: &Connection,
    project: ProjectId,
    receipt_id: &str,
    page_size: u64,
    now_ms: TimestampMs,
) -> Result<ReceiptReading, StoreError> {
    let document: Option<(String, i64)> = conn
        .query_row(
            "SELECT receipt_json, valid_until_ms FROM discovery_receipt_documents
             WHERE discovery_receipt_id = ?1 AND project_id = ?2",
            params![receipt_id, project.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((receipt_json, valid_until_ms)) = document else {
        return Err(hidden("reçu"));
    };
    let receipt: Value = serde_json::from_str(&receipt_json)?;
    let history = read_history_page(conn, receipt_id, page_size)?;
    let history_truncated = usize::try_from(page_size).unwrap_or(usize::MAX) < history.len();
    let items = if history_truncated {
        Vec::new()
    } else {
        history
    };
    let result = json!({
        "project_id": project.to_string(),
        "receipt": receipt,
        "current_freshness": if now_ms.as_i64() <= valid_until_ms {
            "valid"
        } else {
            "stale"
        },
        "use_state": "unused",
        "history": {
            "items": items,
            "coverage": {"status": if history_truncated { "incomplete" } else { "complete" }},
            "next_cursor": null,
        },
    });
    Ok(ReceiptReading {
        result,
        history_truncated,
    })
}

/// Références des événements d'invalidation et de validation du reçu, bornées à la page demandée
/// augmentée d'un élément pour détecter une suite.
fn read_history_page(conn: &Connection, receipt_id: &str, page_size: u64) -> Result<Vec<Value>, StoreError> {
    let mut statement = conn.prepare(
        "SELECT event_id, event_type, stream_id, sequence FROM events
         WHERE aggregate_type = ?1 AND aggregate_id = ?2
           AND event_type IN ('DiscoveryReceiptInvalidated', 'DiscoveryValidationObserved')
         ORDER BY stream_id, sequence, event_id
         LIMIT ?3",
    )?;
    let limit = i64::try_from(page_size.saturating_add(1)).unwrap_or(i64::MAX);
    let items = statement
        .query_map(
            params![AggregateKind::DiscoveryReceipt.as_str(), receipt_id, limit],
            |row| {
                Ok(json!({
                    "event_id": row.get::<_, String>(0)?,
                    "event_type": row.get::<_, String>(1)?,
                    "stream_id": row.get::<_, String>(2)?,
                    "sequence": row.get::<_, i64>(3)?,
                }))
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(items)
}

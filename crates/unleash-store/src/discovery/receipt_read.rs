// SPDX-License-Identifier: Apache-2.0
//! Lecture du reçu V030 exact et de ses blocs depuis un snapshot autorisé (REQ-KNOW-004/005).

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::{Value, json};
use unleash_domain::{ActorId, ProjectId, Sequence, Sha256Digest, StreamId};
use unleash_protocol::{EventCursor, MAX_FRAME_BYTES};
use uuid::Uuid;

use super::decision::SCHEMA_VERSION;
use crate::commands::read_daemon_state_conn;
use crate::objects::read_verified_evidence_bytes_bounded;
use crate::{SnapshotProjection, StoreConfig, StoreError, UnleashStore};

const MAX_WIRE_INTEGER: u64 = (1 << 53) - 1;
const MAX_BLOCK_BYTES: usize = 1_048_576;

/// Identité du contenu immuable attaché à un reçu V030.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiscoveryReceiptArtifact {
    /// Identifiant F009 du reçu.
    pub receipt_id: Uuid,
    /// Empreinte des octets RFC 8785 retenus.
    pub digest: Sha256Digest,
    /// Longueur exacte du fichier en octets.
    pub size_bytes: u64,
}

/// Reçu autorisé et coordonnées de son artefact.
#[derive(Debug)]
pub struct DiscoveryReceiptRead {
    /// Référence durable de l'artefact.
    pub artifact: DiscoveryReceiptArtifact,
    /// Corps candidat à la forme inline si ses octets seuls tiennent dans une trame.
    pub receipt: Option<Value>,
}

/// Tranche contiguë du reçu autorisé.
#[derive(Debug)]
pub struct DiscoveryReceiptBlock {
    /// Octets bruts du bloc, éventuellement vides en fin de fichier.
    pub bytes: Vec<u8>,
    /// Premier octet suivant lorsque le reçu contient encore des données.
    pub next_offset_bytes: Option<u64>,
}

impl UnleashStore {
    /// Résout le reçu existant dans le projet pour son auteur authentifié.
    ///
    /// # Errors
    /// Masque les reçus sans preuve complète de projet, d'auteur, de visite ou de contenu.
    pub fn get_discovery_receipt_snapshot(
        &self,
        actor: &ActorId,
        project: ProjectId,
        receipt_id: &str,
    ) -> Result<SnapshotProjection<DiscoveryReceiptRead>, StoreError> {
        let receipt_id = Uuid::parse_str(receipt_id)
            .ok()
            .filter(|id| id.to_string() == receipt_id)
            .ok_or_else(hidden_receipt)?;
        self.project_snapshot(|conn| {
            let evidence = read_receipt_evidence(conn, actor, project, receipt_id)?;
            let artifact = evidence.artifact(receipt_id)?;
            let (bytes, receipt) =
                read_receipt_content(conn, self.config(), project, &evidence, artifact)?;
            Ok(DiscoveryReceiptRead {
                artifact,
                receipt: (bytes.len() <= MAX_FRAME_BYTES).then_some(receipt),
            })
        })
    }

    /// Résout de nouveau la référence et l'autorité de l'acteur avant chaque bloc.
    ///
    /// # Errors
    /// Masque tout artefact inaccessible. Un offset au-delà de l'artefact autorisé
    /// ou une limite de bloc hors plage est invalide.
    pub fn read_discovery_receipt_block_snapshot(
        &self,
        actor: &ActorId,
        project: ProjectId,
        requested: DiscoveryReceiptArtifact,
        offset_bytes: u64,
        limit_bytes: usize,
    ) -> Result<SnapshotProjection<DiscoveryReceiptBlock>, StoreError> {
        if !(1..=MAX_BLOCK_BYTES).contains(&limit_bytes) || offset_bytes > MAX_WIRE_INTEGER {
            return Err(invalid_block_range());
        }
        self.project_snapshot(|conn| {
            let evidence = read_receipt_evidence(conn, actor, project, requested.receipt_id)?;
            let exact = evidence.artifact(requested.receipt_id)?;
            if requested != exact {
                return Err(hidden_receipt());
            }
            let (bytes, _) = read_receipt_content(conn, self.config(), project, &evidence, exact)?;
            if offset_bytes > exact.size_bytes {
                return Err(invalid_block_range());
            }
            let start = usize::try_from(offset_bytes).map_err(|_| invalid_block_range())?;
            let end = start.saturating_add(limit_bytes).min(bytes.len());
            let block = bytes.get(start..end).ok_or_else(hidden_receipt)?;
            let end_bytes = u64::try_from(end).map_err(|_| hidden_receipt())?;
            Ok(DiscoveryReceiptBlock {
                bytes: block.to_vec(),
                next_offset_bytes: (end_bytes < exact.size_bytes).then_some(end_bytes),
            })
        })
    }
}

struct ReceiptEvidence {
    hash: String,
    size_bytes: u64,
    intent_id: String,
    intent_revision: u64,
    query_id: String,
    scope_revision: u64,
    catalog_revision: u64,
    coverage_ref: String,
    principal_id: String,
    command_receipt_id: String,
    query_sequence: u64,
    stream_id: StreamId,
}

impl ReceiptEvidence {
    fn artifact(&self, receipt_id: Uuid) -> Result<DiscoveryReceiptArtifact, StoreError> {
        let digest: Sha256Digest = self.hash.parse().map_err(|_| hidden_receipt())?;
        if !((1..=MAX_WIRE_INTEGER).contains(&self.size_bytes)
            && digest.as_prefixed_str() == self.hash)
        {
            return Err(hidden_receipt());
        }
        Ok(DiscoveryReceiptArtifact {
            receipt_id,
            digest,
            size_bytes: self.size_bytes,
        })
    }
}

// La preuve de lecture lie la décision et sa visite au contenu conservé.
const RECEIPT_EVIDENCE_SQL: &str = r#"SELECT r.content_hash, o.byte_length, q.intent_id, q.intent_revision, q.query_id,
       q.project_revision, q.catalog_revision, q.coverage_ref, p.principal_id,
       c.receipt_id, qe.sequence
FROM discovery_receipts r
JOIN discovery_receipt_details d USING (discovery_receipt_id)
JOIN projects s ON s.project_id=d.project_id AND s.state='active'
JOIN principals p ON p.principal_id=d.owner_principal_id
     AND p.state='active' AND p.principal_kind='user'
JOIN discovery_queries q ON q.query_id=d.query_id AND q.project_id=d.project_id
     AND q.owner_principal_id=p.principal_id AND q.authority_generation=r.authority_generation
     AND q.mission_id IS NULL
JOIN discovery_query_access_observations a ON a.query_id=q.query_id
JOIN work_intents i ON i.intent_id=q.intent_id AND i.revision=q.intent_revision
     AND i.project_id=q.project_id AND i.authority_generation=q.authority_generation
     AND i.owner_principal_id=p.principal_id AND i.mission_id IS NULL
JOIN command_receipts c ON c.receipt_id=d.command_receipt_id
     AND c.authority_generation=r.authority_generation AND c.actor_id=p.actor_id
     AND c.aggregate_id=d.decision_id AND c.state='completed'
     AND c.command_type='RecordDiscoveryDecision'
JOIN events e ON e.sequence=c.last_event_seq AND e.stream_id=?5 AND e.causation_kind='command'
     AND e.actor_id=p.actor_id AND e.project_id=d.project_id
     AND e.aggregate_type='discovery_receipt' AND e.aggregate_id=d.decision_id
     AND e.event_type='DiscoveryReceiptRecorded' AND e.sensitivity='project'
     AND e.command_id=c.command_id AND e.causation_receipt_id=c.receipt_id
     AND e.payload_state='full'
     AND json_extract(e.payload_json,'$.receipt_id')=r.discovery_receipt_id
     AND json_extract(e.payload_json,'$.query_id')=q.query_id
     AND json_extract(e.payload_json,'$.intent_id')=q.intent_id
     AND json_extract(e.payload_json,'$.catalog_revision')=q.catalog_revision
JOIN command_receipts qc ON qc.receipt_id=q.command_receipt_id
     AND qc.authority_generation=q.authority_generation AND qc.actor_id=p.actor_id
     AND qc.command_id=q.command_id AND qc.aggregate_id=q.query_id
     AND qc.command_type='DiscoverResources' AND qc.state='completed'
JOIN events qe ON qe.sequence=qc.last_event_seq AND qe.stream_id=?5
     AND qe.causation_kind='command'
     AND qe.actor_id=p.actor_id AND qe.project_id=q.project_id
     AND qe.aggregate_type='discovery_query' AND qe.aggregate_id=q.query_id
     AND qe.event_type='DiscoveryQueryRecorded' AND qe.sensitivity='project'
     AND qe.command_id=qc.command_id AND qe.causation_receipt_id=qc.receipt_id
JOIN object_records o ON o.object_hash=r.content_hash
     AND o.object_generation=d.object_generation AND o.state='live'
     AND o.media_type='application/json'
JOIN object_references f ON f.object_hash=o.object_hash AND f.state='live'
     AND f.owner_kind='discovery_receipt' AND f.owner_id=r.discovery_receipt_id
     AND f.source_field='content_hash'
WHERE r.discovery_receipt_id=?1 AND d.project_id=?2 AND p.actor_id=?3
  AND r.authority_generation=?4 AND r.decision='create'
  AND q.coverage_ref='coverage:' || q.query_id
  AND json_extract(q.page_json,'$.query_id')=q.query_id
  AND json_extract(q.page_json,'$.coverage_ref')=q.coverage_ref
  AND json_extract(q.page_json,'$.catalog_revision')=q.catalog_revision
  AND json_extract(q.page_json,'$.coverage.status')='complete'
  AND json_extract(q.page_json,'$.coverage.scope.project_id')=q.project_id
  AND json_type(q.page_json,'$.coverage.scope.registry_scopes')='array'
  AND json_extract(q.page_json,'$.coverage.scope.registry_scopes')='["project"]'
  AND json_type(q.page_json,'$.coverage.scope.repo_ids')='array'
  AND json_array_length(q.page_json,'$.coverage.scope.repo_ids')=0
  AND json_type(q.page_json,'$.coverage.scope.source_binding_ids')='array'
  AND json_array_length(q.page_json,'$.coverage.scope.source_binding_ids')=0
  AND json_type(q.page_json,'$.results')='array'
  AND json_array_length(q.page_json,'$.results')=0
  AND json_type(q.page_json,'$.coverage.registry_observations')='array'
  AND json_array_length(q.page_json,'$.coverage.registry_observations')=1
  AND json_extract(q.page_json,'$.coverage.registry_observations[0].entry_kind')
      ='technical_resource'
  AND json_extract(q.page_json,'$.coverage.registry_observations[0].scope_kind')='project'
  AND json_extract(q.page_json,'$.coverage.registry_observations[0].scope_owner_key')
      =q.project_id
  AND NOT EXISTS (
    SELECT 1 FROM subject_suspensions su WHERE su.subject_kind='actor'
      AND su.subject_id=p.actor_id AND su.status IN ('suspended','revoked')
      AND (su.scope_kind='global' OR (su.scope_kind='project' AND su.scope_id=d.project_id))
  )
  AND NOT EXISTS (
    SELECT 1 FROM registry_versions v WHERE v.discovery_receipt_id=r.discovery_receipt_id
  )"#;

fn read_receipt_evidence(
    conn: &Connection,
    actor: &ActorId,
    project: ProjectId,
    receipt_id: Uuid,
) -> Result<ReceiptEvidence, StoreError> {
    let daemon = read_daemon_state_conn(conn)?;
    if daemon.schema_version < SCHEMA_VERSION || receipt_id.is_nil() || project.as_uuid().is_nil() {
        return Err(hidden_receipt());
    }
    conn.query_row(
        RECEIPT_EVIDENCE_SQL,
        params![
            receipt_id.to_string(),
            project.to_string(),
            actor.as_str(),
            daemon.authority_generation.to_string(),
            daemon.stream_id.to_string(),
        ],
        |row| {
            Ok(ReceiptEvidence {
                hash: row.get(0)?,
                size_bytes: read_unsigned_integer(row, 1)?,
                intent_id: row.get(2)?,
                intent_revision: read_unsigned_integer(row, 3)?,
                query_id: row.get(4)?,
                scope_revision: read_unsigned_integer(row, 5)?,
                catalog_revision: read_unsigned_integer(row, 6)?,
                coverage_ref: row.get(7)?,
                principal_id: row.get(8)?,
                command_receipt_id: row.get(9)?,
                query_sequence: read_unsigned_integer(row, 10)?,
                stream_id: daemon.stream_id,
            })
        },
    )
    .optional()?
    .ok_or_else(hidden_receipt)
}

fn read_unsigned_integer(row: &Row<'_>, index: usize) -> rusqlite::Result<u64> {
    let value: i64 = row.get(index)?;
    u64::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(index, value))
}

fn read_receipt_content(
    conn: &Connection,
    config: &StoreConfig,
    project: ProjectId,
    evidence: &ReceiptEvidence,
    artifact: DiscoveryReceiptArtifact,
) -> Result<(Vec<u8>, Value), StoreError> {
    let size = usize::try_from(artifact.size_bytes).map_err(|_| hidden_receipt())?;
    let bytes = read_verified_evidence_bytes_bounded(conn, config, artifact.digest, size)
        .map_err(|_| hidden_receipt())?;
    let receipt: Value = serde_json::from_slice(&bytes).map_err(|_| hidden_receipt())?;
    let origin = json!({
        "origin_kind": "control_plane",
        "principal_id": evidence.principal_id,
        "control_principal_id": evidence.principal_id,
        "cause": {"kind": "command_receipt", "id": evidence.command_receipt_id},
    });
    let expected = [
        ("schema_version", json!("unleash.discovery.v1")),
        ("receipt_id", json!(artifact.receipt_id)),
        ("intent_id", json!(evidence.intent_id)),
        ("origin", origin),
        ("query_ids", json!([evidence.query_id])),
        ("catalog_revision", json!(evidence.catalog_revision)),
        ("purpose", json!("pre_creation")),
        ("decision", json!("create")),
        ("strategy", json!("new")),
        ("candidate_ids", json!([])),
        ("target_resource_id", Value::Null),
        ("target_version_ref", Value::Null),
        ("source_refs", json!([])),
        ("creation_use_id", Value::Null),
        ("supersedes_receipt_id", Value::Null),
        ("coverage_ref", json!(evidence.coverage_ref)),
    ];
    let query_cursor = EventCursor::new(evidence.stream_id, Sequence::new(evidence.query_sequence));
    if bytes.len() != size
        || !expected
            .iter()
            .all(|(key, value)| receipt.get(*key) == Some(value))
        || receipt.pointer("/validation_basis/scope_ref") != Some(&json!(project))
        || receipt.pointer("/validation_basis/scope_revision")
            != Some(&json!(evidence.scope_revision))
        || receipt.pointer("/validation_basis/intent_revision")
            != Some(&json!(evidence.intent_revision))
        || receipt.pointer("/validation_basis/event_cursor") != Some(&json!(query_cursor))
    {
        return Err(hidden_receipt());
    }
    Ok((bytes, receipt))
}

fn hidden_receipt() -> StoreError {
    StoreError::NotFound("Reçu de découverte introuvable ou hors portée".to_owned())
}

fn invalid_block_range() -> StoreError {
    StoreError::InvalidArgument {
        reason: None,
        message: "Plage de lecture de l'artefact invalide".to_owned(),
    }
}

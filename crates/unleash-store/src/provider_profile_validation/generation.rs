//! Projection du fait natif d'une génération déjà engagée par le writer (REQ-MODEL-015) :
//! placement managé ou distant approuvé.

use super::{LocalValidationStatus, ProviderValidationSummary};
use crate::StoreError;
use crate::provider_probe_generation::dispatch::{
    MANAGED_GENERATION_ADAPTER, ManagedGenerationObservation, remote_adapters,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::Value;
use unleash_domain::{ProjectId, ProviderProbeId, Sha256Digest};
use unleash_protocol::{ProviderTestPhase, canonical_sha256};

struct GenerationEvidence {
    probe_id: String,
    action_id: String,
    dispatch_id: String,
    payload_json: Option<String>,
    payload_hash: Option<String>,
}

#[derive(Deserialize)]
struct ObservationPayload {
    managed_generation_observation: ManagedGenerationObservation,
    output_digest: Sha256Digest,
}

pub(super) fn read_projection(
    conn: &Connection,
    profile_ref: &str,
    project: Option<ProjectId>,
) -> Result<Option<ProviderValidationSummary>, StoreError> {
    // Le choix du probe précède la vérification du succès. Un probe plus récent
    // sans fait natif ne révèle aucune réussite antérieure.
    // REQ-MODEL-015 : le dispatch porte l'adaptateur de son transport, managé ou distant.
    let [responses, messages] = remote_adapters();
    conn.query_row(
        "WITH latest_probe AS (
             SELECT p.probe_id,p.command_receipt_id FROM provider_probes p
             JOIN command_receipts r ON r.receipt_id=p.command_receipt_id
             WHERE p.profile_version_ref=?1 AND p.phase='generation_probe'
             ORDER BY r.last_event_seq DESC,p.probe_id DESC LIMIT 1
         )
         SELECT p.probe_id,d.action_id,d.dispatch_id,e.payload_json,e.payload_hash
         FROM latest_probe p
         JOIN provider_probe_contexts c ON c.probe_id=p.probe_id
             AND c.receipt_id=p.command_receipt_id AND c.profile_version_ref=?1
             AND c.project_id IS ?2
         JOIN broker_dispatches b ON b.action_id=c.action_id
         JOIN action_dispatches d ON d.dispatch_id=b.dispatch_id AND d.action_id=b.action_id
         LEFT JOIN broker_phase_records r ON r.action_id=b.action_id
             AND r.evaluation_id=b.evaluation_id AND r.phase_key='observation:1'
         LEFT JOIN events e ON e.event_id=r.event_id AND e.sequence=r.event_sequence
             AND e.aggregate_type='action' AND e.aggregate_id=b.action_id
             AND e.project_id IS c.project_id AND e.event_type='ActionObserved'
             AND e.payload_state='full'
         WHERE d.adapter_id IN (?3,?4,?5) AND d.transport_state='observed_success'",
        params![
            profile_ref,
            project.map(|id| id.to_string()),
            MANAGED_GENERATION_ADAPTER,
            responses,
            messages
        ],
        |row| {
            Ok(GenerationEvidence {
                probe_id: row.get(0)?,
                action_id: row.get(1)?,
                dispatch_id: row.get(2)?,
                payload_json: row.get(3)?,
                payload_hash: row.get(4)?,
            })
        },
    )
    .optional()?
    .map(GenerationEvidence::into_summary)
    .transpose()
}

impl GenerationEvidence {
    fn into_summary(self) -> Result<ProviderValidationSummary, StoreError> {
        let (payload, hash) = self
            .payload_json
            .zip(self.payload_hash)
            .ok_or_else(unavailable)?;
        let event: Value = serde_json::from_str(&payload).map_err(|_| unavailable())?;
        let digest = canonical_sha256(&event).map_err(|_| unavailable())?;
        if digest.as_prefixed_str() != hash {
            return Err(unavailable());
        }
        let payload: ObservationPayload =
            serde_json::from_value(event).map_err(|_| unavailable())?;
        let native = payload.managed_generation_observation;
        if native.schema_version != 1
            || native.action_id.to_string() != self.action_id
            || native.dispatch_id.to_string() != self.dispatch_id
            || native.outcome_digest != payload.output_digest
        {
            return Err(unavailable());
        }
        let probe_id: ProviderProbeId = self.probe_id.parse().map_err(|_| unavailable())?;
        Ok(ProviderValidationSummary {
            phase: ProviderTestPhase::GenerationProbe,
            probe_id,
            // Référence déterministe portée par le reçu de préparation de ce probe.
            result_ref: format!("provider-probe:{probe_id}"),
            observed_at_ms: native.observed_at_ms,
            status: LocalValidationStatus::GenerationObserved,
            inventory: None,
        })
    }
}

fn unavailable() -> StoreError {
    StoreError::EvidenceUnavailable("preuve du dernier probe de génération indisponible".to_owned())
}

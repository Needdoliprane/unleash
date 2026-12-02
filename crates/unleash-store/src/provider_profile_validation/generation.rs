//! Projection du fait natif d'une génération déjà engagée par le writer (REQ-MODEL-015) :
//! placement managé ou distant approuvé.

use super::{LocalValidationStatus, ProviderGenerationOutcomeView, ProviderValidationSummary};
use crate::StoreError;
use crate::provider_probe_generation::dispatch::{
    MANAGED_GENERATION_ADAPTER, ManagedGenerationObservation, remote_adapters,
};
use crate::provider_probes::ProviderProbeContext;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::Value;
use unleash_domain::{ProjectId, ProviderProbeId, Sha256Digest};
use unleash_protocol::provider_probe::ProbeTerminalKind;
use unleash_protocol::{ProviderTestPhase, canonical_sha256};

struct GenerationEvidence {
    probe_id: String,
    action_id: String,
    dispatch_id: String,
    context_json: String,
    payload_json: Option<String>,
    payload_hash: Option<String>,
}

#[derive(Deserialize)]
struct ObservationPayload {
    managed_generation_observation: Value,
    output_digest: Sha256Digest,
    #[serde(default)]
    terminal_kind: Option<ProbeTerminalKind>,
    #[serde(default)]
    reported_model: Option<String>,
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
         SELECT p.probe_id,d.action_id,d.dispatch_id,c.context_json,e.payload_json,e.payload_hash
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
                context_json: row.get(3)?,
                payload_json: row.get(4)?,
                payload_hash: row.get(5)?,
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
        let context: ProviderProbeContext =
            serde_json::from_str(&self.context_json).map_err(|_| unavailable())?;
        let event: Value = serde_json::from_str(&payload).map_err(|_| unavailable())?;
        let digest = canonical_sha256(&event).map_err(|_| unavailable())?;
        if digest.as_prefixed_str() != hash {
            return Err(unavailable());
        }
        let payload: ObservationPayload =
            serde_json::from_value(event).map_err(|_| unavailable())?;
        let mut native_value = payload.managed_generation_observation;
        let terminal_kind = payload.terminal_kind.or_else(|| {
            native_value
                .get("terminal_kind")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
        });
        let reported_model = payload.reported_model.or_else(|| {
            native_value
                .get("reported_model")
                .and_then(Value::as_str)
                .map(str::to_owned)
        });
        if let Some(obj) = native_value.as_object_mut() {
            // Maintenir la compatibilité stricte de désérialisation avec `ManagedGenerationObservation`.
            obj.remove("terminal_kind");
            obj.remove("reported_model");
        }
        let native: ManagedGenerationObservation =
            serde_json::from_value(native_value).map_err(|_| unavailable())?;
        if native.schema_version != 1
            || native.action_id.to_string() != self.action_id
            || native.dispatch_id.to_string() != self.dispatch_id
            || native.outcome_digest != payload.output_digest
        {
            return Err(unavailable());
        }
        let requested_model = context.preparation.resolved_model_id;
        let model_divergence = reported_model
            .as_deref()
            .map(|reported| reported != requested_model);
        let probe_id: ProviderProbeId = self.probe_id.parse().map_err(|_| unavailable())?;
        Ok(ProviderValidationSummary {
            phase: ProviderTestPhase::GenerationProbe,
            probe_id,
            // Référence déterministe portée par le reçu de préparation de ce probe.
            result_ref: format!("provider-probe:{probe_id}"),
            observed_at_ms: native.observed_at_ms,
            status: LocalValidationStatus::GenerationObserved,
            inventory: None,
            generation: Some(ProviderGenerationOutcomeView {
                terminal_kind,
                requested_model,
                reported_model,
                model_divergence,
                usage: native.usage,
            }),
        })
    }
}

fn unavailable() -> StoreError {
    StoreError::EvidenceUnavailable("preuve du dernier probe de génération indisponible".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider_probes::{
        ProbeGenerationLimits, ProbeProfileSnapshot, ProviderProbePreparation,
    };
    use serde_json::json;
    use unleash_domain::{
        ActionId, ActorId, AuthorityGeneration, DaemonEpoch, DataLocality, DispatchId, ManifestId,
        MicrosAmount, ModelCallId, ModelPolicy, ReceiptId, Revision, TimestampMs,
    };

    #[test]
    fn t_f012_r04_generation_projection_distinguishes_terminal_kinds_and_model_divergence() {
        let probe_id = ProviderProbeId::from_u128(0xf012_4001);
        let action_id = ActionId::from_u128(0xf012_4002);
        let dispatch_id = DispatchId::from_u128(0xf012_4003);
        let request_digest = Sha256Digest::from_bytes(b"request");
        let response_digest = Sha256Digest::from_bytes(b"response");
        let outcome_digest = Sha256Digest::from_bytes(b"outcome");
        let context = ProviderProbeContext {
            schema_version: 3,
            probe_id,
            command_receipt_id: ReceiptId::from_u128(0xf012_4004),
            actor_id: ActorId::new("user:test").unwrap(),
            principal_id: ActorId::new("profile-user").unwrap(),
            project_id: None,
            authority_generation: AuthorityGeneration::from_u128(0xf012_4007),
            daemon_epoch: DaemonEpoch::INITIAL,
            action_id,
            model_call_id: ModelCallId::from_u128(0xf012_4005),
            manifest_id: ManifestId::from_u128(0xf012_4006),
            preparation: ProviderProbePreparation {
                requested_profile_id: "00000000-0000-0000-0000-000000000001".to_owned(),
                requested_profile_version: 1,
                profile_version_ref: "profile@1".to_owned(),
                resolved_model_id: "requested-model".to_owned(),
                capability_set: vec!["text".to_owned()],
                capability_snapshot_hash: Sha256Digest::from_bytes(b"caps"),
                fixture_id: "f012.synthetic_text.v1".to_owned(),
                fixture_digest: Sha256Digest::from_bytes(b"fixture"),
                payload_manifest_hash: Sha256Digest::from_bytes(b"payload"),
                model_policy_hash: Sha256Digest::from_bytes(b"mp"),
                data_policy_hash: Sha256Digest::from_bytes(b"dp"),
                model_policy: ModelPolicy::AllowedBounded,
                locality: DataLocality::ApprovedRemote,
                mandate_ref: "mandate".to_owned(),
                source_run_id: None,
                secret_refs: vec![],
                limits: ProbeGenerationLimits {
                    timeout_ms: 1000,
                    max_calls: 1,
                    max_output_tokens: 32,
                    max_cost_usd_micros: MicrosAmount::new(100),
                },
            },
            profile: ProbeProfileSnapshot {
                profile_version_ref: "profile@1".to_owned(),
                provider_id: "openai".to_owned(),
                declared_locality: DataLocality::ApprovedRemote,
                pricing_version: "p1".to_owned(),
                price_valid_until_ms: None,
            },
            ollama_endpoint: None,
            remote_endpoint: None,
            scope_revision: Revision::INITIAL,
            policy_revision: Revision::INITIAL,
            security_policy_digest: Sha256Digest::from_bytes(b"sec"),
            deadline: TimestampMs::new(10_000),
            context_mode: "explicit_unleash_history".to_owned(),
        };
        let context_json = serde_json::to_string(&context).unwrap();

        for (kind, reported, expected_divergence) in [
            (
                ProbeTerminalKind::Complete,
                Some("requested-model"),
                Some(false),
            ),
            (
                ProbeTerminalKind::Refusal,
                Some("requested-model"),
                Some(false),
            ),
            (ProbeTerminalKind::Truncated, None, None),
            (
                ProbeTerminalKind::InvalidContract,
                Some("actual-snapshot-v2"),
                Some(true),
            ),
        ] {
            let native = ManagedGenerationObservation {
                schema_version: 1,
                action_id,
                dispatch_id,
                request_digest,
                response_digest,
                outcome_digest,
                usage: None,
                observed_at_ms: TimestampMs::new(5_000),
            };
            let event = json!({
                "output_digest": outcome_digest,
                "managed_generation_observation": native,
                "terminal_kind": kind,
                "reported_model": reported,
            });
            let payload_hash = canonical_sha256(&event).unwrap().to_string();
            let summary = GenerationEvidence {
                probe_id: probe_id.to_string(),
                action_id: action_id.to_string(),
                dispatch_id: dispatch_id.to_string(),
                context_json: context_json.clone(),
                payload_json: Some(serde_json::to_string(&event).unwrap()),
                payload_hash: Some(payload_hash),
            }
            .into_summary()
            .unwrap();
            assert_eq!(summary.status, LocalValidationStatus::GenerationObserved);
            let generation = summary.generation.unwrap();
            assert_eq!(generation.terminal_kind, Some(kind));
            assert_eq!(generation.requested_model, "requested-model");
            assert_eq!(generation.reported_model.as_deref(), reported);
            assert_eq!(generation.model_divergence, expected_divergence);
        }
    }
}

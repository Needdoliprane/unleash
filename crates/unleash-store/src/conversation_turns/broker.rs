// SPDX-License-Identifier: Apache-2.0
//! Narrow broker producer for admitted text-only conversation invocations.
use super::{invalid, read_context};
use crate::{BrokerCause, BrokerIntent, DaemonStateRow, StoreError};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use unleash_domain::{ActionOrigin, TimestampMs};
#[expect(
    clippy::too_many_lines,
    reason = "Validate one closed model intent against its pinned context and live execution lease"
)]
pub(crate) fn validate_intent(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    intent: &BrokerIntent,
) -> Result<Option<String>, StoreError> {
    let ActionOrigin::Invocation {
        invocation_id,
        attempt_id,
    } = intent.origin
    else {
        return Ok(None);
    };
    let row:Option<(String,String,Option<String>)>=tx.query_row("SELECT turn_id,command_receipt_id,transport_digest FROM conversation_turns WHERE invocation_id=?1 AND action_id=?2",params![invocation_id.to_string(),intent.action_id.to_string()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
    let Some((turn, receipt, native)) = row else {
        return Err(invalid("unqualified_invocation_broker_producer"));
    };
    let context = read_context(tx, turn.parse().map_err(|_| invalid("invalid_turn"))?)?;
    super::admission::check_live(tx, &context, now)?;
    if native.as_deref() != Some(intent.payload_digest.to_string().as_str())
        || intent.principal_id != context.principal_id
        || intent.project_id != context.project_id
        || intent.scope_revision.as_u64() != context.scope_revision
        || intent.policy_revision.as_u64() != context.policy_revision
        || intent.action_deadline != context.deadline_ms
        || !matches!(intent.cause,BrokerCause::CommandReceipt{receipt_id} if receipt_id.to_string()==receipt)
        || intent.manifest.get("provenance") != Some(&json!({"origin":"engine_internal"}))
        || intent.manifest.get("effects_class") != Some(&json!("model_dispatch"))
    {
        return Err(invalid("conversation_intent_authority_mismatch"));
    }
    let expected_subject = json!({"kind":"invocation","principal_id":context.principal_id,"cause_ref":format!("receipt:{receipt}"),
 "invocation_id":invocation_id,"attempt_id":attempt_id,"replay_worker_id":null,"agent_id":context.agent_id,"mission_id":null,"role_version":null});
    if intent.manifest.get("subject") != Some(&expected_subject) {
        return Err(invalid("conversation_intent_subject_mismatch"));
    }
    let local = context.profile.payload.locality() == unleash_domain::DataLocality::LocalOnly;
    if local {
        let proof: Option<String> = tx.query_row(
            "SELECT local_attestation_json FROM conversation_turns WHERE turn_id=?1",
            [turn],
            |r| r.get(0),
        )?;
        let proof = proof.ok_or_else(|| invalid("inference_locality_unknown"))?;
        let proof: Value = serde_json::from_str(&proof)?;
        if proof.get("profile_digest") != Some(&json!(context.profile_digest))
            || proof.get("model_id") != Some(&json!(context.profile.payload.model()))
            || proof
                .get("observed_at_ms")
                .and_then(Value::as_i64)
                .is_none_or(|at| at > now.as_i64() || now.as_i64().saturating_sub(at) > 60_000)
        {
            return Err(invalid("inference_locality_unknown"));
        }
    }
    let verb = if local {
        "model.ollama.chat"
    } else {
        "model.conversation.remote"
    };
    if intent.manifest.get("verb").and_then(Value::as_str) != Some(verb) {
        return Err(invalid("conversation_text_only_verb"));
    }
    if local
        && (context.profile.payload.provider_kind() != unleash_protocol::ProviderKind::Ollama
            || context.profile.payload.dialect().kind
                != unleash_protocol::ProviderDialectKind::OllamaChat)
    {
        return Err(invalid("local_profile_not_attestable"));
    }
    if !local && context.profile.payload.locality() != unleash_domain::DataLocality::ApprovedRemote
    {
        return Err(invalid("conversation_locality_unqualified"));
    }
    let destination = context
        .profile
        .payload
        .endpoint_destination()
        .map_err(|_| invalid("invalid_profile_endpoint"))?;
    if !local && destination.scheme() != "https" {
        return Err(invalid("conversation_remote_requires_https"));
    }
    if !local
        && let Ok(ip) = destination
            .host()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
        && unleash_protocol::is_forbidden_remote_ip(ip)
    {
        return Err(invalid("conversation_remote_forbidden_ip"));
    }
    let provider = if local {
        "ollama"
    } else {
        match context.profile.payload.dialect().kind {
            unleash_protocol::ProviderDialectKind::OpenaiResponses => "openai",
            unleash_protocol::ProviderDialectKind::AnthropicMessages => "anthropic",
            unleash_protocol::ProviderDialectKind::OpenaiChatCompletions => "openai-compatible",
            unleash_protocol::ProviderDialectKind::GoogleGeminiNative => "google_gemini",
            _ => return Err(invalid("conversation_dialect_unsupported")),
        }
    };
    let resources = intent
        .manifest
        .get("resource_refs")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("conversation_resources_missing"))?;
    let [model_resource, network_resource] = resources.as_slice() else {
        return Err(invalid("conversation_model_target_mismatch"));
    };
    if model_resource
        != &json!({"kind":"model_target","value":{"provider":provider,"model_id":context.profile.payload.model(),"locality":context.profile.payload.locality()}})
    {
        return Err(invalid("conversation_model_target_mismatch"));
    }
    let network = network_resource
        .get("value")
        .ok_or_else(|| invalid("conversation_endpoint_missing"))?;
    if network_resource.get("kind") != Some(&json!("network_endpoint"))
        || network.get("host") != Some(&json!(destination.host()))
        || network.get("port") != Some(&json!(destination.port()))
        || network.as_object().is_none_or(|o| o.len() != 3)
        || network
            .get("is_private_or_loopback")
            .and_then(Value::as_bool)
            .is_none()
        || local && network.get("is_private_or_loopback") != Some(&json!(true))
    {
        return Err(invalid("conversation_network_target_mismatch"));
    }
    let secrets = match context.profile.payload.auth() {
        unleash_protocol::ProviderAuthentication::None => json!([]),
        unleash_protocol::ProviderAuthentication::SecretRef { secret_ref }
        | unleash_protocol::ProviderAuthentication::CustomHeader { secret_ref, .. } => {
            json!([secret_ref])
        }
        _ => return Err(invalid("conversation_auth_unsupported")),
    };
    if intent.manifest.get("secret_refs") != Some(&secrets) {
        return Err(invalid("conversation_secret_binding_mismatch"));
    }
    crate::provider_profiles::verify_secret(tx, &context.profile)?;
    let lease:Option<String>=tx.query_row("SELECT l.lease_id FROM resource_leases l JOIN resource_fences f USING(authority_generation,resource_kind,resource_key)
 JOIN actions a ON a.resource_lease_id=l.lease_id JOIN invocation_attempts t ON t.attempt_id=a.attempt_id
 WHERE a.action_id=?1 AND a.origin_kind='invocation' AND a.invocation_id=?2 AND t.attempt_id=?3
 AND l.resource_kind='execution' AND l.owner_type='agent_invocation' AND l.owner_id=?2
 AND l.state='held' AND l.expires_at_ms>?4 AND l.authority_generation=?5 AND l.daemon_epoch=?6
 AND l.boot_identity=?7 AND l.fence=?8 AND f.last_fence=l.fence
 AND t.state IN ('admitted','running') AND t.authority_generation=l.authority_generation AND t.daemon_epoch=l.daemon_epoch AND t.fence=l.fence
 AND EXISTS(SELECT 1 FROM capacity_reservations c JOIN execution_reservation_owners o USING(reservation_id)
 WHERE c.owner_type='agent_invocation' AND c.owner_id=?2 AND o.attempt_id=?3 AND c.state='held')",
 params![context.action_id.to_string(),invocation_id.to_string(),attempt_id.to_string(),now.as_i64(),daemon.authority_generation.to_string(),
 i64::try_from(daemon.daemon_epoch.as_u64()).map_err(|_|invalid("invalid_epoch"))?,daemon.boot_identity,
 i64::try_from(intent.lineage_fence.fence.as_u64()).map_err(|_|invalid("invalid_fence"))?],|r|r.get(0)).optional()?;
    lease
        .map(Some)
        .ok_or_else(|| invalid("conversation_execution_lease_missing"))
}

// SPDX-License-Identifier: Apache-2.0
//! Source-role authority is pinned by relationship; unrelated named policies are never consulted.
use super::invalid;
use crate::{
    ModelPolicyLimits, StoreConfig, StoreError, provider_profiles::ConfiguredProviderProfile,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unleash_domain::{AgentId, ProjectId, Sha256Digest};
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SourcePolicy {
    pub(crate) agent_id: AgentId,
    pub(crate) bundle_hash: Sha256Digest,
    pub(crate) document: Value,
    pub(crate) limits: ModelPolicyLimits,
}
pub(super) fn resolve(
    conn: &Connection,
    config: &StoreConfig,
    req: &crate::conversations::SendHumanMessageRequest,
    profile: &ConfiguredProviderProfile,
) -> Result<Option<SourcePolicy>, StoreError> {
    let agent = if req.subject_kind == crate::conversations::ConversationSubjectKind::Agent {
        Some(
            req.subject_id
                .parse::<AgentId>()
                .map_err(|_| invalid("source_agent_invalid"))?,
        )
    } else if let Some(mission) = req.mission_id {
        let id: Option<String> = conn.query_row(
            "SELECT leader_agent_id FROM missions WHERE mission_id=?1",
            [mission.to_string()],
            |r| r.get(0),
        )?;
        id.map(|id| id.parse()).transpose()?
    } else {
        None
    };
    let Some(agent) = agent else {
        return Ok(None);
    };
    let hash:Option<String>=conn.query_row("SELECT effective_bundle_hash FROM invocations WHERE agent_id=?1 ORDER BY created_at_ms DESC,rowid DESC LIMIT 1",[agent.to_string()],|r|r.get(0)).optional()?;
    let binding =
        crate::agent_role_projection::read_agent_role_binding(conn, agent, req.project_id)?;
    let (hash, document) = if binding.is_some() {
        let mut document = crate::role_model_policy::resolve_conversation_role_source(
            conn,
            config,
            agent,
            req.project_id,
            profile,
        )?;
        if let Some(bundle) = hash {
            let object: String = conn.query_row(
                "SELECT content_object_hash FROM effective_bundles WHERE bundle_hash=?1",
                [bundle],
                |r| r.get(0),
            )?;
            let retained = crate::task_assignment::read_document(conn, config, object.parse()?)?;
            // A mechanical notification's context manifest carries no model authority.
            // Retain genuine constraints only when they belong to the same pinned policy.
            if retained.get("role_model_policy") == document.get("role_model_policy")
                && retained.get("role_model_policy").is_some()
            {
                let prior: ModelPolicyLimits = serde_json::from_value(
                    retained
                        .get("limits")
                        .cloned()
                        .ok_or_else(|| invalid("source_model_limits_unavailable"))?,
                )?;
                let role: ModelPolicyLimits = serde_json::from_value(
                    document
                        .get("limits")
                        .cloned()
                        .ok_or_else(|| invalid("source_model_limits_unavailable"))?,
                )?;
                let limits = ModelPolicyLimits {
                    max_llm_calls: role.max_llm_calls.min(prior.max_llm_calls),
                    max_output_tokens: role.max_output_tokens.min(prior.max_output_tokens),
                    max_cost_microusd: role.max_cost_microusd.min(prior.max_cost_microusd),
                    max_duration_seconds: role.max_duration_seconds.min(prior.max_duration_seconds),
                };
                document
                    .as_object_mut()
                    .ok_or_else(|| invalid("source_role_snapshot_invalid"))?
                    .insert("limits".into(), serde_json::to_value(limits)?);
                document
                    .as_object_mut()
                    .ok_or_else(|| invalid("source_role_snapshot_invalid"))?
                    .insert("source_invocation_object_hash".into(), json!(object));
            }
        }
        (unleash_protocol::canonical_sha256(&document)?, document)
    } else {
        // A missing/revoked retained role cannot fall back to an older invocation's policy.
        let retained_role:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM object_references WHERE owner_kind='agent' AND owner_id=?1 AND source_field='bootstrap_role') OR EXISTS(SELECT 1 FROM mission_assignments WHERE agent_id=?1 AND state='active')",[agent.to_string()],|r|r.get(0))?;
        if retained_role {
            return Err(invalid("source_role_authority_unavailable"));
        }
        let hash = hash.ok_or_else(|| invalid("source_model_authority_unavailable"))?;
        let object: String = conn.query_row(
            "SELECT content_object_hash FROM effective_bundles WHERE bundle_hash=?1",
            [hash],
            |r| r.get(0),
        )?;
        let document = crate::task_assignment::read_document(conn, config, object.parse()?)?;
        (unleash_protocol::canonical_sha256(&document)?, document)
    };
    let limits: ModelPolicyLimits = serde_json::from_value(
        document
            .get("limits")
            .cloned()
            .ok_or_else(|| invalid("source_model_limits_unavailable"))?,
    )?;
    let source = SourcePolicy {
        agent_id: agent,
        bundle_hash: hash,
        document,
        limits,
    };
    validate(conn, &source, req.project_id, profile)?;
    Ok(Some(source))
}
pub(super) fn validate(
    conn: &Connection,
    source: &SourcePolicy,
    project: Option<ProjectId>,
    profile: &ConfiguredProviderProfile,
) -> Result<(), StoreError> {
    if unleash_protocol::canonical_sha256(&source.document)? != source.bundle_hash {
        return Err(invalid("source_bundle_digest_mismatch"));
    }
    let live:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM agents WHERE agent_id=?1 AND project_id IS ?2 AND state IN ('eligible','active','dormant'))",params![source.agent_id.to_string(),project.map(|p|p.to_string())],|r|r.get(0))?;
    if !live {
        return Err(invalid("source_agent_unavailable"));
    }
    if source.document.get("kind").and_then(Value::as_str) == Some("conversation_role_source") {
        let binding =
            crate::agent_role_projection::read_agent_role_binding(conn, source.agent_id, project)?
                .ok_or_else(|| invalid("source_role_authority_unavailable"))?;
        if source.document.get("role_version_id") != Some(&json!(binding.registry_version_id))
            || source.document.get("role_content_hash") != Some(&json!(binding.content_hash))
        {
            return Err(invalid("source_role_authority_changed"));
        }
    }
    if !crate::role_model_policy::QueuedRolePolicies::default().retained_bundle_is_active(
        conn,
        &source.document,
        project,
    )? {
        return Err(invalid("source_model_policy_revoked"));
    }
    let allowed = source
        .document
        .pointer("/role_model_policy/allowed_profiles")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("source_model_authority_unavailable"))?;
    let exact = json!({"profile_id":profile.configuration.profile_id,"profile_version":profile.configuration.profile_version,"digest":profile.configuration_digest});
    if !allowed.contains(&exact) {
        return Err(StoreError::CapabilityDenied {
            reason: unleash_protocol::ReasonCode::ModelConfigurationConflict,
            message: "Le rôle source ne permet pas ce profil de modèle.".into(),
        });
    }
    if source.limits.max_llm_calls == 0 || source.limits.max_output_tokens == 0 {
        return Err(StoreError::CapabilityDenied {
            reason: unleash_protocol::ReasonCode::ModelCallsForbidden,
            message: "La source interdit les appels de modèle.".into(),
        });
    }
    Ok(())
}

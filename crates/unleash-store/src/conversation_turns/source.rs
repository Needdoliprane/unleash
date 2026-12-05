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
    let (hash, document) = if let Some(hash) = hash {
        let hash = hash.parse::<Sha256Digest>()?;
        (
            hash,
            crate::task_assignment::read_document(conn, config, hash)?,
        )
    } else {
        let document = crate::role_model_policy::resolve_conversation_role_source(
            conn,
            config,
            agent,
            req.project_id,
            profile,
        )?;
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

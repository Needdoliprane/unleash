// SPDX-License-Identifier: Apache-2.0
//! Resolve and retain model authority for a workflow task assignment (REQ-MODEL-002).

use std::collections::{HashMap, hash_map::Entry};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unleash_domain::{AgentId, AuthorityGeneration, ProjectId, Revision, Sha256Digest};
use unleash_protocol::dto::{RoleModelPolicyProjection, RoleModelPolicyRef};
use unleash_protocol::{CommandEnvelope, MAX_WIRE_REVISION, ReasonCode, canonical_sha256};
use uuid::Uuid;

use crate::{
    CallerAuthority, DaemonStateRow, InitialContextPlan, ModelPolicyId, ModelPolicyLimits,
    ModelPolicyVersion, SettingsScopeKind, StoreConfig, StoreError,
    agent_from_task::resolve_assigned_primary_skill,
    model_policy_versions::{ActivePolicyVersions, read_active_versions, resolve_active_version},
    model_selection_bindings::{
        PreferredProfileRef, require_profile, resolve_primary_skill_preference,
    },
    provider_profiles::ConfiguredProviderProfile,
    task_assignment::read_document,
    task_bundle::AssignmentRevision,
    workflow_activation::verify_task_node,
    workflow_run_plan::{definition_model_policy, require_agent_task_allowed},
};

/// Check the workflow mode on the immutable definition retained by the run.
pub(crate) fn require_definition_allows_agent(
    conn: &Connection,
    config: &StoreConfig,
    definition_hash: Sha256Digest,
    node: &str,
) -> Result<(), StoreError> {
    read_agent_task_definition(conn, config, definition_hash, node).map(drop)
}

/// Read the engaged definition and enforce its agent task mode.
pub(crate) fn read_agent_task_definition(
    conn: &Connection,
    config: &StoreConfig,
    definition_hash: Sha256Digest,
    node: &str,
) -> Result<Value, StoreError> {
    let definition = read_document(conn, config, definition_hash)?;
    require_agent_task_allowed(definition_model_policy(&definition)?, node)?;
    Ok(definition)
}

/// Resolve the guard from a task whose owner and revision have already been checked.
pub(crate) fn require_task_allows_agent(
    conn: &Connection,
    config: &StoreConfig,
    task_id: Uuid,
) -> Result<(), StoreError> {
    let (definition_hash, node): (String, String) = conn.query_row(
        "SELECT w.content_hash,s.definition_node_id
           FROM tasks t
           JOIN step_instances s ON s.step_id=t.step_id AND s.run_id=t.run_id
           JOIN workflow_runs r ON r.run_id=t.run_id AND r.mission_id=t.mission_id
           JOIN workflow_versions w ON w.workflow_version_id=r.workflow_version_id
          WHERE t.task_id=?1",
        [task_id.to_string()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    require_definition_allows_agent(conn, config, definition_hash.parse()?, &node)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyRef {
    id: ModelPolicyId,
    version: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RolePolicy {
    policy_ref: PolicyRef,
    required_capabilities: Vec<String>,
    fallback_allowed: bool,
}

fn declared_role_policy(document: &Value) -> Result<Option<RolePolicy>, StoreError> {
    let canonical = document
        .get("instructions_markdown")
        .and_then(Value::as_str)
        .map(unleash_protocol::parse_json_value_strict)
        .transpose()
        .map_err(|_| conflict("source role canonical document is unavailable"))?;
    let outer = document.get("model_policy");
    let inner = canonical
        .as_ref()
        .and_then(|value| value.get("model_policy"));
    if outer.is_some() && inner.is_some() && outer != inner {
        return Err(conflict("source role model policies are ambiguous"));
    }
    inner
        .or(outer)
        .map(|raw| {
            serde_json::from_value(raw.clone())
                .map_err(|_| conflict("source role model policy is invalid"))
        })
        .transpose()
}

/// Project the pinned declaration from the verified role, without resolving settings or routing.
pub(crate) fn project_declared_role_policy(document: &Value) -> Option<RoleModelPolicyProjection> {
    let policy = declared_role_policy(document).ok().flatten()?;
    let version = policy.policy_ref.version;
    (1..=MAX_WIRE_REVISION)
        .contains(&version)
        .then(|| RoleModelPolicyProjection {
            policy_ref: RoleModelPolicyRef {
                id: policy.policy_ref.id.as_str().to_owned(),
                version,
            },
            required_capabilities: policy.required_capabilities,
            fallback_allowed: policy.fallback_allowed,
        })
}

pub(crate) struct PinnedRolePolicy {
    scope: SettingsScopeKind,
    scope_id: String,
    rule: RolePolicy,
    published: ModelPolicyVersion,
}

pub(crate) struct ModelConstraints {
    limits: ModelPolicyLimits,
    fallbacks: Vec<PreferredProfileRef>,
}

#[derive(Serialize)]
struct PolicySnapshot<'a> {
    scope_kind: &'a str,
    scope_id: &'a str,
    #[serde(flatten)]
    version: &'a ModelPolicyVersion,
}

#[derive(Deserialize)]
struct BundlePolicyRef {
    scope_kind: SettingsScopeKind,
    scope_id: String,
    policy_id: ModelPolicyId,
    version: u64,
}

/// Allow each admission snapshot to read and verify a settings scope once.
#[derive(Default)]
pub(crate) struct QueuedRolePolicies {
    scopes: HashMap<(&'static str, String), ActivePolicyVersions>,
}

impl QueuedRolePolicies {
    /// Recheck the authority retained in a queued invocation's immutable bundle.
    pub(crate) fn allows_admission(
        &mut self,
        conn: &Connection,
        config: &StoreConfig,
        bundle_hash: &str,
        project: Option<ProjectId>,
    ) -> Result<bool, StoreError> {
        let Ok(hash) = bundle_hash.parse::<Sha256Digest>() else {
            return Ok(false);
        };
        let bundle = match read_document(conn, config, hash) {
            Ok(bundle) => bundle,
            Err(
                error @ (StoreError::EvidenceUnavailable(_)
                | StoreError::NotFound(_)
                | StoreError::Io(_)
                | StoreError::Protocol(_)),
            ) => {
                tracing::warn!(bundle_hash = %hash, code = ?error.error_code(), "queued bundle unavailable");
                return Ok(false);
            }
            Err(error) => return Err(error),
        };
        self.retained_bundle_is_active(conn, &bundle, project)
    }

    pub(crate) fn retained_bundle_is_active(
        &mut self,
        conn: &Connection,
        bundle: &Value,
        project: Option<ProjectId>,
    ) -> Result<bool, StoreError> {
        let Some(raw) = bundle.get("role_model_policy") else {
            return Ok(false);
        };
        let Ok(reference) = serde_json::from_value::<BundlePolicyRef>(raw.clone()) else {
            return Ok(false);
        };
        let in_scope = match reference.scope_kind {
            SettingsScopeKind::User => reference.scope_id == "default",
            SettingsScopeKind::Project => {
                project.is_some_and(|project| reference.scope_id == project.to_string())
            }
            SettingsScopeKind::Repository | SettingsScopeKind::Workspace => false,
        };
        if !in_scope || !raw.is_object() {
            return Ok(false);
        }
        let scope_kind = reference.scope_kind.as_str();
        let key = (scope_kind, reference.scope_id.clone());
        let versions = match self.scopes.entry(key) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(read_active_versions(
                conn,
                (reference.scope_kind, &reference.scope_id),
            )?),
        };
        let Some(version) = versions.get(&(reference.policy_id, reference.version)) else {
            return Ok(false);
        };
        Ok(raw
            == &serde_json::to_value(PolicySnapshot {
                scope_kind,
                scope_id: &reference.scope_id,
                version,
            })?)
    }
}

impl PinnedRolePolicy {
    pub(crate) fn resolve(
        conn: &Connection,
        config: &StoreConfig,
        (role_version, assignment_id): (&str, Uuid),
        project: ProjectId,
    ) -> Result<Self, StoreError> {
        let (kind, owner, hash): (String, String, String) = conn
            .query_row(
                "SELECT v.scope_kind,v.scope_owner_key,v.content_hash
                   FROM registry_versions v
                  WHERE v.registry_version_id=?1 AND v.entry_kind='role'
                    AND v.publication_state IN ('published','deprecated')
                    AND EXISTS (SELECT 1 FROM object_references ref
                         WHERE ref.owner_kind='mission_assignment' AND ref.owner_id=?2
                           AND ref.source_field='role_version_id' AND ref.object_hash=v.content_hash
                           AND ref.state='live')
                    AND EXISTS (SELECT 1 FROM object_references ref
                         WHERE ref.owner_kind='registry_version' AND ref.owner_id=v.registry_version_id
                           AND ref.source_field='content_hash' AND ref.object_hash=v.content_hash
                           AND ref.state='live')",
                params![role_version, assignment_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?
            .ok_or_else(|| conflict("assigned role publication is unavailable"))?;
        let role_document = read_document(conn, config, hash.parse()?)?;
        let raw = role_document
            .get("model_policy")
            .ok_or_else(|| conflict("published role has no pinned model policy"))?;
        if !raw.get("policy_ref").is_some_and(Value::is_object) {
            return Err(conflict("invalid pinned role model policy"));
        }
        let rule: RolePolicy = serde_json::from_value(raw.clone())
            .map_err(|_| conflict("invalid pinned role model policy"))?;
        let (scope, scope_id) = match kind.as_str() {
            "global" if owner == "global" => (SettingsScopeKind::User, "default".to_owned()),
            "project" if owner == project.to_string() => (SettingsScopeKind::Project, owner),
            _ => return Err(conflict("role model policy is outside this settings scope")),
        };
        let published = resolve_active_version(
            conn,
            (scope, &scope_id),
            &rule.policy_ref.id,
            rule.policy_ref.version,
        )?;
        Ok(Self {
            scope,
            scope_id,
            rule,
            published,
        })
    }

    fn snapshot(&self) -> PolicySnapshot<'_> {
        PolicySnapshot {
            scope_kind: self.scope.as_str(),
            scope_id: &self.scope_id,
            version: &self.published,
        }
    }

    fn allows_profile(&self, profile: &ConfiguredProviderProfile) -> bool {
        self.published
            .allows_profile(&PreferredProfileRef::from_configured(profile))
            && self.rule.required_capabilities.iter().all(|capability| {
                self.published.allowed_capabilities().contains(capability)
                    && profile
                        .configuration
                        .payload
                        .declared_capabilities()
                        .contains(capability)
            })
    }

    pub(crate) fn constraints(
        &self,
        conn: &Connection,
        (authority, project): (AuthorityGeneration, ProjectId),
        profile: &ConfiguredProviderProfile,
        definition: &Value,
        node: (&str, u32),
    ) -> Result<ModelConstraints, StoreError> {
        if !self.allows_profile(profile) {
            return Err(conflict(
                "configured profile is incompatible with pinned role model policy",
            ));
        }
        let limits = task_limits(
            definition,
            node,
            self.published.limits(),
            profile.configuration.payload.limits().generation_timeout_ms,
        )?;
        let mut fallbacks = Vec::new();
        if self.rule.fallback_allowed {
            let primary_placement = profile.configuration.payload.effective_placement_class();
            for reference in self.published.fallback_profiles() {
                let profile_scope = (self.scope == SettingsScopeKind::Project).then_some(project);
                let fallback = require_profile(conn, authority, profile_scope, reference)?;
                if self.allows_profile(&fallback)
                    && primary_placement.allows_fallback_to(
                        fallback.configuration.payload.effective_placement_class(),
                    )
                {
                    fallbacks.push(reference.clone());
                }
            }
        }
        Ok(ModelConstraints { limits, fallbacks })
    }

    pub(crate) fn verify_bundle(
        &self,
        profile: &ConfiguredProviderProfile,
        bundle: &Value,
        constraints: &ModelConstraints,
    ) -> Result<(), StoreError> {
        let published = serde_json::to_value(self.snapshot())?;
        if !self.allows_profile(profile) || bundle.get("role_model_policy") != Some(&published) {
            return Err(conflict(
                "bundle does not retain the active pinned role model policy",
            ));
        }
        let effective = bundle
            .get("effective_model_policy")
            .ok_or_else(|| conflict("bundle is missing its effective model policy"))?;
        let limits = bundle
            .get("limits")
            .ok_or_else(|| conflict("bundle is missing its effective model limits"))?;
        let actual: ModelPolicyLimits = serde_json::from_value(limits.clone())
            .map_err(|_| conflict("invalid effective model limits"))?;
        let ceiling = constraints.limits;
        let preferred = serde_json::to_value(PreferredProfileRef::from_configured(profile))?;
        let required = serde_json::to_value(&self.rule.required_capabilities)?;
        if effective.get("limits") != Some(limits)
            || effective.get("role_model_policy") != Some(&published)
            || effective.get("preferred_profile_ref") != Some(&preferred)
            || effective.get("required_capabilities") != Some(&required)
            || bundle.get("allowed_model_policy_hash") != Some(&json!(canonical_sha256(effective)?))
            || !authorized_fallbacks(effective, &constraints.fallbacks)
            || actual.max_llm_calls > ceiling.max_llm_calls
            || actual.max_output_tokens > ceiling.max_output_tokens
            || actual.max_cost_microusd > ceiling.max_cost_microusd
            || !(1..=ceiling.max_duration_seconds).contains(&actual.max_duration_seconds)
        {
            return Err(conflict(
                "bundle model constraints differ from its pinned task and policy",
            ));
        }
        Ok(())
    }
}

fn authorized_fallbacks(effective: &Value, permitted: &[PreferredProfileRef]) -> bool {
    let Some(actual) = effective.get("fallback_profiles").and_then(Value::as_array) else {
        return false;
    };
    // A stricter bundle may omit fallbacks. A retained fallback keeps the policy order.
    let mut permitted = permitted.iter();
    actual.iter().all(|entry| {
        entry.is_object()
            && serde_json::from_value::<PreferredProfileRef>(entry.clone())
                .is_ok_and(|fallback| permitted.by_ref().any(|allowed| allowed == &fallback))
    })
}

struct ActivatedTask {
    mission: String,
    run: String,
    step: String,
    node: String,
    attempt: u32,
    workflow_version: String,
    definition_hash: String,
    contract: String,
    scope: String,
    scope_revision: i64,
    trigger: String,
    parent_context: Option<String>,
}

impl ActivatedTask {
    fn read(
        conn: &Connection,
        daemon: &DaemonStateRow,
        envelope: &CommandEnvelope,
        slot: &AssignmentRevision,
    ) -> Result<Self, StoreError> {
        conn.query_row(
            "SELECT t.mission_id,t.run_id,t.step_id,s.definition_node_id,s.step_attempt,
                    r.workflow_version_id,w.content_hash,t.contract_version_id,t.scope_id,
                    t.scope_revision,e.event_id,sess.head_manifest_id
               FROM tasks t
               JOIN workflow_runs r ON r.run_id=t.run_id AND r.mission_id=t.mission_id
               JOIN workflow_versions w ON w.workflow_version_id=r.workflow_version_id
               JOIN step_instances s ON s.step_id=t.step_id AND s.run_id=t.run_id
               JOIN sessions sess ON sess.session_id=?2
               JOIN events e ON e.stream_id=?3 AND e.project_id=?4
                   AND e.aggregate_type='workflow_run' AND e.aggregate_id=t.run_id
                   AND e.event_type='NodeActivated' AND e.payload_state='full'
                   AND json_extract(e.payload_json,'$.task_id')=t.task_id
                   AND json_extract(e.payload_json,'$.run_id')=t.run_id
                   AND json_extract(e.payload_json,'$.step_id')=t.step_id
                   AND json_extract(e.payload_json,'$.workflow_version_id')=r.workflow_version_id
                   AND json_extract(e.payload_json,'$.definition_hash')=w.content_hash
               JOIN command_receipts cr ON cr.receipt_id=e.causation_receipt_id
                   AND cr.aggregate_id=r.run_id AND cr.authority_generation=?5
                   AND cr.state='completed' AND cr.command_type IN ('StartRun','ActivateWorkflowTask')
              WHERE t.task_id=?1 AND r.state='running' AND s.state='ready'
              GROUP BY t.task_id HAVING COUNT(*)=1",
            params![
                envelope.aggregate_id.to_string(),
                slot.session,
                daemon.stream_id.to_string(),
                envelope.project_id.map(|project| project.to_string()),
                daemon.authority_generation.to_string(),
            ],
            |row| {
                Ok(Self {
                    mission: row.get(0)?,
                    run: row.get(1)?,
                    step: row.get(2)?,
                    node: row.get(3)?,
                    attempt: row.get(4)?,
                    workflow_version: row.get(5)?,
                    definition_hash: row.get(6)?,
                    contract: row.get(7)?,
                    scope: row.get(8)?,
                    scope_revision: row.get(9)?,
                    trigger: row.get(10)?,
                    parent_context: row.get(11)?,
                })
            },
        )
        .optional()?
        .ok_or_else(|| {
            StoreError::EvidenceUnavailable("ready task activation is unavailable".to_owned())
        })
    }

    fn context(
        &self,
        daemon: &DaemonStateRow,
        slot: &AssignmentRevision,
    ) -> Result<(InitialContextPlan, Value), StoreError> {
        let document = json!({
            "schema_version": 1,
            "session_id": slot.session,
            "base_session_revision": slot.session_revision,
            "parent_manifest_id": self.parent_context,
            "trigger_event_id": self.trigger,
            "entries": [],
        });
        // Retrying preparation for the same activation and session revision reuses its manifest.
        let key = format!(
            "initial_task_context/{}/{}/{}/{}",
            daemon.authority_generation,
            self.trigger,
            slot.session,
            slot.session_revision.as_u64()
        );
        let hash = Sha256Digest::from_bytes(key.as_bytes());
        let bytes = hash.as_raw_bytes().first_chunk().copied().ok_or_else(|| {
            StoreError::InvariantViolation("invalid context identity digest".to_owned())
        })?;
        let plan = InitialContextPlan {
            manifest_id: uuid::Builder::from_custom_bytes(bytes).into_uuid(),
            authority_generation: daemon.authority_generation,
            daemon_epoch: daemon.daemon_epoch,
        };
        Ok((plan, document))
    }
}

pub(crate) struct BundleMaterial {
    pub(crate) context_plan: InitialContextPlan,
    pub(crate) context: Value,
    pub(crate) trigger_event_id: Uuid,
    pub(crate) bundle: Value,
}

pub(crate) fn resolve_bundle_material(
    (conn, config): (&Connection, &StoreConfig),
    daemon: &DaemonStateRow,
    (envelope, caller, assignee): (&CommandEnvelope, &CallerAuthority, AgentId),
    slot: &AssignmentRevision,
) -> Result<BundleMaterial, StoreError> {
    let project = envelope
        .project_id
        .ok_or_else(|| conflict("task project is required for role model policy"))?;
    let policy = PinnedRolePolicy::resolve(conn, config, (&slot.role_version, slot.id), project)?;
    let task = ActivatedTask::read(conn, daemon, envelope, slot)?;
    let skill = resolve_assigned_primary_skill(
        conn,
        config,
        envelope,
        caller,
        project,
        (slot.id, &slot.role_version),
    )?;
    let (preference, profile) =
        resolve_primary_skill_preference(conn, daemon.authority_generation, project, skill)?
            .ok_or_else(|| conflict("no configured primary skill model preference"))?;
    let definition = read_document(conn, config, task.definition_hash.parse()?)?;
    let constraints = policy.constraints(
        conn,
        (daemon.authority_generation, project),
        &profile,
        &definition,
        (&task.node, task.attempt),
    )?;
    let limits = constraints.limits;
    let (context_plan, context) = task.context(daemon, slot)?;
    let scope_revision = u64::try_from(task.scope_revision)
        .map(Revision::new)
        .map_err(|_| {
            StoreError::InvariantViolation("invalid task or assignment revision".to_owned())
        })?;
    let effective_policy = json!({
        "preferred_profile_ref": PreferredProfileRef::from_configured(&profile),
        "required_capabilities": policy.rule.required_capabilities,
        "fallback_profiles": constraints.fallbacks,
        "limits": limits,
        "role_model_policy": policy.snapshot(),
    });
    let bundle = json!({
        "schema_version": 1,
        "agent_id": assignee,
        "session_id": slot.session,
        "mission_id": task.mission,
        "run_id": task.run,
        "step_id": task.step,
        "task_id": envelope.aggregate_id,
        "role_version_id": slot.role_version,
        "workflow_version_id": task.workflow_version,
        "contract_version_ids": [task.contract],
        "scope_id": task.scope,
        "scope_revision": scope_revision,
        "trigger_event_id": task.trigger,
        "requested_model_profile_version_id": profile.profile_version_ref,
        "requested_model_profile_digest": profile.configuration_digest,
        "initial_context_manifest_id": context_plan.manifest_id,
        "role_model_policy": policy.snapshot(),
        "model_selection_binding": preference,
        "allowed_model_policy_hash": canonical_sha256(&effective_policy)?,
        "effective_model_policy": effective_policy,
        "limits": limits,
    });
    Ok(BundleMaterial {
        context_plan,
        context,
        trigger_event_id: task.trigger.parse().map_err(|_| {
            StoreError::InvariantViolation("invalid retained task activation ID".to_owned())
        })?,
        bundle,
    })
}

fn task_limits(
    definition: &Value,
    (node, attempt): (&str, u32),
    role: ModelPolicyLimits,
    generation_timeout_ms: u64,
) -> Result<ModelPolicyLimits, StoreError> {
    let task = verify_task_node(definition, node, attempt)?;
    let budget = definition
        .get("budget")
        .ok_or_else(|| conflict("workflow model budget is unavailable"))?;
    let duration = limit(budget, "max_duration_seconds")?
        .min(limit(task, "timeout_seconds")?)
        .min(generation_timeout_ms / 1000)
        .min(role.max_duration_seconds);
    if duration == 0 {
        return Err(conflict("task has no effective model duration"));
    }
    Ok(ModelPolicyLimits {
        max_llm_calls: role.max_llm_calls.min(limit(budget, "max_llm_calls")?),
        max_output_tokens: role
            .max_output_tokens
            .min(limit(budget, "max_output_tokens")?),
        max_cost_microusd: role
            .max_cost_microusd
            .min(limit(budget, "max_cost_microusd")?),
        max_duration_seconds: duration,
    })
}

fn limit(document: &Value, name: &str) -> Result<u64, StoreError> {
    document
        .get(name)
        .and_then(Value::as_u64)
        .ok_or_else(|| conflict("invalid retained workflow model limit"))
}

fn conflict(message: &str) -> StoreError {
    StoreError::ContractViolation {
        reason: Some(ReasonCode::ModelConfigurationConflict),
        message: message.to_owned(),
    }
}

/// Retain the exact source role's model authority for an explicit human conversation.
/// No invocation, skill preference, fallback or permission is created by this read.
pub(crate) fn resolve_conversation_role_source(
    conn: &Connection,
    config: &StoreConfig,
    agent: AgentId,
    project: Option<ProjectId>,
    profile: &ConfiguredProviderProfile,
) -> Result<Value, StoreError> {
    let binding = crate::agent_role_projection::read_agent_role_binding(conn, agent, project)?
        .ok_or_else(|| conflict("source role binding is unavailable"))?;
    let document = read_document(conn, config, binding.content_hash)?;
    let rule = declared_role_policy(&document)?
        .ok_or_else(|| conflict("source role has no pinned model policy"))?;
    let (scope, scope_id) = match binding.scope_kind.as_str() {
        "global" if binding.scope_owner_key == "global" => {
            (SettingsScopeKind::User, "default".to_owned())
        }
        "project" if project.is_some_and(|id| binding.scope_owner_key == id.to_string()) => {
            (SettingsScopeKind::Project, binding.scope_owner_key)
        }
        _ => {
            return Err(conflict(
                "source role model policy namespace is unavailable",
            ));
        }
    };
    let published = resolve_active_version(
        conn,
        (scope, &scope_id),
        &rule.policy_ref.id,
        rule.policy_ref.version,
    )?;
    let policy = PinnedRolePolicy {
        scope,
        scope_id,
        rule,
        published,
    };
    if !policy.allows_profile(profile) {
        return Err(conflict(
            "conversation profile is not allowed by the pinned source role",
        ));
    }
    Ok(json!({
        "kind":"conversation_role_source",
        "source_agent_id":agent,
        "role_version_id":binding.registry_version_id,
        "role_content_hash":binding.content_hash,
        "role_model_policy":policy.snapshot(),
        "limits":policy.published.limits()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ProviderProfileConfiguration, ProviderProfileQualification, model_policy_versions,
    };
    use unleash_domain::{ActorId, ReceiptId};

    fn configured_profile(id: u128) -> ConfiguredProviderProfile {
        let configuration = ProviderProfileConfiguration {
            schema_version: 1,
            profile_id: Uuid::from_u128(id),
            profile_version: 1,
            project_id: None,
            payload: serde_json::from_value(json!({
                "provider_kind": "lmstudio",
                "dialect": {"kind": "openai_chat_completions", "version": 1},
                "endpoint": "http://127.0.0.1:1234/v1",
                "model": "model-policy-fixture",
                "locality": "local_only",
                "server_management": "user_managed",
                "auth": {"kind": "none"},
                "pricing": {"kind": "none_local"},
                "limits": {
                    "max_inflight": 1, "connect_timeout_ms": 2_000, "queue_timeout_ms": 1_000,
                    "load_timeout_ms": 180_000, "first_token_timeout_ms": 60_000,
                    "generation_timeout_ms": 300_000
                },
                "declared_capabilities": ["text"],
            }))
            .unwrap(),
            secret_binding: None,
            catalog_binding: None,
        };
        ConfiguredProviderProfile {
            profile_version_ref: format!("fixture-profile:{id}:1"),
            configuration_digest: canonical_sha256(&configuration).unwrap(),
            configuration,
            principal_id: ActorId::new("uid:501").unwrap(),
            actor_id: ActorId::new("uid:501").unwrap(),
            receipt_id: ReceiptId::from_u128(id),
            qualification: ProviderProfileQualification::Required,
        }
    }

    fn pinned_policy(
        preferred: &PreferredProfileRef,
        fallback: &PreferredProfileRef,
    ) -> PinnedRolePolicy {
        let policy_id = ModelPolicyId::new("policy.fixture").unwrap();
        let publication = json!({
            "policy_id": policy_id,
            "version": 1,
            "allowed_profiles": [preferred, fallback],
            "allowed_capabilities": ["text"],
            "fallback_profiles": [fallback],
            "limits": {
                "max_llm_calls": 8, "max_output_tokens": 256,
                "max_cost_microusd": 20_000, "max_duration_seconds": 60
            },
            "principal_id": "uid:501",
            "command_receipt_id": ReceiptId::from_u128(1),
        });
        let history = json!([{
            "kind": "published",
            "digest": canonical_sha256(&publication).unwrap(),
            "document": publication,
        }]);
        let published = model_policy_versions::parse(&history.to_string())
            .unwrap()
            .pop()
            .unwrap();
        PinnedRolePolicy {
            scope: SettingsScopeKind::User,
            scope_id: "default".to_owned(),
            rule: RolePolicy {
                policy_ref: PolicyRef {
                    id: policy_id,
                    version: 1,
                },
                required_capabilities: vec!["text".to_owned()],
                fallback_allowed: true,
            },
            published,
        }
    }

    fn bundle_document(
        policy: &PinnedRolePolicy,
        preferred: &PreferredProfileRef,
        limits: ModelPolicyLimits,
        required: &[&str],
        fallbacks: &[PreferredProfileRef],
    ) -> Value {
        let effective = json!({
            "preferred_profile_ref": preferred,
            "required_capabilities": required,
            "fallback_profiles": fallbacks,
            "limits": limits,
            "role_model_policy": policy.snapshot(),
        });
        json!({
            "role_model_policy": policy.snapshot(),
            "allowed_model_policy_hash": canonical_sha256(&effective).unwrap(),
            "effective_model_policy": effective,
            "limits": limits,
        })
    }

    #[test]
    fn t_f012_002_checks_the_same_limits_and_authority_for_a_published_bundle() {
        let profile = configured_profile(1);
        let preferred = PreferredProfileRef::from_configured(&profile);
        let allowed_fallback = [PreferredProfileRef::from_configured(&configured_profile(2))];
        let other_fallback = [PreferredProfileRef::from_configured(&configured_profile(3))];
        let policy = pinned_policy(&preferred, allowed_fallback.first().unwrap());
        let workflow = json!({
            "schema_version": "unleash.workflow.v1",
            "budget": {
                "max_llm_calls": 4, "max_output_tokens": 128,
                "max_cost_microusd": 10_000, "max_duration_seconds": 45
            },
            "body": {"kind": "task", "id": "fixture", "max_attempts": 1, "timeout_seconds": 10},
        });
        let ceiling = task_limits(
            &workflow,
            ("fixture", 1),
            policy.published.limits(),
            profile.configuration.payload.limits().generation_timeout_ms,
        )
        .unwrap();
        assert_eq!(
            ceiling,
            ModelPolicyLimits {
                max_llm_calls: 4,
                max_output_tokens: 128,
                max_cost_microusd: 10_000,
                max_duration_seconds: 10,
            }
        );
        let bundle = |limits, required: &[&str], fallbacks: &[PreferredProfileRef]| {
            bundle_document(&policy, &preferred, limits, required, fallbacks)
        };
        let configured = |limits| bundle(limits, &["text"], &allowed_fallback);
        let constraints = ModelConstraints {
            limits: ceiling,
            fallbacks: allowed_fallback.to_vec(),
        };
        for limits in [
            ceiling,
            ModelPolicyLimits {
                max_llm_calls: 2,
                max_duration_seconds: 6,
                ..ceiling
            },
        ] {
            policy
                .verify_bundle(&profile, &configured(limits), &constraints)
                .unwrap();
        }
        let invalid = [
            (
                "workflow calls",
                configured(ModelPolicyLimits {
                    max_llm_calls: 5,
                    ..ceiling
                }),
            ),
            (
                "workflow tokens",
                configured(ModelPolicyLimits {
                    max_output_tokens: 129,
                    ..ceiling
                }),
            ),
            (
                "workflow cost",
                configured(ModelPolicyLimits {
                    max_cost_microusd: 10_001,
                    ..ceiling
                }),
            ),
            (
                "node duration",
                configured(ModelPolicyLimits {
                    max_duration_seconds: 11,
                    ..ceiling
                }),
            ),
            (
                "capabilities",
                bundle(ceiling, &["text", "vision"], &allowed_fallback),
            ),
            ("fallback", bundle(ceiling, &["text"], &other_fallback)),
        ];
        for (field, document) in invalid {
            match policy.verify_bundle(&profile, &document, &constraints) {
                Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::ModelConfigurationConflict),
                    ..
                }) => {}
                other => panic!("expected a model configuration conflict for {field}: {other:?}"),
            }
        }
    }
}

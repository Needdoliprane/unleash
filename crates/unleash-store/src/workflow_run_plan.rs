//! Resolve a published workflow and its exact role, skill, contract and scope inputs.

use std::{collections::BTreeMap, sync::LazyLock};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use unleash_domain::{MissionId, ModelPolicy, ProjectId, Revision, Sha256Digest};
use unleash_protocol::{ReasonCode, from_json_str_strict};
use uuid::Uuid;

use crate::{
    StoreConfig, StoreError,
    objects::{read_verified_evidence_bytes_bounded, read_verified_object_bytes_conn},
    workflow_activation::push_workflow_children,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExecutionScope {
    pub scope_id: String,
    pub scope_revision: Revision,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MissionScopes {
    pub schema_version: u32,
    pub mission_id: MissionId,
    pub mission_revision: Revision,
    pub scopes: BTreeMap<String, ExecutionScope>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct VersionRef {
    pub(crate) id: String,
    pub(crate) version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) scope: Option<RegistryScope>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RegistryScope {
    pub(crate) kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) owner_id: Option<String>,
}

impl RegistryScope {
    fn owner(&self) -> Option<&str> {
        self.owner_id
            .as_deref()
            .or_else(|| (self.kind == "global").then_some("global"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) enum WorkflowLevel {
    N,
    #[serde(rename = "N+1")]
    NPlusOne,
    #[serde(rename = "N+2")]
    NPlusTwo,
}

#[derive(Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
enum Slot {
    Fixed {
        role: VersionRef,
    },
    Late {
        level: WorkflowLevel,
        capability_ceiling: Vec<String>,
        contract_profile: VersionRef,
    },
}

#[derive(Deserialize)]
struct Definition {
    schema_version: String,
    bindings: BTreeMap<String, Slot>,
    body: Value,
}

#[derive(Deserialize)]
pub(crate) struct Role {
    schema_version: String,
    #[serde(rename = "role_id")]
    id: String,
    version: u32,
    scope: RegistryScope,
    pub(crate) level: Option<WorkflowLevel>,
    pub(crate) entry_skill: VersionRef,
    pub(crate) skills: Vec<VersionRef>,
    pub(crate) contracts: Vec<VersionRef>,
    #[serde(default)]
    pub(crate) requested_capabilities: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RegistryVersion {
    #[serde(rename = "registry_version_id")]
    pub(crate) id: String,
    pub(crate) content_hash: Sha256Digest,
    pub(crate) scope: RegistryScope,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExecutionVersionPin {
    pub(crate) id: String,
    pub(crate) version: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExecutionVersionsPin {
    pub(crate) compiler: ExecutionVersionPin,
    pub(crate) evaluator: ExecutionVersionPin,
    pub(crate) validator_catalog: ExecutionVersionPin,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum RunBinding {
    Bound {
        role: RegistryVersion,
        entry_skill: Box<RegistryVersion>,
        skills: Vec<RegistryVersion>,
        contracts: Vec<RegistryVersion>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        execution_versions: Option<Box<ExecutionVersionsPin>>,
    },
    Unbound {
        level: WorkflowLevel,
        capability_ceiling: Vec<String>,
        contract_profile: VersionRef,
    },
}

impl RunBinding {
    pub(crate) fn verify_versions(
        &self,
        conn: &Connection,
        allow_deprecated: bool,
    ) -> Result<(), StoreError> {
        self.verify_versions_with_mode(conn, allow_deprecated, EntrySkillCheck::Immediate)
    }

    fn verify_versions_with_mode(
        &self,
        conn: &Connection,
        allow_deprecated: bool,
        entry_skill_check: EntrySkillCheck,
    ) -> Result<(), StoreError> {
        if let Self::Bound {
            role,
            entry_skill,
            skills,
            contracts,
            ..
        } = self
        {
            let check_entry = matches!(entry_skill_check, EntrySkillCheck::Immediate);
            let entry = check_entry.then_some(entry_skill.as_ref());
            let non_entry_skills = skills
                .iter()
                .filter(|skill| check_entry || skill.id != entry_skill.id);
            for version in std::iter::once(role)
                .chain(entry)
                .chain(non_entry_skills)
                .chain(contracts)
            {
                require_registry_version(
                    conn,
                    &version.id,
                    version.content_hash,
                    allow_deprecated,
                )?;
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EntrySkillCheck {
    Immediate,
    DeferToPrimarySkill,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RunPlan {
    schema_version: u32,
    pub workflow_version_id: String,
    pub definition_hash: Sha256Digest,
    pub mission_id: MissionId,
    pub mission_revision: Revision,
    pub scope_manifest_hash: Sha256Digest,
    scopes: BTreeMap<String, ExecutionScope>,
    bindings: BTreeMap<String, RunBinding>,
}

pub(crate) struct PlanSource<'a> {
    pub project_id: ProjectId,
    pub mission_id: MissionId,
    pub mission_revision: Revision,
    pub workflow_version_id: &'a str,
    pub scope_manifest_hash: Sha256Digest,
}

pub(crate) fn resolve(
    conn: &Connection,
    config: &StoreConfig,
    source: &PlanSource<'_>,
) -> Result<RunPlan, StoreError> {
    let definition_hash = workflow_hash(conn, source.workflow_version_id, false)?;
    let scope_id = source.mission_id.to_string();
    require_reference(
        conn,
        "mission",
        &scope_id,
        &scope_field(source.mission_revision),
        source.scope_manifest_hash,
    )?;
    let scopes: MissionScopes = read_document(conn, config, source.scope_manifest_hash)?;
    if scopes.schema_version != 1
        || scopes.mission_id != source.mission_id
        || scopes.mission_revision != source.mission_revision
        || scopes
            .scopes
            .iter()
            .any(|(key, scope)| key.trim().is_empty() || scope.scope_id.trim().is_empty())
    {
        return Err(invalid(
            "mission scope manifest does not match the exact mandate",
        ));
    }
    let workflow: Definition = read_document(conn, config, definition_hash)?;
    if !matches!(
        workflow.schema_version.as_str(),
        "unleash.workflow.v1" | "unleash.workflow.v1.1" | "unleash.workflow.v1.2"
    ) {
        return Err(invalid("unsupported published workflow definition"));
    }
    verify_task_coordinates(&workflow, &scopes)?;
    let mut bindings = BTreeMap::new();
    for (id, slot) in workflow.bindings {
        let binding = match slot {
            Slot::Fixed { role } => resolve_role(conn, config, source.project_id, &role)?,
            Slot::Late {
                level,
                capability_ceiling,
                contract_profile,
            } => RunBinding::Unbound {
                level,
                capability_ceiling,
                contract_profile,
            },
        };
        bindings.insert(id, binding);
    }
    Ok(RunPlan {
        schema_version: 1,
        workflow_version_id: source.workflow_version_id.to_owned(),
        definition_hash,
        mission_id: source.mission_id,
        mission_revision: source.mission_revision,
        scope_manifest_hash: source.scope_manifest_hash,
        scopes: scopes.scopes,
        bindings,
    })
}

fn verify_task_coordinates(
    workflow: &Definition,
    scopes: &MissionScopes,
) -> Result<(), StoreError> {
    let mut pending = vec![&workflow.body];
    while let Some(node) = pending.pop() {
        if node.get("kind").and_then(Value::as_str) == Some("task") {
            let bound = node
                .get("binding")
                .and_then(Value::as_str)
                .is_some_and(|slot| workflow.bindings.contains_key(slot));
            let has_scope = node
                .get("scope_key")
                .and_then(Value::as_str)
                .is_some_and(|key| scopes.scopes.contains_key(key));
            if !bound || !has_scope {
                return Err(invalid(
                    "a workflow task references an undeclared binding or scope",
                ));
            }
        }
        push_workflow_children(&mut pending, node);
    }
    Ok(())
}

pub(crate) fn resolve_role(
    conn: &Connection,
    config: &StoreConfig,
    project: ProjectId,
    requested: &VersionRef,
) -> Result<RunBinding, StoreError> {
    let role = registry_version(conn, project, "role", requested)?;
    let document: Role = read_document(conn, config, role.content_hash)?;
    if document.schema_version != "unleash.role.v1"
        || document.id != requested.id
        || document.version != requested.version
        || document.scope.kind != role.scope.kind
        || document.scope.owner() != role.scope.owner()
        || document.contracts.is_empty()
        || !document.skills.contains(&document.entry_skill)
    {
        return Err(invalid(
            "published role contents do not match its registry coordinates",
        ));
    }
    let skills = resolve_versions(conn, project, "skill", &document.skills)?;
    let entry_skill = registry_version(conn, project, "skill", &document.entry_skill)?;
    let contracts = resolve_versions(conn, project, "contract", &document.contracts)?;
    for version in skills.iter().chain(&contracts) {
        read_verified_object_bytes_conn(conn, config, version.content_hash)?;
    }
    Ok(RunBinding::Bound {
        role,
        entry_skill: Box::new(entry_skill),
        skills,
        contracts,
        execution_versions: None,
    })
}

fn resolve_versions(
    conn: &Connection,
    project: ProjectId,
    kind: &str,
    references: &[VersionRef],
) -> Result<Vec<RegistryVersion>, StoreError> {
    references
        .iter()
        .map(|reference| registry_version(conn, project, kind, reference))
        .collect()
}

pub(crate) fn registry_version(
    conn: &Connection,
    project: ProjectId,
    kind: &str,
    reference: &VersionRef,
) -> Result<RegistryVersion, StoreError> {
    let requested_kind = reference.scope.as_ref().map(|scope| scope.kind.as_str());
    let requested_owner = reference.scope.as_ref().and_then(RegistryScope::owner);
    if reference.id.trim().is_empty()
        || reference.version == 0
        || (requested_kind.is_some() && requested_owner.is_none())
    {
        return Err(invalid("invalid registry version reference"));
    }
    let mut stmt = conn.prepare(
        "SELECT v.registry_version_id,v.content_hash,v.scope_kind,v.scope_owner_key
           FROM registry_versions v
           JOIN object_records o ON o.object_hash=v.content_hash AND o.state='live'
           JOIN object_references rr ON rr.object_hash=o.object_hash
             AND rr.owner_kind='registry_version' AND rr.owner_id=v.registry_version_id
             AND rr.source_field='content_hash' AND rr.state='live'
          WHERE v.entry_kind=?1 AND v.entry_id=?2 AND v.version=?3
            AND v.publication_state='published'
            AND ((v.scope_kind='global' AND v.scope_owner_key='global')
                OR (v.scope_kind='project' AND v.scope_owner_key=?4))
            AND (?5 IS NULL OR (v.scope_kind=?5 AND v.scope_owner_key=?6))
          LIMIT 2",
    )?;
    let rows = stmt
        .query_map(
            params![
                kind,
                reference.id,
                reference.version,
                project.to_string(),
                requested_kind,
                requested_owner
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    let [(id, hash, scope_kind, scope_owner)] = rows.as_slice() else {
        return Err(StoreError::EvidenceUnavailable(format!(
            "no unique published {kind} version for {}",
            reference.id
        )));
    };
    Ok(RegistryVersion {
        id: id.clone(),
        content_hash: parse_hash(hash)?,
        scope: RegistryScope {
            kind: scope_kind.clone(),
            owner_id: (scope_kind != "global").then(|| scope_owner.clone()),
        },
    })
}

pub(crate) fn resolve_workflow_version(
    conn: &Connection,
    config: &StoreConfig,
    id: &str,
    version: u32,
    digest: Sha256Digest,
) -> Result<String, StoreError> {
    #[derive(Deserialize)]
    struct DefinitionIdentity {
        workflow_id: String,
        version: u32,
    }
    if id.trim().is_empty() || version == 0 {
        return Err(invalid(
            "workflow source requires an exact identity and version",
        ));
    }
    let mut statement = conn.prepare(
        "SELECT v.workflow_version_id FROM workflow_versions v
         JOIN object_references r ON r.owner_kind='workflow_version'
            AND r.owner_id=v.workflow_version_id AND r.source_field='content_hash'
            AND r.object_hash=v.content_hash AND r.state='live'
         JOIN object_records o ON o.object_hash=r.object_hash AND o.state='live'
         WHERE v.content_hash=?1 AND v.visibility='published'
         LIMIT 2",
    )?;
    let candidates = statement
        .query_map([digest.to_string()], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let [key] = candidates.as_slice() else {
        return Err(StoreError::EvidenceUnavailable(
            "exact published workflow unavailable or ambiguous".to_owned(),
        ));
    };
    let identity: DefinitionIdentity = read_document(conn, config, digest)?;
    if identity.workflow_id != id || identity.version != version {
        return Err(StoreError::EvidenceUnavailable(
            "workflow source identity and digest differ".to_owned(),
        ));
    }
    Ok(key.clone())
}

fn workflow_hash(
    conn: &Connection,
    version: &str,
    allow_deprecated: bool,
) -> Result<Sha256Digest, StoreError> {
    let hash: String = conn
        .query_row(
            "SELECT content_hash FROM workflow_versions WHERE workflow_version_id=?1
          AND (visibility='published' OR (?2 AND visibility='deprecated'))",
            params![version, allow_deprecated],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| {
            StoreError::EvidenceUnavailable("published workflow version unavailable".to_owned())
        })?;
    let hash = parse_hash(&hash)?;
    require_reference(conn, "workflow_version", version, "content_hash", hash)?;
    Ok(hash)
}

pub(crate) fn read_document<T: DeserializeOwned>(
    conn: &Connection,
    config: &StoreConfig,
    hash: Sha256Digest,
) -> Result<T, StoreError> {
    decode_document(&read_verified_object_bytes_conn(conn, config, hash)?)
}

fn decode_document<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, StoreError> {
    let json =
        std::str::from_utf8(bytes).map_err(|_| invalid("published document must be UTF-8"))?;
    Ok(from_json_str_strict(json)?)
}

pub(crate) fn has_committed_plan(conn: &Connection, run: &str) -> Result<bool, StoreError> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM object_references
           WHERE owner_kind='workflow_run' AND owner_id=?1 AND source_field='effective_bundle_hash')
           OR EXISTS (SELECT 1 FROM command_receipts WHERE aggregate_id=?1 AND command_type='CreateRun')",
        [run], |row| row.get(0),
    )?)
}

pub(crate) struct RunManifestTarget<'a> {
    pub run: unleash_domain::RunId,
    pub mission: &'a str,
    pub version: &'a str,
    pub definition_hash: Sha256Digest,
    pub bundle_hash: Sha256Digest,
}

pub(crate) fn read_run_manifest(
    conn: &Connection,
    config: &StoreConfig,
    target: &RunManifestTarget<'_>,
) -> Result<Option<Value>, StoreError> {
    let run = target.run.to_string();
    if !has_committed_plan(conn, &run)? {
        return Ok(None);
    }
    let mut plan = load_run_manifest(conn, config, target)?;
    plan.overlay_late_bindings(conn, config, target.run)?;
    Ok(Some(serde_json::to_value(plan)?))
}

pub(crate) fn load_run_manifest(
    conn: &Connection,
    config: &StoreConfig,
    target: &RunManifestTarget<'_>,
) -> Result<RunPlan, StoreError> {
    load_run_manifest_with_limit(conn, config, target, None)
}

pub(crate) fn load_run_manifest_bounded(
    conn: &Connection,
    config: &StoreConfig,
    target: &RunManifestTarget<'_>,
    max_bytes: usize,
) -> Result<RunPlan, StoreError> {
    load_run_manifest_with_limit(conn, config, target, Some(max_bytes))
}

fn load_run_manifest_with_limit(
    conn: &Connection,
    config: &StoreConfig,
    target: &RunManifestTarget<'_>,
    max_bytes: Option<usize>,
) -> Result<RunPlan, StoreError> {
    require_run_manifest(conn, &target.run.to_string(), target.bundle_hash)?;
    let bytes = match max_bytes {
        Some(limit) => {
            read_verified_evidence_bytes_bounded(conn, config, target.bundle_hash, limit)
        }
        None => read_verified_object_bytes_conn(conn, config, target.bundle_hash),
    }?;
    let plan: RunPlan = decode_document(&bytes)?;
    verify_manifest_coordinates(
        &plan,
        target.mission,
        target.version,
        target.definition_hash,
    )?;
    Ok(plan)
}

pub(crate) fn require_run_manifest(
    conn: &Connection,
    run: &str,
    hash: Sha256Digest,
) -> Result<(), StoreError> {
    require_reference(conn, "workflow_run", run, "effective_bundle_hash", hash)
}

pub(crate) fn verify_activation(
    (conn, config): (&Connection, &StoreConfig),
    run_id: unleash_domain::RunId,
    mission: &str,
    version: &str,
    activation: &crate::WorkflowTaskActivationPlan,
    task: &Value,
) -> Result<(), StoreError> {
    let plan: RunPlan = read_document(conn, config, activation.effective_bundle_hash)?;
    verify_manifest_coordinates(&plan, mission, version, activation.definition_hash)?;
    plan.bound_role(
        (conn, config),
        run_id,
        task,
        (&activation.scope_id, activation.scope_revision),
        &activation.contract_version_id,
        EntrySkillCheck::Immediate,
    )?;
    Ok(())
}

pub(crate) struct TaskWorkerRole {
    pub(crate) version_id: String,
    pub(crate) content_hash: Sha256Digest,
    primary_skill: VersionRef,
    pinned_skill: RegistryVersion,
}

impl TaskWorkerRole {
    pub(crate) fn assigned_primary_skill(
        self,
        conn: &Connection,
        assignment: Uuid,
        assigned_role_version: &str,
    ) -> Result<VersionRef, StoreError> {
        if self.version_id != assigned_role_version {
            return Err(StoreError::EvidenceUnavailable(
                "assignment role differs from the role pinned to the task".to_owned(),
            ));
        }
        require_registry_version(conn, &self.version_id, self.content_hash, true)?;
        require_reference(
            conn,
            "mission_assignment",
            &assignment.to_string(),
            "role_version_id",
            self.content_hash,
        )?;
        require_registry_version(
            conn,
            &self.pinned_skill.id,
            self.pinned_skill.content_hash,
            true,
        )
        .map_err(|error| match error {
            StoreError::EvidenceUnavailable(message) => StoreError::ContractViolation {
                reason: Some(ReasonCode::ModelConfigurationConflict),
                message,
            },
            other => other,
        })?;
        Ok(self.primary_skill)
    }
}

impl RunPlan {
    pub(crate) fn binding(&self, slot_id: &str) -> Option<&RunBinding> {
        self.bindings.get(slot_id)
    }

    pub(crate) fn resolve_task_worker_role(
        &self,
        (conn, config): (&Connection, &StoreConfig),
        run_id: unleash_domain::RunId,
        node_id: &str,
        attempt: u32,
        scope: &ExecutionScope,
        contract: &str,
    ) -> Result<TaskWorkerRole, StoreError> {
        self.resolve_task_worker_role_with_mode(
            (conn, config),
            run_id,
            node_id,
            attempt,
            scope,
            contract,
            EntrySkillCheck::Immediate,
        )
    }

    pub(crate) fn resolve_task_worker_role_for_skill_binding(
        &self,
        (conn, config): (&Connection, &StoreConfig),
        run_id: unleash_domain::RunId,
        node_id: &str,
        attempt: u32,
        scope: &ExecutionScope,
        contract: &str,
    ) -> Result<TaskWorkerRole, StoreError> {
        self.resolve_task_worker_role_with_mode(
            (conn, config),
            run_id,
            node_id,
            attempt,
            scope,
            contract,
            EntrySkillCheck::DeferToPrimarySkill,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_task_worker_role_with_mode(
        &self,
        (conn, config): (&Connection, &StoreConfig),
        run_id: unleash_domain::RunId,
        node_id: &str,
        attempt: u32,
        scope: &ExecutionScope,
        contract: &str,
        entry_skill_check: EntrySkillCheck,
    ) -> Result<TaskWorkerRole, StoreError> {
        let definition: Value = read_document(conn, config, self.definition_hash)?;
        let task = crate::workflow_activation::verify_task_node(&definition, node_id, attempt)?;
        let (role, entry_skill) = self.bound_role(
            (conn, config),
            run_id,
            task,
            (&scope.scope_id, scope.scope_revision),
            contract,
            entry_skill_check,
        )?;
        let document: Role = read_document(conn, config, role.content_hash)?;
        if !matches!(document.level, Some(WorkflowLevel::N)) {
            return Err(invalid("task agent requires a retained role at level N"));
        }
        Ok(TaskWorkerRole {
            version_id: role.id,
            content_hash: role.content_hash,
            primary_skill: document.entry_skill,
            pinned_skill: entry_skill,
        })
    }

    fn bound_role(
        &self,
        (conn, config): (&Connection, &StoreConfig),
        run_id: unleash_domain::RunId,
        task: &Value,
        (scope_id, scope_revision): (&str, Revision),
        contract: &str,
        entry_skill_check: EntrySkillCheck,
    ) -> Result<(RegistryVersion, RegistryVersion), StoreError> {
        let scope = task
            .get("scope_key")
            .and_then(Value::as_str)
            .and_then(|key| self.scopes.get(key));
        let slot_id = task.get("binding").and_then(Value::as_str);
        let binding = slot_id.and_then(|slot| self.bindings.get(slot));
        if !scope.is_some_and(|scope| {
            scope.scope_id == scope_id && scope.scope_revision == scope_revision
        }) {
            return Err(invalid("task coordinates do not match its retained scope"));
        }
        let Some(binding) = binding else {
            return Err(invalid("the workflow task slot is not bound"));
        };
        let (role, entry_skill, contracts) = match binding {
            RunBinding::Bound {
                role,
                entry_skill,
                contracts,
                ..
            } => {
                binding.verify_versions_with_mode(conn, true, entry_skill_check)?;
                (
                    role.clone(),
                    entry_skill.as_ref().clone(),
                    contracts.clone(),
                )
            }
            RunBinding::Unbound { .. } => {
                let slot = slot_id.ok_or_else(|| invalid("the workflow task slot is not bound"))?;
                load_late_slot_binding_with_mode(conn, config, run_id, slot, entry_skill_check)?
            }
        };
        if !contracts.iter().any(|version| version.id == contract) {
            return Err(invalid(
                "task coordinates do not match a contract pinned to its slot",
            ));
        }
        Ok((role, entry_skill))
    }
}

fn read_late_slot_binding_document(
    conn: &Connection,
    config: &StoreConfig,
    run_id: unleash_domain::RunId,
    slot_id: &str,
) -> Result<Option<RunBinding>, StoreError> {
    let bound_hash: Option<String> = conn
        .query_row(
            "SELECT bound_versions_hash FROM registry_bindings
              WHERE run_id = ?1 AND slot_id = ?2 AND state = 'bound'",
            params![run_id.to_string(), slot_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(bound_hash) = bound_hash else {
        return Ok(None);
    };
    let hash = parse_hash(&bound_hash)?;
    require_reference(
        conn,
        "workflow_run",
        &run_id.to_string(),
        &late_binding_field(slot_id),
        hash,
    )?;
    let binding: RunBinding = read_document(conn, config, hash)?;
    if !matches!(binding, RunBinding::Bound { .. }) {
        return Err(StoreError::InvariantViolation(
            "late binding document is not bound".to_owned(),
        ));
    }
    Ok(Some(binding))
}

fn load_late_slot_binding(
    conn: &Connection,
    config: &StoreConfig,
    run_id: unleash_domain::RunId,
    slot_id: &str,
) -> Result<(RegistryVersion, RegistryVersion, Vec<RegistryVersion>), StoreError> {
    load_late_slot_binding_with_mode(conn, config, run_id, slot_id, EntrySkillCheck::Immediate)
}

fn load_late_slot_binding_with_mode(
    conn: &Connection,
    config: &StoreConfig,
    run_id: unleash_domain::RunId,
    slot_id: &str,
    entry_skill_check: EntrySkillCheck,
) -> Result<(RegistryVersion, RegistryVersion, Vec<RegistryVersion>), StoreError> {
    let Some(binding) = read_late_slot_binding_document(conn, config, run_id, slot_id)? else {
        return Err(invalid("the workflow task slot is not bound"));
    };
    binding.verify_versions_with_mode(conn, true, entry_skill_check)?;
    let RunBinding::Bound {
        role,
        entry_skill,
        contracts,
        ..
    } = binding
    else {
        return Err(StoreError::InvariantViolation(
            "late binding document is not bound".to_owned(),
        ));
    };
    Ok((role, *entry_skill, contracts))
}

pub(crate) fn late_binding_field(slot_id: &str) -> String {
    format!("late_binding:{slot_id}")
}

fn verify_manifest_coordinates(
    plan: &RunPlan,
    mission: &str,
    version: &str,
    definition: Sha256Digest,
) -> Result<(), StoreError> {
    if plan.schema_version != 1
        || plan.mission_id.to_string() != mission
        || plan.workflow_version_id != version
        || plan.definition_hash != definition
    {
        return Err(StoreError::EvidenceUnavailable(
            "run manifest coordinates do not match".to_owned(),
        ));
    }
    Ok(())
}

pub(crate) fn parse_hash(value: &str) -> Result<Sha256Digest, StoreError> {
    value
        .parse()
        .map_err(|_| StoreError::InvariantViolation("invalid published content hash".to_owned()))
}

pub(crate) fn scope_field(revision: Revision) -> String {
    format!("scope_manifest:{}", revision.as_u64())
}

pub(crate) fn require_reference(
    conn: &Connection,
    kind: &str,
    owner: &str,
    field: &str,
    hash: Sha256Digest,
) -> Result<(), StoreError> {
    let exact: bool = conn.query_row(
        "SELECT COUNT(*)=1 AND MAX(r.object_hash)=?4
         FROM object_references r
         JOIN object_records o ON o.object_hash=r.object_hash AND o.state='live'
         WHERE r.owner_kind=?1 AND r.owner_id=?2 AND r.source_field=?3 AND r.state='live'",
        params![kind, owner, field, hash.to_string()],
        |row| row.get(0),
    )?;
    if exact {
        Ok(())
    } else {
        Err(StoreError::EvidenceUnavailable(format!(
            "missing or ambiguous {kind} publication"
        )))
    }
}

pub(crate) fn require_registry_version(
    conn: &Connection,
    version: &str,
    hash: Sha256Digest,
    allow_deprecated: bool,
) -> Result<(), StoreError> {
    let published: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM registry_versions
         WHERE registry_version_id=?1 AND content_hash=?2
           AND (publication_state='published' OR (?3 AND publication_state='deprecated')))",
        params![version, hash.to_string(), allow_deprecated],
        |row| row.get(0),
    )?;
    if !published {
        return Err(StoreError::EvidenceUnavailable(
            "selected registry version changed during preparation".to_owned(),
        ));
    }
    require_reference(conn, "registry_version", version, "content_hash", hash)
}

impl RunPlan {
    pub(crate) fn registry_versions(&self) -> BTreeMap<&str, Sha256Digest> {
        let mut versions = BTreeMap::new();
        for binding in self.bindings.values() {
            if let RunBinding::Bound {
                role,
                entry_skill,
                skills,
                contracts,
                ..
            } = binding
            {
                for version in [role, entry_skill.as_ref()]
                    .into_iter()
                    .chain(skills)
                    .chain(contracts)
                {
                    versions.insert(version.id.as_str(), version.content_hash);
                }
            }
        }
        versions
    }

    pub(crate) fn overlay_late_bindings(
        &mut self,
        conn: &Connection,
        config: &StoreConfig,
        run_id: unleash_domain::RunId,
    ) -> Result<(), StoreError> {
        for (slot_id, binding) in &mut self.bindings {
            if matches!(binding, RunBinding::Unbound { .. })
                && let Some(bound) = read_late_slot_binding_document(conn, config, run_id, slot_id)?
            {
                *binding = bound;
            }
        }
        Ok(())
    }

    pub(crate) fn revalidate(&self, conn: &Connection) -> Result<(), StoreError> {
        self.verify_available_versions(conn, false)
    }

    pub(crate) fn revalidate_start(&self, conn: &Connection) -> Result<(), StoreError> {
        self.verify_available_versions(conn, true)
    }

    pub(crate) fn revalidate_late_bindings(
        &self,
        conn: &Connection,
        config: &StoreConfig,
        run_id: unleash_domain::RunId,
    ) -> Result<(), StoreError> {
        for (slot_id, binding) in &self.bindings {
            if matches!(binding, RunBinding::Unbound { .. })
                && let Some(bound) = read_late_slot_binding_document(conn, config, run_id, slot_id)?
            {
                bound.verify_versions(conn, true)?;
            }
        }
        Ok(())
    }

    fn verify_available_versions(
        &self,
        conn: &Connection,
        allow_deprecated: bool,
    ) -> Result<(), StoreError> {
        if workflow_hash(conn, &self.workflow_version_id, allow_deprecated)? != self.definition_hash
        {
            return Err(StoreError::EvidenceUnavailable(
                "workflow definition changed during preparation".to_owned(),
            ));
        }
        require_reference(
            conn,
            "mission",
            &self.mission_id.to_string(),
            &scope_field(self.mission_revision),
            self.scope_manifest_hash,
        )?;
        for (version, hash) in self.registry_versions() {
            require_registry_version(conn, version, hash, allow_deprecated)?;
        }
        Ok(())
    }
}

/// Resolved input of the first task, derived entirely from the retained run plan.
#[derive(Debug, Clone)]
pub(crate) struct EntryTask {
    pub node_id: String,
    pub scope: ExecutionScope,
    pub contract_version_id: String,
    pub max_duration_seconds: u32,
    pub max_step_activations: u32,
    pub activations: u32,
    pub timeout_seconds: u32,
    /// Policy of the engaged definition; the writer refuses on it before the first effect.
    pub model_policy: ModelPolicy,
}

#[derive(Deserialize)]
struct StartBudget {
    #[serde(rename = "max_duration_seconds")]
    duration_seconds: u32,
    #[serde(rename = "max_step_activations")]
    step_activations: u32,
    #[serde(rename = "max_agent_executions")]
    agent_executions: u32,
}

#[derive(Deserialize)]
pub(crate) struct EntrySkillContract {
    pub(crate) contract_id: String,
    pub(crate) version: i64,
}

// Embed the published schema at build time. Runtime reads only the retained skill object.
static SKILL_SCHEMA: LazyLock<Result<jsonschema::Validator, String>> = LazyLock::new(|| {
    let schema = serde_json::from_str(include_str!("../../../.claude/schemas/skill.schema.json"))
        .map_err(|error| error.to_string())?;
    jsonschema::validator_for(&schema).map_err(|error| error.to_string())
});

impl EntrySkillContract {
    pub(crate) fn parse(skill: &Value) -> Result<Self, StoreError> {
        let schema = SKILL_SCHEMA.as_ref().map_err(|error| {
            StoreError::InvariantViolation(format!("embedded skill schema is invalid: {error}"))
        })?;
        if !schema.is_valid(skill) {
            return Err(invalid(
                "retained entry skill does not conform to its schema",
            ));
        }
        let contract = skill
            .get("contract")
            .ok_or_else(|| invalid("missing entry skill contract"))?;
        Self::deserialize(contract).map_err(|_| invalid("invalid retained entry skill contract"))
    }
}

impl RunPlan {
    pub(crate) fn require_current_project_scopes(
        &self,
        project: ProjectId,
        current: Revision,
        command: unleash_domain::CommandId,
    ) -> Result<(), StoreError> {
        let project = project.to_string();
        for scope in self.scopes.values() {
            if scope.scope_id != project {
                return Err(StoreError::EvidenceUnavailable(
                    "operational run requires exact project scopes".to_owned(),
                ));
            }
            if scope.scope_revision != current {
                return Err(StoreError::RevisionConflict {
                    current_revision: current,
                    expected_revision: scope.scope_revision,
                    command_id: Some(command),
                });
            }
        }
        Ok(())
    }

    pub(crate) fn entry_task(
        &self,
        conn: &Connection,
        config: &StoreConfig,
        run_id: unleash_domain::RunId,
    ) -> Result<EntryTask, StoreError> {
        self.revalidate_start(conn)?;
        let workflow: Value = read_document(conn, config, self.definition_hash)?;
        let budget: StartBudget = serde_json::from_value(
            workflow
                .get("budget")
                .cloned()
                .ok_or_else(|| invalid("missing run budget"))?,
        )
        .map_err(|_| invalid("invalid retained run budget"))?;
        if !(1..=2_592_000).contains(&budget.duration_seconds)
            || !(1..=100_000).contains(&budget.step_activations)
            || !(1..=50).contains(&budget.agent_executions)
        {
            return Err(invalid("the retained budget cannot admit an initial task"));
        }
        let model_policy = definition_model_policy(&workflow)?;
        let (node_id, activations) = entry_task_path(&workflow)?;
        let task = crate::workflow_activation::verify_task_node(&workflow, node_id, 1)?;
        require_agent_task_allowed(model_policy, node_id)?;
        let timeout_seconds = task
            .get("timeout_seconds")
            .and_then(Value::as_u64)
            .and_then(|seconds| u32::try_from(seconds).ok())
            .filter(|&seconds| seconds > 0)
            .ok_or_else(|| invalid("invalid retained task timeout"))?;
        let scope = task
            .get("scope_key")
            .and_then(Value::as_str)
            .and_then(|key| self.scopes.get(key))
            .ok_or_else(|| invalid("entry task scope is unavailable"))?;
        let (entry_skill, contracts) = self.resolve_entry_binding(conn, config, run_id, task)?;
        let skill: Value = read_document(conn, config, entry_skill.content_hash)?;
        let reference = EntrySkillContract::parse(&skill)?;
        let contract = retained_entry_contract(conn, &contracts, &reference)?;
        Ok(EntryTask {
            node_id: node_id.to_owned(),
            scope: scope.clone(),
            contract_version_id: contract,
            max_duration_seconds: budget.duration_seconds,
            max_step_activations: budget.step_activations,
            activations,
            timeout_seconds,
            model_policy,
        })
    }

    fn resolve_entry_binding(
        &self,
        conn: &Connection,
        config: &StoreConfig,
        run_id: unleash_domain::RunId,
        task: &Value,
    ) -> Result<(RegistryVersion, Vec<RegistryVersion>), StoreError> {
        let slot_id = task.get("binding").and_then(Value::as_str);
        match slot_id.and_then(|key| self.bindings.get(key)) {
            Some(RunBinding::Bound {
                entry_skill,
                contracts,
                ..
            }) => Ok((entry_skill.as_ref().clone(), contracts.clone())),
            Some(RunBinding::Unbound { .. }) => {
                let slot = slot_id.ok_or_else(|| {
                    StoreError::EvidenceUnavailable("entry task slot is unbound".to_owned())
                })?;
                let (_, entry_skill, contracts) =
                    match load_late_slot_binding(conn, config, run_id, slot) {
                        Ok(bound) => bound,
                        Err(StoreError::InvalidArgument { .. }) => {
                            return Err(StoreError::EvidenceUnavailable(
                                "entry task slot is unbound".to_owned(),
                            ));
                        }
                        Err(other) => return Err(other),
                    };
                Ok((entry_skill, contracts))
            }
            None => Err(StoreError::EvidenceUnavailable(
                "entry task slot is unbound".to_owned(),
            )),
        }
    }
}

fn retained_entry_contract(
    conn: &Connection,
    versions: &[RegistryVersion],
    requested: &EntrySkillContract,
) -> Result<String, StoreError> {
    // The role's retained versions supply the namespace of the skill contract.
    let mut selected = None;
    for version in versions {
        let matches: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM registry_versions
                  WHERE registry_version_id=?1 AND entry_kind='contract'
                    AND entry_id=?2 AND version=?3 AND content_hash=?4
                    AND scope_kind=?5 AND scope_owner_key=?6)",
            params![
                version.id,
                requested.contract_id,
                requested.version,
                version.content_hash.to_string(),
                version.scope.kind,
                version.scope.owner(),
            ],
            |row| row.get(0),
        )?;
        if matches && selected.replace(version.id.as_str()).is_some() {
            return Err(StoreError::EvidenceUnavailable(
                "entry skill contract is ambiguous in its retained binding".to_owned(),
            ));
        }
    }
    selected.map(str::to_owned).ok_or_else(|| {
        StoreError::EvidenceUnavailable(
            "entry skill contract is absent from its retained binding".to_owned(),
        )
    })
}

fn entry_task_path(workflow: &Value) -> Result<(&str, u32), StoreError> {
    let mut node = workflow
        .get("body")
        .ok_or_else(|| invalid("missing workflow body"))?;
    let mut activations = 1;
    while node.get("kind").and_then(Value::as_str) == Some("sequence") {
        activations += 1;
        node = node
            .get("steps")
            .and_then(Value::as_array)
            .and_then(|steps| steps.first())
            .ok_or_else(|| invalid("empty workflow entry sequence"))?;
    }
    if node.get("kind").and_then(Value::as_str) != Some("task") {
        return Err(StoreError::EvidenceUnavailable(
            "workflow entry requires a reducer decision before a task is ready".to_owned(),
        ));
    }
    let node_id = node
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| invalid("missing entry task identity"))?;
    Ok((node_id, activations))
}

/// Model policy that a published workflow definition engages for its runs.
///
/// Only the `v1.1` and `v1.2` profiles declare `model_policy`. The `v1` profile has
/// no such member: its tasks are agent tasks under strictly positive model budgets,
/// so its calls stay bounded. A declared policy that cannot be read, or a profile
/// that requires one and carries none, is never read as permissive.
pub(crate) fn definition_model_policy(definition: &Value) -> Result<ModelPolicy, StoreError> {
    let Some(declared) = definition.get("model_policy") else {
        return if definition.get("schema_version").and_then(Value::as_str)
            == Some("unleash.workflow.v1")
        {
            Ok(ModelPolicy::AllowedBounded)
        } else {
            Err(invalid(
                "the published workflow profile requires an explicit model policy",
            ))
        };
    };
    serde_json::from_value(declared.clone())
        .map_err(|_| invalid("the published workflow declares an unknown model policy"))
}

/// Refuse the activation of an agent task under `model_policy=forbidden`
/// (REQ-MODEL-018, INV-059).
///
/// The caller reads the policy from the engaged definition, which a run never
/// changes (INV-018). The refusal precedes every effect of the activation.
pub(crate) fn require_agent_task_allowed(
    policy: ModelPolicy,
    node_id: &str,
) -> Result<(), StoreError> {
    match policy {
        ModelPolicy::AllowedBounded => Ok(()),
        ModelPolicy::Forbidden => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::ModelCallsForbidden,
            message: format!(
                "model_policy=forbidden: the agent task `{node_id}` is not activated for this run"
            ),
        }),
    }
}

pub(crate) fn invalid(message: &str) -> StoreError {
    StoreError::InvalidArgument {
        reason: None,
        message: message.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::{EntrySkillContract, definition_model_policy, require_agent_task_allowed};
    use crate::StoreError;
    use serde_json::{Value, json};
    use unleash_domain::ModelPolicy;
    use unleash_protocol::{ErrorCode, ReasonCode, RetryClass};

    // T-F005-001 / T-F007-007 — le binding consomme le contrat du skill R7 engagé.
    #[test]
    fn entry_skill_requires_the_current_contract_object() {
        let canonical: Value =
            serde_json::from_str(include_str!("../../../.claude/examples/skill.json")).unwrap();
        let reference = EntrySkillContract::parse(&canonical).unwrap();
        assert_eq!(reference.contract_id, "contract.repository.patch");
        assert_eq!(reference.version, 1);

        let mut historical = canonical.as_object().unwrap().clone();
        historical.remove("contract");
        historical.insert(
            "contract_profile".to_owned(),
            json!({"id":"contract.repository.patch","version":1}),
        );
        assert!(EntrySkillContract::parse(&Value::Object(historical.clone())).is_err());
        historical.insert(
            "contract".to_owned(),
            canonical.get("contract").unwrap().clone(),
        );
        assert!(EntrySkillContract::parse(&Value::Object(historical)).is_err());
    }

    #[test]
    fn entry_skill_refuses_invalid_contract_rules() {
        let canonical: Value =
            serde_json::from_str(include_str!("../../../.claude/examples/skill.json")).unwrap();
        let rule = canonical.pointer("/contract/rules/0").unwrap().clone();
        for (field, rejected) in [
            ("rules", json!([null])),
            ("rules", json!([{}])),
            ("rules", json!(vec![rule; 129])),
            ("rules", json!([])),
            ("contract_id", json!("Invalid Contract")),
        ] {
            let mut skill = canonical.clone();
            skill
                .pointer_mut("/contract")
                .unwrap()
                .as_object_mut()
                .unwrap()
                .insert(field.to_owned(), rejected);
            assert!(
                matches!(
                    EntrySkillContract::parse(&skill),
                    Err(StoreError::InvalidArgument { .. })
                ),
                "{field} must conform to R7"
            );
        }
    }

    fn definition(profile: &str, model_policy: Option<&str>) -> Value {
        let mut definition = json!({"schema_version": profile, "bindings": {}, "body": {}});
        if let Some(policy) = model_policy {
            definition
                .as_object_mut()
                .expect("the fixture definition is an object")
                .insert("model_policy".to_owned(), json!(policy));
        }
        definition
    }

    // T-F012-018 / AC-F012-018 / REQ-MODEL-018 — la politique se lit dans la définition
    // engagée du run.
    #[test]
    fn reads_the_policy_of_the_engaged_definition() {
        assert_eq!(
            definition_model_policy(&definition("unleash.workflow.v1", None)).unwrap(),
            ModelPolicy::AllowedBounded
        );
        for profile in ["unleash.workflow.v1.1", "unleash.workflow.v1.2"] {
            assert_eq!(
                definition_model_policy(&definition(profile, Some("forbidden"))).unwrap(),
                ModelPolicy::Forbidden,
                "{profile}"
            );
            assert_eq!(
                definition_model_policy(&definition(profile, Some("allowed_bounded"))).unwrap(),
                ModelPolicy::AllowedBounded,
                "{profile}"
            );
        }
        // A restriction carried by a profile that cannot declare it still restricts.
        assert_eq!(
            definition_model_policy(&definition("unleash.workflow.v1", Some("forbidden"))).unwrap(),
            ModelPolicy::Forbidden
        );
    }

    // T-F012-018 / AC-F012-018 / REQ-MODEL-018 — une politique illisible n'est jamais une
    // autorisation.
    #[test]
    fn refuses_an_unusable_policy() {
        for (profile, policy) in [
            ("unleash.workflow.v1.1", None),
            ("unleash.workflow.v1.2", None),
            ("unleash.workflow.v1.1", Some("Forbidden")),
            ("unleash.workflow.v1.2", Some("unbounded")),
            ("unleash.workflow.v1", Some("unbounded")),
        ] {
            assert!(
                matches!(
                    definition_model_policy(&definition(profile, policy)),
                    Err(StoreError::InvalidArgument { reason: None, .. })
                ),
                "{profile} {policy:?}"
            );
        }
        let mut numeric = definition("unleash.workflow.v1.1", None);
        numeric
            .as_object_mut()
            .unwrap()
            .insert("model_policy".to_owned(), json!(0));
        assert!(definition_model_policy(&numeric).is_err());
    }

    // T-F012-018 / AC-F012-018 / REQ-MODEL-018 — seul `forbidden` refuse l'activation d'une
    // tâche d'agent.
    #[test]
    fn refuses_an_agent_task_only_under_forbidden() {
        require_agent_task_allowed(ModelPolicy::AllowedBounded, "develop").unwrap();
        let error = require_agent_task_allowed(ModelPolicy::Forbidden, "develop").unwrap_err();
        assert!(matches!(
            error,
            StoreError::CapabilityDenied {
                reason: ReasonCode::ModelCallsForbidden,
                ..
            }
        ));
        assert_eq!(error.error_code(), ErrorCode::CapabilityDenied);
        assert_eq!(error.retry_class(), RetryClass::Never);
    }
}

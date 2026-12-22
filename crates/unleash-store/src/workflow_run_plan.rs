// SPDX-License-Identifier: Apache-2.0
//! Resolve a published workflow and its exact role, skill, contract and scope inputs.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{DeserializeOwned, IgnoredAny},
};
use serde_json::{Map, Value, json};
use unleash_domain::{
    MissionId, ModelPolicy, ProjectId, Revision, Sha256Digest, skill::is_supported_skill_format,
};
use unleash_protocol::{
    MAX_FRAME_BYTES, ProtocolError, ReasonCode, canonical_sha256,
    dto::workflows_auto::AutomationMode, from_json_str_strict,
};
use uuid::Uuid;

use crate::{
    RegistryEntryKey, RegistryVersionKey, StoreConfig, StoreError, WorkflowEntryContract,
    WorkflowEntryRulePass, WorkflowValidationRegistryEntry, WorkflowValidationRegistryScope,
    objects::{read_verified_evidence_bytes_bounded, read_verified_object_bytes_conn},
    workflow_activation::push_workflow_children,
    workflow_publication::RunPublicationProvenance,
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
    pub(crate) schema_version: String,
    #[serde(rename = "role_id")]
    pub(crate) id: String,
    pub(crate) version: u32,
    pub(crate) scope: RegistryScope,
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

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RunAutomationPlan {
    pub automation_version_id: String,
    pub data_revision_id: String,
    pub automation_mode: String,
    pub model_policy: String,
    pub driver_manifest_hash: Sha256Digest,
    pub contract_manifest_hash: Sha256Digest,
    pub data_content_hash: Sha256Digest,
}

#[derive(Debug, Clone)]
pub(crate) struct ResolvedAutomationRun {
    pub automation_version_id: String,
    pub data_revision_id: String,
    pub automation_mode: String,
    pub model_policy: String,
    pub workflow_version_id: String,
    pub driver_manifest_hash: Sha256Digest,
    pub contract_manifest_hash: Sha256Digest,
    pub data_content_hash: Sha256Digest,
}

impl ResolvedAutomationRun {
    fn to_plan(&self) -> RunAutomationPlan {
        RunAutomationPlan {
            automation_version_id: self.automation_version_id.clone(),
            data_revision_id: self.data_revision_id.clone(),
            automation_mode: self.automation_mode.clone(),
            model_policy: self.model_policy.clone(),
            driver_manifest_hash: self.driver_manifest_hash,
            contract_manifest_hash: self.contract_manifest_hash,
            data_content_hash: self.data_content_hash,
        }
    }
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
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub reconciliation_sources: BTreeMap<String, Sha256Digest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation: Option<RunAutomationPlan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inputs: Option<Map<String, Value>>,
}

pub(crate) struct PlanSource<'a> {
    pub project_id: ProjectId,
    pub mission_id: MissionId,
    pub mission_revision: Revision,
    pub workflow_version_id: &'a str,
    pub scope_manifest_hash: Sha256Digest,
    pub publication: Option<&'a RunPublicationProvenance>,
    pub automation: Option<&'a ResolvedAutomationRun>,
    pub inputs: Option<&'a Map<String, Value>>,
}

pub(crate) fn resolve(
    conn: &Connection,
    config: &StoreConfig,
    source: &PlanSource<'_>,
) -> Result<(RunPlan, BTreeMap<String, String>), StoreError> {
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
    let (workflow, catalogue) = if let Some(publication) = source.publication {
        let document: Value = read_document(conn, config, definition_hash)?;
        publication.require_definition(definition_hash, &document)?;
        let workflow = Definition::deserialize(document).map_err(ProtocolError::Json)?;
        (
            workflow,
            Some(publication.catalogue(conn, source.project_id)?),
        )
    } else {
        (read_document(conn, config, definition_hash)?, None)
    };
    if !matches!(
        workflow.schema_version.as_str(),
        "unleash.workflow.v1" | "unleash.workflow.v1.1" | "unleash.workflow.v1.2"
    ) {
        return Err(invalid("unsupported published workflow definition"));
    }
    let sources = resolve_node_inputs(&workflow, &scopes)?;
    let resolve_version = |kind: &str, reference: &VersionRef| match &catalogue {
        Some(catalogue) => catalogue.resolve_version(conn, source.project_id, kind, reference),
        None => registry_version(conn, source.project_id, kind, reference),
    };
    let mut bindings = BTreeMap::new();
    for (id, slot) in workflow.bindings {
        let binding = match slot {
            Slot::Fixed { role } => {
                resolve_role(conn, config, &role, &resolve_version, catalogue.is_some())?
            }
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
    let plan = RunPlan {
        schema_version: 1,
        workflow_version_id: source.workflow_version_id.to_owned(),
        definition_hash,
        mission_id: source.mission_id,
        mission_revision: source.mission_revision,
        scope_manifest_hash: source.scope_manifest_hash,
        scopes: scopes.scopes,
        bindings,
        automation: source.automation.map(ResolvedAutomationRun::to_plan),
        inputs: source.inputs.cloned(),
        reconciliation_sources: BTreeMap::new(),
    };
    Ok((plan, sources))
}

fn resolve_node_inputs(
    workflow: &Definition,
    scopes: &MissionScopes,
) -> Result<BTreeMap<String, String>, StoreError> {
    let mut sources = BTreeMap::new();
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
        if node.get("kind").and_then(Value::as_str) == Some("action")
            && node.pointer("/operation/id").and_then(Value::as_str) == Some("demo.data.reconcile")
            && node.pointer("/operation/version").and_then(Value::as_u64) == Some(1)
            && node.pointer("/contract_profile/id").and_then(Value::as_str)
                == Some("demo.contract.reconciliation")
            && node
                .pointer("/contract_profile/version")
                .and_then(Value::as_u64)
                == Some(1)
        {
            let literal = |key: &str| {
                node.get("inputs")
                    .and_then(|i| i.get(key))
                    .filter(|v| v.get("source").and_then(Value::as_str) == Some("literal"))
                    .and_then(|v| v.get("value"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid("reconciliation requires literal CSV sources"))
            };
            let right = literal("right_source")?;
            if right != literal("left_source")? {
                let id = node
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid("missing reconciliation id"))?;
                if !node
                    .get("scope_key")
                    .and_then(Value::as_str)
                    .is_some_and(|k| scopes.scopes.contains_key(k))
                    || sources.insert(id.to_owned(), right.to_owned()).is_some()
                {
                    return Err(invalid(
                        "ambiguous reconciliation identity or undeclared scope",
                    ));
                }
            }
        }
        push_workflow_children(&mut pending, node);
    }
    Ok(sources)
}

pub(crate) fn resolve_role(
    conn: &Connection,
    config: &StoreConfig,
    requested: &VersionRef,
    resolve_version: &impl Fn(&str, &VersionRef) -> Result<RegistryVersion, StoreError>,
    from_publication: bool,
) -> Result<RunBinding, StoreError> {
    let role = resolve_version("role", requested)?;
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
    let skills = document
        .skills
        .iter()
        .map(|reference| resolve_version("skill", reference))
        .collect::<Result<Vec<_>, _>>()?;
    let entry_skill = resolve_version("skill", &document.entry_skill)?;
    let contracts = document
        .contracts
        .iter()
        .map(|reference| resolve_version("contract", reference))
        .collect::<Result<Vec<_>, _>>()?;
    for version in skills.iter().chain(&contracts) {
        let bytes = read_verified_object_bytes_conn(conn, config, version.content_hash)?;
        if from_publication && version == &entry_skill {
            let skill: Value = decode_document(&bytes)?;
            if !is_supported_skill_format(&skill) {
                return Err(invalid("unsupported published entry skill definition"));
            }
        }
    }
    Ok(RunBinding::Bound {
        role,
        entry_skill: Box::new(entry_skill),
        skills,
        contracts,
        execution_versions: None,
    })
}

pub(crate) fn registry_version(
    conn: &Connection,
    project: ProjectId,
    kind: &str,
    reference: &VersionRef,
) -> Result<RegistryVersion, StoreError> {
    registry_version_by_coordinates(
        conn,
        project,
        kind,
        &reference.id,
        u64::from(reference.version),
        reference.scope.as_ref(),
    )
}

pub(crate) fn registry_version_by_coordinates(
    conn: &Connection,
    project: ProjectId,
    kind: &str,
    entry_id: &str,
    version: u64,
    scope: Option<&RegistryScope>,
) -> Result<RegistryVersion, StoreError> {
    let requested_kind = scope.map(|scope| scope.kind.as_str());
    let requested_owner = scope.and_then(RegistryScope::owner);
    if entry_id.trim().is_empty()
        || version == 0
        || (requested_kind.is_some() && requested_owner.is_none())
    {
        return Err(invalid("invalid registry version reference"));
    }
    let version = i64::try_from(version)
        .map_err(|_| invalid("registry version exceeds SQLite integer range"))?;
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
                entry_id,
                version,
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
            "no unique published {kind} version for {entry_id}"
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
    project: ProjectId,
    id: &str,
    version: u32,
    digest: Sha256Digest,
) -> Result<String, StoreError> {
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
           AND (v.publication_project_id=?2 OR NOT EXISTS (
                SELECT 1 FROM workflow_publication_versions p
                 WHERE p.workflow_version_id=v.workflow_version_id))
         LIMIT 2",
    )?;
    let mut rows = statement.query(params![digest.to_string(), project.to_string()])?;
    let unavailable = || {
        StoreError::EvidenceUnavailable(
            "exact published workflow unavailable or ambiguous".to_owned(),
        )
    };
    let key = rows.next()?.ok_or_else(unavailable)?.get(0)?;
    if rows.next()?.is_some() {
        return Err(unavailable());
    }
    verify_workflow_version_identity(conn, config, id, version, digest)?;
    Ok(key)
}

pub(crate) fn verify_workflow_version_identity(
    conn: &Connection,
    config: &StoreConfig,
    id: &str,
    version: u32,
    digest: Sha256Digest,
) -> Result<(), StoreError> {
    #[derive(Deserialize)]
    struct DefinitionIdentity {
        workflow_id: String,
        version: u32,
    }
    let identity: DefinitionIdentity = read_document(conn, config, digest)?;
    if identity.workflow_id != id || identity.version != version {
        return Err(StoreError::EvidenceUnavailable(
            "workflow source identity and digest differ".to_owned(),
        ));
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Résolution fermée d'une source AutomationVersion publiée et de sa révision de données"
)]
pub(crate) fn resolve_automation_version(
    conn: &Connection,
    config: &StoreConfig,
    project: ProjectId,
    id: &str,
    version: u32,
    digest: Sha256Digest,
    mode: AutomationMode,
    data_revision_ref: &str,
) -> Result<ResolvedAutomationRun, StoreError> {
    if id.trim().is_empty() || version == 0 || data_revision_ref.trim().is_empty() {
        return Err(invalid(
            "automation source requires an exact identity, version, and data_revision_ref",
        ));
    }
    let mode_str = match mode {
        AutomationMode::Replay => "replay",
        AutomationMode::Supervised => "supervised",
        _ => return Err(invalid("unsupported automation mode")),
    };
    let mut stmt = conn.prepare(
        "SELECT av.automation_version_id, rv.publication_state
         FROM automation_versions av
         JOIN registry_versions rv ON rv.registry_version_id = av.registry_version_id
         WHERE rv.entry_kind = 'automation'
           AND (av.automation_version_id = ?1 OR rv.entry_id = ?1)
           AND rv.version = ?2
           AND av.content_hash = ?3
           AND ((rv.scope_kind = 'global' AND rv.scope_owner_key = 'global')
                OR (rv.scope_kind = 'project' AND rv.scope_owner_key = ?4))
         LIMIT 2",
    )?;
    let mut rows = stmt.query(params![
        id,
        version,
        digest.as_prefixed_str(),
        project.to_string(),
    ])?;
    let unavailable = || {
        StoreError::EvidenceUnavailable(
            "exact published automation version unavailable or ambiguous".to_owned(),
        )
    };
    let Some(first) = rows.next()? else {
        return Err(unavailable());
    };
    let automation_version_id: String = first.get(0)?;
    let publication_state: String = first.get(1)?;
    if rows.next()?.is_some() {
        return Err(unavailable());
    }
    match publication_state.as_str() {
        "published" => {}
        "revoked" => {
            return Err(StoreError::CapabilityDenied {
                reason: ReasonCode::DefinitionRevoked,
                message: format!("automation version '{automation_version_id}' is revoked"),
            });
        }
        _ => return Err(unavailable()),
    }
    require_live_object_record(conn, digest)?;

    let mode_row: Option<(String, String, String, String)> = conn
        .query_row(
            "SELECT workflow_version_id, model_policy, driver_manifest_hash, contract_manifest_hash
             FROM automation_version_modes
             WHERE automation_version_id = ?1 AND automation_mode = ?2",
            params![automation_version_id, mode_str],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((workflow_version_id, model_policy, driver_hash_str, contract_hash_str)) = mode_row
    else {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::AutomationModePolicyMismatch),
            message: format!(
                "automation_mode '{mode_str}' is not published for version '{automation_version_id}'"
            ),
        });
    };
    let expected_policy = if mode_str == "replay" {
        "forbidden"
    } else {
        "allowed_bounded"
    };
    if model_policy != expected_policy {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::AutomationModePolicyMismatch),
            message: "mode/model_policy mismatch on published automation mode".to_owned(),
        });
    }
    let driver_manifest_hash = parse_hash(&driver_hash_str)?;
    let contract_manifest_hash = parse_hash(&contract_hash_str)?;
    require_live_object_record(conn, driver_manifest_hash)?;
    require_live_object_record(conn, contract_manifest_hash)?;
    let wf_content_hash = workflow_hash(conn, &workflow_version_id, false)?;
    let (data_content_hash, row_count) =
        resolve_automation_data_revision(conn, project, data_revision_ref)?;
    let workflow: Value = read_document(conn, config, wf_content_hash)?;
    verify_automation_workflow_bounds(&workflow, mode_str, row_count)?;

    Ok(ResolvedAutomationRun {
        automation_version_id,
        data_revision_id: data_revision_ref.to_owned(),
        automation_mode: mode_str.to_owned(),
        model_policy,
        workflow_version_id,
        driver_manifest_hash,
        contract_manifest_hash,
        data_content_hash,
    })
}

fn resolve_automation_data_revision(
    conn: &Connection,
    project: ProjectId,
    data_revision_ref: &str,
) -> Result<(Sha256Digest, u64), StoreError> {
    let dr_row: Option<(String, String, i64, Option<String>)> = conn
        .query_row(
            "SELECT sb.project_id, adr.content_hash, adr.row_count, adr.validation_report_id
             FROM automation_data_revisions adr
             JOIN source_bindings sb ON sb.source_binding_id = adr.source_binding_id
             WHERE adr.data_revision_id = ?1",
            [data_revision_ref],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((dr_proj, dr_hash_str, row_count_i64, rep_id_opt)) = dr_row else {
        return Err(StoreError::NotFound(format!(
            "révision de données introuvable : '{data_revision_ref}'"
        )));
    };
    if dr_proj != project.to_string() {
        return Err(StoreError::NotFound(format!(
            "révision de données introuvable dans le projet : '{data_revision_ref}'"
        )));
    }
    let data_content_hash = parse_hash(&dr_hash_str)?;
    require_live_object_record(conn, data_content_hash)?;
    let row_count = u64::try_from(row_count_i64).map_err(|_| {
        StoreError::InvariantViolation("negative data_revision row_count".to_owned())
    })?;
    if let Some(ref rep_id) = rep_id_opt {
        let rep_result: Option<String> = conn
            .query_row(
                "SELECT result FROM evaluation_reports WHERE evaluation_report_id = ?1",
                [rep_id],
                |r| r.get(0),
            )
            .optional()?;
        if rep_result.as_deref() == Some("failed") {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: format!(
                    "data revision '{data_revision_ref}' failed validation report '{rep_id}'"
                ),
            });
        }
    }
    Ok((data_content_hash, row_count))
}

fn require_live_object_record(conn: &Connection, hash: Sha256Digest) -> Result<(), StoreError> {
    let live: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM object_records WHERE object_hash = ?1 AND state = 'live')",
        [hash.to_string()],
        |r| r.get(0),
    )?;
    if !live {
        return Err(StoreError::EvidenceUnavailable(format!(
            "referenced object {} is not live",
            hash.as_prefixed_str()
        )));
    }
    Ok(())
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
        .ok_or_else(workflow_version_unavailable)?;
    let hash = parse_hash(&hash)?;
    require_reference(conn, "workflow_version", version, "content_hash", hash)?;
    Ok(hash)
}

pub(crate) fn workflow_version_unavailable() -> StoreError {
    StoreError::EvidenceUnavailable("published workflow version unavailable".to_owned())
}

pub(crate) fn read_document<T: DeserializeOwned>(
    conn: &Connection,
    config: &StoreConfig,
    hash: Sha256Digest,
) -> Result<T, StoreError> {
    let bytes = read_verified_object_bytes_conn(conn, config, hash)?;
    decode_document(&bytes)
}

fn read_worker_document<T: DeserializeOwned>(
    conn: &Connection,
    config: &StoreConfig,
    hash: Sha256Digest,
) -> Result<T, StoreError> {
    let bytes = read_verified_evidence_bytes_bounded(conn, config, hash, MAX_FRAME_BYTES)?;
    decode_document(&bytes)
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
    load_retained_manifest(conn, target, |hash| read_document(conn, config, hash))
}

pub(crate) fn load_worker_run_manifest(
    conn: &Connection,
    config: &StoreConfig,
    target: &RunManifestTarget<'_>,
) -> Result<RunPlan, StoreError> {
    load_run_manifest_bounded(conn, config, target, MAX_FRAME_BYTES)
}

pub(crate) fn load_run_manifest_bounded(
    conn: &Connection,
    config: &StoreConfig,
    target: &RunManifestTarget<'_>,
    max_bytes: usize,
) -> Result<RunPlan, StoreError> {
    load_retained_manifest(conn, target, |hash| {
        let bytes = read_verified_evidence_bytes_bounded(conn, config, hash, max_bytes)?;
        decode_document(&bytes)
    })
}

fn load_retained_manifest(
    conn: &Connection,
    target: &RunManifestTarget<'_>,
    read: impl FnOnce(Sha256Digest) -> Result<RunPlan, StoreError>,
) -> Result<RunPlan, StoreError> {
    require_run_manifest(conn, &target.run.to_string(), target.bundle_hash)?;
    let plan = read(target.bundle_hash)?;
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
    pinned_contract: RegistryVersion,
}

impl TaskWorkerRole {
    fn require_assigned_role(
        &self,
        conn: &Connection,
        assigned_role_version: &str,
    ) -> Result<(), StoreError> {
        if self.version_id != assigned_role_version {
            return Err(StoreError::EvidenceUnavailable(
                "assignment role differs from the role pinned to the task".to_owned(),
            ));
        }
        require_registry_version(conn, &self.version_id, self.content_hash, true)
    }

    pub(crate) fn assigned_primary_skill(
        self,
        conn: &Connection,
        assignment: Uuid,
        assigned_role_version: &str,
    ) -> Result<VersionRef, StoreError> {
        self.require_assigned_role(conn, assigned_role_version)?;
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

    pub(crate) fn pinned_entry_skill(
        self,
        conn: &Connection,
        project: ProjectId,
        assigned_role_version: &str,
    ) -> Result<WorkflowValidationRegistryEntry, StoreError> {
        self.require_assigned_role(conn, assigned_role_version)?;
        let pinned = self.pinned_skill;
        let requested = self.primary_skill;
        let unavailable = || {
            StoreError::EvidenceUnavailable("pinned entry skill identity unavailable".to_owned())
        };
        let owner = pinned.scope.owner().ok_or_else(unavailable)?;
        let scope = match pinned.scope.kind.as_str() {
            "global" if owner == "global" => WorkflowValidationRegistryScope::Global,
            "project" if owner == project.to_string() => {
                WorkflowValidationRegistryScope::Project(project)
            }
            _ => return Err(unavailable()),
        };
        if requested.scope.as_ref().is_some_and(|requested_scope| {
            requested_scope.kind != pinned.scope.kind || requested_scope.owner() != Some(owner)
        }) {
            return Err(unavailable());
        }
        require_registry_version(conn, &pinned.id, pinned.content_hash, true)?;
        let exact: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM registry_versions
              WHERE registry_version_id=?1 AND entry_kind='skill' AND entry_id=?2
                AND version=?3 AND scope_kind=?4 AND scope_owner_key=?5)",
            params![
                pinned.id,
                requested.id,
                requested.version,
                pinned.scope.kind,
                owner
            ],
            |row| row.get(0),
        )?;
        if !exact {
            return Err(unavailable());
        }
        Ok(WorkflowValidationRegistryEntry {
            entry_kind: "skill".to_owned(),
            scope,
            entry_id: RegistryEntryKey(requested.id),
            version: u64::from(requested.version),
            registry_version_id: RegistryVersionKey(pinned.id),
            content_hash: pinned.content_hash,
        })
    }

    pub(crate) fn read_pinned_entry_contract(
        &self,
        conn: &Connection,
        config: &StoreConfig,
        project: ProjectId,
    ) -> Result<(WorkflowValidationRegistryEntry, Value), StoreError> {
        let pinned = &self.pinned_contract;
        let entry = pinned.contract_entry(conn, project)?;
        let profile = read_worker_document(conn, config, pinned.content_hash)?;
        Ok((entry, profile))
    }
}

impl RegistryVersion {
    fn contract_entry(
        &self,
        conn: &Connection,
        project: ProjectId,
    ) -> Result<WorkflowValidationRegistryEntry, StoreError> {
        let unavailable =
            || StoreError::EvidenceUnavailable("pinned entry contract unavailable".to_owned());
        let owner = self.scope.owner().ok_or_else(unavailable)?;
        let scope = match self.scope.kind.as_str() {
            "global" if owner == "global" => WorkflowValidationRegistryScope::Global,
            "project" if owner == project.to_string() => {
                WorkflowValidationRegistryScope::Project(project)
            }
            _ => return Err(unavailable()),
        };
        require_registry_version(conn, &self.id, self.content_hash, true)?;
        let (entry_id, version): (String, i64) = conn
            .query_row(
                "SELECT entry_id, version FROM registry_versions
                  WHERE registry_version_id=?1 AND entry_kind='contract'
                    AND scope_kind=?2 AND scope_owner_key=?3",
                params![self.id, self.scope.kind, owner],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or_else(unavailable)?;
        let version = u64::try_from(version).map_err(|_| unavailable())?;
        Ok(WorkflowValidationRegistryEntry {
            entry_kind: "contract".to_owned(),
            scope,
            entry_id: RegistryEntryKey(entry_id),
            version,
            registry_version_id: RegistryVersionKey(self.id.clone()),
            content_hash: self.content_hash,
        })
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
        self.resolve_bound_worker_role(
            (conn, config),
            run_id,
            task,
            scope,
            contract,
            entry_skill_check,
            |hash| {
                let document: Role = read_document(conn, config, hash)?;
                if !matches!(document.level, Some(WorkflowLevel::N)) {
                    return Err(invalid("task agent requires a retained role at level N"));
                }
                Ok(document)
            },
        )
    }

    pub(crate) fn resolve_claimed_worker_role(
        &self,
        (conn, config): (&Connection, &StoreConfig),
        run_id: unleash_domain::RunId,
        task: &Value,
        scope: &ExecutionScope,
        contract: &str,
    ) -> Result<TaskWorkerRole, StoreError> {
        self.resolve_bound_worker_role(
            (conn, config),
            run_id,
            task,
            scope,
            contract,
            EntrySkillCheck::Immediate,
            |hash| read_worker_document(conn, config, hash),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_bound_worker_role(
        &self,
        (conn, config): (&Connection, &StoreConfig),
        run_id: unleash_domain::RunId,
        task: &Value,
        scope: &ExecutionScope,
        contract: &str,
        entry_skill_check: EntrySkillCheck,
        read: impl FnOnce(Sha256Digest) -> Result<Role, StoreError>,
    ) -> Result<TaskWorkerRole, StoreError> {
        let (role, entry_skill, contract) = self.bound_role(
            (conn, config),
            run_id,
            task,
            (&scope.scope_id, scope.scope_revision),
            contract,
            entry_skill_check,
        )?;
        let document = read(role.content_hash)?;
        Ok(TaskWorkerRole {
            version_id: role.id,
            content_hash: role.content_hash,
            primary_skill: document.entry_skill,
            pinned_skill: entry_skill,
            pinned_contract: contract,
        })
    }

    /// Resolve the role, entry skill and contract of the node's retained slot and execution scope.
    pub(crate) fn bound_role(
        &self,
        (conn, config): (&Connection, &StoreConfig),
        run_id: unleash_domain::RunId,
        task: &Value,
        (scope_id, scope_revision): (&str, Revision),
        contract: &str,
        entry_skill_check: EntrySkillCheck,
    ) -> Result<(RegistryVersion, RegistryVersion, RegistryVersion), StoreError> {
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
        let contract = contracts
            .into_iter()
            .find(|version| version.id == contract)
            .ok_or_else(|| {
                invalid("task coordinates do not match a contract pinned to its slot")
            })?;
        Ok((role, entry_skill, contract))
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
        if let Some(auto) = &self.automation {
            let pub_state: Option<String> = conn
                .query_row(
                    "SELECT rv.publication_state
                     FROM automation_versions av
                     JOIN registry_versions rv ON rv.registry_version_id = av.registry_version_id
                     JOIN automation_version_modes avm ON avm.automation_version_id = av.automation_version_id
                     WHERE av.automation_version_id = ?1
                       AND avm.automation_mode = ?2
                       AND avm.workflow_version_id = ?3
                       AND avm.model_policy = ?4
                       AND avm.driver_manifest_hash = ?5
                       AND avm.contract_manifest_hash = ?6",
                    params![
                        auto.automation_version_id,
                        auto.automation_mode,
                        self.workflow_version_id,
                        auto.model_policy,
                        auto.driver_manifest_hash.as_prefixed_str(),
                        auto.contract_manifest_hash.as_prefixed_str(),
                    ],
                    |r| r.get(0),
                )
                .optional()?;
            let valid_state = match pub_state.as_deref() {
                Some("published") => true,
                Some("deprecated") => allow_deprecated,
                Some("revoked") => {
                    return Err(StoreError::CapabilityDenied {
                        reason: ReasonCode::DefinitionRevoked,
                        message: format!(
                            "automation version '{}' was revoked before start",
                            auto.automation_version_id
                        ),
                    });
                }
                _ => false,
            };
            if !valid_state {
                return Err(StoreError::EvidenceUnavailable(
                    "automation version or mode changed before run admission".to_owned(),
                ));
            }
            require_live_object_record(conn, auto.driver_manifest_hash)?;
            require_live_object_record(conn, auto.contract_manifest_hash)?;
            require_live_object_record(conn, auto.data_content_hash)?;
        }
        Ok(())
    }
}

/// Initial transition and budget resolved against the retained definition.
#[derive(Debug, Clone)]
pub(crate) struct RunEntry {
    pub kind: RunEntryKind,
    pub max_duration_seconds: u32,
    pub max_step_activations: u32,
    pub activations: u32,
}

#[derive(Debug, Clone)]
pub(crate) enum RunEntryKind {
    Task(EntryTask),
    MechanicalReplay(EntryMechanicalReplay),
    Fail {
        node_id: String,
        code: String,
        message: String,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct ForEachCursorSeed {
    pub loop_id: String,
    pub data_digest: Sha256Digest,
    pub data_revision_ref: Option<String>,
    pub item_count: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct EntryMechanicalReplay {
    pub node_id: String,
    pub cursors: Vec<ForEachCursorSeed>,
    pub scope_ids: Vec<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct EntryTask {
    pub node_id: String,
    pub scope: ExecutionScope,
    pub contract_version_id: String,
    pub timeout_seconds: u32,
    /// Policy of the engaged definition; the writer refuses on it before the first effect.
    pub model_policy: ModelPolicy,
    pub contract_verdict: Option<Box<EntryContractVerdict>>,
}

#[derive(Debug, Clone)]
pub(crate) struct EntryContractVerdict {
    pub skill: RegistryVersion,
    pub contract: RegistryVersion,
    entry: WorkflowValidationRegistryEntry,
    pub input_sha256: Sha256Digest,
    pub execution_versions: Value,
    pub rule_results: Vec<WorkflowEntryRulePass>,
}

impl EntryContractVerdict {
    pub(crate) fn revalidate_pin(
        &self,
        conn: &Connection,
        project: ProjectId,
    ) -> Result<(), StoreError> {
        if self.contract.contract_entry(conn, project)? != self.entry {
            return Err(StoreError::EvidenceUnavailable(
                "pinned entry contract changed before recording its verdict".to_owned(),
            ));
        }
        Ok(())
    }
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

#[derive(Deserialize)]
struct EntrySkill {
    #[serde(default, deserialize_with = "present_contract_reference")]
    contract: Option<SkillContractReference>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillContractReference {
    contract_id: String,
    version: u32,
    #[serde(rename = "rules")]
    _rules: Vec<IgnoredAny>,
}

fn present_contract_reference<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let object = Map::<String, Value>::deserialize(deserializer)?;
    T::deserialize(Value::Object(object))
        .map(Some)
        .map_err(serde::de::Error::custom)
}

impl EntrySkill {
    fn parse(document: &Value) -> Result<Self, StoreError> {
        // REQ-SKILL-005 / ADR-23 : un skill ne porte que `contract`, jamais `contract_profile`.
        if document.get("contract_profile").is_some() {
            return Err(invalid("entry skill does not support contract_profile"));
        }
        Self::deserialize(document).map_err(|error| ProtocolError::Json(error).into())
    }

    fn retained_contract<'a>(
        self,
        conn: &Connection,
        contracts: &'a [RegistryVersion],
    ) -> Result<&'a RegistryVersion, StoreError> {
        let contract = self
            .contract
            .ok_or_else(|| invalid("missing entry skill contract reference"))?;
        // The role's retained versions provide the scope of a canonical reference.
        let requested = VersionRef {
            id: contract.contract_id,
            version: contract.version,
            scope: None,
        };
        retained_entry_contract(conn, contracts, &requested)
    }
}

impl RunPlan {
    /// Resolve the deliberately bounded integration profile from immutable Run inputs.
    pub(crate) fn fast_forward_integration_inputs(
        &self,
        conn: &Connection,
        config: &StoreConfig,
        selection: &unleash_protocol::git_integration::PrepareIntegrationPayload,
    ) -> Result<Option<(Value, Value)>, StoreError> {
        self.revalidate_start(conn)?;
        let workflow: Value = read_document(conn, config, self.definition_hash)?;
        let expected = json!({
            "source_missions": [selection.mission_id],
            "target_ref": selection.target_ref,
            "strategy": "ff_only",
        });
        let Some(task) = workflow.get("body") else {
            return Ok(None);
        };
        let scope_is_bound = task
            .get("scope_key")
            .and_then(Value::as_str)
            .is_some_and(|key| self.scopes.contains_key(key));
        if task.get("kind").and_then(Value::as_str) != Some("task")
            || task.get("task_type").and_then(Value::as_str) != Some("integrate")
            || !scope_is_bound
            || task.get("inputs") != Some(&expected)
        {
            return Ok(None);
        }
        let Some(RunBinding::Bound { entry_skill, .. }) = task
            .get("binding")
            .and_then(Value::as_str)
            .and_then(|binding| self.bindings.get(binding))
        else {
            return Ok(None);
        };
        let skill: Value = read_document(conn, config, entry_skill.content_hash)?;
        let strategy_is_typed = skill
            .pointer("/input_schema/properties/strategy")
            .is_some_and(|property| {
                property.get("type").and_then(Value::as_str) == Some("string")
                    && property
                        .get("enum")
                        .and_then(Value::as_array)
                        .is_some_and(|values| values.contains(&json!("ff_only")))
            });
        let integration_is_declared = skill
            .get("requested_capabilities")
            .and_then(Value::as_array)
            .is_some_and(|capabilities| capabilities.contains(&json!("git.integrate")));
        Ok(skill
            .get("input_schema")
            .filter(|_| strategy_is_typed && integration_is_declared)
            .map(|schema| (schema.clone(), expected)))
    }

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

    pub(crate) fn start_entry(
        &self,
        conn: &Connection,
        config: &StoreConfig,
        project: ProjectId,
        run_id: unleash_domain::RunId,
        evaluate: impl FnOnce(
            WorkflowEntryContract<'_>,
        ) -> Result<Vec<WorkflowEntryRulePass>, StoreError>,
    ) -> Result<RunEntry, StoreError> {
        self.revalidate_start(conn)?;
        let workflow: Value = read_document(conn, config, self.definition_hash)?;
        let budget: StartBudget = serde_json::from_value(
            workflow
                .get("budget")
                .cloned()
                .ok_or_else(|| invalid("missing run budget"))?,
        )
        .map_err(|_| invalid("invalid retained run budget"))?;
        let root_failure = workflow.pointer("/body/kind").and_then(Value::as_str) == Some("fail");
        let profile = workflow.get("schema_version").and_then(Value::as_str);
        let body = workflow
            .get("body")
            .ok_or_else(|| invalid("missing workflow body"))?;
        let mechanical_zero_agents = matches!(
            profile,
            Some("unleash.workflow.v1.1" | "unleash.workflow.v1.2")
        ) && !root_failure
            && matches!(
                definition_model_policy(&workflow),
                Ok(ModelPolicy::Forbidden)
            )
            && !ast_contains_task_node(body)
            && has_zero_model_budget(&workflow);
        let allows_zero_agents = (root_failure
            && matches!(
                profile,
                Some("unleash.workflow.v1.1" | "unleash.workflow.v1.2")
            ))
            || mechanical_zero_agents;
        if !(1..=2_592_000).contains(&budget.duration_seconds)
            || !(1..=100_000).contains(&budget.step_activations)
            || budget.agent_executions > 50
            || (budget.agent_executions == 0 && !allows_zero_agents)
        {
            return Err(invalid("the retained budget cannot admit an initial task"));
        }
        let (kind, activations) = if root_failure {
            if !matches!(
                profile,
                Some("unleash.workflow.v1" | "unleash.workflow.v1.1" | "unleash.workflow.v1.2")
            ) {
                return Err(invalid("unsupported workflow definition"));
            }
            (entry_failure(body)?, 1)
        } else if mechanical_zero_agents {
            let entry = self.entry_mechanical_replay(conn, run_id, &workflow, body)?;
            // Une racine action est débitée lors de son premier envoi (FIAB-1267).
            let initial = u32::from(body.get("kind").and_then(Value::as_str) != Some("action"));
            (RunEntryKind::MechanicalReplay(entry), initial)
        } else {
            let (node_id, activations) = entry_task_path(body)?;
            let task = self.entry_task(
                (conn, config, project),
                run_id,
                &workflow,
                node_id,
                evaluate,
            )?;
            (RunEntryKind::Task(task), activations)
        };
        Ok(RunEntry {
            kind,
            max_duration_seconds: budget.duration_seconds,
            max_step_activations: budget.step_activations,
            activations,
        })
    }

    fn entry_task(
        &self,
        read: (&Connection, &StoreConfig, ProjectId),
        run_id: unleash_domain::RunId,
        workflow: &Value,
        node_id: &str,
        evaluate: impl FnOnce(
            WorkflowEntryContract<'_>,
        ) -> Result<Vec<WorkflowEntryRulePass>, StoreError>,
    ) -> Result<EntryTask, StoreError> {
        let (conn, config, _) = read;
        let task = crate::workflow_activation::verify_task_node(workflow, node_id, 1)?;
        let model_policy = definition_model_policy(workflow)?;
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
        let document: Value = read_document(conn, config, entry_skill.content_hash)?;
        if !document.is_object() {
            return Err(invalid("entry skill definition must be an object"));
        }
        if !is_supported_skill_format(&document) {
            return Err(invalid("unsupported entry skill definition"));
        }
        // REQ-SKILL-005: a model-driven entry skill conforms to the published R7 schema.
        if document.get("native_executor").is_none() {
            EntrySkillContract::parse(&document)?;
        }
        let skill = EntrySkill::parse(&document)?;
        let contract = skill.retained_contract(conn, &contracts)?;
        let contract_verdict =
            evaluate_entry_contract(read, task, (&document, &entry_skill, contract), evaluate)?;
        Ok(EntryTask {
            node_id: node_id.to_owned(),
            scope: scope.clone(),
            contract_version_id: contract.id.clone(),
            timeout_seconds,
            model_policy,
            contract_verdict,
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

    fn entry_mechanical_replay(
        &self,
        conn: &Connection,
        run_id: unleash_domain::RunId,
        workflow: &Value,
        body: &Value,
    ) -> Result<EntryMechanicalReplay, StoreError> {
        let node_id = body
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty())
            .ok_or_else(|| invalid("missing mechanical entry node identity"))?
            .to_owned();
        // CDX-UNL-025 : refuser avant engagement tout workflow contenant une action PublicationOnly
        // sans exécuteur de rejeu qualifié (refus typé, zéro activation).
        if let Some((op_id, op_ver)) = first_publication_only_action(body) {
            return Err(StoreError::CapabilityDenied {
                reason: ReasonCode::CapabilityUnavailable,
                message: format!(
                    "L'opération `{op_id}` (v{op_ver}) est déclarée PublicationOnly et ne dispose pas d'exécuteur de rejeu mécanique qualifié"
                ),
            });
        }
        let auto_data: Option<(String, String, i64)> = conn
            .query_row(
                "SELECT ar.data_revision_id, adr.content_hash, adr.row_count
                 FROM automation_runs ar
                 JOIN automation_data_revisions adr ON adr.data_revision_id = ar.data_revision_id
                 WHERE ar.run_id = ?1",
                [run_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let top_loops = collect_top_level_for_each_specs(body);
        let mut cursors = Vec::with_capacity(top_loops.len());
        let mut counts = std::collections::BTreeMap::new();
        for spec in top_loops {
            let seed =
                resolve_for_each_cursor_seed(&spec, auto_data.as_ref(), self.inputs.as_ref())?;
            if let Some(seed) = seed {
                counts.insert(seed.loop_id.clone(), seed.item_count);
                cursors.push(seed);
            }
        }
        if !counts.is_empty() {
            let mode = self
                .automation
                .as_ref()
                .map_or("replay", |a| a.automation_mode.as_str());
            verify_sized_automation_bounds(workflow, mode, &|node| {
                counts.get(node.get("id")?.as_str()?).copied()
            })?;
        }
        let scope_ids = collect_mechanical_scope_ids(body, &self.scopes);
        Ok(EntryMechanicalReplay {
            node_id,
            cursors,
            scope_ids,
        })
    }
}

fn ast_contains_task_node(root: &Value) -> bool {
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        if node.get("kind").and_then(Value::as_str) == Some("task") {
            return true;
        }
        push_workflow_children(&mut pending, node);
    }
    false
}

fn first_publication_only_action(root: &Value) -> Option<(String, u64)> {
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        if node.get("kind").and_then(Value::as_str) == Some("action") {
            let op_id = node
                .pointer("/operation/id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let op_ver = node
                .pointer("/operation/version")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            if !crate::workflow_publication::is_replay_executable_local_action(op_id, op_ver) {
                return Some((op_id.to_owned(), op_ver));
            }
        }
        push_workflow_children(&mut pending, node);
    }
    None
}

struct TopLevelForEachSpec {
    loop_id: String,
    items_path: String,
    max_items: Option<u64>,
    in_choice_branch: bool,
}

fn collect_top_level_for_each_specs(root: &Value) -> Vec<TopLevelForEachSpec> {
    let mut specs = Vec::new();
    collect_top_level_for_each_preorder(root, false, &mut specs);
    specs
}

fn collect_top_level_for_each_preorder(
    node: &Value,
    in_choice_branch: bool,
    out: &mut Vec<TopLevelForEachSpec>,
) {
    match node.get("kind").and_then(Value::as_str) {
        Some("for_each") => {
            if let (Some(loop_id), Some(items_path)) = (
                node.get("id").and_then(Value::as_str),
                node.pointer("/items/path").and_then(Value::as_str),
            ) {
                out.push(TopLevelForEachSpec {
                    loop_id: loop_id.to_owned(),
                    items_path: items_path.to_owned(),
                    max_items: node.get("max_items").and_then(Value::as_u64),
                    in_choice_branch,
                });
            }
        }
        Some("sequence") => {
            if let Some(steps) = node.get("steps").and_then(Value::as_array) {
                for step in steps {
                    collect_top_level_for_each_preorder(step, in_choice_branch, out);
                }
            }
        }
        Some("parallel") => {
            if let Some(branches) = node.get("branches").and_then(Value::as_array) {
                for branch in branches {
                    collect_top_level_for_each_preorder(branch, in_choice_branch, out);
                }
            }
        }
        Some("choice") => {
            if let Some(cases) = node.get("cases").and_then(Value::as_array) {
                for case in cases {
                    if let Some(then_node) = case.get("then") {
                        collect_top_level_for_each_preorder(then_node, true, out);
                    }
                }
            }
            if let Some(otherwise) = node.get("otherwise") {
                collect_top_level_for_each_preorder(otherwise, true, out);
            }
        }
        Some("repeat") => {
            if let Some(body) = node.get("body") {
                collect_top_level_for_each_preorder(body, in_choice_branch, out);
            }
        }
        _ => {}
    }
}

fn resolve_for_each_cursor_seed(
    spec: &TopLevelForEachSpec,
    auto_data: Option<&(String, String, i64)>,
    inputs: Option<&Map<String, Value>>,
) -> Result<Option<ForEachCursorSeed>, StoreError> {
    if !spec.items_path.starts_with("/input") {
        // Collection dérivée (`/items/...` ou `/results/...`) : validée et créée à l'activation.
        return Ok(None);
    }
    if let Some((data_rev_id, hash_str, count_i64)) = auto_data
        && spec.items_path == "/input/rows"
    {
        let count = u64::try_from(*count_i64).map_err(|_| {
            StoreError::InvariantViolation("negative data_revision row_count".to_owned())
        })?;
        if let Some(max_items) = spec.max_items
            && count > max_items
        {
            return Err(invalid(&format!(
                "for_each `{}` dépasse max_items ({count} > {max_items})",
                spec.loop_id
            )));
        }
        let digest = parse_hash(hash_str)?;
        let rev_ref = format!("data_revision:{data_rev_id}:{}", digest.as_prefixed_str());
        return Ok(Some(ForEachCursorSeed {
            loop_id: spec.loop_id.clone(),
            data_digest: digest,
            data_revision_ref: Some(rev_ref),
            item_count: count,
        }));
    }
    let items = match resolve_pinned_for_each_items(inputs, &spec.items_path) {
        Ok(items) => items,
        Err(_) if spec.in_choice_branch => return Ok(None),
        Err(err) => return Err(err),
    };
    let count = u64::try_from(items.len())
        .map_err(|_| StoreError::InvariantViolation("for_each item_count overflow".to_owned()))?;
    if let Some(max_items) = spec.max_items
        && count > max_items
    {
        return Err(invalid(&format!(
            "for_each `{}` dépasse max_items ({count} > {max_items})",
            spec.loop_id
        )));
    }
    let digest = canonical_sha256(&Value::Array(items))?;
    let rev_ref = format!(
        "pinned_input:{}:{}",
        spec.items_path,
        digest.as_prefixed_str()
    );
    Ok(Some(ForEachCursorSeed {
        loop_id: spec.loop_id.clone(),
        data_digest: digest,
        data_revision_ref: Some(rev_ref),
        item_count: count,
    }))
}

/// Résout un tableau d'items pour `for_each` depuis les entrées épinglées `CreateRun.inputs`
/// (`CDX-UNL-023`). Refuse fail-closed si l'entrée attendue manque ou n'est pas un tableau JSON.
pub(crate) fn resolve_pinned_for_each_items(
    inputs: Option<&Map<String, Value>>,
    items_path: &str,
) -> Result<Vec<Value>, StoreError> {
    let Some(map) = inputs else {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: format!(
                "for_each requiert CreateRun.inputs contenant un tableau à `{items_path}`"
            ),
        });
    };
    let root = Value::Object(map.clone());
    let resolved = if let Some(rest) = items_path.strip_prefix("/input") {
        if rest.is_empty() {
            root.get("input")
        } else {
            root.pointer(rest).or_else(|| root.pointer(items_path))
        }
    } else {
        root.pointer(items_path)
    };
    let Some(arr) = resolved.and_then(Value::as_array) else {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: format!(
                "for_each items_path `{items_path}` absent ou non-tableau dans CreateRun.inputs"
            ),
        });
    };
    Ok(arr.clone())
}

pub(crate) fn collect_mechanical_scope_ids(
    root: &Value,
    scopes: &BTreeMap<String, ExecutionScope>,
) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        if let Some(key) = node.get("scope_key").and_then(Value::as_str)
            && !key.trim().is_empty()
        {
            if let Some(scope) = scopes.get(key) {
                let _ = seen.insert(scope.scope_id.clone());
            }
            let _ = seen.insert(key.to_owned());
        }
        push_workflow_children(&mut pending, node);
    }
    seen.into_iter().collect()
}

/// Lit en best-effort sûr les `scope_id` et `scope_key` déclarés par l'AST d'un run mécanique.
///
/// Retourne `Ok(Vec::new())` lorsque le run ou son CAS/manifest est absent (fixtures synthétiques).
pub(crate) fn read_mechanical_run_scope_ids(
    conn: &Connection,
    config: &StoreConfig,
    run_id: unleash_domain::RunId,
) -> Result<Vec<String>, StoreError> {
    let row: Option<(String, String, bool, bool)> = conn
        .query_row(
            "SELECT r.effective_bundle_hash, v.content_hash,
                    EXISTS(SELECT 1 FROM object_records o WHERE o.object_hash = v.content_hash AND o.state = 'live'),
                    EXISTS(SELECT 1 FROM object_records o WHERE o.object_hash = r.effective_bundle_hash AND o.state = 'live')
             FROM workflow_runs r
             JOIN workflow_versions v ON v.workflow_version_id = r.workflow_version_id
             WHERE r.run_id = ?1",
            [run_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((bundle_hash_str, def_hash_str, def_live, bundle_live)) = row else {
        return Ok(Vec::new());
    };
    if !def_live {
        return Ok(Vec::new());
    }
    let Ok(def_hash) = parse_hash(&def_hash_str) else {
        return Ok(Vec::new());
    };
    let Ok(def_bytes) = read_verified_object_bytes_conn(conn, config, def_hash) else {
        return Ok(Vec::new());
    };
    let Ok(def_json) = serde_json::from_slice::<Value>(&def_bytes) else {
        return Ok(Vec::new());
    };
    let Some(body) = def_json.get("body") else {
        return Ok(Vec::new());
    };
    let scopes: BTreeMap<String, ExecutionScope> = if bundle_live {
        parse_hash(&bundle_hash_str)
            .ok()
            .and_then(|hash| read_verified_object_bytes_conn(conn, config, hash).ok())
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .and_then(|v| v.get("scopes").cloned())
            .and_then(|s| serde_json::from_value(s).ok())
            .unwrap_or_default()
    } else {
        BTreeMap::new()
    };
    Ok(collect_mechanical_scope_ids(body, &scopes))
}

fn has_zero_model_budget(workflow: &Value) -> bool {
    let Some(budget) = workflow.get("budget") else {
        return false;
    };
    let field = |name: &str| budget.get(name).and_then(Value::as_u64);
    matches!(
        (
            field("max_llm_calls"),
            field("max_output_tokens"),
            field("max_cost_microusd")
        ),
        (Some(0), Some(0), Some(0))
    )
}

fn verify_automation_workflow_bounds(
    workflow: &Value,
    mode_str: &str,
    row_count: u64,
) -> Result<(), StoreError> {
    verify_sized_automation_bounds(workflow, mode_str, &|_| Some(row_count))
}

fn verify_sized_automation_bounds(
    workflow: &Value,
    mode_str: &str,
    row_count: &dyn Fn(&Value) -> Option<u64>,
) -> Result<(), StoreError> {
    if !matches!(
        workflow.get("schema_version").and_then(Value::as_str),
        Some("unleash.workflow.v1.1" | "unleash.workflow.v1.2")
    ) {
        return Err(invalid("automation workflow requires v1.1 or v1.2"));
    }
    let body = workflow
        .get("body")
        .ok_or_else(|| invalid("missing workflow body"))?;
    let policy = definition_model_policy(workflow)?;
    let max_step_activations = workflow
        .pointer("/budget/max_step_activations")
        .and_then(Value::as_u64)
        .ok_or_else(|| invalid("missing budget.max_step_activations"))?;
    let max_agent_execs = workflow
        .pointer("/budget/max_agent_executions")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if mode_str == "replay" {
        if policy != ModelPolicy::Forbidden
            || ast_contains_task_node(body)
            || !has_zero_model_budget(workflow)
            || max_agent_execs != 0
        {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::AutomationModePolicyMismatch),
                message: "replay automation requires model_policy=forbidden, 0 agent tasks, and zero model budget".to_owned(),
            });
        }
    } else if policy != ModelPolicy::AllowedBounded {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::AutomationModePolicyMismatch),
            message: "supervised automation requires model_policy=allowed_bounded".to_owned(),
        });
    }

    let required = compute_json_node_activations(body, row_count)?;
    if required > max_step_activations {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: format!(
                "required activations ({required}) exceed budget.max_step_activations ({max_step_activations})"
            ),
        });
    }
    Ok(())
}

fn compute_json_node_activations(
    node: &Value,
    row_count: &dyn Fn(&Value) -> Option<u64>,
) -> Result<u64, StoreError> {
    let kind = node
        .get("kind")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("workflow node missing kind"))?;
    let bound = match kind {
        "action" | "task" => node
            .get("max_attempts")
            .and_then(Value::as_u64)
            .unwrap_or(1)
            .max(1),
        "fail" => 1,
        "sequence" => {
            let mut total = 1_u64;
            for child in node
                .get("steps")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                total = total.saturating_add(compute_json_node_activations(child, row_count)?);
            }
            total
        }
        "parallel" => {
            let mut total = 1_u64;
            for branch in node
                .get("branches")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                total = total.saturating_add(compute_json_node_activations(branch, row_count)?);
            }
            total
        }
        "choice" => {
            let mut branch_max = node
                .get("otherwise")
                .map(|n| compute_json_node_activations(n, row_count))
                .transpose()?
                .unwrap_or(0);
            for case in node
                .get("cases")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(then_node) = case.get("then") {
                    branch_max =
                        branch_max.max(compute_json_node_activations(then_node, row_count)?);
                }
            }
            1_u64.saturating_add(branch_max)
        }
        "repeat" => {
            let iters = node
                .get("max_iterations")
                .and_then(Value::as_u64)
                .ok_or_else(|| invalid("repeat missing max_iterations"))?;
            let body_cost = node
                .get("body")
                .map(|b| compute_json_node_activations(b, row_count))
                .transpose()?
                .unwrap_or(0);
            1_u64.saturating_add(iters.saturating_mul(body_cost))
        }
        "for_each" => compute_for_each_json_activations(node, row_count(node))?,
        _ => return Err(invalid("unsupported workflow node kind")),
    };
    if bound > 100_000 {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: format!("computed workflow activation bound ({bound}) exceeds 100_000"),
        });
    }
    Ok(bound)
}

fn compute_for_each_json_activations(
    node: &Value,
    row_count: Option<u64>,
) -> Result<u64, StoreError> {
    let max_items = node
        .get("max_items")
        .and_then(Value::as_u64)
        .ok_or_else(|| invalid("for_each missing max_items"))?;
    let batch_size = node
        .get("batch_size")
        .and_then(Value::as_u64)
        .filter(|&b| b > 0)
        .ok_or_else(|| invalid("for_each missing valid batch_size"))?;
    let effective_n = match row_count {
        Some(n) => {
            if n > max_items {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::ContractRejected),
                    message: format!(
                        "data revision row count ({n}) exceeds for_each.max_items ({max_items})"
                    ),
                });
            }
            n
        }
        None => max_items,
    };
    let body_cost = node
        .get("body")
        .map(|b| compute_json_node_activations(b, &|_| None))
        .transpose()?
        .unwrap_or(0);
    let after_cost = match node.get("after_batch") {
        Some(after) => compute_json_node_activations(after, &|_| None)?,
        None => 0,
    };
    let batches = if effective_n == 0 {
        0
    } else {
        effective_n.div_ceil(batch_size)
    };
    Ok(1_u64
        .saturating_add(effective_n.saturating_mul(body_cost))
        .saturating_add(batches.saturating_mul(after_cost)))
}

fn evaluate_entry_contract(
    (conn, config, project): (&Connection, &StoreConfig, ProjectId),
    task: &Value,
    (skill, skill_pin, contract_pin): (&Value, &RegistryVersion, &RegistryVersion),
    evaluate: impl FnOnce(WorkflowEntryContract<'_>) -> Result<Vec<WorkflowEntryRulePass>, StoreError>,
) -> Result<Option<Box<EntryContractVerdict>>, StoreError> {
    let rule_count = skill
        .pointer("/contract/rules")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|rule| rule.get("phase").and_then(Value::as_str) == Some("input"))
        .count();
    if rule_count == 0 {
        return Ok(None);
    }
    let entry = contract_pin.contract_entry(conn, project)?;
    let profile: Value = read_worker_document(conn, config, contract_pin.content_hash)?;
    let inputs = task
        .get("inputs")
        .ok_or_else(|| invalid("entry task inputs unavailable"))?;
    let rule_results = evaluate(WorkflowEntryContract {
        contract: &entry,
        skill,
        profile: &profile,
        inputs,
    })?;
    if rule_results.len() != rule_count {
        return Err(StoreError::EvidenceUnavailable(
            "incomplete evaluation of pinned entry rules".to_owned(),
        ));
    }
    let execution_versions = profile
        .get("execution_versions")
        .ok_or_else(|| invalid("missing pinned entry contract execution versions"))?;
    Ok(Some(Box::new(EntryContractVerdict {
        skill: skill_pin.clone(),
        contract: contract_pin.clone(),
        entry,
        input_sha256: canonical_sha256(inputs)?,
        execution_versions: execution_versions.clone(),
        rule_results,
    })))
}

fn retained_entry_contract<'a>(
    conn: &Connection,
    versions: &'a [RegistryVersion],
    requested: &VersionRef,
) -> Result<&'a RegistryVersion, StoreError> {
    let mut selected = None;
    for version in versions {
        if requested.scope.as_ref().is_some_and(|scope| {
            scope.kind != version.scope.kind || scope.owner() != version.scope.owner()
        }) {
            continue;
        }
        // The role's retained versions supply the namespace of the skill contract.
        let matches: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM registry_versions
                  WHERE registry_version_id=?1 AND entry_kind='contract'
                    AND entry_id=?2 AND version=?3 AND content_hash=?4
                    AND scope_kind=?5 AND scope_owner_key=?6)",
            params![
                version.id,
                requested.id,
                requested.version,
                version.content_hash.to_string(),
                version.scope.kind,
                version.scope.owner(),
            ],
            |row| row.get(0),
        )?;
        if matches && selected.replace(version).is_some() {
            return Err(StoreError::EvidenceUnavailable(
                "entry skill contract is ambiguous in its retained binding".to_owned(),
            ));
        }
    }
    selected.ok_or_else(|| {
        StoreError::EvidenceUnavailable(
            "entry skill contract is absent from its retained binding".to_owned(),
        )
    })
}

fn entry_task_path(mut node: &Value) -> Result<(&str, u32), StoreError> {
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

/// Closed identifier grammar for workflow nodes and contract rules.
pub(crate) fn is_workflow_identifier(value: &str) -> bool {
    value.len() <= 128
        && value.split(['.', '_', '-']).all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

fn entry_failure(node: &Value) -> Result<RunEntryKind, StoreError> {
    let field = |name| node.get(name).and_then(Value::as_str);
    let (Some(node_id), Some(code), Some(message)) = (field("id"), field("code"), field("message"))
    else {
        return Err(invalid("invalid retained root failure"));
    };
    let valid_code = (2..=96).contains(&code.len())
        && code.starts_with(|first: char| first.is_ascii_uppercase())
        && code
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_');
    if node.as_object().is_none_or(|fields| fields.len() != 4)
        || !is_workflow_identifier(node_id)
        || !valid_code
        || !(1..=2048).contains(&message.chars().take(2049).count())
    {
        return Err(invalid("invalid retained root failure"));
    }
    Ok(RunEntryKind::Fail {
        node_id: node_id.to_owned(),
        code: code.to_owned(),
        message: message.to_owned(),
    })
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
    use super::{
        EntrySkill, EntrySkillContract, definition_model_policy, require_agent_task_allowed,
    };
    use crate::StoreError;
    use serde_json::{Value, json};
    use unleash_domain::ModelPolicy;
    use unleash_protocol::{ErrorCode, ReasonCode, RetryClass};

    #[test]
    fn t_f010_m16_followup_observe_is_not_a_csv_source() {
        let workflow = super::Definition {
            schema_version: "unleash.workflow.v1.2".into(),
            bindings: super::BTreeMap::new(),
            body: json!({
                "kind": "action", "id": "validate_semantic", "scope_key": "implementation",
                "operation": {"id": "demo.data.reconcile", "version": 1},
                "contract_profile": {"id": "demo.contract.observe", "version": 1},
                "inputs": {"command": {"source": "literal", "value": "rustc --crate-type lib src/lib.rs"}}
            }),
        };
        let scopes = super::MissionScopes {
            schema_version: 1,
            mission_id: super::MissionId::from_u128(10),
            mission_revision: super::Revision::new(1),
            scopes: super::BTreeMap::new(),
        };
        assert!(
            super::resolve_node_inputs(&workflow, &scopes)
                .unwrap()
                .is_empty()
        );
    }

    // T-F005-001 / T-F007-007 — le binding consomme le contrat du skill R7 engagé.
    #[test]
    fn entry_skill_requires_the_current_contract_object() {
        let canonical: Value =
            serde_json::from_str(include_str!("../../../.claude/examples/skill.json")).unwrap();
        let reference = EntrySkillContract::parse(&canonical).unwrap();
        assert_eq!(reference.contract_id, "contract.repository.patch");
        assert_eq!(reference.version, 1);
        assert!(EntrySkill::parse(&canonical).is_ok());

        let mut historical = canonical.as_object().unwrap().clone();
        historical.remove("contract");
        historical.insert(
            "contract_profile".to_owned(),
            json!({"id":"contract.repository.patch","version":1}),
        );
        let only_profile = Value::Object(historical.clone());
        assert!(EntrySkillContract::parse(&only_profile).is_err());
        assert!(matches!(
            EntrySkill::parse(&only_profile),
            Err(StoreError::InvalidArgument { .. })
        ));
        historical.insert(
            "contract".to_owned(),
            canonical.get("contract").unwrap().clone(),
        );
        let both = Value::Object(historical);
        assert!(EntrySkillContract::parse(&both).is_err());
        assert!(matches!(
            EntrySkill::parse(&both),
            Err(StoreError::InvalidArgument { .. })
        ));

        // Un skill natif v2 refuse aussi `contract_profile` (seul, accompagné ou nul).
        let native: Value = serde_json::from_str(include_str!(
            "../../../.claude/examples/native-json-sha256-skill.json"
        ))
        .unwrap();
        assert!(EntrySkill::parse(&native).is_ok());
        let profile_ref = json!({"id": "contract.publication", "version": 2});
        for extra in [profile_ref, Value::Null] {
            let mut with_profile = native.as_object().unwrap().clone();
            with_profile.insert("contract_profile".to_owned(), extra);
            assert!(matches!(
                EntrySkill::parse(&Value::Object(with_profile.clone())),
                Err(StoreError::InvalidArgument { .. })
            ));
            with_profile.remove("contract");
            assert!(matches!(
                EntrySkill::parse(&Value::Object(with_profile)),
                Err(StoreError::InvalidArgument { .. })
            ));
        }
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

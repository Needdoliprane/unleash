// SPDX-License-Identifier: Apache-2.0
//! Vérifie le sous-ensemble du manifeste produit par le résolveur local F006.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use unleash_domain::{ProjectId, Sha256Digest, skill::is_supported_skill_format};
use unleash_protocol::{
    PublishWorkflowVersionPayload, from_json_str_strict,
    workflow_validation::WorkflowValidationProfile,
};

use crate::workflow_activation::push_workflow_children;
use crate::workflow_run_plan::{
    RegistryScope, RegistryVersion, Role, VersionRef, read_document, registry_version,
    registry_version_by_coordinates, require_reference,
};
use crate::workflow_validation_registry::{
    RegistryEntryKey, RegistryVersionKey, WorkflowValidationRegistryEntry,
    WorkflowValidationRegistryScope,
};
use crate::{StoreConfig, StoreError};

use super::invalid;

#[derive(Deserialize)]
struct Definition {
    schema_version: WorkflowValidationProfile,
    workflow_id: String,
    version: u32,
    #[serde(default)]
    model_policy: Option<String>,
    bindings: BTreeMap<String, Binding>,
    body: Value,
}

#[derive(Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
enum Binding {
    Fixed { role: VersionRef },
    Late,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest {
    schema_version: u8,
    profiles: Vec<WorkflowValidationProfile>,
    #[serde(default)]
    versions: Vec<ManifestEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RegistryKind {
    Role,
    Skill,
    Contract,
}

impl RegistryKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Role => "role",
            Self::Skill => "skill",
            Self::Contract => "contract",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestEntry {
    entry_kind: RegistryKind,
    entry_id: String,
    version: u64,
    scope: RegistryScope,
    registry_version_id: String,
    content_hash: Sha256Digest,
}

impl Manifest {
    pub(crate) fn decode(
        bytes: &[u8],
        profile: WorkflowValidationProfile,
    ) -> Result<Self, StoreError> {
        let manifest: Self = parse(
            bytes,
            "Format de manifeste de publication non pris en charge",
        )?;
        if manifest.schema_version != 1 || !manifest.profiles.contains(&profile) {
            return Err(invalid("Le manifeste ne couvre pas le profil publié"));
        }
        let mut seen = BTreeSet::new();
        if manifest
            .versions
            .iter()
            .any(|entry| !seen.insert(entry.registry_version_id.as_str()))
        {
            return Err(invalid(
                "Une version de registre est répétée dans le manifeste",
            ));
        }
        Ok(manifest)
    }

    pub(crate) fn resolve_version(
        &self,
        conn: &Connection,
        project: ProjectId,
        kind: &str,
        reference: &VersionRef,
    ) -> Result<RegistryVersion, StoreError> {
        let mut matches = self.versions.iter().filter(|entry| {
            entry.entry_kind.as_str() == kind
                && entry.entry_id == reference.id
                && entry.version == u64::from(reference.version)
                && reference
                    .scope
                    .as_ref()
                    .is_none_or(|scope| scope == &entry.scope)
        });
        let (Some(entry), None) = (matches.next(), matches.next()) else {
            return Err(unavailable_dependency());
        };
        entry.eligible_version(conn, project)
    }

    pub(crate) fn require_eligible(
        &self,
        conn: &Connection,
        project: ProjectId,
    ) -> Result<(), StoreError> {
        for entry in &self.versions {
            entry.eligible_version(conn, project)?;
        }
        Ok(())
    }

    pub(crate) fn eligible_registry_entries(
        &self,
        conn: &Connection,
        project: ProjectId,
    ) -> Result<Vec<WorkflowValidationRegistryEntry>, StoreError> {
        self.versions
            .iter()
            .map(|entry| {
                let current = entry.eligible_version(conn, project)?;
                let scope = match current.scope.kind.as_str() {
                    "global" => WorkflowValidationRegistryScope::Global,
                    "project" => WorkflowValidationRegistryScope::Project(project),
                    _ => return Err(unavailable_dependency()),
                };
                Ok(WorkflowValidationRegistryEntry {
                    entry_kind: entry.entry_kind.as_str().to_owned(),
                    scope,
                    entry_id: RegistryEntryKey(entry.entry_id.clone()),
                    version: entry.version,
                    registry_version_id: RegistryVersionKey(current.id),
                    content_hash: current.content_hash,
                })
            })
            .collect()
    }
}

impl ManifestEntry {
    fn eligible_version(
        &self,
        conn: &Connection,
        project: ProjectId,
    ) -> Result<RegistryVersion, StoreError> {
        self.verify_version(conn, project, Some(&self.scope))
    }

    fn verify_version(
        &self,
        conn: &Connection,
        project: ProjectId,
        requested_scope: Option<&RegistryScope>,
    ) -> Result<RegistryVersion, StoreError> {
        let current = registry_version_by_coordinates(
            conn,
            project,
            self.entry_kind.as_str(),
            &self.entry_id,
            self.version,
            requested_scope,
        )?;
        if current.id != self.registry_version_id
            || current.content_hash != self.content_hash
            || current.scope != self.scope
        {
            return Err(unavailable_dependency());
        }
        require_reference(
            conn,
            "registry_version",
            &self.registry_version_id,
            "content_hash",
            self.content_hash,
        )?;
        Ok(current)
    }
}

#[derive(Deserialize)]
struct SkillIdentity {
    skill_id: String,
    version: u32,
    scope: RegistryScope,
}

#[derive(Deserialize)]
struct SkillContractIdentity {
    contract_id: String,
    version: u32,
}

#[derive(Deserialize)]
struct ContractProfileIdentity {
    schema_version: String,
    profile_id: String,
    version: u32,
}

#[derive(Debug, Clone)]
pub(super) struct PinnedDependency {
    entry: ManifestEntry,
    // Une référence non qualifiée doit rester unique dans toutes les portées autorisées.
    requested_scope: Option<RegistryScope>,
}

impl PinnedDependency {
    pub(super) fn require_eligible(
        &self,
        conn: &Connection,
        project: ProjectId,
    ) -> Result<(), StoreError> {
        self.entry
            .verify_version(conn, project, self.requested_scope.as_ref())
            .map(|_| ())
    }
}

pub(super) fn verify(
    (conn, config): (&Connection, &StoreConfig),
    project: ProjectId,
    payload: &PublishWorkflowVersionPayload,
    (version, profile): (u32, WorkflowValidationProfile),
    (definition_bytes, manifest_bytes): (&[u8], &[u8]),
) -> Result<Vec<PinnedDependency>, StoreError> {
    let definition: Definition = parse(
        definition_bytes,
        "Identité ou structure des octets normalisés incompatible",
    )?;
    if definition.workflow_id != payload.workflow_id()
        || definition.version != version
        || definition.schema_version != profile
    {
        return Err(invalid(
            "Identité, numéro ou profil du document normalisé incohérent",
        ));
    }
    verify_nodes(&definition)?;
    ensure_intent_questions_resolved(
        conn,
        project,
        &payload.draft_id().to_string(),
        definition_bytes,
    )?;
    let manifest = Manifest::decode(manifest_bytes, profile)?;
    let entries = manifest
        .versions
        .iter()
        .map(|entry| (entry.registry_version_id.as_str(), entry))
        .collect();
    let selected = resolve_bindings((conn, config), project, &entries, &definition)?;
    if selected.len() != entries.len() {
        return Err(invalid(
            "Le manifeste contient une référence sans lien avec la définition",
        ));
    }
    for dependency in selected.values() {
        let entry = &dependency.entry;
        require_reference(
            conn,
            "registry_version",
            &entry.registry_version_id,
            "content_hash",
            entry.content_hash,
        )?;
    }
    Ok(selected.into_values().collect())
}

fn resolve_bindings(
    (conn, config): (&Connection, &StoreConfig),
    project: ProjectId,
    entries: &BTreeMap<&str, &ManifestEntry>,
    definition: &Definition,
) -> Result<BTreeMap<String, PinnedDependency>, StoreError> {
    let mut selected = BTreeMap::new();
    for binding in definition.bindings.values() {
        let Binding::Fixed { role } = binding else {
            return Err(invalid(
                "Le contrat d'une liaison tardive ne peut pas être vérifié",
            ));
        };
        if role.scope.is_some() {
            return Err(invalid("Forme de référence de rôle non prise en charge"));
        }
        let dependency = select(conn, project, entries, RegistryKind::Role, role)?;
        let entry = &dependency.entry;
        if selected.contains_key(&entry.registry_version_id) {
            continue;
        }
        let role_document: Value = read_document(conn, config, entry.content_hash)?;
        let document = Role::deserialize(&role_document)?;
        if document.schema_version != "unleash.role.v1"
            || document.id != entry.entry_id
            || u64::from(document.version) != entry.version
            || document.scope != entry.scope
            || document.entry_skill.scope.is_none()
            || document.skills.as_slice() != std::slice::from_ref(&document.entry_skill)
        {
            return Err(unavailable_dependency());
        }

        let skill = select(
            conn,
            project,
            entries,
            RegistryKind::Skill,
            &document.entry_skill,
        )?;
        let skill_document: Value = read_document(conn, config, skill.entry.content_hash)?;
        let identity = SkillIdentity::deserialize(&skill_document)?;
        if !is_supported_skill_format(&skill_document)
            || identity.skill_id != skill.entry.entry_id
            || u64::from(identity.version) != skill.entry.version
            || identity.scope != skill.entry.scope
        {
            return Err(unavailable_dependency());
        }

        // Ce profil de validation retient le skill d'entrée et son unique profil.
        // Une version V028 doit fournir les mêmes pins à la préparation du run.
        let contract = skill_document
            .get("contract")
            .ok_or_else(unavailable_dependency)?;
        if skill_document.get("contract_profile").is_some() {
            return Err(invalid("Références de contrat de skill incompatibles"));
        }
        let profile = resolve_contract((conn, config), project, entries, &role_document, contract)?;
        let _ = selected.insert(profile.entry.registry_version_id.clone(), profile);
        let _ = selected.insert(entry.registry_version_id.clone(), dependency);
        let _ = selected.insert(skill.entry.registry_version_id.clone(), skill);
    }
    Ok(selected)
}

fn resolve_contract(
    (conn, config): (&Connection, &StoreConfig),
    project: ProjectId,
    entries: &BTreeMap<&str, &ManifestEntry>,
    role_document: &Value,
    skill_contract: &Value,
) -> Result<PinnedDependency, StoreError> {
    let pins = role_document
        .get("contracts")
        .and_then(Value::as_array)
        .map(Vec::as_slice);
    let Some([pin]) = pins else {
        return Err(invalid(
            "Le rôle doit désigner un seul profil de contrat exact",
        ));
    };
    let reference = VersionRef::deserialize(pin)
        .map_err(|_| invalid("Le rôle doit désigner un profil de contrat versionné"))?;
    let scope = reference
        .scope
        .as_ref()
        .ok_or_else(|| invalid("Le profil de contrat du rôle doit porter une portée exacte"))?;
    let skill_contract = SkillContractIdentity::deserialize(skill_contract)
        .map_err(|_| invalid("Le skill doit identifier son contrat et sa version"))?;
    if skill_contract.contract_id != reference.id || skill_contract.version != reference.version {
        return Err(invalid(
            "Le contrat du skill diffère du profil épinglé par le rôle",
        ));
    }
    let profile =
        select(conn, project, entries, RegistryKind::Contract, &reference).map_err(|error| {
            match error {
                StoreError::EvidenceUnavailable(_) => StoreError::EvidenceUnavailable(
                    "Le profil de contrat exact est absent du manifeste ou inéligible".to_owned(),
                ),
                other => other,
            }
        })?;
    if &profile.entry.scope != scope {
        return Err(unavailable_dependency());
    }
    let identity: ContractProfileIdentity =
        read_document(conn, config, profile.entry.content_hash)?;
    if identity.schema_version != "unleash.contract-profile.v1"
        || identity.profile_id != reference.id
        || identity.version != reference.version
    {
        return Err(unavailable_dependency());
    }
    Ok(profile)
}

fn select(
    conn: &Connection,
    project: ProjectId,
    entries: &BTreeMap<&str, &ManifestEntry>,
    kind: RegistryKind,
    reference: &VersionRef,
) -> Result<PinnedDependency, StoreError> {
    let current = registry_version(conn, project, kind.as_str(), reference)?;
    let entry = entries
        .get(current.id.as_str())
        .filter(|entry| {
            entry.entry_kind == kind
                && entry.entry_id == reference.id
                && entry.version == u64::from(reference.version)
                && entry.content_hash == current.content_hash
                && entry.scope == current.scope
        })
        .ok_or_else(unavailable_dependency)?;
    Ok(PinnedDependency {
        entry: (**entry).clone(),
        requested_scope: reference.scope.clone(),
    })
}

const QUALIFIED_LOCAL_ACTIONS: &[&str] = &[
    "demo.data.reconcile",
    "demo.data.observe",
    "demo.data.render",
    "fixture.rows-replay",
    "fixture.observe-row",
    "fixture.record-batch",
    "workflow.input.acquire",
    "workflow.document.parse",
    "workflow.date.extract",
    "workflow.records.sort_by_date",
    "workflow.table.discover",
    "workflow.table.count_rows",
    "workflow.aggregate.summarize",
    "workflow.extract.pattern",
    "workflow.index.build",
    "workflow.build.compile",
    "workflow.tests.execute",
    "workflow.output.verify",
    "workflow.artifact.render",
    "workflow.step.prepare",
    "workflow.step.execute",
    "workflow.clarify.specify",
];

fn ensure_intent_questions_resolved(
    conn: &Connection,
    project: ProjectId,
    draft_id: &str,
    definition_bytes: &[u8],
) -> Result<(), StoreError> {
    let payload_json: Option<String> = conn
        .query_row(
            "SELECT payload_json
             FROM events
             WHERE aggregate_type = 'workflow_draft'
               AND aggregate_id = ?1
               AND project_id = ?2
               AND event_type = 'WorkflowDraftCreatedFromIntent'
             ORDER BY sequence DESC
             LIMIT 1",
            params![draft_id, project.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    let Some(payload_json) = payload_json else {
        return Ok(());
    };
    let event: Value = serde_json::from_str(&payload_json)?;
    let has_open_questions = event
        .get("open_questions")
        .and_then(Value::as_array)
        .is_some_and(|items| !items.is_empty());
    if !has_open_questions {
        return Ok(());
    }
    let current_digest = Sha256Digest::from_bytes(definition_bytes).as_prefixed_str();
    let unresolved_marker = format!("unresolved_canonical_sha256:{current_digest}");
    let still_unresolved = event
        .get("assumptions")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items
                .iter()
                .any(|item| item.as_str() == Some(unresolved_marker.as_str()))
        });
    if still_unresolved {
        return Err(invalid(
            "Le brouillon issu d'intention comporte des questions ouvertes à résoudre via SaveWorkflowDraft avant publication",
        ));
    }
    Ok(())
}

fn supports_bindingless_builtin_action(definition: &Definition, node: &Value) -> bool {
    matches!(
        definition.schema_version,
        WorkflowValidationProfile::V1_1 | WorkflowValidationProfile::V1_2
    ) && definition.bindings.is_empty()
        && definition.model_policy.as_deref() == Some("forbidden")
        && node.pointer("/operation/version").and_then(Value::as_u64) == Some(1)
        && node
            .pointer("/operation/id")
            .and_then(Value::as_str)
            .is_some_and(|op_id| QUALIFIED_LOCAL_ACTIONS.contains(&op_id))
}

fn verify_nodes(definition: &Definition) -> Result<(), StoreError> {
    let mut pending = vec![&definition.body];
    while let Some(node) = pending.pop() {
        match node.get("kind").and_then(Value::as_str) {
            Some("action") => {
                if !supports_bindingless_builtin_action(definition, node) {
                    return Err(invalid(
                        "Les dépendances d'opération ne peuvent pas être vérifiées",
                    ));
                }
            }
            Some("task") => {
                if !node
                    .get("binding")
                    .and_then(Value::as_str)
                    .is_some_and(|slot| definition.bindings.contains_key(slot))
                {
                    return Err(invalid("La tâche ne référence aucune liaison déclarée"));
                }
            }
            Some("fail" | "sequence" | "parallel" | "choice" | "repeat" | "for_each") => {}
            _ => return Err(invalid("Nœud de workflow non pris en charge")),
        }
        push_workflow_children(&mut pending, node);
    }
    Ok(())
}

fn parse<T: DeserializeOwned>(bytes: &[u8], message: &str) -> Result<T, StoreError> {
    let text = std::str::from_utf8(bytes).map_err(|_| invalid(message))?;
    from_json_str_strict(text).map_err(|_| invalid(message))
}

fn unavailable_dependency() -> StoreError {
    StoreError::EvidenceUnavailable(
        "Une dépendance exacte du manifeste de validation n'est plus éligible".to_owned(),
    )
}

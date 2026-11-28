// SPDX-License-Identifier: Apache-2.0
//! Vérifie le sous-ensemble du manifeste produit par le résolveur local F006.

use std::collections::BTreeMap;

use rusqlite::Connection;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use unleash_domain::{ProjectId, Sha256Digest};
use unleash_protocol::{
    PublishWorkflowVersionPayload, from_json_str_strict,
    workflow_validation::WorkflowValidationProfile,
};

use crate::workflow_activation::push_workflow_children;
use crate::workflow_run_plan::{
    RegistryScope, Role, VersionRef, read_document, registry_version, require_reference,
};
use crate::{StoreConfig, StoreError};

use super::invalid;

#[derive(Deserialize)]
struct Definition {
    schema_version: WorkflowValidationProfile,
    workflow_id: String,
    version: u32,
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
struct Manifest {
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
}

impl RegistryKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Role => "role",
            Self::Skill => "skill",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestEntry {
    entry_kind: RegistryKind,
    entry_id: String,
    version: u32,
    scope: RegistryScope,
    registry_version_id: String,
    content_hash: Sha256Digest,
}

#[derive(Deserialize)]
struct SkillIdentity {
    schema_version: String,
    skill_id: String,
    version: u32,
    scope: RegistryScope,
}

#[derive(Debug, Clone)]
pub(super) struct PinnedDependency {
    entry: ManifestEntry,
    reference: VersionRef,
}

impl PinnedDependency {
    pub(super) fn require_eligible(
        &self,
        conn: &Connection,
        project: ProjectId,
    ) -> Result<(), StoreError> {
        let entry = &self.entry;
        let current = registry_version(conn, project, entry.entry_kind.as_str(), &self.reference)?;
        if current.id != entry.registry_version_id
            || current.content_hash != entry.content_hash
            || current.scope != entry.scope
        {
            return Err(unavailable_dependency());
        }
        require_reference(
            conn,
            "registry_version",
            &entry.registry_version_id,
            "content_hash",
            entry.content_hash,
        )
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
    let manifest: Manifest = parse(
        manifest_bytes,
        "Format de manifeste de publication non pris en charge",
    )?;
    if manifest.schema_version != 1 || !manifest.profiles.contains(&profile) {
        return Err(invalid("Le manifeste ne couvre pas le profil publié"));
    }

    let mut entries = BTreeMap::new();
    for entry in &manifest.versions {
        if entries
            .insert(entry.registry_version_id.as_str(), entry)
            .is_some()
        {
            return Err(invalid("Une version de registre est répétée dans le manifeste"));
        }
    }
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
        let dependency = select(conn, project, &entries, RegistryKind::Role, role)?;
        let entry = &dependency.entry;
        if selected.contains_key(&entry.registry_version_id) {
            continue;
        }
        let document: Role = read_document(conn, config, entry.content_hash)?;
        if document.schema_version != "unleash.role.v1"
            || document.id != entry.entry_id
            || document.version != entry.version
            || document.scope != entry.scope
            || document.entry_skill.scope.is_none()
            || !document.skills.contains(&document.entry_skill)
        {
            return Err(unavailable_dependency());
        }
        let skill = select(conn, project, &entries, RegistryKind::Skill, &document.entry_skill)?;
        let _ = selected.insert(entry.registry_version_id.clone(), dependency);
        let _ = selected.insert(skill.entry.registry_version_id.clone(), skill);
    }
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
        if entry.entry_kind == RegistryKind::Skill {
            let skill: SkillIdentity = read_document(conn, config, entry.content_hash)?;
            if skill.schema_version != "unleash.skill.v1"
                || skill.skill_id != entry.entry_id
                || skill.version != entry.version
                || skill.scope != entry.scope
            {
                return Err(unavailable_dependency());
            }
        }
    }
    Ok(selected.into_values().collect())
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
                && entry.version == reference.version
                && entry.content_hash == current.content_hash
                && entry.scope == current.scope
        })
        .ok_or_else(unavailable_dependency)?;
    Ok(PinnedDependency {
        entry: (**entry).clone(),
        reference: reference.clone(),
    })
}

fn verify_nodes(definition: &Definition) -> Result<(), StoreError> {
    let mut pending = vec![&definition.body];
    while let Some(node) = pending.pop() {
        match node.get("kind").and_then(Value::as_str) {
            Some("action") => {
                return Err(invalid(
                    "Les dépendances d'opération ne peuvent pas être vérifiées",
                ));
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

// SPDX-License-Identifier: Apache-2.0
//! Résolution des versions de rôle et de skill pour la validation locale v1 (REQ-COMP-004).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unleash_harness::values::{Identifier, Version, VersionRef};
use unleash_protocol::{
    canonicalize_to_vec, parse_json_value_strict, workflow_validation::WorkflowValidationProfile,
};
use unleash_store::{
    StoreError, UnleashStore, WorkflowValidationRegistryEntry, WorkflowValidationRegistryScope,
};

pub(super) struct ResolvedCatalogue {
    pub(super) manifest_jcs: Vec<u8>,
    pub(super) documents: Vec<(Value, Value)>,
}

#[derive(Serialize)]
struct CatalogueManifest {
    schema_version: u8,
    profiles: [WorkflowValidationProfile; 1],
    #[serde(skip_serializing_if = "Vec::is_empty")]
    versions: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EntrySkillReference {
    id: Identifier,
    version: Version,
    scope: Value,
}

pub(super) fn empty_manifest() -> Result<Vec<u8>, StoreError> {
    encode_manifest(Vec::new())
}

pub(super) fn resolve_local<'a>(
    store: &UnleashStore,
    entries: &[WorkflowValidationRegistryEntry],
    roles: impl IntoIterator<Item = &'a VersionRef>,
) -> Result<ResolvedCatalogue, StoreError> {
    let roles: BTreeSet<_> = roles
        .into_iter()
        .map(|role| (role.id.as_str(), role.version.get()))
        .collect();
    let mut documents = Vec::with_capacity(roles.len());
    let mut selected = BTreeMap::new();
    for (id, version) in roles {
        let role = select_entry(entries, "role", id, version, None)?;
        let role_document = read_document(store, role, "unleash.role.v1", "role_id")?;
        let entry_skill = entry_skill_reference(&role_document)?;
        let skill = select_entry(
            entries,
            "skill",
            entry_skill.id.as_str(),
            entry_skill.version.get(),
            Some(&entry_skill.scope),
        )?;
        let skill_document = read_document(store, skill, "unleash.skill.v1", "skill_id")?;
        let _ = selected.insert(role.registry_version_id.as_str(), role);
        let _ = selected.insert(skill.registry_version_id.as_str(), skill);
        documents.push((role_document, skill_document));
    }
    let versions = selected
        .into_values()
        .map(|entry| {
            json!({
                "entry_kind": entry.entry_kind.as_str(),
                "entry_id": entry.entry_id.as_str(),
                "version": entry.version,
                "scope": scope_value(entry.scope),
                "registry_version_id": entry.registry_version_id.as_str(),
                "content_hash": entry.content_hash,
            })
        })
        .collect();
    Ok(ResolvedCatalogue {
        manifest_jcs: encode_manifest(versions)?,
        documents,
    })
}

fn select_entry<'a>(
    entries: &'a [WorkflowValidationRegistryEntry],
    kind: &str,
    id: &str,
    version: u64,
    scope: Option<&Value>,
) -> Result<&'a WorkflowValidationRegistryEntry, StoreError> {
    let mut candidates = entries.iter().filter(|entry| {
        entry.entry_kind == kind
            && entry.entry_id.as_str() == id
            && entry.version == version
            && scope.is_none_or(|scope| *scope == scope_value(entry.scope))
    });
    match (candidates.next(), candidates.next()) {
        (Some(entry), None) => Ok(entry),
        _ => Err(StoreError::EvidenceUnavailable(format!(
            "Version publiée {kind} {id}@{version} absente ou ambiguë dans le catalogue"
        ))),
    }
}

fn read_document(
    store: &UnleashStore,
    entry: &WorkflowValidationRegistryEntry,
    schema_version: &str,
    identity_field: &str,
) -> Result<Value, StoreError> {
    let incompatible = || {
        StoreError::EvidenceUnavailable(format!(
            "Document publié {} {}@{} incohérent avec sa version de registre",
            entry.entry_kind,
            entry.entry_id.as_str(),
            entry.version
        ))
    };
    let bytes = store.read_verified_object_bytes(entry.content_hash)?;
    let Some(document) = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|text| parse_json_value_strict(text).ok())
    else {
        return Err(incompatible());
    };
    if document.get("schema_version").and_then(Value::as_str) != Some(schema_version)
        || document.get(identity_field).and_then(Value::as_str) != Some(entry.entry_id.as_str())
        || document.get("version").and_then(Value::as_u64) != Some(entry.version)
        || document.get("scope") != Some(&scope_value(entry.scope))
    {
        return Err(incompatible());
    }
    Ok(document)
}

fn entry_skill_reference(role: &Value) -> Result<EntrySkillReference, StoreError> {
    role.get("entry_skill")
        .filter(|reference| {
            role.get("skills")
                .and_then(Value::as_array)
                .is_some_and(|skills| skills.contains(reference))
        })
        .and_then(|reference| EntrySkillReference::deserialize(reference).ok())
        .ok_or_else(|| {
            StoreError::EvidenceUnavailable(
                "Le rôle publié doit identifier son skill d’entrée exact dans skills".to_owned(),
            )
        })
}

fn scope_value(scope: WorkflowValidationRegistryScope) -> Value {
    match scope {
        WorkflowValidationRegistryScope::Global => json!({"kind": "global", "owner_id": null}),
        WorkflowValidationRegistryScope::Project(project) => {
            json!({"kind": "project", "owner_id": project})
        }
    }
}

fn encode_manifest(versions: Vec<Value>) -> Result<Vec<u8>, StoreError> {
    Ok(canonicalize_to_vec(&CatalogueManifest {
        schema_version: 1,
        profiles: [WorkflowValidationProfile::V1],
        versions,
    })?)
}

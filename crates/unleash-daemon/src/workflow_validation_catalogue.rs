// SPDX-License-Identifier: Apache-2.0
//! Résolution des versions de rôle et de skill pour la validation locale v1 (REQ-COMP-004).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unleash_domain::skill::is_supported_skill_format;
use unleash_harness::{
    ast::{Binding, Definition, Guard, NodeKind, TaskNode, TaskType},
    contract::definition::{
        ValidatorCatalogVersion, validate_contract_definition_value,
        validate_contract_profile_value, verify_contract_against_profile,
    },
    contract::{SchemaCheck, SchemaVerdict, evaluate_schema_rule},
    profile::Profile,
    values::{Identifier, Version, VersionRef},
};
use unleash_protocol::{
    canonicalize_to_vec, parse_json_value_strict, workflow_validation::WorkflowValidationProfile,
};
use unleash_store::{
    StoreError, UnleashStore, WorkflowValidationRegistryEntry, WorkflowValidationRegistryScope,
};

use crate::config::ExecutionVersionsAvailability;

pub(super) struct ResolvedCatalogue<'a> {
    versions: BTreeMap<&'a str, &'a WorkflowValidationRegistryEntry>,
    pub(super) documents: Vec<(Value, Value)>,
}

impl<'a> ResolvedCatalogue<'a> {
    pub(super) fn manifest(&self) -> Result<Vec<u8>, StoreError> {
        manifest_for_versions(self.versions.values().copied())
    }

    pub(super) fn manifest_with_local_contracts(
        &self,
        store: &UnleashStore,
        entries: &'a [WorkflowValidationRegistryEntry],
    ) -> Result<Option<Vec<u8>>, StoreError> {
        let mut versions = self.versions.clone();
        for (role, skill) in &self.documents {
            let Some((reference, rules)) = local_contract_reference(role, skill) else {
                return Ok(None);
            };
            let Ok(entry) = select_entry(
                entries,
                "contract",
                reference.id.as_str(),
                reference.version.get(),
                Some(&reference.scope),
            ) else {
                return Ok(None);
            };
            let profile = read_registry_json(store, entry)?;
            if !matches_local_contract_profile(
                &profile,
                reference.id.as_str(),
                reference.version.get(),
                skill,
                rules,
            )? {
                return Ok(None);
            }
            let _ = versions.insert(entry.registry_version_id.as_str(), entry);
        }
        manifest_for_versions(versions.into_values()).map(Some)
    }

    pub(super) fn supports_local_workflow(&self, definition: &Definition) -> bool {
        self.documents
            .iter()
            .all(|(role, skill)| supports_local_role_and_skill(role, skill))
            && definition.body().walk().all(|node| match node.kind() {
                NodeKind::Sequence(_) => true,
                NodeKind::Fail(_) => definition.profile() == Profile::V1_1,
                NodeKind::Task(task) => {
                    task.task_type() == TaskType::ExecuteSkill
                        && self
                            .skill_for_task(definition, task)
                            .is_some_and(|skill| accepts_local_input_and_output(task, skill))
                }
                _ => false,
            })
            && self.has_typed_result_paths(definition, definition.success_when())
    }

    fn skill_for_task(&self, definition: &Definition, task: &TaskNode) -> Option<&Value> {
        let Binding::Fixed { role } = definition.binding(task.binding())? else {
            return None;
        };
        self.documents
            .iter()
            .find(|(candidate, _)| {
                candidate.get("role_id").and_then(Value::as_str) == Some(role.id.as_str())
                    && candidate.get("version").and_then(Value::as_u64) == Some(role.version.get())
            })
            .map(|(_, skill)| skill)
    }

    fn has_typed_result_paths(&self, definition: &Definition, guard: &Guard) -> bool {
        match guard {
            Guard::Eq { path, .. }
            | Guard::Ne { path, .. }
            | Guard::Lt { path, .. }
            | Guard::Lte { path, .. }
            | Guard::Gt { path, .. }
            | Guard::Gte { path, .. }
            | Guard::In { path, .. }
            | Guard::Exists { path } => self.result_path_is_typed(definition, path.as_str()),
            Guard::All { terms } | Guard::Any { terms } => terms
                .iter()
                .all(|term| self.has_typed_result_paths(definition, term)),
            Guard::Not { term } => self.has_typed_result_paths(definition, term),
        }
    }

    fn result_path_is_typed(&self, definition: &Definition, path: &str) -> bool {
        // Les comparaisons sont déjà vérifiées par Harness lorsque le type est connu.
        let mut parts = path.split('/').skip(1);
        let (Some("results"), Some(node_id), Some(field)) =
            (parts.next(), parts.next(), parts.next())
        else {
            return false;
        };
        let Some(mut node) = definition
            .body()
            .walk()
            .find(|node| node.id().as_str() == node_id)
        else {
            return false;
        };
        if field == "status" {
            return parts.next().is_none();
        }
        if field != "outputs" {
            return false;
        }
        while let NodeKind::Sequence(sequence) = node.kind() {
            let Some(last) = sequence.steps().last() else {
                return false;
            };
            node = last;
        }
        let NodeKind::Task(task) = node.kind() else {
            return false;
        };
        self.skill_for_task(definition, task)
            .and_then(|skill| skill.get("output_schema"))
            .and_then(|schema| {
                parts.try_fold(schema, |schema, field| {
                    let field = field.replace("~1", "/").replace("~0", "~");
                    schema.get("properties")?.get(field)
                })
            })
            .is_some_and(is_supported_scalar_schema)
    }
}

fn supports_local_role_and_skill(role: &Value, skill: &Value) -> bool {
    let explicit_empty =
        |value: Option<&Value>| value.and_then(Value::as_array).is_some_and(Vec::is_empty);
    explicit_empty(role.get("requested_capabilities"))
        && explicit_empty(role.pointer("/model_policy/required_capabilities"))
        && role
            .pointer("/model_policy/fallback_allowed")
            .and_then(Value::as_bool)
            == Some(false)
        && role
            .pointer("/scope_policy/worktree_required")
            .and_then(Value::as_bool)
            == Some(false)
        && explicit_empty(skill.get("requested_capabilities"))
        && explicit_empty(skill.get("tools"))
        && explicit_empty(skill.get("resources"))
        && explicit_empty(skill.pointer("/acl/requested_grants"))
        && skill
            .pointer("/evaluation_policy/judge_policy")
            .and_then(Value::as_str)
            == Some("none")
        && matches!(
            role.get("skills").and_then(Value::as_array).map(Vec::as_slice),
            Some([skill]) if Some(skill) == role.get("entry_skill")
        )
}

fn accepts_local_input_and_output(task: &TaskNode, skill: &Value) -> bool {
    let (Some(input_schema), Some(output_schema)) =
        (skill.get("input_schema"), skill.get("output_schema"))
    else {
        return false;
    };
    if output_schema.get("type").and_then(Value::as_str) != Some("object")
        || !is_supported_local_schema(output_schema)
    {
        return false;
    }
    let Ok(inputs) = serde_json::to_value(task.inputs()) else {
        return false;
    };
    let input = SchemaCheck {
        schema: input_schema,
        instance: &inputs,
    };
    let output = SchemaCheck {
        schema: output_schema,
        instance: &Value::Null,
    };
    // Le contrôle hors ligne vérifie aussi la structure du schéma de sortie.
    matches!(
        evaluate_schema_rule("json_schema", &json!({"target": "input"}), input, output),
        Ok(SchemaVerdict::Pass)
    ) && evaluate_schema_rule("json_schema", &json!({"target": "output"}), input, output).is_ok()
}

fn is_supported_local_schema(schema: &Value) -> bool {
    if schema.get("type").and_then(Value::as_str) != Some("object") {
        return is_supported_scalar_schema(schema);
    }
    schema.as_object().is_some_and(|fields| {
        fields.keys().all(|name| {
            matches!(
                name.as_str(),
                "type" | "properties" | "required" | "additionalProperties"
            )
        }) && fields
            .get("additionalProperties")
            .is_none_or(Value::is_boolean)
            && fields
                .get("properties")
                .and_then(Value::as_object)
                .is_some_and(|properties| properties.values().all(is_supported_local_schema))
    })
}

fn is_supported_scalar_schema(schema: &Value) -> bool {
    schema.as_object().is_some_and(|fields| {
        fields.len() == 1
            && matches!(
                fields.get("type").and_then(Value::as_str),
                Some("integer" | "boolean" | "string" | "null")
            )
    })
}

#[derive(Serialize)]
struct CatalogueManifest<'a> {
    schema_version: u8,
    profiles: &'a [WorkflowValidationProfile],
    #[serde(skip_serializing_if = "Vec::is_empty")]
    versions: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QualifiedRegistryReference {
    id: Identifier,
    version: Version,
    scope: Value,
}

pub(super) fn empty_manifest() -> Result<Vec<u8>, StoreError> {
    encode_manifest(&[WorkflowValidationProfile::V1], Vec::new())
}

pub(super) fn empty_failure_manifest() -> Result<Vec<u8>, StoreError> {
    // La relecture du snapshot utilise le profil de base avant celui du rapport.
    encode_manifest(
        &[
            WorkflowValidationProfile::V1,
            WorkflowValidationProfile::V1_1,
        ],
        Vec::new(),
    )
}

pub(super) fn resolve_local<'entries, 'roles>(
    store: &UnleashStore,
    entries: &'entries [WorkflowValidationRegistryEntry],
    roles: impl IntoIterator<Item = &'roles VersionRef>,
) -> Result<ResolvedCatalogue<'entries>, StoreError> {
    let roles: BTreeSet<_> = roles
        .into_iter()
        .map(|role| (role.id.as_str(), role.version.get()))
        .collect();
    let mut documents = Vec::with_capacity(roles.len());
    let mut selected = BTreeMap::new();
    for (id, version) in roles {
        let role = select_entry(entries, "role", id, version, None)?;
        let role_document = read_document(store, role)?;
        let entry_skill = entry_skill_reference(&role_document)?;
        let skill = select_entry(
            entries,
            "skill",
            entry_skill.id.as_str(),
            entry_skill.version.get(),
            Some(&entry_skill.scope),
        )?;
        let skill_document = read_document(store, skill)?;
        let _ = selected.insert(role.registry_version_id.as_str(), role);
        let _ = selected.insert(skill.registry_version_id.as_str(), skill);
        documents.push((role_document, skill_document));
    }
    Ok(ResolvedCatalogue {
        versions: selected,
        documents,
    })
}

fn manifest_for_versions<'a>(
    versions: impl IntoIterator<Item = &'a WorkflowValidationRegistryEntry>,
) -> Result<Vec<u8>, StoreError> {
    let entries = versions
        .into_iter()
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
    encode_manifest(&[WorkflowValidationProfile::V1], entries)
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
) -> Result<Value, StoreError> {
    let document = read_registry_json(store, entry)?;
    let schema = document.get("schema_version").and_then(Value::as_str);
    let identity_field = match entry.entry_kind.as_str() {
        "role" if schema == Some("unleash.role.v1") => "role_id",
        "skill" if is_supported_skill_format(&document) => "skill_id",
        _ => return Err(incompatible_document(entry)),
    };
    if document.get(identity_field).and_then(Value::as_str) != Some(entry.entry_id.as_str())
        || document.get("version").and_then(Value::as_u64) != Some(entry.version)
        || document.get("scope") != Some(&scope_value(entry.scope))
    {
        return Err(incompatible_document(entry));
    }
    Ok(document)
}

fn read_registry_json(
    store: &UnleashStore,
    entry: &WorkflowValidationRegistryEntry,
) -> Result<Value, StoreError> {
    let bytes = store.read_verified_object_bytes(entry.content_hash)?;
    std::str::from_utf8(&bytes)
        .ok()
        .and_then(|text| parse_json_value_strict(text).ok())
        .ok_or_else(|| incompatible_document(entry))
}

fn incompatible_document(entry: &WorkflowValidationRegistryEntry) -> StoreError {
    StoreError::EvidenceUnavailable(format!(
        "Document publié {} {}@{} incohérent avec sa version de registre",
        entry.entry_kind,
        entry.entry_id.as_str(),
        entry.version
    ))
}

fn entry_skill_reference(role: &Value) -> Result<QualifiedRegistryReference, StoreError> {
    role.get("entry_skill")
        .filter(|reference| {
            role.get("skills")
                .and_then(Value::as_array)
                .is_some_and(|skills| skills.contains(reference))
        })
        .and_then(|reference| QualifiedRegistryReference::deserialize(reference).ok())
        .ok_or_else(|| {
            StoreError::EvidenceUnavailable(
                "Le rôle publié doit identifier son skill d’entrée exact dans skills".to_owned(),
            )
        })
}

fn local_contract_reference<'a>(
    role: &Value,
    skill: &'a Value,
) -> Option<(QualifiedRegistryReference, &'a [Value])> {
    let [reference] = role.get("contracts")?.as_array()?.as_slice() else {
        return None;
    };
    let reference = QualifiedRegistryReference::deserialize(reference).ok()?;
    let rules = local_contract_rules(skill, reference.id.as_str(), reference.version.get())?;
    Some((reference, rules))
}

pub(super) fn local_contract_rules<'a>(
    skill: &'a Value,
    profile_id: &str,
    profile_version: u64,
) -> Option<&'a [Value]> {
    local_contract_rules_with_catalog(
        skill,
        profile_id,
        profile_version,
        ValidatorCatalogVersion::V2,
    )
}

pub(super) fn local_contract_rules_with_catalog<'a>(
    skill: &'a Value,
    profile_id: &str,
    profile_version: u64,
    catalog: ValidatorCatalogVersion,
) -> Option<&'a [Value]> {
    if skill.get("contract_profile").is_some() {
        return None;
    }
    let contract = skill.get("contract")?;
    let validated = validate_contract_definition_value(contract, catalog).ok()?;
    if validated.contract_id != profile_id || validated.version != profile_version {
        return None;
    }
    contract.get("rules")?.as_array().map(Vec::as_slice)
}

pub(super) fn matches_local_contract_profile(
    profile: &Value,
    profile_id: &str,
    profile_version: u64,
    skill: &Value,
    rules: &[Value],
) -> Result<bool, StoreError> {
    matches_local_contract_profile_with_availability(
        profile,
        profile_id,
        profile_version,
        skill,
        rules,
        &ExecutionVersionsAvailability::default(),
    )
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "Signature Result<bool, StoreError> homogène pour vérifications locales de profils épinglés"
)]
pub(super) fn matches_local_contract_profile_with_availability(
    profile: &Value,
    profile_id: &str,
    profile_version: u64,
    skill: &Value,
    rules: &[Value],
    availability: &ExecutionVersionsAvailability,
) -> Result<bool, StoreError> {
    let Ok(validated_profile) = validate_contract_profile_value(profile) else {
        return Ok(false);
    };
    if validated_profile.profile_id != profile_id || validated_profile.version != profile_version {
        return Ok(false);
    }
    let Ok(pinned_catalog) = availability.validate_pinned(&validated_profile.execution_versions)
    else {
        return Ok(false);
    };
    let Some(contract_value) = skill.get("contract") else {
        return Ok(false);
    };
    if contract_value
        .get("rules")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        != Some(rules)
    {
        return Ok(false);
    }
    let Ok(validated_contract) = validate_contract_definition_value(contract_value, pinned_catalog)
    else {
        return Ok(false);
    };
    let (Some(input_schema), Some(output_schema)) =
        (skill.get("input_schema"), skill.get("output_schema"))
    else {
        return Ok(false);
    };
    Ok(verify_contract_against_profile(
        &validated_contract,
        &validated_profile,
        input_schema,
        output_schema,
    )
    .is_ok())
}

fn scope_value(scope: WorkflowValidationRegistryScope) -> Value {
    match scope {
        WorkflowValidationRegistryScope::Global => json!({"kind": "global", "owner_id": null}),
        WorkflowValidationRegistryScope::Project(project) => {
            json!({"kind": "project", "owner_id": project})
        }
    }
}

fn encode_manifest(
    profiles: &[WorkflowValidationProfile],
    versions: Vec<Value>,
) -> Result<Vec<u8>, StoreError> {
    Ok(canonicalize_to_vec(&CatalogueManifest {
        schema_version: 1,
        profiles,
        versions,
    })?)
}

#[cfg(test)]
mod tests {
    use unleash_protocol::canonical_sha256;

    use super::*;

    #[test]
    fn t_catalogue_retains_truth_rules_and_gates_validator_catalog_v2() {
        let input_schema = json!({"type": "object"});
        let output_schema = json!({"type": "object"});
        let exec_rule = json!({
            "id": "tests-required",
            "validator": "test_execution_matches",
            "phase": "completion",
            "severity": "required",
            "on_unknown": "block",
            "parameters": {
                "observation_pointer": "/output/observation_id",
                "expectation_slot": "workspace-tests"
            }
        });
        let truth_rule = json!({
            "id": "claim-truth",
            "validator": "claim_predicate_matches",
            "phase": "completion",
            "severity": "required",
            "on_unknown": "block",
            "parameters": {
                "claim_pointer": "/output/claim_id",
                "expectation_slot": "workspace-tests",
                "predicate_ref": {"id": "test.expectation_satisfied", "version": 1}
            }
        });
        let rules_arr = vec![exec_rule.clone(), truth_rule.clone()];
        let skill = json!({
            "input_schema": input_schema,
            "output_schema": output_schema,
            "contract": {
                "contract_id": "contract.truth",
                "version": 1,
                "rules": rules_arr
            }
        });
        let rules = local_contract_rules(&skill, "contract.truth", 1)
            .expect("truth rules must be retained by local_contract_rules");
        assert_eq!(rules.len(), 2);

        let profile_v1 = json!({
            "schema_version": "unleash.contract-profile.v1",
            "profile_id": "contract.truth",
            "version": 1,
            "canonicalization": "RFC8785",
            "input_schema_sha256": canonical_sha256(&input_schema).unwrap().hex(),
            "output_schema_sha256": canonical_sha256(&output_schema).unwrap().hex(),
            "required_rules": [
                {"id": "tests-required", "sha256": canonical_sha256(&exec_rule).unwrap().hex()},
                {"id": "claim-truth", "sha256": canonical_sha256(&truth_rule).unwrap().hex()}
            ],
            "allowed_extension_validators": ["test_execution_matches", "claim_predicate_matches"],
            "execution_versions": {
                "compiler": {"id": "workflow-compiler", "version": 1},
                "evaluator": {"id": "contract-evaluator", "version": 1},
                "validator_catalog": {"id": "validator-catalog", "version": 1}
            }
        });
        assert!(
            !matches_local_contract_profile(&profile_v1, "contract.truth", 1, &skill, rules)
                .unwrap()
        );

        let mut profile_v2 = profile_v1;
        *profile_v2
            .pointer_mut("/execution_versions/validator_catalog/version")
            .unwrap() = json!(2);
        assert!(
            matches_local_contract_profile(&profile_v2, "contract.truth", 1, &skill, rules)
                .unwrap()
        );
    }
}

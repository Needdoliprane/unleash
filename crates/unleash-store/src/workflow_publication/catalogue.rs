// SPDX-License-Identifier: Apache-2.0
//! Vérifie le sous-ensemble du manifeste produit par le résolveur local F006.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use unleash_domain::{
    CommandId, DataLocality, ProjectId, Revision, Sha256Digest, skill::is_supported_skill_format,
};
use unleash_protocol::{
    PublishWorkflowVersionPayload, canonical_sha256, from_json_str_strict,
    workflow_validation::WorkflowValidationProfile,
};
use uuid::Uuid;

use crate::workflow_activation::push_workflow_children;
use crate::workflow_run_plan::{
    RegistryScope, RegistryVersion, Role, VersionRef, read_document, registry_version,
    registry_version_by_coordinates, require_reference,
};
use crate::workflow_validation_registry::{
    RegistryEntryKey, RegistryVersionKey, WorkflowValidationRegistryEntry,
    WorkflowValidationRegistryScope,
};
use crate::{
    ConfiguredProviderProfile, ProjectRecord, SettingsScopeKind, StoreConfig, StoreError,
    UnleashStore,
};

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
        &definition.body,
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

const CLARIFY_SPECIFY_OPERATION: &str = "workflow.clarify.specify";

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
];

/// Exact local action coordinates recognized by publication (`REQ-COMP-003`).
///
/// Recognition does not establish implementation availability or authorize dispatch.
pub fn qualified_local_workflow_actions() -> impl Iterator<Item = (&'static str, u64)> {
    QUALIFIED_LOCAL_ACTIONS
        .iter()
        .map(|operation_id| (*operation_id, 1))
}

/// Subset of local workflow actions that have a real mechanical replay executor
/// (mirrors `unleash_harness::engine::automation::builtin_replay_capabilities()`, `CDX-UNL-025`).
const REPLAY_EXECUTABLE_LOCAL_ACTIONS: &[&str] = &[
    "demo.data.reconcile",
    "demo.data.observe",
    "demo.data.render",
    "fixture.rows-replay",
    "fixture.observe-row",
    "fixture.record-batch",
];

/// Returns `true` iff `(operation_id, version)` has an executable mechanical replay handler.
#[must_use]
pub(crate) fn is_replay_executable_local_action(operation_id: &str, version: u64) -> bool {
    version == 1 && REPLAY_EXECUTABLE_LOCAL_ACTIONS.contains(&operation_id)
}

fn ensure_intent_questions_resolved(
    conn: &Connection,
    project: ProjectId,
    draft_id: &str,
    body: &Value,
) -> Result<(), StoreError> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT payload_state, payload_json
             FROM events
             WHERE aggregate_type = 'workflow_draft'
               AND aggregate_id = ?1
               AND project_id = ?2
               AND event_type = 'WorkflowDraftCreatedFromIntent'
             ORDER BY sequence DESC
             LIMIT 1",
            params![draft_id, project.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((payload_state, payload_json)) = row else {
        return Ok(());
    };
    if payload_state != "full" {
        return Err(StoreError::EvidenceUnavailable(
            "L'événement de création depuis intention est purgé ou incomplet ; clarification impossible à vérifier".to_owned(),
        ));
    }
    let event: Value = serde_json::from_str(&payload_json)?;
    let open_questions = event
        .get("open_questions")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            StoreError::InvariantViolation(
                "Événement WorkflowDraftCreatedFromIntent corrompu (`open_questions` invalide)"
                    .to_owned(),
            )
        })?;
    if open_questions.is_empty() {
        return Ok(());
    }
    let assumptions = event
        .get("assumptions")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            StoreError::InvariantViolation(
                "Événement WorkflowDraftCreatedFromIntent corrompu (`assumptions` invalide)"
                    .to_owned(),
            )
        })?;
    let body_digest = canonical_sha256(body)?.as_prefixed_str();
    let unresolved_marker = format!("unresolved_body_sha256:{body_digest}");
    let has_marker = assumptions
        .iter()
        .filter_map(Value::as_str)
        .any(|item| item.starts_with("unresolved_body_sha256:"));
    if !has_marker {
        return Err(StoreError::InvariantViolation(
            "Marqueur `unresolved_body_sha256` manquant sur un brouillon avec questions ouvertes"
                .to_owned(),
        ));
    }
    if assumptions
        .iter()
        .any(|item| item.as_str() == Some(unresolved_marker.as_str()))
    {
        return Err(invalid(
            "Le brouillon issu d'intention comporte des questions ouvertes non résolues ; modifier le corps du workflow via SaveWorkflowDraft avant publication",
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
        && qualified_local_workflow_actions().any(|(operation_id, version)| {
            node.pointer("/operation/version").and_then(Value::as_u64) == Some(version)
                && node.pointer("/operation/id").and_then(Value::as_str) == Some(operation_id)
        })
}

fn verify_nodes(definition: &Definition) -> Result<(), StoreError> {
    let mut pending = vec![&definition.body];
    while let Some(node) = pending.pop() {
        match node.get("kind").and_then(Value::as_str) {
            Some("action") => {
                if node.pointer("/operation/id").and_then(Value::as_str)
                    == Some(CLARIFY_SPECIFY_OPERATION)
                {
                    return Err(invalid(
                        "Un workflow contenant `workflow.clarify.specify` ne peut jamais être publié avant clarification",
                    ));
                }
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

#[derive(Deserialize)]
struct PolicyProfilesView {
    allowed_profiles: Vec<PolicyProfileCoord>,
    fallback_profiles: Vec<PolicyProfileCoord>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyProfileCoord {
    profile_id: Uuid,
    profile_version: u64,
    digest: Sha256Digest,
}

impl UnleashStore {
    /// Lit dans un même snapshot transactionnel les entrées canoniques du Store pour
    /// `DraftWorkflowFromIntent` : projet (`sources_json` décodé en `ProjectSourceSpec`),
    /// profil fournisseur éventuel (validé via `provider_profiles::resolve`) et
    /// indicateurs `(is_forbidden, is_local_only, requested_profile_allowed_by_policy)`.
    ///
    /// # Errors
    /// Échoue de manière fermée (`StoreError`) si le projet est absent, si le brouillon existe
    /// déjà, si une colonne JSON `projects` / `settings` / `provider_profiles` est corrompue ou
    /// si les digests/portées d'une politique modèle ou d'un profil divergent.
    pub fn read_intent_compilation_inputs(
        &self,
        project_id: ProjectId,
        draft_id: &str,
        profile_ref: Option<&str>,
        command_id: CommandId,
    ) -> Result<
        (
            ProjectRecord,
            Option<ConfiguredProviderProfile>,
            (bool, bool, bool),
        ),
        StoreError,
    > {
        let draft_lookup = draft_id.to_owned();
        let profile_lookup = profile_ref
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let now_ms = self.config().clock.now_ms();

        self.read_snapshot(move |conn, _| {
            read_intent_compilation_inputs_conn(
                conn,
                now_ms,
                project_id,
                &draft_lookup,
                profile_lookup.as_deref(),
                command_id,
            )
        })
    }
}

fn read_intent_compilation_inputs_conn(
    conn: &Connection,
    now_ms: unleash_domain::TimestampMs,
    project_id: ProjectId,
    draft_id: &str,
    profile_ref: Option<&str>,
    command_id: CommandId,
) -> Result<
    (
        ProjectRecord,
        Option<ConfiguredProviderProfile>,
        (bool, bool, bool),
    ),
    StoreError,
> {
    let exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM workflow_drafts WHERE draft_id = ?1)",
            [draft_id],
            |r| r.get(0),
        )
        .map_err(StoreError::from_rusqlite)?;
    if exists {
        return Err(StoreError::RevisionConflict {
            current_revision: Revision::new(1),
            expected_revision: Revision::INITIAL,
            command_id: Some(command_id),
        });
    }

    let project = crate::projects_settings::get_project_conn(conn, project_id)?;
    let pid_str = project_id.to_string();
    let _ = crate::projects_settings::read_settings_conn(
        conn,
        now_ms,
        SettingsScopeKind::Project,
        &pid_str,
    )?;
    let _ = crate::projects_settings::read_settings_conn(
        conn,
        now_ms,
        SettingsScopeKind::User,
        "default",
    )?;

    let project_policies = crate::model_policy_versions::read_active_versions(
        conn,
        (SettingsScopeKind::Project, &pid_str),
    )?;
    let user_policies = crate::model_policy_versions::read_active_versions(
        conn,
        (SettingsScopeKind::User, "default"),
    )?;
    let (is_forbidden, is_local_only) = evaluate_active_model_policies(
        conn,
        project_policies.values().chain(user_policies.values()),
    )?;

    let resolved_profile = match profile_ref {
        Some(reference) => resolve_configured_profile_conn(conn, project_id, reference)?,
        None => None,
    };
    let requested_profile_allowed = match &resolved_profile {
        None => true,
        Some(configured) => {
            let pref =
                crate::model_selection_bindings::PreferredProfileRef::from_configured(configured);
            let ok_project = project_policies.is_empty()
                || project_policies.values().any(|p| p.allows_profile(&pref));
            let ok_user =
                user_policies.is_empty() || user_policies.values().any(|p| p.allows_profile(&pref));
            ok_project && ok_user
        }
    };

    Ok((
        project,
        resolved_profile,
        (is_forbidden, is_local_only, requested_profile_allowed),
    ))
}

fn evaluate_active_model_policies<'a>(
    conn: &Connection,
    policies: impl Iterator<Item = &'a crate::ModelPolicyVersion>,
) -> Result<(bool, bool), StoreError> {
    let mut is_forbidden = false;
    let mut is_local_only = false;
    for policy in policies {
        let view = PolicyProfilesView::deserialize(serde_json::to_value(policy)?)?;
        let limits = policy.limits();
        if limits.max_llm_calls == 0
            || limits.max_output_tokens == 0
            || limits.max_cost_microusd == 0
            || view.allowed_profiles.is_empty()
        {
            is_forbidden = true;
            continue;
        }
        let mut all_local = true;
        for coord in view.allowed_profiles.iter().chain(&view.fallback_profiles) {
            let resolved =
                crate::provider_profiles::resolve(conn, coord.profile_id, coord.profile_version)?
                    .ok_or_else(|| {
                    StoreError::InvariantViolation(
                        "profil autorisé par une politique modèle active absent du registre"
                            .to_owned(),
                    )
                })?;
            if resolved.configuration_digest != coord.digest {
                return Err(StoreError::InvariantViolation(
                    "digest du profil dans la politique modèle divergent de la version configurée"
                        .to_owned(),
                ));
            }
            if resolved.configuration.payload.locality() != DataLocality::LocalOnly {
                all_local = false;
            }
        }
        if all_local {
            is_local_only = true;
        }
    }
    Ok((is_forbidden, is_local_only))
}

fn resolve_configured_profile_conn(
    conn: &Connection,
    project_id: ProjectId,
    reference: &str,
) -> Result<Option<ConfiguredProviderProfile>, StoreError> {
    let pid_str = project_id.to_string();
    let row: Option<(String, i64)> = conn
        .query_row(
            "SELECT profile_id, profile_version
             FROM provider_profiles
             WHERE (profile_version_ref = ?1 OR profile_id = ?1)
               AND ((scope_kind = 'project' AND scope_owner_key = ?2)
                    OR (scope_kind = 'user' AND scope_owner_key = 'default'))
             ORDER BY CASE WHEN scope_kind = 'project' THEN 0 ELSE 1 END,
                      profile_version DESC
             LIMIT 1",
            params![reference, pid_str],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(StoreError::from_rusqlite)?;
    let Some((raw_id, raw_ver)) = row else {
        return Ok(None);
    };
    let profile_id = raw_id.parse::<Uuid>().map_err(|_| {
        StoreError::InvariantViolation("profile_id non UUID dans provider_profiles".to_owned())
    })?;
    let profile_version = u64::try_from(raw_ver).map_err(|_| {
        StoreError::InvariantViolation("profile_version négative dans provider_profiles".to_owned())
    })?;
    let configured = crate::provider_profiles::resolve(conn, profile_id, profile_version)?
        .ok_or_else(|| {
            StoreError::InvariantViolation(
                "version de profil absente lors de la résolution canonique".to_owned(),
            )
        })?;
    if let Some(owner) = configured.configuration.project_id
        && owner != project_id
    {
        return Err(StoreError::InvariantViolation(
            "portée du profil résolu incohérente avec le projet".to_owned(),
        ));
    }
    Ok(Some(configured))
}

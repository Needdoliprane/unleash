//! Liaison tardive explicite d'un slot `late` vierge d'un run de workflow (`REQ-AGENT-008`).
//!
//! Un run actif conserve de façon immuable sa définition engagée et ses liaisons fixes.
//! Un slot déclaré `late` ne peut être lié qu'une seule fois, avant toute activation de
//! nœud utilisant ce slot, sous respect du niveau, du plafond de capacités et du profil
//! contractuel (Algorithme V1). L'engagement est persisté dans `registry_bindings` avec
//! les événements `RoleBound` et `SkillBound`.

use std::collections::BTreeSet;

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::Deserialize;
use serde_json::{Value, json};
use unleash_domain::{ActorId, DaemonMode, ProjectId, Revision, RunId, Sha256Digest, TimestampMs};
use unleash_protocol::{ReasonCode, canonical_sha256, canonicalize_to_vec};
use uuid::Uuid;

use crate::{
    DaemonStateRow, PrepareObjectRequest, PublishObjectReferenceRequest, StoreConfig, StoreError,
    UnleashStore, WriteCriticality,
    commands::read_daemon_state_tx,
    objects::tx_publish_owned_reference,
    workflow_activation::push_workflow_children,
    workflow_run_plan::{
        self, RegistryScope, RegistryVersion, Role, RunBinding, RunManifestTarget, VersionRef,
        WorkflowLevel,
    },
};

/// Demande explicite de liaison tardive d'un slot `late` déclaré dans un run actif.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LateSlotBindingRequest {
    /// Identifiant du run cible (doit être non terminal).
    pub run_id: RunId,
    /// Révision attendue du run (CAS optimiste).
    pub expected_revision: Revision,
    /// Nom du slot déclaré en mode `late` dans la définition engagée du run.
    pub slot_id: String,
    /// Identifiant logique du rôle publié à engager.
    pub role_id: String,
    /// Version exacte du rôle publié à engager (`>= 1`).
    pub role_version: u32,
    /// Scope explicite éventuel du rôle (`global` ou `project`).
    pub role_scope_kind: Option<String>,
    /// Propriétaire de scope éventuel lorsque `role_scope_kind` est `project`.
    pub role_scope_owner_id: Option<String>,
    /// Acteur portant l'événement d'engagement.
    pub actor_id: ActorId,
}

/// Résultat durable d'une liaison tardive engagée sur `registry_bindings`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LateSlotBindingCommit {
    /// Identifiant du run modifié.
    pub run_id: RunId,
    /// Nom du slot lié.
    pub slot_id: String,
    /// Nouvelle révision du run après engagement.
    pub run_revision: Revision,
    /// Empreinte SHA-256 du document immuable de liaison engagé.
    pub bound_versions_hash: Sha256Digest,
    /// Identifiant de version registre du rôle engagé.
    pub role_version_id: String,
    /// Identifiant de version registre du skill d'entrée engagé.
    pub entry_skill_version_id: String,
    /// Identifiants de versions registre de tous les skills engagés.
    pub skill_version_ids: Vec<String>,
    /// Identifiants de versions registre des contrats engagés.
    pub contract_version_ids: Vec<String>,
    /// Identifiant de l'événement `RoleBound` persisté.
    pub role_bound_event_id: Uuid,
    /// Identifiants des événements `SkillBound` persistés.
    pub skill_bound_event_ids: Vec<Uuid>,
}

struct RunHeader {
    project_id: ProjectId,
    mission_id: String,
    workflow_version_id: String,
    definition_hash: Sha256Digest,
    effective_bundle_hash: Sha256Digest,
    state: String,
    revision: Revision,
}

struct PreparedLateBinding {
    project_id: ProjectId,
    slot_nodes: Vec<String>,
    binding: RunBinding,
    role: RegistryVersion,
    entry_skill: RegistryVersion,
    skills: Vec<RegistryVersion>,
    contracts: Vec<RegistryVersion>,
    bytes: Vec<u8>,
    bound_versions_hash: Sha256Digest,
}

#[derive(Deserialize)]
struct ProfileRequiredRule {
    id: String,
    sha256: String,
}

#[derive(Deserialize)]
struct ContractProfileDoc {
    schema_version: String,
    canonicalization: String,
    #[serde(default)]
    allowed_extension_validators: Vec<String>,
    input_schema_sha256: String,
    output_schema_sha256: String,
    #[serde(default)]
    required_rules: Vec<ProfileRequiredRule>,
}

#[derive(Deserialize)]
struct SkillContractDoc {
    #[serde(default)]
    rules: Vec<Value>,
}

#[derive(Deserialize)]
struct SkillDoc {
    schema_version: String,
    input_schema: Value,
    output_schema: Value,
    #[serde(default)]
    requested_capabilities: Vec<String>,
    contract: SkillContractDoc,
}

impl UnleashStore {
    /// Engage de façon explicite et définitive un rôle publié sur un slot `late` vierge (`REQ-AGENT-008`).
    ///
    /// # Errors
    /// Refuse avec [`ReasonCode::TerminalImmutable`] sur un run terminal, [`StoreError::RevisionConflict`]
    /// en cas de CAS périmé, [`ReasonCode::BindingAlreadyEngaged`] sur un slot fixe, déjà lié ou dont
    /// un nœud a déjà été activé, et [`ReasonCode::IncompatibleRole`] si le rôle viole le niveau, le
    /// plafond de capacités ou le profil contractuel du slot.
    pub fn bind_late_workflow_slot(
        &self,
        request: LateSlotBindingRequest,
    ) -> Result<LateSlotBindingCommit, StoreError> {
        validate_request(&request)?;
        let config = self.config().clone();
        let prepared = self.read_snapshot(|conn, _| prepare_binding(conn, &config, &request))?;
        let byte_length =
            u64::try_from(prepared.bytes.len()).map_err(|_| StoreError::InvalidArgument {
                reason: None,
                message: "late binding document exceeds maximum size".to_owned(),
            })?;
        let run_id_text = request.run_id.to_string();
        let prepared_handle = self.prepare_object(PrepareObjectRequest {
            object_hash: prepared.bound_versions_hash,
            byte_length,
            media_type: "application/json".to_owned(),
            owner_kind: "workflow_run".to_owned(),
            owner_id: run_id_text.clone(),
        })?;
        let pin_id = prepared_handle.pin_id.clone();
        let publish_req = PublishObjectReferenceRequest {
            pin_id: pin_id.clone(),
            object_hash: prepared_handle.object_hash,
            object_generation: prepared_handle.object_generation,
            owner_kind: "workflow_run".to_owned(),
            owner_id: run_id_text,
            source_field: workflow_run_plan::late_binding_field(&request.slot_id),
        };
        if let Err(error) = self.write_prepared_object_bytes(&prepared_handle, &prepared.bytes) {
            if let Err(release_error) = self.release_pin(&pin_id) {
                tracing::warn!(%release_error, "could not release late binding preparation pin");
            }
            return Err(error);
        }
        let committed = self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            commit_late_binding_tx(tx, &config, now, &request, &prepared, &publish_req)
        });
        if committed.is_err()
            && let Err(release_error) = self.release_pin(&pin_id)
        {
            tracing::warn!(%release_error, "could not release late binding preparation pin");
        }
        committed
    }
}

fn validate_request(request: &LateSlotBindingRequest) -> Result<(), StoreError> {
    if request.slot_id.trim().is_empty()
        || request.role_id.trim().is_empty()
        || request.role_version == 0
    {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "late binding requires non-empty slot_id, role_id and role_version >= 1"
                .to_owned(),
        });
    }
    Ok(())
}

fn prepare_binding(
    conn: &Connection,
    config: &StoreConfig,
    request: &LateSlotBindingRequest,
) -> Result<PreparedLateBinding, StoreError> {
    let header = load_run_header(conn, request.run_id)?;
    check_run_mutable(&header, request.expected_revision)?;
    let plan = workflow_run_plan::load_run_manifest(
        conn,
        config,
        &RunManifestTarget {
            run: request.run_id,
            mission: &header.mission_id,
            version: &header.workflow_version_id,
            definition_hash: header.definition_hash,
            bundle_hash: header.effective_bundle_hash,
        },
    )?;
    let (slot_level, ceiling, contract_profile) = match plan.binding(&request.slot_id) {
        Some(RunBinding::Unbound {
            level,
            capability_ceiling,
            contract_profile,
        }) => (level, capability_ceiling, contract_profile),
        Some(RunBinding::Bound { .. }) => {
            return Err(contract_err(
                ReasonCode::BindingAlreadyEngaged,
                format!(
                    "slot '{}' is already fixed in the run plan",
                    request.slot_id
                ),
            ));
        }
        None => {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: format!("unknown workflow binding slot '{}'", request.slot_id),
            });
        }
    };
    ensure_slot_virgin(conn, request.run_id, &request.slot_id, &[])?;
    let def: Value = workflow_run_plan::read_document(conn, config, header.definition_hash)?;
    let slot_nodes = task_nodes_for_slot(&def, &request.slot_id);
    ensure_slot_virgin(conn, request.run_id, &request.slot_id, &slot_nodes)?;

    let role_ref = VersionRef {
        id: request.role_id.clone(),
        version: request.role_version,
        scope: request.role_scope_kind.as_ref().map(|kind| RegistryScope {
            kind: kind.clone(),
            owner_id: request.role_scope_owner_id.clone(),
        }),
    };
    let binding = workflow_run_plan::resolve_role(conn, config, header.project_id, &role_ref)?;
    let RunBinding::Bound {
        ref role,
        ref entry_skill,
        ref skills,
        ref contracts,
    } = binding
    else {
        return Err(StoreError::InvariantViolation(
            "resolved candidate role must produce a bound record".to_owned(),
        ));
    };

    verify_late_slot_compatibility(
        conn,
        config,
        header.project_id,
        (slot_level, ceiling, contract_profile),
        (role, entry_skill, skills),
    )?;

    let bytes = canonicalize_to_vec(&binding)?;
    let bound_versions_hash = Sha256Digest::from_bytes(&bytes);
    Ok(PreparedLateBinding {
        project_id: header.project_id,
        slot_nodes,
        role: role.clone(),
        entry_skill: entry_skill.clone(),
        skills: skills.clone(),
        contracts: contracts.clone(),
        binding,
        bytes,
        bound_versions_hash,
    })
}

fn verify_late_slot_compatibility(
    conn: &Connection,
    config: &StoreConfig,
    project_id: ProjectId,
    (slot_level, ceiling, contract_profile): (&WorkflowLevel, &[String], &VersionRef),
    (role, entry_skill, skills): (&RegistryVersion, &RegistryVersion, &[RegistryVersion]),
) -> Result<(), StoreError> {
    let role_doc: Role = workflow_run_plan::read_document(conn, config, role.content_hash)?;
    if role_doc.level.as_ref() != Some(slot_level) {
        return Err(contract_err(
            ReasonCode::IncompatibleRole,
            "candidate role level does not match late slot level",
        ));
    }
    let allowed_caps: BTreeSet<&str> = ceiling.iter().map(String::as_str).collect();
    for cap in &role_doc.requested_capabilities {
        if !allowed_caps.contains(cap.as_str()) {
            return Err(contract_err(
                ReasonCode::IncompatibleRole,
                format!("role capability '{cap}' exceeds late slot ceiling"),
            ));
        }
    }
    for skill in skills {
        let skill_doc: SkillDoc =
            workflow_run_plan::read_document(conn, config, skill.content_hash)?;
        if skill_doc.schema_version != "unleash.skill.v1" {
            return Err(contract_err(
                ReasonCode::IncompatibleRole,
                "unsupported skill schema version for late slot",
            ));
        }
        for cap in &skill_doc.requested_capabilities {
            if !allowed_caps.contains(cap.as_str()) {
                return Err(contract_err(
                    ReasonCode::IncompatibleRole,
                    format!("skill capability '{cap}' exceeds late slot ceiling"),
                ));
            }
        }
    }
    verify_contract_profile_v1(conn, config, project_id, contract_profile, entry_skill)
}

fn verify_contract_profile_v1(
    conn: &Connection,
    config: &StoreConfig,
    project_id: ProjectId,
    contract_profile: &VersionRef,
    entry_skill: &RegistryVersion,
) -> Result<(), StoreError> {
    let profile_ver =
        workflow_run_plan::registry_version(conn, project_id, "contract", contract_profile)?;
    let profile: ContractProfileDoc =
        workflow_run_plan::read_document(conn, config, profile_ver.content_hash)?;
    if profile.schema_version != "unleash.contract-profile.v1"
        || profile.canonicalization != "RFC8785"
    {
        return Err(contract_err(
            ReasonCode::IncompatibleRole,
            "unsupported late slot contract profile",
        ));
    }
    let skill: SkillDoc = workflow_run_plan::read_document(conn, config, entry_skill.content_hash)?;
    if canonical_sha256(&skill.input_schema)?.hex() != profile.input_schema_sha256
        || canonical_sha256(&skill.output_schema)?.hex() != profile.output_schema_sha256
    {
        return Err(contract_err(
            ReasonCode::IncompatibleRole,
            "candidate skill input/output schema differs from late slot contract profile",
        ));
    }
    let mut required_ids = BTreeSet::new();
    for req_rule in &profile.required_rules {
        required_ids.insert(req_rule.id.as_str());
        let matched = skill
            .contract
            .rules
            .iter()
            .find(|rule| rule.get("id").and_then(Value::as_str) == Some(req_rule.id.as_str()));
        let Some(candidate_rule) = matched else {
            return Err(contract_err(
                ReasonCode::IncompatibleRole,
                format!("missing required contract rule '{}'", req_rule.id),
            ));
        };
        if canonical_sha256(candidate_rule)?.hex() != req_rule.sha256 {
            return Err(contract_err(
                ReasonCode::IncompatibleRole,
                format!(
                    "contract rule '{}' digest differs from profile",
                    req_rule.id
                ),
            ));
        }
    }
    for rule in &skill.contract.rules {
        let Some(rule_id) = rule.get("id").and_then(Value::as_str) else {
            return Err(contract_err(
                ReasonCode::IncompatibleRole,
                "skill contract rule is missing an identifier",
            ));
        };
        if required_ids.contains(rule_id) {
            continue;
        }
        let severity_ok = rule.get("severity").and_then(Value::as_str) == Some("required");
        let validator_ok = rule
            .get("validator")
            .and_then(Value::as_str)
            .is_some_and(|v| {
                profile
                    .allowed_extension_validators
                    .iter()
                    .any(|allowed| allowed == v)
            });
        if !severity_ok || !validator_ok {
            return Err(contract_err(
                ReasonCode::IncompatibleRole,
                format!("extra contract rule '{rule_id}' is not allowed by late slot profile"),
            ));
        }
    }
    Ok(())
}

fn commit_late_binding_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    request: &LateSlotBindingRequest,
    prepared: &PreparedLateBinding,
    publish_req: &PublishObjectReferenceRequest,
) -> Result<LateSlotBindingCommit, StoreError> {
    let daemon = read_daemon_state_tx(tx)?;
    if daemon.mode != DaemonMode::Ready {
        return Err(StoreError::RecoveryInProgress(
            "late slot binding requires a ready daemon".to_owned(),
        ));
    }
    let header = load_run_header(tx, request.run_id)?;
    check_run_mutable(&header, request.expected_revision)?;
    ensure_slot_virgin(tx, request.run_id, &request.slot_id, &prepared.slot_nodes)?;
    if let RunBinding::Bound {
        role,
        entry_skill,
        skills,
        contracts,
    } = &prepared.binding
    {
        for version in [role, entry_skill]
            .into_iter()
            .chain(skills)
            .chain(contracts)
        {
            workflow_run_plan::require_registry_version(
                tx,
                &version.id,
                version.content_hash,
                false,
            )?;
        }
    }

    tx_publish_owned_reference(
        tx,
        config.id_generator.as_ref(),
        now,
        publish_req,
        daemon.authority_generation,
    )?;

    let next_revision = header.revision.next();
    let expected_i64 = i64::try_from(header.revision.as_u64())
        .map_err(|_| StoreError::InvariantViolation("workflow run revision overflow".to_owned()))?;
    let next_i64 = i64::try_from(next_revision.as_u64()).map_err(|_| {
        StoreError::InvariantViolation("workflow run next revision overflow".to_owned())
    })?;
    let updated = tx.execute(
        "UPDATE workflow_runs SET revision = ?1 WHERE run_id = ?2 AND revision = ?3",
        params![next_i64, request.run_id.to_string(), expected_i64],
    )?;
    if updated != 1 {
        return Err(StoreError::RevisionConflict {
            current_revision: header.revision,
            expected_revision: request.expected_revision,
            command_id: None,
        });
    }

    let (role_bound_event_id, skill_bound_event_ids) = append_role_and_skill_bound_events(
        tx,
        (config, &daemon),
        now,
        next_i64,
        request,
        prepared,
    )?;

    tx.execute(
        "INSERT INTO registry_bindings(run_id, slot_id, bound_versions_hash, bound_event_id, state)
         VALUES(?1, ?2, ?3, ?4, 'bound')",
        params![
            request.run_id.to_string(),
            request.slot_id,
            prepared.bound_versions_hash.to_string(),
            role_bound_event_id.to_string(),
        ],
    )?;

    Ok(LateSlotBindingCommit {
        run_id: request.run_id,
        slot_id: request.slot_id.clone(),
        run_revision: next_revision,
        bound_versions_hash: prepared.bound_versions_hash,
        role_version_id: prepared.role.id.clone(),
        entry_skill_version_id: prepared.entry_skill.id.clone(),
        skill_version_ids: prepared.skills.iter().map(|s| s.id.clone()).collect(),
        contract_version_ids: prepared.contracts.iter().map(|c| c.id.clone()).collect(),
        role_bound_event_id,
        skill_bound_event_ids,
    })
}

fn append_role_and_skill_bound_events(
    tx: &Transaction<'_>,
    (config, daemon): (&StoreConfig, &DaemonStateRow),
    now: TimestampMs,
    next_i64: i64,
    request: &LateSlotBindingRequest,
    prepared: &PreparedLateBinding,
) -> Result<(Uuid, Vec<Uuid>), StoreError> {
    let role_bound_event_id = config.id_generator.new_uuid();
    let role_payload = json!({
        "run_id": request.run_id,
        "slot_id": request.slot_id,
        "role_version_id": prepared.role.id,
        "entry_skill_version_id": prepared.entry_skill.id,
        "bound_versions_hash": prepared.bound_versions_hash,
    });
    append_run_binding_event(
        tx,
        daemon,
        (request.run_id, prepared.project_id, next_i64, 0),
        (role_bound_event_id, "RoleBound", &request.actor_id, now),
        &role_payload,
    )?;

    let mut skill_bound_event_ids = Vec::with_capacity(prepared.skills.len());
    for (idx, skill) in prepared.skills.iter().enumerate() {
        let ordinal = i64::try_from(idx + 1).map_err(|_| {
            StoreError::InvariantViolation("skill binding event ordinal overflow".to_owned())
        })?;
        let event_id = config.id_generator.new_uuid();
        let skill_payload = json!({
            "run_id": request.run_id,
            "slot_id": request.slot_id,
            "skill_version_id": skill.id,
            "content_hash": skill.content_hash,
            "is_entry_skill": skill.id == prepared.entry_skill.id,
        });
        append_run_binding_event(
            tx,
            daemon,
            (request.run_id, prepared.project_id, next_i64, ordinal),
            (event_id, "SkillBound", &request.actor_id, now),
            &skill_payload,
        )?;
        skill_bound_event_ids.push(event_id);
    }
    Ok((role_bound_event_id, skill_bound_event_ids))
}

fn append_run_binding_event(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    (run_id, project_id, revision, ordinal): (RunId, ProjectId, i64, i64),
    (event_id, event_type, actor_id, now): (Uuid, &str, &ActorId, TimestampMs),
    payload: &Value,
) -> Result<(), StoreError> {
    let run_str = run_id.to_string();
    tx.execute(
        "INSERT INTO events(
            event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision,
            event_ordinal, event_type, schema_version, project_id, actor_ref, actor_id,
            occurred_at_ms, recorded_at_ms, payload_json, payload_state, payload_hash,
            sensitivity, command_actor_id, command_id, causation_kind, causation_id,
            causation_receipt_id, correlation_id
         ) VALUES(
            ?1, ?2, 'workflow_run', ?3, ?4, ?5, ?6, 1, ?7, ?8, ?8,
            ?9, ?9, ?10, 'full', ?11, 'project', NULL, NULL, 'external', ?3, NULL, ?3
         )",
        params![
            event_id.to_string(),
            daemon.stream_id.to_string(),
            run_str,
            revision,
            ordinal,
            event_type,
            project_id.to_string(),
            actor_id.as_str(),
            now.as_i64(),
            serde_json::to_string(payload)?,
            canonical_sha256(payload)?.to_string(),
        ],
    )?;
    Ok(())
}

fn load_run_header(conn: &Connection, run_id: RunId) -> Result<RunHeader, StoreError> {
    let row: Option<(String, String, String, String, String, String, i64)> = conn
        .query_row(
            "SELECT m.project_id, r.mission_id, r.workflow_version_id, wv.content_hash,
                    r.effective_bundle_hash, r.state, r.revision
               FROM workflow_runs r
               JOIN missions m ON m.mission_id = r.mission_id
               JOIN workflow_versions wv ON wv.workflow_version_id = r.workflow_version_id
              WHERE r.run_id = ?1",
            [run_id.to_string()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            },
        )
        .optional()?;
    let Some((
        project_str,
        mission_id,
        workflow_version_id,
        def_hash_str,
        bundle_hash_str,
        state,
        raw_revision,
    )) = row
    else {
        return Err(StoreError::NotFound(format!("workflow run {run_id}")));
    };
    let project_id = project_str
        .parse()
        .map_err(|_| StoreError::InvariantViolation("invalid mission project_id".to_owned()))?;
    let revision_value = u64::try_from(raw_revision)
        .map_err(|_| StoreError::InvariantViolation("negative workflow run revision".to_owned()))?;
    Ok(RunHeader {
        project_id,
        mission_id,
        workflow_version_id,
        definition_hash: workflow_run_plan::parse_hash(&def_hash_str)?,
        effective_bundle_hash: workflow_run_plan::parse_hash(&bundle_hash_str)?,
        state,
        revision: Revision::new(revision_value),
    })
}

fn check_run_mutable(header: &RunHeader, expected_revision: Revision) -> Result<(), StoreError> {
    if matches!(header.state.as_str(), "succeeded" | "failed" | "cancelled") {
        return Err(contract_err(
            ReasonCode::TerminalImmutable,
            format!(
                "terminal workflow run in state '{}' cannot bind slots",
                header.state
            ),
        ));
    }
    if header.revision != expected_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: header.revision,
            expected_revision,
            command_id: None,
        });
    }
    Ok(())
}

fn ensure_slot_virgin(
    conn: &Connection,
    run_id: RunId,
    slot_id: &str,
    slot_nodes: &[String],
) -> Result<(), StoreError> {
    let run_str = run_id.to_string();
    let already_bound: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM registry_bindings WHERE run_id = ?1 AND slot_id = ?2)",
        params![run_str, slot_id],
        |row| row.get(0),
    )?;
    if already_bound {
        return Err(contract_err(
            ReasonCode::BindingAlreadyEngaged,
            format!("late slot '{slot_id}' is already bound on run {run_id}"),
        ));
    }
    for node_id in slot_nodes {
        let activated: bool = conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM step_instances WHERE run_id = ?1 AND definition_node_id = ?2
             )",
            params![run_str, node_id],
            |row| row.get(0),
        )?;
        if activated {
            return Err(contract_err(
                ReasonCode::BindingAlreadyEngaged,
                format!("late slot '{slot_id}' already has an activated step for node '{node_id}'"),
            ));
        }
    }
    Ok(())
}

fn task_nodes_for_slot(definition: &Value, slot_id: &str) -> Vec<String> {
    let mut nodes = Vec::new();
    let Some(body) = definition.get("body") else {
        return nodes;
    };
    let mut pending = vec![body];
    while let Some(node) = pending.pop() {
        if node.get("kind").and_then(Value::as_str) == Some("task")
            && node.get("binding").and_then(Value::as_str) == Some(slot_id)
            && let Some(node_id) = node.get("id").and_then(Value::as_str)
        {
            nodes.push(node_id.to_owned());
        }
        push_workflow_children(&mut pending, node);
    }
    nodes
}

fn contract_err(reason: ReasonCode, message: impl Into<String>) -> StoreError {
    StoreError::ContractViolation {
        reason: Some(reason),
        message: message.into(),
    }
}

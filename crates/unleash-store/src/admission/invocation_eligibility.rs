//! Observe the durable inputs of an assignment with a zero-call local model policy.

use std::{collections::BTreeMap, io::ErrorKind, sync::atomic::Ordering};

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use unleash_domain::{
    AdmissionClass, AuthorityGeneration, DaemonEpoch, DaemonMode, DataLocality, InvocationId,
    ProjectId, Revision, Sha256Digest, TimestampMs,
};
use unleash_protocol::{
    ProviderAuthentication, ProviderPricing, ReasonCode, canonical_sha256, canonicalize_to_vec,
    from_json_str_strict,
};
use uuid::Uuid;

use super::{
    AdmissionCandidate, AdmissionEligibilityObservation, AdmissionSnapshotToken, AdmissionUnit,
    AdmissionUrgency, ExecutionAdmissionSnapshot, check_lineage, current_eligibility,
    eligibility_binding, integer, observation_revision, record_eligibility, revision, unsigned,
    validate_candidate, validate_scope_and_subjects,
};
use crate::{
    DaemonStateRow, ModelPolicyLimits, PrepareObjectRequest, PreparedObjectHandle,
    PublishObjectReferenceRequest, StoreConfig, StoreError, UnleashStore, WriteCriticality,
    budgets::BudgetReservationRequest,
    commands::{read_daemon_state_conn, read_daemon_state_tx},
    model_selection_bindings::{PreferredProfileRef, require_profile},
    objects::{
        read_prepared_evidence_bytes_bounded, read_verified_evidence_bytes_bounded,
        tx_publish_owned_reference,
    },
    policies_secrets::{SubjectKind, ensure_subject_not_blocked_tx},
    role_model_policy::QueuedRolePolicies,
    task_assignment::configured_profile,
    workflow_run_plan::{
        EntrySkillContract, RunManifestTarget, VersionRef, load_run_manifest_bounded,
        require_run_manifest,
    },
};

/// Principal registered by the daemon for assignment eligibility observations.
pub const INVOCATION_ELIGIBILITY_OBSERVER_PRINCIPAL: &str = "system:invocation-eligibility";
const MAX_OBSERVATION_SECONDS: u64 = 60;
// The supported local documents are small JSON objects, also read under the writer.
const MAX_EFFECT_DOCUMENT_BYTES: usize = 1_048_576;

#[derive(PartialEq, Eq)]
struct AssignmentPins {
    unit_revision: i64,
    queued_at_ms: i64,
    project_id: String,
    bundle_hash: String,
    profile_version_ref: String,
    profile_digest: String,
    policy_hash: String,
    actor_id: String,
    effects: EffectTarget,
}

#[derive(PartialEq, Eq)]
struct EffectTarget {
    run_id: String,
    mission_id: String,
    workflow_version_id: String,
    definition_hash: String,
    plan_hash: String,
    assignment_id: String,
    role_version_id: String,
    contract_version_id: String,
}

#[derive(PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct EffectDocuments {
    run_plan: Sha256Digest,
    role: Sha256Digest,
    skill: Sha256Digest,
    contract: Sha256Digest,
}

struct RetainedEffectDocuments {
    hashes: EffectDocuments,
    role_version: String,
    skill_version: String,
    contract_version: String,
}

struct VerifiedAssignment {
    pins: AssignmentPins,
    bundle: Value,
    profile: PreferredProfileRef,
    effects: Option<EffectDocuments>,
    project: ProjectId,
    authority: AuthorityGeneration,
    epoch: DaemonEpoch,
    source_revision: Revision,
    observed_at: TimestampMs,
    valid_until: TimestampMs,
}

impl UnleashStore {
    /// Observe the exact queued assignment and publish its evidence for the scheduler.
    ///
    /// Covers a retained local profile and a policy with zero model calls, tokens and cost.
    /// The observation carries a billable effect inventory only for a supported, closed
    /// set of retained assignment documents.
    ///
    /// # Errors
    /// Propagates unexpected store, CAS and serialization errors.
    pub fn observe_invocation_admission_eligibility(
        &self,
        invocation: InvocationId,
    ) -> Result<Option<Uuid>, StoreError> {
        let Some(initial) = read_assignment(self, invocation)? else {
            return Ok(None);
        };
        let bytes = canonicalize_to_vec(&initial.pins.observation(
            (initial.authority, initial.epoch),
            invocation,
            initial.effects.as_ref(),
        ))?;
        let object_hash = Sha256Digest::from_bytes(&bytes);
        if let Some(evidence) = self.read_snapshot(|conn, _| {
            initial.current_observation(conn, self.config(), invocation, object_hash)
        })? {
            return Ok(Some(evidence));
        }
        let config = self.config().clone();
        let evidence_id = config.id_generator.new_uuid();
        let byte_length = u64::try_from(bytes.len())
            .map_err(|_| super::invalid("observation eligibility object is too large"))?;
        let prepared = self.prepare_object(PrepareObjectRequest {
            object_hash,
            byte_length,
            media_type: "application/json".to_owned(),
            owner_kind: "evidence".to_owned(),
            owner_id: evidence_id.to_string(),
        })?;
        let published = (|| {
            self.write_prepared_object_bytes(&prepared, &bytes)?;
            // Preparation can advance the source clock. Observe the inputs again on a reader.
            let Some(verified) = read_assignment(self, invocation)? else {
                return Ok(false);
            };
            if initial.pins != verified.pins
                || initial.authority != verified.authority
                || initial.epoch != verified.epoch
                || initial.effects != verified.effects
            {
                return Ok(false);
            }
            let request = PublishObjectReferenceRequest {
                pin_id: prepared.pin_id.clone(),
                object_hash: prepared.object_hash,
                object_generation: prepared.object_generation,
                owner_kind: "evidence".to_owned(),
                owner_id: evidence_id.to_string(),
                source_field: "object_hash".to_owned(),
            };
            let handle = prepared.clone();
            self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                verified.publish(
                    tx,
                    &config,
                    now,
                    (&handle, &request),
                    (invocation, evidence_id),
                )
            })
        })();
        match published {
            Ok(true) => {}
            Ok(false) => {
                self.release_pin(&prepared.pin_id)?;
                return Ok(None);
            }
            Err(error) => {
                if let Err(release_error) = self.release_pin(&prepared.pin_id) {
                    tracing::warn!(%release_error, "could not release eligibility preparation");
                }
                return Err(error);
            }
        }

        let snapshot = self.execution_admission_snapshot(self.global_execution_pool_id()?)?;
        Ok(snapshot
            .queued
            .iter()
            .find(|entry| entry.unit == AdmissionUnit::Invocation(invocation))
            .and_then(|entry| entry.eligibility_evidence)
            .filter(|current| *current == evidence_id))
    }
}

fn assignment_pins(
    conn: &Connection,
    daemon: &DaemonStateRow,
    invocation: InvocationId,
) -> Result<Option<AssignmentPins>, StoreError> {
    Ok(conn
        .query_row(
            "SELECT i.revision,i.queued_at_ms,a.project_id,b.bundle_hash,
                    b.requested_model_profile_version_id,p.config_digest,b.allowed_model_policy_hash,c.actor_id,
                    w.run_id,w.mission_id,w.workflow_version_id,wv.content_hash,w.effective_bundle_hash,
                    ma.assignment_id,b.role_version_id,t.contract_version_id
               FROM invocations i
               JOIN tasks t ON t.task_id=i.task_id AND t.run_id=i.run_id AND t.step_id=i.step_id AND t.state='queued'
               JOIN step_instances s ON s.step_id=i.step_id AND s.run_id=i.run_id AND s.state='queued'
               JOIN workflow_runs w ON w.run_id=i.run_id AND w.mission_id=t.mission_id AND w.state='running'
               JOIN workflow_versions wv ON wv.workflow_version_id=w.workflow_version_id
               JOIN missions m ON m.mission_id=t.mission_id AND m.owner_kind='user'
                              AND m.state IN ('ready','active')
               JOIN agents a ON a.agent_id=i.agent_id AND a.project_id=m.project_id
               JOIN effective_bundles b ON b.bundle_hash=i.effective_bundle_hash AND b.content_object_hash=b.bundle_hash
                                       AND b.scope_id=t.scope_id AND b.scope_revision=t.scope_revision
                                       AND b.workflow_version_id=w.workflow_version_id
               JOIN provider_profiles p ON p.profile_version_ref=b.requested_model_profile_version_id
               JOIN object_references pr ON pr.owner_kind='invocation' AND pr.owner_id=i.invocation_id
                      AND pr.source_field='requested_model_profile_version_id' AND pr.object_hash=p.config_digest
                      AND pr.state='live'
               JOIN object_references br ON br.owner_kind='invocation' AND br.owner_id=i.invocation_id
                      AND br.source_field='effective_bundle_hash' AND br.object_hash=b.bundle_hash AND br.state='live'
               JOIN object_references published ON published.owner_kind='effective_bundle'
                      AND published.owner_id=b.bundle_hash AND published.source_field='content_object_hash'
                      AND published.object_hash=b.content_object_hash AND published.state='live'
               JOIN object_records bundle_object ON bundle_object.object_hash=published.object_hash
                      AND bundle_object.state='live'
               JOIN events q ON q.aggregate_id=i.invocation_id AND q.aggregate_type='invocation'
                      AND q.aggregate_revision=i.revision AND q.event_type='InvocationQueued'
                      AND q.payload_state='full' AND q.stream_id=?2 AND q.project_id=a.project_id
                      AND json_extract(q.payload_json,'$.effective_bundle_hash')=b.bundle_hash
               JOIN mission_assignments ma ON ma.assignment_id=json_extract(q.payload_json,'$.assignment_id')
                      AND ma.assignment_epoch=json_extract(q.payload_json,'$.assignment_epoch')
                      AND ma.revision=json_extract(q.payload_json,'$.assignment_revision')
                      AND ma.mission_id=m.mission_id AND ma.agent_id=a.agent_id AND ma.state='active'
                      AND ma.role_version_id=b.role_version_id AND ma.scope_id=t.scope_id
                      AND ma.scope_revision=t.scope_revision
               JOIN command_receipts c ON c.receipt_id=q.causation_receipt_id AND c.aggregate_id=t.task_id
                      AND c.command_type='AssignTask' AND c.state IN ('accepted','completed')
                      AND c.authority_generation=?3
               JOIN principals owner ON owner.principal_id=m.owner_user_id AND owner.actor_id=c.actor_id
                      AND owner.principal_kind='user' AND owner.state='active'
              WHERE i.invocation_id=?1 AND i.state='queued' AND i.wait_reason IS NULL
                    AND i.admission_class='work' AND i.queued_at_ms IS NOT NULL",
            params![
                invocation.to_string(),
                daemon.stream_id.to_string(),
                daemon.authority_generation.to_string(),
            ],
            |row| {
                Ok(AssignmentPins {
                    unit_revision: row.get(0)?,
                    queued_at_ms: row.get(1)?,
                    project_id: row.get(2)?,
                    bundle_hash: row.get(3)?,
                    profile_version_ref: row.get(4)?,
                    profile_digest: row.get(5)?,
                    policy_hash: row.get(6)?,
                    actor_id: row.get(7)?,
                    effects: EffectTarget {
                        run_id: row.get(8)?,
                        mission_id: row.get(9)?,
                        workflow_version_id: row.get(10)?,
                        definition_hash: row.get(11)?,
                        plan_hash: row.get(12)?,
                        assignment_id: row.get(13)?,
                        role_version_id: row.get(14)?,
                        contract_version_id: row.get(15)?,
                    },
                })
            },
        )
        .optional()?)
}

pub(super) fn assignment_references_are_live(
    conn: &Connection,
    daemon: &DaemonStateRow,
    invocation: InvocationId,
) -> Result<bool, StoreError> {
    let Some(pins) = assignment_pins(conn, daemon, invocation)? else {
        return Ok(false);
    };
    let project = pins.project_id.parse()?;
    match configured_profile(conn, daemon, &pins.profile_version_ref, project) {
        Ok(profile) => Ok(profile.configuration_digest.as_prefixed_str() == pins.profile_digest),
        Err(StoreError::EvidenceUnavailable(_)) => Ok(false),
        Err(error) => Err(error),
    }
}

pub(super) fn is_task_assignment(
    conn: &Connection,
    invocation: InvocationId,
) -> Result<bool, StoreError> {
    // AssignTask records this link before any evidence is observed.
    Ok(conn.query_row(
        "SELECT task_id IS NOT NULL FROM invocations WHERE invocation_id=?1",
        [invocation.to_string()],
        |row| row.get(0),
    )?)
}

fn read_assignment(
    store: &UnleashStore,
    invocation: InvocationId,
) -> Result<Option<VerifiedAssignment>, StoreError> {
    let config = store.config();
    store.read_snapshot(|conn, _| {
        let daemon = read_daemon_state_conn(conn)?;
        if daemon.mode != DaemonMode::Ready || config.clock_uncertain.load(Ordering::Acquire) {
            return Ok(None);
        }
        let observed_at = config.clock.now_ms();
        let Some(pins) = assignment_pins(conn, &daemon, invocation)? else {
            return Ok(None);
        };
        let project = pins.project_id.parse()?;
        let Some(bundle) = inventory_document(conn, config, pins.bundle_hash.parse()?)? else {
            return Ok(None);
        };
        let Some(effective) = bundle.get("effective_model_policy") else {
            return Ok(None);
        };
        let Some(raw_limits) = bundle.get("limits") else {
            return Ok(None);
        };
        let limits: ModelPolicyLimits = serde_json::from_value(raw_limits.clone())?;
        if limits.max_llm_calls != 0
            || limits.max_output_tokens != 0
            || limits.max_cost_microusd != 0
            || limits.max_duration_seconds == 0
            || bundle.get("role_model_policy").is_none()
            || bundle.get("role_model_policy") != effective.get("role_model_policy")
            || effective.get("limits") != Some(raw_limits)
            || !effective
                .get("fallback_profiles")
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty)
            || canonical_sha256(effective)?.as_prefixed_str() != pins.policy_hash
            || bundle
                .get("allowed_model_policy_hash")
                .and_then(Value::as_str)
                != Some(pins.policy_hash.as_str())
            || bundle
                .get("requested_model_profile_version_id")
                .and_then(Value::as_str)
                != Some(pins.profile_version_ref.as_str())
            || bundle
                .get("requested_model_profile_digest")
                .and_then(Value::as_str)
                != Some(pins.profile_digest.as_str())
            || !QueuedRolePolicies::default().retained_bundle_is_active(
                conn,
                &bundle,
                Some(project),
            )?
        {
            return Ok(None);
        }
        let Some(raw_profile) = effective.get("preferred_profile_ref") else {
            return Ok(None);
        };
        let profile = serde_json::from_value(raw_profile.clone())?;
        let profile_digest = pins.profile_digest.parse()?;
        if !retained_profile_is_local(conn, &daemon, project, &pins, &profile)?
            || available_artifact(read_verified_evidence_bytes_bounded(
                conn,
                config,
                profile_digest,
                MAX_EFFECT_DOCUMENT_BYTES,
            ))?
            .is_none()
        {
            return Ok(None);
        }
        let effects = pins
            .effects
            .documents(conn, config, &pins.project_id, &bundle)?
            .map(|documents| documents.hashes);
        let window_ms = integer(limits.max_duration_seconds.min(MAX_OBSERVATION_SECONDS))? * 1000;
        Ok(Some(VerifiedAssignment {
            pins,
            bundle,
            profile,
            effects,
            project,
            authority: daemon.authority_generation,
            epoch: daemon.daemon_epoch,
            source_revision: revision(conn)?,
            observed_at,
            valid_until: TimestampMs::new(observed_at.as_i64().saturating_add(window_ms)),
        }))
    })
}

fn available_artifact<T>(result: Result<T, StoreError>) -> Result<Option<T>, StoreError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(StoreError::EvidenceUnavailable(_) | StoreError::NotFound(_)) => Ok(None),
        Err(StoreError::Io(error)) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn inventory_document(
    conn: &Connection,
    config: &StoreConfig,
    digest: Sha256Digest,
) -> Result<Option<Value>, StoreError> {
    let bytes = available_artifact(read_verified_evidence_bytes_bounded(
        conn,
        config,
        digest,
        MAX_EFFECT_DOCUMENT_BYTES,
    ))?;
    Ok(bytes.and_then(|bytes| from_json_str_strict(std::str::from_utf8(&bytes).ok()?).ok()))
}

impl EffectTarget {
    fn documents(
        &self,
        conn: &Connection,
        config: &StoreConfig,
        project: &str,
        bundle: &Value,
    ) -> Result<Option<RetainedEffectDocuments>, StoreError> {
        if bundle.get("role_version_id").and_then(Value::as_str)
            != Some(self.role_version_id.as_str())
            || bundle.get("contract_version_ids") != Some(&json!([self.contract_version_id]))
        {
            return Ok(None);
        }
        let (Ok(plan_hash), Ok(run), Ok(definition_hash)) = (
            self.plan_hash.parse(),
            self.run_id.parse(),
            self.definition_hash.parse(),
        ) else {
            return Ok(None);
        };
        let plan = match load_run_manifest_bounded(
            conn,
            config,
            &RunManifestTarget {
                run,
                mission: &self.mission_id,
                version: &self.workflow_version_id,
                definition_hash,
                bundle_hash: plan_hash,
            },
            MAX_EFFECT_DOCUMENT_BYTES,
        ) {
            Err(StoreError::Protocol(_) | StoreError::InvalidArgument { .. }) => None,
            result => available_artifact(result)?,
        };
        let Some(plan) = plan else {
            return Ok(None);
        };
        let registry = plan.registry_versions();
        let role_pin = RegistryLookup::Version(&self.role_version_id);
        let Some((role, role_document)) =
            registry_document((conn, config), &registry, ("role", project), role_pin)?
        else {
            return Ok(None);
        };
        if !role_is_local_and_closed(&role_document, &role, project)
            || !self.retains_role(conn, role.digest)?
        {
            return Ok(None);
        }
        let Some((primary, contract)) = role_references(&role_document, bundle, project) else {
            return Ok(None);
        };
        let Some((skill, skill_document)) = registry_document(
            (conn, config),
            &registry,
            ("skill", project),
            RegistryLookup::Reference(&primary),
        )?
        else {
            return Ok(None);
        };
        let Some((profile, profile_document)) = registry_document(
            (conn, config),
            &registry,
            ("contract", project),
            RegistryLookup::Version(&self.contract_version_id),
        )?
        else {
            return Ok(None);
        };
        if profile.entry_id != contract.id
            || profile.version != i64::from(contract.version)
            || !skill_and_contract_are_local(
                &skill_document,
                &skill,
                (&profile_document, &contract),
                project,
            )?
        {
            return Ok(None);
        }
        Ok(Some(RetainedEffectDocuments {
            hashes: EffectDocuments {
                run_plan: plan_hash,
                role: role.digest,
                skill: skill.digest,
                contract: profile.digest,
            },
            role_version: role.id,
            skill_version: skill.id,
            contract_version: profile.id,
        }))
    }

    fn retains_documents(
        &self,
        conn: &Connection,
        project: &str,
        documents: &RetainedEffectDocuments,
    ) -> Result<bool, StoreError> {
        let hashes = &documents.hashes;
        if available_artifact(require_run_manifest(conn, &self.run_id, hashes.run_plan))?.is_none()
            || !self.retains_role(conn, hashes.role)?
        {
            return Ok(false);
        }
        for (kind, version, hash) in [
            ("role", &documents.role_version, hashes.role),
            ("skill", &documents.skill_version, hashes.skill),
            ("contract", &documents.contract_version, hashes.contract),
        ] {
            if registry_pin(conn, (kind, project), RegistryLookup::Version(version))?
                .is_none_or(|pin| pin.digest != hash)
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn retains_role(&self, conn: &Connection, digest: Sha256Digest) -> Result<bool, StoreError> {
        Ok(conn.query_row(
            "SELECT COUNT(*)=1 AND MAX(object_hash)=?2 FROM object_references
              WHERE owner_kind='mission_assignment' AND owner_id=?1
                AND source_field='role_version_id' AND state='live'",
            params![self.assignment_id, digest.to_string()],
            |row| row.get(0),
        )?)
    }
}

struct RegistryPin {
    id: String,
    entry_id: String,
    version: i64,
    digest: Sha256Digest,
}

#[derive(Clone, Copy)]
enum RegistryLookup<'a> {
    Version(&'a str),
    Reference(&'a VersionRef),
}

fn registry_document(
    (conn, config): (&Connection, &StoreConfig),
    manifest: &BTreeMap<&str, Sha256Digest>,
    (kind, project): (&str, &str),
    lookup: RegistryLookup<'_>,
) -> Result<Option<(RegistryPin, Value)>, StoreError> {
    let Some(pin) = registry_pin(conn, (kind, project), lookup)? else {
        return Ok(None);
    };
    if manifest.get(pin.id.as_str()) != Some(&pin.digest) {
        return Ok(None);
    }
    let Some(document) = inventory_document(conn, config, pin.digest)? else {
        return Ok(None);
    };
    Ok(Some((pin, document)))
}

fn registry_pin(
    conn: &Connection,
    (kind, project): (&str, &str),
    lookup: RegistryLookup<'_>,
) -> Result<Option<RegistryPin>, StoreError> {
    let (id, entry, version) = match lookup {
        RegistryLookup::Version(id) => (Some(id), None, None),
        RegistryLookup::Reference(reference) => {
            (None, Some(reference.id.as_str()), Some(reference.version))
        }
    };
    let row: Option<(String, String, i64, String)> = conn
        .query_row(
            "SELECT v.registry_version_id,v.entry_id,v.version,v.content_hash
               FROM registry_versions v
               JOIN registry_entries e USING(entry_kind,scope_kind,scope_owner_key,entry_id)
               JOIN object_records o ON o.object_hash=v.content_hash AND o.state='live'
              WHERE v.entry_kind=?1 AND v.scope_kind='project' AND v.scope_owner_key=?2
                AND v.schema_version=1 AND v.publication_state IN ('published','deprecated')
                AND e.state='active'
                AND (?3 IS NULL OR v.registry_version_id=?3)
                AND (?4 IS NULL OR (v.entry_id=?4 AND v.version=?5))
                AND (SELECT COUNT(*)=1 AND MAX(r.object_hash)=v.content_hash
                       FROM object_references r WHERE r.owner_kind='registry_version'
                        AND r.owner_id=v.registry_version_id AND r.source_field='content_hash'
                        AND r.state='live')",
            params![kind, project, id, entry, version],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((id, entry_id, version, digest)) = row else {
        return Ok(None);
    };
    let Ok(digest) = digest.parse() else {
        return Ok(None);
    };
    Ok(Some(RegistryPin {
        id,
        entry_id,
        version,
        digest,
    }))
}

fn project_reference(document: &Value, project: &str) -> Option<VersionRef> {
    let reference: VersionRef = serde_json::from_value(document.clone()).ok()?;
    let scope = reference.scope.as_ref()?;
    (scope.kind == "project" && scope.owner_id.as_deref() == Some(project)).then_some(reference)
}

fn role_references(
    role: &Value,
    bundle: &Value,
    project: &str,
) -> Option<(VersionRef, VersionRef)> {
    let entry_skill = role.get("entry_skill")?;
    let [only_skill] = array_field(role, "skills")? else {
        return None;
    };
    let [contract] = array_field(role, "contracts")? else {
        return None;
    };
    let primary = project_reference(entry_skill, project)?;
    let contract = project_reference(contract, project)?;
    let skill_ref = json!({
        "skill_id": primary.id,
        "skill_version": primary.version,
        "skill_scope": primary.scope,
    });
    (only_skill == entry_skill
        && bundle.pointer("/model_selection_binding/skill_ref") == Some(&skill_ref))
    .then_some((primary, contract))
}

fn array_field<'a>(document: &'a Value, field: &str) -> Option<&'a [Value]> {
    document.get(field)?.as_array().map(Vec::as_slice)
}

fn only_fields(document: &Value, fields: &[&str]) -> bool {
    document
        .as_object()
        .is_some_and(|object| object.keys().all(|key| fields.contains(&key.as_str())))
}

// Only this closed local role and schema-validation contract have an established
// empty inventory. Additional skills, capabilities, grants or validators need
// their own effect classification and budget plan.
fn role_is_local_and_closed(role: &Value, pin: &RegistryPin, project: &str) -> bool {
    only_fields(
        role,
        &[
            "schema_version",
            "role_id",
            "version",
            "name",
            "scope",
            "level",
            "objective",
            "responsibilities",
            "entry_skill",
            "skills",
            "contracts",
            "model_policy",
            "requested_capabilities",
            "permission_constraints",
            "scope_policy",
            "context_policy",
            "provenance",
        ],
    ) && role.get("schema_version").and_then(Value::as_str) == Some("unleash.role.v1")
        && role.get("role_id").and_then(Value::as_str) == Some(pin.entry_id.as_str())
        && role.get("version").and_then(Value::as_i64) == Some(pin.version)
        && role.get("scope") == Some(&json!({"kind":"project","owner_id":project}))
        && role.get("level").and_then(Value::as_str) == Some("N")
        && matches!(array_field(role, "requested_capabilities"), Some([]))
        && role.get("permission_constraints")
            == Some(&json!({
                "max_scope_kind": "project", "allow_cross_repository": false, "allow_delegation": false,
            }))
        && role.get("scope_policy")
            == Some(&json!({
                "assignment_required": true, "paths_mode": "explicit", "worktree_required": false,
            }))
}

fn skill_and_contract_are_local(
    skill: &Value,
    pin: &RegistryPin,
    (profile, reference): (&Value, &VersionRef),
    project: &str,
) -> Result<bool, StoreError> {
    let entry = match EntrySkillContract::parse(skill) {
        Ok(entry) => entry,
        Err(StoreError::InvalidArgument { .. }) => return Ok(false),
        Err(error) => return Err(error),
    };
    if skill.get("skill_id").and_then(Value::as_str) != Some(pin.entry_id.as_str())
        || skill.get("version").and_then(Value::as_i64) != Some(pin.version)
        || skill.get("scope") != Some(&json!({"kind":"project","owner_id":project}))
        || !matches!(array_field(skill, "requested_capabilities"), Some([]))
        || !matches!(array_field(skill, "tools"), Some([]))
        || !matches!(array_field(skill, "resources"), Some([]))
        || skill.get("acl") != Some(&json!({"read_scopes":["project"],"requested_grants":[]}))
        || skill.get("evaluation_policy")
            != Some(&json!({"required_checks":["schema"],"judge_policy":"none"}))
        || entry.contract_id != reference.id
        || entry.version != i64::from(reference.version)
    {
        return Ok(false);
    }
    let Some([rule]) = skill
        .get("contract")
        .and_then(|contract| array_field(contract, "rules"))
    else {
        return Ok(false);
    };
    let Some(rule_id) = rule
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    else {
        return Ok(false);
    };
    let (Some(input), Some(output)) = (skill.get("input_schema"), skill.get("output_schema"))
    else {
        return Ok(false);
    };
    if !local_schema_rule(rule) || !input.is_object() || !output.is_object() {
        return Ok(false);
    }
    Ok(*profile
        == json!({
            "schema_version": "unleash.contract-profile.v1",
            "profile_id": reference.id,
            "version": reference.version,
            "canonicalization": "RFC8785",
            "allowed_extension_validators": [],
            "input_schema_sha256": canonical_sha256(input)?.hex(),
            "output_schema_sha256": canonical_sha256(output)?.hex(),
            "required_rules": [{"id": rule_id, "sha256": canonical_sha256(rule)?.hex()}],
            "execution_versions": {
                "compiler": {"id":"workflow-compiler","version":1},
                "evaluator": {"id":"contract-evaluator","version":1},
                "validator_catalog": {"id":"validator-catalog","version":1},
            }
        }))
}

fn local_schema_rule(rule: &Value) -> bool {
    let Some(parameters) = rule.get("parameters") else {
        return false;
    };
    only_fields(
        rule,
        &[
            "id",
            "validator",
            "phase",
            "severity",
            "on_unknown",
            "parameters",
        ],
    ) && rule.get("validator").and_then(Value::as_str) == Some("json_schema")
        && matches!(
            rule.get("phase").and_then(Value::as_str),
            Some("input" | "pre_action" | "post_action" | "completion")
        )
        && matches!(
            rule.get("severity").and_then(Value::as_str),
            Some("required" | "informational")
        )
        && matches!(
            rule.get("on_unknown").and_then(Value::as_str),
            Some("block" | "fail")
        )
        && matches!(
            parameters.get("target").and_then(Value::as_str),
            Some("input" | "output")
        )
        && only_fields(parameters, &["target"])
}

impl AssignmentPins {
    fn observation(
        &self,
        (authority, epoch): (AuthorityGeneration, DaemonEpoch),
        invocation: InvocationId,
        effects: Option<&EffectDocuments>,
    ) -> Value {
        let mut document = Map::from_iter([
            ("schema_version".to_owned(), json!(1)),
            ("invocation_id".to_owned(), json!(invocation)),
            ("effective_bundle_hash".to_owned(), json!(self.bundle_hash)),
            (
                "requested_model_profile_version_id".to_owned(),
                json!(self.profile_version_ref),
            ),
            (
                "requested_model_profile_digest".to_owned(),
                json!(self.profile_digest),
            ),
            (
                "allowed_model_policy_hash".to_owned(),
                json!(self.policy_hash),
            ),
        ]);
        if let Some(effects) = effects {
            document.extend([
                ("unit_revision".to_owned(), json!(self.unit_revision)),
                ("project_id".to_owned(), json!(self.project_id)),
                ("authority_generation".to_owned(), json!(authority)),
                ("daemon_epoch".to_owned(), json!(epoch)),
                ("effect_documents".to_owned(), json!(effects)),
                ("billable_effects".to_owned(), json!([])),
            ]);
        }
        Value::Object(document)
    }
}

pub(super) fn unavailable_inventory() -> StoreError {
    StoreError::EvidenceUnavailable(
        "no verified billable effect inventory for this assignment".to_owned(),
    )
}

fn retained_observation_digest(
    conn: &Connection,
    evidence: Uuid,
    binding: &str,
) -> Result<Option<Sha256Digest>, StoreError> {
    let proof: Option<String> = conn
        .query_row(
            "SELECT e.object_hash FROM evidence e
               JOIN principals p ON p.principal_id=e.producer_id AND p.state='active'
                    AND p.principal_kind IN ('service','system')
               JOIN object_records o ON o.object_hash=e.object_hash AND o.state='live'
               JOIN object_references r ON r.object_hash=e.object_hash AND r.owner_kind='evidence'
                    AND r.owner_id=e.evidence_id AND r.source_field='object_hash' AND r.state='live'
              WHERE e.evidence_id=?1 AND e.producer_id=?2 AND e.snapshot_ref=?3
                AND e.kind='observation' AND e.schema_version=1 AND e.availability='available'",
            params![
                evidence.to_string(),
                INVOCATION_ELIGIBILITY_OBSERVER_PRINCIPAL,
                binding,
            ],
            |row| row.get(0),
        )
        .optional()?;
    Ok(proof.and_then(|hash| hash.parse().ok()))
}

struct PreparedInventory {
    evidence: Uuid,
    digest: Sha256Digest,
    target: EffectTarget,
    project: String,
    documents: RetainedEffectDocuments,
}

/// Inventory declarations read from the retained observations of a scheduling turn.
pub(crate) struct ScheduledAssignmentInventories {
    authority_generation: AuthorityGeneration,
    daemon_epoch: DaemonEpoch,
    pub(super) public_source: Revision,
    public_observations: Revision,
    prepared_at: TimestampMs,
    observations: BTreeMap<InvocationId, Option<PreparedInventory>>,
}

fn require_public_revisions(
    conn: &Connection,
    source: Revision,
    observations: Revision,
) -> Result<(), StoreError> {
    let current = revision(conn)?;
    if current != source || observation_revision(conn)? != observations {
        return Err(StoreError::RevisionConflict {
            current_revision: current,
            expected_revision: source,
            command_id: None,
        });
    }
    Ok(())
}

impl ScheduledAssignmentInventories {
    /// Read and verify the retained observations and their current effect documents.
    pub(crate) fn prepare(
        conn: &Connection,
        config: &StoreConfig,
        expected: AdmissionSnapshotToken,
    ) -> Result<Self, StoreError> {
        let daemon = read_daemon_state_conn(conn)?;
        check_lineage(
            &daemon,
            expected.authority_generation,
            expected.daemon_epoch,
        )?;
        require_public_revisions(conn, expected.inputs, expected.observations)?;
        Self::read_observations(
            conn,
            config,
            &daemon,
            expected.inputs,
            expected.observations,
        )
    }

    /// Capture the public inputs and their assignment observations in the same reader transaction.
    pub(crate) fn prepare_current(
        conn: &Connection,
        config: &StoreConfig,
    ) -> Result<Self, StoreError> {
        let daemon = read_daemon_state_conn(conn)?;
        check_lineage(&daemon, daemon.authority_generation, daemon.daemon_epoch)?;
        let source = revision(conn)?;
        let observations = observation_revision(conn)?;
        Self::read_observations(conn, config, &daemon, source, observations)
    }

    fn read_observations(
        conn: &Connection,
        config: &StoreConfig,
        daemon: &DaemonStateRow,
        source: Revision,
        public_observations: Revision,
    ) -> Result<Self, StoreError> {
        let now = config.clock.now_ms();
        let mut statement = conn.prepare(
            "SELECT invocation_id,revision FROM invocations
             WHERE task_id IS NOT NULL AND state='queued' AND wait_reason IS NULL",
        )?;
        let mut rows = statement.query([])?;
        let mut inventories = BTreeMap::new();
        while let Some(row) = rows.next()? {
            let invocation: InvocationId = row.get::<_, String>(0)?.parse()?;
            let unit = AdmissionUnit::Invocation(invocation);
            let unit_revision = Revision::new(unsigned(row.get(1)?)?);
            let binding = eligibility_binding(unit, unit_revision, daemon, source);
            let Some(current) = current_eligibility(conn, &binding, now)? else {
                continue;
            };
            let inventory = match retained_observation_digest(conn, current.evidence, &binding)? {
                Some(hash) => {
                    observed_inventory(conn, config, daemon, invocation, current.evidence, hash)?
                }
                None => None,
            };
            inventories.insert(invocation, inventory);
        }
        Ok(Self {
            authority_generation: daemon.authority_generation,
            daemon_epoch: daemon.daemon_epoch,
            public_source: source,
            public_observations,
            prepared_at: now,
            observations: inventories,
        })
    }

    /// Check the public queue before presenting a probe advances its input and observation clocks.
    pub(crate) fn require_public_inputs(
        &self,
        tx: &Transaction<'_>,
        daemon: &DaemonStateRow,
        now: TimestampMs,
    ) -> Result<(), StoreError> {
        check_lineage(daemon, self.authority_generation, self.daemon_epoch)?;
        require_public_revisions(tx, self.public_source, self.public_observations)?;
        self.require_prepared_time(now)
    }

    fn require_prepared_time(&self, now: TimestampMs) -> Result<(), StoreError> {
        if now < self.prepared_at {
            return Err(super::invalid(
                "horloge admission antérieure à la préparation",
            ));
        }
        Ok(())
    }

    /// Filter the policy and fairness view together after the raw token matches.
    /// References may retire independently of that token, so recheck their exact
    /// binding in `SQLite` without reopening every observation under the writer.
    pub(super) fn apply(
        &self,
        tx: &Transaction<'_>,
        daemon: &DaemonStateRow,
        now: TimestampMs,
        snapshot: &mut ExecutionAdmissionSnapshot,
    ) -> Result<bool, StoreError> {
        self.require_prepared_time(now)?;
        let mut excluded = false;
        for candidate in &mut snapshot.queued {
            let (AdmissionUnit::Invocation(invocation), Some(evidence)) =
                (candidate.unit, candidate.eligibility_evidence)
            else {
                continue;
            };
            // The raw token covers task membership and observation publication.
            // With a nondecreasing clock, an absent observation cannot revive.
            let Some(prepared) = self.observations.get(&invocation) else {
                continue;
            };
            if let Some(inventory) = prepared
                && inventory.evidence == evidence
                && retained_observation_digest(
                    tx,
                    evidence,
                    &eligibility_binding(
                        candidate.unit,
                        candidate.revision,
                        daemon,
                        self.public_source,
                    ),
                )? == Some(inventory.digest)
                && inventory.target.retains_documents(
                    tx,
                    &inventory.project,
                    &inventory.documents,
                )?
            {
                continue;
            }
            candidate.eligibility_evidence = None;
            candidate.eligibility_valid_until = None;
            candidate.urgency = AdmissionUrgency::Ordinary;
            excluded = true;
        }
        Ok(excluded
            && !snapshot.queued.iter().any(|candidate| {
                candidate.eligibility_evidence.is_some() && candidate.queued_at.is_some()
            }))
    }
}

fn observed_inventory(
    conn: &Connection,
    config: &StoreConfig,
    daemon: &DaemonStateRow,
    invocation: InvocationId,
    evidence: Uuid,
    digest: Sha256Digest,
) -> Result<Option<PreparedInventory>, StoreError> {
    let Some(document) = inventory_document(conn, config, digest)? else {
        return Ok(None);
    };
    let Some(effects) = document
        .get("effect_documents")
        .and_then(|value| EffectDocuments::deserialize(value).ok())
    else {
        return Ok(None);
    };
    let Some(pins) = assignment_pins(conn, daemon, invocation)? else {
        return Ok(None);
    };
    let expected = pins.observation(
        (daemon.authority_generation, daemon.daemon_epoch),
        invocation,
        Some(&effects),
    );
    if document != expected {
        return Ok(None);
    }
    let Some(bundle) = inventory_document(conn, config, pins.bundle_hash.parse()?)? else {
        return Ok(None);
    };
    let Some(documents) = pins
        .effects
        .documents(conn, config, &pins.project_id, &bundle)?
    else {
        return Ok(None);
    };
    Ok((documents.hashes == effects).then_some(PreparedInventory {
        evidence,
        digest,
        target: pins.effects,
        project: pins.project_id,
        documents,
    }))
}

pub(super) fn require_budget_evidence(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    daemon: &DaemonStateRow,
    candidate: &AdmissionCandidate,
    source: Revision,
    (invocation, evidence): (InvocationId, Uuid),
    budgets: &[BudgetReservationRequest],
) -> Result<(), StoreError> {
    let binding = eligibility_binding(candidate.unit, candidate.revision, daemon, source);
    let digest =
        retained_observation_digest(tx, evidence, &binding)?.ok_or_else(unavailable_inventory)?;
    let observation = inventory_document(tx, config, digest)?.ok_or_else(unavailable_inventory)?;
    if !matches!(array_field(&observation, "billable_effects"), Some([])) || !budgets.is_empty() {
        return Err(unavailable_inventory());
    }
    let pins = assignment_pins(tx, daemon, invocation)?.ok_or_else(unavailable_inventory)?;
    if pins.unit_revision != integer(candidate.revision.as_u64())?
        || candidate
            .project_id
            .map(|project| project.to_string())
            .as_ref()
            != Some(&pins.project_id)
    {
        return Err(unavailable_inventory());
    }
    let bundle = inventory_document(tx, config, pins.bundle_hash.parse()?)?
        .ok_or_else(unavailable_inventory)?;
    let effects = pins
        .effects
        .documents(tx, config, &pins.project_id, &bundle)?
        .ok_or_else(unavailable_inventory)?;
    let expected = pins.observation(
        (daemon.authority_generation, daemon.daemon_epoch),
        invocation,
        Some(&effects.hashes),
    );
    if observation != expected {
        return Err(unavailable_inventory());
    }
    Ok(())
}

fn retained_profile_is_local(
    conn: &Connection,
    daemon: &DaemonStateRow,
    project: ProjectId,
    pins: &AssignmentPins,
    preferred: &PreferredProfileRef,
) -> Result<bool, StoreError> {
    let profile = match require_profile(conn, daemon.authority_generation, Some(project), preferred)
    {
        Ok(profile) => profile,
        Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ModelConfigurationConflict),
            ..
        }) => return Ok(false),
        Err(error) => return Err(error),
    };
    let payload = &profile.configuration.payload;
    Ok(profile.profile_version_ref == pins.profile_version_ref
        && profile.configuration_digest.as_prefixed_str() == pins.profile_digest
        && payload.locality() == DataLocality::LocalOnly
        && matches!(payload.pricing(), ProviderPricing::NoneLocal)
        && matches!(payload.auth(), ProviderAuthentication::None))
}

impl VerifiedAssignment {
    fn current_observation(
        &self,
        conn: &Connection,
        config: &StoreConfig,
        invocation: InvocationId,
        digest: Sha256Digest,
    ) -> Result<Option<Uuid>, StoreError> {
        let daemon = read_daemon_state_conn(conn)?;
        let now = config.clock.now_ms();
        if daemon.authority_generation != self.authority
            || daemon.daemon_epoch != self.epoch
            || revision(conn)? != self.source_revision
            || now < self.observed_at
            || now >= self.valid_until
        {
            return Ok(None);
        }
        let binding = eligibility_binding(
            AdmissionUnit::Invocation(invocation),
            Revision::new(unsigned(self.pins.unit_revision)?),
            &daemon,
            self.source_revision,
        );
        let Some(current) = current_eligibility(conn, &binding, now)? else {
            return Ok(None);
        };
        let retained = retained_observation_digest(conn, current.evidence, &binding)?;
        if retained != Some(digest) || inventory_document(conn, config, digest)?.is_none() {
            return Ok(None);
        }
        Ok(Some(current.evidence))
    }

    fn publish(
        &self,
        tx: &Transaction<'_>,
        config: &StoreConfig,
        now: TimestampMs,
        (handle, request): (&PreparedObjectHandle, &PublishObjectReferenceRequest),
        (invocation, evidence_id): (InvocationId, Uuid),
    ) -> Result<bool, StoreError> {
        let daemon = read_daemon_state_tx(tx)?;
        if daemon.mode != DaemonMode::Ready
            || config.clock_uncertain.load(Ordering::Acquire)
            || now < self.observed_at
            || now >= self.valid_until
            || daemon.authority_generation != self.authority
            || daemon.daemon_epoch != self.epoch
            || assignment_pins(tx, &daemon, invocation)?.as_ref() != Some(&self.pins)
            || !self.may_observe(tx, &daemon, invocation, now)?
        {
            return Ok(false);
        }
        let current_revision = revision(tx)?;
        if current_revision != self.source_revision {
            return Err(StoreError::RevisionConflict {
                current_revision,
                expected_revision: self.source_revision,
                command_id: None,
            });
        }
        if let Some(effects) = &self.effects {
            let bundle = inventory_document(tx, config, self.pins.bundle_hash.parse()?)?;
            if bundle.as_ref() != Some(&self.bundle)
                || self
                    .pins
                    .effects
                    .documents(tx, config, &self.pins.project_id, &self.bundle)?
                    .map(|documents| documents.hashes)
                    .as_ref()
                    != Some(effects)
                || available_artifact(read_prepared_evidence_bytes_bounded(
                    tx,
                    config,
                    handle,
                    request,
                    self.authority,
                    MAX_EFFECT_DOCUMENT_BYTES,
                ))?
                .is_none()
            {
                return Ok(false);
            }
        }
        let published_at = config.clock.now_ms();
        if published_at < now
            || published_at >= self.valid_until
            || config.clock_uncertain.load(Ordering::Acquire)
        {
            return Ok(false);
        }
        tx_publish_owned_reference(
            tx,
            config.id_generator.as_ref(),
            published_at,
            request,
            self.authority,
        )?;
        // The same transaction binds the observation to the post-publication clock.
        record_eligibility(
            tx,
            published_at,
            &AdmissionEligibilityObservation {
                evidence_id,
                observer_principal_id: INVOCATION_ELIGIBILITY_OBSERVER_PRINCIPAL.to_owned(),
                object_hash: request.object_hash,
                unit: AdmissionUnit::Invocation(invocation),
                unit_revision: Revision::new(unsigned(self.pins.unit_revision)?),
                source_revision: revision(tx)?,
                authority_generation: self.authority,
                daemon_epoch: self.epoch,
                valid_until: self.valid_until,
                urgency: AdmissionUrgency::Ordinary,
            },
        )?;
        Ok(true)
    }

    fn may_observe(
        &self,
        tx: &Transaction<'_>,
        daemon: &DaemonStateRow,
        invocation: InvocationId,
        now: TimestampMs,
    ) -> Result<bool, StoreError> {
        let project = Some(self.project);
        if !QueuedRolePolicies::default().retained_bundle_is_active(tx, &self.bundle, project)?
            || !retained_profile_is_local(tx, daemon, self.project, &self.pins, &self.profile)?
        {
            return Ok(false);
        }
        let candidate = AdmissionCandidate {
            unit: AdmissionUnit::Invocation(invocation),
            revision: Revision::new(unsigned(self.pins.unit_revision)?),
            project_id: project,
            class: AdmissionClass::Work,
            queued_at: Some(TimestampMs::new(self.pins.queued_at_ms)),
            eligibility_evidence: None,
            eligibility_valid_until: None,
            urgency: AdmissionUrgency::Ordinary,
        };
        match validate_candidate(tx, &candidate, daemon, now) {
            Err(StoreError::InvalidArgument { reason: None, .. }) => return Ok(false),
            result => result?,
        }
        let check_scope = || {
            ensure_subject_not_blocked_tx(tx, SubjectKind::Actor, &self.pins.actor_id, project)?;
            validate_scope_and_subjects(tx, candidate.unit, project)
        };
        match check_scope() {
            Ok(()) => Ok(true),
            Err(StoreError::CapabilityDenied { .. } | StoreError::RecoveryInProgress(_)) => {
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }
}

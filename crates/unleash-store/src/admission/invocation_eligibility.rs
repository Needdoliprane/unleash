// SPDX-License-Identifier: Apache-2.0
//! Observe the durable inputs of an assignment with a zero-call local model policy.

use std::{collections::BTreeMap, io::ErrorKind, sync::atomic::Ordering};

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use unleash_domain::{
    AdmissionClass, AuthorityGeneration, DaemonEpoch, DaemonMode, DataLocality, InvocationId,
    PoolId, ProjectId, Revision, RunId, Sha256Digest, TimestampMs,
    skill::is_supported_skill_format,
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
    validate_candidate, validate_scope_and_subjects, worker::WorkerWorkflowTask,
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
        EntrySkillContract, RegistryScope, RegistryVersion, RunManifestTarget, VersionRef,
        is_workflow_identifier, load_run_manifest_bounded, require_run_manifest,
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
    invocation: InvocationId,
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

struct PublishedAssignment {
    evidence: Uuid,
    source: Revision,
    observations: Revision,
    valid_until: TimestampMs,
}

impl UnleashStore {
    /// Prepare native entry-skill plans from exact, current assignment observations.
    /// Entries without a retained zero-call plan for the supported native skill are absent.
    /// The admission writer still verifies the snapshot and the selected plan.
    ///
    /// # Errors
    /// Returns a typed conflict for changed inputs, [`StoreError::EvidenceUnavailable`]
    /// for an expired snapshot, or a Store read error.
    pub fn native_assignment_admissions(
        &self,
        snapshot: &ExecutionAdmissionSnapshot,
    ) -> Result<BTreeMap<InvocationId, Uuid>, StoreError> {
        let config = self.config();
        self.read_snapshot(|conn, _| {
            let daemon = require_turn_inputs(conn, snapshot.token)?;
            let now = config.clock.now_ms();
            if snapshot
                .token
                .valid_until
                .is_some_and(|deadline| deadline <= now)
            {
                return Err(StoreError::EvidenceUnavailable(
                    "snapshot admission expiré avant la préparation du plan natif".into(),
                ));
            }
            let mut native = BTreeMap::new();
            for candidate in &snapshot.queued {
                let (AdmissionUnit::Invocation(invocation), Some(evidence)) =
                    (candidate.unit, candidate.eligibility_evidence)
                else {
                    continue;
                };
                let binding = eligibility_binding(
                    candidate.unit,
                    candidate.revision,
                    &daemon,
                    snapshot.token.inputs,
                );
                if current_eligibility(conn, &binding, now)?
                    .is_none_or(|current| current.evidence != evidence)
                {
                    continue;
                }
                let Some(digest) = retained_observation_digest(conn, evidence, &binding)? else {
                    continue;
                };
                let Some((_, effects)) =
                    observed_effect_documents(conn, config, &daemon, invocation, digest)?
                else {
                    continue;
                };
                let Some(skill) = inventory_document(conn, config, effects.skill)? else {
                    continue;
                };
                if skill.get("native_executor").is_some() && is_supported_skill_format(&skill) {
                    native.insert(invocation, evidence);
                }
            }
            Ok(native)
        })
    }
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
        // REQ-AGENT-005: an assignment whose inputs did not change keeps its current observation.
        if let Some(evidence) = self.read_snapshot(|conn, _| {
            initial.current_observation(conn, self.config(), invocation, object_hash)
        })? {
            return Ok(Some(evidence));
        }
        let Some(published) = self.publish_assignment_observation(invocation, None)? else {
            return Ok(None);
        };
        let snapshot = self.execution_admission_snapshot(self.global_execution_pool_id()?)?;
        if snapshot.source_revision != published.source {
            return Err(StoreError::RevisionConflict {
                current_revision: snapshot.source_revision,
                expected_revision: published.source,
                command_id: None,
            });
        }
        Ok(snapshot
            .queued
            .iter()
            .find(|entry| entry.unit == AdmissionUnit::Invocation(invocation))
            .and_then(|entry| entry.eligibility_evidence)
            .filter(|current| *current == published.evidence))
    }

    fn publish_assignment_observation(
        &self,
        invocation: InvocationId,
        turn: Option<AdmissionSnapshotToken>,
    ) -> Result<Option<PublishedAssignment>, StoreError> {
        let Some(initial) = read_assignment(self, invocation)? else {
            return Ok(None);
        };
        let bytes = canonicalize_to_vec(&initial.pins.observation(
            (initial.authority, initial.epoch),
            invocation,
            initial.effects.as_ref(),
        ))?;
        let config = self.config().clone();
        let evidence_id = config.id_generator.new_uuid();
        let byte_length = u64::try_from(bytes.len())
            .map_err(|_| super::invalid("observation eligibility object is too large"))?;
        let prepared = self.prepare_object(PrepareObjectRequest {
            object_hash: Sha256Digest::from_bytes(&bytes),
            byte_length,
            media_type: "application/json".to_owned(),
            owner_kind: "evidence".to_owned(),
            owner_id: evidence_id.to_string(),
        })?;
        let published = (|| {
            self.write_prepared_object_bytes(&prepared, &bytes)?;
            // Preparation can advance the source clock. Observe the inputs again on a reader.
            let Some(verified) = read_assignment(self, invocation)? else {
                return Ok(None);
            };
            if initial.pins != verified.pins
                || initial.authority != verified.authority
                || initial.epoch != verified.epoch
                || initial.effects != verified.effects
            {
                return Ok(None);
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
                if let Some(turn) = turn {
                    require_turn_inputs(tx, turn)?;
                    if turn.valid_until.is_some_and(|deadline| now >= deadline) {
                        return Err(super::invalid(
                            "snapshot admission expiré avant observation",
                        ));
                    }
                }
                if !verified.publish(
                    tx,
                    &config,
                    now,
                    (&handle, &request),
                    (invocation, evidence_id),
                )? {
                    return Ok(None);
                }
                Ok(Some(PublishedAssignment {
                    evidence: evidence_id,
                    source: revision(tx)?,
                    observations: observation_revision(tx)?,
                    valid_until: verified.valid_until,
                }))
            })
        })();
        match published {
            Ok(Some(observation)) => Ok(Some(observation)),
            Ok(None) => {
                self.release_pin(&prepared.pin_id)?;
                Ok(None)
            }
            Err(error) => {
                if let Err(release_error) = self.release_pin(&prepared.pin_id) {
                    tracing::warn!(%release_error, "could not release eligibility preparation");
                }
                Err(error)
            }
        }
    }
    /// Reobserve missing assignments once before preparing the election. Only
    /// publications made by this turn may advance its observation precondition.
    pub(crate) fn prepare_scheduled_assignments(
        &self,
        pool: PoolId,
        expected: AdmissionSnapshotToken,
    ) -> Result<(AdmissionSnapshotToken, ScheduledAssignmentInventories), StoreError> {
        let prepare = |token| {
            self.read_snapshot(|conn, _| {
                ScheduledAssignmentInventories::prepare(conn, self.config(), token)
            })
        };
        let inventories = prepare(expected)?;
        let missing: Vec<InvocationId> = inventories.missing().to_vec();
        if missing.is_empty() {
            return Ok((expected, inventories));
        }
        let snapshot = self.execution_admission_snapshot(pool)?;
        let conflict = |current| StoreError::RevisionConflict {
            current_revision: current,
            expected_revision: expected.inputs,
            command_id: None,
        };
        if snapshot.token != expected {
            return Err(conflict(snapshot.source_revision));
        }
        let mut renewed = expected;
        // This list is fixed by the original reader snapshot. Later arrivals
        // and concurrent changes require their own turn.
        for id in missing {
            let Some(published) = self.publish_assignment_observation(id, Some(renewed))? else {
                continue;
            };
            if published.source != expected.inputs {
                return Err(conflict(published.source));
            }
            renewed.observations = published.observations;
            let deadline = published.valid_until;
            let earliest = renewed
                .valid_until
                .map_or(deadline, |old| old.min(deadline));
            renewed.valid_until = Some(earliest);
        }
        if renewed == expected {
            return Ok((expected, inventories));
        }
        let inventories = prepare(renewed)?;
        Ok((renewed, inventories))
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
                        invocation,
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
        let Ok(limits) = serde_json::from_value::<ModelPolicyLimits>(raw_limits.clone()) else {
            return Ok(None);
        };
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
        let Ok(profile) = serde_json::from_value::<PreferredProfileRef>(raw_profile.clone()) else {
            return Ok(None);
        };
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

fn retained_effect_input<T>(result: Result<T, StoreError>) -> Result<Option<T>, StoreError> {
    match result {
        Err(StoreError::Protocol(_) | StoreError::InvalidArgument { .. }) => Ok(None),
        result => available_artifact(result),
    }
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
        let Some(plan) = retained_effect_input(load_run_manifest_bounded(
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
        ))?
        else {
            return Ok(None);
        };
        let registry = plan.registry_versions();
        let role_pin = RegistryLookup::Role(&self.role_version_id);
        let Some((role, role_document)) =
            registry_document((conn, config), &registry, project, role_pin)?
        else {
            return Ok(None);
        };
        if !role_is_local_and_closed(&role_document, &role, project)
            || !self.retains_role(conn, role.publication.content_hash)?
        {
            return Ok(None);
        }
        let Some((primary, contract)) = role_references(&role_document, bundle) else {
            return Ok(None);
        };
        let Some((skill, skill_document)) = registry_document(
            (conn, config),
            &registry,
            project,
            RegistryLookup::Skill(&primary),
        )?
        else {
            return Ok(None);
        };
        let Some((profile, profile_document)) = registry_document(
            (conn, config),
            &registry,
            project,
            RegistryLookup::Contract(&self.contract_version_id, &contract),
        )?
        else {
            return Ok(None);
        };
        if !skill_and_contract_are_local(&skill_document, &skill, &profile_document, &contract)? {
            return Ok(None);
        }
        let supported_slot = if let Some(executor) = skill_document.get("native_executor") {
            *executor == json!({"kind":"json_sha256","version":1})
                && role_document.pointer("/model_policy/required_capabilities") == Some(&json!([]))
                && role_document.pointer("/model_policy/fallback_allowed") == Some(&json!(false))
                && bundle.pointer("/effective_model_policy/required_capabilities")
                    == Some(&json!([]))
                && retained_effect_input(WorkerWorkflowTask::matches_native_effect_slot(
                    (conn, config),
                    self.invocation,
                    (plan_hash, &plan),
                    [&role.publication, &skill.publication, &profile.publication],
                    MAX_EFFECT_DOCUMENT_BYTES,
                ))?
                .unwrap_or(false)
        } else {
            skill.publication.scope.kind == "project" && profile.publication.scope.kind == "project"
        };
        if !supported_slot {
            return Ok(None);
        }
        Ok(Some(RetainedEffectDocuments {
            hashes: EffectDocuments {
                run_plan: plan_hash,
                role: role.publication.content_hash,
                skill: skill.publication.content_hash,
                contract: profile.publication.content_hash,
            },
            role_version: role.publication.id,
            skill_version: skill.publication.id,
            contract_version: profile.publication.id,
        }))
    }

    fn retains_documents(
        &self,
        conn: &Connection,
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
            if registry_version_pin(conn, kind, version)?.is_none_or(|digest| digest != hash) {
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
    entry_id: String,
    version: i64,
    publication: RegistryVersion,
}

#[derive(Clone, Copy)]
enum RegistryLookup<'a> {
    Role(&'a str),
    Skill(&'a VersionRef),
    Contract(&'a str, &'a VersionRef),
}

fn registry_document(
    (conn, config): (&Connection, &StoreConfig),
    manifest: &BTreeMap<&str, Sha256Digest>,
    project: &str,
    lookup: RegistryLookup<'_>,
) -> Result<Option<(RegistryPin, Value)>, StoreError> {
    let (kind, id, reference) = match lookup {
        RegistryLookup::Role(id) => ("role", Some(id), None),
        RegistryLookup::Skill(reference) => ("skill", None, Some(reference)),
        RegistryLookup::Contract(id, reference) => ("contract", Some(id), Some(reference)),
    };
    let project_scope = RegistryScope {
        kind: "project".to_owned(),
        owner_id: Some(project.to_owned()),
    };
    let Some(scope) = reference.map_or(Some(&project_scope), |r| r.scope.as_ref()) else {
        return Ok(None);
    };
    let owner = match (scope.kind.as_str(), scope.owner_id.as_deref()) {
        ("project", Some(owner)) if owner == project => owner,
        ("global", None) => "global",
        _ => return Ok(None),
    };
    let row: Option<(String, String, i64, String)> = conn
        .query_row(
            "SELECT v.registry_version_id,v.entry_id,v.version,v.content_hash
               FROM registry_versions v
               JOIN registry_entries e USING(entry_kind,scope_kind,scope_owner_key,entry_id)
               JOIN object_records o ON o.object_hash=v.content_hash AND o.state='live'
              WHERE v.entry_kind=?1 AND v.scope_kind=?2 AND v.scope_owner_key=?3
                AND v.schema_version=1 AND v.publication_state IN ('published','deprecated')
                AND e.state='active'
                AND (?4 IS NULL OR v.registry_version_id=?4)
                AND (?5 IS NULL OR (v.entry_id=?5 AND v.version=?6))
                AND (SELECT COUNT(*)=1 AND MAX(r.object_hash)=v.content_hash
                       FROM object_references r WHERE r.owner_kind='registry_version'
                        AND r.owner_id=v.registry_version_id AND r.source_field='content_hash'
                        AND r.state='live')",
            params![
                kind,
                scope.kind,
                owner,
                id,
                reference.map(|r| r.id.as_str()),
                reference.map(|r| r.version),
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((id, entry_id, version, digest)) = row else {
        return Ok(None);
    };
    let Ok(digest) = digest.parse() else {
        return Ok(None);
    };
    if manifest.get(id.as_str()) != Some(&digest) {
        return Ok(None);
    }
    let Some(document) = inventory_document(conn, config, digest)? else {
        return Ok(None);
    };
    Ok(Some((
        RegistryPin {
            entry_id,
            version,
            publication: RegistryVersion {
                id,
                content_hash: digest,
                scope: scope.clone(),
            },
        },
        document,
    )))
}

/// Current content hash of one retained registry version, whatever the scope of its entry.
fn registry_version_pin(
    conn: &Connection,
    kind: &str,
    version: &str,
) -> Result<Option<Sha256Digest>, StoreError> {
    let hash: Option<String> = conn
        .query_row(
            "SELECT v.content_hash
               FROM registry_versions v
               JOIN registry_entries e USING(entry_kind,scope_kind,scope_owner_key,entry_id)
               JOIN object_records o ON o.object_hash=v.content_hash AND o.state='live'
              WHERE v.entry_kind=?1 AND v.registry_version_id=?2 AND v.schema_version=1
                AND v.publication_state IN ('published','deprecated') AND e.state='active'
                AND (SELECT COUNT(*)=1 AND MAX(r.object_hash)=v.content_hash
                       FROM object_references r WHERE r.owner_kind='registry_version'
                        AND r.owner_id=v.registry_version_id AND r.source_field='content_hash'
                        AND r.state='live')",
            params![kind, version],
            |row| row.get(0),
        )
        .optional()?;
    Ok(hash.and_then(|hash| hash.parse().ok()))
}

fn role_references(role: &Value, bundle: &Value) -> Option<(VersionRef, VersionRef)> {
    let entry_skill = role.get("entry_skill")?;
    let [only_skill] = array_field(role, "skills")? else {
        return None;
    };
    let [contract] = array_field(role, "contracts")? else {
        return None;
    };
    let primary = VersionRef::deserialize(entry_skill).ok()?;
    let scope = primary.scope.as_ref()?;
    let contract = VersionRef::deserialize(contract).ok()?;
    let skill_ref = json!({
        "skill_id": primary.id,
        "skill_version": primary.version,
        "skill_scope": {"kind": scope.kind, "owner_id": scope.owner_id},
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
    profile: &Value,
    reference: &VersionRef,
) -> Result<bool, StoreError> {
    let executor = skill.get("native_executor");
    let catalogue_version = match (
        skill.get("schema_version").and_then(Value::as_str),
        executor,
    ) {
        (Some("unleash.skill.v1"), None) => 1,
        (Some("unleash.skill.v2"), Some(_)) => 2,
        _ => return Ok(false),
    };
    // REQ-SKILL-005 / REQ-WF-001: a model-driven entry skill is the retained object of the
    // published R7 contract; the embedded schema closes its shape.
    if executor.is_none() {
        let entry = match EntrySkillContract::parse(skill) {
            Ok(entry) => entry,
            Err(StoreError::InvalidArgument { .. }) => return Ok(false),
            Err(error) => return Err(error),
        };
        if entry.contract_id != reference.id || entry.version != i64::from(reference.version) {
            return Ok(false);
        }
    }
    let scope = &pin.publication.scope;
    if !only_fields(
        skill,
        &[
            "schema_version",
            "skill_id",
            "version",
            "name",
            "description",
            "scope",
            "instructions",
            "native_executor",
            "input_schema",
            "output_schema",
            "requested_capabilities",
            "tools",
            "resources",
            "acl",
            "evaluation_policy",
            "contract",
            "provenance",
        ],
    ) || !is_supported_skill_format(skill)
        || skill.get("skill_id").and_then(Value::as_str) != Some(pin.entry_id.as_str())
        || skill.get("version").and_then(Value::as_i64) != Some(pin.version)
        || skill.get("scope") != Some(&json!({"kind":scope.kind,"owner_id":scope.owner_id}))
        || !matches!(array_field(skill, "requested_capabilities"), Some([]))
        || !matches!(array_field(skill, "tools"), Some([]))
        || !matches!(array_field(skill, "resources"), Some([]))
        || skill.get("acl") != Some(&json!({"read_scopes":["project"],"requested_grants":[]}))
        || skill.get("evaluation_policy")
            != Some(&json!({"required_checks":["schema"],"judge_policy":"none"}))
    {
        return Ok(false);
    }
    let Some(contract) = skill.get("contract") else {
        return Ok(false);
    };
    if !only_fields(contract, &["contract_id", "version", "rules"])
        || contract.get("contract_id").and_then(Value::as_str) != Some(reference.id.as_str())
        || contract.get("version").and_then(Value::as_u64) != Some(u64::from(reference.version))
    {
        return Ok(false);
    }
    let (Some(rules), Some(required)) = (
        array_field(contract, "rules"),
        array_field(profile, "required_rules"),
    ) else {
        return Ok(false);
    };
    let (Some(input), Some(output)) = (skill.get("input_schema"), skill.get("output_schema"))
    else {
        return Ok(false);
    };
    if !input.is_object()
        || !output.is_object()
        || !schema_rule_pins_match(rules, required, executor.is_some())?
    {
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
            "required_rules": required,
            "execution_versions": {
                "compiler": {"id":"workflow-compiler","version":1},
                "evaluator": {"id":"contract-evaluator","version":1},
                "validator_catalog": {"id":"validator-catalog","version":catalogue_version},
            }
        }))
}
fn schema_rule_pins_match(
    rules: &[Value],
    required: &[Value],
    native: bool,
) -> Result<bool, StoreError> {
    if !(1..=128).contains(&rules.len())
        || rules.len() != required.len()
        || (!native && rules.len() != 1)
    {
        return Ok(false);
    }
    let mut digests = BTreeMap::new();
    for rule in rules {
        let Some(id) = rule.get("id").and_then(Value::as_str) else {
            return Ok(false);
        };
        if id.is_empty() || !local_schema_rule(rule) {
            return Ok(false);
        }
        if native
            && (!is_workflow_identifier(id)
                || rule.get("severity").and_then(Value::as_str) != Some("required")
                || !matches!(
                    (
                        rule.get("phase").and_then(Value::as_str),
                        rule.pointer("/parameters/target").and_then(Value::as_str),
                    ),
                    (Some("input"), Some("input")) | (Some("completion"), Some("output"))
                ))
        {
            return Ok(false);
        }
        if digests.insert(id, canonical_sha256(rule)?.hex()).is_some() {
            return Ok(false);
        }
    }
    // The compiler pins a set of exact rules. A duplicate or missing pin cannot consume it.
    for pin in required {
        let Some(id) = pin.get("id").and_then(Value::as_str) else {
            return Ok(false);
        };
        let Some(sha256) = digests.remove(id) else {
            return Ok(false);
        };
        if *pin != json!({"id":id,"sha256":sha256}) {
            return Ok(false);
        }
    }
    Ok(true)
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
struct VerifiedInventory {
    digest: Sha256Digest,
    target: EffectTarget,
    documents: RetainedEffectDocuments,
}

/// One observed assignment as read by the preparation of a scheduling turn.
struct PreparedInventory {
    evidence: Uuid,
    digest: Option<Sha256Digest>,
    /// Set only when the retained observation carries the verified effect documents.
    inventory: Option<VerifiedInventory>,
}

/// Inventory declarations read from the retained observations of a scheduling turn.
pub(crate) struct ScheduledAssignmentInventories {
    authority_generation: AuthorityGeneration,
    daemon_epoch: DaemonEpoch,
    pub(super) public_source: Revision,
    public_observations: Revision,
    prepared_at: TimestampMs,
    observations: BTreeMap<InvocationId, PreparedInventory>,
    missing: Vec<InvocationId>,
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

fn require_turn_inputs(
    conn: &Connection,
    expected: AdmissionSnapshotToken,
) -> Result<DaemonStateRow, StoreError> {
    let daemon = read_daemon_state_conn(conn)?;
    check_lineage(
        &daemon,
        expected.authority_generation,
        expected.daemon_epoch,
    )?;
    let source = revision(conn)?;
    if source != expected.inputs || observation_revision(conn)? != expected.observations {
        return Err(StoreError::RevisionConflict {
            current_revision: source,
            expected_revision: expected.inputs,
            command_id: None,
        });
    }
    Ok(daemon)
}
impl ScheduledAssignmentInventories {
    /// Read and verify the retained observations and their current effect documents.
    pub(crate) fn prepare(
        conn: &Connection,
        config: &StoreConfig,
        expected: AdmissionSnapshotToken,
    ) -> Result<Self, StoreError> {
        let daemon = require_turn_inputs(conn, expected)?;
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

    /// Queued assignments of the turn that have no current observation.
    pub(crate) fn missing(&self) -> &[InvocationId] {
        &self.missing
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
        let mut missing = Vec::new();
        while let Some(row) = rows.next()? {
            let invocation: InvocationId = row.get::<_, String>(0)?.parse()?;
            let unit = AdmissionUnit::Invocation(invocation);
            let unit_revision = Revision::new(unsigned(row.get(1)?)?);
            let binding = eligibility_binding(unit, unit_revision, daemon, source);
            let Some(current) = current_eligibility(conn, &binding, now)? else {
                missing.push(invocation);
                continue;
            };
            let digest = retained_observation_digest(conn, current.evidence, &binding)?;
            let inventory = match digest {
                Some(hash) => {
                    observed_inventory(conn, config, daemon, invocation, current.evidence, hash)?
                }
                None => None,
            };
            inventories.insert(
                invocation,
                PreparedInventory {
                    evidence: current.evidence,
                    digest,
                    inventory,
                },
            );
        }
        Ok(Self {
            authority_generation: daemon.authority_generation,
            daemon_epoch: daemon.daemon_epoch,
            public_source: source,
            public_observations,
            prepared_at: now,
            observations: inventories,
            missing,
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

    /// Scheduled turn: an observed assignment whose retained observation changed since the
    /// preparation of the turn refuses the turn instead of silently leaving the ranking.
    pub(super) fn apply_scheduled(
        &self,
        tx: &Transaction<'_>,
        daemon: &DaemonStateRow,
        now: TimestampMs,
        snapshot: &mut ExecutionAdmissionSnapshot,
    ) -> Result<bool, StoreError> {
        for candidate in &snapshot.queued {
            let (AdmissionUnit::Invocation(invocation), Some(evidence)) =
                (candidate.unit, candidate.eligibility_evidence)
            else {
                continue;
            };
            let Some(prepared) = self.observations.get(&invocation) else {
                continue;
            };
            let binding = eligibility_binding(
                candidate.unit,
                candidate.revision,
                daemon,
                self.public_source,
            );
            let digest = retained_observation_digest(tx, evidence, &binding)?;
            if prepared.evidence != evidence || prepared.digest != digest {
                return Err(unavailable_inventory());
            }
        }
        self.apply(tx, daemon, now, snapshot)
    }

    /// Filter the policy and fairness view together after the raw token matches.
    /// References may retire independently of that token, so recheck their exact
    /// binding in `SQLite` without reopening every observation under the writer.
    pub(crate) fn apply(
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
            if let Some(inventory) = &prepared.inventory
                && prepared.evidence == evidence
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
                && inventory
                    .target
                    .retains_documents(tx, &inventory.documents)?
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
    _evidence: Uuid,
    digest: Sha256Digest,
) -> Result<Option<VerifiedInventory>, StoreError> {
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
    Ok((documents.hashes == effects).then_some(VerifiedInventory {
        digest,
        target: pins.effects,
        documents,
    }))
}

fn observed_effect_documents(
    conn: &Connection,
    config: &StoreConfig,
    daemon: &DaemonStateRow,
    invocation: InvocationId,
    digest: Sha256Digest,
) -> Result<Option<(RunId, EffectDocuments)>, StoreError> {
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
    if document != expected || pins.effects.plan_hash.parse().ok() != Some(effects.run_plan) {
        return Ok(None);
    }
    let run = pins.effects.run_id.parse().ok();
    Ok(run.map(|run| (run, effects)))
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

#[cfg(test)]
mod tests {
    use super::{
        RegistryPin, RegistryScope, RegistryVersion, VersionRef, schema_rule_pins_match,
        skill_and_contract_are_local,
    };
    use crate::StoreError;
    use serde_json::{Value, json};
    use unleash_domain::Sha256Digest;
    use unleash_protocol::canonical_sha256;

    fn rule(id: &str, phase: &str, target: &str, severity: &str) -> Value {
        json!({
            "id":id, "validator":"json_schema", "phase":phase, "severity":severity,
            "on_unknown":"block", "parameters":{"target":target},
        })
    }

    fn pin(rule: &Value) -> Result<Value, StoreError> {
        Ok(json!({"id":rule.get("id"),"sha256":canonical_sha256(rule)?.hex()}))
    }

    #[test]
    fn t_f005_001_rejects_unsupported_native_schema_rules_and_pins() -> Result<(), StoreError> {
        for invalid in [
            rule("check", "input", "output", "required"),
            rule("check", "completion", "input", "required"),
            rule("check", "post_action", "output", "required"),
            rule("check", "input", "input", "informational"),
            rule("bad id", "completion", "output", "required"),
        ] {
            let required = [pin(&invalid)?];
            assert!(!schema_rule_pins_match(&[invalid], &required, true)?);
        }
        let input = rule("input-shape", "input", "input", "required");
        let output = rule("output-shape", "completion", "output", "required");
        let repeated_id = rule("input-shape", "completion", "output", "required");
        let input_pin = pin(&input)?;
        let repeated_pin = pin(&repeated_id)?;
        let duplicate_rules = [input.clone(), repeated_id];
        let duplicate_pins = [input_pin.clone(), repeated_pin];
        assert!(!schema_rule_pins_match(
            &duplicate_rules,
            &duplicate_pins,
            true
        )?);
        let wrong_digest = json!({"id":"output-shape", "sha256":canonical_sha256(&input)?.hex()});
        let valid = [input, output];
        assert!(!schema_rule_pins_match(
            &valid,
            &[input_pin.clone(), wrong_digest],
            true
        )?);
        assert!(!schema_rule_pins_match(
            &valid,
            &[input_pin.clone(), input_pin],
            true
        )?);
        Ok(())
    }

    #[test]
    fn t_f005_001_rejects_contract_profile_on_entry_skill() -> Result<(), StoreError> {
        let skill: Value = serde_json::from_str(include_str!(
            "../../../../.claude/examples/native-json-sha256-skill.json"
        ))
        .unwrap();
        let scope = RegistryScope {
            kind: "project".to_owned(),
            owner_id: Some("00000000-0000-0000-0000-000000006901".to_owned()),
        };
        let reference = VersionRef {
            id: "contract.publication".to_owned(),
            version: 2,
            scope: Some(scope.clone()),
        };
        let entry = RegistryPin {
            entry_id: "skill.publication".to_owned(),
            version: 2,
            publication: RegistryVersion {
                id: "publication-skill-v2".to_owned(),
                content_hash: Sha256Digest::from_bytes(b"fixture-skill"),
                scope,
            },
        };
        let profile = json!({
            "schema_version": "unleash.contract-profile.v1",
            "profile_id": "contract.publication",
            "version": 2,
            "canonicalization": "RFC8785",
            "allowed_extension_validators": [],
            "input_schema_sha256": canonical_sha256(skill.get("input_schema").unwrap())?.hex(),
            "output_schema_sha256": canonical_sha256(skill.get("output_schema").unwrap())?.hex(),
            "required_rules": [pin(skill.pointer("/contract/rules/0").unwrap())?],
            "execution_versions": {
                "compiler": {"id": "workflow-compiler", "version": 1},
                "evaluator": {"id": "contract-evaluator", "version": 1},
                "validator_catalog": {"id": "validator-catalog", "version": 2},
            },
        });
        let valid = skill_and_contract_are_local(&skill, &entry, &profile, &reference)?;
        assert!(valid);
        let profile_ref = json!({"id": "contract.publication", "version": 2});
        for rejected in [profile_ref, Value::Null] {
            let mut altered = skill.clone();
            altered
                .as_object_mut()
                .unwrap()
                .insert("contract_profile".to_owned(), rejected);
            let accepted = skill_and_contract_are_local(&altered, &entry, &profile, &reference)?;
            assert!(!accepted);
        }
        Ok(())
    }
}

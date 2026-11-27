//! Observe the durable inputs of an assignment with a zero-call local model policy.

use std::{io::ErrorKind, sync::atomic::Ordering};

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use unleash_domain::{
    AdmissionClass, AuthorityGeneration, DaemonEpoch, DaemonMode, DataLocality, InvocationId,
    ProjectId, Revision, Sha256Digest, TimestampMs,
};
use unleash_protocol::{
    ProviderAuthentication, ProviderPricing, ReasonCode, canonical_sha256, canonicalize_to_vec,
};
use uuid::Uuid;

use super::{
    AdmissionCandidate, AdmissionEligibilityObservation, AdmissionUnit, AdmissionUrgency, integer,
    record_eligibility, revision, unsigned, validate_candidate, validate_scope_and_subjects,
};
use crate::{
    DaemonStateRow, ModelPolicyLimits, PrepareObjectRequest, PublishObjectReferenceRequest,
    StoreConfig, StoreError, UnleashStore, WriteCriticality,
    commands::{read_daemon_state_conn, read_daemon_state_tx},
    model_selection_bindings::{PreferredProfileRef, require_profile},
    objects::{read_verified_object_bytes_conn, tx_publish_owned_reference},
    policies_secrets::{SubjectKind, ensure_subject_not_blocked_tx},
    role_model_policy::retained_bundle_policy_is_active,
    task_assignment::{configured_profile, read_document},
};

/// Principal registered by the daemon for assignment eligibility observations.
pub const INVOCATION_ELIGIBILITY_OBSERVER_PRINCIPAL: &str = "system:invocation-eligibility";
const MAX_OBSERVATION_SECONDS: u64 = 60;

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
}

struct VerifiedAssignment {
    pins: AssignmentPins,
    bundle: Value,
    profile: PreferredProfileRef,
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
    /// Unknown inputs and unsupported policies leave the invocation queued.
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
        let bytes = canonicalize_to_vec(&json!({
            "schema_version": 1,
            "invocation_id": invocation,
            "effective_bundle_hash": initial.pins.bundle_hash,
            "requested_model_profile_version_id": initial.pins.profile_version_ref,
            "requested_model_profile_digest": initial.pins.profile_digest,
            "allowed_model_policy_hash": initial.pins.policy_hash,
        }))?;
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
                return Ok(false);
            };
            if initial.pins != verified.pins
                || initial.authority != verified.authority
                || initial.epoch != verified.epoch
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
            self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                verified.publish(tx, &config, now, &request, (invocation, evidence_id))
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
                    b.requested_model_profile_version_id,p.config_digest,b.allowed_model_policy_hash,c.actor_id
               FROM invocations i
               JOIN tasks t ON t.task_id=i.task_id AND t.run_id=i.run_id AND t.step_id=i.step_id AND t.state='queued'
               JOIN step_instances s ON s.step_id=i.step_id AND s.run_id=i.run_id AND s.state='queued'
               JOIN workflow_runs w ON w.run_id=i.run_id AND w.mission_id=t.mission_id AND w.state='running'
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
        let Some(bundle) =
            available_artifact(read_document(conn, config, pins.bundle_hash.parse()?))?
        else {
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
            || !retained_bundle_policy_is_active(conn, &bundle, Some(project))?
        {
            return Ok(None);
        }
        let Some(raw_profile) = effective.get("preferred_profile_ref") else {
            return Ok(None);
        };
        let profile = serde_json::from_value(raw_profile.clone())?;
        let profile_digest = pins.profile_digest.parse()?;
        if !retained_profile_is_local(conn, &daemon, project, &pins, &profile)?
            || available_artifact(read_verified_object_bytes_conn(
                conn,
                config,
                profile_digest,
            ))?
            .is_none()
        {
            return Ok(None);
        }
        let window_ms = integer(limits.max_duration_seconds.min(MAX_OBSERVATION_SECONDS))? * 1000;
        Ok(Some(VerifiedAssignment {
            pins,
            bundle,
            profile,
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
    fn publish(
        &self,
        tx: &Transaction<'_>,
        config: &StoreConfig,
        now: TimestampMs,
        request: &PublishObjectReferenceRequest,
        (invocation, evidence_id): (InvocationId, Uuid),
    ) -> Result<bool, StoreError> {
        let daemon = read_daemon_state_tx(tx)?;
        if daemon.mode != DaemonMode::Ready
            || config.clock_uncertain.load(Ordering::Acquire)
            || now < self.observed_at
            || now >= self.valid_until
            || daemon.authority_generation != self.authority
            || daemon.daemon_epoch != self.epoch
            || revision(tx)? != self.source_revision
            || assignment_pins(tx, &daemon, invocation)?.as_ref() != Some(&self.pins)
            || !self.may_observe(tx, &daemon, invocation, now)?
        {
            return Ok(false);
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
        if !retained_bundle_policy_is_active(tx, &self.bundle, project)?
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

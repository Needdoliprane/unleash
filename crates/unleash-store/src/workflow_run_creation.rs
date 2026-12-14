// SPDX-License-Identifier: Apache-2.0
//! Commit a prepared workflow run and its effective plan together.

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::Deserialize;
use serde_json::{Value, json};
use unleash_domain::{
    DaemonEpoch, DaemonMode, MissionId, ProjectId, Revision, RunId, Sha256Digest, TimestampMs,
};
use unleash_protocol::{
    CommandEnvelope, CommandReceipt, CreateRunPayload, CreateRunSource, EventCausationKind,
    ReceiptState, Sensitivity, canonicalize_to_vec, compute_command_digest_v2,
};

use crate::{
    AggregateKind, CallerAuthority, CommandMutation, CommitCommandRequest, CommitOutcome,
    DaemonStateRow, EventAppendSpec, PrepareObjectRequest, PublishObjectReferenceRequest,
    StoreConfig, StoreCutpoint, StoreError, UnleashStore, WriteCriticality,
    commands::{
        NewWorkflowRun, classify_command_replay, ensure_scope_not_frozen_tx, insert_workflow_run,
        read_daemon_state_conn,
    },
    objects::{
        PreparedObjectHandle, tx_prepare_object, tx_publish_owned_reference, tx_release_pin,
        verify_object_file_before_publish,
    },
    policies_secrets::{SubjectKind, ensure_subject_not_blocked_tx, require_human_decider},
    workflow_publication::{self, RunPublicationProvenance},
    workflow_run_plan::{self, PlanSource, ResolvedAutomationRun, RunPlan, invalid},
};

const COMMAND: &str = "CreateRun";
const OWNER_KIND: &str = "workflow_run";
const PLAN_FIELD: &str = "effective_bundle_hash";

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Inputs {
    mission_id: MissionId,
    mission_revision: Revision,
    workflow_version_id: String,
    scope_manifest_hash: Sha256Digest,
    predecessor_run_id: Option<RunId>,
    selection_reason: String,
    #[serde(default, rename = "inputs")]
    pinned_parameters: Option<serde_json::Map<String, Value>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Request {
    Operational(CreateRunPayload),
    Prepared(Inputs),
}

impl Request {
    fn mission_id(&self) -> MissionId {
        match self {
            Self::Operational(request) => request.mission_id,
            Self::Prepared(request) => request.mission_id,
        }
    }

    fn expected_mission_revision(&self) -> Option<Revision> {
        match self {
            Self::Operational(_) => None,
            Self::Prepared(request) => Some(request.mission_revision),
        }
    }

    fn normalize(
        &self,
        conn: &Connection,
        config: &StoreConfig,
        project: ProjectId,
        mission_revision: Revision,
    ) -> Result<(Inputs, Option<ResolvedAutomationRun>), StoreError> {
        match self {
            Self::Prepared(request) => Ok((request.clone(), None)),
            Self::Operational(request) => match &request.source {
                CreateRunSource::WorkflowVersion {
                    id,
                    version,
                    digest,
                } => {
                    let workflow_version_id = workflow_run_plan::resolve_workflow_version(
                        conn, config, project, id, *version, *digest,
                    )?;
                    Ok((
                        Inputs {
                            mission_id: request.mission_id,
                            mission_revision,
                            workflow_version_id,
                            scope_manifest_hash: request.scope_ref,
                            predecessor_run_id: request.predecessor_run_id,
                            selection_reason: request.selection_reason.clone(),
                            pinned_parameters: request.inputs.clone(),
                        },
                        None,
                    ))
                }
                CreateRunSource::AutomationVersion {
                    id,
                    version,
                    digest,
                    automation_mode,
                    data_revision_ref,
                } => {
                    let resolved = workflow_run_plan::resolve_automation_version(
                        conn,
                        config,
                        project,
                        id,
                        *version,
                        *digest,
                        *automation_mode,
                        data_revision_ref,
                    )?;
                    let workflow_version_id = resolved.workflow_version_id.clone();
                    Ok((
                        Inputs {
                            mission_id: request.mission_id,
                            mission_revision,
                            workflow_version_id,
                            scope_manifest_hash: request.scope_ref,
                            predecessor_run_id: request.predecessor_run_id,
                            selection_reason: request.selection_reason.clone(),
                            pinned_parameters: request.inputs.clone(),
                        },
                        Some(resolved),
                    ))
                }
            },
        }
    }

    fn has_selection(&self) -> bool {
        match self {
            Self::Operational(payload) => {
                if payload.selection_reason.trim().is_empty() {
                    return false;
                }
                match &payload.source {
                    CreateRunSource::WorkflowVersion { id, version, .. } => {
                        !id.trim().is_empty() && *version > 0
                    }
                    CreateRunSource::AutomationVersion {
                        id,
                        version,
                        data_revision_ref,
                        ..
                    } => {
                        !id.trim().is_empty()
                            && *version > 0
                            && !data_revision_ref.trim().is_empty()
                    }
                }
            }
            Self::Prepared(payload) => {
                !payload.workflow_version_id.trim().is_empty()
                    && !payload.selection_reason.trim().is_empty()
            }
        }
    }
}

/// Verified publication captured by the Store before entering its writer.
#[derive(Debug, Clone)]
pub struct PreparedRunPublication {
    caller: CallerAuthority,
    daemon_epoch: DaemonEpoch,
    inputs: Inputs,
    command_digest: Sha256Digest,
    plan: RunPlan,
    source_provenance: Option<RunPublicationProvenance>,
    reference: PublishObjectReferenceRequest,
}

impl UnleashStore {
    /// Prepare a run from an exact published workflow and a revisioned mission scope document.
    ///
    /// Fixed slots use the catalogue retained by a revisioned publication.
    /// Legacy workflow versions use the visible published registry. Late slots
    /// stay unbound. Starting the run is a separate transition.
    ///
    /// # Errors
    /// Refuses an unavailable publication, inconsistent scope, ambiguous registry
    /// version, conflicting identity, or stale mission or daemon state.
    pub fn create_prepared_workflow_run(
        &self,
        envelope: CommandEnvelope,
        caller: CallerAuthority,
    ) -> Result<CommitOutcome, StoreError> {
        self.create_prepared_workflow_run_with_sources(envelope, caller, |_, _| {
            Err(invalid("a project reader is required for reconciliation"))
        })
    }

    /// Bind each distinct right-hand CSV to the effective plan before publishing the preview.
    ///
    /// # Errors
    /// Also refuses a missing or unauthorized project source.
    pub fn create_prepared_workflow_run_with_sources(
        &self,
        mut envelope: CommandEnvelope,
        caller: CallerAuthority,
        read_source: impl Fn(&crate::ProjectRecord, &str) -> Result<Sha256Digest, StoreError>,
    ) -> Result<CommitOutcome, StoreError> {
        envelope
            .actor_ref
            .get_or_insert_with(|| caller.actor_id.to_string());
        let request = decode_request(&envelope, &caller)?;
        let digest = compute_command_digest_v2(&envelope)?;
        let replay = || self.read_snapshot(|conn, _| replay(conn, &envelope, &caller, digest));
        let (inputs, plan, epoch, source_provenance) = if let Some(receipt) = replay()? {
            return Ok(CommitOutcome::IdempotentReplay(receipt));
        } else {
            match self.resolve_run_plan(&envelope, &caller, &request, read_source) {
                Ok(prepared) => prepared,
                Err(error) => {
                    return replay()?.map_or(Err(error), |receipt| {
                        Ok(CommitOutcome::IdempotentReplay(receipt))
                    });
                }
            }
        };

        let bytes = canonicalize_to_vec(&plan)?;
        let hash = Sha256Digest::from_bytes(&bytes);
        let run = envelope.aggregate_id.to_string();
        let handle = self.reserve_plan_pin(
            &envelope,
            epoch,
            PrepareObjectRequest {
                object_hash: hash,
                byte_length: u64::try_from(bytes.len())
                    .map_err(|_| invalid("run plan exceeds storage range"))?,
                media_type: "application/json".to_owned(),
                owner_kind: OWNER_KIND.to_owned(),
                owner_id: run.clone(),
            },
        )?;
        let pin = handle.pin_id.clone();
        let authority = envelope.authority_generation;
        let result = (|| {
            self.write_prepared_object_bytes(&handle, &bytes)?;
            verify_object_file_before_publish(self.config(), &handle.relative_path, hash)?;
            self.commit_command(CommitCommandRequest {
                actor_id: caller.actor_id.clone(),
                envelope,
                target_aggregate: AggregateKind::WorkflowRun,
                operation_id: None,
                receipt_state: ReceiptState::Completed,
                result_ref: Some(format!("workflow-run:{run}")),
                retention_days_override: None,
                fence_assertion: None,
                mutation: CommandMutation::CreatePreparedWorkflowRun(Box::new(
                    PreparedRunPublication {
                        caller,
                        daemon_epoch: epoch,
                        inputs,
                        command_digest: digest,
                        plan,
                        source_provenance,
                        reference: PublishObjectReferenceRequest {
                            pin_id: handle.pin_id,
                            object_hash: hash,
                            object_generation: handle.object_generation,
                            owner_kind: OWNER_KIND.to_owned(),
                            owner_id: run,
                            source_field: PLAN_FIELD.to_owned(),
                        },
                    },
                )),
                events: vec![],
                capacity_reservations: vec![],
                budget_reservations: vec![],
            })
        })();
        if !matches!(result, Ok(CommitOutcome::Committed(_))) {
            let cleanup = self.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
                if read_daemon_state_conn(tx)?.authority_generation == authority {
                    tx_release_pin(tx, now, &pin)?;
                }
                Ok(())
            });
            if let Err(error) = cleanup {
                tracing::warn!(%error, "prepared run pin release pending");
            }
        }
        result
    }

    fn reserve_plan_pin(
        &self,
        command: &CommandEnvelope,
        epoch: DaemonEpoch,
        request: PrepareObjectRequest,
    ) -> Result<PreparedObjectHandle, StoreError> {
        let cfg = self.config().clone();
        let authority = command.authority_generation;
        let command_id = command.command_id;
        let pin = self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = read_daemon_state_conn(tx)?;
            if daemon.authority_generation != authority {
                return Err(StoreError::StaleAuthorityGeneration {
                    expected: daemon.authority_generation,
                    actual: authority,
                    command_id: Some(command_id),
                });
            }
            if daemon.daemon_epoch != epoch {
                return Err(StoreError::StaleFence {
                    message: "run plan staging crosses daemon epochs".to_owned(),
                });
            }
            tx_prepare_object(tx, &cfg, authority, now, &request)
        })?;
        self.config()
            .cutpoints
            .hit(StoreCutpoint::C10aAfterPrepPin)?;
        Ok(pin)
    }

    fn resolve_run_plan(
        &self,
        envelope: &CommandEnvelope,
        caller: &CallerAuthority,
        request: &Request,
        read_source: impl Fn(&crate::ProjectRecord, &str) -> Result<Sha256Digest, StoreError>,
    ) -> Result<
        (
            Inputs,
            RunPlan,
            DaemonEpoch,
            Option<RunPublicationProvenance>,
        ),
        StoreError,
    > {
        self.read_snapshot(|conn, _| {
            let daemon = read_daemon_state_conn(conn)?;
            let (project, mission_revision) = verify_target(
                conn,
                &daemon,
                envelope,
                caller,
                request.mission_id(),
                request.expected_mission_revision(),
            )?;
            let (inputs, automation) =
                request.normalize(conn, self.config(), project, mission_revision)?;
            let source_provenance = workflow_publication::read_run_provenance(
                conn,
                project,
                &inputs.workflow_version_id,
            )?;
            let (mut plan, sources) = workflow_run_plan::resolve(
                conn,
                self.config(),
                &PlanSource {
                    project_id: project,
                    mission_id: inputs.mission_id,
                    mission_revision: inputs.mission_revision,
                    workflow_version_id: &inputs.workflow_version_id,
                    scope_manifest_hash: inputs.scope_manifest_hash,
                    publication: source_provenance.as_ref(),
                    automation: automation.as_ref(),
                    inputs: inputs.pinned_parameters.as_ref(),
                },
            )?;
            if !sources.is_empty() {
                require_run_access(conn, project, caller)?;
                let record = source_project(conn, project, &plan, envelope)?;
                for (id, path) in sources {
                    plan.reconciliation_sources
                        .insert(id, read_source(&record, &path)?);
                }
            }
            Ok((inputs, plan, daemon.daemon_epoch, source_provenance))
        })
    }
}

fn replay(
    conn: &Connection,
    envelope: &CommandEnvelope,
    caller: &CallerAuthority,
    digest: Sha256Digest,
) -> Result<Option<CommandReceipt>, StoreError> {
    let daemon = read_daemon_state_conn(conn)?;
    classify_command_replay(conn, &daemon, &caller.actor_id, envelope, digest)
}

fn decode_request(
    envelope: &CommandEnvelope,
    caller: &CallerAuthority,
) -> Result<Request, StoreError> {
    require_human_decider(caller, COMMAND)?;
    let request: Request = serde_json::from_value(Value::Object(envelope.payload.clone()))
        .map_err(|_| invalid("invalid workflow run preparation payload"))?;
    if envelope.command_type != COMMAND
        || envelope.actor_ref.as_deref() != Some(caller.actor_id.as_str())
        || envelope.aggregate_id.is_nil()
        || envelope.project_id.is_none()
        || request.mission_id().as_uuid().is_nil()
        || !request.has_selection()
    {
        return Err(invalid("inconsistent workflow run preparation"));
    }
    Ok(request)
}

pub(crate) fn validate_identity(req: &CommitCommandRequest) -> Result<(), StoreError> {
    let CommandMutation::CreatePreparedWorkflowRun(publication) = &req.mutation else {
        return if req.envelope.command_type == COMMAND {
            Err(invalid("run creation requires verified preparation"))
        } else {
            Ok(())
        };
    };
    let inputs = &publication.inputs;
    let plan = &publication.plan;
    if req.actor_id != publication.caller.actor_id
        || req.envelope.actor_ref.as_deref() != Some(publication.caller.actor_id.as_str())
        || req.envelope.command_type != COMMAND
        || compute_command_digest_v2(&req.envelope)? != publication.command_digest
        || req.target_aggregate != AggregateKind::WorkflowRun
        || req.receipt_state != ReceiptState::Completed
        || req.operation_id.is_some()
        || req.retention_days_override.is_some()
        || req.fence_assertion.is_some()
        || !req.events.is_empty()
        || !req.capacity_reservations.is_empty()
        || !req.budget_reservations.is_empty()
        || inputs.mission_id != plan.mission_id
        || inputs.mission_revision != plan.mission_revision
        || inputs.workflow_version_id != plan.workflow_version_id
        || inputs.scope_manifest_hash != plan.scope_manifest_hash
        || publication.reference.owner_kind != OWNER_KIND
        || publication.reference.owner_id != req.envelope.aggregate_id.to_string()
        || publication.reference.source_field != PLAN_FIELD
        || req.result_ref.as_deref()
            != Some(format!("workflow-run:{}", req.envelope.aggregate_id).as_str())
    {
        return Err(invalid("inconsistent prepared run command"));
    }
    Ok(())
}

fn verify_target(
    conn: &Connection,
    daemon: &DaemonStateRow,
    envelope: &CommandEnvelope,
    caller: &CallerAuthority,
    mission: MissionId,
    expected_revision: Option<Revision>,
) -> Result<(ProjectId, Revision), StoreError> {
    if daemon.authority_generation != envelope.authority_generation {
        return Err(StoreError::StaleAuthorityGeneration {
            expected: daemon.authority_generation,
            actual: envelope.authority_generation,
            command_id: Some(envelope.command_id),
        });
    }
    if daemon.mode != DaemonMode::Ready {
        return Err(StoreError::RecoveryInProgress(
            "run preparation requires a ready daemon".to_owned(),
        ));
    }
    let project = envelope
        .project_id
        .ok_or_else(|| invalid("run preparation requires a project"))?;
    let stored_revision: i64 = conn
        .query_row(
            "SELECT m.revision FROM missions m
         JOIN projects p ON p.project_id=m.project_id
         JOIN principals u ON u.principal_id=m.owner_user_id
         WHERE m.mission_id=?1 AND m.project_id=?2
            AND m.state IN ('ready','active') AND m.owner_kind='user' AND p.state='active'
            AND u.actor_id=?3 AND u.principal_kind='user' AND u.state='active'",
            params![
                mission.to_string(),
                project.to_string(),
                caller.actor_id.as_str()
            ],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| invalid("mission unavailable to this project and owner"))?;
    let current = Revision::new(u64::try_from(stored_revision).map_err(|_| {
        StoreError::InvariantViolation("invalid persisted mission revision".to_owned())
    })?);
    if expected_revision.is_some_and(|expected| expected != current) {
        return Err(invalid("mission mandate revision changed"));
    }
    Ok((project, current))
}

fn source_project(
    conn: &Connection,
    project: ProjectId,
    plan: &RunPlan,
    envelope: &CommandEnvelope,
) -> Result<crate::ProjectRecord, StoreError> {
    let record = crate::projects_settings::get_project_conn(conn, project)?;
    plan.require_current_project_scopes(project, record.revision, envelope.command_id)?;
    Ok(record)
}

fn require_run_access(
    conn: &Connection,
    project: ProjectId,
    caller: &CallerAuthority,
) -> Result<(), StoreError> {
    ensure_scope_not_frozen_tx(conn, Some(project), None, None)?;
    ensure_subject_not_blocked_tx(
        conn,
        SubjectKind::Actor,
        caller.actor_id.as_str(),
        Some(project),
    )
}

pub(crate) fn commit_tx(
    tx: &Transaction<'_>,
    (config, daemon, now): (&StoreConfig, &DaemonStateRow, TimestampMs),
    envelope: &CommandEnvelope,
    publication: &PreparedRunPublication,
    events: &mut Vec<EventAppendSpec>,
) -> Result<Revision, StoreError> {
    let inputs = &publication.inputs;
    let (project, _) = verify_target(
        tx,
        daemon,
        envelope,
        &publication.caller,
        inputs.mission_id,
        Some(inputs.mission_revision),
    )?;
    if publication.daemon_epoch != daemon.daemon_epoch {
        return Err(StoreError::StaleFence {
            message: "prepared run crosses daemon epochs".to_owned(),
        });
    }
    require_run_access(tx, project, &publication.caller)?;
    if !publication.plan.reconciliation_sources.is_empty() {
        source_project(tx, project, &publication.plan, envelope)?;
    }
    workflow_publication::revalidate_run_provenance(
        tx,
        project,
        &inputs.workflow_version_id,
        publication.source_provenance.as_ref(),
    )?;
    publication.plan.revalidate(tx)?;
    if let Some(predecessor) = inputs.predecessor_run_id {
        let same_mission: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM workflow_runs WHERE run_id=?1 AND mission_id=?2)",
            params![predecessor.to_string(), inputs.mission_id.to_string()],
            |row| row.get(0),
        )?;
        if !same_mission {
            return Err(StoreError::NotFound(
                "Run prédécesseur absent de la mission".to_owned(),
            ));
        }
    }
    let run = RunId::from_uuid(envelope.aggregate_id);
    let revision = insert_workflow_run(
        tx,
        NewWorkflowRun {
            run_id: run,
            mission_id: inputs.mission_id,
            workflow_version_id: &inputs.workflow_version_id,
            purpose: "operational",
            candidate_ref: None,
            predecessor_run_id: inputs.predecessor_run_id,
            selection_reason: &inputs.selection_reason,
            effective_bundle_hash: publication.reference.object_hash,
            expected_revision: envelope.expected_revision,
            command_id: envelope.command_id,
            now,
            data_workspace_id: config.data_workspace_id.as_deref(),
        },
    )?;
    tx_publish_owned_reference(
        tx,
        config.id_generator.as_ref(),
        now,
        &publication.reference,
        daemon.authority_generation,
    )?;
    if let Some(auto) = &publication.plan.automation {
        tx.execute(
            "INSERT INTO automation_runs
                (run_id,automation_version_id,data_revision_id,automation_mode,model_policy,driver_manifest_hash)
             VALUES (?1,?2,?3,?4,?5,?6)",
            params![
                run.to_string(),
                auto.automation_version_id,
                auto.data_revision_id,
                auto.automation_mode,
                auto.model_policy,
                auto.driver_manifest_hash.as_prefixed_str(),
            ],
        )?;
    }
    retain_sources(tx, config, run, &publication.plan)?;
    events.push(EventAppendSpec {
        event_type: "RunCreated".to_owned(),
        aggregate_type: AggregateKind::WorkflowRun,
        aggregate_id: envelope.aggregate_id,
        aggregate_revision: revision,
        project_id: Some(project),
        correlation_id: envelope.request_id.as_uuid(),
        causation_kind: EventCausationKind::Command,
        causation_id: None,
        payload: serde_json::from_value(json!({
            "run_id": run,
            "mission_id": inputs.mission_id,
            "workflow_version_id": inputs.workflow_version_id,
            "definition_hash": publication.plan.definition_hash,
            "effective_bundle_hash": publication.reference.object_hash,
        }))?,
        sensitivity: Sensitivity::Project,
        outbox_destinations: Vec::new(),
    });
    Ok(revision)
}

fn retain_sources(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    run: RunId,
    plan: &RunPlan,
) -> Result<(), StoreError> {
    let version_refs = plan
        .registry_versions()
        .into_iter()
        .map(|(id, hash)| (format!("registry:{id}"), hash));
    let primary = [
        ("definition_hash".to_owned(), plan.definition_hash),
        ("scope_manifest_hash".to_owned(), plan.scope_manifest_hash),
    ];
    let auto_refs = plan.automation.as_ref().into_iter().flat_map(|auto| {
        [
            (
                "automation_driver_manifest".to_owned(),
                auto.driver_manifest_hash,
            ),
            (
                "automation_contract_manifest".to_owned(),
                auto.contract_manifest_hash,
            ),
            ("automation_data_content".to_owned(), auto.data_content_hash),
        ]
    });
    for (field, hash) in primary.into_iter().chain(version_refs).chain(auto_refs) {
        tx.execute(
            "INSERT INTO object_references
                (reference_id,object_hash,owner_kind,owner_id,source_field,state)
             VALUES (?1,?2,?3,?4,?5,'live')",
            params![
                config.id_generator.new_uuid().to_string(),
                hash.to_string(),
                OWNER_KIND,
                run.to_string(),
                field
            ],
        )?;
    }
    Ok(())
}

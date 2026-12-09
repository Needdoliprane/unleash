// SPDX-License-Identifier: Apache-2.0
//! Literal inputs and entry skill retained for an admitted workflow task.

use std::fmt;

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::Value;
use unleash_domain::{
    InvocationId, ProjectId, Revision, RunId, Sha256Digest, StepId, StepState, TaskId,
    transition_step,
};
use unleash_protocol::{MAX_FRAME_BYTES, from_json_str_strict};

use crate::objects::read_verified_evidence_bytes_bounded;
use crate::workflow_activation::verify_task_node;
use crate::workflow_run_plan::{
    EntrySkillCheck, ExecutionScope, RegistryVersion, RunManifestTarget, RunPlan, TaskWorkerRole,
    has_committed_plan, load_worker_run_manifest, parse_hash, require_reference,
    require_registry_version, require_run_manifest,
};
use crate::{StoreConfig, StoreError, WorkflowValidationRegistryEntry};

/// Exact workflow task and literal inputs of an admitted invocation (REQ-WF-001/002).
pub struct WorkerWorkflowTask {
    coordinates: TaskCoordinates,
    inputs: Value,
    entry_skill: Option<WorkerEntrySkill>,
    sequence: Option<NativeSequence>,
}

struct NativeSequence {
    definition: Value,
    queued_task_revision: i64,
    queued_step_revision: i64,
}

impl WorkerWorkflowTask {
    /// Verify the entry slot of a queued assignment using the same causal binding as the worker.
    pub(in crate::admission) fn matches_native_effect_slot(
        (conn, config): (&Connection, &StoreConfig),
        invocation: InvocationId,
        (plan_hash, plan): (Sha256Digest, &RunPlan),
        [role, skill, contract]: [&RegistryVersion; 3],
        max_bytes: usize,
    ) -> Result<bool, StoreError> {
        let Some(binding) = read_binding(conn, invocation)? else {
            return Ok(false);
        };
        let Some(committed) = &binding.committed_plan else {
            return Ok(false);
        };
        if committed.bundle_hash != plan_hash.as_prefixed_str()
            || binding.coordinates.definition != plan.definition_hash
            || committed.role_version_id != role.id
        {
            return Ok(false);
        }
        let definition = binding.read_definition(conn, config, max_bytes)?;
        let node = verify_task_node(&definition, &binding.node_id, binding.step_attempt)?;
        if node.get("task_type").and_then(Value::as_str) != Some("execute_skill")
            || !node.get("inputs").is_some_and(Value::is_object)
        {
            return Ok(false);
        }
        let scope = committed.execution_scope()?;
        let (bound_role, bound_skill, bound_contract) = plan.bound_role(
            (conn, config),
            binding.coordinates.run,
            node,
            (&scope.scope_id, scope.scope_revision),
            &binding.coordinates.contract_version,
            EntrySkillCheck::Immediate,
        )?;
        Ok((&bound_role, &bound_skill, &bound_contract) == (role, skill, contract))
    }

    /// Run whose definition was pinned at creation.
    pub const fn run_id(&self) -> RunId {
        self.coordinates.run
    }

    /// Persisted activation of the task node.
    pub const fn step_id(&self) -> StepId {
        self.coordinates.step
    }

    /// Task associated with the invocation by its assignment.
    pub const fn task_id(&self) -> TaskId {
        self.coordinates.task
    }

    /// Opaque key of the retained workflow version.
    pub fn workflow_version_id(&self) -> &str {
        &self.coordinates.workflow_version
    }

    /// Verified digest of the definition containing these inputs.
    pub const fn definition_hash(&self) -> Sha256Digest {
        self.coordinates.definition
    }

    /// Opaque version key of the contract pinned by the activation.
    pub fn contract_version_id(&self) -> &str {
        &self.coordinates.contract_version
    }

    /// Literal JSON input object of the pinned node.
    pub const fn inputs(&self) -> &Value {
        &self.inputs
    }

    /// Entry skill retained by the committed plan, when the task has such a plan.
    pub const fn entry_skill(&self) -> Option<&WorkerEntrySkill> {
        self.entry_skill.as_ref()
    }

    /// Pinned definition for a one-child sequence completing a single native skill attempt.
    pub fn native_sequence_definition(&self) -> Option<&Value> {
        self.sequence.as_ref().map(|sequence| &sequence.definition)
    }

    pub(super) fn advance_sequence_task(
        &self,
        tx: &Transaction<'_>,
        from: StepState,
        to: StepState,
    ) -> Result<Revision, StoreError> {
        let sequence = self
            .sequence
            .as_ref()
            .ok_or_else(super::continuation::stale)?;
        let target = transition_step(from, to)?;
        let offset = i64::from(from == StepState::Running);
        let advance = |queued: i64| {
            queued
                .checked_add(offset + 1)
                .filter(|next| *next <= super::MAX_WIRE_INTEGER)
                .ok_or_else(super::continuation::stale)
        };
        let task_revision = advance(sequence.queued_task_revision)?;
        let step_revision = advance(sequence.queued_step_revision)?;
        let run = self.run_id().to_string();
        let step = self.step_id().to_string();
        let changed = tx.execute(
            "UPDATE tasks SET state=?1, revision=?2 WHERE task_id=?3 AND run_id=?4 AND step_id=?5
             AND state=?6 AND revision=?2-1",
            params![
                target.to_string(),
                task_revision,
                self.task_id().to_string(),
                run,
                step,
                from.to_string()
            ],
        )?;
        let changed_step = tx.execute(
            "UPDATE step_instances SET state=?1, revision=?2 WHERE step_id=?3 AND run_id=?4
             AND iteration_id IS NULL AND step_attempt=1 AND state=?5 AND revision=?2-1",
            params![
                target.to_string(),
                step_revision,
                step,
                run,
                from.to_string()
            ],
        )?;
        if changed != 1 || changed_step != 1 {
            return Err(super::continuation::stale());
        }
        Ok(Revision::new(super::super::unsigned(task_revision)?))
    }
}

/// Qualified publication and exact bundle bytes selected for a worker task.
pub struct WorkerEntrySkill {
    pin: WorkflowValidationRegistryEntry,
    bytes: Vec<u8>,
}

impl WorkerEntrySkill {
    /// Exact registry identity and verified digest of this skill version.
    pub const fn pin(&self) -> &WorkflowValidationRegistryEntry {
        &self.pin
    }

    /// Bytes read from the live object owned by the pinned skill version.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

impl fmt::Debug for WorkerEntrySkill {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WorkerEntrySkill")
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for WorkerWorkflowTask {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WorkerWorkflowTask")
            .field("run_id", &self.run_id())
            .field("step_id", &self.step_id())
            .field("task_id", &self.task_id())
            .finish_non_exhaustive()
    }
}

#[derive(PartialEq, Eq)]
struct TaskCoordinates {
    run: RunId,
    step: StepId,
    task: TaskId,
    workflow_version: String,
    definition: Sha256Digest,
    contract_version: String,
}

#[derive(PartialEq, Eq)]
pub(super) struct WorkflowTaskBinding {
    coordinates: TaskCoordinates,
    node_id: String,
    step_attempt: u32,
    committed_plan: Option<CommittedTaskPlan>,
}

#[derive(PartialEq, Eq)]
struct CommittedTaskPlan {
    mission_id: String,
    project_id: String,
    bundle_hash: String,
    scope_id: String,
    scope_revision: i64,
    role_version_id: String,
}

pub(super) struct WorkerOutputContract {
    pub(super) pin: WorkflowValidationRegistryEntry,
    pub(super) profile: Value,
    pub(super) project: ProjectId,
    pub(super) node_id: String,
    pub(super) plan_hash: Sha256Digest,
    role_hash: Sha256Digest,
}

impl CommittedTaskPlan {
    fn resolve_role(
        &self,
        (conn, config): (&Connection, &StoreConfig),
        coordinates: &TaskCoordinates,
        node: &Value,
    ) -> Result<TaskWorkerRole, StoreError> {
        let plan = load_worker_run_manifest(
            conn,
            config,
            &RunManifestTarget {
                run: coordinates.run,
                mission: &self.mission_id,
                version: &coordinates.workflow_version,
                definition_hash: coordinates.definition,
                bundle_hash: parse_hash(&self.bundle_hash)?,
            },
        )?;
        plan.resolve_claimed_worker_role(
            (conn, config),
            coordinates.run,
            node,
            &self.execution_scope()?,
            &coordinates.contract_version,
        )
    }

    fn execution_scope(&self) -> Result<ExecutionScope, StoreError> {
        let scope_revision = u64::try_from(self.scope_revision).map_err(|_| {
            StoreError::InvariantViolation(
                "invalid retained workflow task scope revision".to_owned(),
            )
        })?;
        Ok(ExecutionScope {
            scope_id: self.scope_id.clone(),
            scope_revision: Revision::new(scope_revision),
        })
    }

    fn read_entry_skill(
        &self,
        (conn, config): (&Connection, &StoreConfig),
        coordinates: &TaskCoordinates,
        node: &Value,
    ) -> Result<WorkerEntrySkill, StoreError> {
        let role = self.resolve_role((conn, config), coordinates, node)?;
        let pin = role.pinned_entry_skill(conn, self.project_id.parse()?, &self.role_version_id)?;
        let bytes =
            read_verified_evidence_bytes_bounded(conn, config, pin.content_hash, MAX_FRAME_BYTES)?;
        Ok(WorkerEntrySkill { pin, bytes })
    }
}

impl TaskCoordinates {
    fn require_definition(&self, conn: &Connection) -> Result<(), StoreError> {
        require_reference(
            conn,
            "workflow_version",
            &self.workflow_version,
            "content_hash",
            self.definition,
        )
    }
}

impl WorkflowTaskBinding {
    pub(super) fn read_inputs(
        self,
        conn: &Connection,
        config: &StoreConfig,
    ) -> Result<WorkerWorkflowTask, StoreError> {
        let definition = self.read_definition(conn, config, MAX_FRAME_BYTES)?;
        let unavailable =
            || StoreError::EvidenceUnavailable("pinned task inputs unavailable".to_owned());
        let node = verify_task_node(&definition, &self.node_id, self.step_attempt)?;
        let inputs = node
            .get("inputs")
            .filter(|inputs| inputs.is_object())
            .cloned()
            .ok_or_else(unavailable)?;
        let entry_skill = self
            .committed_plan
            .map(|plan| plan.read_entry_skill((conn, config), &self.coordinates, node))
            .transpose()?;
        let sequence = if is_native_sequence(&definition, node, entry_skill.as_ref()) {
            let (queued_task_revision, queued_step_revision) = conn.query_row(
                "SELECT t.revision,s.revision FROM tasks t JOIN step_instances s USING(step_id,run_id)
                 WHERE t.task_id=?1 AND s.step_id=?2 AND s.run_id=?3 AND t.state='queued' AND s.state='queued'",
                params![self.coordinates.task.to_string(), self.coordinates.step.to_string(), self.coordinates.run.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            Some(NativeSequence {
                definition,
                queued_task_revision,
                queued_step_revision,
            })
        } else {
            None
        };
        Ok(WorkerWorkflowTask {
            coordinates: self.coordinates,
            inputs,
            entry_skill,
            sequence,
        })
    }

    pub(super) fn read_output_contract(
        &self,
        conn: &Connection,
        config: &StoreConfig,
        task: &WorkerWorkflowTask,
    ) -> Result<WorkerOutputContract, StoreError> {
        let unavailable =
            || StoreError::EvidenceUnavailable("pinned worker output contract unavailable".into());
        if self.coordinates != task.coordinates {
            return Err(unavailable());
        }
        let definition = self.read_definition(conn, config, MAX_FRAME_BYTES)?;
        let node = verify_task_node(&definition, &self.node_id, self.step_attempt)?;
        let plan = self.committed_plan.as_ref().ok_or_else(unavailable)?;
        let project = plan.project_id.parse()?;
        let role = plan.resolve_role((conn, config), &self.coordinates, node)?;
        let role_hash = role.content_hash;
        let (contract, profile) = role.read_pinned_entry_contract(conn, config, project)?;
        let pin = role.pinned_entry_skill(conn, project, &plan.role_version_id)?;
        let skill = task.entry_skill().ok_or_else(unavailable)?;
        if skill.pin() != &pin {
            return Err(unavailable());
        }
        let bytes =
            read_verified_evidence_bytes_bounded(conn, config, pin.content_hash, MAX_FRAME_BYTES)?;
        if bytes.as_slice() != skill.bytes() {
            return Err(unavailable());
        }
        Ok(WorkerOutputContract {
            pin: contract,
            profile,
            project,
            node_id: self.node_id.clone(),
            plan_hash: parse_hash(&plan.bundle_hash)?,
            role_hash,
        })
    }

    pub(super) fn require_output_contract_pins(
        &self,
        conn: &Connection,
        task: &WorkerWorkflowTask,
        contract: &WorkerOutputContract,
    ) -> Result<(), StoreError> {
        let unavailable =
            || StoreError::EvidenceUnavailable("pinned worker output contract unavailable".into());
        let plan = self.committed_plan.as_ref().ok_or_else(unavailable)?;
        let skill = task.entry_skill().ok_or_else(unavailable)?.pin();
        require_run_manifest(conn, &task.run_id().to_string(), contract.plan_hash)?;
        require_registry_version(conn, &plan.role_version_id, contract.role_hash, true)?;
        for pin in [skill, &contract.pin] {
            require_registry_version(
                conn,
                pin.registry_version_id.as_str(),
                pin.content_hash,
                true,
            )?;
        }
        Ok(())
    }

    fn read_definition(
        &self,
        conn: &Connection,
        config: &StoreConfig,
        max_bytes: usize,
    ) -> Result<Value, StoreError> {
        self.coordinates.require_definition(conn)?;
        let bytes = read_verified_evidence_bytes_bounded(
            conn,
            config,
            self.coordinates.definition,
            max_bytes,
        )?;
        let unavailable =
            || StoreError::EvidenceUnavailable("pinned task inputs unavailable".to_owned());
        let source = std::str::from_utf8(&bytes).map_err(|_| unavailable())?;
        from_json_str_strict(source).map_err(|_| unavailable())
    }
}

fn is_native_sequence(definition: &Value, node: &Value, skill: Option<&WorkerEntrySkill>) -> bool {
    let Some([child]) = definition
        .pointer("/body/steps")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
    else {
        return false;
    };
    if definition.pointer("/body/kind").and_then(Value::as_str) != Some("sequence")
        || child != node
        || node.get("task_type").and_then(Value::as_str) != Some("execute_skill")
        || node.get("max_attempts").and_then(Value::as_u64) != Some(1)
    {
        return false;
    }
    let Some(skill) = skill.and_then(|skill| serde_json::from_slice::<Value>(skill.bytes()).ok())
    else {
        return false;
    };
    skill.get("schema_version").and_then(Value::as_str) == Some("unleash.skill.v2")
        && skill.get("native_executor")
            == Some(&serde_json::json!({"kind":"json_sha256","version":1}))
        && skill
            .pointer("/contract/rules")
            .and_then(Value::as_array)
            .is_some_and(|rules| {
                rules
                    .iter()
                    .any(|rule| rule.get("phase").and_then(Value::as_str) == Some("completion"))
            })
}

pub(super) fn read_binding(
    conn: &Connection,
    invocation: InvocationId,
) -> Result<Option<WorkflowTaskBinding>, StoreError> {
    let invocation = invocation.to_string();
    let has_workflow_coordinates: bool = conn.query_row(
        "SELECT task_id IS NOT NULL OR run_id IS NOT NULL OR step_id IS NOT NULL
           FROM invocations WHERE invocation_id=?1",
        [&invocation],
        |row| row.get(0),
    )?;
    if !has_workflow_coordinates {
        return Ok(None);
    }

    // The queue event ties the invocation to its assigned task. The activation
    // supplies the original definition digest, even after a new publication.
    // The plan hash and assigned role also bind the inventory read before the lease.
    let (run, step, task, version, definition, contract, node_id, step_attempt, plan) = conn
        .query_row(
            "SELECT r.run_id,s.step_id,t.task_id,v.workflow_version_id,v.content_hash,
                    t.contract_version_id,s.definition_node_id,s.step_attempt,
                    r.mission_id,m.project_id,r.effective_bundle_hash,
                    t.scope_id,t.scope_revision,b.role_version_id
               FROM invocations i
               JOIN tasks t ON t.task_id=i.task_id AND t.run_id=i.run_id AND t.step_id=i.step_id
               JOIN step_instances s ON s.step_id=t.step_id AND s.run_id=t.run_id
               JOIN workflow_runs r ON r.run_id=t.run_id AND r.mission_id=t.mission_id
               JOIN missions m ON m.mission_id=r.mission_id
               JOIN agents a ON a.agent_id=i.agent_id AND a.project_id=m.project_id
               JOIN workflow_versions v ON v.workflow_version_id=r.workflow_version_id
               JOIN effective_bundles b ON b.bundle_hash=i.effective_bundle_hash
                   AND b.workflow_version_id=v.workflow_version_id
                   AND b.scope_id=t.scope_id AND b.scope_revision=t.scope_revision
               JOIN events activated ON activated.event_id=i.trigger_event_id
                   AND activated.event_type='NodeActivated' AND activated.payload_state='full'
                   AND activated.aggregate_type='workflow_run' AND activated.aggregate_id=r.run_id
                   AND activated.project_id=m.project_id
                   AND json_extract(activated.payload_json,'$.run_id')=r.run_id
                   AND json_extract(activated.payload_json,'$.step_id')=s.step_id
                   AND json_extract(activated.payload_json,'$.task_id')=t.task_id
                   AND json_extract(activated.payload_json,'$.definition_node_id')=s.definition_node_id
                   AND json_extract(activated.payload_json,'$.step_attempt')=s.step_attempt
                   AND json_extract(activated.payload_json,'$.workflow_version_id')=v.workflow_version_id
                   AND json_extract(activated.payload_json,'$.definition_hash')=v.content_hash
              WHERE i.invocation_id=?1 AND EXISTS (
                  SELECT 1 FROM events queued
                   WHERE queued.aggregate_type='invocation' AND queued.aggregate_id=i.invocation_id
                     AND queued.aggregate_revision=1 AND queued.event_type='InvocationQueued'
                     AND queued.payload_state='full' AND queued.project_id=m.project_id
                     AND json_extract(queued.payload_json,'$.task_id')=t.task_id
                     AND json_extract(queued.payload_json,'$.run_id')=r.run_id
                     AND json_extract(queued.payload_json,'$.step_id')=s.step_id
                     AND json_extract(queued.payload_json,'$.agent_id')=i.agent_id
                     AND json_extract(queued.payload_json,'$.session_id')=i.session_id
                     AND json_extract(queued.payload_json,'$.trigger_event_id')=i.trigger_event_id
                     AND json_extract(queued.payload_json,'$.effective_bundle_hash')=b.bundle_hash)",
            [&invocation],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, u32>(7)?,
                    CommittedTaskPlan {
                        mission_id: row.get(8)?,
                        project_id: row.get(9)?,
                        bundle_hash: row.get(10)?,
                        scope_id: row.get(11)?,
                        scope_revision: row.get(12)?,
                        role_version_id: row.get(13)?,
                    },
                ))
            },
        )
        .optional()?
        .ok_or_else(|| {
            StoreError::EvidenceUnavailable("admitted invocation task binding unavailable".to_owned())
        })?;
    let coordinates = TaskCoordinates {
        run: run.parse()?,
        step: step.parse()?,
        task: task.parse()?,
        workflow_version: version,
        definition: parse_hash(&definition)?,
        contract_version: contract,
    };
    coordinates.require_definition(conn)?;
    let committed_plan = has_committed_plan(conn, &run)?.then_some(plan);
    Ok(Some(WorkflowTaskBinding {
        coordinates,
        node_id,
        step_attempt,
        committed_plan,
    }))
}

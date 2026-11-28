//! Literal task inputs from the workflow version retained by an admitted invocation.

use std::fmt;

use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;
use unleash_domain::{InvocationId, RunId, Sha256Digest, StepId, TaskId};
use unleash_protocol::{MAX_FRAME_BYTES, from_json_str_strict};

use crate::objects::read_verified_evidence_bytes_bounded;
use crate::workflow_activation::verify_task_node;
use crate::workflow_run_plan::{parse_hash, require_reference};
use crate::{StoreConfig, StoreError};

/// Exact workflow task and literal inputs of an admitted invocation (REQ-WF-001/002).
#[derive(Clone)]
pub struct WorkerWorkflowTask {
    coordinates: TaskCoordinates,
    inputs: Value,
}

impl WorkerWorkflowTask {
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

#[derive(Clone)]
struct TaskCoordinates {
    run: RunId,
    step: StepId,
    task: TaskId,
    workflow_version: String,
    definition: Sha256Digest,
    contract_version: String,
}

pub(super) struct WorkflowTaskBinding {
    coordinates: TaskCoordinates,
    node_id: String,
    step_attempt: u32,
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
        self.coordinates.require_definition(conn)?;
        let bytes = read_verified_evidence_bytes_bounded(
            conn,
            config,
            self.coordinates.definition,
            MAX_FRAME_BYTES,
        )?;
        let unavailable = || {
            StoreError::EvidenceUnavailable("pinned task inputs unavailable".to_owned())
        };
        let source = std::str::from_utf8(&bytes).map_err(|_| unavailable())?;
        let definition: Value = from_json_str_strict(source).map_err(|_| unavailable())?;
        let node = verify_task_node(&definition, &self.node_id, self.step_attempt)?;
        let inputs = node
            .get("inputs")
            .filter(|inputs| inputs.is_object())
            .cloned()
            .ok_or_else(unavailable)?;
        Ok(WorkerWorkflowTask {
            coordinates: self.coordinates,
            inputs,
        })
    }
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
    let (run, step, task, version, definition, contract, node_id, step_attempt) = conn
        .query_row(
            "SELECT r.run_id,s.step_id,t.task_id,v.workflow_version_id,v.content_hash,
                    t.contract_version_id,s.definition_node_id,s.step_attempt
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
    Ok(Some(WorkflowTaskBinding {
        coordinates,
        node_id,
        step_attempt,
    }))
}

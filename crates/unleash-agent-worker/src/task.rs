// SPDX-License-Identifier: Apache-2.0
//! Pinned workflow task and acknowledgement on the private worker channel.

use std::fmt;
use std::io::Read;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};
use unleash_domain::{RunId, Sha256Digest, StepId, TaskId};
use unleash_protocol::{canonical_sha256, from_json_str_strict, read_frame};

use super::{
    WorkerBinding, WorkerChannelError, WorkerReply, WorkerReplyKind, WorkerSkillAcknowledgement,
    WorkerSkillDigests, WorkerWireVersion,
};

/// Immutable task input supplied with a workflow permit.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerTask {
    run_id: RunId,
    step_id: StepId,
    task_id: TaskId,
    workflow_version_id: String,
    definition_hash: Sha256Digest,
    contract_version_id: String,
    inputs: Map<String, Value>,
}

impl WorkerTask {
    /// Copy the exact task and literal inputs retained for this attempt.
    pub fn new(
        run_id: RunId,
        step_id: StepId,
        task_id: TaskId,
        workflow_version_id: &str,
        definition_hash: Sha256Digest,
        contract_version_id: &str,
        inputs: Map<String, Value>,
    ) -> Self {
        Self {
            run_id,
            step_id,
            task_id,
            workflow_version_id: workflow_version_id.to_owned(),
            definition_hash,
            contract_version_id: contract_version_id.to_owned(),
            inputs,
        }
    }

    /// Verify the task coordinates and compute the digest of its canonical JSON.
    ///
    /// # Errors
    /// Refuses missing coordinates or inputs that cannot be canonicalized.
    pub fn digest(&self) -> Result<Sha256Digest, WorkerChannelError> {
        if self.run_id.as_uuid().is_nil()
            || self.step_id.as_uuid().is_nil()
            || self.task_id.as_uuid().is_nil()
            || self.workflow_version_id.trim().is_empty()
            || self.contract_version_id.trim().is_empty()
        {
            return Err(WorkerChannelError::Message);
        }
        canonical_sha256(self).map_err(|_| WorkerChannelError::Message)
    }

    pub(super) fn inputs_digest(&self) -> Result<Sha256Digest, WorkerChannelError> {
        canonical_sha256(&self.inputs).map_err(|_| WorkerChannelError::Message)
    }
}

impl fmt::Debug for WorkerTask {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("WorkerTask").finish_non_exhaustive()
    }
}

/// Permit carrying the pinned task and the exact binding confirmed at readiness.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerTaskPermit {
    /// Required private channel version.
    pub wire_version: WorkerWireVersion,
    /// Same coordinates as the bootstrap.
    pub binding: WorkerBinding,
    /// Immutable work retained by the daemon for this attempt.
    pub workflow_task: WorkerTask,
}

/// Activation acknowledgement from the child that received a task.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerTaskAcknowledgement {
    wire_version: WorkerWireVersion,
    kind: WorkerReplyKind,
    pid: u32,
    binding: WorkerBinding,
    workflow_task_digest: Sha256Digest,
}

/// Reply to a permit sent by the owning daemon.
#[derive(Debug, Deserialize, Serialize)]
#[serde(untagged)]
pub enum WorkerActivationReply {
    /// Activation and digests of the received task and entry skill pin.
    Skill(WorkerSkillAcknowledgement),
    /// V2 activation and digest of the work actually received.
    Task(WorkerTaskAcknowledgement),
    /// Original V1 activation reply.
    Ordinary(WorkerReply),
}

impl WorkerActivationReply {
    pub(super) fn with_task(reply: WorkerReply, digest: Sha256Digest) -> Self {
        Self::Task(WorkerTaskAcknowledgement {
            wire_version: reply.wire_version,
            kind: reply.kind,
            pid: reply.pid,
            binding: reply.binding,
            workflow_task_digest: digest,
        })
    }

    /// Confirm V1 or V2 activation by the same child, including the task digest for V2.
    pub fn confirm(
        self,
        ready: &WorkerReply,
        expected_task_digest: Option<Sha256Digest>,
    ) -> Option<WorkerReply> {
        let (reply, task_digest) = match self {
            Self::Skill(_) => return None,
            Self::Task(task) => (
                WorkerReply {
                    wire_version: task.wire_version,
                    kind: task.kind,
                    pid: task.pid,
                    binding: task.binding,
                },
                Some(task.workflow_task_digest),
            ),
            Self::Ordinary(reply) => (reply, None),
        };
        if !reply.confirms_ready(ready) {
            return None;
        }
        match (reply.wire_version, task_digest, expected_task_digest) {
            (WorkerWireVersion::V1, None, None) => Some(reply),
            (WorkerWireVersion::V2, Some(observed), Some(expected)) if observed == expected => {
                Some(reply)
            }
            _ => None,
        }
    }

    /// Confirm V3 or V4 skill activation against both digests from the permit that was sent.
    pub fn confirm_skill(
        self,
        ready: &WorkerReply,
        expected: WorkerSkillDigests,
    ) -> Option<WorkerReply> {
        match self {
            Self::Skill(reply) => reply.confirm(ready, expected),
            Self::Task(_) | Self::Ordinary(_) => None,
        }
    }
}

pub(super) fn receive_permit<T: DeserializeOwned>(
    reader: &mut impl Read,
) -> Result<Option<T>, WorkerChannelError> {
    let Some(frame) = read_frame(reader).map_err(|_| WorkerChannelError::Frame)? else {
        return Ok(None);
    };
    let json = std::str::from_utf8(&frame).map_err(|_| WorkerChannelError::Message)?;
    from_json_str_strict(json)
        .map(Some)
        .map_err(|_| WorkerChannelError::Message)
}

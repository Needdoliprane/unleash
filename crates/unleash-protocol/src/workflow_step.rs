// SPDX-License-Identifier: Apache-2.0
//! Closed wire observations of the durable activations of an engaged workflow.

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use unleash_domain::{IterationId, Revision, RunState, StepId, StepState};

use crate::wire_object::{MAX_WIRE_REVISION, WireObject};

/// Maximum number of durable activations included in one `GetRun` snapshot.
pub const MAX_RUN_STEP_PROJECTIONS: u16 = 1000;

/// One durable activation, with its exact immutable definition coordinates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(try_from = "WireObject<RawWorkflowStepProjection>")]
pub struct WorkflowStepProjection {
    /// Durable activation identity, also used by workers, actions and tasks.
    #[ts(type = "string")]
    pub step_id: StepId,
    /// Node identity in the exact workflow definition engaged by the run.
    pub definition_node_id: String,
    /// Durable loop iteration owning this activation, when one exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(type = "string | null", optional)]
    pub iteration_id: Option<IterationId>,
    /// Canonical logical indices of the nested iterations.
    pub iteration_vector: Vec<u32>,
    /// Logical step attempt, distinct from a process attempt.
    pub step_attempt: u32,
    /// State read from the durable activation, without inference from the run state.
    #[ts(
        type = "\"ready\" | \"queued\" | \"running\" | \"waiting_evidence\" | \"awaiting_decision\" | \"blocked\" | \"succeeded\" | \"failed\" | \"cancelled\""
    )]
    pub state: StepState,
    /// Revision of this activation in the same snapshot as the run.
    #[ts(type = "number")]
    pub revision: Revision,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWorkflowStepProjection {
    step_id: StepId,
    definition_node_id: String,
    #[serde(default)]
    iteration_id: Option<IterationId>,
    iteration_vector: Vec<u32>,
    step_attempt: u32,
    state: StepState,
    revision: Revision,
}

impl WorkflowStepProjection {
    /// Checks exact JSON integer bounds and the durable activation coordinates.
    ///
    /// # Errors
    /// Refuses nil identifiers, an empty node identity, a zero attempt or an inexact revision.
    pub fn validate_wire(&self) -> Result<(), &'static str> {
        if self.step_id.as_uuid().is_nil()
            || self.iteration_id.is_some_and(|id| id.as_uuid().is_nil())
        {
            return Err("step and iteration identifiers must be non-nil");
        }
        if self.definition_node_id.trim().is_empty() {
            return Err("definition_node_id must not be empty");
        }
        if self.step_attempt == 0 {
            return Err("step_attempt must be at least one");
        }
        if self.revision.as_u64() > MAX_WIRE_REVISION {
            return Err("revision must be at most 2^53 - 1");
        }
        Ok(())
    }
}

impl TryFrom<WireObject<RawWorkflowStepProjection>> for WorkflowStepProjection {
    type Error = &'static str;

    fn try_from(
        WireObject(raw): WireObject<RawWorkflowStepProjection>,
    ) -> Result<Self, Self::Error> {
        let value = Self {
            step_id: raw.step_id,
            definition_node_id: raw.definition_node_id,
            iteration_id: raw.iteration_id,
            iteration_vector: raw.iteration_vector,
            step_attempt: raw.step_attempt,
            state: raw.state,
            revision: raw.revision,
        };
        value.validate_wire()?;
        Ok(value)
    }
}

/// Coverage of the durable step instances included in `GetRun`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct WorkflowStepsCoverage {
    /// Whether every durable activation of this run was included.
    pub status: WorkflowStepsCoverageStatus,
    /// Fixed maximum size of the activation projection.
    #[serde(deserialize_with = "projection_limit")]
    pub limit: u16,
}

fn projection_limit<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u16, D::Error> {
    let limit = u16::deserialize(deserializer)?;
    if limit != MAX_RUN_STEP_PROJECTIONS {
        return Err(serde::de::Error::custom(
            "step projection limit must be 1000",
        ));
    }
    Ok(limit)
}

/// Completeness of the activation projection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowStepsCoverageStatus {
    /// All durable activations were included in the snapshot.
    Complete,
    /// Additional durable activations exist beyond the projection bound.
    Truncated,
}

/// Durable terminal observation for a local entry that did not create an activation.
///
/// The identity belongs to the event ledger. It is never presented as a step identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(try_from = "WireObject<RawWorkflowTerminalObservation>")]
pub struct WorkflowTerminalObservation {
    /// Identity of the retained observation event.
    #[ts(type = "string")]
    pub event_id: uuid::Uuid,
    /// Canonical event type.
    pub event_type: WorkflowTerminalEventType,
    /// Node explicitly named by the retained terminal event.
    pub definition_node_id: String,
    /// Run outcome explicitly retained in this event.
    #[ts(type = "\"cancelled\" | \"succeeded\" | \"failed\"")]
    pub state: RunState,
    /// Timestamp at which the event was observed, in Unix milliseconds.
    #[ts(type = "number")]
    pub observed_at_ms: i64,
    /// Aggregate revision carried by the observation event.
    #[ts(type = "number")]
    pub revision: Revision,
    /// Machine-readable error code retained by a failing local entry.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub code: Option<String>,
    /// Inert diagnostic text retained by the local entry.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub message: Option<String>,
}

/// Terminal event types eligible for a node observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
pub enum WorkflowTerminalEventType {
    /// The harness durably terminated this run.
    RunTerminated,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWorkflowTerminalObservation {
    event_id: uuid::Uuid,
    event_type: WorkflowTerminalEventType,
    definition_node_id: String,
    state: RunState,
    observed_at_ms: i64,
    revision: Revision,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

impl WorkflowTerminalObservation {
    /// Checks the identity, terminal outcome and exact revision of the retained observation.
    ///
    /// # Errors
    /// Refuses a nil event, an empty node identity, a nonterminal outcome or an inexact revision.
    pub fn validate_wire(&self) -> Result<(), &'static str> {
        if self.event_id.is_nil() || self.definition_node_id.trim().is_empty() {
            return Err("terminal observation requires a non-nil event and a node identity");
        }
        if !self.state.is_terminal() {
            return Err("terminal observation requires a terminal run state");
        }
        if self.revision.as_u64() > MAX_WIRE_REVISION {
            return Err("revision must be at most 2^53 - 1");
        }
        Ok(())
    }
}

impl TryFrom<WireObject<RawWorkflowTerminalObservation>> for WorkflowTerminalObservation {
    type Error = &'static str;

    fn try_from(
        WireObject(raw): WireObject<RawWorkflowTerminalObservation>,
    ) -> Result<Self, Self::Error> {
        let value = Self {
            event_id: raw.event_id,
            event_type: raw.event_type,
            definition_node_id: raw.definition_node_id,
            state: raw.state,
            observed_at_ms: raw.observed_at_ms,
            revision: raw.revision,
            code: raw.code,
            message: raw.message,
        };
        value.validate_wire()?;
        Ok(value)
    }
}

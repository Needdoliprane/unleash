// SPDX-License-Identifier: Apache-2.0
//! Read-only action coordinates offered by the workflow editor (`REQ-COMP-003`).

use serde::{Deserialize, Deserializer, Serialize};
use ts_rs::TS;

use crate::MAX_WIRE_REVISION;

/// Support established by the daemon, distinct from an authorization or a run result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowActionExecutionSupport {
    /// Exact operation qualified by the local replay capability and implementation checks.
    QualifiedLocalReplay,
    /// Recognized for publication, without qualification on the local replay path.
    PublicationOnly,
    /// Recognized operation whose replay implementation is unavailable.
    Unavailable,
}

/// Descriptive catalogue entry, independent of any existing draft or client JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(try_from = "RawWorkflowActionCatalogueEntry")]
pub struct WorkflowActionCatalogueEntry {
    /// Exact operation identifier from the publication authority.
    pub operation_id: String,
    /// Exact available version, in the interoperable wire integer range.
    #[ts(type = "number")]
    pub operation_version: u64,
    /// Qualification on the daemon's existing execution path.
    pub execution_support: WorkflowActionExecutionSupport,
    /// Observed implementation restriction, present only for `unavailable`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub unavailable_reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWorkflowActionCatalogueEntry {
    operation_id: String,
    operation_version: u64,
    execution_support: WorkflowActionExecutionSupport,
    #[serde(default, deserialize_with = "present_reason")]
    unavailable_reason: Option<String>,
}

fn present_reason<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}

impl TryFrom<RawWorkflowActionCatalogueEntry> for WorkflowActionCatalogueEntry {
    type Error = &'static str;

    fn try_from(raw: RawWorkflowActionCatalogueEntry) -> Result<Self, Self::Error> {
        if raw.operation_id.is_empty()
            || raw.operation_id.len() > 512
            || !raw
                .operation_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
            || raw.operation_version == 0
            || raw.operation_version > MAX_WIRE_REVISION
        {
            return Err("invalid action catalogue coordinates");
        }
        match (&raw.execution_support, &raw.unavailable_reason) {
            (WorkflowActionExecutionSupport::Unavailable, Some(reason))
                if !reason.trim().is_empty() => {}
            (WorkflowActionExecutionSupport::Unavailable, _) | (_, Some(_)) => {
                return Err("unavailable support requires its implementation restriction");
            }
            (_, None) => {}
        }
        Ok(Self {
            operation_id: raw.operation_id,
            operation_version: raw.operation_version,
            execution_support: raw.execution_support,
            unavailable_reason: raw.unavailable_reason,
        })
    }
}

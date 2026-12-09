// SPDX-License-Identifier: Apache-2.0
//! Wire arguments and report projection for F006 workflow validation.

use std::collections::BTreeSet;

use serde::{Deserialize, Deserializer, Serialize, de};
use unleash_domain::{DraftId, ProjectId, Revision, Sha256Digest};
use uuid::Uuid;

use crate::wire_object::{MAX_WIRE_REVISION, WireObject};

/// Exact reference to a retained workflow catalogue manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "WireObject<RawCatalogueSnapshotRef>")]
pub struct WorkflowCatalogueSnapshotRef {
    /// Version of the catalogue reference, currently 1.
    pub schema_version: u8,
    /// SHA-256 of the canonical manifest.
    pub digest: Sha256Digest,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCatalogueSnapshotRef {
    #[serde(deserialize_with = "version_one")]
    schema_version: u8,
    #[serde(deserialize_with = "wire_sha256")]
    digest: Sha256Digest,
}

impl From<WireObject<RawCatalogueSnapshotRef>> for WorkflowCatalogueSnapshotRef {
    fn from(WireObject(raw): WireObject<RawCatalogueSnapshotRef>) -> Self {
        Self {
            schema_version: raw.schema_version,
            digest: raw.digest,
        }
    }
}

/// Closed arguments of `ValidateWorkflowDraft`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "WireObject<RawValidateWorkflowDraft>")]
pub struct ValidateWorkflowDraftPayload {
    /// Draft in the envelope's project.
    pub draft_id: DraftId,
    /// Exact revision to validate.
    pub draft_revision: Revision,
    /// Retained catalogue to resolve, or explicit null to capture the applicable catalogue.
    pub catalogue_snapshot_ref: Option<WorkflowCatalogueSnapshotRef>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawValidateWorkflowDraft {
    draft_id: DraftId,
    #[serde(deserialize_with = "positive_revision")]
    draft_revision: Revision,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    catalogue_snapshot_ref: Option<WorkflowCatalogueSnapshotRef>,
}

impl From<WireObject<RawValidateWorkflowDraft>> for ValidateWorkflowDraftPayload {
    fn from(WireObject(raw): WireObject<RawValidateWorkflowDraft>) -> Self {
        Self {
            draft_id: raw.draft_id,
            draft_revision: raw.draft_revision,
            catalogue_snapshot_ref: raw.catalogue_snapshot_ref,
        }
    }
}

/// Closed arguments of `GetWorkflowValidation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "WireObject<RawGetWorkflowValidation>")]
pub struct GetWorkflowValidationPayload {
    /// Report in the envelope's project.
    pub validation_report_id: Uuid,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawGetWorkflowValidation {
    validation_report_id: Uuid,
}

impl From<WireObject<RawGetWorkflowValidation>> for GetWorkflowValidationPayload {
    fn from(WireObject(raw): WireObject<RawGetWorkflowValidation>) -> Self {
        Self {
            validation_report_id: raw.validation_report_id,
        }
    }
}

/// Workflow format recognized by the compiler.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkflowValidationProfile {
    /// Initial workflow format.
    #[serde(rename = "unleash.workflow.v1")]
    V1,
    /// Workflow format with action nodes.
    #[serde(rename = "unleash.workflow.v1.1")]
    V1_1,
    /// Workflow format with data iteration.
    #[serde(rename = "unleash.workflow.v1.2")]
    V1_2,
}

/// Outcome of compilation, distinct from command receipt state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowValidationStatus {
    /// Compilation established a normalized definition.
    Valid,
    /// Compilation found at least one error.
    Invalid,
}

/// Severity of an individual compiler diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowDiagnosticSeverity {
    /// Prevents a valid report.
    Error,
    /// Warns about a definition without making it invalid.
    Warning,
    /// Provides context about the definition.
    Info,
}

/// Localized diagnostic produced by a compiler pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "WireObject<RawWorkflowDiagnostic>")]
pub struct WorkflowValidationDiagnostic {
    /// Stable diagnostic code.
    pub code: String,
    /// Severity assigned by the compiler.
    pub severity: WorkflowDiagnosticSeverity,
    /// JSON Pointer into the draft. The empty pointer denotes the whole document.
    pub pointer: String,
    /// Human-readable diagnostic message.
    pub message: String,
    /// Validation rule, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    /// Link to the source span, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_span_ref: Option<String>,
    /// Related workflow node identities, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub related_node_ids: Option<Vec<String>>,
    /// Candidate remediation, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWorkflowDiagnostic {
    code: String,
    severity: WorkflowDiagnosticSeverity,
    pointer: String,
    message: String,
    #[serde(default, deserialize_with = "present")]
    rule: Option<String>,
    #[serde(default, deserialize_with = "present")]
    source_span_ref: Option<String>,
    #[serde(default, deserialize_with = "present")]
    related_node_ids: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present")]
    suggestion: Option<String>,
}

impl TryFrom<WireObject<RawWorkflowDiagnostic>> for WorkflowValidationDiagnostic {
    type Error = &'static str;

    fn try_from(WireObject(raw): WireObject<RawWorkflowDiagnostic>) -> Result<Self, Self::Error> {
        if !raw.code.starts_with(|c: char| c.is_ascii_uppercase())
            || !raw.code.bytes().all(|b| b.is_ascii_alphanumeric())
        {
            return Err("invalid workflow diagnostic code");
        }
        if !(raw.pointer.is_empty() || raw.pointer.starts_with('/'))
            || !raw
                .pointer
                .split('~')
                .skip(1)
                .all(|segment| segment.starts_with(['0', '1']))
        {
            return Err("invalid workflow diagnostic pointer");
        }
        let optional_text = [
            raw.rule.as_deref(),
            raw.source_span_ref.as_deref(),
            raw.suggestion.as_deref(),
        ];
        if raw.message.is_empty()
            || optional_text.into_iter().flatten().any(str::is_empty)
            || raw
                .related_node_ids
                .as_ref()
                .is_some_and(|ids| ids.iter().any(String::is_empty) || !unique_strings(ids))
        {
            return Err("invalid workflow diagnostic text or related nodes");
        }
        Ok(Self {
            code: raw.code,
            severity: raw.severity,
            pointer: raw.pointer,
            message: raw.message,
            rule: raw.rule,
            source_span_ref: raw.source_span_ref,
            related_node_ids: raw.related_node_ids,
            suggestion: raw.suggestion,
        })
    }
}

/// Activation bounds and concurrency ceilings established by compilation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "WireObject<RawWorkflowValidationBounds>")]
pub struct WorkflowValidationBounds {
    /// Computed upper bound of activations over the definition.
    pub activation_upper_bound: u32,
    /// Run budget for total step activations.
    pub max_step_activations: u32,
    /// Ceiling of simultaneous agent executions.
    pub max_agent_executions: u8,
    /// Ceiling of simultaneous action executions.
    pub max_concurrent_action_executions: u8,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWorkflowValidationBounds {
    activation_upper_bound: u32,
    max_step_activations: u32,
    max_agent_executions: u8,
    max_concurrent_action_executions: u8,
}

impl TryFrom<WireObject<RawWorkflowValidationBounds>> for WorkflowValidationBounds {
    type Error = &'static str;

    fn try_from(wire: WireObject<RawWorkflowValidationBounds>) -> Result<Self, Self::Error> {
        let WireObject(raw) = wire;
        if !(1..=100_000).contains(&raw.activation_upper_bound)
            || !(1..=100_000).contains(&raw.max_step_activations)
            || raw.max_agent_executions > 50
            || raw.max_concurrent_action_executions > 50
        {
            return Err("workflow validation bounds are out of range");
        }
        Ok(Self {
            activation_upper_bound: raw.activation_upper_bound,
            max_step_activations: raw.max_step_activations,
            max_agent_executions: raw.max_agent_executions,
            max_concurrent_action_executions: raw.max_concurrent_action_executions,
        })
    }
}

/// Immutable report result returned with the query's transactional watermark.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "WireObject<RawWorkflowValidationProjection>")]
pub struct WorkflowValidationProjection {
    /// Version of the report schema, currently 1.
    pub schema_version: u8,
    /// Project that owns the report.
    pub project_id: ProjectId,
    /// Report identity.
    pub validation_report_id: Uuid,
    /// Identity of the validated draft.
    pub draft_id: DraftId,
    /// Exact draft revision validated.
    pub draft_revision: Revision,
    /// SHA-256 of the exact UTF-8 draft bytes validated.
    pub draft_digest: Sha256Digest,
    /// Catalogue retained for this compilation.
    pub catalogue_snapshot_ref: WorkflowCatalogueSnapshotRef,
    /// Version of the compiler that produced the report.
    pub compiler_version: String,
    /// Workflow format determined by compilation, when known.
    pub workflow_profile: Option<WorkflowValidationProfile>,
    /// Compilation outcome.
    pub status: WorkflowValidationStatus,
    /// Diagnostics in compiler order.
    pub diagnostics: Vec<WorkflowValidationDiagnostic>,
    /// Indicates that the retained diagnostics are incomplete.
    pub diagnostics_truncated: bool,
    /// Bounds established by compilation, when known.
    pub bounds: Option<WorkflowValidationBounds>,
    /// Capability identifiers required by the definition, when known.
    pub required_capabilities: Option<Vec<String>>,
    /// Digest of the normalized definition of a valid report.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub normalized_digest: Option<Sha256Digest>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWorkflowValidationProjection {
    #[serde(deserialize_with = "version_one")]
    schema_version: u8,
    project_id: ProjectId,
    validation_report_id: Uuid,
    draft_id: DraftId,
    #[serde(deserialize_with = "positive_revision")]
    draft_revision: Revision,
    #[serde(deserialize_with = "wire_sha256")]
    draft_digest: Sha256Digest,
    catalogue_snapshot_ref: WorkflowCatalogueSnapshotRef,
    compiler_version: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    workflow_profile: Option<WorkflowValidationProfile>,
    status: WorkflowValidationStatus,
    diagnostics: Vec<WorkflowValidationDiagnostic>,
    diagnostics_truncated: bool,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    bounds: Option<WorkflowValidationBounds>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    required_capabilities: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present_sha256")]
    normalized_digest: Option<Sha256Digest>,
}

impl TryFrom<WireObject<RawWorkflowValidationProjection>> for WorkflowValidationProjection {
    type Error = &'static str;

    fn try_from(
        WireObject(raw): WireObject<RawWorkflowValidationProjection>,
    ) -> Result<Self, Self::Error> {
        if !(1..=128).contains(&raw.compiler_version.chars().count()) {
            return Err("invalid workflow compiler version");
        }
        let has_error = raw
            .diagnostics
            .iter()
            .any(|d| d.severity == WorkflowDiagnosticSeverity::Error);
        match raw.status {
            WorkflowValidationStatus::Valid
                if has_error
                    || raw.workflow_profile.is_none()
                    || raw.bounds.is_none()
                    || raw.required_capabilities.is_none()
                    || raw.normalized_digest.is_none() =>
            {
                return Err("valid workflow report lacks its required successful outcome");
            }
            WorkflowValidationStatus::Invalid if !has_error || raw.normalized_digest.is_some() => {
                return Err("invalid workflow report requires an error and no normalized_digest");
            }
            _ => {}
        }
        if raw.workflow_profile == Some(WorkflowValidationProfile::V1)
            && raw.bounds.is_some_and(|bounds| {
                bounds.max_agent_executions == 0 || bounds.max_concurrent_action_executions != 0
            })
        {
            return Err("v1 workflow reports require nonzero agent and zero action ceilings");
        }
        if raw
            .required_capabilities
            .as_ref()
            .is_some_and(|capabilities| {
                !unique_strings(capabilities) || !capabilities.iter().all(|id| is_capability_id(id))
            })
        {
            return Err("invalid workflow capability identifiers");
        }
        Ok(Self {
            schema_version: raw.schema_version,
            project_id: raw.project_id,
            validation_report_id: raw.validation_report_id,
            draft_id: raw.draft_id,
            draft_revision: raw.draft_revision,
            draft_digest: raw.draft_digest,
            catalogue_snapshot_ref: raw.catalogue_snapshot_ref,
            compiler_version: raw.compiler_version,
            workflow_profile: raw.workflow_profile,
            status: raw.status,
            diagnostics: raw.diagnostics,
            diagnostics_truncated: raw.diagnostics_truncated,
            bounds: raw.bounds,
            required_capabilities: raw.required_capabilities,
            normalized_digest: raw.normalized_digest,
        })
    }
}

fn version_one<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u8, D::Error> {
    let version = u8::deserialize(deserializer)?;
    if version != 1 {
        return Err(de::Error::custom("schema_version must be 1"));
    }
    Ok(version)
}

fn positive_revision<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Revision, D::Error> {
    let revision = Revision::deserialize(deserializer)?;
    if !(1..=MAX_WIRE_REVISION).contains(&revision.as_u64()) {
        return Err(de::Error::custom(
            "draft_revision must be from 1 to 2^53 - 1",
        ));
    }
    Ok(revision)
}

pub(crate) fn wire_sha256<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Sha256Digest, D::Error> {
    let prefixed = String::deserialize(deserializer)?;
    let hex = prefixed
        .strip_prefix("sha256:")
        .ok_or_else(|| de::Error::custom("expected an SHA-256 digest with its sha256: prefix"))?;
    Sha256Digest::parse_hex(hex).map_err(de::Error::custom)
}

fn present_sha256<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Sha256Digest>, D::Error> {
    wire_sha256(deserializer).map(Some)
}

fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

fn unique_strings(values: &[String]) -> bool {
    let mut seen = BTreeSet::new();
    values.iter().all(|value| seen.insert(value))
}

fn is_capability_id(value: &str) -> bool {
    value.len() <= 128
        && value.split(['.', '_', '-']).all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

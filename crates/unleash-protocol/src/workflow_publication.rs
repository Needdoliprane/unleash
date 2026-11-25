//! Wire coordinates of the publication of a workflow version.

use serde::{Deserialize, Serialize};
use unleash_domain::{DraftId, Revision, Sha256Digest, ValidationReportId};

/// Largest length, in bytes, of the logical identifier of a published workflow.
pub const MAX_WORKFLOW_ID_LEN: usize = 128;

// IPC/JCS : au-delà, les clients JavaScript ne préservent plus chaque entier.
const MAX_EXACT_JSON_INTEGER: u64 = 9_007_199_254_740_991;

/// Shape or bound defect of a `PublishWorkflowVersion` payload, before any authority decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum PublishWorkflowVersionError {
    /// `draft_revision` is zero or lies beyond the exact integers of the wire form.
    #[error("draft_revision must be an exact integer from 1")]
    InvalidDraftRevision,
    /// `workflow_id` is empty, longer than 128 characters, or departs from its closed pattern.
    #[error(
        "workflow_id must be dot, underscore or dash separated groups of lowercase letters and \
         digits, within 128 characters"
    )]
    InvalidWorkflowId,
}

/// Closed argument object of `PublishWorkflowVersion`.
///
/// Decoding applies the static bounds of the contract. The publication itself is decided by the
/// writer: the valid report, its binding to the draft, the digest and the expected version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawPublication")]
pub struct PublishWorkflowVersionPayload {
    draft_id: DraftId,
    draft_revision: Revision,
    validation_report_id: ValidationReportId,
    normalized_digest: Sha256Digest,
    workflow_id: String,
    expected_previous_version: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPublication {
    draft_id: DraftId,
    draft_revision: Revision,
    validation_report_id: ValidationReportId,
    normalized_digest: Sha256Digest,
    workflow_id: String,
    expected_previous_version: u32,
}

/// Tells whether an identifier is made of non-empty groups of lowercase letters or digits,
/// separated by a dot, an underscore or a dash.
fn is_valid_workflow_id(workflow_id: &str) -> bool {
    workflow_id.len() <= MAX_WORKFLOW_ID_LEN
        && workflow_id.split(['.', '_', '-']).all(|group| {
            !group.is_empty()
                && group
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

impl TryFrom<RawPublication> for PublishWorkflowVersionPayload {
    type Error = PublishWorkflowVersionError;

    fn try_from(raw: RawPublication) -> Result<Self, Self::Error> {
        if !(1..=MAX_EXACT_JSON_INTEGER).contains(&raw.draft_revision.as_u64()) {
            return Err(PublishWorkflowVersionError::InvalidDraftRevision);
        }
        if !is_valid_workflow_id(&raw.workflow_id) {
            return Err(PublishWorkflowVersionError::InvalidWorkflowId);
        }
        Ok(Self {
            draft_id: raw.draft_id,
            draft_revision: raw.draft_revision,
            validation_report_id: raw.validation_report_id,
            normalized_digest: raw.normalized_digest,
            workflow_id: raw.workflow_id,
            expected_previous_version: raw.expected_previous_version,
        })
    }
}

impl PublishWorkflowVersionPayload {
    /// Draft to publish, equal to the aggregate of the command.
    #[must_use]
    pub const fn draft_id(&self) -> DraftId {
        self.draft_id
    }

    /// Revision of the draft covered by the publication.
    #[must_use]
    pub const fn draft_revision(&self) -> Revision {
        self.draft_revision
    }

    /// Report that validated the bytes to publish.
    #[must_use]
    pub const fn validation_report_id(&self) -> ValidationReportId {
        self.validation_report_id
    }

    /// Digest announced for the normalized bytes; the writer compares it with the report.
    #[must_use]
    pub const fn normalized_digest(&self) -> Sha256Digest {
        self.normalized_digest
    }

    /// Logical identifier of the workflow; the normalized document must carry the same.
    #[must_use]
    pub fn workflow_id(&self) -> &str {
        &self.workflow_id
    }

    /// Last number allotted that the caller expects: zero for a first publication.
    #[must_use]
    pub const fn expected_previous_version(&self) -> u32 {
        self.expected_previous_version
    }
}

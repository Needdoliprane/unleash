//! Wire coordinates of a manual workflow draft.

use serde::{Deserialize, Serialize};
use unleash_domain::{DraftId, ProjectId, Revision, Sha256Digest};

/// Largest length, in UTF-8 bytes, of the text of a manual draft.
///
/// The bound counts bytes and not characters: the daemon enforces it after decoding.
pub const MAX_WORKFLOW_DRAFT_BYTES: usize = 1_048_576;

/// Origin of a workflow draft.
///
/// This milestone serves the manual text only. The closed payload of the other variant is
/// described by the contract, but the daemon refuses it until its lineage is defined.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkflowDraftSource {
    /// Manual text, retained as received: possibly empty, incomplete or semantically invalid.
    Text {
        /// Text of the draft.
        text: String,
    },
}

/// Closed argument object of `CreateWorkflowDraft`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateWorkflowDraftPayload {
    /// Origin of the draft.
    pub source: WorkflowDraftSource,
}

/// Closed argument object of `GetWorkflowDraft`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetWorkflowDraftPayload {
    /// Draft in the project identified by the query envelope.
    pub draft_id: DraftId,
}

/// Manual draft read in one project, at one revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowDraftProjection {
    /// Project of the draft.
    pub project_id: ProjectId,
    /// Draft identity.
    pub draft_id: DraftId,
    /// Current revision of the draft.
    pub revision: Revision,
    /// Exact text of the draft, as retained at this revision.
    pub text: String,
    /// SHA-256 of the UTF-8 bytes of the text.
    pub text_hash: Sha256Digest,
}

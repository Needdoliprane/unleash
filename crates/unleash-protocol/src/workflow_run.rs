//! Wire coordinates for preparing, reading and listing workflow runs.

use std::{fmt, marker::PhantomData};

use serde::{Deserialize, Deserializer, Serialize, de};
use unleash_domain::{MissionId, ProjectId, Revision, RunId, RunState, Sha256Digest};

/// Page size retained when `ListRuns` omits `page_size`.
pub const DEFAULT_RUN_PAGE_SIZE: u16 = 50;

/// Largest page size accepted by `ListRuns`.
pub const MAX_RUN_PAGE_SIZE: u16 = 100;

/// Largest length, in bytes, of an `opaque_cursor` of `ListRuns`.
pub const MAX_OPAQUE_CURSOR_LEN: usize = 512;

// The IPC schema bounds revisions to the range of interoperable JSON integers.
const MAX_WIRE_REVISION: u64 = (1_u64 << 53) - 1;

/// Exact published source of an operational run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum CreateRunSource {
    /// A published workflow definition, selected without an alias.
    WorkflowVersion {
        /// Logical identifier in the definition document.
        id: String,
        /// Version in the definition document.
        version: u32,
        /// Digest of the published definition.
        digest: Sha256Digest,
    },
}

/// Purpose of the exposed operational preparation route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CreateRunPurpose {
    /// Prepare a normal run from a published definition.
    Operational,
}

/// Closed argument object for the operational workflow-version path of `CreateRun`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateRunPayload {
    /// Mission that owns the run.
    pub mission_id: MissionId,
    /// Exact published source.
    pub source: CreateRunSource,
    /// Operational purpose.
    pub purpose: CreateRunPurpose,
    /// Optional terminal predecessor selected by the caller.
    pub predecessor_run_id: Option<RunId>,
    /// Shareable reason for the selection.
    pub selection_reason: String,
    /// Digest of the scope manifest retained by the current mission revision.
    pub scope_ref: Sha256Digest,
}

/// Closed argument object for `GetRun`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetRunPayload {
    /// Run in the project identified by the query envelope.
    pub run_id: RunId,
}

/// Shape or bound defect of a `ListRuns` payload, before any authority decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ListRunsPayloadError {
    /// `page_size` lies outside the closed interval from 1 to 100.
    #[error("page_size must be an integer from 1 to 100")]
    InvalidPageSize,
    /// `opaque_cursor` is empty, longer than 512 characters, or holds a character
    /// outside ASCII letters, digits, dashes and underscores.
    #[error("opaque_cursor must hold 1 to 512 ASCII letters, digits, dashes or underscores")]
    InvalidCursor,
}

/// Closed argument object of `ListRuns`.
///
/// Decoding applies the contract bounds: `page_size` from 1 to 100, 50 by default, and an
/// `opaque_cursor` omitted or null for the first page, otherwise 1 to 512 ASCII letters,
/// digits, dashes or underscores. The cursor stays opaque: only the daemon issues and reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawListRuns")]
pub struct ListRunsPayload {
    page_size: u16,
    opaque_cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawListRuns {
    #[serde(default, deserialize_with = "present")]
    page_size: Option<u16>,
    #[serde(default)]
    opaque_cursor: Option<String>,
}

/// Reads a present field and refuses a null one, as the closed schema does.
fn present<'de, D>(deserializer: D) -> Result<Option<u16>, D::Error>
where
    D: Deserializer<'de>,
{
    u16::deserialize(deserializer).map(Some)
}

/// Tells whether a cursor respects the wire charset of `opaque_cursor`.
fn is_well_formed_cursor(cursor: &str) -> bool {
    !cursor.is_empty()
        && cursor.len() <= MAX_OPAQUE_CURSOR_LEN
        && cursor
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

impl TryFrom<RawListRuns> for ListRunsPayload {
    type Error = ListRunsPayloadError;

    fn try_from(raw: RawListRuns) -> Result<Self, Self::Error> {
        let page_size = raw.page_size.unwrap_or(DEFAULT_RUN_PAGE_SIZE);
        if !(1..=MAX_RUN_PAGE_SIZE).contains(&page_size) {
            return Err(ListRunsPayloadError::InvalidPageSize);
        }
        if let Some(cursor) = raw.opaque_cursor.as_deref()
            && !is_well_formed_cursor(cursor)
        {
            return Err(ListRunsPayloadError::InvalidCursor);
        }
        Ok(Self {
            page_size,
            opaque_cursor: raw.opaque_cursor,
        })
    }
}

impl ListRunsPayload {
    /// Requested page size, from 1 to 100.
    #[must_use]
    pub const fn page_size(&self) -> u16 {
        self.page_size
    }

    /// Opaque cursor of the previous page; `None` for the first page.
    #[must_use]
    pub fn opaque_cursor(&self) -> Option<&str> {
        self.opaque_cursor.as_deref()
    }
}

/// Durable purpose of a run, as retained at its creation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunPurpose {
    /// Operational execution of a published version.
    Operational,
    /// Evaluation of a candidate, without operational effect.
    Evaluation,
}

/// A retained run field that cannot appear in a `ListRuns` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum RunListEntryError {
    /// The exact workflow version key is empty.
    #[error("workflow_version_id must not be empty")]
    EmptyWorkflowVersionId,
    /// The revision exceeds the exact JSON integer limit.
    #[error("revision must be at most 2^53 - 1")]
    RevisionOutOfRange,
}

/// Durable run summarized in a `ListRuns` page.
///
/// The version is the one engaged by the run: it never follows an alias and does not change
/// when a later version is published (REQ-WF-001).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "WireObject<RawRunListEntry>")]
pub struct RunListEntry {
    /// Run identity.
    pub run_id: RunId,
    /// Mission owning the run.
    pub mission_id: MissionId,
    /// Exact key of the workflow version engaged by the run.
    pub workflow_version_id: String,
    /// Durable state of the run.
    pub state: RunState,
    /// Current revision of the run.
    pub revision: Revision,
    /// Purpose of the run.
    pub purpose: RunPurpose,
}

impl RunListEntry {
    /// Checks the wire constraints on a run summary's workflow version key and revision.
    ///
    /// # Errors
    /// Refuses an empty workflow version key or a revision above the exact JSON integer limit.
    pub fn validate_wire(&self) -> Result<(), RunListEntryError> {
        if self.workflow_version_id.is_empty() {
            return Err(RunListEntryError::EmptyWorkflowVersionId);
        }
        if self.revision.as_u64() > MAX_WIRE_REVISION {
            return Err(RunListEntryError::RevisionOutOfRange);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRunListEntry {
    run_id: RunId,
    mission_id: MissionId,
    workflow_version_id: String,
    state: RunState,
    revision: Revision,
    purpose: RunPurpose,
}

impl TryFrom<WireObject<RawRunListEntry>> for RunListEntry {
    type Error = RunListEntryError;

    fn try_from(WireObject(entry): WireObject<RawRunListEntry>) -> Result<Self, Self::Error> {
        let entry = Self {
            run_id: entry.run_id,
            mission_id: entry.mission_id,
            workflow_version_id: entry.workflow_version_id,
            state: entry.state,
            revision: entry.revision,
            purpose: entry.purpose,
        };
        entry.validate_wire()?;
        Ok(entry)
    }
}

/// Coverage status of a run page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunCoverageStatus {
    /// The page covers the runs visible at this read, with the indicated pagination.
    Complete,
}

/// Coverage of a run page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "WireObject<RawRunPageCoverage>")]
pub struct RunPageCoverage {
    /// Coverage status.
    pub status: RunCoverageStatus,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRunPageCoverage {
    status: RunCoverageStatus,
}

impl From<WireObject<RawRunPageCoverage>> for RunPageCoverage {
    fn from(WireObject(coverage): WireObject<RawRunPageCoverage>) -> Self {
        Self {
            status: coverage.status,
        }
    }
}

/// Page of the runs of one project returned by `ListRuns`.
///
/// Decoding requires a project, a bounded page, and an explicit `next_cursor`.
/// An empty page terminates the list with a null cursor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "WireObject<RawRunPage>")]
pub struct RunPage {
    /// Project of the read.
    pub project_id: ProjectId,
    /// Visible runs of this page, sorted by ascending run identity.
    pub items: Vec<RunListEntry>,
    /// Opaque cursor of the next page, `None` when no other authorized entry follows.
    pub next_cursor: Option<String>,
    /// Coverage of the page.
    pub coverage: RunPageCoverage,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRunPage {
    project_id: ProjectId,
    items: Vec<RunListEntry>,
    // A deserializer without a default requires the key and accepts an explicit null.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    next_cursor: Option<String>,
    coverage: RunPageCoverage,
}

impl TryFrom<WireObject<RawRunPage>> for RunPage {
    type Error = &'static str;

    fn try_from(WireObject(raw): WireObject<RawRunPage>) -> Result<Self, Self::Error> {
        if raw.project_id.as_uuid().is_nil() {
            return Err("project_id must be non-nil");
        }
        if raw.items.len() > usize::from(MAX_RUN_PAGE_SIZE) {
            return Err("items exceed the ListRuns page size limit");
        }
        if let Some(cursor) = raw.next_cursor.as_deref() {
            if raw.items.is_empty() {
                return Err("next_cursor must be null for an empty page");
            }
            if !is_well_formed_cursor(cursor) {
                return Err("next_cursor must be a valid ListRuns cursor");
            }
        }
        Ok(Self {
            project_id: raw.project_id,
            items: raw.items,
            next_cursor: raw.next_cursor,
            coverage: raw.coverage,
        })
    }
}

// Serde's struct derive also accepts positional sequences. Preserve its field checks
// by decoding through a map before handing the input to the derived DTO.
struct WireObject<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for WireObject<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectVisitor<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> de::Visitor<'de> for ObjectVisitor<T> {
            type Value = WireObject<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a run list object")
            }

            fn visit_map<A: de::MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                T::deserialize(de::value::MapAccessDeserializer::new(map)).map(WireObject)
            }
        }

        deserializer.deserialize_map(ObjectVisitor(PhantomData))
    }
}

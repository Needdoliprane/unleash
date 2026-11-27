//! Drafts created from an exact published workflow version (REQ-COMP-010).

use std::collections::HashSet;

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::Deserialize;
use unleash_domain::{ActorId, DraftId, ProjectId, Revision, Sha256Digest, TimestampMs};
use unleash_protocol::{
    CommandEnvelope, CreateRunSource, ReasonCode, ReceiptState, WorkflowDraftProjection,
};

use super::{CREATE, ensure_creatable, inconsistent_draft, require_project_access};
use crate::commands::{
    AggregateKind, CommandMutation, CommitCommandRequest, CommitOutcome, DaemonStateRow,
    read_daemon_state_conn,
};
use crate::objects::read_verified_object_bytes_conn;
use crate::workflow_run_plan::{parse_hash, require_reference, verify_workflow_version_identity};
use crate::{CallerAuthority, SnapshotProjection, StoreConfig, StoreError, UnleashStore};

pub(super) const SCHEMA_VERSION: i64 = 25;
const OWNER_KIND: &str = AggregateKind::WorkflowDraft.as_str();
const TEXT_FIELD: &str = "text_hash";

/// A project draft and the exact published source from which it was created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DerivedWorkflowDraftProjection {
    /// Draft text and digest at the retained revision.
    pub draft: WorkflowDraftProjection,
    /// Immutable logical identity, version and digest of its source.
    pub source: CreateRunSource,
}

/// Coordinates and authenticated project scope for the common command writer.
#[derive(Debug, Clone)]
pub struct PreparedDerivedWorkflowDraft {
    draft: DraftId,
    project: ProjectId,
    source: CreateRunSource,
    allowed_projects: Option<HashSet<ProjectId>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VersionDraftPayload {
    source: CreateRunSource,
}

impl PreparedDerivedWorkflowDraft {
    pub(super) fn validate_identity(&self, req: &CommitCommandRequest) -> Result<(), StoreError> {
        let envelope = &req.envelope;
        if envelope.command_type != CREATE
            || envelope.aggregate_id != self.draft.as_uuid()
            || self.draft.as_uuid().is_nil()
            || envelope.project_id != Some(self.project)
            || envelope
                .actor_ref
                .as_deref()
                .is_some_and(|actor| actor != req.actor_id.as_str())
            || req.target_aggregate != AggregateKind::WorkflowDraft
            || req.receipt_state != ReceiptState::Completed
            || req.operation_id.is_some()
            || req.result_ref.is_some()
            || req.fence_assertion.is_some()
            || !req.events.is_empty()
            || !req.capacity_reservations.is_empty()
            || !req.budget_reservations.is_empty()
            || decode_source(envelope)? != self.source
        {
            return Err(inconsistent_draft());
        }
        require_project_access(self.project, self.allowed_projects.as_ref(), CREATE)
    }
}

impl UnleashStore {
    /// Creates a project draft from the exact published source in the command envelope.
    ///
    /// The caller and project scope come from the authenticated server session.
    /// The draft owns the verified source bytes in CAS in the transaction of its receipt.
    ///
    /// # Errors
    /// Refuses inconsistent commands, unauthorised projects, unavailable publications and
    /// revision or receipt conflicts.
    pub fn create_workflow_draft_from_version(
        &self,
        envelope: CommandEnvelope,
        caller: CallerAuthority,
        allowed_projects: Option<&HashSet<ProjectId>>,
    ) -> Result<CommitOutcome, StoreError> {
        let prepared = PreparedDerivedWorkflowDraft {
            draft: DraftId::from_uuid(envelope.aggregate_id),
            project: envelope.project_id.ok_or_else(inconsistent_draft)?,
            source: decode_source(&envelope)?,
            allowed_projects: allowed_projects.cloned(),
        };
        self.commit_command(CommitCommandRequest {
            actor_id: caller.actor_id,
            envelope,
            target_aggregate: AggregateKind::WorkflowDraft,
            operation_id: None,
            receipt_state: ReceiptState::Completed,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::CreateWorkflowDraftFromVersion(Box::new(prepared)),
            events: Vec::new(),
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        })
    }

    /// Reads a version-derived draft, its source and its cursor in the same snapshot.
    ///
    /// # Errors
    /// Refuses an unauthorised project, an absent draft or unavailable retained content.
    pub fn get_derived_workflow_draft_snapshot(
        &self,
        draft: DraftId,
        project: ProjectId,
        allowed_projects: Option<&HashSet<ProjectId>>,
    ) -> Result<SnapshotProjection<DerivedWorkflowDraftProjection>, StoreError> {
        require_project_access(project, allowed_projects, "GetWorkflowDraft")?;
        self.project_snapshot(|conn| read_draft(conn, self.config(), draft, project))
    }
}

fn decode_source(envelope: &CommandEnvelope) -> Result<CreateRunSource, StoreError> {
    let payload: VersionDraftPayload =
        serde_json::from_value(serde_json::Value::Object(envelope.payload.clone()))
            .map_err(|_| inconsistent_draft())?;
    let CreateRunSource::WorkflowVersion { id, version, .. } = &payload.source;
    if id.trim().is_empty() || *version == 0 {
        return Err(inconsistent_draft());
    }
    Ok(payload.source)
}

fn hidden_publication() -> StoreError {
    StoreError::NotFound("Version publiée introuvable ou hors périmètre".to_owned())
}

fn hide_unavailable_publication(error: StoreError) -> StoreError {
    match error {
        StoreError::EvidenceUnavailable(_) | StoreError::NotFound(_) => hidden_publication(),
        other => other,
    }
}

struct Publication {
    key: String,
    revoked: bool,
}

impl Publication {
    fn require_reusable(&self) -> Result<(), StoreError> {
        if self.revoked {
            return Err(StoreError::CapabilityDenied {
                reason: ReasonCode::DefinitionRevoked,
                message: "Version de workflow révoquée".to_owned(),
            });
        }
        Ok(())
    }
}

fn resolve_publication(
    conn: &Connection,
    schema_version: i64,
    digest: Sha256Digest,
    allowed_projects: Option<&HashSet<ProjectId>>,
) -> Result<Publication, StoreError> {
    if schema_version < SCHEMA_VERSION {
        return Err(hidden_publication());
    }
    let mut statement = conn.prepare(
        "SELECT v.workflow_version_id,v.publication_project_id,v.visibility='revoked'
         FROM workflow_versions v
         JOIN object_references r ON r.owner_kind='workflow_version'
           AND r.owner_id=v.workflow_version_id AND r.source_field='content_hash'
           AND r.object_hash=v.content_hash AND r.state='live'
         JOIN object_records o ON o.object_hash=r.object_hash AND o.state='live'
         WHERE v.content_hash=?1 AND v.visibility IN ('published','deprecated','revoked')
           AND v.publication_project_id IS NOT NULL",
    )?;
    let rows = statement.query_map([digest.to_string()], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, bool>(2)?,
        ))
    })?;
    let mut selected = None;
    for row in rows {
        let (key, source_project, revoked) = row?;
        let project: ProjectId = source_project.parse()?;
        if allowed_projects.is_some_and(|allowed| !allowed.contains(&project)) {
            continue;
        }
        if selected.replace(Publication { key, revoked }).is_some() {
            return Err(hidden_publication());
        }
    }
    let publication = selected.ok_or_else(hidden_publication)?;
    require_reference(
        conn,
        "workflow_version",
        &publication.key,
        "content_hash",
        digest,
    )
    .map_err(hide_unavailable_publication)?;
    Ok(publication)
}

pub(crate) fn verify_published(
    store: &UnleashStore,
    request: &CommitCommandRequest,
) -> Result<(), StoreError> {
    let CommandMutation::CreateWorkflowDraftFromVersion(prepared) = &request.mutation else {
        return Err(inconsistent_draft());
    };
    let CreateRunSource::WorkflowVersion {
        id,
        version,
        digest,
    } = &prepared.source;
    store.read_snapshot(|conn, _| {
        let daemon = read_daemon_state_conn(conn)?;
        let publication = resolve_publication(
            conn,
            daemon.schema_version,
            *digest,
            prepared.allowed_projects.as_ref(),
        )?;
        verify_workflow_version_identity(conn, store.config(), id, *version, *digest)
            .map_err(hide_unavailable_publication)?;
        publication.require_reusable()
    })
}

pub(crate) fn commit_tx(
    tx: &Transaction<'_>,
    context: (&StoreConfig, &DaemonStateRow, TimestampMs),
    envelope: &CommandEnvelope,
    actor: &ActorId,
    prepared: &PreparedDerivedWorkflowDraft,
) -> Result<Revision, StoreError> {
    let (config, daemon, now) = context;
    let CreateRunSource::WorkflowVersion {
        id,
        version,
        digest,
    } = &prepared.source;
    ensure_creatable(
        tx,
        daemon.schema_version,
        prepared.draft,
        prepared.project,
        envelope.expected_revision,
        envelope.command_id,
    )?;
    // The preflight verified the content identity. Recheck the publication, its status
    // and its live reference under the writer before taking a separate reference.
    let publication = resolve_publication(
        tx,
        daemon.schema_version,
        *digest,
        prepared.allowed_projects.as_ref(),
    )?;
    publication.require_reusable()?;
    let draft_id = prepared.draft.to_string();
    let hash = digest.to_string();
    tx.execute(
        "INSERT INTO workflow_version_drafts
         (draft_id,project_id,workflow_version_id,source_workflow_id,source_version,text_hash,
          revision,created_by_actor,created_at_ms)
         VALUES (?1,?2,?3,?4,?5,?6,1,?7,?8)",
        params![
            draft_id,
            prepared.project.to_string(),
            publication.key,
            id,
            version,
            hash,
            actor.as_str(),
            now.as_i64(),
        ],
    )?;
    tx.execute(
        "INSERT INTO object_references
         (reference_id,object_hash,owner_kind,owner_id,source_field,state)
         VALUES (?1,?2,?3,?4,?5,'live')",
        params![
            config.id_generator.new_uuid().to_string(),
            hash,
            OWNER_KIND,
            draft_id,
            TEXT_FIELD,
        ],
    )?;
    Ok(Revision::new(1))
}

fn read_draft(
    conn: &Connection,
    config: &StoreConfig,
    draft: DraftId,
    project: ProjectId,
) -> Result<DerivedWorkflowDraftProjection, StoreError> {
    let missing =
        || StoreError::NotFound("Brouillon introuvable dans le projet demandé".to_owned());
    if read_daemon_state_conn(conn)?.schema_version < SCHEMA_VERSION {
        return Err(missing());
    }
    let draft_key = draft.to_string();
    let (id, version, hash, revision): (String, u32, String, i64) = conn
        .query_row(
            "SELECT source_workflow_id,source_version,text_hash,revision
             FROM workflow_version_drafts WHERE draft_id=?1 AND project_id=?2",
            params![draft_key, project.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?
        .ok_or_else(missing)?;
    let digest = parse_hash(&hash)?;
    require_reference(conn, OWNER_KIND, &draft_key, TEXT_FIELD, digest)?;
    let bytes = read_verified_object_bytes_conn(conn, config, digest)?;
    let text = String::from_utf8(bytes).map_err(|_| {
        StoreError::InvariantViolation("texte de brouillon stocké non UTF-8".to_owned())
    })?;
    let revision = u64::try_from(revision).map_err(|_| {
        StoreError::InvariantViolation("révision de brouillon stockée négative".to_owned())
    })?;
    Ok(DerivedWorkflowDraftProjection {
        draft: WorkflowDraftProjection {
            project_id: project,
            draft_id: draft,
            revision: Revision::new(revision),
            text,
            text_hash: digest,
        },
        source: CreateRunSource::WorkflowVersion {
            id,
            version,
            digest,
        },
    })
}

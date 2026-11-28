//! Manual workflow drafts: exact text, its digest and its revision (REQ-COMP-010).
//!
//! A draft belongs to one project and is never executable. Its text is retained as the UTF-8
//! bytes received, without analysis or normalization, in the transaction of its receipt.

use std::collections::HashSet;

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use unleash_domain::{ActorId, CommandId, DraftId, ProjectId, Revision, Sha256Digest, TimestampMs};
use unleash_protocol::{
    CommandEnvelope, CreateWorkflowDraftPayload, MAX_WIRE_REVISION, MAX_WORKFLOW_DRAFT_BYTES,
    ReasonCode, SaveWorkflowDraftPayload, WorkflowDraftProjection, WorkflowDraftSource,
};

use crate::StoreError;
use crate::commands::{AggregateKind, CommandMutation, CommitCommandRequest};

pub(crate) mod derived;

const CREATE: &str = "CreateWorkflowDraft";
const SAVE: &str = "SaveWorkflowDraft";

/// Checks that the prepared mutation retains the draft identified by the command.
pub(crate) fn validate_identity(req: &CommitCommandRequest) -> Result<(), StoreError> {
    let envelope = &req.envelope;
    let (operation, draft_id, project_id, text_utf8) = match &req.mutation {
        CommandMutation::CreateWorkflowDraftFromVersion(prepared) => {
            return prepared.validate_identity(req);
        }
        CommandMutation::CreateWorkflowDraft {
            draft_id,
            project_id,
            text_utf8,
        } => (CREATE, draft_id, project_id, text_utf8),
        CommandMutation::SaveWorkflowDraft {
            draft_id,
            project_id,
            text_utf8,
        } => (SAVE, draft_id, project_id, text_utf8),
        _ if matches!(envelope.command_type.as_str(), CREATE | SAVE) => {
            return Err(inconsistent_draft());
        }
        _ => return Ok(()),
    };

    if envelope.command_type != operation
        || envelope.aggregate_id != draft_id.as_uuid()
        || envelope.project_id != Some(*project_id)
        || req.target_aggregate != AggregateKind::WorkflowDraft
        || text_utf8.len() > MAX_WORKFLOW_DRAFT_BYTES
        || (operation == SAVE
            && (draft_id.as_uuid().is_nil()
                || !(1..=MAX_WIRE_REVISION).contains(&envelope.expected_revision.as_u64())))
    {
        return Err(inconsistent_draft());
    }

    let payload = serde_json::Value::Object(envelope.payload.clone());
    let text = if operation == CREATE {
        let payload: CreateWorkflowDraftPayload =
            serde_json::from_value(payload).map_err(|_| inconsistent_draft())?;
        let WorkflowDraftSource::Text { text } = payload.source;
        text
    } else {
        let payload: SaveWorkflowDraftPayload =
            serde_json::from_value(payload).map_err(|_| inconsistent_draft())?;
        payload.text
    };
    if text.as_bytes() != text_utf8 {
        return Err(inconsistent_draft());
    }
    Ok(())
}

fn inconsistent_draft() -> StoreError {
    StoreError::InvalidArgument {
        reason: None,
        message: "Données du brouillon incohérentes avec la commande".to_owned(),
    }
}

/// Manual draft retained by a command, with the exact bytes received.
pub(crate) struct NewWorkflowDraft<'a> {
    /// Identity of the draft, equal to the aggregate of the command.
    pub draft_id: DraftId,
    /// Project of the draft.
    pub project_id: ProjectId,
    /// UTF-8 bytes of the text, neither analysed nor normalised.
    pub text_utf8: &'a [u8],
    /// Authenticated author.
    pub actor_id: &'a ActorId,
    /// Revision announced by the command: zero for a creation.
    pub expected_revision: Revision,
    /// Command retaining the draft.
    pub command_id: CommandId,
}

/// Retains a manual draft and its exact bytes in the transaction of its receipt.
///
/// # Errors
/// Refuses a revision other than the creation one, an already retained identity and a project
/// that does not exist.
pub(crate) fn insert_tx(
    tx: &Transaction<'_>,
    now_ms: TimestampMs,
    schema_version: i64,
    draft: &NewWorkflowDraft<'_>,
) -> Result<Revision, StoreError> {
    ensure_creatable(
        tx,
        schema_version,
        draft.draft_id,
        draft.project_id,
        draft.expected_revision,
        draft.command_id,
    )?;
    // L'empreinte se calcule sur les octets écrits : le texte et son empreinte ne divergent pas.
    let text_hash = Sha256Digest::from_bytes(draft.text_utf8).to_string();
    tx.execute(
        "INSERT INTO workflow_drafts (draft_id,project_id,source_kind,text_hash,text_utf8,
            revision,created_by_actor,created_at_ms,updated_at_ms)
         VALUES (?1,?2,'text',?3,?4,1,?5,?6,?6)",
        params![
            draft.draft_id.to_string(),
            draft.project_id.to_string(),
            text_hash,
            draft.text_utf8,
            draft.actor_id.as_str(),
            now_ms.as_i64()
        ],
    )
    .map_err(StoreError::from_rusqlite)?;
    Ok(Revision::new(1))
}

/// Retient la nouvelle tête du brouillon et ses octets dans la transaction du reçu.
/// Les rapports existants restent attachés à leur révision et à leur digest.
pub(crate) fn save_tx(
    tx: &Transaction<'_>,
    now_ms: TimestampMs,
    envelope: &CommandEnvelope,
    draft: DraftId,
    project: ProjectId,
    text_utf8: &[u8],
) -> Result<Revision, StoreError> {
    let draft = draft.to_string();
    let project = project.to_string();
    let revision: i64 = tx
        .query_row(
            "SELECT revision FROM workflow_drafts WHERE draft_id=?1 AND project_id=?2",
            params![draft, project],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(draft_not_found)?;
    let current_revision = decode_revision(revision)?;
    if current_revision != envelope.expected_revision {
        return Err(StoreError::RevisionConflict {
            current_revision,
            expected_revision: envelope.expected_revision,
            command_id: Some(envelope.command_id),
        });
    }
    if current_revision.as_u64() >= MAX_WIRE_REVISION {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: "Le brouillon a atteint la révision maximale du protocole".to_owned(),
        });
    }
    let next = revision + 1;
    let hash = Sha256Digest::from_bytes(text_utf8).to_string();
    let updated = tx.execute(
        "UPDATE workflow_drafts SET text_utf8=?3,text_hash=?4,revision=?5,updated_at_ms=?6
         WHERE draft_id=?1 AND project_id=?2 AND revision=?7",
        params![
            draft,
            project,
            text_utf8,
            hash,
            next,
            now_ms.as_i64(),
            revision
        ],
    )?;
    if updated != 1 {
        return Err(StoreError::InvariantViolation(
            "mise à jour de brouillon sans ligne correspondante".to_owned(),
        ));
    }
    decode_revision(next)
}

fn ensure_creatable(
    tx: &Transaction<'_>,
    schema_version: i64,
    draft: DraftId,
    project: ProjectId,
    expected_revision: Revision,
    command_id: CommandId,
) -> Result<(), StoreError> {
    crate::commands::ensure_creation_rev(expected_revision, command_id)?;
    let sql = if schema_version >= derived::SCHEMA_VERSION {
        "SELECT EXISTS(SELECT 1 FROM workflow_drafts WHERE draft_id=?1)
             OR EXISTS(SELECT 1 FROM workflow_version_drafts WHERE draft_id=?1)"
    } else {
        "SELECT EXISTS(SELECT 1 FROM workflow_drafts WHERE draft_id=?1)"
    };
    let exists: bool = tx.query_row(sql, [draft.to_string()], |row| row.get(0))?;
    if exists {
        return Err(StoreError::RevisionConflict {
            current_revision: Revision::new(1),
            expected_revision,
            command_id: Some(command_id),
        });
    }
    let project_exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE project_id=?1)",
        [project.to_string()],
        |row| row.get(0),
    )?;
    if !project_exists {
        return Err(StoreError::NotFound(
            "Projet du brouillon introuvable".to_owned(),
        ));
    }
    Ok(())
}

pub(crate) fn require_project_access(
    project: ProjectId,
    allowed_projects: Option<&HashSet<ProjectId>>,
    operation: &str,
) -> Result<(), StoreError> {
    if allowed_projects.is_some_and(|allowed| !allowed.contains(&project)) {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: format!("Projet hors du périmètre autorisé pour {operation}"),
        });
    }
    Ok(())
}

/// Lit un brouillon manuel d'un projet, avec les octets exacts de son texte.
///
/// # Errors
/// Refuse une portée invisible et un brouillon absent du projet demandé.
pub(crate) fn get_conn(
    conn: &Connection,
    draft: DraftId,
    project: ProjectId,
    allowed_projects: Option<&HashSet<ProjectId>>,
) -> Result<WorkflowDraftProjection, StoreError> {
    require_project_access(project, allowed_projects, "GetWorkflowDraft")?;
    let found = conn
        .query_row(
            "SELECT revision,text_hash,text_utf8 FROM workflow_drafts
             WHERE draft_id=?1 AND project_id=?2",
            params![draft.to_string(), project.to_string()],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                ))
            },
        )
        .optional()?;
    let (revision, text_hash, text_utf8) = found.ok_or_else(draft_not_found)?;
    // Le texte rendu et son empreinte sont relus ensemble : ils décrivent la même révision.
    let retained = Sha256Digest::from_bytes(&text_utf8);
    let text_hash: Sha256Digest = text_hash.parse().map_err(|error| {
        StoreError::InvariantViolation(format!("empreinte de brouillon stockée invalide : {error}"))
    })?;
    if retained != text_hash {
        return Err(StoreError::InvariantViolation(
            "empreinte de brouillon stockée incohérente avec son texte".to_owned(),
        ));
    }
    let text = String::from_utf8(text_utf8).map_err(|_| {
        StoreError::InvariantViolation("texte de brouillon stocké non UTF-8".to_owned())
    })?;
    Ok(WorkflowDraftProjection {
        project_id: project,
        draft_id: draft,
        revision: decode_revision(revision)?,
        text,
        text_hash: retained,
    })
}

fn draft_not_found() -> StoreError {
    StoreError::NotFound("Brouillon introuvable dans le projet demandé".to_owned())
}

fn decode_revision(revision: i64) -> Result<Revision, StoreError> {
    u64::try_from(revision).map(Revision::new).map_err(|_| {
        StoreError::InvariantViolation("révision de brouillon stockée négative".to_owned())
    })
}

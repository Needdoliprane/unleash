// SPDX-License-Identifier: Apache-2.0
//! Read model for a prepared or retained workflow run, and the pages that list the runs.

use std::collections::HashSet;
use std::fmt::Display;
use std::str::FromStr;

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::Value;
use unleash_domain::{
    AuthorityGeneration, ProjectId, Revision, RunId, Sequence, Sha256Digest, StreamId,
};
use unleash_protocol::{
    EventCursor, ListRunsPayload, ReasonCode, RunCoverageStatus, RunListEntry, RunPage,
    RunPageCoverage, RunPurpose,
};
use uuid::Uuid;

use unleash_protocol::workflow_step::{
    MAX_RUN_STEP_PROJECTIONS, WorkflowStepProjection, WorkflowStepsCoverage,
    WorkflowStepsCoverageStatus, WorkflowTerminalEventType, WorkflowTerminalObservation,
};

use crate::{DaemonStateRow, StoreConfig, StoreError, commands, workflow_run_plan};

#[path = "workflow_run_step_facts.rs"]
mod step_facts;

/// Durable automation binding metadata associated with an operational run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AutomationRunMetadataProjection {
    /// Pinned automation version identifier.
    pub automation_version_id: String,
    /// Pinned data revision identifier.
    pub data_revision_id: String,
    /// Execution mode (`replay` or `supervised`).
    pub automation_mode: String,
    /// Engaged model policy (`forbidden` or `allowed_bounded`).
    pub model_policy: String,
    /// Pinned driver manifest digest.
    pub driver_manifest_hash: Sha256Digest,
}

/// Durable `for_each` cursor state for a mechanical replay step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ForEachCursorProjection {
    /// Step instance owning the cursor.
    pub step_id: String,
    /// Stable loop activation identifier (`ASTRA-023`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub loop_id: String,
    /// Digest of the pinned input collection.
    pub data_digest: String,
    /// Pinned source data revision reference (`ASTRA-035`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_revision_ref: Option<String>,
    /// Total item count in the collection.
    pub item_count: i64,
    /// Zero-based index of the next pending item.
    pub next_index: i64,
    /// Zero-based index starting the active batch.
    pub batch_start: i64,
    /// Cursor phase (`body` or `after_batch`).
    pub phase: String,
    /// Optional immutable batch item results artifact reference.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_results_ref: Option<String>,
    /// Durable cursor revision.
    pub revision: i64,
}

/// Durable replay worker projection attached to a mechanical run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReplayWorkerProjection {
    /// Replay worker identity.
    pub replay_worker_id: String,
    /// Step instance assigned to this worker.
    pub step_id: String,
    /// Number of admission attempts / resumes on this worker.
    pub attempt_ordinal: i64,
    /// Authority generation of the last activation.
    pub authority_generation: String,
    /// Daemon epoch of the last activation.
    pub daemon_epoch: i64,
    /// Last monotonic lease fence acquired by this worker.
    pub fence: i64,
    /// Durable lifecycle state.
    pub state: String,
    /// Optional durable wait reason when paused/checkpointed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait_reason: Option<String>,
    /// Durable worker revision.
    pub revision: i64,
}

/// Durable mechanical replay action recorded on a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReplayActionProjection {
    /// Retained observed business outputs, including a real report reference when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outputs: Option<Value>,
    /// Explicit AST leaf from the retained dispatch observation, never inferred from an effect key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub definition_node_id: Option<String>,
    /// Action identity.
    pub action_id: String,
    /// Step identity.
    pub step_id: String,
    /// Owning replay worker identity.
    pub replay_worker_id: String,
    /// Operation / action type identifier.
    pub action_type: String,
    /// Idempotency barrier key for duplicate-effect prevention.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_idempotency_key: Option<String>,
    /// Durable action state (`dispatching`, `observed_success`, `outcome_unknown`, etc.).
    pub state: String,
    /// Lease fence under which this action executed.
    pub fence: i64,
    /// Action revision.
    pub revision: i64,
    /// Elapsed milliseconds from retained dispatch to the observed result of this same action.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

/// Durable run coordinates and immutable preparation, read in one snapshot.
#[derive(Debug, Serialize)]
pub struct WorkflowRunProjection {
    /// Run identity.
    pub run_id: RunId,
    /// Project of the owning mission.
    pub project_id: ProjectId,
    /// Owning mission.
    pub mission_id: String,
    /// Exact published workflow version key.
    pub workflow_version_id: String,
    /// Digest of the pinned definition.
    pub definition_hash: Sha256Digest,
    /// Digest of the immutable effective plan.
    pub effective_bundle_hash: Sha256Digest,
    /// Deterministic digest of the prepared run preview (`CDX-UNL-015`), verifiable via
    /// `StartRun.expected_preview_digest`.
    pub preview_digest: Sha256Digest,
    /// Durable state.
    pub state: String,
    /// Current revision.
    pub revision: i64,
    /// Operational or evaluation purpose.
    pub purpose: String,
    /// Retained plan from the preparation writer, when present on the run.
    pub plan: Option<Value>,
    /// Pinned automation run metadata when the run originates from an automation version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub automation: Option<AutomationRunMetadataProjection>,
    /// Exact durable activations, without extrapolating state from the run.
    pub steps: Vec<WorkflowStepProjection>,
    /// Completeness and bound of the included durable activations.
    pub steps_coverage: WorkflowStepsCoverage,
    /// Retained run outcome that explicitly identifies a definition node.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_observation: Option<WorkflowTerminalObservation>,
    /// Durable `for_each` iteration cursors when active on the run.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub for_each_cursors: Vec<ForEachCursorProjection>,
    /// Replay workers attached to the run.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub replay_workers: Vec<ReplayWorkerProjection>,
    /// Replay actions recorded for the run.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub replay_actions: Vec<ReplayActionProjection>,
}

/// Computes the canonical preview digest binding a prepared run to its immutable plan,
/// workflow definition, effective bundle (including pinned inputs) and automation metadata
/// (`CDX-UNL-015`).
///
/// # Errors
/// Returns [`StoreError`] if canonical JSON serialization fails.
pub(crate) fn compute_run_preview_digest(
    workflow_version_id: &str,
    definition_hash: Sha256Digest,
    effective_bundle_hash: Sha256Digest,
    automation: Option<&AutomationRunMetadataProjection>,
) -> Result<Sha256Digest, StoreError> {
    unleash_protocol::canonical_sha256(&serde_json::json!({
        "schema_version": "unleash.run-preview.v1",
        "workflow_version_id": workflow_version_id,
        "definition_hash": definition_hash.as_prefixed_str(),
        "effective_bundle_hash": effective_bundle_hash.as_prefixed_str(),
        "automation": automation,
    }))
    .map_err(StoreError::from)
}

pub(crate) fn get_run_conn(
    conn: &Connection,
    config: &StoreConfig,
    run: RunId,
    project: ProjectId,
    allowed_projects: Option<&HashSet<ProjectId>>,
) -> Result<WorkflowRunProjection, StoreError> {
    if allowed_projects.is_some_and(|allowed| !allowed.contains(&project)) {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: "Projet hors du périmètre autorisé pour GetRun".to_owned(),
        });
    }
    let found = conn
        .query_row(
            "SELECT r.mission_id,r.workflow_version_id,v.content_hash,r.effective_bundle_hash,
                r.state,r.revision,r.purpose
         FROM workflow_runs r
         JOIN missions m ON m.mission_id=r.mission_id
         JOIN workflow_versions v ON v.workflow_version_id=r.workflow_version_id
         WHERE r.run_id=?1 AND m.project_id=?2",
            params![run.to_string(), project.to_string()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, String>(6)?,
                ))
            },
        )
        .optional()?;
    let Some((mission_id, workflow_version_id, definition, bundle, state, revision, purpose)) =
        found
    else {
        return Err(StoreError::NotFound(
            "Run introuvable dans le projet demandé".to_owned(),
        ));
    };
    let definition_hash = workflow_run_plan::parse_hash(&definition)?;
    let effective_bundle_hash = workflow_run_plan::parse_hash(&bundle)?;
    let plan = workflow_run_plan::read_run_manifest(
        conn,
        config,
        &workflow_run_plan::RunManifestTarget {
            run,
            mission: &mission_id,
            version: &workflow_version_id,
            definition_hash,
            bundle_hash: effective_bundle_hash,
        },
    )?;
    let replay = load_replay_run_projection_details(conn, run, project)?;
    let preview_digest = compute_run_preview_digest(
        &workflow_version_id,
        definition_hash,
        effective_bundle_hash,
        replay.automation.as_ref(),
    )?;
    let (mut steps, steps_coverage) = load_step_projection(conn, run)?;
    step_facts::project_facts(conn, run, project, &mut steps)?;
    let terminal_observation = load_terminal_observation(conn, run, project)?;
    Ok(WorkflowRunProjection {
        run_id: run,
        project_id: project,
        mission_id,
        workflow_version_id,
        definition_hash,
        effective_bundle_hash,
        preview_digest,
        state,
        revision,
        purpose,
        plan,
        steps,
        steps_coverage,
        terminal_observation,
        automation: replay.automation,
        for_each_cursors: replay.for_each_cursors,
        replay_workers: replay.replay_workers,
        replay_actions: replay.replay_actions,
    })
}

fn load_step_projection(
    conn: &Connection,
    run: RunId,
) -> Result<(Vec<WorkflowStepProjection>, WorkflowStepsCoverage), StoreError> {
    let limit = usize::from(MAX_RUN_STEP_PROJECTIONS);
    let mut statement = conn.prepare(
        "SELECT step_id,definition_node_id,iteration_id,iteration_vector,step_attempt,state,revision
         FROM step_instances WHERE run_id=?1
         ORDER BY definition_node_id,
           COALESCE((
             SELECT group_concat(printf('%010lld',j.value), '' ORDER BY j.key)
             FROM json_each(CASE WHEN json_valid(step_instances.iteration_vector)
                 THEN step_instances.iteration_vector ELSE '[]' END) j
           ), ''),
           step_attempt,step_id LIMIT ?2",
    )?;
    let mut rows = statement.query(params![
        run.to_string(),
        i64::from(MAX_RUN_STEP_PROJECTIONS) + 1
    ])?;
    let mut steps = Vec::new();
    let mut status = WorkflowStepsCoverageStatus::Complete;
    while let Some(row) = rows.next()? {
        if steps.len() == limit {
            status = WorkflowStepsCoverageStatus::Truncated;
            break;
        }
        let step_id: String = row.get(0)?;
        let iteration_id: Option<String> = row.get(2)?;
        let iteration_vector: String = row.get(3)?;
        let state: String = row.get(5)?;
        let step = WorkflowStepProjection {
            step_id: stored(&step_id, "step_id")?,
            definition_node_id: row.get(1)?,
            iteration_id: iteration_id
                .as_deref()
                .map(|value| stored(value, "iteration_id"))
                .transpose()?,
            iteration_vector: serde_json::from_str(&iteration_vector).map_err(|error| {
                StoreError::InvariantViolation(format!(
                    "Vecteur d'itération stocké invalide : {error}"
                ))
            })?,
            step_attempt: row.get(4)?,
            state: serde_json::from_value(Value::String(state)).map_err(|error| {
                StoreError::InvariantViolation(format!("État d'étape stocké invalide : {error}"))
            })?,
            revision: projection_revision(row.get(6)?)?,
            duration_ms: None,
            approval_required: None,
            failure_code: None,
        };
        step.validate_wire().map_err(|error| {
            StoreError::InvariantViolation(format!("Activation d'étape stockée invalide : {error}"))
        })?;
        steps.push(step);
    }
    Ok((
        steps,
        WorkflowStepsCoverage {
            status,
            limit: MAX_RUN_STEP_PROJECTIONS,
        },
    ))
}

fn projection_revision(value: i64) -> Result<Revision, StoreError> {
    let value = u64::try_from(value).map_err(|_| {
        StoreError::InvariantViolation("Révision de projection stockée négative".to_owned())
    })?;
    if value > unleash_protocol::MAX_WIRE_REVISION {
        return Err(StoreError::InvariantViolation(
            "Révision de projection hors de la plage entière JSON".to_owned(),
        ));
    }
    Ok(Revision::new(value))
}

fn load_terminal_observation(
    conn: &Connection,
    run: RunId,
    project: ProjectId,
) -> Result<Option<WorkflowTerminalObservation>, StoreError> {
    let row = conn
        .query_row(
            "SELECT event_id,aggregate_revision,occurred_at_ms,payload_json
         FROM events WHERE aggregate_type='workflow_run' AND aggregate_id=?1 AND project_id=?2
           AND event_type='RunTerminated' AND payload_state='full'
           AND json_type(payload_json,'$.definition_node_id')='text'
         ORDER BY sequence DESC LIMIT 1",
            params![run.to_string(), project.to_string()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((event_id, revision, observed_at_ms, payload)) = row else {
        return Ok(None);
    };
    let payload: Value = serde_json::from_str(&payload)?;
    let node_id = payload
        .get("definition_node_id")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            StoreError::InvariantViolation("Observation terminale sans identité de nœud".to_owned())
        })?;
    let state = payload
        .get("state")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            StoreError::InvariantViolation("Observation terminale sans état de run".to_owned())
        })?;
    let state = commands::parse_run_state(state)?;
    if !state.is_terminal() {
        return Err(StoreError::InvariantViolation(
            "Observation RunTerminated avec état non terminal".to_owned(),
        ));
    }
    let observation = WorkflowTerminalObservation {
        event_id: stored(&event_id, "event_id")?,
        event_type: WorkflowTerminalEventType::RunTerminated,
        definition_node_id: node_id.to_owned(),
        state,
        observed_at_ms,
        revision: projection_revision(revision)?,
        code: payload
            .get("code")
            .and_then(Value::as_str)
            .or_else(|| payload.get("reason").and_then(Value::as_str))
            .map(str::to_owned),
        message: payload
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_owned),
    };
    observation.validate_wire().map_err(|error| {
        StoreError::InvariantViolation(format!("Observation terminale stockée invalide : {error}"))
    })?;
    Ok(Some(observation))
}

struct ReplayRunProjectionDetails {
    automation: Option<AutomationRunMetadataProjection>,
    for_each_cursors: Vec<ForEachCursorProjection>,
    replay_workers: Vec<ReplayWorkerProjection>,
    replay_actions: Vec<ReplayActionProjection>,
}

fn load_replay_run_projection_details(
    conn: &Connection,
    run: RunId,
    project: ProjectId,
) -> Result<ReplayRunProjectionDetails, StoreError> {
    let run_str = run.to_string();
    let automation = conn
        .query_row(
            "SELECT automation_version_id, data_revision_id, automation_mode, model_policy, driver_manifest_hash
             FROM automation_runs WHERE run_id = ?1",
            [&run_str],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )
        .optional()?
        .map(
            |(
                automation_version_id,
                data_revision_id,
                automation_mode,
                model_policy,
                driver_hash,
            )| {
                Ok::<_, StoreError>(AutomationRunMetadataProjection {
                    automation_version_id,
                    data_revision_id,
                    automation_mode,
                    model_policy,
                    driver_manifest_hash: workflow_run_plan::parse_hash(&driver_hash)?,
                })
            },
        )
        .transpose()?;
    let mut cursor_stmt = conn.prepare(
        "SELECT step_id, loop_id, data_digest, data_revision_ref, item_count, next_index,
                batch_start, phase, item_results_ref, revision
         FROM for_each_cursors WHERE run_id = ?1 ORDER BY rowid",
    )?;
    let for_each_cursors = cursor_stmt
        .query_map([&run_str], |row| {
            Ok(ForEachCursorProjection {
                step_id: row.get(0)?,
                loop_id: row.get(1)?,
                data_digest: row.get(2)?,
                data_revision_ref: row.get(3)?,
                item_count: row.get(4)?,
                next_index: row.get(5)?,
                batch_start: row.get(6)?,
                phase: row.get(7)?,
                item_results_ref: row.get(8)?,
                revision: row.get(9)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut rw_stmt = conn.prepare(
        "SELECT replay_worker_id, step_id, attempt_ordinal, authority_generation, daemon_epoch,
                fence, state, wait_reason, revision
         FROM replay_workers WHERE run_id = ?1 ORDER BY rowid",
    )?;
    let replay_workers = rw_stmt
        .query_map([&run_str], |row| {
            Ok(ReplayWorkerProjection {
                replay_worker_id: row.get(0)?,
                step_id: row.get(1)?,
                attempt_ordinal: row.get(2)?,
                authority_generation: row.get(3)?,
                daemon_epoch: row.get(4)?,
                fence: row.get(5)?,
                state: row.get(6)?,
                wait_reason: row.get(7)?,
                revision: row.get(8)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let replay_actions = load_replay_action_projection(conn, &run_str, project)?;
    Ok(ReplayRunProjectionDetails {
        automation,
        for_each_cursors,
        replay_workers,
        replay_actions,
    })
}

fn load_replay_action_projection(
    conn: &Connection,
    run: &str,
    project: ProjectId,
) -> Result<Vec<ReplayActionProjection>, StoreError> {
    let mut act_stmt = conn.prepare(
        "SELECT a.action_id, COALESCE(a.step_id, ''), COALESCE(a.replay_worker_id, ''), a.action_type,
                a.provider_idempotency_key, a.state, a.fence, a.revision,
                CASE WHEN json_type(d.payload_json,'$.definition_node_id')='text'
                          AND length(trim(json_extract(d.payload_json,'$.definition_node_id')))>0
                     THEN json_extract(d.payload_json,'$.definition_node_id') END,
                d.occurred_at_ms, e.occurred_at_ms
         FROM actions a
         LEFT JOIN events d ON d.aggregate_type='action' AND d.aggregate_id=a.action_id
           AND d.aggregate_revision=1 AND d.event_ordinal=0 AND d.project_id=?2
           AND d.event_type='ActionDispatchStarted' AND d.payload_state='full'
           AND json_extract(d.payload_json,'$.run_id')=a.run_id
           AND json_extract(d.payload_json,'$.step_id')=a.step_id
         LEFT JOIN events e ON e.aggregate_type='action' AND e.aggregate_id=a.action_id
           AND e.aggregate_revision=a.revision AND e.event_ordinal=0 AND e.project_id=?2
           AND e.stream_id=d.stream_id AND e.sequence>d.sequence AND e.payload_state='full'
           AND (e.event_type='ActionObservedSuccess' AND a.state='observed_success'
                OR e.event_type='ActionObservedFailure' AND a.state='observed_failure')
           AND json_extract(e.payload_json,'$.run_id')=a.run_id
           AND json_extract(e.payload_json,'$.step_id')=a.step_id
           AND json_extract(e.payload_json,'$.state')=a.state
           AND json_extract(d.payload_json,'$.fence')=a.fence
         WHERE a.run_id=?1 AND a.origin_kind='replay' ORDER BY a.rowid",
    )?;
    let mut replay_actions = act_stmt
        .query_map(params![run, project.to_string()], |row| {
            let started_at: Option<i64> = row.get(9)?;
            let finished_at: Option<i64> = row.get(10)?;
            Ok(ReplayActionProjection {
                outputs: None,
                definition_node_id: row.get(8)?,
                action_id: row.get(0)?,
                step_id: row.get(1)?,
                replay_worker_id: row.get(2)?,
                action_type: row.get(3)?,
                provider_idempotency_key: row.get(4)?,
                state: row.get(5)?,
                fence: row.get(6)?,
                revision: row.get(7)?,
                duration_ms: started_at
                    .zip(finished_at)
                    .and_then(|(started, finished)| step_facts::elapsed_ms(started, finished)),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for action in &mut replay_actions {
        action.outputs =
            crate::mechanical_replay::read_replay_action_outputs_conn(conn, &action.action_id)?;
    }
    Ok(replay_actions)
}

/// Length, in bytes, of a run page cursor before its hexadecimal rendering.
const RUN_CURSOR_BYTES: usize = 50;

/// Format mark of the run page cursor.
const RUN_CURSOR_FORMAT: u8 = 1;

/// Operation mark bound into a run page cursor, so that no other operation resumes from it.
const RUN_CURSOR_OPERATION: u8 = 1;

/// Resume position bonded to its project and to the authority lineage that issued it.
struct RunCursor {
    lineage: AuthorityGeneration,
    project: ProjectId,
    after: RunId,
}

/// Reason a run page cursor was not issued for this listing.
enum RunCursorRefusal {
    /// The cursor is not in the format this store issues.
    Malformed,
    /// The cursor was issued for another operation.
    Foreign,
}

/// Renders a resume position as an opaque cursor.
fn encode_run_cursor(cursor: &RunCursor) -> String {
    let mut bytes = [0_u8; RUN_CURSOR_BYTES];
    bytes[0..2].copy_from_slice(&[RUN_CURSOR_FORMAT, RUN_CURSOR_OPERATION]);
    bytes[2..18].copy_from_slice(&cursor.lineage.as_uuid().as_u128().to_be_bytes());
    bytes[18..34].copy_from_slice(&cursor.project.as_uuid().as_u128().to_be_bytes());
    bytes[34..50].copy_from_slice(&cursor.after.as_uuid().as_u128().to_be_bytes());
    hex::encode(bytes)
}

/// Reads an opaque cursor without trusting it.
fn decode_run_cursor(opaque: &str) -> Result<RunCursor, RunCursorRefusal> {
    let mut bytes = [0_u8; RUN_CURSOR_BYTES];
    if opaque.len() != RUN_CURSOR_BYTES * 2 || hex::decode_to_slice(opaque, &mut bytes).is_err() {
        return Err(RunCursorRefusal::Malformed);
    }
    if bytes[0..1] != [RUN_CURSOR_FORMAT] {
        return Err(RunCursorRefusal::Malformed);
    }
    if bytes[1..2] != [RUN_CURSOR_OPERATION] {
        return Err(RunCursorRefusal::Foreign);
    }
    let mut lineage = [0_u8; 16];
    let mut project = [0_u8; 16];
    let mut after = [0_u8; 16];
    lineage.copy_from_slice(&bytes[2..18]);
    project.copy_from_slice(&bytes[18..34]);
    after.copy_from_slice(&bytes[34..50]);
    Ok(RunCursor {
        lineage: AuthorityGeneration::from_uuid(Uuid::from_u128(u128::from_be_bytes(lineage))),
        project: ProjectId::from_u128(u128::from_be_bytes(project)),
        after: RunId::from_u128(u128::from_be_bytes(after)),
    })
}

/// Watermark of the active lineage stream, read in the transaction of the caller.
fn current_watermark(conn: &Connection, stream: StreamId) -> Result<EventCursor, StoreError> {
    let high: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(sequence), 0) FROM events WHERE stream_id = ?1",
            [stream.to_string()],
            |row| row.get(0),
        )
        .map_err(StoreError::from_rusqlite)?;
    Ok(EventCursor::new(
        stream,
        Sequence::new(u64::try_from(high).unwrap_or(0)),
    ))
}

/// Resume position requested by the page, or `None` for the first page.
///
/// The cursor is fully read again: its shape, its operation, its project and its lineage.
fn resume_after(
    conn: &Connection,
    daemon: &DaemonStateRow,
    page: &ListRunsPayload,
    project: ProjectId,
) -> Result<Option<RunId>, StoreError> {
    let Some(opaque) = page.opaque_cursor() else {
        return Ok(None);
    };
    let refused = |detail: &str| StoreError::InvalidArgument {
        reason: None,
        message: format!("Curseur de liste de runs {detail}"),
    };
    let cursor = match decode_run_cursor(opaque) {
        Ok(cursor) => cursor,
        Err(RunCursorRefusal::Malformed) => return Err(refused("mal formé")),
        Err(RunCursorRefusal::Foreign) => {
            return Err(refused("délivré pour une autre opération"));
        }
    };
    if cursor.project != project {
        return Err(refused("délivré pour un autre projet"));
    }
    if cursor.lineage != daemon.authority_generation {
        return Err(StoreError::ResyncRequired {
            stream_id: daemon.stream_id,
            watermark: current_watermark(conn, daemon.stream_id)?,
            reason: "la lignée d'autorité qui a délivré ce curseur n'est plus servie".to_owned(),
        });
    }
    Ok(Some(cursor.after))
}

/// Relit un identifiant de run stocké sous sa forme canonique.
fn stored<Id: FromStr>(value: &str, field: &str) -> Result<Id, StoreError>
where
    Id::Err: Display,
{
    value.parse().map_err(|error| {
        StoreError::InvariantViolation(format!(
            "Identifiant de run stocké invalide ({field}) : {error}"
        ))
    })
}

/// Relit la finalité d'un run stockée.
fn run_purpose(purpose: &str) -> Result<RunPurpose, StoreError> {
    match purpose {
        "operational" => Ok(RunPurpose::Operational),
        "evaluation" => Ok(RunPurpose::Evaluation),
        other => Err(StoreError::InvariantViolation(format!(
            "finalité de run inconnue '{other}'"
        ))),
    }
}

fn run_list_entry(row: &rusqlite::Row<'_>) -> Result<RunListEntry, StoreError> {
    let run_id: String = row.get(0)?;
    let mission_id: String = row.get(1)?;
    let workflow_version_id: String = row.get(2)?;
    let state: String = row.get(3)?;
    let revision: i64 = row.get(4)?;
    let purpose: String = row.get(5)?;
    let revision = u64::try_from(revision).map_err(|_| {
        StoreError::InvariantViolation("révision de run stockée négative".to_owned())
    })?;
    let entry = RunListEntry {
        run_id: stored(&run_id, "run_id")?,
        mission_id: stored(&mission_id, "mission_id")?,
        workflow_version_id,
        state: commands::parse_run_state(&state)?,
        revision: Revision::new(revision),
        purpose: run_purpose(&purpose)?,
    };
    entry.validate_wire().map_err(|error| {
        StoreError::InvariantViolation(format!("Résumé de run stocké invalide ({error})"))
    })?;
    Ok(entry)
}

/// Liste une page des runs durables d'un projet, triés par identifiant de run croissant.
///
/// Chaque entrée garde la version engagée par le run : une publication postérieure ne la
/// change pas (REQ-WF-001).
///
/// # Errors
/// Refuse une portée invisible, un projet absent, un curseur mal formé ou étranger et un
/// curseur d'une lignée d'autorité qui n'est plus servie. Renvoie une violation d'invariant
/// pour un résumé stocké hors contrat.
pub(crate) fn list_runs_conn(
    conn: &Connection,
    page: &ListRunsPayload,
    project: ProjectId,
    allowed_projects: Option<&HashSet<ProjectId>>,
) -> Result<RunPage, StoreError> {
    if allowed_projects.is_some_and(|allowed| !allowed.contains(&project)) {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: "Projet hors du périmètre autorisé pour ListRuns".to_owned(),
        });
    }
    // Le périmètre se décide avant l'existence du projet : un refus de portée ne révèle rien.
    let present: i64 = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE project_id=?1)",
        [project.to_string()],
        |row| row.get(0),
    )?;
    if present == 0 {
        return Err(StoreError::NotFound(
            "Projet introuvable ou masqué pour ListRuns".to_owned(),
        ));
    }
    let daemon = commands::read_daemon_state_conn(conn)?;
    let after = resume_after(conn, &daemon, page, project)?;
    let page_size = usize::from(page.page_size());
    let mut statement = conn.prepare(
        "SELECT r.run_id,r.mission_id,r.workflow_version_id,r.state,r.revision,r.purpose
         FROM workflow_runs r
         JOIN missions m ON m.mission_id=r.mission_id
         WHERE m.project_id=?1 AND r.run_id>?2
         ORDER BY r.run_id
         LIMIT ?3",
    )?;
    let mut rows = statement.query(params![
        project.to_string(),
        after.map_or_else(String::new, |run| run.to_string()),
        i64::from(page.page_size()) + 1,
    ])?;
    let mut items: Vec<RunListEntry> = Vec::with_capacity(page_size);
    let mut next_cursor = None;
    while let Some(row) = rows.next()? {
        if items.len() == page_size {
            // Une ligne de plus que la page : une autre entrée autorisée suit.
            if let Some(last) = items.last() {
                next_cursor = Some(encode_run_cursor(&RunCursor {
                    lineage: daemon.authority_generation,
                    project,
                    after: last.run_id,
                }));
            }
            break;
        }
        items.push(run_list_entry(row)?);
    }
    Ok(RunPage {
        project_id: project,
        items,
        next_cursor,
        coverage: RunPageCoverage {
            status: RunCoverageStatus::Complete,
        },
    })
}

#[cfg(test)]
#[path = "workflow_run_projection_tests.rs"]
mod step_projection_tests;

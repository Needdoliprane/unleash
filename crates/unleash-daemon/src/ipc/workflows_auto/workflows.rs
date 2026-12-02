// SPDX-License-Identifier: Apache-2.0
//! Handlers IPC pour les workflows, simulations et transitions de run/étape (`F005`/`F006`).

use std::collections::HashSet;
use std::sync::Arc;

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use unleash_domain::{CommandId, DraftId, ProjectId, Revision, RunId, Sha256Digest, StepId};
use unleash_harness::ast::{
    self, ChoiceNode, Definition, ForEachNode, Guard, Node, NodeKind, RepeatNode,
};
use unleash_harness::intent_compiler::{
    IntentCompilationRequest, IntentCompilerError, IntentContextRef, IntentModelConstraint,
    IntentProfileLocality, IntentSynthesisPort, StructuredIntentCompiler,
};
use unleash_harness::values::Scalar;
use unleash_protocol::dto::workflows_auto::{
    AcceptStepPayload, CancelRunPayload, DraftWorkflowFromIntentPayload,
    GetWorkflowSimulationQuery, GetWorkflowVersionQuery, ListWorkflowsQuery, ListWorkflowsResponse,
    NormalizeWorkflowDraftPayload, PauseRunPayload, ResumeRunPayload, SimulateWorkflowPayload,
    WorkflowListItem, WorkflowSimulationProjection, WorkflowSimulationStatus,
    WorkflowVersionProjection,
};
use unleash_protocol::{
    CommandEnvelope, CommandReceipt, IpcError, MAX_WORKFLOW_DRAFT_BYTES, QueryEnvelope,
    QueryResponse, ReasonCode,
};
use unleash_store::workflow_simulations::{
    AcceptStepRequest, CancelRunRequest, DraftWorkflowFromIntentRequest,
    NormalizeWorkflowDraftRequest, PauseRunRequest, ResumeRunRequest, SimulateWorkflowRequest,
    WorkflowSimulationRecord, WorkflowSimulationStatus as StoreSimStatus, WorkflowSimulationTarget,
};
use unleash_store::{SnapshotProjection, StoreError, UnleashStore};

use super::MAX_SIMULATION_PATHS;
use super::common::{
    MAX_EVIDENCE_IDS_COUNT, MAX_REASON_BYTES, MAX_TEXT_REF_BYTES, ReplayCheckSpec, check_authority,
    check_project_exists_blocking, check_query_resource_scope, check_replay_by_wire,
    ensure_command_scope, ensure_project_fk_visible, hidden_resource_store, invalid_cmd_err,
    parse_page_cursor, persist_wire_record_blocking, read_watermark_conn, reason_cmd_err,
    sanitize_workflow_identifier, session_allows_project, truncate_display, validate_bounded_text,
    validate_page_size, validate_query_envelope_project, wire_digest_and_hex,
};
use crate::auth::AuthenticatedSession;
use crate::error::store_error_to_ipc_error;
use crate::ipc::{
    DaemonRuntimeState, decode_command_payload, decode_query_payload, ensure_principal_registered,
    internal_ipc_error, invalid_projection, publish_command_events, query_projection_response,
};

/// Dispatch des 5 commandes workflows et contrôle d'exécution.
pub(super) async fn try_dispatch_command(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Option<Result<CommandReceipt, IpcError>> {
    match cmd.command_type.as_str() {
        "DraftWorkflowFromIntent" => {
            Some(cmd_draft_workflow_from_intent(state, session, cmd).await)
        }
        "NormalizeWorkflowDraft" => Some(cmd_normalize_workflow_draft(state, session, cmd).await),
        "SimulateWorkflow" => Some(cmd_simulate_workflow(state, session, cmd).await),
        "PauseRun" | "ResumeRun" | "CancelRun" => Some(cmd_run_control(state, session, cmd).await),
        "AcceptStep" => Some(cmd_accept_step(state, session, cmd).await),
        _ => None,
    }
}

/// Liste paginée des brouillons et versions de workflows (`ListWorkflows`).
pub(super) async fn query_list_workflows(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let payload: ListWorkflowsQuery = decode_query_payload(query)?;
    let page_size = validate_page_size(payload.page_size)?;
    let offset = parse_page_cursor(payload.opaque_cursor.as_deref())?;
    if let Some(ref vis) = payload.visibility
        && vis.len() > MAX_TEXT_REF_BYTES
    {
        return Err(invalid_projection());
    }
    validate_query_envelope_project(session, query.project_id)?;

    let store = Arc::clone(&state.store);
    let stream_id = state.stream_id;
    let allowed = session.allowed_projects.clone();
    let req_project = query.project_id;
    let visibility_filter = payload.visibility.clone();

    let (resp, cursor) = tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
        store.read_snapshot(|conn, _| {
            let watermark = read_watermark_conn(conn, stream_id)?;
            let all_items = if visibility_filter.as_deref() == Some("draft") {
                list_workflow_draft_items_conn(conn, req_project, allowed.as_ref())?
            } else {
                list_workflow_version_items_conn(
                    conn,
                    req_project,
                    visibility_filter.as_deref(),
                    allowed.as_ref(),
                )?
            };
            let slice: Vec<WorkflowListItem> = all_items
                .iter()
                .skip(offset)
                .take(page_size)
                .cloned()
                .collect();
            let next_cursor = if all_items.len() > offset.saturating_add(page_size) {
                Some(format!("off:{}", offset.saturating_add(page_size)))
            } else {
                None
            };
            Ok((
                ListWorkflowsResponse {
                    items: slice,
                    next_cursor,
                },
                watermark,
            ))
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture de la liste des workflows interrompue", None))?
    .map_err(|error| store_error_to_ipc_error(&error, None))?;

    query_projection_response(
        query.request_id,
        SnapshotProjection {
            value: resp,
            cursor,
        },
    )
}

fn list_workflow_draft_items_conn(
    conn: &Connection,
    req_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Vec<WorkflowListItem>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT draft_id, project_id, text_hash, text_utf8, revision
         FROM workflow_drafts
         ORDER BY created_at_ms DESC, draft_id ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Vec<u8>>(3)?,
            r.get::<_, i64>(4)?,
        ))
    })?;
    let mut items = Vec::new();
    for row in rows {
        let (draft_id, proj_str, hash_str, bytes, rev_i64) = row?;
        let proj: ProjectId = proj_str.parse()?;
        if allowed.is_some_and(|set| !set.contains(&proj))
            || req_project.is_some_and(|req| req != proj)
        {
            continue;
        }
        let parsed_wf_id = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|v| {
                v.get("workflow_id")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            })
            .unwrap_or_else(|| draft_id.clone());
        items.push(WorkflowListItem {
            workflow_id: parsed_wf_id,
            workflow_version_id: draft_id,
            version: u32::try_from(rev_i64).unwrap_or(1),
            status: "draft".to_owned(),
            digest: hash_str.parse()?,
        });
    }
    Ok(items)
}

fn list_workflow_version_items_conn(
    conn: &Connection,
    req_project: Option<ProjectId>,
    visibility_filter: Option<&str>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Vec<WorkflowListItem>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT wv.workflow_version_id, wp.workflow_id, wp.version, wv.visibility,
                wv.content_hash, wv.publication_project_id
         FROM workflow_versions wv
         LEFT JOIN workflow_publication_versions wp
           ON wp.workflow_version_id = wv.workflow_version_id
         WHERE (?1 IS NULL OR wv.visibility = ?1)
           AND (?1 IS NOT NULL OR wv.visibility != 'qualification_only')
         ORDER BY wv.created_at_ms DESC, wv.workflow_version_id ASC",
    )?;
    let rows = stmt.query_map([visibility_filter], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, Option<i64>>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, Option<String>>(5)?,
        ))
    })?;
    let mut items = Vec::new();
    for row in rows {
        let (wf_ver_id, wf_id_opt, ver_opt, status, hash_str, pub_proj_opt) = row?;
        let pub_proj = pub_proj_opt.map(|s| s.parse::<ProjectId>()).transpose()?;
        if let Some(owner) = pub_proj {
            if allowed.is_some_and(|set| !set.contains(&owner))
                || req_project.is_some_and(|req| req != owner)
            {
                continue;
            }
        } else if req_project.is_some() {
            continue;
        }
        items.push(WorkflowListItem {
            workflow_id: wf_id_opt.unwrap_or_else(|| wf_ver_id.clone()),
            workflow_version_id: wf_ver_id,
            version: ver_opt.and_then(|v| u32::try_from(v).ok()).unwrap_or(1),
            status,
            digest: hash_str.parse()?,
        });
    }
    Ok(items)
}

/// Lecture d'une version de workflow par identifiant ou couple `(workflow_id, version)` (`GetWorkflowVersion`).
pub(super) async fn query_workflow_version(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let payload: GetWorkflowVersionQuery = decode_query_payload(query)?;
    validate_query_envelope_project(session, query.project_id)?;

    let by_id = payload
        .workflow_version_id
        .as_deref()
        .filter(|s| s.len() <= MAX_TEXT_REF_BYTES)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if payload
        .workflow_version_id
        .as_deref()
        .is_some_and(|s| s.len() > MAX_TEXT_REF_BYTES)
        || payload
            .workflow_id
            .as_deref()
            .is_some_and(|s| s.len() > MAX_TEXT_REF_BYTES)
    {
        return Err(invalid_projection());
    }
    let by_key = match (
        payload
            .workflow_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        payload.version,
    ) {
        (Some(wf_id), Some(ver)) if ver >= 1 => Some((wf_id.to_owned(), ver)),
        (None, None) => None,
        _ => return Err(invalid_projection()),
    };
    if by_id.is_none() && by_key.is_none() {
        return Err(invalid_projection());
    }
    let target_wvid_opt = by_id.map(ToOwned::to_owned);
    let store = Arc::clone(&state.store);
    let req_proj = query.project_id;
    let allowed = session.allowed_projects.clone();

    let resolved = tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
        let resolved_id = if let Some(id) = target_wvid_opt {
            verify_workflow_version_visible(&store, &id, req_proj, allowed.as_ref())?;
            id
        } else {
            let Some((wf_id, ver)) = by_key else {
                return Err(StoreError::InvalidArgument {
                    reason: None,
                    message: "Identifiant de version requis".to_owned(),
                });
            };
            resolve_workflow_version_id_by_key(&store, &wf_id, ver, req_proj, allowed.as_ref())?
        };
        store.get_workflow_version(&resolved_id)
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture de version workflow interrompue", None))?
    .map_err(|error| store_error_to_ipc_error(&error, None))?;

    check_query_resource_scope(
        session,
        query.project_id,
        resolved.value.publication_project_id,
    )?;

    let rec = resolved.value;
    let projection = WorkflowVersionProjection {
        workflow_version_id: rec.workflow_version_id.clone(),
        workflow_id: rec
            .workflow_id
            .unwrap_or_else(|| rec.workflow_version_id.clone()),
        version: rec.version.unwrap_or(1),
        schema_version: rec.schema_version,
        visibility: rec.visibility,
        content_hash: rec.content_hash,
        validation_report_id: rec.validation_report_id,
        publication_project_id: rec.publication_project_id,
        created_at_ms: rec.created_at_ms.as_i64(),
    };
    query_projection_response(
        query.request_id,
        SnapshotProjection {
            value: projection,
            cursor: resolved.cursor,
        },
    )
}

fn verify_workflow_version_visible(
    store: &UnleashStore,
    wvid: &str,
    req_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(), StoreError> {
    store.read_snapshot(|conn, _| {
        let row: Option<(Option<String>,)> = conn
            .query_row(
                "SELECT publication_project_id FROM workflow_versions WHERE workflow_version_id = ?1",
                [wvid],
                |r| Ok((r.get(0)?,)),
            )
            .optional()?;
        let Some((pub_proj_opt,)) = row else {
            return Err(hidden_resource_store());
        };
        let pub_proj = pub_proj_opt.map(|s| s.parse::<ProjectId>()).transpose()?;
        match (pub_proj, req_project) {
            (Some(owner), Some(req)) if owner != req => Err(hidden_resource_store()),
            (Some(owner), _) if allowed.is_some_and(|set| !set.contains(&owner)) => {
                Err(hidden_resource_store())
            }
            (None, Some(_)) => Err(hidden_resource_store()),
            _ => Ok(()),
        }
    })
}

fn resolve_workflow_version_id_by_key(
    store: &UnleashStore,
    workflow_id: &str,
    version: u32,
    req_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<String, StoreError> {
    store.read_snapshot(|conn, _| {
        let mut stmt = conn.prepare(
            "SELECT wp.workflow_version_id, wv.publication_project_id
             FROM workflow_publication_versions wp
             JOIN workflow_versions wv ON wv.workflow_version_id = wp.workflow_version_id
             WHERE wp.workflow_id = ?1 AND wp.version = ?2
             ORDER BY wv.created_at_ms DESC",
        )?;
        let candidates: Vec<(String, Option<String>)> = stmt
            .query_map(params![workflow_id, i64::from(version)], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(req_p) = req_project {
            let req_str = req_p.to_string();
            if let Some((id, _)) = candidates
                .iter()
                .find(|(_, owner)| owner.as_deref() == Some(req_str.as_str()))
            {
                return Ok(id.clone());
            }
            return Err(hidden_resource_store());
        }
        for (id, owner_opt) in &candidates {
            let owner = owner_opt
                .as_deref()
                .map(str::parse::<ProjectId>)
                .transpose()?;
            if owner.is_none_or(|p| allowed.is_none_or(|set| set.contains(&p))) {
                return Ok(id.clone());
            }
        }
        Err(hidden_resource_store())
    })
}

/// Lecture d'une simulation déterministe de workflow (`GetWorkflowSimulation`).
pub(super) async fn query_workflow_simulation(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let payload: GetWorkflowSimulationQuery = decode_query_payload(query)?;
    validate_query_envelope_project(session, query.project_id)?;

    if payload
        .simulation_id
        .as_deref()
        .is_some_and(|s| s.len() > MAX_TEXT_REF_BYTES)
    {
        return Err(invalid_projection());
    }
    let sim_id_opt = payload
        .simulation_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    if sim_id_opt.is_none() && payload.draft_id.is_none() {
        return Err(invalid_projection());
    }
    let draft_id_opt = payload.draft_id;
    let store = Arc::clone(&state.store);
    let allowed = session.allowed_projects.clone();
    let req_project = query.project_id;

    let sim_proj = tokio::task::spawn_blocking(move || {
        fetch_scoped_workflow_simulation(
            &store,
            sim_id_opt.as_deref(),
            draft_id_opt,
            allowed.as_ref(),
            req_project,
        )
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture de simulation interrompue", None))?
    .map_err(|error| store_error_to_ipc_error(&error, None))?;

    check_query_resource_scope(session, query.project_id, Some(sim_proj.value.project_id))?;

    let projection = simulation_record_to_projection(sim_proj.value);
    query_projection_response(
        query.request_id,
        SnapshotProjection {
            value: projection,
            cursor: sim_proj.cursor,
        },
    )
}

fn fetch_scoped_workflow_simulation(
    store: &UnleashStore,
    sim_id_opt: Option<&str>,
    draft_id_opt: Option<DraftId>,
    allowed: Option<&HashSet<ProjectId>>,
    req_project: Option<ProjectId>,
) -> Result<SnapshotProjection<WorkflowSimulationRecord>, StoreError> {
    let target_id = store.read_snapshot(|conn, _| {
        if let Some(sid) = sim_id_opt {
            let row: Option<(String, Option<String>)> = conn
                .query_row(
                    "SELECT project_id, draft_id FROM workflow_simulations WHERE simulation_id = ?1",
                    [sid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((proj_s, actual_draft)) = row else {
                return Err(hidden_resource_store());
            };
            let owner: ProjectId = proj_s.parse()?;
            if allowed.is_some_and(|set| !set.contains(&owner))
                || req_project.is_some_and(|p| p != owner)
                || draft_id_opt
                    .is_some_and(|d| actual_draft.as_deref() != Some(d.to_string().as_str()))
            {
                return Err(hidden_resource_store());
            }
            return Ok(sid.to_owned());
        }

        let Some(did) = draft_id_opt else {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "simulation_id ou draft_id requis".to_owned(),
            });
        };
        let draft_proj_opt: Option<String> = conn
            .query_row(
                "SELECT project_id FROM workflow_drafts WHERE draft_id = ?1",
                [did.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(proj_s) = draft_proj_opt {
            let owner: ProjectId = proj_s.parse()?;
            if allowed.is_some_and(|set| !set.contains(&owner))
                || req_project.is_some_and(|p| p != owner)
            {
                return Err(hidden_resource_store());
            }
        }
        let found_sim: Option<(String, String)> = conn
            .query_row(
                "SELECT simulation_id, project_id FROM workflow_simulations
                 WHERE draft_id = ?1
                 ORDER BY created_at_ms DESC, rowid DESC
                 LIMIT 1",
                [did.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((sid, sim_proj_s)) = found_sim else {
            return Err(hidden_resource_store());
        };
        let sim_owner: ProjectId = sim_proj_s.parse()?;
        if allowed.is_some_and(|set| !set.contains(&sim_owner))
            || req_project.is_some_and(|p| p != sim_owner)
        {
            return Err(hidden_resource_store());
        }
        Ok(sid)
    })?;
    store.get_workflow_simulation(&target_id)
}

fn simulation_record_to_projection(rec: WorkflowSimulationRecord) -> WorkflowSimulationProjection {
    let assumptions = match rec.assumptions {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    let result_status = match rec.result_status {
        StoreSimStatus::Completed => WorkflowSimulationStatus::Completed,
        StoreSimStatus::BoundedPartial => WorkflowSimulationStatus::BoundedPartial,
        StoreSimStatus::Failed => WorkflowSimulationStatus::Failed,
    };
    WorkflowSimulationProjection {
        simulation_id: rec.simulation_id,
        project_id: rec.project_id,
        draft_id: rec.draft_id,
        workflow_version_id: rec.workflow_version_id,
        validation_report_id: rec.validation_report_id,
        source_digest: rec.source_digest,
        scenario_name: rec.scenario_name,
        fixture_seed: rec.fixture_seed,
        max_paths: u32::try_from(rec.max_paths).unwrap_or(u32::MAX),
        explored_paths_count: u32::try_from(rec.explored_paths_count).unwrap_or(u32::MAX),
        unexplored_branches: rec.unexplored_branches,
        assumptions,
        trace: rec.trace,
        limitations: rec.limitations,
        result_status,
        command_receipt_id: rec.command_receipt_id,
        created_by_actor: rec.created_by_actor,
        created_at_ms: rec.created_at_ms.as_i64(),
    }
}

async fn cmd_draft_workflow_from_intent(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let auth = check_authority(&state.store, cmd).await?;
    let payload: DraftWorkflowFromIntentPayload =
        decode_command_payload(cmd, "Payload DraftWorkflowFromIntent invalide")?;
    if cmd.aggregate_id.is_nil() {
        return Err(invalid_cmd_err(cid, "aggregate_id nul interdit"));
    }
    validate_bounded_text(
        &payload.intent_text,
        "intent_text",
        MAX_REASON_BYTES,
        false,
        cid,
    )?;
    if let Some(ref prof) = payload.provider_profile_ref {
        validate_bounded_text(prof, "provider_profile_ref", MAX_TEXT_REF_BYTES, false, cid)?;
    }
    if let Some(ref target_wf) = payload.target_workflow_id {
        validate_bounded_text(
            target_wf,
            "target_workflow_id",
            MAX_TEXT_REF_BYTES,
            false,
            cid,
        )?;
    }
    let project_id = ensure_command_scope(session, cmd, None)?;
    let wf_id = sanitize_workflow_identifier(payload.target_workflow_id.as_deref())
        .map_err(|err| err.with_command_id(cid))?;
    let (wire_digest, _) = wire_digest_and_hex(cmd)?;
    let draft_id = cmd.aggregate_id.to_string();
    let expected_ref = format!("workflow-draft:{draft_id}");

    if let Some(receipt) = check_replay_by_wire(
        state,
        session,
        cmd,
        auth,
        ReplayCheckSpec {
            expected_result_ref: Some(&expected_ref),
            expected_receipt_aggregate_id: Some(cmd.aggregate_id),
        },
    )
    .await?
    {
        return Ok(receipt);
    }

    if cmd.expected_revision != Revision::INITIAL {
        return Err(StoreError::RevisionConflict {
            current_revision: Revision::INITIAL,
            expected_revision: cmd.expected_revision,
            command_id: Some(cid),
        }
        .to_ipc_error());
    }

    let prepared = prepare_intent_context(
        &state.store,
        project_id,
        &draft_id,
        payload.provider_profile_ref.as_deref(),
        wire_digest,
        cid,
    )
    .await?;
    let intent_trimmed = payload.intent_text.trim().to_owned();
    let compiled = StructuredIntentCompiler
        .synthesize_draft(&IntentCompilationRequest {
            workflow_id: &wf_id,
            intent_text: &intent_trimmed,
            intent_id: payload.intent_id.as_deref(),
            provider_profile_ref: payload.provider_profile_ref.as_deref(),
            provider_locality: prepared.provider_locality,
            model_constraint: prepared.model_constraint,
            budget_micros: payload.budget_micros,
            context_refs: prepared.context_refs,
        })
        .map_err(|err| intent_compiler_error_to_ipc(&err, cid))?;
    let initial_text_utf8 = serde_json::to_string_pretty(&compiled.document).map_err(|_| {
        internal_ipc_error("Sérialisation brouillon intention impossible", Some(cid))
    })?;
    tracing::debug!(
        workflow_id = %wf_id,
        summary = %truncate_display(&compiled.provenance.validation_summary, 160),
        "Brouillon structuré compilé depuis intention"
    );

    let req = DraftWorkflowFromIntentRequest {
        command_id: cid,
        request_id: cmd.request_id,
        actor_id: session.actor_id.clone(),
        authority_generation: auth,
        draft_id,
        project_id,
        intent_text: intent_trimmed,
        initial_text_utf8,
        assumptions: compiled.assumptions,
        open_questions: compiled.open_questions,
    };
    commit_intent_draft(state, session, cmd, req, wire_digest, project_id).await
}

async fn commit_intent_draft(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    req: DraftWorkflowFromIntentRequest,
    wire_digest: Sha256Digest,
    project_id: ProjectId,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let store = Arc::clone(&state.store);
    let actor_for_wire = session.actor_id.clone();
    let cmd_clone = cmd.clone();
    let commit = tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
        let res = store.draft_workflow_from_intent(req)?;
        if !res.replayed {
            persist_wire_record_blocking(
                &store,
                &actor_for_wire,
                &cmd_clone,
                wire_digest,
                Some(project_id),
            )?;
        }
        Ok(res)
    })
    .await
    .map_err(|_| internal_ipc_error("Création brouillon intention interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
    publish_command_events(state, &commit.receipt, 1, !commit.replayed, false).await;
    Ok(commit.receipt)
}

struct PreparedIntentContext {
    model_constraint: IntentModelConstraint,
    provider_locality: Option<IntentProfileLocality>,
    context_refs: Vec<IntentContextRef>,
}

async fn prepare_intent_context(
    store: &Arc<UnleashStore>,
    project_id: ProjectId,
    draft_id: &str,
    provider_profile_ref: Option<&str>,
    wire_digest: Sha256Digest,
    cid: CommandId,
) -> Result<PreparedIntentContext, IpcError> {
    let store_check = Arc::clone(store);
    let check_draft = draft_id.to_owned();
    let profile_lookup = provider_profile_ref
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    tokio::task::spawn_blocking(move || -> Result<PreparedIntentContext, StoreError> {
        check_project_exists_blocking(&store_check, project_id)?;
        store_check.read_snapshot(move |conn, _| {
            let exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM workflow_drafts WHERE draft_id = ?1)",
                    [&check_draft],
                    |r| r.get(0),
                )
                .map_err(StoreError::from_rusqlite)?;
            if exists {
                return Err(StoreError::RevisionConflict {
                    current_revision: Revision::new(1),
                    expected_revision: Revision::INITIAL,
                    command_id: Some(cid),
                });
            }
            let (model_constraint, mut context_refs) =
                read_project_intent_policy_and_context(conn, project_id)?;
            context_refs.insert(
                0,
                IntentContextRef {
                    kind: "wire_digest".to_owned(),
                    value: wire_digest.as_prefixed_str(),
                },
            );
            let provider_locality = profile_lookup
                .as_deref()
                .map(|profile_ref| resolve_profile_locality(conn, project_id, profile_ref))
                .transpose()?
                .flatten();
            Ok(PreparedIntentContext {
                model_constraint,
                provider_locality,
                context_refs,
            })
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Préparation du contexte d'intention interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
}

fn read_project_intent_policy_and_context(
    conn: &Connection,
    project_id: ProjectId,
) -> Result<(IntentModelConstraint, Vec<IntentContextRef>), StoreError> {
    let pid_str = project_id.to_string();
    let project_row: Option<(Option<String>, String, String)> = conn
        .query_row(
            "SELECT primary_root_path, sources_json, settings_json
             FROM projects
             WHERE project_id = ?1",
            [&pid_str],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let mut context_refs = Vec::new();
    let mut is_forbidden = false;
    let mut is_local_only = false;

    if let Some((root_path, sources_json, settings_json)) = project_row {
        if let Some(root) = root_path.filter(|s| !s.trim().is_empty()) {
            context_refs.push(IntentContextRef {
                kind: "project_root".to_owned(),
                value: root,
            });
        }
        if let Ok(Value::Array(sources)) = serde_json::from_str::<Value>(&sources_json) {
            for (idx, src) in sources.iter().take(8).enumerate() {
                if let Some(label) = src
                    .get("path")
                    .or_else(|| src.get("root_path"))
                    .or_else(|| src.get("source_id"))
                    .and_then(Value::as_str)
                {
                    context_refs.push(IntentContextRef {
                        kind: format!("project_source_{idx}"),
                        value: label.to_owned(),
                    });
                }
            }
        }
        if let Ok(settings_val) = serde_json::from_str::<Value>(&settings_json) {
            apply_settings_flags(&settings_val, &mut is_forbidden, &mut is_local_only);
        }
    }

    for (scope_kind, scope_id) in [("project", pid_str.as_str()), ("user", "default")] {
        let row: Option<(String, String)> = conn
            .query_row(
                "SELECT extra_typed_json, model_policy_history_json
                 FROM settings
                 WHERE scope_kind = ?1 AND scope_id = ?2",
                params![scope_kind, scope_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((extra_json, history_json)) = row {
            if let Ok(extra_val) = serde_json::from_str::<Value>(&extra_json) {
                apply_settings_flags(&extra_val, &mut is_forbidden, &mut is_local_only);
            }
            active_history_policy_flags(
                conn,
                project_id,
                &history_json,
                &mut is_forbidden,
                &mut is_local_only,
            )?;
        }
    }

    let constraint = if is_forbidden {
        IntentModelConstraint::Forbidden
    } else if is_local_only {
        IntentModelConstraint::LocalOnly
    } else {
        IntentModelConstraint::Unbounded
    };
    Ok((constraint, context_refs))
}

fn apply_settings_flags(val: &Value, is_forbidden: &mut bool, is_local_only: &mut bool) {
    if val.get("model_policy").and_then(Value::as_str) == Some("forbidden") {
        *is_forbidden = true;
    }
    if val.get("local_only").and_then(Value::as_bool) == Some(true) {
        *is_local_only = true;
    }
}

fn active_history_policy_flags(
    conn: &Connection,
    project_id: ProjectId,
    history_json: &str,
    is_forbidden: &mut bool,
    is_local_only: &mut bool,
) -> Result<(), StoreError> {
    let Ok(Value::Array(facts)) = serde_json::from_str::<Value>(history_json) else {
        return Ok(());
    };
    let mut published = std::collections::BTreeMap::<(String, u64), Value>::new();
    let mut revoked = HashSet::<(String, u64)>::new();
    for fact in &facts {
        match fact.get("kind").and_then(Value::as_str) {
            Some("published") => {
                if let Some(doc) = fact.get("document")
                    && let (Some(pid), Some(ver)) = (
                        doc.get("policy_id").and_then(Value::as_str),
                        doc.get("version").and_then(Value::as_u64),
                    )
                {
                    let _ = published.insert((pid.to_owned(), ver), doc.clone());
                }
            }
            Some("revoked") => {
                if let (Some(pid), Some(ver)) = (
                    fact.get("policy_id").and_then(Value::as_str),
                    fact.get("version").and_then(Value::as_u64),
                ) {
                    let _ = revoked.insert((pid.to_owned(), ver));
                }
            }
            _ => {}
        }
    }
    let pid_str = project_id.to_string();
    for (key, doc) in published {
        if revoked.contains(&key) {
            continue;
        }
        if doc.pointer("/limits/max_llm_calls").and_then(Value::as_u64) == Some(0) {
            *is_forbidden = true;
        }
        let allowed = doc.get("allowed_profiles").and_then(Value::as_array);
        let fallback = doc.get("fallback_profiles").and_then(Value::as_array);
        if let Some(allowed) = allowed
            && !allowed.is_empty()
        {
            let mut all_local = true;
            for entry in allowed.iter().chain(fallback.into_iter().flatten()) {
                let Some(prof_id) = entry.get("profile_id").and_then(Value::as_str) else {
                    all_local = false;
                    break;
                };
                let Some(prof_ver) = entry.get("profile_version").and_then(Value::as_u64) else {
                    all_local = false;
                    break;
                };
                let loc: Option<String> = conn
                    .query_row(
                        "SELECT locality
                         FROM provider_profiles
                         WHERE profile_id = ?1 AND profile_version = ?2
                           AND ((scope_kind = 'project' AND scope_owner_key = ?3)
                                OR (scope_kind = 'user' AND scope_owner_key = 'default'))
                         ORDER BY CASE WHEN scope_kind = 'project' THEN 0 ELSE 1 END
                         LIMIT 1",
                        params![prof_id, prof_ver.cast_signed(), pid_str],
                        |r| r.get(0),
                    )
                    .optional()?;
                if loc.as_deref() != Some("local_only") {
                    all_local = false;
                    break;
                }
            }
            if all_local {
                *is_local_only = true;
            }
        }
    }
    Ok(())
}

fn resolve_profile_locality(
    conn: &Connection,
    project_id: ProjectId,
    profile_ref: &str,
) -> Result<Option<IntentProfileLocality>, StoreError> {
    let pid_str = project_id.to_string();
    let raw: Option<String> = conn
        .query_row(
            "SELECT locality
             FROM provider_profiles
             WHERE (profile_version_ref = ?1 OR profile_id = ?1)
               AND ((scope_kind = 'project' AND scope_owner_key = ?2)
                    OR (scope_kind = 'user' AND scope_owner_key = 'default'))
             ORDER BY CASE WHEN scope_kind = 'project' THEN 0 ELSE 1 END,
                      profile_version DESC
             LIMIT 1",
            params![profile_ref, pid_str],
            |r| r.get(0),
        )
        .optional()?;
    Ok(match raw.as_deref() {
        Some("local_only") => Some(IntentProfileLocality::LocalOnly),
        Some("approved_remote") => Some(IntentProfileLocality::ApprovedRemote),
        _ => None,
    })
}

fn intent_compiler_error_to_ipc(err: &IntentCompilerError, cid: CommandId) -> IpcError {
    match err {
        IntentCompilerError::EmptyIntent | IntentCompilerError::InvalidWorkflowId(_) => {
            invalid_cmd_err(cid, err.to_string())
        }
        IntentCompilerError::ModelPolicyForbidden { .. } => {
            reason_cmd_err(cid, ReasonCode::ModelCallsForbidden, err.to_string())
        }
        IntentCompilerError::DataLocalityViolation { .. } => {
            reason_cmd_err(cid, ReasonCode::DataLocalityViolation, err.to_string())
        }
        IntentCompilerError::RemoteSynthesisUnavailable { .. } => {
            reason_cmd_err(cid, ReasonCode::CapabilityUnavailable, err.to_string())
        }
        _ => reason_cmd_err(cid, ReasonCode::ContractRejected, err.to_string()),
    }
}

async fn cmd_normalize_workflow_draft(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let auth = check_authority(&state.store, cmd).await?;
    let payload: NormalizeWorkflowDraftPayload =
        decode_command_payload(cmd, "Payload NormalizeWorkflowDraft invalide")?;
    let draft_uuid = payload.draft_id.map_or(cmd.aggregate_id, |id| id.as_uuid());
    if draft_uuid.is_nil() {
        return Err(invalid_cmd_err(cid, "draft_id nul interdit"));
    }
    if let Some(rev) = payload.draft_revision
        && (rev == 0
            || (cmd.expected_revision != Revision::INITIAL
                && cmd.expected_revision.as_u64() != rev))
    {
        return Err(invalid_cmd_err(cid, "draft_revision incohérent ou nul"));
    }
    let expected_revision = payload
        .draft_revision
        .map_or(cmd.expected_revision, Revision::new);
    let draft_id = draft_uuid.to_string();
    let (wire_digest, _) = wire_digest_and_hex(cmd)?;
    let expected_ref = format!("workflow-draft:{draft_id}");

    if let Some(receipt) = check_replay_by_wire(
        state,
        session,
        cmd,
        auth,
        ReplayCheckSpec {
            expected_result_ref: Some(&expected_ref),
            expected_receipt_aggregate_id: Some(draft_uuid),
        },
    )
    .await?
    {
        return Ok(receipt);
    }

    let store_check = Arc::clone(&state.store);
    let draft_key = draft_id.clone();
    let owner_proj: ProjectId = tokio::task::spawn_blocking(move || {
        store_check.read_snapshot(move |conn, _| {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT project_id FROM workflow_drafts WHERE draft_id = ?1",
                    [&draft_key],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(s) = raw else {
                return Err(hidden_resource_store());
            };
            Ok(s.parse()?)
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture brouillon workflow interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

    ensure_command_scope(session, cmd, Some(owner_proj))?;

    let req = NormalizeWorkflowDraftRequest {
        command_id: cid,
        request_id: cmd.request_id,
        actor_id: session.actor_id.clone(),
        authority_generation: auth,
        draft_id,
        expected_revision,
    };
    let store = Arc::clone(&state.store);
    let actor_for_wire = session.actor_id.clone();
    let cmd_clone = cmd.clone();
    let commit = tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
        let res = store.normalize_workflow_draft(req)?;
        if !res.replayed {
            persist_wire_record_blocking(
                &store,
                &actor_for_wire,
                &cmd_clone,
                wire_digest,
                Some(owner_proj),
            )?;
        }
        Ok(res)
    })
    .await
    .map_err(|_| internal_ipc_error("Normalisation brouillon interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
    publish_command_events(state, &commit.receipt, 1, !commit.replayed, false).await;
    Ok(commit.receipt)
}

async fn cmd_simulate_workflow(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let auth = check_authority(&state.store, cmd).await?;
    let payload: SimulateWorkflowPayload =
        decode_command_payload(cmd, "Payload SimulateWorkflow invalide")?;
    if payload.draft_id.is_some() == payload.workflow_version_id.is_some() {
        return Err(invalid_cmd_err(
            cid,
            "SimulateWorkflow exige exactement l'un de draft_id ou workflow_version_id",
        ));
    }
    if let Some(ref wvid) = payload.workflow_version_id {
        validate_bounded_text(wvid, "workflow_version_id", MAX_TEXT_REF_BYTES, false, cid)?;
    }
    if let Some(ref vrid) = payload.validation_report_id {
        validate_bounded_text(vrid, "validation_report_id", MAX_TEXT_REF_BYTES, false, cid)?;
    }
    if let Some(ref fixtures) = payload.fixtures {
        let bytes = serde_json::to_vec(fixtures)
            .map_err(|_| invalid_cmd_err(cid, "Fixtures de simulation invalides"))?;
        if bytes.len() > MAX_WORKFLOW_DRAFT_BYTES {
            return Err(invalid_cmd_err(
                cid,
                "Fixtures de simulation dépassent la borne de 1 Mio",
            ));
        }
    }
    let max_paths = payload.max_paths.unwrap_or(16);
    if max_paths == 0 || max_paths > MAX_SIMULATION_PATHS {
        return Err(invalid_cmd_err(
            cid,
            format!("max_paths doit être dans 1..={MAX_SIMULATION_PATHS}"),
        ));
    }
    let scenario_name = match payload.scenario_name.as_deref() {
        Some(s) => {
            validate_bounded_text(s, "scenario_name", MAX_TEXT_REF_BYTES, false, cid)?;
            s.trim().to_owned()
        }
        None => "default".to_owned(),
    };
    let (wire_digest, record_hex) = wire_digest_and_hex(cmd)?;
    let simulation_id = format!("sim-{record_hex}");
    let expected_ref = format!("workflow-simulation:{simulation_id}");
    if let Some(receipt) = check_replay_by_wire(
        state,
        session,
        cmd,
        auth,
        ReplayCheckSpec {
            expected_result_ref: Some(&expected_ref),
            expected_receipt_aggregate_id: None,
        },
    )
    .await?
    {
        return Ok(receipt);
    }

    let sim_req = prepare_simulation_request(
        &state.store,
        session,
        cmd,
        &payload,
        &simulation_id,
        scenario_name,
        max_paths,
    )
    .await?;
    let owner_project = sim_req.project_id;
    let store = Arc::clone(&state.store);
    let actor_for_wire = session.actor_id.clone();
    let cmd_clone = cmd.clone();
    let commit = tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
        let res = store.simulate_workflow(sim_req)?;
        if !res.replayed {
            persist_wire_record_blocking(
                &store,
                &actor_for_wire,
                &cmd_clone,
                wire_digest,
                Some(owner_project),
            )?;
        }
        Ok(res)
    })
    .await
    .map_err(|_| internal_ipc_error("Simulation workflow interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
    publish_command_events(state, &commit.receipt, 1, !commit.replayed, false).await;
    Ok(commit.receipt)
}

async fn prepare_simulation_request(
    store: &Arc<UnleashStore>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    payload: &SimulateWorkflowPayload,
    simulation_id: &str,
    scenario_name: String,
    max_paths: u32,
) -> Result<SimulateWorkflowRequest, IpcError> {
    let cid = cmd.command_id;
    if let Some(req_pid) = cmd.project_id {
        if req_pid.as_uuid().is_nil() {
            return Err(invalid_cmd_err(cid, "project_id nul interdit"));
        }
        if !session_allows_project(session, req_pid) {
            return Err(reason_cmd_err(
                cid,
                ReasonCode::AccessDenied,
                "Ressource hors du périmètre projet autorisé",
            ));
        }
    }
    let store_ref = Arc::clone(store);
    let draft_id = payload.draft_id;
    let wf_ver_id = payload.workflow_version_id.clone();
    let validation_report_id = payload.validation_report_id.clone();
    let cmd_proj = cmd.project_id;
    let allowed = session.allowed_projects.clone();

    let (owner_project, target, source_digest, definition_bytes) =
        tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
            if let Some(did) = draft_id {
                load_draft_sim_target(
                    &store_ref,
                    did,
                    validation_report_id.as_deref(),
                    cmd_proj,
                    allowed.as_ref(),
                )
            } else {
                load_version_sim_target(
                    &store_ref,
                    wf_ver_id.as_deref(),
                    validation_report_id.as_deref(),
                    cmd_proj,
                    allowed.as_ref(),
                )
            }
        })
        .await
        .map_err(|_| internal_ipc_error("Lecture cible simulation interrompue", Some(cid)))?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

    ensure_command_scope(session, cmd, Some(owner_project))?;

    let definition = ast::decode(&definition_bytes).map_err(|_| {
        reason_cmd_err(
            cid,
            ReasonCode::ContractRejected,
            "Définition workflow invalide pour simulation",
        )
    })?;
    let seed = payload.seed.unwrap_or(0);
    let fixtures = payload.fixtures.clone().unwrap_or_default();
    let sim_result = simulate_ast_paths(&definition, &fixtures, seed, max_paths);
    let fixture_seed = i64::try_from(seed & 0x7FFF_FFFF_FFFF_FFFF).unwrap_or(0);

    Ok(SimulateWorkflowRequest {
        command_id: cid,
        request_id: cmd.request_id,
        actor_id: session.actor_id.clone(),
        authority_generation: cmd.authority_generation,
        simulation_id: simulation_id.to_owned(),
        project_id: owner_project,
        target,
        validation_report_id: payload.validation_report_id.clone(),
        source_digest,
        scenario_name,
        fixture_seed,
        max_paths: u64::from(max_paths),
        explored_paths_count: sim_result.explored_paths_count,
        unexplored_branches: sim_result.unexplored_branches,
        assumptions: sim_result.assumptions,
        trace: sim_result.trace,
        limitations: sim_result.limitations,
        result_status: sim_result.status,
        content_hash: None,
    })
}

fn load_draft_sim_target(
    store: &UnleashStore,
    did: DraftId,
    validation_report_id: Option<&str>,
    cmd_proj: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(ProjectId, WorkflowSimulationTarget, Sha256Digest, Vec<u8>), StoreError> {
    let row: Option<(String, String, Vec<u8>)> = store.read_snapshot(move |conn, _| {
        conn.query_row(
            "SELECT project_id, text_hash, text_utf8 FROM workflow_drafts WHERE draft_id = ?1",
            [did.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(StoreError::from_rusqlite)
    })?;
    let Some((proj_str, hash_str, bytes)) = row else {
        return Err(hidden_resource_store());
    };
    let owner: ProjectId = proj_str.parse()?;
    if allowed.is_some_and(|set| !set.contains(&owner)) {
        return Err(hidden_resource_store());
    }
    if cmd_proj.is_some_and(|req| req != owner) {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: "Brouillon hors du périmètre projet autorisé".to_owned(),
        });
    }
    let Some(report_id) = validation_report_id else {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceUnavailable),
            message: "validation_report_id obligatoire pour simuler un brouillon".to_owned(),
        });
    };
    let report_exists_in_proj: bool = store.read_snapshot({
        let rep_key = report_id.to_owned();
        let owner_s = owner.to_string();
        move |conn, _| {
            conn.query_row(
                "SELECT EXISTS(
                     SELECT 1 FROM workflow_validation_reports
                     WHERE validation_report_id = ?1 AND project_id = ?2
                 )",
                params![rep_key, owner_s],
                |r| r.get(0),
            )
            .map_err(StoreError::from_rusqlite)
        }
    })?;
    if !report_exists_in_proj {
        return Err(hidden_resource_store());
    }
    Ok((
        owner,
        WorkflowSimulationTarget::Draft {
            draft_id: did.to_string(),
        },
        hash_str.parse()?,
        bytes,
    ))
}

fn load_version_sim_target(
    store: &UnleashStore,
    wf_ver_id: Option<&str>,
    validation_report_id: Option<&str>,
    cmd_proj: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(ProjectId, WorkflowSimulationTarget, Sha256Digest, Vec<u8>), StoreError> {
    let wvid = wf_ver_id.ok_or_else(|| StoreError::InvalidArgument {
        reason: None,
        message: "workflow_version_id manquant".to_owned(),
    })?;
    verify_workflow_version_visible(store, wvid, None, allowed)?;
    let wv = store.get_workflow_version(wvid)?.value;
    if let Some(owner) = wv.publication_project_id {
        if allowed.is_some_and(|set| !set.contains(&owner)) {
            return Err(hidden_resource_store());
        }
        if cmd_proj.is_some_and(|req| req != owner) {
            return Err(StoreError::ScopeDenied {
                reason: Some(ReasonCode::AccessDenied),
                message: "Version workflow hors du périmètre projet autorisé".to_owned(),
            });
        }
    }
    let effective_proj =
        wv.publication_project_id
            .or(cmd_proj)
            .ok_or_else(|| StoreError::InvalidArgument {
                reason: None,
                message: "SimulateWorkflow requiert project_id pour une version globale".to_owned(),
            })?;
    if allowed.is_some_and(|set| !set.contains(&effective_proj)) {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: "Projet hors périmètre autorisé".to_owned(),
        });
    }
    if wv.visibility == "qualification_only" {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message:
                "Une version qualification_only ne peut pas être simulée comme version publiée"
                    .to_owned(),
        });
    }
    if wv.visibility == "revoked" {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::DefinitionRevoked,
            message: "Version de workflow révoquée".to_owned(),
        });
    }
    if let Some(report_id) = validation_report_id {
        verify_version_validation_report(store, effective_proj, report_id, wvid)?;
    }
    let bytes = store.read_verified_object_bytes(wv.content_hash)?;
    Ok((
        effective_proj,
        WorkflowSimulationTarget::PublishedVersion {
            workflow_version_id: wvid.to_owned(),
        },
        wv.content_hash,
        bytes,
    ))
}

fn verify_version_validation_report(
    store: &UnleashStore,
    project_id: ProjectId,
    report_id: &str,
    wvid: &str,
) -> Result<(), StoreError> {
    let rep_key = report_id.to_owned();
    let proj_s = project_id.to_string();
    let raw_opt: Option<String> = store.read_snapshot(move |conn, _| {
        conn.query_row(
            "SELECT report_json FROM workflow_validation_reports
             WHERE validation_report_id = ?1 AND project_id = ?2",
            params![rep_key, proj_s],
            |r| r.get(0),
        )
        .optional()
        .map_err(StoreError::from_rusqlite)
    })?;
    let Some(raw) = raw_opt else {
        return Err(hidden_resource_store());
    };
    let report: Value = serde_json::from_str(&raw)?;
    if report.get("workflow_version_id").and_then(Value::as_str) != Some(wvid) {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceSnapshotMismatch),
            message: "Le rapport de validation ne correspond pas au workflow_version_id simulé"
                .to_owned(),
        });
    }
    Ok(())
}

struct AstSimulationOutcome {
    explored_paths_count: u64,
    unexplored_branches: Vec<String>,
    assumptions: Value,
    trace: Value,
    limitations: Vec<String>,
    status: StoreSimStatus,
}

struct SimExplorer<'a> {
    fixtures: &'a Map<String, Value>,
    max_paths: usize,
    paths_visited: usize,
    steps: Vec<Value>,
    unexplored_branches: Vec<String>,
}

impl SimExplorer<'_> {
    fn visit(&mut self, node: &Node, depth: usize) {
        if depth > 48 {
            self.unexplored_branches
                .push(format!("{}:profondeur", node.id().as_str()));
            return;
        }
        if self.paths_visited >= self.max_paths {
            self.unexplored_branches.push(node.id().as_str().to_owned());
            return;
        }
        match node.kind() {
            NodeKind::Fail(fail) => self.push_leaf(json!({
                "node_id": node.id().as_str(),
                "kind": "fail",
                "code": fail.code(),
            })),
            NodeKind::Task(task) => self.push_leaf(json!({
                "node_id": node.id().as_str(),
                "kind": "task",
                "binding": task.binding().as_str(),
                "simulated": true,
            })),
            NodeKind::Action(action) => self.push_leaf(json!({
                "node_id": node.id().as_str(),
                "kind": "action",
                "operation": action.operation().id.as_str(),
                "simulated": true,
            })),
            NodeKind::Sequence(seq) => {
                for step in seq.steps() {
                    self.visit_child(step, depth + 1);
                }
            }
            NodeKind::Parallel(par) => {
                for branch in par.branches() {
                    self.visit_child(branch, depth + 1);
                }
            }
            NodeKind::Choice(choice) => self.visit_choice(node.id().as_str(), choice, depth),
            NodeKind::Repeat(rep) => self.visit_repeat(node.id().as_str(), rep, depth),
            NodeKind::ForEach(fe) => self.visit_for_each(node.id().as_str(), fe, depth),
        }
    }

    fn push_leaf(&mut self, entry: Value) {
        self.paths_visited += 1;
        self.steps.push(entry);
    }

    fn visit_child(&mut self, child: &Node, next_depth: usize) {
        if self.paths_visited >= self.max_paths {
            self.unexplored_branches
                .push(child.id().as_str().to_owned());
        } else {
            self.visit(child, next_depth);
        }
    }

    fn visit_choice(&mut self, node_id: &str, choice: &ChoiceNode, depth: usize) {
        for (idx, case) in choice.cases().enumerate() {
            if evaluate_guard_with_fixtures(case.when(), self.fixtures).unwrap_or(true) {
                self.visit(case.then(), depth + 1);
            } else {
                self.unexplored_branches
                    .push(format!("{node_id}:case_{idx}"));
            }
        }
        self.visit(choice.otherwise(), depth + 1);
    }

    fn visit_repeat(&mut self, node_id: &str, rep: &RepeatNode, depth: usize) {
        let iters = usize::try_from(rep.max_iterations().get())
            .unwrap_or(1)
            .min(4);
        for _ in 0..iters {
            if self.paths_visited >= self.max_paths {
                self.unexplored_branches.push(node_id.to_owned());
                break;
            }
            self.visit(rep.body(), depth + 1);
        }
    }

    fn visit_for_each(&mut self, node_id: &str, fe: &ForEachNode, depth: usize) {
        let count = resolve_pointer_value(self.fixtures, fe.items_path().as_str())
            .and_then(Value::as_array)
            .map_or(1, Vec::len)
            .min(self.max_paths);
        if count == 0 {
            self.paths_visited += 1;
            return;
        }
        for _ in 0..count {
            if self.paths_visited >= self.max_paths {
                self.unexplored_branches.push(node_id.to_owned());
                break;
            }
            self.visit(fe.body(), depth + 1);
        }
    }
}

fn simulate_ast_paths(
    definition: &Definition,
    fixtures: &Map<String, Value>,
    seed: u64,
    max_paths: u32,
) -> AstSimulationOutcome {
    let cap = usize::try_from(max_paths).unwrap_or(1).max(1);
    let mut explorer = SimExplorer {
        fixtures,
        max_paths: cap,
        paths_visited: 0,
        steps: Vec::new(),
        unexplored_branches: Vec::new(),
    };
    explorer.visit(definition.body(), 0);
    if explorer.paths_visited == 0 {
        explorer.paths_visited = 1;
    }
    let bounded_count = u64::try_from(explorer.paths_visited.min(cap)).unwrap_or(1);
    let status = if explorer.unexplored_branches.is_empty() {
        StoreSimStatus::Completed
    } else {
        StoreSimStatus::BoundedPartial
    };
    let completion_satisfied =
        evaluate_guard_with_fixtures(definition.success_when(), fixtures).unwrap_or(false);
    AstSimulationOutcome {
        explored_paths_count: bounded_count,
        unexplored_branches: explorer.unexplored_branches,
        assumptions: json!({
            "model_policy": "forbidden",
            "seed": seed,
            "fixture_keys": fixtures.keys().collect::<Vec<_>>(),
        }),
        trace: json!({
            "workflow_id": definition.workflow_id().as_str(),
            "schema_version": definition.schema_version(),
            "completion_satisfied": completion_satisfied,
            "steps": explorer.steps,
        }),
        limitations: vec![
            "Simulation déterministe pure sans exécution d'outil ni appel modèle.".to_owned(),
        ],
        status,
    }
}

fn resolve_pointer_value<'a>(fixtures: &'a Map<String, Value>, path: &str) -> Option<&'a Value> {
    let trimmed = path.strip_prefix('/')?;
    let mut iter = trimmed.split('/');
    let first = iter.next()?;
    let mut current = fixtures.get(first)?;
    for seg in iter {
        let key = seg.replace("~1", "/").replace("~0", "~");
        current = match current {
            Value::Object(map) => map.get(&key)?,
            Value::Array(arr) => {
                let idx: usize = key.parse().ok()?;
                arr.get(idx)?
            }
            _ => return None,
        };
    }
    Some(current)
}

fn matches_scalar(val: &Value, scalar: &Scalar) -> bool {
    match (val, scalar) {
        (Value::Bool(a), Scalar::Bool(b)) => a == b,
        (Value::Number(a), Scalar::Integer(b)) => a.as_i64() == Some(b.get()),
        (Value::String(a), Scalar::Text(b)) => a == b.as_str(),
        (Value::Null, Scalar::Null) => true,
        _ => false,
    }
}

fn evaluate_guard_with_fixtures(guard: &Guard, fixtures: &Map<String, Value>) -> Option<bool> {
    match guard {
        Guard::Exists { path } => Some(resolve_pointer_value(fixtures, path.as_str()).is_some()),
        Guard::Eq { path, value } => {
            resolve_pointer_value(fixtures, path.as_str()).map(|v| matches_scalar(v, value))
        }
        Guard::Ne { path, value } => {
            resolve_pointer_value(fixtures, path.as_str()).map(|v| !matches_scalar(v, value))
        }
        Guard::Lt { path, value } => resolve_pointer_value(fixtures, path.as_str())
            .and_then(Value::as_i64)
            .map(|n| n < value.get()),
        Guard::Lte { path, value } => resolve_pointer_value(fixtures, path.as_str())
            .and_then(Value::as_i64)
            .map(|n| n <= value.get()),
        Guard::Gt { path, value } => resolve_pointer_value(fixtures, path.as_str())
            .and_then(Value::as_i64)
            .map(|n| n > value.get()),
        Guard::Gte { path, value } => resolve_pointer_value(fixtures, path.as_str())
            .and_then(Value::as_i64)
            .map(|n| n >= value.get()),
        Guard::In { path, values } => resolve_pointer_value(fixtures, path.as_str())
            .map(|v| values.iter().any(|s| matches_scalar(v, s))),
        Guard::All { terms } => terms.iter().try_fold(true, |acc, g| {
            evaluate_guard_with_fixtures(g, fixtures).map(|b| acc && b)
        }),
        Guard::Any { terms } => terms.iter().try_fold(false, |acc, g| {
            evaluate_guard_with_fixtures(g, fixtures).map(|b| acc || b)
        }),
        Guard::Not { term } => evaluate_guard_with_fixtures(term, fixtures).map(|b| !b),
    }
}

async fn cmd_run_control(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let auth = check_authority(&state.store, cmd).await?;
    let (run_id, reason) = parse_run_control_inputs(cmd)?;
    let (wire_digest, _) = wire_digest_and_hex(cmd)?;
    let expected_ref = format!("workflow-run:{run_id}");

    if let Some(receipt) = check_replay_by_wire(
        state,
        session,
        cmd,
        auth,
        ReplayCheckSpec {
            expected_result_ref: Some(&expected_ref),
            expected_receipt_aggregate_id: Some(run_id.as_uuid()),
        },
    )
    .await?
    {
        return Ok(receipt);
    }

    let owner_proj = lookup_run_owner_project(&state.store, run_id, cid).await?;
    ensure_command_scope(session, cmd, Some(owner_proj))?;

    let store = Arc::clone(&state.store);
    let expected_revision = cmd.expected_revision;
    let request_id = cmd.request_id;
    let actor_id = session.actor_id.clone();
    let actor_for_wire = session.actor_id.clone();
    let cmd_clone = cmd.clone();
    let command_type = cmd.command_type.clone();
    let commit = tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
        let res = match command_type.as_str() {
            "PauseRun" => store.pause_run(PauseRunRequest {
                command_id: cid,
                request_id,
                actor_id,
                authority_generation: auth,
                run_id,
                expected_revision,
                activities_reconciled: true,
                reason,
            })?,
            "ResumeRun" => store.resume_run(ResumeRunRequest {
                command_id: cid,
                request_id,
                actor_id,
                authority_generation: auth,
                run_id,
                expected_revision,
                reason,
            })?,
            _ => store.cancel_run(CancelRunRequest {
                command_id: cid,
                request_id,
                actor_id,
                authority_generation: auth,
                run_id,
                expected_revision,
                reconcile_immediately: true,
                reason,
            })?,
        };
        if !res.replayed {
            persist_wire_record_blocking(
                &store,
                &actor_for_wire,
                &cmd_clone,
                wire_digest,
                Some(owner_proj),
            )?;
        }
        Ok(res)
    })
    .await
    .map_err(|_| internal_ipc_error("Transition de run interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

    publish_command_events(state, &commit.receipt, 1, !commit.replayed, false).await;
    Ok(commit.receipt)
}

fn parse_run_control_inputs(cmd: &CommandEnvelope) -> Result<(RunId, String), IpcError> {
    let cid = cmd.command_id;
    let (run_uuid_opt, reason_opt) = match cmd.command_type.as_str() {
        "PauseRun" => {
            let p: PauseRunPayload = decode_command_payload(cmd, "Payload PauseRun invalide")?;
            (p.run_id, p.reason)
        }
        "ResumeRun" => {
            let p: ResumeRunPayload = decode_command_payload(cmd, "Payload ResumeRun invalide")?;
            (p.run_id, p.reason)
        }
        "CancelRun" => {
            let p: CancelRunPayload = decode_command_payload(cmd, "Payload CancelRun invalide")?;
            (p.run_id, p.reason)
        }
        _ => return Err(invalid_cmd_err(cid, "Commande de contrôle run inconnue")),
    };
    if let Some(ref r) = reason_opt {
        validate_bounded_text(r, "reason", MAX_REASON_BYTES, false, cid)?;
    }
    let reason = reason_opt.unwrap_or_else(|| match cmd.command_type.as_str() {
        "PauseRun" => "Pause opérateur".to_owned(),
        "ResumeRun" => "Reprise opérateur".to_owned(),
        _ => "Annulation opérateur".to_owned(),
    });
    let run_id = run_uuid_opt.unwrap_or_else(|| RunId::from_uuid(cmd.aggregate_id));
    if run_id.as_uuid().is_nil() {
        return Err(invalid_cmd_err(cid, "run_id nul interdit"));
    }
    Ok((run_id, reason))
}

async fn lookup_run_owner_project(
    store: &Arc<UnleashStore>,
    run_id: RunId,
    cid: CommandId,
) -> Result<ProjectId, IpcError> {
    let store_check = Arc::clone(store);
    let run_str = run_id.to_string();
    tokio::task::spawn_blocking(move || {
        store_check.read_snapshot(move |conn, _| {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT m.project_id
                     FROM workflow_runs r
                     JOIN missions m ON m.mission_id = r.mission_id
                     WHERE r.run_id = ?1",
                    [&run_str],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(s) = raw else {
                return Err(hidden_resource_store());
            };
            Ok(s.parse()?)
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture du run interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
}

async fn cmd_accept_step(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let auth = check_authority(&state.store, cmd).await?;
    let payload: AcceptStepPayload = decode_command_payload(cmd, "Payload AcceptStep invalide")?;
    if let Some(ref r) = payload.reason {
        validate_bounded_text(r, "reason", MAX_REASON_BYTES, false, cid)?;
    }
    if payload.evidence_ids.len() > MAX_EVIDENCE_IDS_COUNT {
        return Err(invalid_cmd_err(
            cid,
            "Nombre d'identifiants de preuve dépasse la borne",
        ));
    }
    let step_id = payload
        .step_id
        .unwrap_or_else(|| StepId::from_uuid(cmd.aggregate_id));
    if step_id.as_uuid().is_nil() {
        return Err(invalid_cmd_err(cid, "step_id nul interdit"));
    }
    let (wire_digest, record_hex) = wire_digest_and_hex(cmd)?;
    let decision_id = format!("dec-{record_hex}");
    let expected_ref = format!("domain-decision:{decision_id}");
    if let Some(receipt) = check_replay_by_wire(
        state,
        session,
        cmd,
        auth,
        ReplayCheckSpec {
            expected_result_ref: Some(&expected_ref),
            expected_receipt_aggregate_id: None,
        },
    )
    .await?
    {
        return Ok(receipt);
    }

    let step_ctx =
        verify_step_context_and_evidence(&state.store, session, cmd, step_id, &payload).await?;

    ensure_principal_registered(&state.store, session)
        .await
        .map_err(|e| e.with_command_id(cid))?;

    let evidence_ids: Vec<String> = payload
        .evidence_ids
        .iter()
        .map(ToString::to_string)
        .collect();
    let req = AcceptStepRequest {
        command_id: cid,
        request_id: cmd.request_id,
        actor_id: session.actor_id.clone(),
        authority_generation: auth,
        decision_id,
        step_id,
        expected_step_revision: cmd.expected_revision,
        decided_by_principal_id: session.actor_ref.clone(),
        owner_epoch: None,
        evidence_bundle_id: None,
        reason: payload
            .reason
            .unwrap_or_else(|| "Acceptation humaine de l'étape".to_owned()),
        payload: json!({
            "run_id": step_ctx.run_id.to_string(),
            "step_attempt": step_ctx.attempt,
            "evidence_ids": evidence_ids,
            "wire_digest": wire_digest.as_prefixed_str(),
        }),
        advance_to: None,
    };
    let store = Arc::clone(&state.store);
    let actor_for_wire = session.actor_id.clone();
    let cmd_clone = cmd.clone();
    let owner_proj = step_ctx.owner_proj;
    let commit = tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
        let res = store.accept_step(req)?;
        if !res.replayed {
            persist_wire_record_blocking(
                &store,
                &actor_for_wire,
                &cmd_clone,
                wire_digest,
                Some(owner_proj),
            )?;
        }
        Ok(res)
    })
    .await
    .map_err(|_| internal_ipc_error("Acceptation étape interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
    publish_command_events(state, &commit.receipt, 1, !commit.replayed, false).await;
    Ok(commit.receipt)
}

struct StepAcceptContext {
    owner_proj: ProjectId,
    run_id: RunId,
    attempt: i64,
}

async fn verify_step_context_and_evidence(
    store: &Arc<UnleashStore>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    step_id: StepId,
    payload: &AcceptStepPayload,
) -> Result<StepAcceptContext, IpcError> {
    let cid = cmd.command_id;
    if let Some(req_pid) = cmd.project_id {
        if req_pid.as_uuid().is_nil() {
            return Err(invalid_cmd_err(cid, "project_id nul interdit"));
        }
        if !session_allows_project(session, req_pid) {
            return Err(reason_cmd_err(
                cid,
                ReasonCode::AccessDenied,
                "Projet hors du périmètre autorisé",
            ));
        }
    }
    let store_check = Arc::clone(store);
    let step_str = step_id.to_string();
    let allowed = session.allowed_projects.clone();
    let cmd_proj = cmd.project_id;
    let payload_run_id = payload.run_id;
    let payload_attempt = payload.step_attempt;
    let ev_ids: Vec<String> = payload
        .evidence_ids
        .iter()
        .map(ToString::to_string)
        .collect();

    tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
        store_check.read_snapshot(move |conn, _| {
            let row: Option<(String, String, i64, String)> = conn
                .query_row(
                    "SELECT m.project_id, s.run_id, s.step_attempt, s.state
                     FROM step_instances s
                     JOIN workflow_runs r ON r.run_id = s.run_id
                     JOIN missions m ON m.mission_id = r.mission_id
                     WHERE s.step_id = ?1",
                    [&step_str],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            let Some((proj_str, run_str, attempt, step_state)) = row else {
                return Err(hidden_resource_store());
            };
            let owner_proj: ProjectId = proj_str.parse()?;
            if allowed.as_ref().is_some_and(|set| !set.contains(&owner_proj)) {
                return Err(hidden_resource_store());
            }
            if cmd_proj.is_some_and(|p| p != owner_proj) {
                return Err(StoreError::ScopeDenied {
                    reason: Some(ReasonCode::AccessDenied),
                    message: "Étape rattachée à un autre projet".to_owned(),
                });
            }
            let step_run_id: RunId = run_str.parse()?;
            if payload_run_id.is_some_and(|r| r != step_run_id) {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::ContractRejected),
                    message: "step_id n'appartient pas au run_id indiqué".to_owned(),
                });
            }
            if payload_attempt.is_some_and(|att| i64::from(att) != attempt) {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::ContractRejected),
                    message: "step_attempt diffère de la tentative courante de l'étape".to_owned(),
                });
            }

            check_run_safety_before_accept(conn, &run_str)?;
            let has_obs_or_judgment = check_accept_step_evidences(
                conn,
                &ev_ids,
                owner_proj,
                &run_str,
                allowed.as_ref(),
            )?;
            if step_state == "waiting_evidence" && !has_obs_or_judgment {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::AutomationHumanStepRequired),
                    message: "Une étape waiting_evidence exige au moins une preuve d'observation ou de jugement disponible".to_owned(),
                });
            }

            Ok(StepAcceptContext {
                owner_proj,
                run_id: step_run_id,
                attempt,
            })
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture étape interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
}

fn check_run_safety_before_accept(conn: &Connection, run_str: &str) -> Result<(), StoreError> {
    let has_unknown_action: bool = conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM actions WHERE run_id = ?1 AND state = 'outcome_unknown'
         )",
        [run_str],
        |r| r.get(0),
    )?;
    if has_unknown_action {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::UnresolvedEffect),
            message: "Le run contient une action à issue inconnue en attente de réconciliation"
                .to_owned(),
        });
    }

    let has_active_action: bool = conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM actions
             WHERE run_id = ?1 AND state IN ('dispatching', 'in_flight', 'cancel_requested')
         )",
        [run_str],
        |r| r.get(0),
    )?;
    if has_active_action {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::PredecessorNotTerminal),
            message: "Le run possède encore des actions externes actives".to_owned(),
        });
    }

    let has_active_invocation: bool = conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM invocations
             WHERE run_id = ?1
               AND state IN ('queued', 'admitted', 'running', 'checkpointing', 'waiting_durable', 'reconciling')
         )",
        [run_str],
        |r| r.get(0),
    )?;
    if has_active_invocation {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::PredecessorNotTerminal),
            message: "Le run possède encore des invocations actives".to_owned(),
        });
    }

    let has_active_worker: bool = conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM replay_workers
             WHERE run_id = ?1
               AND state IN ('queued', 'admitted', 'running', 'checkpointing', 'waiting_durable', 'reconciling')
         )",
        [run_str],
        |r| r.get(0),
    )?;
    if has_active_worker {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::PredecessorNotTerminal),
            message: "Le run possède encore des workers de replay actifs".to_owned(),
        });
    }
    Ok(())
}

fn check_accept_step_evidences(
    conn: &Connection,
    evidence_ids: &[String],
    target_proj: ProjectId,
    target_run_str: &str,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<bool, StoreError> {
    let mut has_obs_or_judgment = false;
    for ev_id in evidence_ids {
        let row: Option<(String, String, Option<String>, Option<String>, Option<String>)> = conn
            .query_row(
                "SELECT e.kind, e.availability, e.run_id, a.run_id, COALESCE(m.project_id, a.project_id)
                 FROM evidence e
                 LEFT JOIN workflow_runs r ON r.run_id = e.run_id
                 LEFT JOIN missions m ON m.mission_id = r.mission_id
                 LEFT JOIN actions a ON a.action_id = e.action_id
                 WHERE e.evidence_id = ?1",
                [ev_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let Some((kind, availability, e_run, a_run, proj_opt)) = row else {
            return Err(hidden_resource_store());
        };
        let Some(proj_s) = proj_opt else {
            return Err(hidden_resource_store());
        };
        let ev_proj: ProjectId = proj_s.parse()?;
        ensure_project_fk_visible(allowed, target_proj, ev_proj)?;

        let effective_run = e_run.as_deref().or(a_run.as_deref());
        if effective_run != Some(target_run_str) {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: "Preuve rattachée à un autre run que l'étape cible".to_owned(),
            });
        }
        if availability != "available" {
            return Err(StoreError::EvidenceUnavailable(
                "Une preuve référencée n'est pas disponible".to_owned(),
            ));
        }
        if kind == "observation" || kind == "judgment" {
            has_obs_or_judgment = true;
        }
    }
    Ok(has_obs_or_judgment)
}

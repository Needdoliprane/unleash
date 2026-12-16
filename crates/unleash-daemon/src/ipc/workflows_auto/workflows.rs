// SPDX-License-Identifier: Apache-2.0
//! Handlers IPC pour les workflows, simulations et transitions de run/étape (`F005`/`F006`).

use std::collections::HashSet;
use std::sync::Arc;

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use unleash_domain::{
    CommandId, DataLocality, DraftId, ProjectId, Revision, RunId, Sha256Digest, StepId,
};
use unleash_harness::ast::{
    self, ChoiceNode, Definition, ForEachNode, Guard, Node, NodeKind, RepeatNode,
};
use unleash_harness::engine::automation::builtin_replay_capabilities;
use unleash_harness::intent_compiler::{
    IntentCompilationRequest, IntentCompilerError, IntentContextRef, IntentModelConstraint,
    IntentProfileLocality, IntentSynthesisPort, StructuredIntentCompiler,
};
use unleash_protocol::dto::workflows_auto::{
    AcceptStepPayload, CancelRunPayload, DraftWorkflowFromIntentPayload,
    GetWorkflowSimulationQuery, GetWorkflowVersionQuery, ListWorkflowsQuery, ListWorkflowsResponse,
    NormalizeWorkflowDraftPayload, PauseRunPayload, ResumeRunPayload, SimulateWorkflowPayload,
    WorkflowListItem, WorkflowSimulationProjection, WorkflowSimulationStatus,
    WorkflowVersionProjection,
};
use unleash_protocol::workflow_action_catalogue::{
    WorkflowActionCatalogueEntry, WorkflowActionExecutionSupport,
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
use unleash_store::{
    SnapshotProjection, StoreError, UnleashStore, qualified_local_workflow_actions,
};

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
    internal_ipc_error, invalid_projection, publish_command_events,
    publish_committed_events_ordered, query_projection_response,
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
                    action_catalogue: (visibility_filter.as_deref() == Some("draft"))
                        .then(workflow_action_catalogue),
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

fn workflow_action_catalogue() -> Vec<WorkflowActionCatalogueEntry> {
    let replay_capabilities = builtin_replay_capabilities();
    qualified_local_workflow_actions()
        .map(|(operation_id, operation_version)| {
            let (execution_support, unavailable_reason) = if replay_capabilities
                .iter()
                .any(|cap| cap.operation_id == operation_id && cap.version == operation_version)
            {
                match super::replay_driver::validate_builtin_replay_action_implementation(
                    operation_id,
                ) {
                    Ok(()) => (WorkflowActionExecutionSupport::QualifiedLocalReplay, None),
                    Err(error) => (
                        WorkflowActionExecutionSupport::Unavailable,
                        Some(error.to_string()),
                    ),
                }
            } else {
                (WorkflowActionExecutionSupport::PublicationOnly, None)
            };
            WorkflowActionCatalogueEntry {
                operation_id: operation_id.to_owned(),
                operation_version,
                execution_support,
                unavailable_reason,
            }
        })
        .collect()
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
    let (payload, project_id, wf_id, wire_digest) = validate_draft_intent_command(session, cmd)?;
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

    let normalized_profile_ref = payload
        .provider_profile_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let prepared = prepare_intent_context(
        &state.store,
        project_id,
        &draft_id,
        normalized_profile_ref,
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
            provider_profile_ref: normalized_profile_ref,
            provider_locality: prepared.provider_locality,
            requested_profile_allowed_by_policy: prepared.requested_profile_allowed_by_policy,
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

fn validate_draft_intent_command(
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<
    (
        DraftWorkflowFromIntentPayload,
        ProjectId,
        String,
        Sha256Digest,
    ),
    IpcError,
> {
    let cid = cmd.command_id;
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
    Ok((payload, project_id, wf_id, wire_digest))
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
    requested_profile_allowed_by_policy: bool,
    context_refs: Vec<IntentContextRef>,
}

async fn prepare_intent_context(
    store: &Arc<UnleashStore>,
    project_id: ProjectId,
    draft_id: &str,
    normalized_profile_ref: Option<&str>,
    wire_digest: Sha256Digest,
    cid: CommandId,
) -> Result<PreparedIntentContext, IpcError> {
    let store_check = Arc::clone(store);
    let check_draft = draft_id.to_owned();
    let profile_lookup = normalized_profile_ref.map(ToOwned::to_owned);
    tokio::task::spawn_blocking(move || -> Result<PreparedIntentContext, StoreError> {
        check_project_exists_blocking(&store_check, project_id)?;
        let (
            project,
            resolved_profile,
            (is_forbidden, is_local_only, requested_profile_allowed_by_policy),
        ) = store_check.read_intent_compilation_inputs(
            project_id,
            &check_draft,
            profile_lookup.as_deref(),
            cid,
        )?;
        let mut context_refs = vec![IntentContextRef {
            kind: "wire_digest".to_owned(),
            value: wire_digest.as_prefixed_str(),
        }];
        if let Some(root) = project
            .primary_root_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            context_refs.push(IntentContextRef {
                kind: "project_root".to_owned(),
                value: unleash_platform::redact_url_for_audit(root),
            });
        }
        for (idx, src) in project.sources.iter().take(8).enumerate() {
            let clean_target = unleash_platform::redact_url_for_audit(src.path_or_uri.trim());
            let clean_label = unleash_platform::redact_url_for_audit(src.label.trim());
            let kind = src.kind.trim();
            let descriptor = if clean_label.is_empty() {
                format!("{kind}:{clean_target}")
            } else {
                format!("{kind}:{clean_label}:{clean_target}")
            };
            context_refs.push(IntentContextRef {
                kind: format!("project_source_{idx}"),
                value: descriptor,
            });
        }
        let provider_locality =
            resolved_profile.map(|cfg| match cfg.configuration.payload.locality() {
                DataLocality::LocalOnly => IntentProfileLocality::LocalOnly,
                DataLocality::ApprovedRemote => IntentProfileLocality::ApprovedRemote,
            });
        let model_constraint = if is_forbidden {
            IntentModelConstraint::Forbidden
        } else if is_local_only {
            IntentModelConstraint::LocalOnly
        } else {
            IntentModelConstraint::Unbounded
        };
        Ok(PreparedIntentContext {
            model_constraint,
            provider_locality,
            requested_profile_allowed_by_policy,
            context_refs,
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Préparation du contexte d'intention interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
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

struct SimExplorer {
    failed: bool,
    failure_code: Option<String>,
    fixtures: Map<String, Value>,
    loop_results: Map<String, Value>,
    max_paths: usize,
    paths_visited: usize,
    steps: Vec<Value>,
    unexplored_branches: Vec<String>,
}

impl SimExplorer {
    fn guard(&self, guard: &Guard) -> Option<bool> {
        evaluate_projected_guard(guard, &self.fixtures, &self.loop_results)
    }

    fn known_result(&self, node: &Node) -> Option<&Value> {
        let id = node.id().as_str();
        self.loop_results
            .get(id)
            .or_else(|| self.fixtures.get("results")?.get(id))
    }

    fn forward_result(&mut self, id: &str, child: &Node) {
        if let Some(result) = self.known_result(child).cloned() {
            self.loop_results.insert(id.to_owned(), result);
        }
    }

    fn visit(&mut self, node: &Node, depth: usize) {
        if depth > 48 {
            self.unexplored_branches
                .push(format!("{}:profondeur", node.id().as_str()));
            return;
        }
        if self.steps.len() >= self.max_paths {
            self.unexplored_branches.push(node.id().as_str().to_owned());
            return;
        }
        match node.kind() {
            NodeKind::Fail(fail) => {
                self.failed = true;
                self.failure_code = Some(fail.code().to_owned());
                self.push_leaf(json!({
                    "node_id": node.id().as_str(),
                    "kind": "fail",
                    "code": fail.code(),
                }));
            }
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
                    let before = self.unexplored_branches.len();
                    self.visit_child(step, depth + 1);
                    if self.failed || self.unexplored_branches.len() != before {
                        return;
                    }
                }
                if let Some(last) = seq.steps().last() {
                    self.forward_result(node.id().as_str(), last);
                }
            }
            NodeKind::Parallel(par) => {
                use unleash_harness::ast::Join;
                let required = match par.join() {
                    Join::All => par.branches().len(),
                    Join::AnySuccess => 1,
                    Join::Quorum => par
                        .required_successes()
                        .map_or(1, |n| usize::try_from(n.get()).unwrap_or(1)),
                };
                let (mut successes, mut unknown) = (0, 0);
                let mut first_failure = None;
                let mut results = Map::new();
                for (index, branch) in par.branches().enumerate() {
                    self.failed = false;
                    self.failure_code = None;
                    let before = self.unexplored_branches.len();
                    self.visit_child(branch, depth + 1);
                    if self.failed {
                        first_failure = first_failure.or_else(|| self.failure_code.take());
                    } else if self.unexplored_branches.len() == before {
                        successes += 1;
                        let id = branch.id().as_str();
                        let result = self.known_result(branch).or_else(|| {
                            self.fixtures
                                .get("results")?
                                .get(node.id().as_str())?
                                .pointer("/outputs/branches")?
                                .get(id)
                        });
                        results.insert(id.to_owned(), result.cloned().unwrap_or_else(|| json!({})));
                    } else {
                        unknown += 1;
                    }
                    let remaining = par.branches().len() - index - 1;
                    if successes >= required || successes + unknown + remaining < required {
                        break;
                    }
                }
                self.failed = successes + unknown < required;
                self.failure_code = if self.failed { first_failure } else { None };
                if successes >= required {
                    self.loop_results.insert(
                        node.id().as_str().to_owned(),
                        json!({"status":"succeeded","outputs":{"branches":results}}),
                    );
                }
            }
            NodeKind::Choice(choice) => self.visit_choice(node.id().as_str(), choice, depth),
            NodeKind::Repeat(rep) => self.visit_repeat(node.id().as_str(), rep, depth),
            NodeKind::ForEach(fe) => self.visit_for_each(node.id().as_str(), fe, depth),
        }
    }

    fn push_leaf(&mut self, entry: Value) {
        self.steps.push(entry);
    }

    fn visit_child(&mut self, child: &Node, next_depth: usize) {
        if self.steps.len() >= self.max_paths {
            self.unexplored_branches
                .push(child.id().as_str().to_owned());
        } else {
            self.visit(child, next_depth);
        }
    }

    /// CDX-UNL-024 : applique la sémantique de sélection exclusive du moteur réel
    /// (premier cas vrai uniquement ; `otherwise` uniquement si tous les cas sont faux ;
    /// garde inconnue marquée `unexplored_branches` → `BoundedPartial`, sans mélanger de
    /// feuilles mutuellement exclusives dans la même trace).
    fn visit_choice(&mut self, node_id: &str, choice: &ChoiceNode, depth: usize) {
        let mut selected = choice.otherwise();
        for (idx, case) in choice.cases().enumerate() {
            match self.guard(case.when()) {
                Some(true) => {
                    selected = case.then();
                    break;
                }
                Some(false) => {}
                None => {
                    self.unexplored_branches
                        .push(format!("{node_id}:case_{idx}:guard_unknown"));
                    return;
                }
            }
        }
        let before = self.unexplored_branches.len();
        self.visit(selected, depth + 1);
        if !self.failed && self.unexplored_branches.len() == before {
            self.forward_result(node_id, selected);
        }
    }

    /// CDX-UNL-024 : évalue la garde `until` après chaque itération et signale toute
    /// coupure par la borne de simulation (`repeat_cap`) ou garde `until` inconnue dans
    /// `unexplored_branches` pour marquer explicitement `BoundedPartial`.
    fn visit_repeat(&mut self, node_id: &str, rep: &RepeatNode, depth: usize) {
        let max_iters = usize::try_from(rep.max_iterations().get()).unwrap_or(1);
        let sim_cap = max_iters.min(4);
        for iter in 0..sim_cap {
            if self.steps.len() >= self.max_paths {
                self.unexplored_branches.push(node_id.to_owned());
                return;
            }
            let before = self.unexplored_branches.len();
            self.visit(rep.body(), depth + 1);
            if self.failed || self.unexplored_branches.len() != before {
                return;
            }
            match self.guard(rep.until()) {
                Some(true) => {
                    let mut outputs = Map::from_iter([("iterations".into(), json!(iter + 1))]);
                    if let Some(last) = self.known_result(rep.body()).and_then(|r| r.get("outputs"))
                    {
                        outputs.insert("last_outputs".into(), last.clone());
                    }
                    self.loop_results.insert(
                        node_id.to_owned(),
                        json!({"status":"succeeded","outputs":outputs}),
                    );
                    return;
                }
                Some(false) => {}
                None => {
                    self.unexplored_branches
                        .push(format!("{node_id}:until_unknown:iter_{iter}"));
                    return;
                }
            }
        }
        if max_iters > sim_cap {
            self.unexplored_branches
                .push(format!("{node_id}:repeat_cap"));
        } else {
            self.failed = true;
            self.failure_code = Some("LOOP_EXHAUSTED".into());
        }
    }

    fn visit_for_each(&mut self, node_id: &str, fe: &ForEachNode, depth: usize) {
        let Some(rows) = resolve_pointer_value(&self.fixtures, fe.items_path().as_str())
            .and_then(Value::as_array)
        else {
            self.unexplored_branches
                .push(format!("{node_id}:items_unknown"));
            return;
        };
        let cap = self
            .max_paths
            .min(usize::try_from(fe.max_items().get()).unwrap_or(1));
        if rows.len() > cap {
            self.unexplored_branches
                .push(format!("{node_id}:for_each_cap"));
        }
        let row_count = rows.len();
        let batch_size = usize::try_from(fe.batch_size().get()).unwrap_or(1);
        let rows: Vec<_> = rows.iter().take(cap).cloned().collect();
        let mut start = 0;
        for (index, value) in rows.into_iter().enumerate() {
            let Ok(digest) = unleash_protocol::canonical_sha256(&value) else {
                self.unexplored_branches
                    .push(format!("{node_id}:item_digest"));
                break;
            };
            let row = json!({"index":index,"value":value,"item_digest":digest});
            if !self.visit_scoped(node_id, row, fe.body(), depth + 1) {
                break;
            }
            let end = index + 1;
            if end - start == batch_size || end == row_count {
                if let Some(hook) = fe.after_batch() {
                    let batch = json!({"batch": {
                        "start_index": start, "end_exclusive": end,
                        "completed_count": end - start, "is_last": end == row_count
                    }});
                    if !self.visit_scoped(node_id, batch, hook, depth + 1) {
                        break;
                    }
                }
                start = end;
            }
        }
        if start == row_count {
            self.loop_results.insert(
                node_id.to_owned(),
                json!({
                    "status": "succeeded",
                    "outputs": {
                        "item_count": row_count,
                        "completed_count": start,
                        "batch_count": row_count.div_ceil(batch_size),
                        "all_items_completed": true
                    }
                }),
            );
            // Le simulateur ne produit pas de référence d’artefact.
            if let Some(reference) = self
                .fixtures
                .get("results")
                .and_then(|r| r.get(node_id))
                .and_then(|r| r.pointer("/outputs/item_results_ref"))
                && let Some(Value::Object(outputs)) = self
                    .loop_results
                    .get_mut(node_id)
                    .and_then(|r| r.get_mut("outputs"))
            {
                outputs.insert("item_results_ref".into(), reference.clone());
            }
        }
    }

    fn visit_scoped(&mut self, node_id: &str, scope: Value, node: &Node, depth: usize) -> bool {
        let before = self.unexplored_branches.len();
        let items = self.fixtures.entry("items").or_insert_with(|| json!({}));
        let Some(items) = items.as_object_mut() else {
            self.unexplored_branches.push(node_id.to_owned());
            return false;
        };
        let previous = items.insert(node_id.to_owned(), scope);
        let baseline = self.loop_results.clone();
        self.visit_child(node, depth);
        self.loop_results = baseline;
        if let Some(items) = self
            .fixtures
            .get_mut("items")
            .and_then(Value::as_object_mut)
        {
            items.remove(node_id);
            if let Some(old) = previous {
                items.insert(node_id.to_owned(), old);
            }
        }
        !self.failed && self.unexplored_branches.len() == before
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
        failed: false,
        failure_code: None,
        fixtures: fixtures.clone(),
        loop_results: Map::new(),
        max_paths: cap,
        paths_visited: 1,
        steps: Vec::new(),
        unexplored_branches: Vec::new(),
    };
    explorer.visit(definition.body(), 0);
    let bounded_count = u64::try_from(explorer.paths_visited.min(cap)).unwrap_or(1);
    let status = if explorer.failed {
        StoreSimStatus::Failed
    } else if explorer.unexplored_branches.is_empty() {
        StoreSimStatus::Completed
    } else {
        StoreSimStatus::BoundedPartial
    };
    let completion_satisfied = !explorer.failed
        && explorer.unexplored_branches.is_empty()
        && explorer.guard(definition.success_when()).unwrap_or(false);
    let mut trace = json!({
        "workflow_id": definition.workflow_id().as_str(),
        "schema_version": definition.schema_version(),
        "completion_satisfied": completion_satisfied,
        "steps": explorer.steps,
    });
    if explorer.failed
        && let Some(code) = explorer.failure_code
        && let Some(fields) = trace.as_object_mut()
    {
        fields.insert("failure_code".into(), json!(code));
    }
    AstSimulationOutcome {
        explored_paths_count: bounded_count,
        unexplored_branches: explorer.unexplored_branches,
        assumptions: json!({
            "model_policy": "forbidden",
            "seed": seed,
            "fixture_keys": fixtures.keys().collect::<Vec<_>>(),
        }),
        trace,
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

#[cfg(test)]
fn evaluate_guard_with_fixtures(guard: &Guard, fixtures: &Map<String, Value>) -> Option<bool> {
    evaluate_projected_guard(guard, fixtures, &Map::new())
}

fn evaluate_projected_guard(
    guard: &Guard,
    fixtures: &Map<String, Value>,
    loop_results: &Map<String, Value>,
) -> Option<bool> {
    use unleash_harness::engine::guard::{GuardTruth, ProjectionRead, evaluate_guard};

    let truth = evaluate_guard(guard, &|path| {
        let raw = path.as_str();
        if path.root() == unleash_harness::values::Root::Facts {
            return fixtures
                .get("facts")
                .and_then(Value::as_object)
                .filter(|facts| !facts.is_empty())
                .and_then(|_| resolve_pointer_value(fixtures, raw))
                .map_or(ProjectionRead::Unknown, ProjectionRead::Present);
        }
        let value = if let Some(suffix) = raw.strip_prefix("/results")
            && let Some(id) = suffix.split('/').nth(1)
            && loop_results.contains_key(id)
        {
            resolve_pointer_value(loop_results, suffix)
        } else {
            resolve_pointer_value(fixtures, raw)
        };
        value.map_or(ProjectionRead::Absent, ProjectionRead::Present)
    });
    match truth {
        Ok(GuardTruth::True) => Some(true),
        Ok(GuardTruth::False) => Some(false),
        Ok(GuardTruth::Unknown) | Err(_) => None,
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

    let released_slot_on_cancel = if cmd.command_type == "CancelRun" {
        pre_cancel_neutralize_dead_workers(state, run_id, cmd.expected_revision, cid, &reason)
            .await?
    } else {
        false
    };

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
    if released_slot_on_cancel {
        state.wake_scheduler();
    }
    if (cmd.command_type == "ResumeRun" && commit.state == unleash_domain::RunState::Running)
        || (cmd.command_type == "CancelRun" && commit.state == unleash_domain::RunState::Cancelling)
        || (cmd.command_type == "PauseRun" && commit.state == unleash_domain::RunState::Blocked)
    {
        super::spawn_mechanical_replay_for_run(state, run_id);
    }
    Ok(commit.receipt)
}

async fn pre_cancel_neutralize_dead_workers(
    state: &Arc<DaemonRuntimeState>,
    run_id: RunId,
    expected_revision: Revision,
    cid: CommandId,
    reason: &str,
) -> Result<bool, IpcError> {
    let pre_store = Arc::clone(&state.store);
    let pre_reason = reason.to_owned();
    let checkpoint_cursors = tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
        if !pre_store.is_run_cancellable_at_revision(run_id, expected_revision)? {
            return Ok(Vec::new());
        }
        crate::recovery::neutralize_reconciling_invocations_blocking(
            &pre_store,
            false,
            Some(run_id),
            &pre_reason,
        )
    })
    .await
    .map_err(|_| internal_ipc_error("Pré-neutralisation CancelRun interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

    let freed = !checkpoint_cursors.is_empty();
    for cursor in checkpoint_cursors {
        publish_committed_events_ordered(state, cursor.stream_id, cursor.sequence.as_u64(), 1, &[])
            .await;
    }
    Ok(freed)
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
    let wakeup_mechanical_run = step_ctx.mechanical_need_evidence.is_some();
    let run_id_for_wake = step_ctx.run_id;
    let commit = commit_accept_step_blocking(
        state,
        session,
        cmd,
        req,
        step_ctx.owner_proj,
        wire_digest,
        step_ctx.mechanical_need_evidence,
    )
    .await?;
    publish_step_decision_events(
        state,
        &commit.receipt,
        &commit.extra_event_cursors,
        !commit.replayed,
    )
    .await;
    if wakeup_mechanical_run && !commit.replayed {
        super::spawn_mechanical_replay_for_run(state, run_id_for_wake);
    }
    Ok(commit.receipt)
}

async fn commit_accept_step_blocking(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    req: AcceptStepRequest,
    owner_proj: ProjectId,
    wire_digest: Sha256Digest,
    mechanical_need_evidence: Option<(Sha256Digest, serde_json::Map<String, Value>)>,
) -> Result<unleash_store::workflow_simulations::StepDecisionCommit, IpcError> {
    let cid = cmd.command_id;
    let store = Arc::clone(&state.store);
    let actor_for_wire = session.actor_id.clone();
    let cmd_clone = cmd.clone();
    let daemon_epoch = state.daemon_epoch;
    tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
        let res = if let Some((expected_def_hash, admitted_facts)) = mechanical_need_evidence {
            store.accept_step_and_resolve_mechanical_need_evidence(
                req,
                expected_def_hash,
                daemon_epoch,
                admitted_facts,
                &crate::scheduler_wakeup::HARNESS_PROGRESS_POLICY,
            )?
        } else {
            store.accept_step_with(req, &crate::scheduler_wakeup::HARNESS_PROGRESS_POLICY)?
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
    .map_err(|_| internal_ipc_error("Acceptation étape interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
}

async fn publish_step_decision_events(
    state: &Arc<DaemonRuntimeState>,
    receipt: &CommandReceipt,
    extra_cursors: &[unleash_protocol::EventCursor],
    newly_committed: bool,
) {
    if !newly_committed {
        return;
    }
    let mut max_main = receipt.event_cursor;
    for cursor in extra_cursors {
        if cursor.stream_id == max_main.stream_id && cursor.sequence > max_main.sequence {
            max_main = *cursor;
        }
    }
    let hint = 1_usize.saturating_add(extra_cursors.len());
    publish_committed_events_ordered(
        state,
        max_main.stream_id,
        max_main.sequence.as_u64(),
        hint,
        &[],
    )
    .await;
    for cursor in extra_cursors {
        if cursor.stream_id != max_main.stream_id {
            publish_committed_events_ordered(
                state,
                cursor.stream_id,
                cursor.sequence.as_u64(),
                1,
                &[],
            )
            .await;
        }
    }
    if !extra_cursors.is_empty() {
        state.wake_scheduler();
    }
}

struct StepAcceptContext {
    owner_proj: ProjectId,
    run_id: RunId,
    attempt: i64,
    mechanical_need_evidence: Option<(Sha256Digest, serde_json::Map<String, Value>)>,
}

struct StepAcceptSnapshotRow {
    proj_str: String,
    run_str: String,
    attempt: i64,
    step_state: String,
    run_state: String,
    has_waiting_durable_replay: bool,
    def_hash_str: String,
}

struct StepAcceptSnapshotOutcome {
    owner_proj: ProjectId,
    run_id: RunId,
    attempt: i64,
    need_ev_meta: Option<(Sha256Digest, Vec<Sha256Digest>)>,
}

struct StepAcceptSnapshotQuery {
    step_str: String,
    allowed: Option<HashSet<ProjectId>>,
    cmd_proj: Option<ProjectId>,
    payload_run_id: Option<RunId>,
    payload_attempt: Option<u32>,
    ev_ids: Vec<String>,
}

fn read_step_accept_snapshot(
    conn: &Connection,
    q: &StepAcceptSnapshotQuery,
) -> Result<StepAcceptSnapshotOutcome, StoreError> {
    let row: Option<StepAcceptSnapshotRow> = conn
        .query_row(
            "SELECT m.project_id, s.run_id, s.step_attempt, s.state,
                    r.state,
                    EXISTS(
                        SELECT 1 FROM replay_workers w
                        WHERE w.run_id = r.run_id AND w.state = 'waiting_durable'
                    ),
                    v.content_hash
             FROM step_instances s
             JOIN workflow_runs r ON r.run_id = s.run_id
             JOIN workflow_versions v ON v.workflow_version_id = r.workflow_version_id
             JOIN missions m ON m.mission_id = r.mission_id
             WHERE s.step_id = ?1",
            [&q.step_str],
            |r| {
                Ok(StepAcceptSnapshotRow {
                    proj_str: r.get(0)?,
                    run_str: r.get(1)?,
                    attempt: r.get(2)?,
                    step_state: r.get(3)?,
                    run_state: r.get(4)?,
                    has_waiting_durable_replay: r.get(5)?,
                    def_hash_str: r.get(6)?,
                })
            },
        )
        .optional()?;
    let Some(row) = row else {
        return Err(hidden_resource_store());
    };
    let owner_proj: ProjectId = row.proj_str.parse()?;
    if q.allowed
        .as_ref()
        .is_some_and(|set| !set.contains(&owner_proj))
    {
        return Err(hidden_resource_store());
    }
    if q.cmd_proj.is_some_and(|p| p != owner_proj) {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: "Étape rattachée à un autre projet".to_owned(),
        });
    }
    let step_run_id: RunId = row.run_str.parse()?;
    if q.payload_run_id.is_some_and(|r| r != step_run_id) {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: "step_id n'appartient pas au run_id indiqué".to_owned(),
        });
    }
    if q.payload_attempt
        .is_some_and(|att| i64::from(att) != row.attempt)
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: "step_attempt diffère de la tentative courante de l'étape".to_owned(),
        });
    }
    let is_mechanical_need_evidence = row.run_state == "blocked"
        && row.step_state == "waiting_evidence"
        && row.has_waiting_durable_replay;
    check_run_safety_before_accept(conn, &row.run_str, is_mechanical_need_evidence)?;
    let (has_obs_or_judgment, evidence_hashes) = check_accept_step_evidences(
        conn,
        &q.ev_ids,
        owner_proj,
        &row.run_str,
        q.allowed.as_ref(),
    )?;
    if row.step_state == "waiting_evidence" && !has_obs_or_judgment {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::AutomationHumanStepRequired),
            message: "Une étape waiting_evidence exige au moins une preuve d'observation ou de jugement disponible".to_owned(),
        });
    }
    let need_ev_meta = if is_mechanical_need_evidence {
        let def_hash = row.def_hash_str.parse::<Sha256Digest>().map_err(|e| {
            StoreError::InvariantViolation(format!(
                "empreinte de définition invalide pour AcceptStep : {e}"
            ))
        })?;
        Some((def_hash, evidence_hashes))
    } else {
        None
    };
    Ok(StepAcceptSnapshotOutcome {
        owner_proj,
        run_id: step_run_id,
        attempt: row.attempt,
        need_ev_meta,
    })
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
    let query = StepAcceptSnapshotQuery {
        step_str: step_id.to_string(),
        allowed: session.allowed_projects.clone(),
        cmd_proj: cmd.project_id,
        payload_run_id: payload.run_id,
        payload_attempt: payload.step_attempt,
        ev_ids: payload
            .evidence_ids
            .iter()
            .map(ToString::to_string)
            .collect(),
    };

    tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
        let out =
            store_check.read_snapshot(move |conn, _| read_step_accept_snapshot(conn, &query))?;
        let mechanical_need_evidence = out.need_ev_meta.map(|(def_hash, evidence_hashes)| {
            (
                def_hash,
                load_admitted_facts_from_evidence_hashes(&store_check, evidence_hashes),
            )
        });
        Ok(StepAcceptContext {
            owner_proj: out.owner_proj,
            run_id: out.run_id,
            attempt: out.attempt,
            mechanical_need_evidence,
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture étape interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
}

fn load_admitted_facts_from_evidence_hashes(
    store: &UnleashStore,
    evidence_hashes: Vec<Sha256Digest>,
) -> serde_json::Map<String, Value> {
    let mut admitted_facts = serde_json::Map::new();
    for obj_hash in evidence_hashes {
        if let Ok(bytes) = store.read_verified_object_bytes(obj_hash)
            && let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(&bytes)
        {
            if let Some(Value::Object(facts)) = obj.get("admitted_facts") {
                for (k, v) in facts {
                    let _ = admitted_facts.insert(k.clone(), v.clone());
                }
            } else {
                for (k, v) in obj {
                    let _ = admitted_facts.insert(k, v);
                }
            }
        }
    }
    admitted_facts
}

fn check_run_safety_before_accept(
    conn: &Connection,
    run_str: &str,
    allow_waiting_durable_replay: bool,
) -> Result<(), StoreError> {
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

    let has_active_worker: bool = if allow_waiting_durable_replay {
        conn.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM replay_workers w
                 LEFT JOIN execution_reservation_owners ero ON ero.replay_worker_id = w.replay_worker_id
                 LEFT JOIN capacity_reservations cr ON cr.reservation_id = ero.reservation_id
                 WHERE w.run_id = ?1
                   AND (
                       w.state IN ('queued', 'admitted', 'running', 'checkpointing', 'reconciling')
                       OR (w.state = 'waiting_durable' AND cr.state = 'held')
                   )
             )",
            [run_str],
            |r| r.get(0),
        )?
    } else {
        conn.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM replay_workers
                 WHERE run_id = ?1
                   AND state IN ('queued', 'admitted', 'running', 'checkpointing', 'waiting_durable', 'reconciling')
             )",
            [run_str],
            |r| r.get(0),
        )?
    };
    if has_active_worker {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::PredecessorNotTerminal),
            message: "Le run possède encore des workers de replay actifs".to_owned(),
        });
    }
    Ok(())
}

struct EvidenceAcceptRow {
    kind: String,
    availability: String,
    e_run: Option<String>,
    a_run: Option<String>,
    proj_opt: Option<String>,
    obj_hash_s: String,
}

fn check_accept_step_evidences(
    conn: &Connection,
    evidence_ids: &[String],
    target_proj: ProjectId,
    target_run_str: &str,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(bool, Vec<Sha256Digest>), StoreError> {
    let mut has_obs_or_judgment = false;
    let mut verified_hashes = Vec::new();
    for ev_id in evidence_ids {
        let row: Option<EvidenceAcceptRow> = conn
            .query_row(
                "SELECT e.kind, e.availability, e.run_id, a.run_id, COALESCE(m.project_id, a.project_id), e.object_hash
                 FROM evidence e
                 LEFT JOIN workflow_runs r ON r.run_id = e.run_id
                 LEFT JOIN missions m ON m.mission_id = r.mission_id
                 LEFT JOIN actions a ON a.action_id = e.action_id
                 WHERE e.evidence_id = ?1",
                [ev_id],
                |r| {
                    Ok(EvidenceAcceptRow {
                        kind: r.get(0)?,
                        availability: r.get(1)?,
                        e_run: r.get(2)?,
                        a_run: r.get(3)?,
                        proj_opt: r.get(4)?,
                        obj_hash_s: r.get(5)?,
                    })
                },
            )
            .optional()?;
        let Some(EvidenceAcceptRow {
            kind,
            availability,
            e_run,
            a_run,
            proj_opt,
            obj_hash_s,
        }) = row
        else {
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
            if let Ok(digest) = obj_hash_s.parse::<Sha256Digest>() {
                verified_hashes.push(digest);
            }
        }
    }
    Ok((has_obs_or_judgment, verified_hashes))
}

#[cfg(test)]
pub(super) fn m16_definition(body: &Value, guard: &Value) -> unleash_harness::ast::Definition {
    unleash_harness::ast::decode(&serde_json::to_vec(&json!({
        "schema_version":"unleash.workflow.v1.2","workflow_id":"wf.test","version":1,"name":"Fixture","description":"M16",
        "model_policy":"forbidden","bindings":{},
        "budget":{"max_duration_seconds":60,"max_step_activations":20,"max_llm_calls":0,"max_output_tokens":0,"max_cost_microusd":0,"max_agent_executions":0,"max_concurrent_action_executions":1},
        "body":body,"completion":{"success_when":guard}
    })).unwrap()).unwrap()
}

#[test]
fn t_f006_008_m37_exhausted_repeat_fails_unless_simulation_was_cut_short() {
    let action = m16_batch_body().get("body").unwrap().clone();
    let simulate = |max, cap, until: Value| {
        let body = json!({"id":"again","kind":"repeat","max_iterations":max,
            "body":action,"until":until});
        let def = m16_definition(&body, &json!({"op":"exists","path":"/input/ok"}));
        simulate_ast_paths(
            &def,
            &Map::from_iter([("input".into(), json!({"ok":true}))]),
            0,
            cap,
        )
    };
    let never = json!({"op":"eq","path":"/input/ok","value":false});
    let incomplete = m16_definition(
        &json!({"id":"again","kind":"repeat","max_iterations":1,
            "body":m16_batch_body(),"until":never}),
        &json!({"op":"exists","path":"/input/ok"}),
    );
    let inputs = Map::from_iter([("input".into(), json!({"rows":[1,2],"ok":true}))]);
    assert_eq!(
        simulate_ast_paths(&incomplete, &inputs, 0, 1).status,
        StoreSimStatus::BoundedPartial
    );
    for n in [1, 2, 4] {
        let out = simulate(n, n, never.clone());
        assert_eq!(out.status, StoreSimStatus::Failed);
        assert_eq!(out.trace.get("failure_code").unwrap(), "LOOP_EXHAUSTED");
        assert_eq!(out.trace.get("completion_satisfied").unwrap(), false);
    }
    for partial in [
        simulate(5, 8, never.clone()),
        simulate(3, 2, never),
        simulate(2, 8, json!({"op":"eq","path":"/input/absent","value":true})),
    ] {
        assert_eq!(partial.status, StoreSimStatus::BoundedPartial);
        assert!(partial.trace.get("failure_code").is_none());
    }
    assert_eq!(
        simulate(1, 1, json!({"op":"exists","path":"/input/ok"})).status,
        StoreSimStatus::Completed
    );
}

#[test]
fn t_f006_008_m16_stop_on_fail() {
    let fail = |id: &str| json!({"kind":"fail","id":id,"code":"STOP","message":"stop"});
    let def = m16_definition(
        &json!({"id":"seq","kind":"sequence","steps":[fail("first"),fail("second")]}),
        &json!({"op":"exists","path":"/input/ok"}),
    );
    let out = simulate_ast_paths(
        &def,
        &Map::from_iter([("input".to_owned(), json!({"ok":true}))]),
        0,
        8,
    );
    assert_eq!(out.trace.get("steps").unwrap().as_array().unwrap().len(), 1);
    assert_eq!(out.trace.get("completion_satisfied").unwrap(), false);
    assert_eq!(out.status, StoreSimStatus::Failed);
    assert_eq!(out.trace.get("failure_code").unwrap(), "STOP");
}

#[test]
fn t_f006_008_m16_choice_sees_each_row() {
    let action = |id: &str| json!({"id":id,"kind":"action","operation":{"id":"demo.data.observe","version":1},"contract_profile":{"id":"demo.contract.observe","version":1},"scope_key":"selected.exports","inputs":{},"timeout_seconds":5,"max_attempts":1,"retry_policy":"never"});
    let def = m16_definition(
        &json!({"id":"rows","kind":"for_each","items":{"source":"path","path":"/input/rows"},"max_items":2,"batch_size":1,
        "body":{"id":"choose","kind":"choice","cases":[{"when":{"op":"eq","path":"/items/rows/value/kind","value":"a"},"then":action("left")}],"otherwise":action("right")}}),
        &json!({"op":"exists","path":"/input/rows"}),
    );
    let out = simulate_ast_paths(
        &def,
        &Map::from_iter([(
            "input".to_owned(),
            json!({"rows":[{"kind":"a"},{"kind":"b"}]}),
        )]),
        0,
        8,
    );
    assert_eq!(out.trace.pointer("/steps/0/node_id").unwrap(), "left");
    assert_eq!(out.trace.pointer("/steps/1/node_id").unwrap(), "right");
    assert_eq!(out.status, StoreSimStatus::Completed);
}

#[test]
fn t_f006_008_astra_025_simulation_stops_at_impossible_parallel_join() {
    let fail = |id: &str, code: &str| json!({"kind":"fail","id":id,"code":code,"message":"stop"});
    let fixtures = Map::from_iter([("input".to_owned(), json!({"ok":true}))]);
    let completion = json!({"op":"exists","path":"/input/ok"});
    for (body, expected_steps) in [
        (
            json!({"id":"p","kind":"parallel","join":"all","branches":[
                fail("first", "FIRST"), fail("unreachable", "LATE")]}),
            vec!["first"],
        ),
        (
            json!({"id":"p","kind":"parallel","join":"quorum","required_successes":2,"branches":[
                fail("first", "FIRST"), fail("second", "SECOND"), fail("unreachable", "LATE")]}),
            vec!["first", "second"],
        ),
    ] {
        let out = simulate_ast_paths(&m16_definition(&body, &completion), &fixtures, 0, 8);
        let steps: Vec<_> = out
            .trace
            .get("steps")
            .and_then(Value::as_array)
            .unwrap()
            .iter()
            .map(|step| step.get("node_id").and_then(Value::as_str).unwrap())
            .collect();
        assert_eq!(steps, expected_steps);
        assert_eq!(out.status, StoreSimStatus::Failed);
        assert_eq!(
            out.trace.get("failure_code").and_then(Value::as_str),
            Some("FIRST")
        );
    }
}

#[test]
fn t_f006_008_m16_unknown_does_not_win_join() {
    let fail = |id: &str| json!({"kind":"fail","id":id,"code":"STOP","message":"stop"});
    let def = m16_definition(
        &json!({"id":"p","kind":"parallel","join":"any_success","branches":[
        {"id":"c","kind":"choice","cases":[{"when":{"op":"eq","path":"/input/missing","value":true},"then":fail("a")}],"otherwise":fail("b")},fail("fallback")]}),
        &json!({"op":"exists","path":"/input/ok"}),
    );
    let out = simulate_ast_paths(
        &def,
        &Map::from_iter([("input".to_owned(), json!({"ok":true}))]),
        0,
        8,
    );
    assert_eq!(out.trace.pointer("/steps/0/node_id").unwrap(), "fallback");
    assert_eq!(out.trace.get("completion_satisfied").unwrap(), false);
    assert_eq!(out.status, StoreSimStatus::BoundedPartial);
}

#[cfg(test)]
pub(super) fn m16_batch_body() -> Value {
    let action = |id: &str| {
        json!({"id":id,"kind":"action","operation":{"id":"demo.data.observe","version":1},
        "contract_profile":{"id":"demo.contract.observe","version":1},"scope_key":"selected.exports",
        "inputs":{},"timeout_seconds":5,"max_attempts":1,"retry_policy":"never"})
    };
    let choose = json!({"id":"summary","kind":"choice","cases":[
        {"when":{"op":"eq","path":"/items/rows/batch/is_last","value":false},"then":action("more")},
        {"when":{"op":"eq","path":"/items/rows/batch/completed_count","value":1},"then":action("tail")}
    ],"otherwise":action("full")});
    json!({"id":"rows","kind":"for_each","items":{"source":"path","path":"/input/rows"},
           "max_items":4,"batch_size":2,"body":action("row"),"after_batch":choose})
}

#[cfg(test)]
pub(super) fn m16_simulated_actions(document: &Value, inputs: &Map<String, Value>) -> Vec<String> {
    let def = unleash_harness::ast::decode(&serde_json::to_vec(document).unwrap()).unwrap();
    let out = simulate_ast_paths(
        &def,
        &Map::from_iter([("input".into(), json!(inputs))]),
        0,
        64,
    );
    assert_eq!(out.status, StoreSimStatus::Completed);
    assert_eq!(out.trace.get("completion_satisfied").unwrap(), true);
    out.trace
        .get("steps")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.get("node_id").unwrap().as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn t_f006_008_m37_decisive_terms_survive_unknown_values_in_both_orders() {
    let fixtures = Map::from_iter([("input".into(), json!({"yes":true}))]);
    for guard in [
        json!({"op":"exists","path":"/facts/unseen"}),
        json!({"op":"not","term":{"op":"eq","path":"/input/yes","value":42}}),
    ] {
        let def = m16_definition(&m16_batch_body(), &guard);
        assert_eq!(
            evaluate_guard_with_fixtures(def.success_when(), &fixtures),
            None
        );
    }
    let unknown = json!({"op":"eq","path":"/input/missing","value":true});
    for (op, expected) in [("any", true), ("all", false)] {
        let decisive = json!({"op":"eq","path":"/input/yes","value":expected});
        for terms in [json!([unknown, decisive]), json!([decisive, unknown])] {
            let def = m16_definition(&m16_batch_body(), &json!({"op":op,"terms":terms}));
            assert_eq!(
                evaluate_guard_with_fixtures(def.success_when(), &fixtures),
                Some(expected)
            );
        }
    }
}

#[test]
fn t_f006_008_m16_after_batch_uses_each_closed_batch() {
    let body = m16_batch_body();
    let simulate = |rows: Value, node: &Value, cap| {
        let def = m16_definition(node, &json!({"op":"exists","path":"/input/rows"}));
        simulate_ast_paths(
            &def,
            &Map::from_iter([("input".into(), json!({"rows":rows}))]),
            0,
            cap,
        )
    };
    for (rows, steps) in [
        (json!([]), vec![]),
        (json!([1, 2]), vec!["row", "row", "full"]),
        (json!([1, 2, 3]), vec!["row", "row", "more", "row", "tail"]),
        (
            json!([1, 2, 3, 4]),
            vec!["row", "row", "more", "row", "row", "full"],
        ),
    ] {
        let out = simulate(rows, &body, 8);
        let ids: Vec<_> = out
            .trace
            .get("steps")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s.get("node_id").unwrap().as_str().unwrap())
            .collect();
        assert_eq!(ids, steps);
        assert_eq!(out.status, StoreSimStatus::Completed);
    }
    let mut fail = body.clone();
    *fail.get_mut("after_batch").unwrap() =
        json!({"id":"stop","kind":"fail","code":"STOP","message":"stop"});
    let stopped = simulate(json!([1, 2, 3]), &fail, 8);
    assert_eq!(stopped.status, StoreSimStatus::Failed);
    assert_eq!(stopped.trace.pointer("/steps/2/node_id").unwrap(), "stop");
    assert!(stopped.trace.pointer("/steps/3").is_none());
    let partial = simulate(json!([1, 2, 3]), &body, 2);
    assert_eq!(partial.status, StoreSimStatus::BoundedPartial);
    assert!(partial.trace.pointer("/steps/2").is_none());
}

#[test]
fn t_f006_008_for_each_projects_closed_counts_before_completion() {
    let count = "/results/rows/outputs/completed_count";
    let missing = json!({"op":"not","term":{"op":"exists","path":count}});
    let positive = json!({"op":"gt","path":count,"value":0});
    let optional = json!({"op":"any","terms":[missing,positive]});
    let batches = json!({"op":"eq","path":"/results/rows/outputs/batch_count","value":2});
    for (rows, guard, expected) in [
        (json!([]), optional, false),
        (json!([]), json!({"op":"exists","path":"/results"}), false),
        (json!([1, 2, 3]), batches, true),
    ] {
        let def = m16_definition(&m16_batch_body(), &guard);
        let fixtures = Map::from_iter([("input".into(), json!({"rows":rows}))]);
        let out = simulate_ast_paths(&def, &fixtures, 0, 8);
        assert_eq!(out.status, StoreSimStatus::Completed);
        assert_eq!(
            out.trace
                .get("completion_satisfied")
                .and_then(Value::as_bool),
            Some(expected)
        );
    }
}

#[test]
fn t_f006_008_inner_counts_expire_between_rows() {
    let action = |id: &str| {
        let mut a = m16_batch_body().get("body").unwrap().clone();
        *a.get_mut("id").unwrap() = json!(id);
        a
    };
    let read = json!({"id":"read","kind":"sequence","steps":[action("observe")]});
    let once = json!({"id":"once","kind":"repeat","max_iterations":1,
        "body":read,"until":{"op":"eq","path":"/results/read/status","value":"succeeded"}});
    let inner = json!({"id":"inner","kind":"for_each","max_items":1,"batch_size":1,
        "items":{"source":"path","path":"/items/outer/value"},"body":once});
    let second = json!({"op":"eq","path":"/items/outer/index","value":1});
    let zero = json!({"op":"eq","path":"/results/inner/outputs/completed_count","value":0});
    let check = json!({"id":"check","kind":"choice","cases":[{
        "when":{"op":"all","terms":[second,zero]},
        "then":{"id":"stale","kind":"fail","code":"STALE","message":"stale count"}
    }],"otherwise":action("record")});
    let outer = json!({"id":"outer","kind":"for_each","max_items":2,"batch_size":2,
        "items":{"source":"path","path":"/input/rows"},
        "body":{"id":"each","kind":"sequence","steps":[inner,check]}});
    let def = m16_definition(&outer, &json!({"op":"exists","path":"/input/rows"}));
    let rows = vec![json!([]), json!([1])];
    let fixtures = Map::from_iter([("input".into(), json!({"rows":rows}))]);
    let out = simulate_ast_paths(&def, &fixtures, 0, 16);
    assert_eq!(out.status, StoreSimStatus::BoundedPartial);
    assert!(out.trace.get("failure_code").is_none());
}

#[test]
fn t_f006_008_partial_facts_do_not_select_an_unobserved_fallback() {
    let action = m16_batch_body().get("body").unwrap().clone();
    let body = json!({"id":"route","kind":"choice","cases":[{
        "when":{"op":"exists","path":"/facts/review/decision"},
        "then":{"kind":"fail","id":"manual","code":"STOP","message":"manual"}
    }],"otherwise":action});
    let def = m16_definition(&body, &json!({"op":"exists","path":"/input/ok"}));
    let mut fixtures = Map::from_iter([
        ("input".into(), json!({"ok":true})),
        ("facts".into(), json!({"review":{"started":true}})),
    ]);
    let out = simulate_ast_paths(&def, &fixtures, 0, 8);
    assert_eq!(out.status, StoreSimStatus::BoundedPartial);
    assert_eq!(out.trace.get("steps"), Some(&json!([])));
    fixtures.insert("facts".into(), json!({"review":{"decision":null}}));
    assert_eq!(
        simulate_ast_paths(&def, &fixtures, 0, 8).status,
        StoreSimStatus::Failed
    );
}

#[test]
fn t_f006_008_composite_nodes_export_the_selected_fixture() {
    let leaf = m16_batch_body().get("body").unwrap().clone();
    let guard = json!({"op":"exists","path":"/input/ok"});
    let route = json!({"id":"route","kind":"choice","cases":[{"when":guard,"then":leaf}],
        "otherwise":{"id":"fail","kind":"fail","code":"STOP","message":"unselected"}});
    let once = json!({"id":"once","kind":"repeat","max_iterations":1,"until":guard,"body":route});
    let group = json!({"id":"group","kind":"sequence","steps":[once]});
    let body = json!({"id":"root","kind":"parallel","join":"any_success","branches":[group,
        {"id":"late","kind":"fail","code":"LATE","message":"unvisited"}]});
    let fixtures = Map::from_iter([
        ("input".into(), json!({"ok":true})),
        (
            "results".into(),
            json!({"row":{"status":"succeeded","outputs":{"mutation_count":0}}}),
        ),
    ]);
    let path = "/results/root/outputs/branches/group/outputs/last_outputs/mutation_count";
    for (guard, expected) in [
        (json!({"op":"eq","path":path,"value":0}), true),
        (
            json!({"op":"not","term":{"op":"exists","path":path}}),
            false,
        ),
    ] {
        let out = simulate_ast_paths(&m16_definition(&body, &guard), &fixtures, 0, 8);
        assert_eq!(
            out.trace.get("completion_satisfied"),
            Some(&json!(expected))
        );
    }
}

#[test]
fn t_f006_008_parallel_uses_only_the_branches_reached_in_this_run() {
    let action = |id: &str| {
        let mut a = m16_batch_body().get("body").unwrap().clone();
        *a.get_mut("id").unwrap() = json!(id);
        a
    };
    let body = json!({"id":"group","kind":"parallel","join":"any_success",
        "branches":[action("first"),action("second")]});
    let guard = json!({"op":"all","terms":[
        {"op":"eq","path":"/results/group/outputs/branches/first/outputs/mutation_count","value":0},
        {"op":"not","term":{"op":"exists","path":"/results/group/outputs/branches/second"}}
    ]});
    let first = json!({"status":"succeeded","outputs":{"mutation_count":0}});
    let stale = json!({"status":"succeeded","outputs":{"branches":{"second":first}}});
    let fixtures = Map::from_iter([("results".into(), json!({"first":first,"group":stale}))]);
    let out = simulate_ast_paths(&m16_definition(&body, &guard), &fixtures, 0, 8);
    assert_eq!(out.trace.pointer("/steps/0/node_id"), Some(&json!("first")));
    assert!(out.trace.pointer("/steps/1").is_none());
    assert_eq!(out.trace.get("completion_satisfied"), Some(&json!(true)));
}

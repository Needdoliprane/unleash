// SPDX-License-Identifier: Apache-2.0
//! Handlers IPC pour le cycle de vie complet des automatisations (`F019`, `Q-20`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use unleash_domain::{
    AuthorityGeneration, CommandId, EvidenceId, ModelPolicy, ProjectId, RegistryVersionId,
    RequestId, Revision, RunId, Sha256Digest, TimestampMs,
};
use unleash_harness::ast::{self, Join, Node, NodeKind};
use unleash_harness::compiler::{validate_local_references, validate_result_visibility};
use unleash_harness::contract::VerdictStatus;
use unleash_harness::engine::automation::csv::{
    AutomationDataRevision, CsvParseProfile, CsvSchema, MAX_CSV_ROWS, import_csv_revision,
};
use unleash_harness::engine::automation::evaluator::{
    AutomationEvaluationRequest, EvaluationClaimCheck, EvaluationSampleData,
    evaluate_automation_for_publication,
};
use unleash_harness::engine::automation::replay::{
    BatchSummary, EffectBarrierRegistry, EffectStatus, ReplayActionPort, ReplayExecutionBudget,
    TargetObservation, execute_mechanical_replay_with_capabilities,
};
use unleash_harness::engine::automation::{
    AutomationError, ExecutionMode, ModelDispatchGate, NullModelPort, builtin_replay_capabilities,
    validate_workflow_mode,
};
use unleash_harness::profile::Profile;
use unleash_harness::templates::{
    CsvSeparator, GuidedTemplateId, compile_template, compute_activation_bound,
    validate_template_params,
};
use unleash_harness::values::Root;
use unleash_protocol::dto::workflows_auto::{
    AutomationDraftOrigin, AutomationDraftProjection, AutomationDraftState,
    AutomationEvaluationProjection, AutomationEvaluationState, AutomationMode,
    AutomationSummaryItem, AutomationVersionModeProjection, AutomationVersionProjection,
    CreateAutomationDraftPayload, DeprecateAutomationVersionPayload,
    EvaluateAutomationDraftPayload, EvaluationTargetCategory, GetAutomationDraftQuery,
    GetAutomationEvaluationQuery, GetAutomationVersionQuery, LearnAutomationPayload,
    PublishAutomationVersionPayload, RepairAutomationPayload, RevokeAutomationVersionPayload,
    SaveAutomationDraftPayload, SearchAutomationsQuery, SearchAutomationsResponse,
    ValidateAutomationDraftPayload,
};
use unleash_protocol::{
    CommandEnvelope, CommandReceipt, IpcError, QueryEnvelope, QueryResponse, ReasonCode,
    canonical_sha256, canonicalize_to_vec,
};
use unleash_store::automations::{
    AutomationDraftCommit, AutomationDraftRecord, AutomationDraftState as StoreDraftState,
    AutomationEvaluationRecord, AutomationEvaluationState as StoreEvalState,
    AutomationMode as StoreAutomationMode, AutomationModePublicationSpec, AutomationModelPolicy,
    AutomationOriginKind, AutomationTargetCategory, AutomationValidationCommit,
    AutomationVersionCommit, AutomationVersionRecord, CreateAutomationDraftRequest,
    DeprecateAutomationVersionRequest, EvaluateAutomationDraftRequest, LearnAutomationRequest,
    PublishAutomationVersionRequest, RepairAutomationRequest, RevokeAutomationVersionRequest,
    SaveAutomationDraftRequest, ValidateAutomationDraftRequest,
};
use unleash_store::{
    ProjectRecord, SnapshotProjection, StoreError, UnleashStore, WriteCriticality,
};
use uuid::Uuid;

use super::common::{
    MAX_EVIDENCE_IDS_COUNT, MAX_ORACLES_COUNT, MAX_REASON_BYTES, MAX_TEXT_REF_BYTES,
    ReplayCheckSpec, StagedCasGuard, automation_mode_from_store, automation_mode_to_store,
    check_authority, check_query_resource_scope, check_replay_by_wire,
    check_write_preconditions_tx, deterministic_uuid, domain_model_policy_to_store,
    ensure_command_scope, ensure_project_exists_conn, ensure_project_fk_visible,
    finalize_cas_guards_on_success, hidden_resource_store, invalid_cmd_err, model_policy_to_domain,
    parse_expected_draft_revision, parse_page_cursor, parse_supported_mode_str,
    persist_wire_record_blocking, read_watermark_conn, reason_cmd_err, required_policy_for_mode,
    rollback_cas_guards, scope_kind_to_str, session_allows_project, stage_cas_bytes_safe,
    validate_bounded_draft_bytes, validate_bounded_text, validate_page_size,
    validate_query_envelope_project, wire_digest_and_hex,
};
use super::data::{parse_profile_for_hash, read_project_relative_file};
use crate::auth::AuthenticatedSession;
use crate::error::store_error_to_ipc_error;
use crate::ipc::{
    DaemonRuntimeState, decode_command_payload, decode_query_payload, ensure_principal_registered,
    internal_ipc_error, invalid_projection, publish_command_events, query_projection_response,
};

const SUPPORTED_EVAL_ORACLES: &[&str] = &[
    "schema",
    "template",
    "parameters",
    "bounds",
    "references",
    "mode",
    "model_policy",
    "no_external_effects",
    "external_effect_isolation",
    "dry_run",
    "data_revision",
    "all_matched",
    "budget",
    "replay",
];

/// Dispatch des 9 commandes du cycle de vie des automatisations (`Create`..`Repair`).
pub(super) async fn try_dispatch_command(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Option<Result<CommandReceipt, IpcError>> {
    match cmd.command_type.as_str() {
        "CreateAutomationDraft" => Some(cmd_create_automation_draft(state, session, cmd).await),
        "SaveAutomationDraft" => Some(cmd_save_automation_draft(state, session, cmd).await),
        "ValidateAutomationDraft" => Some(cmd_validate_automation_draft(state, session, cmd).await),
        "EvaluateAutomationDraft" => Some(cmd_evaluate_automation_draft(state, session, cmd).await),
        "PublishAutomationVersion" => {
            Some(cmd_publish_automation_version(state, session, cmd).await)
        }
        "DeprecateAutomationVersion" | "RevokeAutomationVersion" => {
            Some(cmd_version_lifecycle(state, session, cmd).await)
        }
        "LearnAutomation" => Some(cmd_learn_automation(state, session, cmd).await),
        "RepairAutomation" => Some(cmd_repair_automation(state, session, cmd).await),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// 4 Requêtes Automations (Search, Draft, Version, Evaluation)
// ---------------------------------------------------------------------------

/// Recherche paginée des versions d'automatisations visibles (`SearchAutomations`).
pub(super) async fn query_search_automations(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let payload: SearchAutomationsQuery = decode_query_payload(query)?;
    let page_size = validate_page_size(payload.page_size)?;
    let offset = parse_page_cursor(payload.opaque_cursor.as_deref())?;
    if payload
        .query
        .as_deref()
        .is_some_and(|s| s.len() > MAX_TEXT_REF_BYTES)
        || payload
            .status
            .as_deref()
            .is_some_and(|s| s.len() > MAX_TEXT_REF_BYTES)
    {
        return Err(invalid_projection());
    }
    validate_query_envelope_project(session, query.project_id)?;

    let scope_kind_filter = payload
        .scope_kind
        .map(scope_kind_to_str)
        .transpose()?
        .map(ToOwned::to_owned);
    let mode_filter = payload
        .mode
        .map(|m| automation_mode_to_store(m).ok_or_else(invalid_projection))
        .transpose()?;
    let text_filter = payload
        .query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let status_filter = payload
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let req_proj = query.project_id;
    let allowed = session.allowed_projects.clone();
    let stream_id = state.stream_id;
    let store = Arc::clone(&state.store);

    let (resp, cursor) = tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
        store.read_snapshot(|conn, _| {
            let watermark = read_watermark_conn(conn, stream_id)?;
            let all_items = collect_scoped_automation_summaries_conn(
                conn,
                &SearchFilterParams {
                    scope_kind: scope_kind_filter.as_deref(),
                    req_proj,
                    status: status_filter.as_deref(),
                    text_query: text_filter.as_deref(),
                    mode_filter,
                    allowed: allowed.as_ref(),
                },
            )?;
            let items: Vec<AutomationSummaryItem> = all_items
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
            Ok((SearchAutomationsResponse { items, next_cursor }, watermark))
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Recherche d'automatisations interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(
        query.request_id,
        SnapshotProjection {
            value: resp,
            cursor,
        },
    )
}

struct SearchFilterParams<'a> {
    scope_kind: Option<&'a str>,
    req_proj: Option<ProjectId>,
    status: Option<&'a str>,
    text_query: Option<&'a str>,
    mode_filter: Option<StoreAutomationMode>,
    allowed: Option<&'a HashSet<ProjectId>>,
}

fn escape_sql_like(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('%');
    for ch in raw.chars() {
        match ch {
            '%' | '_' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            c => out.push(c),
        }
    }
    out.push('%');
    out
}

fn collect_scoped_automation_summaries_conn(
    conn: &Connection,
    filter: &SearchFilterParams<'_>,
) -> Result<Vec<AutomationSummaryItem>, StoreError> {
    let text_like = filter.text_query.map(escape_sql_like);
    let req_owner_key = filter.req_proj.map(|p| p.to_string());
    let mut stmt = conn.prepare(
        "SELECT av.automation_version_id, rv.entry_id, rv.scope_kind, rv.scope_owner_key,
                rv.version, rv.publication_state
         FROM automation_versions av
         JOIN registry_versions rv ON rv.registry_version_id = av.registry_version_id
         WHERE (?1 IS NULL OR rv.scope_kind = ?1)
           AND (?2 IS NULL OR rv.scope_owner_key = ?2)
           AND (?3 IS NULL OR rv.publication_state = ?3)
           AND (?4 IS NULL OR rv.entry_id LIKE ?4 ESCAPE '\\' OR av.automation_version_id LIKE ?4 ESCAPE '\\')
         ORDER BY rv.published_at_ms DESC, av.automation_version_id ASC",
    )?;
    let rows = stmt.query_map(
        params![filter.scope_kind, req_owner_key, filter.status, text_like],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, String>(5)?,
            ))
        },
    )?;

    let mut out = Vec::new();
    for item in rows {
        let (av_id, entry_id, scope_kind, scope_owner_key, ver_i64, pub_state) = item?;
        if !automation_scope_visible(
            &scope_kind,
            &scope_owner_key,
            filter.req_proj,
            filter.allowed,
        )? {
            continue;
        }
        let modes = load_version_modes_conn(conn, &av_id)?;
        let version = u32::try_from(ver_i64).unwrap_or(0);
        for mode in modes {
            if filter.mode_filter.is_some_and(|wanted| wanted != mode) {
                continue;
            }
            out.push(AutomationSummaryItem {
                automation_id: entry_id.clone(),
                version,
                mode: automation_mode_from_store(mode),
                model_policy: required_policy_for_mode(mode),
                status: pub_state.clone(),
            });
        }
    }
    Ok(out)
}

fn automation_scope_visible(
    scope_kind: &str,
    scope_owner_key: &str,
    req_proj: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<bool, StoreError> {
    if scope_kind == "project" {
        let owner: ProjectId = scope_owner_key.parse()?;
        if allowed.is_some_and(|set| !set.contains(&owner)) {
            return Ok(false);
        }
        if req_proj.is_some_and(|p| p != owner) {
            return Ok(false);
        }
        Ok(true)
    } else {
        Ok(req_proj.is_none())
    }
}

fn load_version_modes_conn(
    conn: &Connection,
    av_id: &str,
) -> Result<Vec<StoreAutomationMode>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT automation_mode FROM automation_version_modes
         WHERE automation_version_id = ?1
         ORDER BY CASE automation_mode WHEN 'replay' THEN 0 ELSE 1 END, automation_mode ASC",
    )?;
    let rows = stmt.query_map([av_id], |r| r.get::<_, String>(0))?;
    let mut modes = Vec::new();
    for row in rows {
        let mode_str = row?;
        match mode_str.as_str() {
            "replay" => modes.push(StoreAutomationMode::Replay),
            "supervised" => modes.push(StoreAutomationMode::Supervised),
            other => {
                return Err(StoreError::StorageCorrupt(format!(
                    "Mode automation inconnu : {other}"
                )));
            }
        }
    }
    Ok(modes)
}

/// Lecture d'un brouillon d'automatisation (`GetAutomationDraft`).
pub(super) async fn query_automation_draft(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let payload: GetAutomationDraftQuery = decode_query_payload(query)?;
    validate_query_envelope_project(session, query.project_id)?;

    if payload.draft_id.len() > MAX_TEXT_REF_BYTES
        || payload.draft_id.trim().is_empty()
        || payload.revision == Some(0)
    {
        return Err(invalid_projection());
    }
    let draft_id = payload.draft_id.clone();
    let store = Arc::clone(&state.store);
    let allowed = session.allowed_projects.clone();
    let req_proj = query.project_id;
    let snap = tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
        store.read_snapshot(|conn, _| {
            let proj_opt: Option<String> = conn
                .query_row(
                    "SELECT project_id FROM automation_drafts WHERE draft_id = ?1",
                    [&draft_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(proj_s) = proj_opt else {
                return Err(hidden_resource_store());
            };
            let owner: ProjectId = proj_s.parse()?;
            if allowed.as_ref().is_some_and(|set| !set.contains(&owner))
                || req_proj.is_some_and(|p| p != owner)
            {
                return Err(hidden_resource_store());
            }
            Ok(())
        })?;
        store.get_automation_draft(&draft_id)
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture brouillon automatisation interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    check_query_resource_scope(session, query.project_id, Some(snap.value.project_id))?;

    if let Some(expected_rev) = payload.revision
        && snap.value.revision.as_u64() != expected_rev
    {
        return Err(StoreError::RevisionConflict {
            current_revision: snap.value.revision,
            expected_revision: Revision::new(expected_rev),
            command_id: None,
        }
        .to_ipc_error());
    }
    let proj =
        draft_record_to_projection(snap.value).map_err(|e| store_error_to_ipc_error(&e, None))?;
    query_projection_response(
        query.request_id,
        SnapshotProjection {
            value: proj,
            cursor: snap.cursor,
        },
    )
}

fn draft_record_to_projection(
    rec: AutomationDraftRecord,
) -> Result<AutomationDraftProjection, StoreError> {
    let origin_kind = match rec.origin_kind {
        AutomationOriginKind::Manual => AutomationDraftOrigin::Manual,
        AutomationOriginKind::Learn => AutomationDraftOrigin::Learn,
        AutomationOriginKind::Repair => AutomationDraftOrigin::Repair,
        AutomationOriginKind::Derived => AutomationDraftOrigin::Derived,
    };
    let state = match rec.state {
        StoreDraftState::Draft => AutomationDraftState::Draft,
        StoreDraftState::Validated => AutomationDraftState::Validated,
        StoreDraftState::Published => AutomationDraftState::Published,
        StoreDraftState::Archived => AutomationDraftState::Archived,
    };
    let supported_modes = rec
        .supported_modes
        .iter()
        .map(|m| parse_supported_mode_str(m))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(AutomationDraftProjection {
        draft_id: rec.draft_id,
        project_id: rec.project_id,
        entry_id: rec.entry_id,
        origin_kind,
        source_automation_version_id: rec.source_automation_version_id,
        source_run_id: rec.source_run_id,
        discovery_receipt_id: rec.discovery_receipt_id,
        design_invocation_id: rec.design_invocation_id,
        content_hash: rec.content_hash,
        supported_modes,
        validation_report_id: rec.validation_report_id,
        state,
        revision: rec.revision.as_u64(),
        created_by_principal_id: rec.created_by_principal_id,
        created_at_ms: rec.created_at_ms.as_i64(),
        updated_at_ms: rec.updated_at_ms.as_i64(),
    })
}

/// Lecture d'une version d'automatisation publiée (`GetAutomationVersion`).
pub(super) async fn query_automation_version(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let payload: GetAutomationVersionQuery = decode_query_payload(query)?;
    validate_query_envelope_project(session, query.project_id)?;

    if payload
        .automation_version_id
        .as_deref()
        .is_some_and(|s| s.len() > MAX_TEXT_REF_BYTES)
        || payload
            .entry_id
            .as_deref()
            .is_some_and(|s| s.len() > MAX_TEXT_REF_BYTES)
    {
        return Err(invalid_projection());
    }
    let by_id = payload
        .automation_version_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let by_key = match (
        payload
            .entry_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        payload.version,
    ) {
        (Some(entry_id), Some(ver)) if ver >= 1 => Some((entry_id.to_owned(), ver)),
        (None, None) => None,
        _ => return Err(invalid_projection()),
    };
    if by_id.is_none() && by_key.is_none() {
        return Err(invalid_projection());
    }
    let target_id_opt = by_id.map(ToOwned::to_owned);
    let req_proj = query.project_id;
    let allowed = session.allowed_projects.clone();
    let store = Arc::clone(&state.store);

    let snap = tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
        let av_id = if let Some(id) = target_id_opt {
            verify_automation_version_visible(&store, &id, req_proj, allowed.as_ref())?;
            id
        } else {
            let Some((entry_id, ver)) = by_key else {
                return Err(StoreError::InvalidArgument {
                    reason: None,
                    message: "Identifiant de version requis".to_owned(),
                });
            };
            resolve_automation_version_id_by_key(
                &store,
                &entry_id,
                ver,
                req_proj,
                allowed.as_ref(),
            )?
        };
        store.get_automation_version(&av_id)
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture version automatisation interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    let owner_project =
        owner_project_of_version(&snap.value).map_err(|e| store_error_to_ipc_error(&e, None))?;
    check_query_resource_scope(session, query.project_id, owner_project)?;

    let projection = version_record_to_projection(snap.value);
    query_projection_response(
        query.request_id,
        SnapshotProjection {
            value: projection,
            cursor: snap.cursor,
        },
    )
}

fn verify_automation_version_visible(
    store: &UnleashStore,
    av_id: &str,
    req_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(), StoreError> {
    store.read_snapshot(|conn, _| {
        let row: Option<(String, String)> = conn
            .query_row(
                "SELECT rv.scope_kind, rv.scope_owner_key
                 FROM automation_versions av
                 JOIN registry_versions rv ON rv.registry_version_id = av.registry_version_id
                 WHERE av.automation_version_id = ?1",
                [av_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((scope_kind, owner_key)) = row else {
            return Err(hidden_resource_store());
        };
        if !automation_scope_visible(&scope_kind, &owner_key, req_project, allowed)? {
            return Err(hidden_resource_store());
        }
        Ok(())
    })
}

fn resolve_automation_version_id_by_key(
    store: &UnleashStore,
    entry_id: &str,
    version: u32,
    req_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<String, StoreError> {
    store.read_snapshot(|conn, _| {
        let mut stmt = conn.prepare(
            "SELECT av.automation_version_id, rv.scope_kind, rv.scope_owner_key
             FROM automation_versions av
             JOIN registry_versions rv ON rv.registry_version_id = av.registry_version_id
             WHERE rv.entry_kind = 'automation' AND rv.entry_id = ?1 AND rv.version = ?2
             ORDER BY rv.published_at_ms DESC",
        )?;
        let rows: Vec<(String, String, String)> = stmt
            .query_map(params![entry_id, i64::from(version)], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(req_p) = req_project {
            let req_str = req_p.to_string();
            if let Some((id, _, _)) = rows
                .iter()
                .find(|(_, sk, owner)| sk == "project" && owner == &req_str)
            {
                return Ok(id.clone());
            }
            return Err(hidden_resource_store());
        }
        for (id, sk, owner) in &rows {
            if automation_scope_visible(sk, owner, req_project, allowed)? {
                return Ok(id.clone());
            }
        }
        Err(hidden_resource_store())
    })
}

fn owner_project_of_version(
    rec: &AutomationVersionRecord,
) -> Result<Option<ProjectId>, StoreError> {
    if rec.scope_kind == "project" {
        Ok(Some(rec.scope_owner_key.parse()?))
    } else {
        Ok(None)
    }
}

fn version_record_to_projection(rec: AutomationVersionRecord) -> AutomationVersionProjection {
    let reg_uuid = rec
        .registry_version_id
        .parse::<Uuid>()
        .unwrap_or_else(|_| deterministic_uuid("registry-version", &rec.registry_version_id));
    AutomationVersionProjection {
        automation_version_id: rec.automation_version_id,
        registry_version_id: RegistryVersionId::from_uuid(reg_uuid),
        parameter_schema_hash: rec.parameter_schema_hash.as_prefixed_str(),
        content_hash: rec.content_hash,
        modes: rec
            .modes
            .into_iter()
            .map(|m| AutomationVersionModeProjection {
                automation_mode: automation_mode_from_store(m.automation_mode),
                workflow_version_id: m.workflow_version_id,
                model_policy: model_policy_to_domain(m.model_policy),
                driver_manifest_hash: m.driver_manifest_hash,
                contract_manifest_hash: m.contract_manifest_hash,
            })
            .collect(),
    }
}

/// Lecture d'une évaluation dry-run d'automatisation (`GetAutomationEvaluation`).
pub(super) async fn query_automation_evaluation(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let payload: GetAutomationEvaluationQuery = decode_query_payload(query)?;
    validate_query_envelope_project(session, query.project_id)?;

    if payload
        .evaluation_id
        .as_deref()
        .is_some_and(|s| s.len() > MAX_TEXT_REF_BYTES)
        || payload
            .draft_id
            .as_deref()
            .is_some_and(|s| s.len() > MAX_TEXT_REF_BYTES)
    {
        return Err(invalid_projection());
    }
    let eval_id_opt = payload
        .evaluation_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let draft_id_opt = payload
        .draft_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    if eval_id_opt.is_none() && draft_id_opt.is_none() {
        return Err(invalid_projection());
    }
    let store = Arc::clone(&state.store);
    let allowed = session.allowed_projects.clone();
    let req_proj = query.project_id;
    let (snap, draft_project) = tokio::task::spawn_blocking(move || {
        fetch_scoped_automation_evaluation(
            &store,
            eval_id_opt.as_deref(),
            draft_id_opt.as_deref(),
            allowed.as_ref(),
            req_proj,
        )
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture évaluation automatisation interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    check_query_resource_scope(session, query.project_id, Some(draft_project))?;

    let proj = evaluation_record_to_projection(snap.value);
    query_projection_response(
        query.request_id,
        SnapshotProjection {
            value: proj,
            cursor: snap.cursor,
        },
    )
}

fn fetch_scoped_automation_evaluation(
    store: &UnleashStore,
    eval_id_opt: Option<&str>,
    draft_id_opt: Option<&str>,
    allowed: Option<&HashSet<ProjectId>>,
    req_proj: Option<ProjectId>,
) -> Result<(SnapshotProjection<AutomationEvaluationRecord>, ProjectId), StoreError> {
    let (eval_id, owner_proj) = store.read_snapshot(|conn, _| {
        if let Some(eid) = eval_id_opt {
            let row: Option<(String, String)> = conn
                .query_row(
                    "SELECT d.project_id, e.draft_id
                     FROM automation_evaluations e
                     JOIN automation_drafts d ON d.draft_id = e.draft_id
                     WHERE e.evaluation_id = ?1",
                    [eid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((proj_s, actual_draft_id)) = row else {
                return Err(hidden_resource_store());
            };
            let owner: ProjectId = proj_s.parse()?;
            if allowed.is_some_and(|set| !set.contains(&owner))
                || req_proj.is_some_and(|p| p != owner)
                || draft_id_opt.is_some_and(|d| d != actual_draft_id)
            {
                return Err(hidden_resource_store());
            }
            return Ok((eid.to_owned(), owner));
        }
        let Some(did) = draft_id_opt else {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "evaluation_id ou draft_id requis".to_owned(),
            });
        };
        let draft_proj_opt: Option<String> = conn
            .query_row(
                "SELECT project_id FROM automation_drafts WHERE draft_id = ?1",
                [did],
                |r| r.get(0),
            )
            .optional()?;
        let Some(proj_s) = draft_proj_opt else {
            return Err(hidden_resource_store());
        };
        let owner: ProjectId = proj_s.parse()?;
        if allowed.is_some_and(|set| !set.contains(&owner)) || req_proj.is_some_and(|p| p != owner)
        {
            return Err(hidden_resource_store());
        }
        let found_eid: Option<String> = conn
            .query_row(
                "SELECT evaluation_id FROM automation_evaluations
                 WHERE draft_id = ?1
                 ORDER BY created_at_ms DESC, rowid DESC
                 LIMIT 1",
                [did],
                |r| r.get(0),
            )
            .optional()?;
        let Some(eid) = found_eid else {
            return Err(hidden_resource_store());
        };
        Ok((eid, owner))
    })?;
    let snap = store.get_automation_evaluation(&eval_id)?;
    Ok((snap, owner_proj))
}

fn evaluation_record_to_projection(
    rec: AutomationEvaluationRecord,
) -> AutomationEvaluationProjection {
    let target_category = match rec.target_category {
        AutomationTargetCategory::Simulation => EvaluationTargetCategory::Simulation,
        AutomationTargetCategory::Fixture => EvaluationTargetCategory::Fixture,
        AutomationTargetCategory::TestService => EvaluationTargetCategory::TestService,
        AutomationTargetCategory::Live => EvaluationTargetCategory::Live,
    };
    let state = match rec.state {
        StoreEvalState::Prepared => AutomationEvaluationState::Prepared,
        StoreEvalState::Running => AutomationEvaluationState::Running,
        StoreEvalState::Passed => AutomationEvaluationState::Passed,
        StoreEvalState::Failed => AutomationEvaluationState::Failed,
        StoreEvalState::Inconclusive => AutomationEvaluationState::Inconclusive,
        StoreEvalState::Cancelled => AutomationEvaluationState::Cancelled,
    };
    AutomationEvaluationProjection {
        evaluation_id: rec.evaluation_id,
        draft_id: rec.draft_id,
        draft_revision: rec.draft_revision.as_u64(),
        candidate_content_hash: rec.candidate_content_hash,
        qualification_workflow_version_id: rec.qualification_workflow_version_id,
        evaluation_run_id: rec.evaluation_run_id,
        data_revision_id: rec.data_revision_id,
        automation_mode: automation_mode_from_store(rec.automation_mode),
        model_policy: model_policy_to_domain(rec.model_policy),
        target_category,
        target_ref: rec.target_ref,
        evaluation_report_id: rec.evaluation_report_id,
        model_dispatch_count: rec.model_dispatch_count,
        model_denied_attempt_count: rec.model_denied_attempt_count,
        state,
        limitations: rec.limitations,
        command_receipt_id: rec.command_receipt_id,
        revision: rec.revision.as_u64(),
        created_at_ms: rec.created_at_ms.as_i64(),
        completed_at_ms: rec.completed_at_ms.map(|ts| ts.as_i64()),
    }
}

// ---------------------------------------------------------------------------
// 9 Commandes Automations (Create..Repair)
// ---------------------------------------------------------------------------

struct ParsedCreateDraft {
    project_id: ProjectId,
    draft_id: String,
    entry_id: String,
    origin_kind: AutomationOriginKind,
    supported_modes: Vec<String>,
    content_bytes: Vec<u8>,
    payload: CreateAutomationDraftPayload,
}

async fn cmd_create_automation_draft(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let auth = check_authority(&state.store, cmd).await?;
    let parsed = parse_create_draft_inputs(session, cmd)?;
    let (wire_digest, _) = wire_digest_and_hex(cmd)?;
    let expected_ref = format!("automation-draft:{}", parsed.draft_id);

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
    ensure_principal_registered(&state.store, session)
        .await
        .map_err(|e| e.with_command_id(cid))?;

    let commit =
        execute_create_automation_draft(&state.store, session, cmd, wire_digest, parsed, auth)
            .await?;
    publish_command_events(state, &commit.receipt, 1, !commit.replayed, false).await;
    Ok(commit.receipt)
}

fn parse_create_draft_inputs(
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<ParsedCreateDraft, IpcError> {
    let cid = cmd.command_id;
    let payload: CreateAutomationDraftPayload =
        decode_command_payload(cmd, "Payload CreateAutomationDraft invalide")?;
    if cmd.aggregate_id.is_nil() {
        return Err(invalid_cmd_err(cid, "aggregate_id nul interdit"));
    }
    let project_id = ensure_command_scope(session, cmd, None)?;
    validate_bounded_text(
        &payload.entry_id,
        "entry_id",
        MAX_TEXT_REF_BYTES,
        false,
        cid,
    )?;
    if let Some(ref sav) = payload.source_automation_version_id {
        validate_bounded_text(
            sav,
            "source_automation_version_id",
            MAX_TEXT_REF_BYTES,
            false,
            cid,
        )?;
    }
    if let Some(ref drid) = payload.discovery_receipt_id {
        validate_bounded_text(drid, "discovery_receipt_id", MAX_TEXT_REF_BYTES, false, cid)?;
    }
    let origin_kind = match payload.origin_kind.unwrap_or(AutomationDraftOrigin::Manual) {
        AutomationDraftOrigin::Manual => AutomationOriginKind::Manual,
        AutomationDraftOrigin::Learn => AutomationOriginKind::Learn,
        AutomationDraftOrigin::Repair => AutomationOriginKind::Repair,
        AutomationDraftOrigin::Derived => AutomationOriginKind::Derived,
        _ => return Err(invalid_cmd_err(cid, "origin_kind inconnu")),
    };
    let supported_modes = normalize_supported_modes(&payload.supported_modes, cid)?;
    let content_bytes = payload
        .content
        .clone()
        .unwrap_or_else(|| "{}".to_owned())
        .into_bytes();
    validate_bounded_draft_bytes(&content_bytes, cid)?;
    Ok(ParsedCreateDraft {
        project_id,
        draft_id: cmd.aggregate_id.to_string(),
        entry_id: payload.entry_id.trim().to_owned(),
        origin_kind,
        supported_modes,
        content_bytes,
        payload,
    })
}

async fn execute_create_automation_draft(
    store: &Arc<UnleashStore>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    wire_digest: Sha256Digest,
    parsed: ParsedCreateDraft,
    auth: AuthorityGeneration,
) -> Result<AutomationDraftCommit, IpcError> {
    let cid = cmd.command_id;
    let store_exec = Arc::clone(store);
    let principal_id = session.actor_ref.clone();
    let actor_id = session.actor_id.clone();
    let allowed = session.allowed_projects.clone();
    let req_id = cmd.request_id;
    let cmd_clone = cmd.clone();

    tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
        let now_ms = TimestampMs::new(chrono::Utc::now().timestamp_millis());
        store_exec.read_snapshot(|conn, _| {
            check_write_preconditions_tx(conn, auth, Some(parsed.project_id), None, None, cid)?;
            ensure_project_exists_conn(conn, parsed.project_id)?;
            verify_optional_draft_fks_conn(
                conn,
                &DraftFksCheck {
                    draft_id: &parsed.draft_id,
                    target_project: parsed.project_id,
                    allowed: allowed.as_ref(),
                    src_av: parsed.payload.source_automation_version_id.as_deref(),
                    src_run: parsed.payload.source_run_id,
                    disc_id: parsed.payload.discovery_receipt_id.as_deref(),
                    source_report_id: None,
                    incident_evidence_ids: &[],
                    expected_auth: auth,
                    now_ms,
                    cmd_id: cid,
                },
            )
        })?;
        let guard = stage_cas_bytes_safe(
            &store_exec,
            &parsed.content_bytes,
            "application/json",
            "automation_draft",
            &parsed.draft_id,
            "content_hash",
        )?;
        let content_hash = guard.hash;
        let actor_for_wire = actor_id.clone();
        let project_id = parsed.project_id;
        let req = CreateAutomationDraftRequest {
            command_id: cid,
            request_id: req_id,
            authority_generation: auth,
            actor_id,
            draft_id: parsed.draft_id,
            project_id,
            entry_id: parsed.entry_id,
            origin_kind: parsed.origin_kind,
            source_automation_version_id: parsed.payload.source_automation_version_id,
            source_run_id: parsed.payload.source_run_id,
            discovery_receipt_id: parsed.payload.discovery_receipt_id,
            design_invocation_id: None,
            content_hash,
            supported_modes: parsed.supported_modes,
            created_by_principal_id: principal_id,
        };
        match store_exec.create_automation_draft(req) {
            Ok(commit) => {
                if !commit.replayed {
                    persist_wire_record_blocking(
                        &store_exec,
                        &actor_for_wire,
                        &cmd_clone,
                        wire_digest,
                        Some(project_id),
                    )?;
                }
                finalize_cas_guards_on_success(&store_exec, vec![guard]);
                Ok(commit)
            }
            Err(err) => {
                rollback_cas_guards(&store_exec, vec![guard]);
                Err(err)
            }
        }
    })
    .await
    .map_err(|_| internal_ipc_error("Création brouillon automatisation interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
}

struct DraftFksCheck<'a> {
    draft_id: &'a str,
    target_project: ProjectId,
    allowed: Option<&'a HashSet<ProjectId>>,
    src_av: Option<&'a str>,
    src_run: Option<RunId>,
    disc_id: Option<&'a str>,
    source_report_id: Option<&'a str>,
    incident_evidence_ids: &'a [EvidenceId],
    expected_auth: AuthorityGeneration,
    now_ms: TimestampMs,
    cmd_id: CommandId,
}

fn verify_optional_draft_fks_conn(
    conn: &Connection,
    c: &DraftFksCheck<'_>,
) -> Result<(), StoreError> {
    let draft_exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM automation_drafts WHERE draft_id = ?1)",
        [c.draft_id],
        |r| r.get(0),
    )?;
    if draft_exists {
        return Err(StoreError::RevisionConflict {
            current_revision: Revision::new(1),
            expected_revision: Revision::INITIAL,
            command_id: Some(c.cmd_id),
        });
    }
    if let Some(av) = c.src_av {
        let row: Option<(String, String)> = conn
            .query_row(
                "SELECT rv.scope_kind, rv.scope_owner_key
                 FROM automation_versions av
                 JOIN registry_versions rv ON rv.registry_version_id = av.registry_version_id
                 WHERE av.automation_version_id = ?1",
                [av],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((scope_kind, owner_key)) = row else {
            return Err(hidden_resource_store());
        };
        if scope_kind == "project" {
            let av_proj: ProjectId = owner_key.parse()?;
            ensure_project_fk_visible(c.allowed, c.target_project, av_proj)?;
        } else if c.allowed.is_some() {
            return Err(StoreError::ScopeDenied {
                reason: Some(ReasonCode::AccessDenied),
                message: "Référence étrangère globale interdite en portée restreinte".to_owned(),
            });
        }
    }
    if let Some(run) = c.src_run {
        let proj_opt: Option<String> = conn
            .query_row(
                "SELECT m.project_id
                 FROM workflow_runs r
                 JOIN missions m ON m.mission_id = r.mission_id
                 WHERE r.run_id = ?1",
                [run.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        let Some(proj_s) = proj_opt else {
            return Err(hidden_resource_store());
        };
        let run_proj: ProjectId = proj_s.parse()?;
        ensure_project_fk_visible(c.allowed, c.target_project, run_proj)?;
    }
    if let Some(disc) = c.disc_id {
        verify_discovery_receipt_conn(
            conn,
            disc,
            c.target_project,
            c.allowed,
            c.expected_auth,
            c.now_ms,
            c.cmd_id,
        )?;
    }
    if let Some(report_id) = c.source_report_id {
        verify_incident_report_fk_conn(conn, report_id, c.target_project, c.allowed)?;
    }
    for ev_id in c.incident_evidence_ids {
        verify_incident_evidence_fk_conn(conn, ev_id, c.target_project, c.allowed)?;
    }
    Ok(())
}

fn verify_discovery_receipt_conn(
    conn: &Connection,
    disc_id: &str,
    target_project: ProjectId,
    allowed: Option<&HashSet<ProjectId>>,
    expected_auth: AuthorityGeneration,
    now_ms: TimestampMs,
    command_id: CommandId,
) -> Result<(), StoreError> {
    let row: Option<(String, String, Option<String>, Option<i64>)> = conn
        .query_row(
            "SELECT r.authority_generation, r.decision, d.project_id, d.valid_until_ms
             FROM discovery_receipts r
             LEFT JOIN discovery_receipt_details d
               ON d.discovery_receipt_id = r.discovery_receipt_id
             WHERE r.discovery_receipt_id = ?1",
            [disc_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((auth_str, decision, proj_opt, valid_until_opt)) = row else {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DiscoveryRequired),
            message: "Reçu de découverte F009 introuvable".to_owned(),
        });
    };
    let (Some(proj_s), Some(valid_until_ms)) = (proj_opt, valid_until_opt) else {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DiscoveryEvidenceMissing),
            message: "Détails du reçu de découverte F009 manquants".to_owned(),
        });
    };
    let rec_proj: ProjectId = proj_s.parse()?;
    if allowed.is_some_and(|set| !set.contains(&rec_proj)) {
        return Err(hidden_resource_store());
    }
    if rec_proj != target_project {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DiscoveryOriginMismatch),
            message: "Le reçu de découverte F009 appartient à un autre projet".to_owned(),
        });
    }
    let rec_auth: AuthorityGeneration = auth_str.parse()?;
    if rec_auth != expected_auth {
        return Err(StoreError::StaleAuthorityGeneration {
            expected: expected_auth,
            actual: rec_auth,
            command_id: Some(command_id),
        });
    }
    if !matches!(
        decision.as_str(),
        "create" | "create_new" | "reuse" | "allowed"
    ) {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: "Décision F009 n'autorise pas cette création ou publication".to_owned(),
        });
    }
    if valid_until_ms < now_ms.as_i64() {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ReceiptValidationExpired),
            message: "Le reçu de découverte F009 a expiré".to_owned(),
        });
    }
    Ok(())
}

fn verify_incident_report_fk_conn(
    conn: &Connection,
    report_id: &str,
    target_project: ProjectId,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(), StoreError> {
    if let Some(proj_opt) = conn
        .query_row(
            "SELECT project_id FROM report_snapshots WHERE report_id = ?1",
            [report_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
    {
        return check_optional_fk_project_str(proj_opt, target_project, allowed);
    }
    if let Some(proj_s) = conn
        .query_row(
            "SELECT project_id FROM workflow_validation_reports WHERE validation_report_id = ?1",
            [report_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    {
        let owner: ProjectId = proj_s.parse()?;
        return ensure_project_fk_visible(allowed, target_project, owner);
    }
    if let Some((subj_kind, subj_id)) = conn
        .query_row(
            "SELECT subject_kind, subject_id FROM evaluation_reports WHERE evaluation_report_id = ?1",
            [report_id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
    {
        let proj_opt: Option<String> = match subj_kind.as_str() {
            "automation_draft" => conn
                .query_row(
                    "SELECT project_id FROM automation_drafts WHERE draft_id = ?1",
                    [&subj_id],
                    |r| r.get(0),
                )
                .optional()?,
            "automation_evaluation" => conn
                .query_row(
                    "SELECT d.project_id FROM automation_evaluations e
                     JOIN automation_drafts d ON d.draft_id = e.draft_id
                     WHERE e.evaluation_id = ?1",
                    [&subj_id],
                    |r| r.get(0),
                )
                .optional()?,
            "automation_data_revision" => conn
                .query_row(
                    "SELECT sb.project_id FROM automation_data_revisions adr
                     JOIN source_bindings sb ON sb.source_binding_id = adr.source_binding_id
                     WHERE adr.data_revision_id = ?1",
                    [&subj_id],
                    |r| r.get(0),
                )
                .optional()?,
            _ => None,
        };
        return check_optional_fk_project_str(proj_opt, target_project, allowed);
    }
    Err(hidden_resource_store())
}

fn check_optional_fk_project_str(
    proj_opt: Option<String>,
    target_project: ProjectId,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(), StoreError> {
    let Some(proj_s) = proj_opt else {
        return Err(hidden_resource_store());
    };
    let owner: ProjectId = proj_s.parse()?;
    ensure_project_fk_visible(allowed, target_project, owner)
}

fn verify_incident_evidence_fk_conn(
    conn: &Connection,
    ev_id: &EvidenceId,
    target_project: ProjectId,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(), StoreError> {
    let row: Option<(String, Option<String>)> = conn
        .query_row(
            "SELECT e.availability, COALESCE(m.project_id, a.project_id)
             FROM evidence e
             LEFT JOIN workflow_runs r ON r.run_id = e.run_id
             LEFT JOIN missions m ON m.mission_id = r.mission_id
             LEFT JOIN actions a ON a.action_id = e.action_id
             WHERE e.evidence_id = ?1",
            [ev_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((availability, proj_opt)) = row else {
        return Err(hidden_resource_store());
    };
    check_optional_fk_project_str(proj_opt, target_project, allowed)?;
    if availability != "available" {
        return Err(StoreError::EvidenceUnavailable(
            "Preuve d'incident indisponible".to_owned(),
        ));
    }
    Ok(())
}

async fn cmd_save_automation_draft(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let auth = check_authority(&state.store, cmd).await?;
    let payload: SaveAutomationDraftPayload =
        decode_command_payload(cmd, "Payload SaveAutomationDraft invalide")?;
    if cmd.aggregate_id.is_nil() {
        return Err(invalid_cmd_err(cid, "aggregate_id nul interdit"));
    }
    if let Some(ref reason) = payload.reason {
        validate_bounded_text(reason, "reason", MAX_REASON_BYTES, false, cid)?;
    }
    let draft_id = cmd.aggregate_id.to_string();
    let (wire_digest, _) = wire_digest_and_hex(cmd)?;
    let expected_ref = format!("automation-draft:{draft_id}");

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

    let current = load_visible_automation_draft(&state.store, session, cmd, &draft_id).await?;
    ensure_command_scope(session, cmd, Some(current.project_id))?;
    if current.revision != cmd.expected_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: current.revision,
            expected_revision: cmd.expected_revision,
            command_id: Some(cid),
        }
        .to_ipc_error());
    }
    if matches!(
        current.state,
        StoreDraftState::Published | StoreDraftState::Archived
    ) {
        return Err(reason_cmd_err(
            cid,
            ReasonCode::TerminalImmutable,
            "Le brouillon d'automatisation est figé",
        ));
    }

    let supported_modes = match payload.supported_modes {
        Some(ref list) => normalize_supported_modes(list, cid)?,
        None => current.supported_modes.clone(),
    };
    let content_bytes_opt = payload.content.map(String::into_bytes);
    if let Some(ref bytes) = content_bytes_opt {
        validate_bounded_draft_bytes(bytes, cid)?;
    }

    let commit = stage_and_save_automation_draft(
        &state.store,
        session,
        cmd,
        wire_digest,
        SaveDraftParams {
            draft_id,
            owner_project: current.project_id,
            auth,
            existing_hash: current.content_hash,
            content_bytes_opt,
            supported_modes,
        },
    )
    .await?;

    publish_command_events(state, &commit.receipt, 1, !commit.replayed, false).await;
    Ok(commit.receipt)
}

async fn load_visible_automation_draft(
    store: &Arc<UnleashStore>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    draft_id: &str,
) -> Result<AutomationDraftRecord, IpcError> {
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
    let store_ref = Arc::clone(store);
    let did = draft_id.to_owned();
    let allowed = session.allowed_projects.clone();
    let cmd_proj = cmd.project_id;
    tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
        let proj_opt: Option<String> = store_ref.read_snapshot({
            let did_key = did.clone();
            move |conn, _| {
                conn.query_row(
                    "SELECT project_id FROM automation_drafts WHERE draft_id = ?1",
                    [&did_key],
                    |r| r.get(0),
                )
                .optional()
                .map_err(StoreError::from_rusqlite)
            }
        })?;
        let Some(proj_s) = proj_opt else {
            return Err(hidden_resource_store());
        };
        let owner: ProjectId = proj_s.parse()?;
        if allowed.as_ref().is_some_and(|set| !set.contains(&owner)) {
            return Err(hidden_resource_store());
        }
        if cmd_proj.is_some_and(|p| p != owner) {
            return Err(StoreError::ScopeDenied {
                reason: Some(ReasonCode::AccessDenied),
                message: "Brouillon rattaché à un autre projet".to_owned(),
            });
        }
        Ok(store_ref.get_automation_draft(&did)?.value)
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture brouillon automatisation interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
}

struct SaveDraftParams {
    draft_id: String,
    owner_project: ProjectId,
    auth: AuthorityGeneration,
    existing_hash: Sha256Digest,
    content_bytes_opt: Option<Vec<u8>>,
    supported_modes: Vec<String>,
}

async fn stage_and_save_automation_draft(
    store_exec: &Arc<UnleashStore>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    wire_digest: Sha256Digest,
    p: SaveDraftParams,
) -> Result<AutomationDraftCommit, IpcError> {
    let cid = cmd.command_id;
    let store = Arc::clone(store_exec);
    let actor_id = session.actor_id.clone();
    let actor_for_wire = session.actor_id.clone();
    let expected_rev = cmd.expected_revision;
    let req_id = cmd.request_id;
    let cmd_clone = cmd.clone();
    tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
        let mut guards = Vec::new();
        let content_hash = if let Some(bytes) = p.content_bytes_opt {
            let guard = stage_cas_bytes_safe(
                &store,
                &bytes,
                "application/json",
                "automation_draft",
                &p.draft_id,
                "content_hash",
            )?;
            let h = guard.hash;
            guards.push(guard);
            h
        } else {
            p.existing_hash
        };
        let req = SaveAutomationDraftRequest {
            command_id: cid,
            request_id: req_id,
            authority_generation: p.auth,
            actor_id,
            draft_id: p.draft_id,
            expected_revision: expected_rev,
            content_hash,
            supported_modes: p.supported_modes,
        };
        match store.save_automation_draft(req) {
            Ok(commit) => {
                if !commit.replayed {
                    persist_wire_record_blocking(
                        &store,
                        &actor_for_wire,
                        &cmd_clone,
                        wire_digest,
                        Some(p.owner_project),
                    )?;
                }
                finalize_cas_guards_on_success(&store, guards);
                Ok(commit)
            }
            Err(err) => {
                rollback_cas_guards(&store, guards);
                Err(err)
            }
        }
    })
    .await
    .map_err(|_| internal_ipc_error("Sauvegarde brouillon automatisation interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
}

struct ValidateDraftExecSpec {
    auth: AuthorityGeneration,
    wire_digest: Sha256Digest,
    evaluation_report_id: String,
    draft: AutomationDraftRecord,
    expected_draft_revision: Revision,
    content_bytes: Vec<u8>,
}

async fn cmd_validate_automation_draft(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let auth = check_authority(&state.store, cmd).await?;
    let payload: ValidateAutomationDraftPayload =
        decode_command_payload(cmd, "Payload ValidateAutomationDraft invalide")?;
    let draft_id = payload
        .draft_id
        .clone()
        .unwrap_or_else(|| cmd.aggregate_id.to_string());
    validate_bounded_text(&draft_id, "draft_id", MAX_TEXT_REF_BYTES, false, cid)?;
    if Uuid::nil().to_string() == draft_id {
        return Err(invalid_cmd_err(cid, "draft_id nul interdit"));
    }
    if let Some(ref cat_ref) = payload.catalogue_snapshot_ref {
        validate_bounded_text(
            cat_ref,
            "catalogue_snapshot_ref",
            MAX_TEXT_REF_BYTES,
            false,
            cid,
        )?;
    }

    let (wire_digest, record_hex) = wire_digest_and_hex(cmd)?;
    let evaluation_report_id = format!("aer-{record_hex}");
    let expected_ref = format!("evaluation-report:{evaluation_report_id}");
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

    let expected_draft_revision =
        parse_expected_draft_revision(payload.draft_revision, cmd.expected_revision, None, cid)?;
    let (draft, content_bytes) =
        load_automation_draft_with_bytes(&state.store, session, cmd, &draft_id).await?;
    ensure_command_scope(session, cmd, Some(draft.project_id))?;
    if draft.revision != expected_draft_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: draft.revision,
            expected_revision: expected_draft_revision,
            command_id: Some(cid),
        }
        .to_ipc_error());
    }
    if matches!(
        draft.state,
        StoreDraftState::Published | StoreDraftState::Archived
    ) {
        return Err(reason_cmd_err(
            cid,
            ReasonCode::TerminalImmutable,
            "Le brouillon d'automatisation est figé",
        ));
    }

    execute_validate_automation_draft(
        state,
        session,
        cmd,
        ValidateDraftExecSpec {
            auth,
            wire_digest,
            evaluation_report_id,
            draft,
            expected_draft_revision,
            content_bytes,
        },
    )
    .await
}

async fn execute_validate_automation_draft(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    spec: ValidateDraftExecSpec,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let (passed, checks_val) =
        evaluate_draft_deterministic_validity(&spec.draft, &spec.content_bytes);
    let report_content_hash = canonical_sha256(&checks_val)
        .map_err(|_| internal_ipc_error("Canonisation du rapport impossible", Some(cid)))?;
    let result = if passed { "valid" } else { "invalid" }.to_owned();
    let owner_proj = spec.draft.project_id;
    let req = ValidateAutomationDraftRequest {
        command_id: cid,
        request_id: cmd.request_id,
        authority_generation: spec.auth,
        actor_id: session.actor_id.clone(),
        draft_id: spec.draft.draft_id,
        expected_draft_revision: spec.expected_draft_revision,
        evaluation_report_id: spec.evaluation_report_id,
        required_checks: checks_val,
        judge_policy: "deterministic.v1".to_owned(),
        result,
        passed,
        report_content_hash,
    };
    let store_exec = Arc::clone(&state.store);
    let actor_for_wire = session.actor_id.clone();
    let cmd_clone = cmd.clone();
    let wire_digest = spec.wire_digest;
    let commit: AutomationValidationCommit =
        tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
            let res = store_exec.validate_automation_draft(req)?;
            if !res.replayed {
                persist_wire_record_blocking(
                    &store_exec,
                    &actor_for_wire,
                    &cmd_clone,
                    wire_digest,
                    Some(owner_proj),
                )?;
            }
            Ok(res)
        })
        .await
        .map_err(|_| {
            internal_ipc_error("Validation brouillon automatisation interrompue", Some(cid))
        })?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
    publish_command_events(state, &commit.receipt, 1, !commit.replayed, false).await;
    Ok(commit.receipt)
}

async fn load_automation_draft_with_bytes(
    store: &Arc<UnleashStore>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    draft_id: &str,
) -> Result<(AutomationDraftRecord, Vec<u8>), IpcError> {
    let cid = cmd.command_id;
    let draft = load_visible_automation_draft(store, session, cmd, draft_id).await?;
    let store_ref = Arc::clone(store);
    let hash = draft.content_hash;
    let bytes = tokio::task::spawn_blocking(move || store_ref.read_verified_object_bytes(hash))
        .await
        .map_err(|_| {
            internal_ipc_error(
                "Lecture contenu brouillon automatisation interrompue",
                Some(cid),
            )
        })?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
    Ok((draft, bytes))
}

fn evaluate_draft_deterministic_validity(
    draft: &AutomationDraftRecord,
    content_bytes: &[u8],
) -> (bool, Value) {
    let Ok(doc) = serde_json::from_slice::<Value>(content_bytes) else {
        return (
            false,
            json!([{
                "check_id": "json_syntax",
                "status": "fail",
                "detail": "Contenu non JSON"
            }]),
        );
    };
    if let (Some(tid_raw), Some(params_val)) = (
        doc.get("template_id").and_then(Value::as_str),
        doc.get("parameters"),
    ) {
        return evaluate_q20_template_validity(draft, tid_raw, params_val);
    }
    if doc.get("schema_version").and_then(Value::as_str) == Some("unleash.workflow.v1.2")
        && let Ok(def) = ast::decode(content_bytes)
        && validate_local_references(&def).is_empty()
        && validate_result_visibility(&def).is_empty()
    {
        return (
            true,
            json!([{
                "check_id": "workflow_v1_2_ast",
                "status": "pass",
                "workflow_id": def.workflow_id().as_str(),
            }]),
        );
    }
    (
        false,
        json!([{
            "check_id": "automation_structure",
            "status": "fail",
            "detail": "Le brouillon doit déclarer un template Q-20 valide ou un workflow unleash.workflow.v1.2 valide"
        }]),
    )
}

fn evaluate_q20_template_validity(
    draft: &AutomationDraftRecord,
    tid_raw: &str,
    params_val: &Value,
) -> (bool, Value) {
    let Ok(tid) = tid_raw.parse::<GuidedTemplateId>() else {
        return (
            false,
            json!([{ "check_id": "template_id", "status": "fail", "detail": "Template Q-20 inconnu" }]),
        );
    };
    let Ok(validated_params) = validate_template_params(tid, params_val) else {
        return (
            false,
            json!([{ "check_id": "template_parameters", "status": "fail", "detail": "Paramètres Q-20 invalides" }]),
        );
    };
    match compile_template(tid, &validated_params) {
        Ok(compiled) => {
            let modes_ok = !draft.supported_modes.is_empty()
                && draft
                    .supported_modes
                    .iter()
                    .all(|m| m == compiled.execution_mode.as_str());
            if modes_ok {
                (
                    true,
                    json!([{
                        "check_id": "template_compilation_v1_2",
                        "status": "pass",
                        "compiled_digest": compiled.normalized_digest.as_prefixed_str(),
                        "activation_upper_bound": compiled.activation_upper_bound,
                    }]),
                )
            } else {
                (
                    false,
                    json!([{
                        "check_id": "supported_modes_alignment",
                        "status": "fail",
                        "detail": "Modes supportés incompatibles avec le mode du template compilé"
                    }]),
                )
            }
        }
        Err(_) => (
            false,
            json!([{
                "check_id": "template_compilation_v1_2",
                "status": "fail",
                "detail": "Compilation déterministe v1.2 échouée"
            }]),
        ),
    }
}

// ---------------------------------------------------------------------------
// EvaluateAutomationDraft (`B1`/`B2`/`E3`)
// ---------------------------------------------------------------------------

struct EvalMeta {
    auth: AuthorityGeneration,
    wire_digest: Sha256Digest,
    evaluation_id: String,
    record_hex: String,
    draft_id: String,
}

async fn cmd_evaluate_automation_draft(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let auth = check_authority(&state.store, cmd).await?;
    let payload: EvaluateAutomationDraftPayload =
        decode_command_payload(cmd, "Payload EvaluateAutomationDraft invalide")?;
    validate_eval_payload_bounds(&payload, cid)?;
    let draft_id = payload
        .draft_id
        .clone()
        .unwrap_or_else(|| cmd.aggregate_id.to_string());
    if Uuid::nil().to_string() == draft_id {
        return Err(invalid_cmd_err(cid, "draft_id nul interdit"));
    }

    let (wire_digest, record_hex) = wire_digest_and_hex(cmd)?;
    let evaluation_id = format!("eval-{record_hex}");
    let expected_ref = format!("automation-evaluation:{evaluation_id}");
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

    let stage_params = prepare_stage_eval_params(
        state,
        session,
        cmd,
        payload,
        EvalMeta {
            auth,
            wire_digest,
            evaluation_id,
            record_hex,
            draft_id,
        },
    )
    .await?;

    stage_and_commit_evaluation(state, stage_params).await
}

async fn prepare_stage_eval_params(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    payload: EvaluateAutomationDraftPayload,
    meta: EvalMeta,
) -> Result<StageEvalParams, IpcError> {
    let cid = cmd.command_id;
    let (draft, content_bytes) =
        load_automation_draft_with_bytes(&state.store, session, cmd, &meta.draft_id).await?;
    ensure_command_scope(session, cmd, Some(draft.project_id))?;
    if matches!(
        draft.state,
        StoreDraftState::Published | StoreDraftState::Archived
    ) {
        return Err(reason_cmd_err(
            cid,
            ReasonCode::TerminalImmutable,
            "Le brouillon d'automatisation est figé",
        ));
    }
    let (target_cat, target_ref) = resolve_eval_target(&payload, cid)?;
    let expected_draft_rev = parse_expected_draft_revision(
        payload.draft_revision,
        cmd.expected_revision,
        Some(draft.revision),
        cid,
    )?;
    if draft.revision != expected_draft_rev {
        return Err(StoreError::RevisionConflict {
            current_revision: draft.revision,
            expected_revision: expected_draft_rev,
            command_id: Some(cid),
        }
        .to_ipc_error());
    }
    let (store_mode, domain_policy, store_policy) =
        resolve_eval_mode_and_policy(&draft, &payload, cid)?;

    let (project, sample_dr) = load_eval_project_and_data(
        &state.store,
        session,
        draft.project_id,
        payload.data_revision_id.as_deref(),
        cid,
    )
    .await?;

    let eval_outcome = run_deterministic_evaluation(&EvalInputSpec {
        draft: &draft,
        draft_revision: expected_draft_rev.as_u64(),
        content_bytes: &content_bytes,
        template_id_override: payload.template_id.as_deref(),
        store_mode,
        model_policy: domain_policy,
        budget_micros: payload.budget_micros,
        oracles: &payload.oracles,
        dry_run: payload.dry_run.unwrap_or(true),
        project: &project,
        sample_dr: sample_dr.as_ref(),
        cmd_id: cid,
    })?;

    ensure_principal_registered(&state.store, session)
        .await
        .map_err(|e| e.with_command_id(cid))?;

    Ok(StageEvalParams {
        cid,
        req_id: cmd.request_id,
        auth: meta.auth,
        actor_id: session.actor_id.clone(),
        principal_id: session.actor_ref.clone(),
        cmd_clone: cmd.clone(),
        wire_digest: meta.wire_digest,
        evaluation_id: meta.evaluation_id,
        record_hex: meta.record_hex,
        draft,
        expected_draft_rev,
        data_rev: payload.data_revision_id,
        store_mode,
        store_policy,
        target_cat,
        target_ref,
        eval_outcome,
    })
}

fn validate_eval_payload_bounds(
    payload: &EvaluateAutomationDraftPayload,
    cid: CommandId,
) -> Result<(), IpcError> {
    if let Some(ref did) = payload.draft_id {
        validate_bounded_text(did, "draft_id", MAX_TEXT_REF_BYTES, false, cid)?;
    }
    if let Some(ref tid) = payload.template_id {
        validate_bounded_text(tid, "template_id", MAX_TEXT_REF_BYTES, false, cid)?;
    }
    if let Some(ref drid) = payload.data_revision_id {
        validate_bounded_text(drid, "data_revision_id", MAX_TEXT_REF_BYTES, false, cid)?;
    }
    if let Some(ref tref) = payload.target_ref {
        validate_bounded_text(tref, "target_ref", MAX_TEXT_REF_BYTES, false, cid)?;
    }
    if payload.oracles.len() > MAX_ORACLES_COUNT {
        return Err(invalid_cmd_err(cid, "Trop d'oracles déclarés"));
    }
    for oracle in &payload.oracles {
        validate_bounded_text(oracle, "oracle", 128, false, cid)?;
    }
    Ok(())
}

fn resolve_eval_target(
    payload: &EvaluateAutomationDraftPayload,
    cid: CommandId,
) -> Result<(AutomationTargetCategory, String), IpcError> {
    let target_cat = match payload.target {
        EvaluationTargetCategory::Simulation => AutomationTargetCategory::Simulation,
        EvaluationTargetCategory::Fixture => AutomationTargetCategory::Fixture,
        EvaluationTargetCategory::TestService => AutomationTargetCategory::TestService,
        EvaluationTargetCategory::Live => AutomationTargetCategory::Live,
        _ => return Err(invalid_cmd_err(cid, "Catégorie de cible inconnue")),
    };
    if matches!(
        payload.target,
        EvaluationTargetCategory::Live | EvaluationTargetCategory::TestService
    ) && payload.explicit_real_target_confirmed != Some(true)
    {
        return Err(reason_cmd_err(
            cid,
            ReasonCode::ContractRejected,
            "Cible live ou test_service exige explicit_real_target_confirmed=true",
        ));
    }
    let target_ref = match payload.target_ref.as_deref().map(str::trim) {
        Some("") => return Err(invalid_cmd_err(cid, "target_ref ne peut pas être vide")),
        Some(s) => s.to_owned(),
        None if matches!(
            payload.target,
            EvaluationTargetCategory::Live | EvaluationTargetCategory::TestService
        ) =>
        {
            return Err(reason_cmd_err(
                cid,
                ReasonCode::ContractRejected,
                "Cible réelle exige target_ref explicite",
            ));
        }
        None => match payload.target {
            EvaluationTargetCategory::Simulation => "simulation://local".to_owned(),
            _ => "fixture://local".to_owned(),
        },
    };
    Ok((target_cat, target_ref))
}

fn resolve_eval_mode_and_policy(
    draft: &AutomationDraftRecord,
    payload: &EvaluateAutomationDraftPayload,
    cid: CommandId,
) -> Result<(StoreAutomationMode, ModelPolicy, AutomationModelPolicy), IpcError> {
    let dto_mode = if let Some(m) = payload.automation_mode {
        m
    } else {
        let first_mode = draft.supported_modes.first().ok_or_else(|| {
            reason_cmd_err(
                cid,
                ReasonCode::AutomationModePolicyMismatch,
                "Aucun mode supporté sur le brouillon",
            )
        })?;
        parse_supported_mode_str(first_mode).map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?
    };
    let store_mode = automation_mode_to_store(dto_mode).ok_or_else(|| {
        reason_cmd_err(
            cid,
            ReasonCode::AutomationModePolicyMismatch,
            "Mode d'automatisation non supporté",
        )
    })?;
    let domain_policy = payload
        .model_policy
        .unwrap_or_else(|| required_policy_for_mode(store_mode));
    let store_policy = domain_model_policy_to_store(domain_policy);
    if (store_mode == StoreAutomationMode::Replay
        && store_policy != AutomationModelPolicy::Forbidden)
        || (store_mode == StoreAutomationMode::Supervised
            && store_policy != AutomationModelPolicy::AllowedBounded)
    {
        return Err(reason_cmd_err(
            cid,
            ReasonCode::AutomationModePolicyMismatch,
            "Incompatibilité entre automation_mode et model_policy",
        ));
    }
    Ok((store_mode, domain_policy, store_policy))
}

struct LoadedEvalDataSample {
    schema: Option<CsvSchema>,
    bytes: Vec<u8>,
    profile: CsvParseProfile,
}

impl LoadedEvalDataSample {
    fn parse(&self) -> Result<AutomationDataRevision, AutomationError> {
        import_csv_revision(&self.bytes, &self.profile, self.schema.as_ref(), 1, None)
    }
}

async fn load_eval_project_and_data(
    store: &Arc<UnleashStore>,
    session: &AuthenticatedSession,
    draft_proj: ProjectId,
    data_rev_opt: Option<&str>,
    cid: CommandId,
) -> Result<(ProjectRecord, Option<LoadedEvalDataSample>), IpcError> {
    let store_ref = Arc::clone(store);
    let dr_opt = data_rev_opt.map(ToOwned::to_owned);
    let allowed = session.allowed_projects.clone();
    tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
        let project = store_ref.get_project(draft_proj)?;
        let Some(dr_id) = dr_opt else {
            return Ok((project, None));
        };
        let sb_proj_opt: Option<String> = store_ref.read_snapshot({
            let dr_key = dr_id.clone();
            move |conn, _| {
                conn.query_row(
                    "SELECT sb.project_id
                     FROM automation_data_revisions adr
                     JOIN source_bindings sb ON sb.source_binding_id = adr.source_binding_id
                     WHERE adr.data_revision_id = ?1",
                    [&dr_key],
                    |r| r.get(0),
                )
                .optional()
                .map_err(StoreError::from_rusqlite)
            }
        })?;
        let Some(sb_proj_s) = sb_proj_opt else {
            return Err(hidden_resource_store());
        };
        let sb_proj: ProjectId = sb_proj_s.parse()?;
        ensure_project_fk_visible(allowed.as_ref(), draft_proj, sb_proj)?;
        let dr = store_ref.get_automation_data_revision(&dr_id)?.value;
        let profile =
            parse_profile_for_hash(dr.parser_profile_hash, MAX_CSV_ROWS).ok_or_else(|| {
                StoreError::ContractViolation {
                    reason: Some(ReasonCode::AutomationInputInvalid),
                    message: "Profil CSV de data_revision_id inconnu".to_owned(),
                }
            })?;
        let bytes = store_ref.read_verified_object_bytes(dr.content_hash)?;
        let schema = super::data::retained_csv_schema(&store_ref, &dr_id)?;
        Ok((
            project,
            Some(LoadedEvalDataSample {
                schema,
                bytes,
                profile,
            }),
        ))
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture contexte évaluation interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
}

struct StageEvalParams {
    cid: CommandId,
    req_id: RequestId,
    auth: AuthorityGeneration,
    actor_id: unleash_domain::ActorId,
    principal_id: String,
    cmd_clone: CommandEnvelope,
    wire_digest: Sha256Digest,
    evaluation_id: String,
    record_hex: String,
    draft: AutomationDraftRecord,
    expected_draft_rev: Revision,
    data_rev: Option<String>,
    store_mode: StoreAutomationMode,
    store_policy: AutomationModelPolicy,
    target_cat: AutomationTargetCategory,
    target_ref: String,
    eval_outcome: EvalExecutionResult,
}

struct EvalCommitRefs {
    qual_wf_ver: String,
    mission: Uuid,
    run: RunId,
    report: String,
}

async fn stage_and_commit_evaluation(
    state: &Arc<DaemonRuntimeState>,
    p: StageEvalParams,
) -> Result<CommandReceipt, IpcError> {
    let cid = p.cid;
    let checks_json = serde_json::to_string(&p.eval_outcome.checks_json)
        .map_err(|_| internal_ipc_error("Sérialisation rapport évaluation", Some(cid)))?;
    let refs = EvalCommitRefs {
        qual_wf_ver: format!("wv-qual-{}", p.record_hex),
        mission: deterministic_uuid("eval-mission", &p.record_hex),
        run: RunId::from_uuid(deterministic_uuid("eval-run", &p.record_hex)),
        report: format!("aer-eval-{}", p.record_hex),
    };
    let store_exec = Arc::clone(&state.store);

    let (receipt, emit) = tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
        verify_eval_draft_preconditions_conn(&store_exec, &p, refs.run)?;

        let guard = stage_cas_bytes_safe(
            &store_exec,
            &p.eval_outcome.compiled_bytes,
            "application/json",
            "workflow_version",
            &refs.qual_wf_ver,
            "content_hash",
        )?;
        let wf_obj_hash = guard.hash;
        if let Err(err) = insert_eval_qualification_rows_tx(
            &store_exec,
            &EvalRowsSpec {
                qual_wf_ver_id: &refs.qual_wf_ver,
                wf_obj_hash,
                draft_proj: p.draft.project_id,
                eval_mission_id: refs.mission,
                principal_id: &p.principal_id,
                eval_run_id: refs.run,
                bundle_hash: p.draft.content_hash,
                eval_report_id: &refs.report,
                evaluation_id: &p.evaluation_id,
                checks_json: &checks_json,
                passed: p.eval_outcome.passed,
                report_digest: p.eval_outcome.report_digest,
                executed_steps: &p.eval_outcome.executed_steps,
            },
        ) {
            cleanup_eval_qualification_rows_tx(
                &store_exec,
                &refs.qual_wf_ver,
                refs.mission,
                refs.run,
                &refs.report,
            );
            rollback_cas_guards(&store_exec, vec![guard]);
            return Err(err);
        }

        commit_eval_and_wire(&store_exec, p, guard, &refs)
    })
    .await
    .map_err(|_| internal_ipc_error("Évaluation automatisation interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

    publish_command_events(state, &receipt, 1, emit, false).await;
    Ok(receipt)
}

fn verify_eval_draft_preconditions_conn(
    store: &UnleashStore,
    p: &StageEvalParams,
    eval_run_id: RunId,
) -> Result<(), StoreError> {
    let draft_proj = p.draft.project_id;
    let expected_draft_rev = p.expected_draft_rev;
    let draft_hash = p.draft.content_hash;
    let draft_id_check = p.draft.draft_id.clone();
    let auth = p.auth;
    let cid = p.cid;
    store.read_snapshot(move |conn, _| {
        check_write_preconditions_tx(conn, auth, Some(draft_proj), None, Some(eval_run_id), cid)?;
        let row: Option<(i64, String, String)> = conn
            .query_row(
                "SELECT revision, content_hash, state FROM automation_drafts WHERE draft_id = ?1",
                [&draft_id_check],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((cur_rev_i, cur_hash_s, cur_state)) = row else {
            return Err(hidden_resource_store());
        };
        let cur_rev = Revision::new(u64::try_from(cur_rev_i).unwrap_or(0));
        if cur_rev != expected_draft_rev {
            return Err(StoreError::RevisionConflict {
                current_revision: cur_rev,
                expected_revision: expected_draft_rev,
                command_id: Some(cid),
            });
        }
        if cur_hash_s != draft_hash.as_prefixed_str() {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::EvidenceSnapshotMismatch),
                message: "Le contenu du brouillon a changé".to_owned(),
            });
        }
        if matches!(cur_state.as_str(), "published" | "archived") {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::TerminalImmutable),
                message: "Le brouillon d'automatisation est figé".to_owned(),
            });
        }
        Ok(())
    })
}

fn commit_eval_and_wire(
    store_exec: &UnleashStore,
    p: StageEvalParams,
    guard: StagedCasGuard,
    refs: &EvalCommitRefs,
) -> Result<(CommandReceipt, bool), StoreError> {
    let eval_state = if p.eval_outcome.passed {
        StoreEvalState::Passed
    } else {
        StoreEvalState::Failed
    };
    let actor_for_wire = p.actor_id.clone();
    let draft_proj = p.draft.project_id;
    let req = EvaluateAutomationDraftRequest {
        command_id: p.cid,
        request_id: p.req_id,
        authority_generation: p.auth,
        actor_id: p.actor_id,
        evaluation_id: p.evaluation_id,
        draft_id: p.draft.draft_id,
        draft_revision: p.expected_draft_rev,
        candidate_content_hash: p.draft.content_hash,
        qualification_workflow_version_id: refs.qual_wf_ver.clone(),
        evaluation_run_id: refs.run,
        data_revision_id: p.data_rev,
        automation_mode: p.store_mode,
        model_policy: p.store_policy,
        target_category: p.target_cat,
        target_ref: p.target_ref,
        evaluation_report_id: Some(refs.report.clone()),
        model_dispatch_count: 0,
        model_denied_attempt_count: p.eval_outcome.denied_attempts,
        state: eval_state,
        limitations: p.eval_outcome.limitations,
        completed_at_ms: None,
    };
    match store_exec.evaluate_automation_draft(req) {
        Ok(commit) => {
            if !commit.replayed {
                persist_wire_record_blocking(
                    store_exec,
                    &actor_for_wire,
                    &p.cmd_clone,
                    p.wire_digest,
                    Some(draft_proj),
                )?;
            }
            finalize_cas_guards_on_success(store_exec, vec![guard]);
            Ok((commit.receipt, !commit.replayed))
        }
        Err(err) => {
            cleanup_eval_qualification_rows_tx(
                store_exec,
                &refs.qual_wf_ver,
                refs.mission,
                refs.run,
                &refs.report,
            );
            rollback_cas_guards(store_exec, vec![guard]);
            Err(err)
        }
    }
}

struct EvalRowsSpec<'a> {
    qual_wf_ver_id: &'a str,
    wf_obj_hash: Sha256Digest,
    draft_proj: ProjectId,
    eval_mission_id: Uuid,
    principal_id: &'a str,
    eval_run_id: RunId,
    bundle_hash: Sha256Digest,
    eval_report_id: &'a str,
    evaluation_id: &'a str,
    checks_json: &'a str,
    passed: bool,
    report_digest: Sha256Digest,
    executed_steps: &'a [(String, bool)],
}

fn insert_eval_qualification_rows_tx(
    store: &UnleashStore,
    spec: &EvalRowsSpec<'_>,
) -> Result<(), StoreError> {
    let qual_wf_ver_id = spec.qual_wf_ver_id.to_owned();
    let wf_obj_hash = spec.wf_obj_hash.as_prefixed_str();
    let draft_proj = spec.draft_proj.to_string();
    let eval_mission_id = spec.eval_mission_id.to_string();
    let principal_id = spec.principal_id.to_owned();
    let eval_run_id = spec.eval_run_id.to_string();
    let bundle_hash = spec.bundle_hash.as_prefixed_str();
    let eval_report_id = spec.eval_report_id.to_owned();
    let evaluation_id = spec.evaluation_id.to_owned();
    let checks_json = spec.checks_json.to_owned();
    let run_terminal = if spec.passed { "succeeded" } else { "failed" }.to_owned();
    let report_result = if spec.passed { "passed" } else { "failed" }.to_owned();
    let report_digest = spec.report_digest.as_prefixed_str();
    let executed_steps = spec.executed_steps.to_vec();

    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        let t = now.as_i64();
        tx.execute(
            "INSERT OR IGNORE INTO workflow_versions
             (workflow_version_id, registry_version_id, schema_version, visibility,
              content_hash, created_at_ms, publication_project_id)
             VALUES (?1, NULL, 1, 'qualification_only', ?2, ?3, ?4)",
            params![qual_wf_ver_id, wf_obj_hash, t, draft_proj],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO missions
             (mission_id, project_id, owner_kind, owner_user_id, completion_policy, state, revision)
             VALUES (?1, ?2, 'user', ?3, 'mechanical', ?4, 1)",
            params![eval_mission_id, draft_proj, principal_id, run_terminal],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO workflow_runs
             (run_id, mission_id, workflow_version_id, purpose, selection_reason,
              effective_bundle_hash, state, revision, started_at_ms, ended_at_ms)
             VALUES (?1, ?2, ?3, 'evaluation', 'EvaluateAutomationDraft qualification',
                     ?4, ?5, 1, ?6, ?6)",
            params![
                eval_run_id,
                eval_mission_id,
                qual_wf_ver_id,
                bundle_hash,
                run_terminal,
                t,
            ],
        )?;
        let mut attempts_by_node: HashMap<String, i64> = HashMap::new();
        for (idx, (node_id, ok)) in executed_steps.into_iter().enumerate() {
            let step_attempt = {
                let entry = attempts_by_node.entry(node_id.clone()).or_insert(0);
                *entry += 1;
                *entry
            };
            let step_id = format!("evstep-{eval_run_id}-{idx}");
            let step_state = if ok { "succeeded" } else { "failed" };
            tx.execute(
                "INSERT OR IGNORE INTO step_instances
                 (step_id, run_id, iteration_id, definition_node_id, iteration_vector,
                  step_attempt, state, revision)
                 VALUES (?1, ?2, NULL, ?3, '[]', ?4, ?5, 1)",
                params![step_id, eval_run_id, node_id, step_attempt, step_state],
            )?;
        }
        tx.execute(
            "INSERT OR IGNORE INTO evaluation_reports
             (evaluation_report_id, subject_kind, subject_id, required_checks, judge_policy,
              result, content_hash, created_at_ms)
             VALUES (?1, 'automation_evaluation', ?2, ?3, 'deterministic.q20.v1', ?4, ?5, ?6)",
            params![
                eval_report_id,
                evaluation_id,
                checks_json,
                report_result,
                report_digest,
                t,
            ],
        )?;
        Ok(())
    })
}

fn cleanup_eval_qualification_rows_tx(
    store: &UnleashStore,
    qual_wf_ver_id: &str,
    eval_mission_id: Uuid,
    eval_run_id: RunId,
    eval_report_id: &str,
) {
    let wf_id = qual_wf_ver_id.to_owned();
    let mission_id = eval_mission_id.to_string();
    let run_id = eval_run_id.to_string();
    let report_id = eval_report_id.to_owned();
    let _ = store.execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
        let used: bool = tx
            .query_row(
                "SELECT EXISTS(
                     SELECT 1 FROM automation_evaluations
                     WHERE evaluation_run_id = ?1
                        OR qualification_workflow_version_id = ?2
                        OR evaluation_report_id = ?3
                 )",
                params![run_id, wf_id, report_id],
                |r| r.get(0),
            )
            .unwrap_or(true);
        if !used {
            let _ = tx.execute(
                "DELETE FROM step_instances WHERE run_id = ?1",
                [&run_id],
            );
            let _ = tx.execute(
                "DELETE FROM workflow_runs WHERE run_id = ?1",
                [&run_id],
            );
            let _ = tx.execute(
                "DELETE FROM missions WHERE mission_id = ?1",
                [&mission_id],
            );
            let _ = tx.execute(
                "DELETE FROM workflow_versions WHERE workflow_version_id = ?1 AND visibility = 'qualification_only'",
                [&wf_id],
            );
            let _ = tx.execute(
                "DELETE FROM evaluation_reports WHERE evaluation_report_id = ?1",
                [&report_id],
            );
        }
        Ok(())
    });
}

struct EvalInputSpec<'a> {
    draft: &'a AutomationDraftRecord,
    draft_revision: u64,
    content_bytes: &'a [u8],
    template_id_override: Option<&'a str>,
    store_mode: StoreAutomationMode,
    model_policy: ModelPolicy,
    budget_micros: Option<u64>,
    oracles: &'a [String],
    dry_run: bool,
    project: &'a ProjectRecord,
    sample_dr: Option<&'a LoadedEvalDataSample>,
    cmd_id: CommandId,
}

struct EvalExecutionResult {
    passed: bool,
    denied_attempts: u64,
    limitations: Vec<String>,
    checks_json: Value,
    report_digest: Sha256Digest,
    compiled_bytes: Vec<u8>,
    executed_steps: Vec<(String, bool)>,
}

fn run_deterministic_evaluation(spec: &EvalInputSpec<'_>) -> Result<EvalExecutionResult, IpcError> {
    let cid = spec.cmd_id;
    let doc = serde_json::from_slice::<Value>(spec.content_bytes).map_err(|_| {
        reason_cmd_err(
            cid,
            ReasonCode::ContractRejected,
            "Contenu du brouillon non JSON pour évaluation",
        )
    })?;
    let template_str = spec
        .template_id_override
        .or_else(|| doc.get("template_id").and_then(Value::as_str));
    let exec_mode = match spec.store_mode {
        StoreAutomationMode::Replay => ExecutionMode::DeterministicReplay,
        StoreAutomationMode::Supervised => ExecutionMode::SupervisedBlocks,
    };
    if let Some(tid_raw) = template_str {
        return evaluate_q20_template(spec, &doc, tid_raw, exec_mode);
    }
    evaluate_v1_2_workflow(spec, &doc, exec_mode)
}

fn evaluate_q20_template(
    spec: &EvalInputSpec<'_>,
    doc: &Value,
    tid_raw: &str,
    exec_mode: ExecutionMode,
) -> Result<EvalExecutionResult, IpcError> {
    let cid = spec.cmd_id;
    let tid: GuidedTemplateId = tid_raw
        .parse()
        .map_err(|_| invalid_cmd_err(cid, "Identifiant de template Q-20 inconnu"))?;
    let params_val = doc.get("parameters").cloned().unwrap_or_else(|| json!({}));
    let validated_params = validate_template_params(tid, &params_val)
        .map_err(|_| invalid_cmd_err(cid, "Paramètres Q-20 invalides"))?;
    let compiled = compile_template(tid, &validated_params)
        .map_err(|e| reason_cmd_err(cid, ReasonCode::ContractRejected, e.to_string()))?;

    let mut extra_checks = Vec::new();
    let budget_ok = match spec.budget_micros {
        Some(limit) => compiled.definition.budget().max_cost_microusd().get() <= limit,
        None => true,
    };
    if !budget_ok {
        extra_checks.push(json!({
            "check_id": "budget_micros",
            "status": "fail",
            "detail": "Le budget du workflow compilé dépasse budget_micros",
        }));
    }

    let (sample_data, claim_check, data_checks_passed) =
        build_q20_sample_and_claims(tid, &params_val, spec, &mut extra_checks);

    if let Some(oracle_err) =
        validate_oracles_for_q20(spec.oracles, tid, spec.sample_dr.is_some(), spec.dry_run)
    {
        extra_checks.push(json!({
            "check_id": "oracles",
            "status": "fail",
            "detail": oracle_err,
        }));
    }

    let report = evaluate_automation_for_publication(&AutomationEvaluationRequest {
        draft_id: spec.draft.draft_id.clone(),
        draft_revision: spec.draft_revision,
        template_id: tid,
        parameters: params_val,
        requested_mode: exec_mode,
        requested_model_policy: spec.model_policy,
        expected_compiled_digest: None,
        sample_data,
        claim_check,
    })
    .map_err(|err| {
        reason_cmd_err(
            cid,
            ReasonCode::AutomationModePolicyMismatch,
            err.to_string(),
        )
    })?;

    let all_extra_ok = extra_checks.is_empty() && data_checks_passed;
    let passed =
        report.overall_verdict == VerdictStatus::Pass && report.publish_eligible && all_extra_ok;

    let checks_json = json!({
        "report": report,
        "extra_checks": extra_checks,
        "overall_verdict": if passed { "pass" } else { "fail" },
    });
    let report_digest = canonical_sha256(&checks_json)
        .map_err(|_| internal_ipc_error("Digest rapport évaluation impossible", Some(cid)))?;

    Ok(EvalExecutionResult {
        passed,
        denied_attempts: report.model_denied_attempt_count,
        limitations: vec![
            report.summary.effect_warning,
            "qualification_only=true : aucun effet externe ni appel modèle émis.".to_owned(),
        ],
        checks_json,
        report_digest,
        compiled_bytes: compiled.normalized_bytes,
        executed_steps: Vec::new(),
    })
}

fn build_q20_sample_and_claims(
    tid: GuidedTemplateId,
    params_val: &Value,
    spec: &EvalInputSpec<'_>,
    extra_checks: &mut Vec<Value>,
) -> (EvaluationSampleData, Option<EvaluationClaimCheck>, bool) {
    let want_all_matched = spec.oracles.iter().any(|o| o == "all_matched");
    let Some(sample_dr) = spec.sample_dr else {
        if want_all_matched {
            extra_checks.push(json!({
                "check_id": "oracle_all_matched",
                "status": "fail",
                "detail": "L'oracle all_matched requiert data_revision_id sur ReconcileCsv",
            }));
            return (EvaluationSampleData::None, None, false);
        }
        return (EvaluationSampleData::None, None, true);
    };

    match tid {
        GuidedTemplateId::ReconcileCsv => {
            let expected_sep = match params_val.get("separator").and_then(Value::as_str) {
                Some("semicolon") => CsvSeparator::Semicolon,
                _ => CsvSeparator::Comma,
            };
            if sample_dr.profile.separator != expected_sep {
                extra_checks.push(json!({
                    "check_id": "data_revision_separator",
                    "status": "fail",
                    "detail": "Le séparateur de data_revision_id diverge des paramètres du template",
                }));
                return (EvaluationSampleData::None, None, false);
            }
            let left_src = params_val.get("left_source").and_then(Value::as_str);
            let right_src = params_val.get("right_source").and_then(Value::as_str);
            let right_csv = match (left_src, right_src) {
                (Some(l), Some(r)) if l == r => sample_dr.bytes.clone(),
                (_, Some(r)) => {
                    if let Ok(bytes) = read_project_relative_file(spec.project, r, spec.cmd_id) {
                        bytes
                    } else {
                        extra_checks.push(json!({
                            "check_id": "data_revision_right_source",
                            "status": "fail",
                            "detail": "Fichier right_source indisponible dans le projet pour le rapprochement",
                        }));
                        return (EvaluationSampleData::None, None, false);
                    }
                }
                (_, None) => sample_dr.bytes.clone(),
            };
            let claim = want_all_matched.then_some(EvaluationClaimCheck {
                claimed_success: true,
                expected_all_matched: Some(true),
                evaluated_candidate_digest: None,
            });
            (
                EvaluationSampleData::ReconcileCsv {
                    left_csv: sample_dr.bytes.clone(),
                    right_csv,
                },
                claim,
                true,
            )
        }
        GuidedTemplateId::ReplayRows => {
            if let Err(err) = sample_dr.parse() {
                extra_checks.push(json!({
                    "check_id": "data_revision_csv",
                    "status": "fail",
                    "detail": err.to_string(),
                }));
                return (EvaluationSampleData::None, None, false);
            }
            (
                EvaluationSampleData::ReplayRowsProfiled {
                    rows_csv: sample_dr.bytes.clone(),
                    profile: sample_dr.profile.clone(),
                    schema: sample_dr.schema.clone(),
                },
                None,
                true,
            )
        }
        _ => {
            if let Err(err) = sample_dr.parse() {
                extra_checks.push(json!({
                    "check_id": "data_revision_csv",
                    "status": "fail",
                    "detail": err.to_string(),
                }));
                return (EvaluationSampleData::None, None, false);
            }
            (EvaluationSampleData::None, None, true)
        }
    }
}

fn validate_oracles_for_q20(
    oracles: &[String],
    tid: GuidedTemplateId,
    has_data_rev: bool,
    dry_run: bool,
) -> Option<&'static str> {
    for oracle in oracles {
        if !SUPPORTED_EVAL_ORACLES.contains(&oracle.as_str()) {
            return Some("Oracle d'évaluation non reconnu");
        }
        if oracle == "dry_run" && !dry_run {
            return Some("L'oracle dry_run exige dry_run=true");
        }
        if oracle == "data_revision" && !has_data_rev {
            return Some("L'oracle data_revision exige data_revision_id");
        }
        if oracle == "all_matched" && tid != GuidedTemplateId::ReconcileCsv {
            return Some("L'oracle all_matched s'applique uniquement à template.reconcile-csv");
        }
    }
    None
}

struct V12DryRunPort<'a> {
    definition: &'a ast::Definition,
    executed_steps: Vec<(String, bool)>,
}

impl ReplayActionPort for V12DryRunPort<'_> {
    fn validate_action_implementation(&self, leaf_id: &str) -> Result<(), AutomationError> {
        if let Some(node) = self
            .definition
            .body()
            .walk()
            .find(|node| node.id().as_str() == leaf_id)
            && let NodeKind::Action(action) = node.kind()
        {
            super::replay_driver::validate_builtin_replay_action_implementation(
                action.operation().id.as_str(),
            )?;
        }
        Ok(())
    }

    fn execute_item(
        &mut self,
        step_id: &str,
        index: usize,
        _item: &Value,
        _scope_key: &str,
    ) -> Result<ActionInvocationOutcomeProxy, AutomationError> {
        Ok(ActionInvocationOutcomeProxy {
            target: TargetObservation::UniqueMatch {
                target_id: format!("dry-run:{step_id}:{index}"),
                business_identity: format!("dry-run-{index}"),
            },
            effect: EffectStatus::Succeeded,
            mutation_count: 0,
        })
    }

    fn execute_batch_hook(
        &mut self,
        _step_id: &str,
        _batch: &BatchSummary,
    ) -> Result<(), AutomationError> {
        Ok(())
    }

    fn on_node_completed(&mut self, node_id: &str, succeeded: bool) {
        self.executed_steps.push((node_id.to_owned(), succeeded));
    }
}

type ActionInvocationOutcomeProxy =
    unleash_harness::engine::automation::replay::ActionInvocationOutcome;

struct V12StaticChecks {
    all_passed: bool,
    replay_eligible: bool,
}

fn evaluate_v1_2_static_checks(
    def: &ast::Definition,
    spec: &EvalInputSpec<'_>,
    exec_mode: ExecutionMode,
    checks: &mut Vec<Value>,
) -> V12StaticChecks {
    let refs_ok =
        validate_local_references(def).is_empty() && validate_result_visibility(def).is_empty();
    checks.push(json!({
        "check_id": "references_and_visibility",
        "status": if refs_ok { "pass" } else { "fail" },
    }));

    let mode_policy_ok = validate_workflow_mode(def, exec_mode).is_ok()
        && def.model_policy().is_some_and(|p| {
            matches!(
                (p, spec.model_policy),
                (ast::ModelPolicy::Forbidden, ModelPolicy::Forbidden)
                    | (
                        ast::ModelPolicy::AllowedBounded,
                        ModelPolicy::AllowedBounded
                    )
            )
        })
        && (spec.model_policy != ModelPolicy::Forbidden
            || (def.budget().max_llm_calls().get() == 0
                && def.budget().max_cost_microusd().get() == 0));
    checks.push(json!({
        "check_id": "mode_and_model_policy",
        "status": if mode_policy_ok { "pass" } else { "fail" },
    }));

    let bounds_ok = compute_activation_bound(def.body())
        .is_ok_and(|bound| bound <= def.budget().max_step_activations().get());
    checks.push(json!({
        "check_id": "static_bounds",
        "status": if bounds_ok { "pass" } else { "fail" },
    }));

    let ast_fail_free = !node_unconditionally_fails(def.body());
    checks.push(json!({
        "check_id": "static_ast_fail",
        "status": if ast_fail_free { "pass" } else { "fail" },
    }));

    let mut replay_actions_ok = true;
    if exec_mode == ExecutionMode::DeterministicReplay {
        for node in def.body().walk() {
            if let NodeKind::Action(action) = node.kind()
                && let Err(err) =
                    super::replay_driver::validate_builtin_replay_action_implementation(
                        action.operation().id.as_str(),
                    )
            {
                replay_actions_ok = false;
                checks.push(json!({
                    "check_id": "replay_action_executable",
                    "status": "fail",
                    "node_id": node.id().as_str(),
                    "operation": action.operation().id.as_str(),
                    "detail": err.to_string(),
                }));
            }
        }
        if replay_actions_ok {
            checks.push(json!({
                "check_id": "replay_action_executable",
                "status": "pass",
            }));
        }
    }

    let budget_ok = spec
        .budget_micros
        .is_none_or(|limit| def.budget().max_cost_microusd().get() <= limit);
    checks.push(json!({
        "check_id": "budget_micros",
        "status": if budget_ok { "pass" } else { "fail" },
    }));

    V12StaticChecks {
        all_passed: refs_ok
            && mode_policy_ok
            && bounds_ok
            && ast_fail_free
            && replay_actions_ok
            && budget_ok,
        replay_eligible: refs_ok && mode_policy_ok && bounds_ok && replay_actions_ok,
    }
}

fn evaluate_v1_2_workflow(
    spec: &EvalInputSpec<'_>,
    doc: &Value,
    exec_mode: ExecutionMode,
) -> Result<EvalExecutionResult, IpcError> {
    let cid = spec.cmd_id;
    let def = ast::decode(spec.content_bytes).map_err(|_| {
        reason_cmd_err(
            cid,
            ReasonCode::ContractRejected,
            "Définition workflow v1.2 invalide",
        )
    })?;
    if def.profile() != Profile::V1_2 {
        return Err(reason_cmd_err(
            cid,
            ReasonCode::ContractRejected,
            "Le brouillon doit utiliser le profil unleash.workflow.v1.2",
        ));
    }

    let mut checks = Vec::new();
    let static_checks = evaluate_v1_2_static_checks(&def, spec, exec_mode, &mut checks);
    let mut passed = static_checks.all_passed;
    let mut denied_attempts = 0_u64;

    let (items, data_ok) = extract_v1_2_sample_items(spec.sample_dr, &mut checks);
    passed &= data_ok;

    let mut executed_steps = Vec::new();
    if exec_mode == ExecutionMode::DeterministicReplay && static_checks.replay_eligible && data_ok {
        let dry_ok = execute_v1_2_replay_dry_run(
            &def,
            &items,
            spec.sample_dr.is_some(),
            &mut checks,
            &mut denied_attempts,
            &mut executed_steps,
        );
        passed &= dry_ok;
    }

    passed &= check_v1_2_oracles(spec, &mut checks);

    let canonical = canonicalize_to_vec(doc)
        .map_err(|_| internal_ipc_error("Canonisation définition impossible", Some(cid)))?;
    let checks_json = json!({
        "schema_version": "unleash.automation-evaluation.v1",
        "qualification_only": true,
        "model_dispatch_count": 0,
        "checks": checks,
        "overall_verdict": if passed { "pass" } else { "fail" },
    });
    let report_digest = canonical_sha256(&checks_json)
        .map_err(|_| internal_ipc_error("Digest évaluation impossible", Some(cid)))?;
    Ok(EvalExecutionResult {
        passed,
        denied_attempts,
        limitations: vec!["qualification_only=true : 0 appel modèle, 0 effet externe.".to_owned()],
        checks_json,
        report_digest,
        compiled_bytes: canonical,
        executed_steps,
    })
}

fn extract_v1_2_sample_items(
    sample_dr: Option<&LoadedEvalDataSample>,
    checks: &mut Vec<Value>,
) -> (Vec<Value>, bool) {
    let Some(sample_dr) = sample_dr else {
        return (Vec::new(), true);
    };
    let Ok(rev) = sample_dr.parse() else {
        checks.push(json!({ "check_id": "data_revision_csv", "status": "fail" }));
        return (Vec::new(), false);
    };
    checks.push(json!({ "check_id": "data_revision_csv", "status": "pass" }));
    let items = rev
        .rows
        .iter()
        .map(|r| json!({ "row_id": r.row_id, "cells": r.raw_cells }))
        .collect();
    (items, true)
}

fn execute_v1_2_replay_dry_run(
    def: &ast::Definition,
    items: &[Value],
    has_explicit_sample: bool,
    checks: &mut Vec<Value>,
    denied_attempts: &mut u64,
    executed_steps: &mut Vec<(String, bool)>,
) -> bool {
    let mut port = V12DryRunPort {
        definition: def,
        executed_steps: Vec::new(),
    };
    let mut null_port = NullModelPort;
    let mut gate = ModelDispatchGate::forbidden(&mut null_port);
    let mut barrier = EffectBarrierRegistry::default();
    let budget = ReplayExecutionBudget {
        max_items: 10_000,
        max_bytes: 10 * 1024 * 1024,
        max_steps: def.budget().max_step_activations().get(),
        max_concurrent_workers: def
            .budget()
            .max_concurrent_action_executions()
            .map_or(1, |c| usize::try_from(c.get()).unwrap_or(1).max(1)),
    };
    let synthetic_items;
    let effective_items =
        if !has_explicit_sample && items.is_empty() && contains_root_input_for_each(def.body()) {
            synthetic_items = [json!({ "row_id": "dry-run-0", "cells": {} })];
            &synthetic_items[..]
        } else {
            items
        };
    let caps = builtin_replay_capabilities();
    let res = execute_mechanical_replay_with_capabilities(
        def,
        effective_items,
        &budget,
        &mut port,
        &mut gate,
        &mut barrier,
        &caps,
    );
    *denied_attempts = denied_attempts.saturating_add(gate.denied_attempt_count());
    *executed_steps = port.executed_steps;
    let check_id = if contains_for_each_node(def.body()) {
        "for_each_dry_run"
    } else {
        "replay_dry_run"
    };
    match res {
        Ok(_) => {
            checks.push(json!({ "check_id": check_id, "status": "pass" }));
            true
        }
        Err(err) => {
            checks.push(json!({
                "check_id": check_id,
                "status": "fail",
                "reason_code": err.reason_code(),
                "detail": err.to_string(),
            }));
            false
        }
    }
}

fn check_v1_2_oracles(spec: &EvalInputSpec<'_>, checks: &mut Vec<Value>) -> bool {
    for oracle in spec.oracles {
        if !SUPPORTED_EVAL_ORACLES.contains(&oracle.as_str())
            || (oracle == "dry_run" && !spec.dry_run)
            || (oracle == "data_revision" && spec.sample_dr.is_none())
            || oracle == "all_matched"
        {
            checks.push(json!({ "check_id": "oracles", "status": "fail" }));
            return false;
        }
    }
    true
}

fn contains_for_each_node(node: &Node) -> bool {
    match node.kind() {
        NodeKind::ForEach(_) => true,
        NodeKind::Sequence(seq) => seq.steps().any(contains_for_each_node),
        NodeKind::Parallel(par) => par.branches().any(contains_for_each_node),
        NodeKind::Choice(ch) => {
            ch.cases().any(|c| contains_for_each_node(c.then()))
                || contains_for_each_node(ch.otherwise())
        }
        NodeKind::Repeat(rep) => contains_for_each_node(rep.body()),
        _ => false,
    }
}

fn contains_root_input_for_each(node: &Node) -> bool {
    match node.kind() {
        NodeKind::ForEach(fe) => {
            fe.items_path().root() == Root::Input
                || contains_root_input_for_each(fe.body())
                || fe.after_batch().is_some_and(contains_root_input_for_each)
        }
        NodeKind::Sequence(seq) => seq.steps().any(contains_root_input_for_each),
        NodeKind::Parallel(par) => par.branches().any(contains_root_input_for_each),
        NodeKind::Choice(ch) => {
            ch.cases().any(|c| contains_root_input_for_each(c.then()))
                || contains_root_input_for_each(ch.otherwise())
        }
        NodeKind::Repeat(rep) => contains_root_input_for_each(rep.body()),
        _ => false,
    }
}

fn node_unconditionally_fails(node: &Node) -> bool {
    match node.kind() {
        NodeKind::Fail(_) => true,
        NodeKind::Sequence(seq) => seq.steps().any(node_unconditionally_fails),
        NodeKind::Parallel(par) => {
            let total = par.branches().len();
            match par.join() {
                Join::All => par.branches().any(node_unconditionally_fails),
                Join::AnySuccess => par.branches().all(node_unconditionally_fails),
                Join::Quorum => {
                    let required = par
                        .required_successes()
                        .and_then(|c| usize::try_from(c.get()).ok())
                        .unwrap_or(1)
                        .min(total);
                    let viable = par
                        .branches()
                        .filter(|branch| !node_unconditionally_fails(branch))
                        .count();
                    viable < required
                }
            }
        }
        NodeKind::Choice(ch) => {
            ch.cases()
                .all(|case| node_unconditionally_fails(case.then()))
                && node_unconditionally_fails(ch.otherwise())
        }
        NodeKind::Repeat(rep) => node_unconditionally_fails(rep.body()),
        NodeKind::ForEach(fe) => {
            node_unconditionally_fails(fe.body())
                || fe.after_batch().is_some_and(node_unconditionally_fails)
        }
        NodeKind::Action(_) | NodeKind::Task(_) => false,
    }
}

// ---------------------------------------------------------------------------
// PublishAutomationVersion (`B1`/`B2`/`E3`)
// ---------------------------------------------------------------------------

async fn cmd_publish_automation_version(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let auth = check_authority(&state.store, cmd).await?;
    let payload: PublishAutomationVersionPayload =
        decode_command_payload(cmd, "Payload PublishAutomationVersion invalide")?;
    validate_publish_payload_bounds(&payload, cid)?;
    let draft_id = payload
        .draft_id
        .clone()
        .unwrap_or_else(|| cmd.aggregate_id.to_string());
    if Uuid::nil().to_string() == draft_id {
        return Err(invalid_cmd_err(cid, "draft_id nul interdit"));
    }

    let (wire_digest, record_hex) = wire_digest_and_hex(cmd)?;
    let av_id = format!("av-{record_hex}");
    let expected_ref = format!("automation-version:{av_id}");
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

    let (draft, content_bytes, vr_id, expected_draft_revision) =
        load_publishable_draft(&state.store, session, cmd, &payload, &draft_id).await?;
    let expected_prev_ver = payload.expected_previous_version.unwrap_or(0);
    let compiled_wf_bytes = extract_publishable_workflow_bytes(&content_bytes, cid)?;

    ensure_principal_registered(&state.store, session)
        .await
        .map_err(|e| e.with_command_id(cid))?;

    let commit = execute_publish_automation_version(
        &state.store,
        session.allowed_projects.clone(),
        PublishExecParams {
            cid,
            req_id: cmd.request_id,
            auth,
            actor_id: session.actor_id.clone(),
            principal_id: session.actor_ref.clone(),
            cmd_clone: cmd.clone(),
            wire_digest,
            draft,
            expected_draft_revision,
            expected_prev_ver,
            av_id,
            record_hex,
            vr_id,
            eval_id_opt: payload.evaluation_id,
            release_notes: payload.release_notes.unwrap_or_default(),
            compiled_wf_bytes,
        },
    )
    .await?;

    publish_command_events(state, &commit.receipt, 1, !commit.replayed, false).await;
    Ok(commit.receipt)
}

fn validate_publish_payload_bounds(
    payload: &PublishAutomationVersionPayload,
    cid: CommandId,
) -> Result<(), IpcError> {
    if let Some(ref did) = payload.draft_id {
        validate_bounded_text(did, "draft_id", MAX_TEXT_REF_BYTES, false, cid)?;
    }
    if let Some(ref vrid) = payload.validation_report_id {
        validate_bounded_text(vrid, "validation_report_id", MAX_TEXT_REF_BYTES, false, cid)?;
    }
    if let Some(ref eid) = payload.evaluation_id {
        validate_bounded_text(eid, "evaluation_id", MAX_TEXT_REF_BYTES, false, cid)?;
    }
    if let Some(ref notes) = payload.release_notes {
        validate_bounded_text(notes, "release_notes", MAX_REASON_BYTES, true, cid)?;
    }
    Ok(())
}

async fn load_publishable_draft(
    store: &Arc<UnleashStore>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    payload: &PublishAutomationVersionPayload,
    draft_id: &str,
) -> Result<(AutomationDraftRecord, Vec<u8>, String, Revision), IpcError> {
    let cid = cmd.command_id;
    let (draft, content_bytes) =
        load_automation_draft_with_bytes(store, session, cmd, draft_id).await?;
    ensure_command_scope(session, cmd, Some(draft.project_id))?;
    let expected_draft_revision = parse_expected_draft_revision(
        payload.draft_revision,
        cmd.expected_revision,
        Some(draft.revision),
        cid,
    )?;
    if draft.revision != expected_draft_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: draft.revision,
            expected_revision: expected_draft_revision,
            command_id: Some(cid),
        }
        .to_ipc_error());
    }
    if draft.state != StoreDraftState::Validated {
        return Err(reason_cmd_err(
            cid,
            ReasonCode::ContractRejected,
            "Le brouillon doit être dans l'état validated avant publication",
        ));
    }
    if draft.supported_modes.is_empty() {
        return Err(reason_cmd_err(
            cid,
            ReasonCode::AutomationModePolicyMismatch,
            "Aucun mode publiable déclaré sur le brouillon",
        ));
    }
    let Some(vr_id) = draft.validation_report_id.clone() else {
        return Err(reason_cmd_err(
            cid,
            ReasonCode::ValidationMissing,
            "validation_report_id manquant sur le brouillon",
        ));
    };
    if payload
        .validation_report_id
        .as_deref()
        .is_some_and(|given| given != vr_id)
    {
        return Err(reason_cmd_err(
            cid,
            ReasonCode::EvidenceSnapshotMismatch,
            "validation_report_id diverge de celui attaché au brouillon",
        ));
    }
    Ok((draft, content_bytes, vr_id, expected_draft_revision))
}

fn extract_publishable_workflow_bytes(
    content_bytes: &[u8],
    cmd_id: CommandId,
) -> Result<Vec<u8>, IpcError> {
    let doc = serde_json::from_slice::<Value>(content_bytes).map_err(|_| {
        reason_cmd_err(
            cmd_id,
            ReasonCode::ContractRejected,
            "Contenu du brouillon non JSON",
        )
    })?;
    if let (Some(tid_raw), Some(params_val)) = (
        doc.get("template_id").and_then(Value::as_str),
        doc.get("parameters"),
    ) {
        let tid: GuidedTemplateId = tid_raw
            .parse()
            .map_err(|_| invalid_cmd_err(cmd_id, "Identifiant de template Q-20 inconnu"))?;
        let params = validate_template_params(tid, params_val)
            .map_err(|_| invalid_cmd_err(cmd_id, "Paramètres template invalides"))?;
        let compiled = compile_template(tid, &params)
            .map_err(|err| reason_cmd_err(cmd_id, ReasonCode::ContractRejected, err.to_string()))?;
        return Ok(compiled.normalized_bytes);
    }
    canonicalize_to_vec(&doc).map_err(|_| {
        internal_ipc_error(
            "Canonisation du workflow automatisé impossible",
            Some(cmd_id),
        )
    })
}

struct PublishExecParams {
    cid: CommandId,
    req_id: RequestId,
    auth: AuthorityGeneration,
    actor_id: unleash_domain::ActorId,
    principal_id: String,
    cmd_clone: CommandEnvelope,
    wire_digest: Sha256Digest,
    draft: AutomationDraftRecord,
    expected_draft_revision: Revision,
    expected_prev_ver: u32,
    av_id: String,
    record_hex: String,
    vr_id: String,
    eval_id_opt: Option<String>,
    release_notes: String,
    compiled_wf_bytes: Vec<u8>,
}

async fn execute_publish_automation_version(
    store: &Arc<UnleashStore>,
    allowed: Option<HashSet<ProjectId>>,
    p: PublishExecParams,
) -> Result<AutomationVersionCommit, IpcError> {
    let cid = p.cid;
    let reg_ver_id = deterministic_uuid("registry-version", &p.record_hex).to_string();
    let param_schema_bytes = canonicalize_to_vec(&json!({
        "schema_version": 1,
        "entry_id": p.draft.entry_id,
        "draft_id": p.draft.draft_id,
    }))
    .map_err(|_| internal_ipc_error("Canonisation schéma paramètres impossible", Some(cid)))?;

    let store_exec = Arc::clone(store);
    tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
        let disc_receipt_id =
            verify_all_publish_preconditions_before_write(&store_exec, allowed.as_ref(), &p)?;

        let mut guards = Vec::new();
        let param_guard = stage_cas_bytes_safe(
            &store_exec,
            &param_schema_bytes,
            "application/json",
            "automation_version",
            &p.av_id,
            "parameter_schema_hash",
        )?;
        let param_hash = param_guard.hash;
        guards.push(param_guard);

        let (mode_wf_ids, mode_specs) =
            match prepare_mode_publication_specs(&store_exec, &p, &mut guards) {
                Ok(pair) => pair,
                Err(err) => {
                    rollback_cas_guards(&store_exec, guards);
                    return Err(err);
                }
            };

        if let Err(err) =
            insert_published_mode_workflows_tx(&store_exec, p.draft.project_id, &mode_wf_ids)
        {
            cleanup_unused_wf_versions_tx(&store_exec, &mode_wf_ids);
            rollback_cas_guards(&store_exec, guards);
            return Err(err);
        }

        let actor_for_wire = p.actor_id.clone();
        let draft_proj = p.draft.project_id;
        let req = PublishAutomationVersionRequest {
            command_id: cid,
            request_id: p.req_id,
            authority_generation: p.auth,
            actor_id: p.actor_id,
            draft_id: p.draft.draft_id,
            expected_draft_revision: p.expected_draft_revision,
            automation_version_id: p.av_id,
            registry_version_id: reg_ver_id,
            scope_kind: "project".to_owned(),
            scope_owner_key: draft_proj.to_string(),
            expected_previous_version: p.expected_prev_ver,
            parameter_schema_hash: param_hash,
            author_principal_id: p.principal_id,
            discovery_receipt_id: disc_receipt_id,
            modes: mode_specs,
        };
        match store_exec.publish_automation_version(req) {
            Ok(commit) => {
                if !commit.replayed {
                    persist_wire_record_blocking(
                        &store_exec,
                        &actor_for_wire,
                        &p.cmd_clone,
                        p.wire_digest,
                        Some(draft_proj),
                    )?;
                }
                finalize_cas_guards_on_success(&store_exec, guards);
                Ok(commit)
            }
            Err(err) => {
                cleanup_unused_wf_versions_tx(&store_exec, &mode_wf_ids);
                rollback_cas_guards(&store_exec, guards);
                Err(err)
            }
        }
    })
    .await
    .map_err(|_| internal_ipc_error("Publication version automatisation interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
}

fn verify_all_publish_preconditions_before_write(
    store: &UnleashStore,
    allowed: Option<&HashSet<ProjectId>>,
    p: &PublishExecParams,
) -> Result<String, StoreError> {
    let now_ms = TimestampMs::new(chrono::Utc::now().timestamp_millis());
    store.read_snapshot(|conn, _| {
        let scope_owner = p.draft.project_id.to_string();
        check_write_preconditions_tx(
            conn,
            p.auth,
            Some(p.draft.project_id),
            Some(&scope_owner),
            None,
            p.cid,
        )?;
        let Some(ref disc_id) = p.draft.discovery_receipt_id else {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::DiscoveryRequired),
                message: "Un reçu de découverte F009 réel est requis avant publication".to_owned(),
            });
        };
        verify_discovery_receipt_conn(
            conn,
            disc_id,
            p.draft.project_id,
            allowed,
            p.auth,
            now_ms,
            p.cid,
        )?;

        let principal_active: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM principals WHERE principal_id = ?1 AND state = 'active')",
            [&p.principal_id],
            |r| r.get(0),
        )?;
        if !principal_active {
            return Err(StoreError::CapabilityDenied {
                reason: ReasonCode::AccessRevoked,
                message: "Principal auteur inactif ou introuvable".to_owned(),
            });
        }

        let report_ok: Option<(String, String, String)> = conn
            .query_row(
                "SELECT subject_kind, subject_id, result
                 FROM evaluation_reports WHERE evaluation_report_id = ?1",
                [&p.vr_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((skind, sid, sres)) = report_ok else {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ValidationMissing),
                message: "Rapport de validation introuvable".to_owned(),
            });
        };
        if skind != "automation_draft"
            || sid != p.draft.draft_id
            || !matches!(sres.as_str(), "passed" | "valid")
        {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: "Le rapport de validation n'est pas réussi".to_owned(),
            });
        }

        verify_publish_eval_and_version_conn(conn, allowed, p, &scope_owner)?;
        Ok(disc_id.clone())
    })
}

fn verify_publish_eval_and_version_conn(
    conn: &Connection,
    allowed: Option<&HashSet<ProjectId>>,
    p: &PublishExecParams,
    scope_owner: &str,
) -> Result<(), StoreError> {
    if let Some(ref eid) = p.eval_id_opt {
        let ev_row: Option<(String, String, String, String)> = conn
            .query_row(
                "SELECT d.project_id, e.draft_id, e.candidate_content_hash, e.state
                 FROM automation_evaluations e
                 JOIN automation_drafts d ON d.draft_id = e.draft_id
                 WHERE e.evaluation_id = ?1",
                [eid],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((ev_proj_s, ev_draft, ev_hash, ev_state)) = ev_row else {
            return Err(hidden_resource_store());
        };
        let ev_proj: ProjectId = ev_proj_s.parse()?;
        ensure_project_fk_visible(allowed, p.draft.project_id, ev_proj)?;
        if ev_draft != p.draft.draft_id || ev_hash != p.draft.content_hash.as_prefixed_str() {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::EvidenceSnapshotMismatch),
                message: "L'évaluation indiquée ne correspond pas au brouillon courant".to_owned(),
            });
        }
        if ev_state != "passed" {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::EvidenceUnavailable),
                message: "L'évaluation indiquée n'est pas dans l'état passed".to_owned(),
            });
        }
    }

    for mode in &p.draft.supported_modes {
        let mut stmt = conn.prepare(
            "SELECT er.required_checks
             FROM automation_evaluations e
             LEFT JOIN evaluation_reports er ON er.evaluation_report_id = e.evaluation_report_id
             WHERE e.draft_id = ?1
               AND e.candidate_content_hash = ?2
               AND e.automation_mode = ?3
               AND e.state = 'passed'
               AND (?3 != 'replay' OR e.model_dispatch_count = 0)",
        )?;
        let rows = stmt.query_map(
            params![
                p.draft.draft_id,
                p.draft.content_hash.as_prefixed_str(),
                mode
            ],
            |r| r.get::<_, Option<String>>(0),
        )?;
        let mut has_qualified = false;
        for item in rows {
            let checks_opt = item?;
            if let Some(raw_checks) = checks_opt
                && report_checks_allow_publication(&raw_checks, mode)
            {
                has_qualified = true;
                break;
            }
        }
        if !has_qualified {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::EvidenceUnavailable),
                message: "Aucune évaluation réussie pour l'un des modes déclarés".to_owned(),
            });
        }
    }

    let max_ver: i64 = conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM registry_versions
         WHERE entry_kind = 'automation' AND scope_kind = 'project'
           AND scope_owner_key = ?1 AND entry_id = ?2",
        params![scope_owner, p.draft.entry_id],
        |r| r.get(0),
    )?;
    if max_ver != i64::from(p.expected_prev_ver) {
        return Err(StoreError::RevisionConflict {
            current_revision: Revision::new(u64::try_from(max_ver).unwrap_or(0)),
            expected_revision: Revision::new(u64::from(p.expected_prev_ver)),
            command_id: Some(p.cid),
        });
    }
    Ok(())
}

fn report_checks_allow_publication(raw_checks: &str, mode: &str) -> bool {
    let Ok(val) = serde_json::from_str::<Value>(raw_checks) else {
        return false;
    };
    if let Some(report) = val.get("report") {
        return val.get("overall_verdict").and_then(Value::as_str) == Some("pass")
            && report.get("overall_verdict").and_then(Value::as_str) == Some("pass")
            && report.get("publish_eligible").and_then(Value::as_bool) == Some(true);
    }
    let Some(checks) = val.get("checks").and_then(Value::as_array) else {
        return false;
    };
    if val.get("overall_verdict").and_then(Value::as_str) != Some("pass") {
        return false;
    }
    let has_status = |id: &str, status: &str| {
        checks.iter().any(|c| {
            c.get("check_id").and_then(Value::as_str) == Some(id)
                && c.get("status").and_then(Value::as_str) == Some(status)
        })
    };
    if !has_status("static_bounds", "pass") || has_status("static_ast_fail", "fail") {
        return false;
    }
    if mode == "replay" {
        return has_status("replay_dry_run", "pass") || has_status("for_each_dry_run", "pass");
    }
    true
}

fn prepare_mode_publication_specs(
    store: &UnleashStore,
    p: &PublishExecParams,
    guards: &mut Vec<StagedCasGuard>,
) -> Result<
    (
        Vec<(String, Sha256Digest)>,
        Vec<AutomationModePublicationSpec>,
    ),
    StoreError,
> {
    let mut mode_wf_ids = Vec::with_capacity(p.draft.supported_modes.len());
    let mut mode_specs = Vec::with_capacity(p.draft.supported_modes.len());
    for mode_str in &p.draft.supported_modes {
        let policy_str = if mode_str == "replay" {
            "forbidden"
        } else {
            "allowed_bounded"
        };
        let wv_id = format!("wv-auto-{}-{mode_str}", p.record_hex);
        let wf_guard = stage_cas_bytes_safe(
            store,
            &p.compiled_wf_bytes,
            "application/json",
            "workflow_version",
            &wv_id,
            "content_hash",
        )?;
        let wf_hash = wf_guard.hash;
        guards.push(wf_guard);

        let driver_bytes = canonicalize_to_vec(&json!({
            "schema_version": 1,
            "entry_id": p.draft.entry_id,
            "mode": mode_str,
            "model_policy": policy_str,
            "workflow_version_id": wv_id,
            "workflow_digest": wf_hash.as_prefixed_str(),
        }))?;
        let driver_guard = stage_cas_bytes_safe(
            store,
            &driver_bytes,
            "application/json",
            "automation_version_mode",
            &p.av_id,
            "driver_manifest_hash",
        )?;
        let driver_hash = driver_guard.hash;
        guards.push(driver_guard);

        let contract_bytes = canonicalize_to_vec(&json!({
            "schema_version": 1,
            "entry_id": p.draft.entry_id,
            "validation_report_id": p.vr_id,
            "evaluation_id": p.eval_id_opt.as_deref().unwrap_or(""),
            "release_notes": p.release_notes,
            "mode": mode_str,
        }))?;
        let contract_guard = stage_cas_bytes_safe(
            store,
            &contract_bytes,
            "application/json",
            "automation_version_mode",
            &p.av_id,
            "contract_manifest_hash",
        )?;
        let contract_hash = contract_guard.hash;
        guards.push(contract_guard);

        mode_wf_ids.push((wv_id.clone(), wf_hash));
        mode_specs.push(AutomationModePublicationSpec {
            automation_mode: mode_str.clone(),
            workflow_version_id: wv_id,
            model_policy: policy_str.to_owned(),
            driver_manifest_hash: driver_hash,
            contract_manifest_hash: contract_hash,
        });
    }
    Ok((mode_wf_ids, mode_specs))
}

fn insert_published_mode_workflows_tx(
    store: &UnleashStore,
    project_id: ProjectId,
    mode_wf_ids: &[(String, Sha256Digest)],
) -> Result<(), StoreError> {
    let draft_proj_str = project_id.to_string();
    let wf_pairs: Vec<(String, String)> = mode_wf_ids
        .iter()
        .map(|(id, h)| (id.clone(), h.as_prefixed_str()))
        .collect();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        let t = now.as_i64();
        for (wv_id, wf_hash_str) in &wf_pairs {
            tx.execute(
                "INSERT OR IGNORE INTO workflow_versions
                 (workflow_version_id, registry_version_id, schema_version, visibility,
                  content_hash, created_at_ms, publication_project_id)
                 VALUES (?1, NULL, 1, 'published', ?2, ?3, ?4)",
                params![wv_id, wf_hash_str, t, draft_proj_str],
            )?;
        }
        Ok(())
    })
}

fn cleanup_unused_wf_versions_tx(store: &UnleashStore, mode_wf_ids: &[(String, Sha256Digest)]) {
    let ids: Vec<String> = mode_wf_ids.iter().map(|(id, _)| id.clone()).collect();
    let _ = store.execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
        for wv_id in &ids {
            let _ = tx.execute(
                "DELETE FROM workflow_versions
                 WHERE workflow_version_id = ?1
                   AND registry_version_id IS NULL
                   AND NOT EXISTS(
                       SELECT 1 FROM automation_version_modes WHERE workflow_version_id = ?1
                   )
                   AND NOT EXISTS(
                       SELECT 1 FROM workflow_runs WHERE workflow_version_id = ?1
                   )",
                [wv_id],
            );
        }
        Ok(())
    });
}

// ---------------------------------------------------------------------------
// Deprecate / Revoke / Learn / Repair
// ---------------------------------------------------------------------------

struct VersionLifecycleSpec {
    auth: AuthorityGeneration,
    wire_digest: Sha256Digest,
    deprecating: bool,
    av_id: String,
    reason: String,
    owner_opt: Option<ProjectId>,
}

async fn cmd_version_lifecycle(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let auth = check_authority(&state.store, cmd).await?;
    let deprecating = cmd.command_type == "DeprecateAutomationVersion";
    let (av_id_opt, reason, replacement_opt) = if deprecating {
        let p: DeprecateAutomationVersionPayload =
            decode_command_payload(cmd, "Payload DeprecateAutomationVersion invalide")?;
        if let Some(ref rep) = p.replacement_version_id {
            validate_bounded_text(
                rep,
                "replacement_version_id",
                MAX_TEXT_REF_BYTES,
                false,
                cid,
            )?;
        }
        (p.automation_version_id, p.reason, p.replacement_version_id)
    } else {
        let p: RevokeAutomationVersionPayload =
            decode_command_payload(cmd, "Payload RevokeAutomationVersion invalide")?;
        if let Some(ref pol) = p.revocation_policy {
            validate_bounded_text(pol, "revocation_policy", MAX_TEXT_REF_BYTES, false, cid)?;
        }
        (p.automation_version_id, p.reason, None)
    };
    validate_bounded_text(&reason, "reason", MAX_REASON_BYTES, false, cid)?;
    if let Some(ref av) = av_id_opt {
        validate_bounded_text(av, "automation_version_id", MAX_TEXT_REF_BYTES, false, cid)?;
    }
    let av_id = av_id_opt.unwrap_or_else(|| cmd.aggregate_id.to_string());
    if av_id.trim().is_empty() {
        return Err(invalid_cmd_err(cid, "automation_version_id requis"));
    }
    if let Some(ref rep) = replacement_opt
        && rep == &av_id
    {
        return Err(invalid_cmd_err(
            cid,
            "replacement_version_id ne peut pas référencer la même version",
        ));
    }

    let (wire_digest, _) = wire_digest_and_hex(cmd)?;
    let expected_ref = format!("automation-version:{av_id}");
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

    let owner_opt = verify_version_lifecycle_scope(
        &state.store,
        session,
        cmd,
        &av_id,
        replacement_opt.as_deref(),
    )
    .await?;

    execute_version_lifecycle_commit(
        state,
        session,
        cmd,
        VersionLifecycleSpec {
            auth,
            wire_digest,
            deprecating,
            av_id,
            reason,
            owner_opt,
        },
    )
    .await
}

async fn execute_version_lifecycle_commit(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    spec: VersionLifecycleSpec,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let store = Arc::clone(&state.store);
    let expected_registry_revision = cmd.expected_revision;
    let request_id = cmd.request_id;
    let actor_id = session.actor_id.clone();
    let actor_for_wire = session.actor_id.clone();
    let cmd_clone = cmd.clone();
    let commit = tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
        let res = if spec.deprecating {
            store.deprecate_automation_version(DeprecateAutomationVersionRequest {
                command_id: cid,
                request_id,
                authority_generation: spec.auth,
                actor_id,
                automation_version_id: spec.av_id,
                expected_registry_revision,
                reason: spec.reason,
            })?
        } else {
            store.revoke_automation_version(RevokeAutomationVersionRequest {
                command_id: cid,
                request_id,
                authority_generation: spec.auth,
                actor_id,
                automation_version_id: spec.av_id,
                expected_registry_revision,
                reason: spec.reason,
            })?
        };
        if !res.replayed {
            persist_wire_record_blocking(
                &store,
                &actor_for_wire,
                &cmd_clone,
                spec.wire_digest,
                spec.owner_opt,
            )?;
        }
        Ok(res)
    })
    .await
    .map_err(|_| internal_ipc_error("Cycle de vie version automatisation interrompu", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

    publish_command_events(state, &commit.receipt, 1, !commit.replayed, false).await;
    Ok(commit.receipt)
}

async fn verify_version_lifecycle_scope(
    store: &Arc<UnleashStore>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    av_id: &str,
    replacement_opt: Option<&str>,
) -> Result<Option<ProjectId>, IpcError> {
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
    let av_key = av_id.to_owned();
    let rep_key = replacement_opt.map(ToOwned::to_owned);
    let allowed = session.allowed_projects.clone();
    let cmd_proj = cmd.project_id;
    tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
        verify_automation_version_visible(&store_check, &av_key, None, allowed.as_ref())?;
        let ver = store_check.get_automation_version(&av_key)?.value;
        let owner_opt = owner_project_of_version(&ver)?;
        if let Some(owner) = owner_opt {
            if allowed.as_ref().is_some_and(|set| !set.contains(&owner)) {
                return Err(hidden_resource_store());
            }
            if cmd_proj.is_some_and(|p| p != owner) {
                return Err(StoreError::ScopeDenied {
                    reason: Some(ReasonCode::AccessDenied),
                    message: "Version d'automatisation rattachée à un autre projet".to_owned(),
                });
            }
        } else if allowed.is_some() {
            return Err(StoreError::ScopeDenied {
                reason: Some(ReasonCode::AccessDenied),
                message: "Session scopée ne peut modifier une version globale".to_owned(),
            });
        }
        if let Some(rep) = rep_key {
            verify_automation_version_visible(&store_check, &rep, None, allowed.as_ref())?;
            let rep_rec = store_check.get_automation_version(&rep)?.value;
            let rep_owner = owner_project_of_version(&rep_rec)?;
            match (owner_opt, rep_owner) {
                (Some(owner), Some(r_owner)) => {
                    ensure_project_fk_visible(allowed.as_ref(), owner, r_owner)?;
                }
                (None, None) => {}
                (Some(_), None) | (None, Some(_)) => {
                    return Err(StoreError::ScopeDenied {
                        reason: Some(ReasonCode::AccessDenied),
                        message: "replacement_version_id de portée incompatible".to_owned(),
                    });
                }
            }
            if rep_rec.publication_state == "revoked" {
                return Err(StoreError::CapabilityDenied {
                    reason: ReasonCode::DefinitionRevoked,
                    message: "Version de remplacement révoquée".to_owned(),
                });
            }
        }
        Ok(owner_opt)
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture version automatisation interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
}

async fn cmd_learn_automation(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let auth = check_authority(&state.store, cmd).await?;
    let payload: LearnAutomationPayload =
        decode_command_payload(cmd, "Payload LearnAutomation invalide")?;
    if cmd.aggregate_id.is_nil() {
        return Err(invalid_cmd_err(cid, "aggregate_id nul interdit"));
    }
    validate_bounded_text(
        &payload.target_ref,
        "target_ref",
        MAX_TEXT_REF_BYTES,
        false,
        cid,
    )?;
    if let Some(ref did) = payload.draft_id {
        validate_bounded_text(did, "draft_id", MAX_TEXT_REF_BYTES, false, cid)?;
    }
    if let Some(ref prov) = payload.provenance_ref {
        validate_bounded_text(prov, "provenance_ref", MAX_TEXT_REF_BYTES, false, cid)?;
    }
    if let Some(ref prof) = payload.provider_profile_ref {
        validate_bounded_text(prof, "provider_profile_ref", MAX_TEXT_REF_BYTES, false, cid)?;
    }
    if payload.max_steps == Some(0) {
        return Err(invalid_cmd_err(cid, "max_steps doit être >= 1"));
    }

    let new_draft_id = cmd.aggregate_id.to_string();
    let (wire_digest, _) = wire_digest_and_hex(cmd)?;
    let expected_ref = format!("automation-draft:{new_draft_id}");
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

    let (owner_project, source_draft_opt) =
        resolve_learn_source_draft(&state.store, session, cmd, &payload).await?;

    let entry_id = source_draft_opt.as_ref().map_or_else(
        || {
            let short = new_draft_id.split('-').next().unwrap_or("learned");
            format!("auto.learn.{short}")
        },
        |src| src.entry_id.clone(),
    );
    let supported_modes = match payload.model_policy {
        ModelPolicy::AllowedBounded => vec!["supervised".to_owned()],
        ModelPolicy::Forbidden => vec!["replay".to_owned()],
    };
    let learned_bytes = build_learn_doc_bytes(&entry_id, &payload, cid)?;
    validate_bounded_draft_bytes(&learned_bytes, cid)?;

    ensure_principal_registered(&state.store, session)
        .await
        .map_err(|e| e.with_command_id(cid))?;

    let commit = execute_learn_automation(
        &state.store,
        session.allowed_projects.clone(),
        LearnExecParams {
            cid,
            req_id: cmd.request_id,
            auth,
            actor_id: session.actor_id.clone(),
            principal_id: session.actor_ref.clone(),
            cmd_clone: cmd.clone(),
            wire_digest,
            new_draft_id,
            owner_project,
            entry_id,
            src_run: source_draft_opt.as_ref().and_then(|s| s.source_run_id),
            disc_id: source_draft_opt
                .as_ref()
                .and_then(|s| s.discovery_receipt_id.clone()),
            learned_bytes,
            supported_modes,
        },
    )
    .await?;
    publish_command_events(state, &commit.receipt, 1, !commit.replayed, false).await;
    Ok(commit.receipt)
}

async fn resolve_learn_source_draft(
    store: &Arc<UnleashStore>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    payload: &LearnAutomationPayload,
) -> Result<(ProjectId, Option<AutomationDraftRecord>), IpcError> {
    let cid = cmd.command_id;
    let Some(ref src_draft_id) = payload.draft_id else {
        let owner = ensure_command_scope(session, cmd, None)?;
        return Ok((owner, None));
    };
    let src = load_visible_automation_draft(store, session, cmd, src_draft_id).await?;
    let owner = ensure_command_scope(session, cmd, Some(src.project_id))?;
    if let Some(expected_src_rev) = payload.draft_revision
        && src.revision.as_u64() != expected_src_rev
    {
        return Err(StoreError::RevisionConflict {
            current_revision: src.revision,
            expected_revision: Revision::new(expected_src_rev),
            command_id: Some(cid),
        }
        .to_ipc_error());
    }
    Ok((owner, Some(src)))
}

fn build_learn_doc_bytes(
    entry_id: &str,
    payload: &LearnAutomationPayload,
    cid: CommandId,
) -> Result<Vec<u8>, IpcError> {
    let learned_doc = json!({
        "schema_version": "unleash.automation-learn.v1",
        "entry_id": entry_id,
        "source_draft_id": payload.draft_id,
        "draft_revision": payload.draft_revision,
        "target_ref": payload.target_ref,
        "provenance_ref": payload.provenance_ref,
        "model_policy": match payload.model_policy {
            ModelPolicy::Forbidden => "forbidden",
            ModelPolicy::AllowedBounded => "allowed_bounded",
        },
        "provider_profile_ref": payload.provider_profile_ref,
        "budget_micros": payload.budget_micros,
        "max_steps": payload.max_steps,
    });
    canonicalize_to_vec(&learned_doc)
        .map_err(|_| internal_ipc_error("Canonisation brouillon learn impossible", Some(cid)))
}

struct LearnExecParams {
    cid: CommandId,
    req_id: RequestId,
    auth: AuthorityGeneration,
    actor_id: unleash_domain::ActorId,
    principal_id: String,
    cmd_clone: CommandEnvelope,
    wire_digest: Sha256Digest,
    new_draft_id: String,
    owner_project: ProjectId,
    entry_id: String,
    src_run: Option<RunId>,
    disc_id: Option<String>,
    learned_bytes: Vec<u8>,
    supported_modes: Vec<String>,
}

async fn execute_learn_automation(
    store: &Arc<UnleashStore>,
    allowed: Option<HashSet<ProjectId>>,
    p: LearnExecParams,
) -> Result<AutomationDraftCommit, IpcError> {
    let cid = p.cid;
    let store_ref = Arc::clone(store);
    tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
        let now_ms = TimestampMs::new(chrono::Utc::now().timestamp_millis());
        store_ref.read_snapshot(|conn, _| {
            check_write_preconditions_tx(conn, p.auth, Some(p.owner_project), None, None, cid)?;
            ensure_project_exists_conn(conn, p.owner_project)?;
            verify_optional_draft_fks_conn(
                conn,
                &DraftFksCheck {
                    draft_id: &p.new_draft_id,
                    target_project: p.owner_project,
                    allowed: allowed.as_ref(),
                    src_av: None,
                    src_run: p.src_run,
                    disc_id: p.disc_id.as_deref(),
                    source_report_id: None,
                    incident_evidence_ids: &[],
                    expected_auth: p.auth,
                    now_ms,
                    cmd_id: cid,
                },
            )
        })?;
        let guard = stage_cas_bytes_safe(
            &store_ref,
            &p.learned_bytes,
            "application/json",
            "automation_draft",
            &p.new_draft_id,
            "content_hash",
        )?;
        let content_hash = guard.hash;
        let actor_for_wire = p.actor_id.clone();
        let owner_project = p.owner_project;
        let req = LearnAutomationRequest {
            command_id: cid,
            request_id: p.req_id,
            authority_generation: p.auth,
            actor_id: p.actor_id,
            draft_id: p.new_draft_id,
            project_id: owner_project,
            entry_id: p.entry_id,
            source_run_id: p.src_run,
            discovery_receipt_id: p.disc_id,
            design_invocation_id: None,
            content_hash,
            supported_modes: p.supported_modes,
            created_by_principal_id: p.principal_id,
        };
        match store_ref.learn_automation(req) {
            Ok(commit) => {
                if !commit.replayed {
                    persist_wire_record_blocking(
                        &store_ref,
                        &actor_for_wire,
                        &p.cmd_clone,
                        p.wire_digest,
                        Some(owner_project),
                    )?;
                }
                finalize_cas_guards_on_success(&store_ref, vec![guard]);
                Ok(commit)
            }
            Err(err) => {
                rollback_cas_guards(&store_ref, vec![guard]);
                Err(err)
            }
        }
    })
    .await
    .map_err(|_| internal_ipc_error("LearnAutomation interrompu", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
}

async fn cmd_repair_automation(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let auth = check_authority(&state.store, cmd).await?;
    let payload: RepairAutomationPayload =
        decode_command_payload(cmd, "Payload RepairAutomation invalide")?;
    if cmd.aggregate_id.is_nil() {
        return Err(invalid_cmd_err(cid, "aggregate_id nul interdit"));
    }
    let src_av_id = payload
        .source_automation_version_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid_cmd_err(cid, "source_automation_version_id requis"))?
        .to_owned();
    validate_bounded_text(
        &src_av_id,
        "source_automation_version_id",
        MAX_TEXT_REF_BYTES,
        false,
        cid,
    )?;
    if let Some(ref rep_id) = payload.source_report_id {
        validate_bounded_text(rep_id, "source_report_id", MAX_TEXT_REF_BYTES, false, cid)?;
    }
    if let Some(ref man) = payload.mandate_ref {
        validate_bounded_text(man, "mandate_ref", MAX_TEXT_REF_BYTES, false, cid)?;
    }
    if let Some(ref sc) = payload.scope {
        validate_bounded_text(sc, "scope", MAX_TEXT_REF_BYTES, false, cid)?;
    }
    if let Some(ref r) = payload.reason {
        validate_bounded_text(r, "reason", MAX_REASON_BYTES, false, cid)?;
    }
    if payload.incident_evidence_ids.len() > MAX_EVIDENCE_IDS_COUNT {
        return Err(invalid_cmd_err(
            cid,
            "Nombre de preuves d'incident dépasse la borne",
        ));
    }

    let new_draft_id = cmd.aggregate_id.to_string();
    let (wire_digest, _) = wire_digest_and_hex(cmd)?;
    let expected_ref = format!("automation-draft:{new_draft_id}");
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

    let (src_ver, project_id, supported_modes) =
        load_repair_source_version(&state.store, session, cmd, &src_av_id).await?;
    let repair_bytes = build_repair_doc_bytes(&src_ver.entry_id, &src_av_id, &payload, cid)?;
    validate_bounded_draft_bytes(&repair_bytes, cid)?;

    ensure_principal_registered(&state.store, session)
        .await
        .map_err(|e| e.with_command_id(cid))?;

    let commit = execute_repair_automation(
        &state.store,
        session.allowed_projects.clone(),
        RepairExecParams {
            cid,
            req_id: cmd.request_id,
            auth,
            actor_id: session.actor_id.clone(),
            principal_id: session.actor_ref.clone(),
            cmd_clone: cmd.clone(),
            wire_digest,
            new_draft_id,
            project_id,
            entry_id: src_ver.entry_id,
            src_av_id,
            src_run: payload.source_run_id,
            source_report_id: payload.source_report_id,
            incident_evidence_ids: payload.incident_evidence_ids,
            repair_bytes,
            supported_modes,
        },
    )
    .await?;
    publish_command_events(state, &commit.receipt, 1, !commit.replayed, false).await;
    Ok(commit.receipt)
}

async fn load_repair_source_version(
    store: &Arc<UnleashStore>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    src_av_id: &str,
) -> Result<(AutomationVersionRecord, ProjectId, Vec<String>), IpcError> {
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
    let store_ref = Arc::clone(store);
    let src_key = src_av_id.to_owned();
    let allowed = session.allowed_projects.clone();
    let src_ver = tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
        verify_automation_version_visible(&store_ref, &src_key, None, allowed.as_ref())?;
        Ok(store_ref.get_automation_version(&src_key)?.value)
    })
    .await
    .map_err(|_| {
        internal_ipc_error(
            "Lecture version source RepairAutomation interrompue",
            Some(cid),
        )
    })?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

    let owner_opt =
        owner_project_of_version(&src_ver).map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
    let project_id = ensure_command_scope(session, cmd, owner_opt)?;
    let supported_modes = if src_ver.modes.is_empty() {
        vec!["replay".to_owned()]
    } else {
        src_ver
            .modes
            .iter()
            .map(|m| m.automation_mode.as_str().to_owned())
            .collect()
    };
    Ok((src_ver, project_id, supported_modes))
}

fn build_repair_doc_bytes(
    entry_id: &str,
    src_av_id: &str,
    payload: &RepairAutomationPayload,
    cid: CommandId,
) -> Result<Vec<u8>, IpcError> {
    let evidence_strs: Vec<String> = payload
        .incident_evidence_ids
        .iter()
        .map(ToString::to_string)
        .collect();
    let repair_doc = json!({
        "schema_version": "unleash.automation-repair.v1",
        "entry_id": entry_id,
        "source_automation_version_id": src_av_id,
        "source_report_id": payload.source_report_id,
        "source_run_id": payload.source_run_id,
        "incident_evidence_ids": evidence_strs,
        "mandate_ref": payload.mandate_ref,
        "scope": payload.scope,
        "budget_micros": payload.budget_micros,
        "reason": payload.reason,
    });
    canonicalize_to_vec(&repair_doc)
        .map_err(|_| internal_ipc_error("Canonisation brouillon repair impossible", Some(cid)))
}

struct RepairExecParams {
    cid: CommandId,
    req_id: RequestId,
    auth: AuthorityGeneration,
    actor_id: unleash_domain::ActorId,
    principal_id: String,
    cmd_clone: CommandEnvelope,
    wire_digest: Sha256Digest,
    new_draft_id: String,
    project_id: ProjectId,
    entry_id: String,
    src_av_id: String,
    src_run: Option<RunId>,
    source_report_id: Option<String>,
    incident_evidence_ids: Vec<EvidenceId>,
    repair_bytes: Vec<u8>,
    supported_modes: Vec<String>,
}

async fn execute_repair_automation(
    store: &Arc<UnleashStore>,
    allowed: Option<HashSet<ProjectId>>,
    p: RepairExecParams,
) -> Result<AutomationDraftCommit, IpcError> {
    let cid = p.cid;
    let store_ref = Arc::clone(store);
    tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
        let now_ms = TimestampMs::new(chrono::Utc::now().timestamp_millis());
        store_ref.read_snapshot(|conn, _| {
            check_write_preconditions_tx(conn, p.auth, Some(p.project_id), None, None, cid)?;
            ensure_project_exists_conn(conn, p.project_id)?;
            verify_optional_draft_fks_conn(
                conn,
                &DraftFksCheck {
                    draft_id: &p.new_draft_id,
                    target_project: p.project_id,
                    allowed: allowed.as_ref(),
                    src_av: Some(&p.src_av_id),
                    src_run: p.src_run,
                    disc_id: None,
                    source_report_id: p.source_report_id.as_deref(),
                    incident_evidence_ids: &p.incident_evidence_ids,
                    expected_auth: p.auth,
                    now_ms,
                    cmd_id: cid,
                },
            )
        })?;
        let guard = stage_cas_bytes_safe(
            &store_ref,
            &p.repair_bytes,
            "application/json",
            "automation_draft",
            &p.new_draft_id,
            "content_hash",
        )?;
        let content_hash = guard.hash;
        let actor_for_wire = p.actor_id.clone();
        let project_id = p.project_id;
        let req = RepairAutomationRequest {
            command_id: cid,
            request_id: p.req_id,
            authority_generation: p.auth,
            actor_id: p.actor_id,
            draft_id: p.new_draft_id,
            project_id,
            entry_id: p.entry_id,
            source_automation_version_id: p.src_av_id,
            source_run_id: p.src_run,
            design_invocation_id: None,
            content_hash,
            supported_modes: p.supported_modes,
            created_by_principal_id: p.principal_id,
        };
        match store_ref.repair_automation(req) {
            Ok(commit) => {
                if !commit.replayed {
                    persist_wire_record_blocking(
                        &store_ref,
                        &actor_for_wire,
                        &p.cmd_clone,
                        p.wire_digest,
                        Some(project_id),
                    )?;
                }
                finalize_cas_guards_on_success(&store_ref, vec![guard]);
                Ok(commit)
            }
            Err(err) => {
                rollback_cas_guards(&store_ref, vec![guard]);
                Err(err)
            }
        }
    })
    .await
    .map_err(|_| internal_ipc_error("RepairAutomation interrompu", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
}

fn normalize_supported_modes(
    modes: &[AutomationMode],
    cmd_id: CommandId,
) -> Result<Vec<String>, IpcError> {
    if modes.is_empty() {
        return Ok(vec!["replay".to_owned()]);
    }
    let mut out = Vec::with_capacity(modes.len());
    for mode in modes {
        let s = match mode {
            AutomationMode::Replay => "replay".to_owned(),
            AutomationMode::Supervised => "supervised".to_owned(),
            _ => {
                return Err(reason_cmd_err(
                    cmd_id,
                    ReasonCode::AutomationModePolicyMismatch,
                    "Mode d'automatisation non supporté",
                ));
            }
        };
        if !out.contains(&s) {
            out.push(s);
        }
    }
    Ok(out)
}

#[test]
fn t_f019_m16_empty_sample_is_not_a_synthetic_row() {
    let sample = LoadedEvalDataSample {
        schema: None,
        bytes: b"id,name\n".to_vec(),
        profile: CsvParseProfile::default(),
    };
    let (items, ok) = extract_v1_2_sample_items(Some(&sample), &mut vec![]);
    assert!(items.is_empty());
    assert!(ok);
    for expected in [0, 1] {
        let def = super::workflows::m16_definition(
            &super::workflows::m16_batch_body(),
            &json!({"op":"eq","path":"/results/rows/outputs/item_count","value":expected}),
        );
        let mut steps = Vec::new();
        let qualified =
            execute_v1_2_replay_dry_run(&def, &items, true, &mut vec![], &mut 0, &mut steps);
        assert!(steps.is_empty());
        assert_eq!(qualified, expected == 0);
    }
}

#[test]
fn t_f019_m16_render_is_not_qualified_without_a_producer() {
    let def = super::workflows::m16_definition(
        &json!({"id":"probe","kind":"action","operation":{"id":"demo.data.render","version":1},"contract_profile":{"id":"demo.contract.render","version":1},"scope_key":"selected.exports","inputs":{},"timeout_seconds":5,"max_attempts":1,"retry_policy":"never"}),
        &json!({"op":"eq","path":"/results/probe/status","value":"succeeded"}),
    );
    let mut checks = vec![];
    assert!(
        !execute_v1_2_replay_dry_run(&def, &[], false, &mut checks, &mut 0, &mut vec![]),
        "{checks:?}"
    );
    assert_eq!(
        checks.first().unwrap().get("reason_code").unwrap(),
        "CONTRACT_REJECTED"
    );
}

#[test]
fn t_f019_m16_followup_sample_uses_business_id() {
    let sample = LoadedEvalDataSample {
        bytes: b"id,qty\ninvoice-a,2\n".to_vec(),
        profile: CsvParseProfile::default(),
        schema: Some(CsvSchema {
            columns: vec![],
            row_id_column: Some("id".into()),
        }),
    };
    let (items, ok) = extract_v1_2_sample_items(Some(&sample), &mut vec![]);
    assert!(ok);
    assert_eq!(items.first().unwrap().get("row_id").unwrap(), "invoice-a");
}

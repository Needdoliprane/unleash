// SPDX-License-Identifier: Apache-2.0

use super::super::{
    DaemonRuntimeState, decode_query_payload, internal_ipc_error, invalid_projection,
    query_projection_response,
};
use crate::auth::AuthenticatedSession;
use crate::error::store_error_to_ipc_error;
use std::collections::HashSet;
use std::sync::Arc;
use unleash_domain::DraftId;
use unleash_domain::ProjectId;
use unleash_protocol::IpcError;
use unleash_protocol::QueryEnvelope;
use unleash_protocol::QueryResponse;
use unleash_protocol::dto::EvaluationReportProjection;
use unleash_protocol::dto::GetBindingQuery;
use unleash_protocol::dto::GetEvaluationReportQuery;
use unleash_protocol::dto::GetRoleDraftQuery;
use unleash_protocol::dto::GetRoleVersionQuery;
use unleash_protocol::dto::GetSkillDraftQuery;
use unleash_protocol::dto::GetSkillVersionQuery;
use unleash_protocol::dto::GetVersionDiffQuery;
use unleash_protocol::dto::ListVersionUsagesQuery;
use unleash_protocol::dto::ListVersionUsagesResponse;
use unleash_protocol::dto::RegistrySearchResponse;
use unleash_protocol::dto::RoleBindingProjection;
use unleash_protocol::dto::SearchRolesQuery;
use unleash_protocol::dto::SearchSkillsQuery;
use unleash_protocol::dto::VersionArtifactKind;
use unleash_protocol::dto::VersionDiffEntry;
use unleash_protocol::dto::VersionDiffResponse;
use unleash_store::StoreError;
use unleash_store::UnleashStore;
use unleash_store::registry_studio::StudioEntryKind;
use uuid::Uuid;

use super::primitives::{
    ensure_query_project_scope, paginate_slice, parse_pagination, read_snapshot_projection,
};
use super::reports_exports::enforce_run_project_scope_sql;
use super::studio_helpers::{
    collect_studio_search_items_sql, compute_automation_version_diff_conn,
    compute_workflow_version_diff_conn, enforce_eval_subject_scope_conn,
    enforce_registry_read_scope, list_automation_version_usages_sql,
    list_registry_version_usages_sql, list_workflow_version_usages_sql, map_draft_detail_to_wire,
    map_version_to_wire, resolve_registry_version_string_conn, resolve_version_by_ref_conn,
};

// ============================================================================
// Queries Rôles & Skills (Search*, Get*Draft, Get*Version, GetEvaluationReport, Diff, Usages)
// ============================================================================

pub(super) async fn query_search_studio(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
    kind: StudioEntryKind,
) -> Result<QueryResponse, IpcError> {
    let (term, scope_kind, status_filter, page_size, opaque_cursor) =
        if kind == StudioEntryKind::Role {
            let q: SearchRolesQuery = decode_query_payload(query)?;
            (
                q.query,
                q.scope_kind,
                q.status,
                q.page_size,
                q.opaque_cursor,
            )
        } else {
            let q: SearchSkillsQuery = decode_query_payload(query)?;
            (
                q.query,
                q.scope_kind,
                q.status,
                q.page_size,
                q.opaque_cursor,
            )
        };
    ensure_query_project_scope(session, query.project_id)?;
    let (limit, offset) = parse_pagination(page_size, opaque_cursor.as_deref())?;
    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store = Arc::clone(&state.store);

    let snapshot = tokio::task::spawn_blocking(move || {
        read_snapshot_projection(&store, move |conn| {
            let mut items = collect_studio_search_items_sql(
                conn,
                kind,
                term.as_deref(),
                scope_kind,
                status_filter.as_deref(),
                explicit_project,
                allowed.as_ref(),
            )?;
            items.sort_by(|a, b| {
                a.id.cmp(&b.id)
                    .then_with(|| a.namespace.cmp(&b.namespace))
                    .then_with(|| b.version.cmp(&a.version))
            });
            let (page, next_cursor) = paginate_slice(items, limit, offset);
            Ok(RegistrySearchResponse {
                items: page,
                next_cursor,
            })
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Recherche de registre interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}

pub(super) async fn query_get_studio_draft(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
    kind: StudioEntryKind,
) -> Result<QueryResponse, IpcError> {
    let draft_id_raw = if kind == StudioEntryKind::Role {
        let q: GetRoleDraftQuery = decode_query_payload(query)?;
        q.draft_id
    } else {
        let q: GetSkillDraftQuery = decode_query_payload(query)?;
        q.draft_id
    };
    let draft_id: DraftId = draft_id_raw.parse().map_err(|_| invalid_projection())?;
    ensure_query_project_scope(session, query.project_id)?;
    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store = Arc::clone(&state.store);

    let snapshot = tokio::task::spawn_blocking(move || {
        let detail = if kind == StudioEntryKind::Role {
            store.get_role_draft(draft_id)?
        } else {
            store.get_skill_draft(draft_id)?
        };
        store.read_snapshot(|conn, _| {
            enforce_registry_read_scope(
                conn,
                detail.value.draft.scope_kind,
                &detail.value.draft.scope_owner_key,
                explicit_project,
                allowed.as_ref(),
            )
        })?;
        Ok::<_, StoreError>(unleash_store::SnapshotProjection {
            value: map_draft_detail_to_wire(&detail.value),
            cursor: detail.cursor,
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture du brouillon interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}

pub(super) async fn query_get_studio_version(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
    kind: StudioEntryKind,
) -> Result<QueryResponse, IpcError> {
    let (reg_ver_id, logical_id, ver_num) = if kind == StudioEntryKind::Role {
        let q: GetRoleVersionQuery = decode_query_payload(query)?;
        (q.registry_version_id, q.role_id, q.version)
    } else {
        let q: GetSkillVersionQuery = decode_query_payload(query)?;
        (q.registry_version_id, q.skill_id, q.version)
    };
    if reg_ver_id.is_none()
        && (logical_id.as_deref().is_none_or(str::is_empty) || ver_num.is_none())
    {
        return Err(invalid_projection());
    }
    ensure_query_project_scope(session, query.project_id)?;
    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store = Arc::clone(&state.store);

    let snapshot = tokio::task::spawn_blocking(move || {
        let resolved_id = store.read_snapshot(|conn, _| {
            resolve_registry_version_string_conn(
                conn,
                kind,
                reg_ver_id,
                logical_id.as_deref(),
                ver_num.map(u64::from),
                explicit_project,
            )
        })?;
        let (version, model_policy, cursor) = if kind == StudioEntryKind::Role {
            let snapshot = store.get_role_version_model_policy(resolved_id)?;
            (snapshot.value.0, snapshot.value.1, snapshot.cursor)
        } else {
            let snapshot = store.get_skill_version_metadata(resolved_id)?;
            (snapshot.value, None, snapshot.cursor)
        };
        store.read_snapshot(|conn, _| {
            enforce_registry_read_scope(
                conn,
                version.scope_kind,
                &version.scope_owner_key,
                explicit_project,
                allowed.as_ref(),
            )
        })?;
        Ok::<_, StoreError>(unleash_store::SnapshotProjection {
            value: map_version_to_wire(&version, model_policy),
            cursor,
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture de version de registre interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}

pub(super) async fn query_get_evaluation_report(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: GetEvaluationReportQuery = decode_query_payload(query)?;
    let eval_uuid =
        Uuid::parse_str(input.evaluation_report_id.trim()).map_err(|_| invalid_projection())?;
    ensure_query_project_scope(session, query.project_id)?;
    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store = Arc::clone(&state.store);

    let snapshot = tokio::task::spawn_blocking(move || {
        let detail = store.get_evaluation_report(eval_uuid)?;
        store.read_snapshot(|conn, _| {
            enforce_eval_subject_scope_conn(
                conn,
                &detail.value.subject_kind,
                &detail.value.subject_id,
                explicit_project,
                allowed.as_ref(),
            )
        })?;
        let proj = EvaluationReportProjection {
            evaluation_report_id: detail.value.evaluation_report_id.to_string(),
            subject_kind: detail.value.subject_kind,
            subject_id: detail.value.subject_id,
            required_checks: detail.value.required_checks.join(", "),
            judge_policy: detail.value.judge_policy,
            result: detail.value.result,
            content_hash: detail.value.content_hash,
            created_at_ms: detail.value.created_at_ms.as_i64(),
        };
        Ok::<_, StoreError>(unleash_store::SnapshotProjection {
            value: proj,
            cursor: detail.cursor,
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture du rapport d'évaluation interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}

pub(super) async fn query_get_binding(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: GetBindingQuery = decode_query_payload(query)?;
    if input.slot_id.trim().is_empty() {
        return Err(invalid_projection());
    }
    ensure_query_project_scope(session, query.project_id)?;
    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store = Arc::clone(&state.store);

    let snapshot = tokio::task::spawn_blocking(move || {
        store.read_snapshot(|conn, _| {
            enforce_run_project_scope_sql(
                conn,
                input.run_id,
                explicit_project,
                allowed.as_ref(),
                true,
            )
        })?;
        let binding = store.get_binding(input.run_id, &input.slot_id)?;
        let proj = RoleBindingProjection {
            run_id: binding.value.run_id,
            slot_id: binding.value.slot_id,
            bound_versions_hash: binding.value.bound_versions_hash.as_prefixed_str(),
            bound_event_id: binding.value.bound_event_id.clone(),
            state: binding.value.state,
        };
        Ok::<_, StoreError>(unleash_store::SnapshotProjection {
            value: proj,
            cursor: binding.cursor,
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture du binding de rôle interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}

pub(super) async fn query_get_version_diff(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: GetVersionDiffQuery = decode_query_payload(query)?;
    if input.left_ref.trim().is_empty()
        || input.right_ref.trim().is_empty()
        || input.left_ref.trim().ends_with("latest")
        || input.right_ref.trim().ends_with("latest")
    {
        return Err(invalid_projection());
    }
    ensure_query_project_scope(session, query.project_id)?;
    let (limit, offset) = parse_pagination(input.page_size, input.opaque_cursor.as_deref())?;
    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store = Arc::clone(&state.store);

    let snapshot = tokio::task::spawn_blocking(move || {
        let (all_entries, missing_sections) = match input.kind {
            VersionArtifactKind::Role | VersionArtifactKind::Skill => {
                let kind = if input.kind == VersionArtifactKind::Role {
                    StudioEntryKind::Role
                } else {
                    StudioEntryKind::Skill
                };
                (
                    compute_registry_version_diff(
                        &store,
                        kind,
                        &input.left_ref,
                        &input.right_ref,
                        explicit_project,
                        allowed.as_ref(),
                    )?,
                    Vec::new(),
                )
            }
            VersionArtifactKind::Workflow => store.read_snapshot(|conn, _| {
                compute_workflow_version_diff_conn(
                    conn,
                    &input.left_ref,
                    &input.right_ref,
                    explicit_project,
                    allowed.as_ref(),
                )
            })?,
            VersionArtifactKind::Automation => store.read_snapshot(|conn, _| {
                compute_automation_version_diff_conn(
                    conn,
                    &input.left_ref,
                    &input.right_ref,
                    explicit_project,
                    allowed.as_ref(),
                )
            })?,
            _ => {
                return Err(StoreError::InvalidArgument {
                    reason: None,
                    message: String::from("nature d'artefact inconnue"),
                });
            }
        };

        let (entries, next_cursor) = paginate_slice(all_entries, limit, offset);
        let lines = entries
            .iter()
            .map(|e| {
                format!(
                    "{} {}: {} -> {}",
                    e.change_kind,
                    e.path,
                    e.before.as_deref().unwrap_or("<none>"),
                    e.after.as_deref().unwrap_or("<none>")
                )
            })
            .collect();
        let truncated = next_cursor.is_some();
        let cursor = store.latest_event_cursor()?;
        Ok::<_, StoreError>(unleash_store::SnapshotProjection {
            value: VersionDiffResponse {
                kind: input.kind,
                left_ref: input.left_ref,
                right_ref: input.right_ref,
                entries,
                lines,
                missing_sections,
                truncated,
                next_cursor,
            },
            cursor,
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Comparaison de versions interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}

fn compute_registry_version_diff(
    store: &UnleashStore,
    kind: StudioEntryKind,
    left_ref: &str,
    right_ref: &str,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Vec<VersionDiffEntry>, StoreError> {
    let (left_id, right_id) = store.read_snapshot(|conn, _| {
        let l_rec = resolve_version_by_ref_conn(conn, Some(kind), left_ref)?;
        let r_rec = resolve_version_by_ref_conn(conn, Some(kind), right_ref)?;
        enforce_registry_read_scope(
            conn,
            l_rec.scope_kind,
            &l_rec.scope_owner_key,
            explicit_project,
            allowed,
        )?;
        enforce_registry_read_scope(
            conn,
            r_rec.scope_kind,
            &r_rec.scope_owner_key,
            explicit_project,
            allowed,
        )?;
        Ok((l_rec.registry_version_id, r_rec.registry_version_id))
    })?;
    let diff = store.get_version_diff(left_id, right_id)?;
    Ok(diff
        .value
        .component_diffs
        .into_iter()
        .filter(|c| !c.equal)
        .map(|c| VersionDiffEntry {
            path: c.component,
            change_kind: String::from("modified"),
            before: Some(c.left_digest.as_prefixed_str()),
            after: Some(c.right_digest.as_prefixed_str()),
        })
        .chain(
            diff.value
                .added_permissions
                .into_iter()
                .map(|p| VersionDiffEntry {
                    path: format!("permissions.{p}"),
                    change_kind: String::from("added"),
                    before: None,
                    after: Some(p),
                }),
        )
        .chain(
            diff.value
                .removed_permissions
                .into_iter()
                .map(|p| VersionDiffEntry {
                    path: format!("permissions.{p}"),
                    change_kind: String::from("removed"),
                    before: Some(p),
                    after: None,
                }),
        )
        .chain(
            diff.value
                .added_dependencies
                .into_iter()
                .map(|d| VersionDiffEntry {
                    path: format!("dependencies.{d}"),
                    change_kind: String::from("added"),
                    before: None,
                    after: Some(d),
                }),
        )
        .chain(
            diff.value
                .removed_dependencies
                .into_iter()
                .map(|d| VersionDiffEntry {
                    path: format!("dependencies.{d}"),
                    change_kind: String::from("removed"),
                    before: Some(d),
                    after: None,
                }),
        )
        .collect())
}

pub(super) async fn query_list_version_usages(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: ListVersionUsagesQuery = decode_query_payload(query)?;
    if input.version_id.trim().is_empty() {
        return Err(invalid_projection());
    }
    ensure_query_project_scope(session, query.project_id)?;
    let (limit, offset) = parse_pagination(input.page_size, input.opaque_cursor.as_deref())?;
    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store = Arc::clone(&state.store);

    let snapshot = tokio::task::spawn_blocking(move || {
        read_snapshot_projection(&store, move |conn| {
            let mut raw_items = match input.kind {
                VersionArtifactKind::Role | VersionArtifactKind::Skill => {
                    let kind = if input.kind == VersionArtifactKind::Role {
                        StudioEntryKind::Role
                    } else {
                        StudioEntryKind::Skill
                    };
                    let rec = resolve_version_by_ref_conn(conn, Some(kind), &input.version_id)?;
                    enforce_registry_read_scope(
                        conn,
                        rec.scope_kind,
                        &rec.scope_owner_key,
                        explicit_project,
                        allowed.as_ref(),
                    )?;
                    list_registry_version_usages_sql(conn, &rec)?
                }
                VersionArtifactKind::Workflow => list_workflow_version_usages_sql(
                    conn,
                    &input.version_id,
                    explicit_project,
                    allowed.as_ref(),
                )?,
                VersionArtifactKind::Automation => list_automation_version_usages_sql(
                    conn,
                    &input.version_id,
                    explicit_project,
                    allowed.as_ref(),
                )?,
                _ => {
                    return Err(StoreError::InvalidArgument {
                        reason: None,
                        message: String::from("nature d'artefact inconnue"),
                    });
                }
            };
            raw_items.retain(|item| {
                let p_ok = item
                    .project_id
                    .is_none_or(|p| allowed.as_ref().is_none_or(|set| set.contains(&p)));
                let e_ok = explicit_project.is_none_or(|ep| item.project_id == Some(ep));
                p_ok && e_ok
            });
            let (items, next_cursor) = paginate_slice(raw_items, limit, offset);
            Ok(ListVersionUsagesResponse { items, next_cursor })
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture des usages de version interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}

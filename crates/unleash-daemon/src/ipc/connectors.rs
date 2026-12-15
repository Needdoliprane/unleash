// SPDX-License-Identifier: Apache-2.0
//! Handlers IPC pour les connecteurs documentaires F013 (16 opérations : 7 requêtes, 9 commandes).
//!
//! ## Garanties sécurité
//! - Aucun jeton d'accès, `refresh_token`, `client_secret` ou `code_verifier` n'est jamais exposé ni
//!   persisté : seule une référence opaque active liée au compte cible dans `secret_references` est admise.
//! - Le flux OAuth PKCE génère un `code_verifier` CSPRNG dans `Zeroizing`, calcule `S256` et efface
//!   le vérificateur sans jamais le stocker ni le journaliser.
//! - Toute ressource `missing_or_hidden`, `revoked`, `unverified`, hors périmètre projet ou portée
//!   par un compte inactif est masquée (`NotFoundOrHidden`) sans oracle d'existence.
//! - `ConnectAccount`, `DisconnectAccount` et `ConfigureWatch` exécutent tous leurs contrôles et
//!   mutations en une unique transaction writer atomique (`events` + `outbox` + `command_receipts` en dernier).

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use tokio::sync::{Notify, watch};
use unleash_connectors::{
    DEFAULT_AUTH_SESSION_TTL_MS, LoopbackCallbackListener, LoopbackHost, SystemConnectorClock,
    build_authorization_url, generate_pkce_session_with_ttl,
};
use unleash_domain::{
    ActorId, ClockPort, IdGeneratorPort, ProjectId, ReceiptId, Revision, SecretRef, Sha256Digest,
    StreamId, TimestampMs,
};
use unleash_protocol::dto::RevocationScope;
use unleash_protocol::dto::connectors::{
    AccountConnectionProjection, AccountConnectionState, AssignDocumentScopePayload,
    AssignResourcePayload, BrowseResourcesQuery as WireBrowseResourcesQuery,
    BrowseResourcesResponse, CancelAccountConnectionPayload, CaptureConsistency,
    ConfigureWatchPayload, ConnectAccountPayload, ConnectorAccessMode, ConnectorAccountProjection,
    ConnectorAccountState, ConnectorClientProfile, ConnectorOwnerType, ConnectorProviderKind,
    ConnectorResourceProjection, ConnectorResourceSnapshotProjection, ConnectorWatchState,
    DisconnectAccountPayload, GetAccountConnectionQuery, GetConnectorAccountQuery,
    GetResourceQuery, ListConnectorAccountsQuery as WireListAccountsQuery,
    ListConnectorAccountsResponse, PreviewResourceQuery as WirePreviewResourceQuery,
    PreviewResourceResponse, RefreshResourcePayload, RemoveAssignmentPayload, ResourceAccessState,
    RevisionPolicy, SearchResourcesQuery as WireSearchResourcesQuery, SearchResourcesResponse,
    TestConnectorAccountPayload,
};
use unleash_protocol::{
    CommandEnvelope, CommandReceipt, ErrorCode, IpcError, QueryEnvelope, QueryResponse, ReasonCode,
    ReceiptState, RetryClass,
};
use unleash_store::connectors::{
    AssignDocumentScopeRequest, AssignResourceRequest, AttributedAccountVerification,
    CancelAccountConnectionRequest, ConnectorAccessMode as StoreAccessMode,
    ConnectorAccountRecord as StoreAccountRecord, ConnectorAccountState as StoreAccountState,
    ConnectorAccountTestOutcome, ConnectorClientProfile as StoreClientProfile,
    ConnectorCommandContext, ConnectorConnectionRecord, ConnectorConnectionState,
    ConnectorOwnerType as StoreOwnerType, ConnectorProviderKind as StoreProviderKind,
    ConnectorResourceAccessState, ConnectorResourceRecord, ConnectorResourceSnapshotRecord,
    ConnectorRevisionPolicy as StoreRevisionPolicy, ConnectorWatchState as StoreWatchState,
    ListConnectorAccountsQuery as StoreListAccountsQuery, MAX_CONNECTOR_PAGE_SIZE,
    MAX_WATCH_POLL_INTERVAL_S, MIN_WATCH_POLL_INTERVAL_S, PrincipalSubjectType,
    ProviderPrincipalBinding, RefreshResourceRequest, RemoveAssignmentRequest,
    TestConnectorAccountAttributedRequest,
};
use unleash_store::{StoreError, WriteCriticality};
use uuid::Uuid;

use crate::auth::AuthenticatedSession;
use crate::connector_runtime::{
    AccountVerificationVerdict, PkceCallbackTaskParams, ResolvedSecretRefIdentity,
    VerificationAccountInput, resolve_pkce_oauth_setup, resolve_secret_ref_connection,
    run_pkce_callback_task, runtime_for_state, to_oauth_authorization_config,
};
use crate::error::store_error_to_ipc_error;

use super::skills_reports::{
    DaemonGuardContext, DirectEventParams, check_daemon_guard_conn, check_direct_replay_tx,
    compute_store_request_digest, compute_wire_digest, derive_uuid, deterministic_version_uuid,
    enforce_target_project_visibility, ensure_active_user_principal_tx, ensure_query_project_scope,
    finalize_verified_replay_receipt, has_command_receipt_conn, insert_direct_event_and_outbox_tx,
    insert_direct_receipt_last_tx, invalid_cmd, lookup_verified_command_receipt_meta_conn,
    paginate_slice, parse_pagination, preflight_command_guard, read_committed_receipt_conn,
    read_snapshot_projection, read_verified_cas_bytes_conn,
};
use super::{
    DaemonRuntimeState, DispatchRequest, DispatchResponse, access_denied_projection,
    decode_command_payload, decode_query_payload, internal_ipc_error, invalid_projection,
    publish_committed_events_ordered, query_projection_response,
};

const CONNECTION_TTL_MS: i64 = 600_000;
const DEFAULT_PREVIEW_MAX_BYTES: usize = 65_536;
const MAX_PREVIEW_MAX_BYTES: usize = 512 * 1024;

pub(super) async fn try_dispatch(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    req: DispatchRequest<'_>,
) -> Option<Result<DispatchResponse, IpcError>> {
    match req {
        DispatchRequest::Query(query) => try_dispatch_query(state, session, query)
            .await
            .map(|res| res.map(DispatchResponse::Query)),
        DispatchRequest::Command { cmd, .. } => try_dispatch_command(state, session, cmd)
            .await
            .map(|res| res.map(DispatchResponse::Command)),
    }
}

async fn try_dispatch_query(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Option<Result<QueryResponse, IpcError>> {
    match query.query_type.as_str() {
        "ListConnectorAccounts" => Some(query_list_accounts(state, session, query).await),
        "GetConnectorAccount" => Some(query_get_account(state, session, query).await),
        "GetAccountConnection" => Some(query_get_connection(state, session, query).await),
        "BrowseResources" => Some(query_browse_resources(state, session, query).await),
        "GetResource" => Some(query_get_resource(state, session, query).await),
        "SearchResources" => Some(query_search_resources(state, session, query).await),
        "PreviewResource" => Some(query_preview_resource(state, session, query).await),
        _ => None,
    }
}

async fn try_dispatch_command(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Option<Result<CommandReceipt, IpcError>> {
    match cmd.command_type.as_str() {
        "ConnectAccount" => Some(cmd_connect_account(state, session, cmd).await),
        "CancelAccountConnection" => Some(cmd_cancel_connection(state, session, cmd).await),
        "TestConnectorAccount" => Some(cmd_test_account(state, session, cmd).await),
        "DisconnectAccount" => Some(cmd_disconnect_account(state, session, cmd).await),
        "AssignResource" => Some(cmd_assign_resource(state, session, cmd).await),
        "AssignDocumentScope" => Some(cmd_assign_document_scope(state, session, cmd).await),
        "RemoveAssignment" => Some(cmd_remove_assignment(state, session, cmd).await),
        "RefreshResource" => Some(cmd_refresh_resource(state, session, cmd).await),
        "ConfigureWatch" => Some(cmd_configure_watch(state, session, cmd).await),
        _ => None,
    }
}

// ============================================================================
// Requêtes F013 (7)
// ============================================================================

async fn query_list_accounts(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    if session.allowed_projects.is_some() {
        return Err(access_denied_projection());
    }
    if query.project_id.is_some() {
        return Err(invalid_projection());
    }
    let input: WireListAccountsQuery = decode_query_payload(query)?;
    validate_page_size_query(input.page_size)?;
    let store = Arc::clone(&state.store);
    let page = tokio::task::spawn_blocking(move || {
        let provider_kind = input
            .provider_kind
            .map(wire_to_store_provider)
            .transpose()?;
        let state = input.state.map(wire_to_store_account_state).transpose()?;
        store.list_connector_accounts(StoreListAccountsQuery {
            provider_kind,
            state,
            limit: input.page_size,
            opaque_cursor: input.opaque_cursor,
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture des comptes connecteurs interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    let items = page
        .items
        .iter()
        .map(store_account_to_wire)
        .collect::<Vec<_>>();
    let response = ListConnectorAccountsResponse {
        items,
        next_cursor: page.opaque_next_cursor,
    };
    query_projection_response(
        query.request_id,
        unleash_store::SnapshotProjection {
            value: response,
            cursor: page.watermark,
        },
    )
}

async fn query_get_account(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    if session.allowed_projects.is_some() {
        return Err(access_denied_projection());
    }
    if query.project_id.is_some() {
        return Err(invalid_projection());
    }
    let input: GetConnectorAccountQuery = decode_query_payload(query)?;
    if input.connector_account_id.trim().is_empty() {
        return Err(invalid_projection());
    }
    let store = Arc::clone(&state.store);
    let account_id = input.connector_account_id;
    let snapshot = tokio::task::spawn_blocking(move || {
        read_snapshot_projection(&store, move |conn| {
            let record = read_connector_account_sql(conn, &account_id)?.ok_or_else(|| {
                StoreError::NotFound(String::from("compte connecteur introuvable"))
            })?;
            Ok(store_account_to_wire(&record))
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture du compte connecteur interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}

async fn query_get_connection(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    if session.allowed_projects.is_some() {
        return Err(access_denied_projection());
    }
    if query.project_id.is_some() {
        return Err(invalid_projection());
    }
    let input: GetAccountConnectionQuery = decode_query_payload(query)?;
    if input.connection_id.trim().is_empty() {
        return Err(invalid_projection());
    }
    let store = Arc::clone(&state.store);
    let conn_id = input.connection_id;
    let snapshot = tokio::task::spawn_blocking(move || {
        read_snapshot_projection(&store, move |conn| {
            read_connection_sql(conn, &conn_id)?.ok_or_else(|| {
                StoreError::NotFound(String::from("connexion connecteur introuvable"))
            })
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture de la connexion connecteur interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    let projection = store_connection_to_wire(&snapshot.value);
    query_projection_response(
        query.request_id,
        unleash_store::SnapshotProjection {
            value: projection,
            cursor: snapshot.cursor,
        },
    )
}

async fn query_browse_resources(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: WireBrowseResourcesQuery = decode_query_payload(query)?;
    validate_page_size_query(input.page_size)?;
    ensure_query_project_scope(session, query.project_id)?;
    let (limit, offset) = parse_pagination(input.page_size, input.opaque_cursor.as_deref())?;

    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store = Arc::clone(&state.store);
    let snapshot = tokio::task::spawn_blocking(move || {
        read_snapshot_projection(&store, move |conn| {
            let account_id = match input.connector_account_id {
                Some(id) => {
                    if id.trim().is_empty() {
                        return Err(StoreError::InvalidArgument {
                            reason: None,
                            message: String::from("connector_account_id vide"),
                        });
                    }
                    id
                }
                None => resolve_single_active_account_conn(conn)?,
            };
            let _ = ensure_active_account_sql(conn, &account_id)?;
            let mut stmt = conn.prepare(
                "SELECT r.resource_id, r.connector_account_id, r.provider_kind, r.resource_kind,
                        r.provider_object_id, r.container_id, r.title, r.mime_type, r.parent_refs_json,
                        r.display_url, r.revision_hint, r.capabilities_json, r.access_state,
                        r.permissions_observed_at_ms, r.updated_at_ms
                   FROM connector_resources r
                   JOIN connector_accounts a ON a.connector_account_id = r.connector_account_id
                  WHERE r.connector_account_id = ?1
                    AND a.state = 'active'
                    AND r.access_state = 'accessible'
                    AND (?2 IS NULL OR r.container_id = ?2)
                  ORDER BY r.title ASC, r.resource_id ASC",
            )?;
            let rows = stmt
                .query_map(params![account_id, input.container_id], map_resource_row_sql)?
                .collect::<Result<Vec<_>, _>>()?;

            let mut filtered = Vec::new();
            for row in rows {
                let rec = row?;
                if let Some(ref parent) = input.path
                    && !rec.parent_refs.iter().any(|p| p == parent)
                {
                    continue;
                }
                if (allowed.is_some() || explicit_project.is_some())
                    && !is_resource_assigned_to_projects(
                        conn,
                        &rec,
                        allowed.as_ref(),
                        explicit_project,
                    )?
                {
                    continue;
                }
                let snap = read_latest_snapshot_sql(conn, &rec.resource_id)?;
                filtered.push(store_resource_to_wire(&rec, snap.as_ref()));
            }
            let (items, next_cursor) = paginate_slice(filtered, limit, offset);
            Ok(BrowseResourcesResponse { items, next_cursor })
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Navigation des ressources connecteur interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}

async fn query_search_resources(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: WireSearchResourcesQuery = decode_query_payload(query)?;
    validate_page_size_query(input.page_size)?;
    ensure_query_project_scope(session, query.project_id)?;
    let (limit, offset) = parse_pagination(input.page_size, input.opaque_cursor.as_deref())?;

    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store = Arc::clone(&state.store);
    let snapshot = tokio::task::spawn_blocking(move || {
        read_snapshot_projection(&store, move |conn| {
            if let Some(ref acc_id) = input.connector_account_id {
                if acc_id.trim().is_empty() {
                    return Err(StoreError::InvalidArgument {
                        reason: None,
                        message: String::from("connector_account_id vide"),
                    });
                }
                let _ = ensure_active_account_sql(conn, acc_id)?;
            }
            let needle = input
                .query
                .as_deref()
                .unwrap_or("")
                .trim()
                .to_lowercase();
            let mut stmt = conn.prepare(
                "SELECT r.resource_id, r.connector_account_id, r.provider_kind, r.resource_kind,
                        r.provider_object_id, r.container_id, r.title, r.mime_type, r.parent_refs_json,
                        r.display_url, r.revision_hint, r.capabilities_json, r.access_state,
                        r.permissions_observed_at_ms, r.updated_at_ms
                   FROM connector_resources r
                   JOIN connector_accounts a ON a.connector_account_id = r.connector_account_id
                  WHERE a.state = 'active'
                    AND r.access_state = 'accessible'
                    AND (?1 IS NULL OR r.connector_account_id = ?1)
                    AND (?2 IS NULL OR r.resource_kind = ?2)
                  ORDER BY r.title ASC, r.resource_id ASC",
            )?;
            let rows = stmt
                .query_map(
                    params![input.connector_account_id, input.resource_kind],
                    map_resource_row_sql,
                )?
                .collect::<Result<Vec<_>, _>>()?;

            let mut filtered = Vec::new();
            for row in rows {
                let rec = row?;
                if !needle.is_empty() {
                    let title_match = rec.title.to_lowercase().contains(&needle);
                    let obj_match = rec.provider_object_id.to_lowercase().contains(&needle);
                    let mime_match = rec
                        .mime_type
                        .as_deref()
                        .is_some_and(|m| m.to_lowercase().contains(&needle));
                    if !title_match && !obj_match && !mime_match {
                        continue;
                    }
                }
                if (allowed.is_some() || explicit_project.is_some())
                    && !is_resource_assigned_to_projects(
                        conn,
                        &rec,
                        allowed.as_ref(),
                        explicit_project,
                    )?
                {
                    continue;
                }
                let snap = read_latest_snapshot_sql(conn, &rec.resource_id)?;
                filtered.push(store_resource_to_wire(&rec, snap.as_ref()));
            }
            let (items, next_cursor) = paginate_slice(filtered, limit, offset);
            Ok(SearchResourcesResponse { items, next_cursor })
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Recherche des ressources connecteur interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(query.request_id, snapshot)
}

async fn query_get_resource(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: GetResourceQuery = decode_query_payload(query)?;
    if input.resource_id.trim().is_empty() {
        return Err(invalid_projection());
    }
    ensure_query_project_scope(session, query.project_id)?;

    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store = Arc::clone(&state.store);
    let (projection, watermark) = tokio::task::spawn_blocking(move || {
        store.read_snapshot(|conn, _| {
            ensure_resource_visible_in_scope(
                conn,
                &input.resource_id,
                allowed.as_ref(),
                explicit_project,
            )
        })?;
        let detail = store.get_resource(&input.resource_id)?;
        if let Some(expected_acc) = input.connector_account_id
            && detail.resource.connector_account_id != expected_acc
        {
            return Err(StoreError::NotFound(String::from(
                "ressource connecteur introuvable",
            )));
        }
        let proj = store_resource_to_wire(&detail.resource, detail.latest_snapshot.as_ref());
        Ok((proj, detail.watermark))
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture de la ressource connecteur interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(
        query.request_id,
        unleash_store::SnapshotProjection {
            value: projection,
            cursor: watermark,
        },
    )
}

async fn query_preview_resource(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: WirePreviewResourceQuery = decode_query_payload(query)?;
    if input.resource_id.trim().is_empty() || input.max_bytes == Some(0) {
        return Err(invalid_projection());
    }
    ensure_query_project_scope(session, query.project_id)?;
    let max_bytes = usize::try_from(
        input
            .max_bytes
            .unwrap_or(u32::try_from(DEFAULT_PREVIEW_MAX_BYTES).unwrap_or(65_536)),
    )
    .unwrap_or(DEFAULT_PREVIEW_MAX_BYTES)
    .min(MAX_PREVIEW_MAX_BYTES);

    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store = Arc::clone(&state.store);
    let artifacts_dir = store.config().artifacts_dir.clone();
    let (response, watermark) = tokio::task::spawn_blocking(move || {
        store.read_snapshot(|conn, _| {
            ensure_resource_visible_in_scope(
                conn,
                &input.resource_id,
                allowed.as_ref(),
                explicit_project,
            )
        })?;
        let preview = store.preview_resource(unleash_store::connectors::PreviewResourceQuery {
            resource_id: input.resource_id,
            snapshot_id: input.snapshot_id,
        })?;
        let (preview_text, truncated) = match preview.object_state.as_str() {
            "live" | "quarantined" => {
                let bytes = store.read_snapshot(|conn, _| {
                    read_verified_cas_bytes_conn(
                        conn,
                        &artifacts_dir,
                        preview.snapshot.content_hash,
                    )
                })?;
                let slice_len = bytes.len().min(max_bytes);
                let slice = bytes.get(..slice_len).unwrap_or(&[]);
                (
                    Some(String::from_utf8_lossy(slice).into_owned()),
                    bytes.len() > max_bytes,
                )
            }
            "tombstone" | "deleting" | "prepared" => (None, false),
            other => {
                return Err(StoreError::StorageCorrupt(format!(
                    "object_records.state inconnu : {other}"
                )));
            }
        };
        let resp = PreviewResourceResponse {
            resource_id: preview.resource.resource_id,
            snapshot_id: Some(preview.snapshot.snapshot_id),
            capture_consistency: store_to_wire_consistency(preview.snapshot.capture_consistency),
            media_type: preview.object_media_type,
            render_capabilities: preview.resource.capabilities,
            preview_text,
            truncated,
        };
        Ok((resp, preview.watermark))
    })
    .await
    .map_err(|_| internal_ipc_error("Prévisualisation de ressource interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(
        query.request_id,
        unleash_store::SnapshotProjection {
            value: response,
            cursor: watermark,
        },
    )
}

// ============================================================================
// Commandes F013 (9)
// ============================================================================

async fn cmd_connect_account(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    preflight_command_guard(&state.store, cmd).await?;
    if session.allowed_projects.is_some() {
        return Err(access_denied_projection().with_command_id(cmd.command_id));
    }
    if cmd.aggregate_id.is_nil() {
        return Err(invalid_cmd(
            cmd.command_id,
            "ConnectAccount requiert un aggregate_id valide",
        ));
    }
    let payload: ConnectAccountPayload = decode_command_payload(
        cmd,
        "Charge utile ConnectAccount invalide ou champs inconnus",
    )?;
    if payload.pkce == Some(true) && payload.secret_ref_id.is_some() {
        return Err(invalid_cmd(
            cmd.command_id,
            "ConnectAccount n'accepte pas simultanément pkce=true et secret_ref_id",
        ));
    }
    if payload.auth_mode.as_deref() == Some("secret_ref") && payload.secret_ref_id.is_none() {
        return Err(invalid_cmd(
            cmd.command_id,
            "auth_mode=secret_ref exige secret_ref_id",
        ));
    }

    if payload.secret_ref_id.is_some() {
        if payload.auth_mode.as_deref() == Some("oauth_pkce") {
            return Err(invalid_cmd(
                cmd.command_id,
                "auth_mode=oauth_pkce est incompatible avec secret_ref_id",
            ));
        }
        cmd_connect_account_secret_ref(state, session, cmd, payload).await
    } else {
        cmd_connect_account_pkce(state, session, cmd, payload).await
    }
}

enum SecretRefConnectPrep {
    Replayed(CommandReceipt),
    Proceed {
        store_provider: StoreProviderKind,
        client_profile: StoreClientProfile,
        target_account_id: String,
        secret_ref_id: String,
        opaque_secret_ref: String,
    },
}

enum SecretRefCommitOutcome {
    Replayed(CommandReceipt),
    Connected(CommandReceipt),
    IdentityMismatch {
        stream_id: StreamId,
        last_seq: u64,
        num_events: usize,
    },
}

fn validate_secret_ref_target_sql(
    conn: &Connection,
    cmd: &CommandEnvelope,
    connection_id: &str,
    target_account_id: &str,
    store_provider: StoreProviderKind,
    secret_ref_id: &str,
    require_explicit_account: bool,
) -> Result<
    (
        Option<ConnectorConnectionRecord>,
        Option<StoreAccountRecord>,
    ),
    StoreError,
> {
    let existing_conn = read_connection_sql(conn, connection_id)?;
    if let Some(ref conn_row) = existing_conn {
        if !matches!(
            conn_row.state,
            ConnectorConnectionState::Pending | ConnectorConnectionState::UserActionRequired
        ) {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::TerminalImmutable),
                message: String::from("connexion déjà dans un état terminal"),
            });
        }
        if let Some(ref bound) = conn_row.connector_account_id
            && bound != target_account_id
        {
            return Err(StoreError::CapabilityDenied {
                reason: ReasonCode::AccountIdentityMismatch,
                message: String::from("la connexion cible un autre compte connecteur"),
            });
        }
    }

    let existing_account = read_connector_account_sql(conn, target_account_id)?;
    if require_explicit_account && existing_account.is_none() {
        return Err(StoreError::NotFound(String::from(
            "compte connecteur introuvable",
        )));
    }
    if let Some(ref existing) = existing_account
        && existing.provider_kind != store_provider
    {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::AccountIdentityMismatch,
            message: String::from("fournisseur différent du compte connecteur enregistré"),
        });
    }
    let current_rev = existing_account
        .as_ref()
        .map_or(Revision::INITIAL, |a| a.revision);
    if current_rev != cmd.expected_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: current_rev,
            expected_revision: cmd.expected_revision,
            command_id: Some(cmd.command_id),
        });
    }
    ensure_bound_secret_ref_tx(conn, secret_ref_id, target_account_id)?;
    Ok((existing_conn, existing_account))
}

fn check_secret_ref_replay(
    replay: super::skills_reports::DirectReplayOutcome,
) -> Result<CommandReceipt, StoreError> {
    if replay.db_state == ReceiptState::Rejected {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::AccountIdentityMismatch,
            message: String::from("identité distante divergente du compte connecteur existant"),
        });
    }
    Ok(replay.receipt)
}

fn prepare_secret_ref_connect_conn(
    conn: &Connection,
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    wire_digest: Sha256Digest,
    payload: &ConnectAccountPayload,
) -> Result<SecretRefConnectPrep, StoreError> {
    let store_provider = wire_to_store_provider(payload.provider)?;
    let client_profile = resolve_client_profile(payload)?;
    if client_profile == StoreClientProfile::BringYourOwn
        && payload
            .profile_ref
            .as_deref()
            .is_none_or(|p| p.trim().is_empty())
    {
        return Err(StoreError::InvalidArgument {
            reason: Some(ReasonCode::InvalidRuleParameters),
            message: String::from("client_profile=bring_your_own exige un profile_ref non vide"),
        });
    }
    let daemon = check_daemon_guard_conn(conn, cmd, &[])?;
    if let Some(replay) = check_direct_replay_tx(
        conn,
        actor_id,
        cmd,
        wire_digest,
        daemon.authority_generation,
    )? {
        return Ok(SecretRefConnectPrep::Replayed(check_secret_ref_replay(
            replay,
        )?));
    }
    if matches!(
        store_provider,
        StoreProviderKind::GoogleDrive | StoreProviderKind::MicrosoftGraph
    ) {
        return Err(StoreError::InvalidArgument {
            reason: Some(ReasonCode::InvalidRuleParameters),
            message: String::from(
                "Google Drive et Microsoft Graph exigent le flux OAuth PKCE (pkce=true)",
            ),
        });
    }

    let connection_id = format!("conn-{}", cmd.aggregate_id);
    let secret_ref_id = payload
        .secret_ref_id
        .as_deref()
        .ok_or_else(|| StoreError::InvalidArgument {
            reason: None,
            message: String::from("secret_ref_id absent"),
        })?
        .to_owned();
    let target_account_id = payload
        .account_id
        .clone()
        .unwrap_or_else(|| cmd.aggregate_id.to_string());
    let _ = validate_secret_ref_target_sql(
        conn,
        cmd,
        &connection_id,
        &target_account_id,
        store_provider,
        &secret_ref_id,
        payload.account_id.is_some(),
    )?;
    let opaque_secret_ref: String = conn.query_row(
        "SELECT opaque_secret_ref FROM secret_references WHERE secret_ref_id = ?1",
        [&secret_ref_id],
        |r| r.get(0),
    )?;
    Ok(SecretRefConnectPrep::Proceed {
        store_provider,
        client_profile,
        target_account_id,
        secret_ref_id,
        opaque_secret_ref,
    })
}

struct ConnectionRowUpsert<'a> {
    connection_id: &'a str,
    existing_conn: Option<&'a ConnectorConnectionRecord>,
    target_account_id: &'a str,
    store_provider: StoreProviderKind,
    client_profile: StoreClientProfile,
    profile_ref: Option<&'a str>,
    req_scopes_json: &'a str,
    state_str: &'a str,
    remediation_json: Option<&'a str>,
    failure_reason_code: Option<&'a str>,
    receipt_id: ReceiptId,
    expires_at_ms: i64,
    actor_id: &'a ActorId,
    now: TimestampMs,
}

fn upsert_connection_row_tx(
    tx: &Connection,
    params_in: &ConnectionRowUpsert<'_>,
) -> Result<Revision, StoreError> {
    if let Some(conn_row) = params_in.existing_conn {
        let next_conn_rev = conn_row.revision.next();
        let next_conn_i64 = i64::try_from(next_conn_rev.as_u64()).map_err(|_| {
            StoreError::InvariantViolation(String::from("connection revision overflow"))
        })?;
        tx.execute(
            "UPDATE connector_account_connections
                SET connector_account_id = ?1,
                    provider_kind = ?2,
                    client_profile = ?3,
                    profile_ref = ?4,
                    requested_scopes_json = ?5,
                    state = ?6,
                    remediation_json = ?7,
                    failure_reason_code = ?8,
                    command_receipt_id = ?9,
                    revision = ?10,
                    updated_at_ms = ?11
              WHERE connection_id = ?12",
            params![
                params_in.target_account_id,
                params_in.store_provider.as_str(),
                params_in.client_profile.as_str(),
                params_in.profile_ref,
                params_in.req_scopes_json,
                params_in.state_str,
                params_in.remediation_json,
                params_in.failure_reason_code,
                params_in.receipt_id.to_string(),
                next_conn_i64,
                params_in.now.as_i64(),
                params_in.connection_id,
            ],
        )?;
        Ok(next_conn_rev)
    } else {
        tx.execute(
            "INSERT INTO connector_account_connections(
                connection_id, connector_account_id, provider_kind, client_profile, profile_ref,
                requested_scopes_json, state, consent_url, remediation_json, failure_reason_code,
                command_receipt_id, expires_at_ms, created_by_actor, revision, created_at_ms,
                updated_at_ms
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, ?9, ?10, ?11, ?12, 1, ?13, ?13)",
            params![
                params_in.connection_id,
                params_in.target_account_id,
                params_in.store_provider.as_str(),
                params_in.client_profile.as_str(),
                params_in.profile_ref,
                params_in.req_scopes_json,
                params_in.state_str,
                params_in.remediation_json,
                params_in.failure_reason_code,
                params_in.receipt_id.to_string(),
                params_in.expires_at_ms,
                params_in.actor_id.as_str(),
                params_in.now.as_i64(),
            ],
        )?;
        Ok(Revision::new(1))
    }
}

struct SecretRefMismatchContext<'a> {
    daemon: &'a DaemonGuardContext,
    consumer_ver: &'a str,
    retention_days: u32,
    id_gen: &'a dyn IdGeneratorPort,
    actor_ref: &'a str,
    actor_id: &'a ActorId,
    cmd: &'a CommandEnvelope,
    wire_digest: Sha256Digest,
    connection_id: &'a str,
    existing_conn: Option<&'a ConnectorConnectionRecord>,
    existing_account: &'a StoreAccountRecord,
    store_provider: StoreProviderKind,
    client_profile: StoreClientProfile,
    profile_ref: Option<&'a str>,
    req_scopes_json: &'a str,
    expires_at_ms: i64,
    observed_binding: &'a ProviderPrincipalBinding,
}

#[expect(
    clippy::too_many_lines,
    reason = "Transition atomique identity_mismatch sur reconnexion SecretRef : compte, veilles, connexion, outbox et reçu"
)]
fn commit_secret_ref_identity_mismatch_tx(
    tx: &rusqlite::Transaction<'_>,
    now: TimestampMs,
    ctx: &SecretRefMismatchContext<'_>,
) -> Result<SecretRefCommitOutcome, StoreError> {
    let existing = ctx.existing_account;
    let receipt_id = ReceiptId::from_uuid(ctx.id_gen.new_uuid());
    let next_acc_rev = existing.revision.next();
    let next_acc_i64 = i64::try_from(next_acc_rev.as_u64())
        .map_err(|_| StoreError::InvariantViolation(String::from("account revision overflow")))?;
    // specs/connectors.md:69 : conserver principal_binding, binding_digest et secret_ref_id existants.
    tx.execute(
        "UPDATE connector_accounts
            SET state = 'identity_mismatch',
                revision = ?1,
                updated_at_ms = ?2
          WHERE connector_account_id = ?3",
        params![next_acc_i64, now.as_i64(), existing.connector_account_id],
    )?;

    let expected_summary = format!(
        "{}:{}:{}",
        existing.provider_kind.as_str(),
        existing.principal_binding.principal_issuer,
        existing.principal_binding.principal_subject_id
    );
    let observed_summary = format!(
        "{}:{}:{}",
        ctx.store_provider.as_str(),
        ctx.observed_binding.principal_issuer,
        ctx.observed_binding.principal_subject_id
    );
    let remediation = json!({
        "reason_code": "ACCOUNT_IDENTITY_MISMATCH",
        "expected": expected_summary,
        "observed": observed_summary,
    });
    let remediation_json = serde_json::to_string(&remediation)?;
    let next_conn_rev = upsert_connection_row_tx(
        tx,
        &ConnectionRowUpsert {
            connection_id: ctx.connection_id,
            existing_conn: ctx.existing_conn,
            target_account_id: &existing.connector_account_id,
            store_provider: ctx.store_provider,
            client_profile: ctx.client_profile,
            profile_ref: ctx.profile_ref,
            req_scopes_json: ctx.req_scopes_json,
            state_str: "failed",
            remediation_json: Some(&remediation_json),
            failure_reason_code: Some("account_identity_mismatch"),
            receipt_id,
            expires_at_ms: ctx.expires_at_ms,
            actor_id: ctx.actor_id,
            now,
        },
    )?;

    let first_seq = insert_direct_event_and_outbox_tx(
        tx,
        ctx.daemon,
        ctx.consumer_ver,
        now,
        ctx.id_gen.new_uuid(),
        ctx.actor_ref,
        ctx.actor_id,
        ctx.cmd,
        receipt_id,
        DirectEventParams {
            aggregate_type: "connector_account",
            aggregate_id: &existing.connector_account_id,
            aggregate_revision: next_acc_rev,
            event_ordinal: 0,
            event_type: "ConnectorAccountIdentityMismatch",
            project_id: None,
            sensitivity: "project",
            payload: &json!({
                "connector_account_id": existing.connector_account_id,
                "connection_id": ctx.connection_id,
                "state": "identity_mismatch",
                "expected": expected_summary,
                "observed": observed_summary,
            }),
            outbox_destinations: &["clients"],
        },
    )?;
    let mut num_events = 1_usize;

    let mut watch_stmt = tx.prepare(
        "SELECT watch_id, revision
           FROM connector_watches
          WHERE connector_account_id = ?1 AND state = 'active'
          ORDER BY watch_id ASC",
    )?;
    let active_watches = watch_stmt
        .query_map([&existing.connector_account_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(watch_stmt);

    for (watch_id, rev_i64) in active_watches {
        let next_w_rev = parse_db_revision(rev_i64, "connector_watches.revision")?.next();
        let next_w_i64 = i64::try_from(next_w_rev.as_u64())
            .map_err(|_| StoreError::InvariantViolation(String::from("watch revision overflow")))?;
        tx.execute(
            "UPDATE connector_watches
                SET state = 'paused', revision = ?1, updated_at_ms = ?2
              WHERE watch_id = ?3",
            params![next_w_i64, now.as_i64(), watch_id],
        )?;
        let _w_seq = insert_direct_event_and_outbox_tx(
            tx,
            ctx.daemon,
            ctx.consumer_ver,
            now,
            ctx.id_gen.new_uuid(),
            ctx.actor_ref,
            ctx.actor_id,
            ctx.cmd,
            receipt_id,
            DirectEventParams {
                aggregate_type: "connector_watch",
                aggregate_id: &watch_id,
                aggregate_revision: next_w_rev,
                event_ordinal: 0,
                event_type: "ConnectorWatchConfigured",
                project_id: None,
                sensitivity: "project",
                payload: &json!({
                    "watch_id": watch_id,
                    "connector_account_id": existing.connector_account_id,
                    "state": "paused",
                }),
                outbox_destinations: &["clients"],
            },
        )?;
        num_events = num_events.saturating_add(1);
    }

    let last_seq = insert_direct_event_and_outbox_tx(
        tx,
        ctx.daemon,
        ctx.consumer_ver,
        now,
        ctx.id_gen.new_uuid(),
        ctx.actor_ref,
        ctx.actor_id,
        ctx.cmd,
        receipt_id,
        DirectEventParams {
            aggregate_type: "connector_connection",
            aggregate_id: ctx.connection_id,
            aggregate_revision: next_conn_rev,
            event_ordinal: 0,
            event_type: "ConnectorAccountConnectionFailed",
            project_id: None,
            sensitivity: "project",
            payload: &json!({
                "connection_id": ctx.connection_id,
                "state": "failed",
                "failure_reason_code": "account_identity_mismatch",
            }),
            outbox_destinations: &["clients"],
        },
    )?;
    num_events = num_events.saturating_add(1);

    let agg_uuid = parse_or_derive_uuid(&existing.connector_account_id);
    let _rejected_receipt = insert_direct_receipt_last_tx(
        tx,
        ctx.daemon,
        ctx.retention_days,
        now,
        ctx.actor_id,
        ctx.cmd,
        receipt_id,
        ctx.wire_digest,
        agg_uuid,
        next_acc_rev,
        ReceiptState::Rejected,
        Some(first_seq),
        Some(last_seq),
        Some(format!("connector-connection:{}", ctx.connection_id)),
    )?;
    let last_seq_u64 = u64::try_from(last_seq).map_err(|_| {
        StoreError::StorageCorrupt(String::from(
            "last_event_seq négative pour mismatch identité",
        ))
    })?;
    Ok(SecretRefCommitOutcome::IdentityMismatch {
        stream_id: ctx.daemon.stream_id,
        last_seq: last_seq_u64,
        num_events,
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "Liaison atomique ConnectAccount par SecretRef en 1 transaction writer après vérification distante"
)]
async fn cmd_connect_account_secret_ref(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    payload: ConnectAccountPayload,
) -> Result<CommandReceipt, IpcError> {
    let wire_digest = compute_wire_digest(cmd)?;
    let prep = {
        let store = Arc::clone(&state.store);
        let actor_id = session.actor_id.clone();
        let cmd_clone = cmd.clone();
        let payload_ref = payload.clone();
        tokio::task::spawn_blocking(move || {
            store.read_snapshot(|conn, _| {
                prepare_secret_ref_connect_conn(
                    conn,
                    &actor_id,
                    &cmd_clone,
                    wire_digest,
                    &payload_ref,
                )
            })
        })
        .await
        .map_err(|_| {
            internal_ipc_error(
                "ConnectAccount prévalidation interrompue",
                Some(cmd.command_id),
            )
        })?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?
    };

    let (store_provider, client_profile, target_account_id, secret_ref_id, opaque_secret_ref) =
        match prep {
            SecretRefConnectPrep::Replayed(r) => return Ok(r),
            SecretRefConnectPrep::Proceed {
                store_provider,
                client_profile,
                target_account_id,
                secret_ref_id,
                opaque_secret_ref,
            } => (
                store_provider,
                client_profile,
                target_account_id,
                secret_ref_id,
                opaque_secret_ref,
            ),
        };

    // Résolution KeyringPort + attribution distante HORS verrou SQLite (FUN-006, SEC-004).
    let registry = runtime_for_state(state);
    let resolved: ResolvedSecretRefIdentity = resolve_secret_ref_connection(
        &registry,
        state.provider_transport.keyring.as_ref(),
        store_provider,
        &target_account_id,
        &opaque_secret_ref,
        &payload.requested_scopes,
    )
    .await
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    let store = Arc::clone(&state.store);
    let cmd_clone = cmd.clone();
    let actor_id = session.actor_id.clone();
    let actor_ref = session.actor_ref.clone();
    let client_kind = session.client_kind;

    let outcome = tokio::task::spawn_blocking(move || {
        let id_gen = Arc::clone(&store.config().id_generator);
        let consumer_ver = store.config().consumer_version.clone();
        let retention_days = store.config().default_receipt_retention_days;
        let connection_id = format!("conn-{}", cmd_clone.aggregate_id);

        store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = check_daemon_guard_conn(tx, &cmd_clone, &[])?;
            if let Some(replay) = check_direct_replay_tx(
                tx,
                &actor_id,
                &cmd_clone,
                wire_digest,
                daemon.authority_generation,
            )? {
                return Ok(SecretRefCommitOutcome::Replayed(check_secret_ref_replay(
                    replay,
                )?));
            }
            ensure_active_user_principal_tx(tx, client_kind, &actor_ref, &actor_id, now)?;

            let (existing_conn, existing_account) = validate_secret_ref_target_sql(
                tx,
                &cmd_clone,
                &connection_id,
                &target_account_id,
                store_provider,
                &secret_ref_id,
                payload.account_id.is_some(),
            )?;

            let req_scopes_json = serde_json::to_string(&payload.requested_scopes)?;
            let expires_at_ms = now.as_i64().saturating_add(CONNECTION_TTL_MS);

            if let Some(ref existing) = existing_account
                && (existing.provider_kind != store_provider
                    || resolved.principal_binding != existing.principal_binding
                    || resolved.binding_digest != existing.binding_digest)
            {
                return commit_secret_ref_identity_mismatch_tx(
                    tx,
                    now,
                    &SecretRefMismatchContext {
                        daemon: &daemon,
                        consumer_ver: &consumer_ver,
                        retention_days,
                        id_gen: id_gen.as_ref(),
                        actor_ref: &actor_ref,
                        actor_id: &actor_id,
                        cmd: &cmd_clone,
                        wire_digest,
                        connection_id: &connection_id,
                        existing_conn: existing_conn.as_ref(),
                        existing_account: existing,
                        store_provider,
                        client_profile,
                        profile_ref: payload.profile_ref.as_deref(),
                        req_scopes_json: &req_scopes_json,
                        expires_at_ms,
                        observed_binding: &resolved.principal_binding,
                    },
                );
            }

            let scopes_json = serde_json::to_string(&resolved.consented_scopes)?;
            let receipt_id = ReceiptId::from_uuid(id_gen.new_uuid());

            let (next_acc_rev, auth_gen, principal_binding, binding_digest) =
                if let Some(ref existing) = existing_account {
                    if let Some(ref prev_sec_id) = existing.secret_ref_id
                        && prev_sec_id != &secret_ref_id
                    {
                        tx.execute(
                            "UPDATE secret_references
                                SET status = CASE WHEN status = 'revoked_remote' THEN 'revoked_remote' ELSE 'revoked_local' END,
                                    local_revoked_at_ms = COALESCE(local_revoked_at_ms, ?1),
                                    revision = revision + 1,
                                    updated_at_ms = ?1
                              WHERE secret_ref_id = ?2",
                            params![now.as_i64(), prev_sec_id],
                        )?;
                    }
                    let next_rev = existing.revision.next();
                    let next_auth = existing.auth_generation.saturating_add(1);
                    let next_auth_i64 = i64::try_from(next_auth).map_err(|_| {
                        StoreError::InvariantViolation(String::from("auth_generation overflow"))
                    })?;
                    let next_rev_i64 = i64::try_from(next_rev.as_u64()).map_err(|_| {
                        StoreError::InvariantViolation(String::from("revision overflow"))
                    })?;
                    tx.execute(
                        "UPDATE connector_accounts
                            SET client_profile = ?1,
                                profile_ref = ?2,
                                auth_generation = ?3,
                                secret_ref_id = ?4,
                                consented_scopes_json = ?5,
                                state = 'active',
                                revision = ?6,
                                updated_at_ms = ?7
                          WHERE connector_account_id = ?8",
                        params![
                            client_profile.as_str(),
                            payload.profile_ref,
                            next_auth_i64,
                            secret_ref_id,
                            scopes_json,
                            next_rev_i64,
                            now.as_i64(),
                            target_account_id,
                        ],
                    )?;
                    (
                        next_rev,
                        next_auth,
                        existing.principal_binding.clone(),
                        existing.binding_digest.clone(),
                    )
                } else {
                    let next_rev = Revision::new(1);
                    tx.execute(
                        "INSERT INTO connector_accounts(
                            connector_account_id, provider_kind, client_profile, profile_ref,
                            principal_issuer, principal_subject_type, principal_subject_id,
                            tenant_or_workspace_id, binding_digest, auth_generation, secret_ref_id,
                            consented_scopes_json, state, revision, created_at_ms, updated_at_ms
                         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1, ?10, ?11, 'active', 1, ?12, ?12)",
                        params![
                            target_account_id,
                            store_provider.as_str(),
                            client_profile.as_str(),
                            payload.profile_ref,
                            resolved.principal_binding.principal_issuer,
                            resolved.principal_binding.principal_subject_type.as_str(),
                            resolved.principal_binding.principal_subject_id,
                            resolved.principal_binding.tenant_or_workspace_id,
                            resolved.binding_digest,
                            secret_ref_id,
                            scopes_json,
                            now.as_i64(),
                        ],
                    )?;
                    (
                        next_rev,
                        1,
                        resolved.principal_binding,
                        resolved.binding_digest,
                    )
                };

            let _conn_rev = upsert_connection_row_tx(
                tx,
                &ConnectionRowUpsert {
                    connection_id: &connection_id,
                    existing_conn: existing_conn.as_ref(),
                    target_account_id: &target_account_id,
                    store_provider,
                    client_profile,
                    profile_ref: payload.profile_ref.as_deref(),
                    req_scopes_json: &req_scopes_json,
                    state_str: "connected",
                    remediation_json: None,
                    failure_reason_code: None,
                    receipt_id,
                    expires_at_ms,
                    actor_id: &actor_id,
                    now,
                },
            )?;

            let seq = insert_direct_event_and_outbox_tx(
                tx,
                &daemon,
                &consumer_ver,
                now,
                id_gen.new_uuid(),
                &actor_ref,
                &actor_id,
                &cmd_clone,
                receipt_id,
                DirectEventParams {
                    aggregate_type: "connector_account",
                    aggregate_id: &target_account_id,
                    aggregate_revision: next_acc_rev,
                    event_ordinal: 0,
                    event_type: "ConnectorAccountConnected",
                    project_id: None,
                    sensitivity: "project",
                    payload: &json!({
                        "connection_id": connection_id,
                        "connector_account_id": target_account_id,
                        "provider_kind": store_provider.as_str(),
                        "principal_issuer": principal_binding.principal_issuer,
                        "auth_generation": auth_gen,
                        "binding_digest": binding_digest,
                        "state": "active",
                    }),
                    outbox_destinations: &["clients"],
                },
            )?;
            let agg_uuid = parse_or_derive_uuid(&target_account_id);
            let receipt = insert_direct_receipt_last_tx(
                tx,
                &daemon,
                retention_days,
                now,
                &actor_id,
                &cmd_clone,
                receipt_id,
                wire_digest,
                agg_uuid,
                next_acc_rev,
                ReceiptState::Completed,
                Some(seq),
                Some(seq),
                Some(format!("connector-account:{target_account_id}")),
            )?;
            Ok(SecretRefCommitOutcome::Connected(receipt))
        })
    })
    .await
    .map_err(|_| {
        internal_ipc_error(
            "ConnectAccount interrompu pendant l'engagement",
            Some(cmd.command_id),
        )
    })?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    match outcome {
        SecretRefCommitOutcome::Replayed(receipt) => Ok(receipt),
        SecretRefCommitOutcome::Connected(receipt) => {
            publish_committed_events_ordered(
                state,
                receipt.event_cursor.stream_id,
                receipt.event_cursor.sequence.as_u64(),
                1,
                &[],
            )
            .await;
            Ok(receipt)
        }
        SecretRefCommitOutcome::IdentityMismatch {
            stream_id,
            last_seq,
            num_events,
        } => {
            publish_committed_events_ordered(state, stream_id, last_seq, num_events, &[]).await;
            Err(store_error_to_ipc_error(
                &StoreError::CapabilityDenied {
                    reason: ReasonCode::AccountIdentityMismatch,
                    message: String::from(
                        "identité distante divergente du compte connecteur existant",
                    ),
                },
                Some(cmd.command_id),
            ))
        }
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "Orchestration asynchrone ConnectAccount PKCE S256 (écouteur loopback réel, session en RAM, engagement SQLite atomique)"
)]
async fn cmd_connect_account_pkce(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    payload: ConnectAccountPayload,
) -> Result<CommandReceipt, IpcError> {
    if payload.pkce == Some(false) {
        return Err(invalid_cmd(
            cmd.command_id,
            "ConnectAccount sans secret_ref_id exige pkce=true",
        ));
    }
    if let Some(ref mode) = payload.auth_mode
        && mode != "oauth_pkce"
    {
        return Err(invalid_cmd(
            cmd.command_id,
            "auth_mode inconnu pour ConnectAccount PKCE (attendu oauth_pkce)",
        ));
    }
    let store_provider = wire_to_store_provider(payload.provider)
        .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;
    let requested_profile = resolve_client_profile(&payload)
        .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    let wire_digest = compute_wire_digest(cmd)?;
    let connection_id = format!("conn-{}", cmd.aggregate_id);

    // 1. Rejeu idempotent préalable sans ouvrir de second socket loopback.
    {
        let store = Arc::clone(&state.store);
        let cmd_clone = cmd.clone();
        let actor_id = session.actor_id.clone();
        let replay_opt = tokio::task::spawn_blocking(move || {
            store.read_snapshot(|conn, _| {
                let daemon = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
                check_direct_replay_tx(
                    conn,
                    &actor_id,
                    &cmd_clone,
                    wire_digest,
                    daemon.authority_generation,
                )
            })
        })
        .await
        .map_err(|_| internal_ipc_error("ConnectAccount rejeu interrompu", Some(cmd.command_id)))?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;
        if let Some(replay) = replay_opt {
            return Ok(replay.receipt);
        }
    }

    // 2. Résolution stricte fail-closed du client OAuth (jamais client_id="" ni port 0).
    let registry = runtime_for_state(state);
    let oauth_setup = resolve_pkce_oauth_setup(
        &registry.config,
        store_provider,
        requested_profile,
        payload.profile_ref.as_deref(),
        &payload.requested_scopes,
    )
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    // 3. Validation préalable état connexion & compte cible avant tout bind TCP.
    {
        let store = Arc::clone(&state.store);
        let cmd_clone = cmd.clone();
        let conn_id_chk = connection_id.clone();
        let acc_id_chk = payload.account_id.clone();
        tokio::task::spawn_blocking(move || {
            store.read_snapshot(|conn, _| {
                let _ = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
                let existing_conn = read_connection_sql(conn, &conn_id_chk)?;
                if let Some(ref conn_row) = existing_conn {
                    if !matches!(
                        conn_row.state,
                        ConnectorConnectionState::Pending
                            | ConnectorConnectionState::UserActionRequired
                    ) {
                        return Err(StoreError::ContractViolation {
                            reason: Some(ReasonCode::TerminalImmutable),
                            message: String::from("connexion déjà dans un état terminal"),
                        });
                    }
                    if let Some(ref bound) = conn_row.connector_account_id
                        && let Some(ref req_acc) = acc_id_chk
                        && bound != req_acc
                    {
                        return Err(StoreError::CapabilityDenied {
                            reason: ReasonCode::AccountIdentityMismatch,
                            message: String::from("la connexion cible un autre compte connecteur"),
                        });
                    }
                }
                if let Some(ref acc_id) = acc_id_chk {
                    let existing_acc =
                        read_connector_account_sql(conn, acc_id)?.ok_or_else(|| {
                            StoreError::NotFound(String::from("compte connecteur introuvable"))
                        })?;
                    if existing_acc.provider_kind != store_provider {
                        return Err(StoreError::CapabilityDenied {
                            reason: ReasonCode::AccountIdentityMismatch,
                            message: String::from(
                                "fournisseur différent du compte connecteur enregistré",
                            ),
                        });
                    }
                }
                let current_conn_rev = existing_conn
                    .as_ref()
                    .map_or(Revision::INITIAL, |c| c.revision);
                if current_conn_rev != cmd_clone.expected_revision {
                    return Err(StoreError::RevisionConflict {
                        current_revision: current_conn_rev,
                        expected_revision: cmd_clone.expected_revision,
                        command_id: Some(cmd_clone.command_id),
                    });
                }
                Ok(())
            })
        })
        .await
        .map_err(|_| {
            internal_ipc_error(
                "ConnectAccount prévalidation interrompue",
                Some(cmd.command_id),
            )
        })?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;
    }

    // 4. Admission arrêt borné + écouteur TCP loopback réel + session PKCE S256 CSPRNG.
    let Some(broker_guard) = state.broker_activity.admit() else {
        return Err(IpcError::new(
            ErrorCode::ResourceBusy,
            None,
            "Arrêt du daemon en cours : connexion PKCE refusée",
            RetryClass::Never,
        )
        .with_command_id(cmd.command_id));
    };

    let listener = LoopbackCallbackListener::bind(LoopbackHost::Ipv4Localhost, "/callback")
        .await
        .map_err(|err| {
            IpcError::new(
                ErrorCode::ResourceBusy,
                None,
                format!("Échec d'écoute loopback OAuth : {err}"),
                RetryClass::AfterBackoff,
            )
            .with_command_id(cmd.command_id)
        })?;
    let ttl_ms = i64::try_from(registry.config.oauth_session_ttl.as_millis())
        .unwrap_or(DEFAULT_AUTH_SESSION_TTL_MS)
        .clamp(1, DEFAULT_AUTH_SESSION_TTL_MS);
    let now_ms = SystemConnectorClock.now_ms();
    let mut pkce_session = generate_pkce_session_with_ttl(
        oauth_setup.connectors_provider,
        listener.redirect_uri(),
        now_ms,
        ttl_ms,
    )
    .map_err(|err| {
        store_error_to_ipc_error(
            &StoreError::InvalidArgument {
                reason: Some(ReasonCode::InvalidRuleParameters),
                message: err.to_string(),
            },
            Some(cmd.command_id),
        )
    })?;
    let oauth_cfg = to_oauth_authorization_config(
        oauth_setup.connectors_provider,
        oauth_setup.effective_client_profile,
        oauth_setup.effective_profile_ref.as_deref(),
        &oauth_setup.client,
        listener.redirect_uri(),
        oauth_setup.auth_scopes,
    );
    let consent_url = match build_authorization_url(&oauth_cfg, &pkce_session) {
        Ok(u) => u.to_string(),
        Err(err) => {
            pkce_session.zeroize_secrets();
            return Err(store_error_to_ipc_error(
                &StoreError::InvalidArgument {
                    reason: Some(ReasonCode::InvalidRuleParameters),
                    message: err.to_string(),
                },
                Some(cmd.command_id),
            ));
        }
    };

    // 5. Transaction writer SQLite atomique (état user_action_required, consent_url port réel).
    let store = Arc::clone(&state.store);
    let cmd_clone = cmd.clone();
    let actor_id = session.actor_id.clone();
    let actor_ref = session.actor_ref.clone();
    let client_kind = session.client_kind;
    let conn_id_tx = connection_id.clone();
    let consent_url_tx = consent_url;
    let target_acc_opt = payload.account_id.clone();
    let req_scopes = payload.requested_scopes;
    let eff_profile = oauth_setup.effective_client_profile;
    let eff_profile_ref = oauth_setup.effective_profile_ref;

    let commit_res = tokio::task::spawn_blocking(move || {
        let id_gen = Arc::clone(&store.config().id_generator);
        let consumer_ver = store.config().consumer_version.clone();
        let retention_days = store.config().default_receipt_retention_days;

        store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = check_daemon_guard_conn(tx, &cmd_clone, &[])?;
            if let Some(replay) = check_direct_replay_tx(
                tx,
                &actor_id,
                &cmd_clone,
                wire_digest,
                daemon.authority_generation,
            )? {
                return Ok((replay.receipt, false, None, daemon.authority_generation));
            }
            ensure_active_user_principal_tx(tx, client_kind, &actor_ref, &actor_id, now)?;

            let existing_conn = read_connection_sql(tx, &conn_id_tx)?;
            if let Some(ref conn_row) = existing_conn {
                if !matches!(
                    conn_row.state,
                    ConnectorConnectionState::Pending
                        | ConnectorConnectionState::UserActionRequired
                ) {
                    return Err(StoreError::ContractViolation {
                        reason: Some(ReasonCode::TerminalImmutable),
                        message: String::from("connexion déjà dans un état terminal"),
                    });
                }
                if let Some(ref bound) = conn_row.connector_account_id
                    && let Some(ref req_acc) = target_acc_opt
                    && bound != req_acc
                {
                    return Err(StoreError::CapabilityDenied {
                        reason: ReasonCode::AccountIdentityMismatch,
                        message: String::from("la connexion cible un autre compte connecteur"),
                    });
                }
            }
            if let Some(ref acc_id) = target_acc_opt {
                let existing_acc = read_connector_account_sql(tx, acc_id)?
                    .ok_or_else(|| StoreError::NotFound(String::from("compte connecteur introuvable")))?;
                if existing_acc.provider_kind != store_provider {
                    return Err(StoreError::CapabilityDenied {
                        reason: ReasonCode::AccountIdentityMismatch,
                        message: String::from(
                            "fournisseur différent du compte connecteur enregistré",
                        ),
                    });
                }
            }
            let current_conn_rev = existing_conn
                .as_ref()
                .map_or(Revision::INITIAL, |c| c.revision);
            if current_conn_rev != cmd_clone.expected_revision {
                return Err(StoreError::RevisionConflict {
                    current_revision: current_conn_rev,
                    expected_revision: cmd_clone.expected_revision,
                    command_id: Some(cmd_clone.command_id),
                });
            }

            let next_rev = current_conn_rev.next();
            let next_rev_i64 = i64::try_from(next_rev.as_u64()).map_err(|_| {
                StoreError::InvariantViolation(String::from("connection revision overflow"))
            })?;
            let scopes_json = serde_json::to_string(&req_scopes)?;
            let expires_at_ms = now.as_i64().saturating_add(ttl_ms);
            let receipt_id = ReceiptId::from_uuid(id_gen.new_uuid());

            if existing_conn.is_some() {
                tx.execute(
                    "UPDATE connector_account_connections
                        SET connector_account_id = ?1,
                            provider_kind = ?2,
                            client_profile = ?3,
                            profile_ref = ?4,
                            requested_scopes_json = ?5,
                            state = 'user_action_required',
                            consent_url = ?6,
                            command_receipt_id = ?7,
                            expires_at_ms = ?8,
                            revision = ?9,
                            updated_at_ms = ?10
                      WHERE connection_id = ?11",
                    params![
                        target_acc_opt,
                        store_provider.as_str(),
                        eff_profile.as_str(),
                        eff_profile_ref,
                        scopes_json,
                        consent_url_tx,
                        receipt_id.to_string(),
                        expires_at_ms,
                        next_rev_i64,
                        now.as_i64(),
                        conn_id_tx,
                    ],
                )?;
            } else {
                tx.execute(
                    "INSERT INTO connector_account_connections(
                        connection_id, connector_account_id, provider_kind, client_profile, profile_ref,
                        requested_scopes_json, state, consent_url, remediation_json, failure_reason_code,
                        command_receipt_id, expires_at_ms, created_by_actor, revision, created_at_ms,
                        updated_at_ms
                     ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, 'user_action_required', ?7, NULL, NULL, ?8, ?9, ?10, ?11, ?12, ?12)",
                    params![
                        conn_id_tx,
                        target_acc_opt,
                        store_provider.as_str(),
                        eff_profile.as_str(),
                        eff_profile_ref,
                        scopes_json,
                        consent_url_tx,
                        receipt_id.to_string(),
                        expires_at_ms,
                        actor_id.as_str(),
                        next_rev_i64,
                        now.as_i64(),
                    ],
                )?;
            }

            let seq = insert_direct_event_and_outbox_tx(
                tx,
                &daemon,
                &consumer_ver,
                now,
                id_gen.new_uuid(),
                &actor_ref,
                &actor_id,
                &cmd_clone,
                receipt_id,
                DirectEventParams {
                    aggregate_type: "connector_connection",
                    aggregate_id: &conn_id_tx,
                    aggregate_revision: next_rev,
                    event_ordinal: 0,
                    event_type: "ConnectorAccountConnectionUpdated",
                    project_id: None,
                    sensitivity: "project",
                    payload: &json!({
                        "connection_id": conn_id_tx,
                        "provider_kind": store_provider.as_str(),
                        "client_profile": eff_profile.as_str(),
                        "state": "user_action_required",
                        "expires_at_ms": expires_at_ms,
                    }),
                    outbox_destinations: &["clients"],
                },
            )?;
            let receipt = insert_direct_receipt_last_tx(
                tx,
                &daemon,
                retention_days,
                now,
                &actor_id,
                &cmd_clone,
                receipt_id,
                wire_digest,
                cmd_clone.aggregate_id,
                next_rev,
                ReceiptState::Completed,
                Some(seq),
                Some(seq),
                Some(format!("connector-connection:{conn_id_tx}")),
            )?;
            Ok((receipt, true, Some(next_rev), daemon.authority_generation))
        })
    })
    .await;

    let (receipt, newly_committed, expected_conn_rev, auth_gen) = match commit_res {
        Ok(Ok(tuple)) => tuple,
        Ok(Err(e)) => {
            pkce_session.zeroize_secrets();
            drop(listener);
            drop(broker_guard);
            return Err(store_error_to_ipc_error(&e, Some(cmd.command_id)));
        }
        Err(_) => {
            pkce_session.zeroize_secrets();
            drop(listener);
            drop(broker_guard);
            return Err(internal_ipc_error(
                "ConnectAccount interrompu pendant l'engagement",
                Some(cmd.command_id),
            ));
        }
    };

    if newly_committed && let Some(conn_rev) = expected_conn_rev {
        let is_reconnect = payload.account_id.is_some();
        let target_account_id = payload
            .account_id
            .unwrap_or_else(|| cmd.aggregate_id.to_string());
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let done_notify = Arc::new(Notify::new());
        let drain_rx = state.subscribe_drain_started();
        let registry_clone = Arc::clone(&registry);
        registry
            .spawn_in_flight(
                connection_id.clone(),
                Some(target_account_id.clone()),
                cancel_tx.clone(),
                Arc::clone(&done_notify),
                run_pkce_callback_task(PkceCallbackTaskParams {
                    state: Arc::downgrade(state),
                    registry: registry_clone,
                    broker_guard: Some(broker_guard),
                    connection_id,
                    expected_conn_rev: conn_rev,
                    target_account_id,
                    is_reconnect,
                    oauth_cfg,
                    client_cfg: oauth_setup.client,
                    required_scopes: oauth_setup.required_scopes,
                    listener,
                    pkce_session,
                    ttl_ms,
                    actor_id: session.actor_id.clone(),
                    authority_generation: auth_gen,
                    cancel_rx,
                    cancel_tx,
                    drain_rx,
                    done_notify,
                }),
            )
            .await;

        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            1,
            &[],
        )
        .await;
    } else {
        pkce_session.zeroize_secrets();
        drop(listener);
        drop(broker_guard);
    }

    Ok(receipt)
}

async fn cmd_cancel_connection(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    preflight_command_guard(&state.store, cmd).await?;
    if session.allowed_projects.is_some() {
        return Err(access_denied_projection().with_command_id(cmd.command_id));
    }
    let payload: CancelAccountConnectionPayload = decode_command_payload(
        cmd,
        "Charge utile CancelAccountConnection invalide ou champs inconnus",
    )?;
    let connection_id = payload
        .connection_id
        .clone()
        .unwrap_or_else(|| format!("conn-{}", cmd.aggregate_id));
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed, resolved_conn_id) = tokio::task::spawn_blocking(move || {
        let (was_replayed, resolved_conn_id) = store.read_snapshot(|conn, _| {
            let _ = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
            let rep = has_command_receipt_conn(conn, &actor_id, cmd_clone.command_id)?;
            let id = if read_connection_sql(conn, &connection_id)?.is_some() {
                connection_id
            } else {
                cmd_clone.aggregate_id.to_string()
            };
            Ok((rep, id))
        })?;
        let ctx = connector_ctx(&actor_id, &cmd_clone);
        let _res = store.cancel_account_connection(CancelAccountConnectionRequest {
            command: ctx,
            connection_id: resolved_conn_id.clone(),
            expected_revision: cmd_clone.expected_revision,
            reason_code: payload.reason,
        })?;
        let receipt = read_committed_receipt_conn(&store, &actor_id, cmd_clone.command_id)?;
        Ok::<_, StoreError>((receipt, !was_replayed, resolved_conn_id))
    })
    .await
    .map_err(|_| internal_ipc_error("CancelAccountConnection interrompu", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        runtime_for_state(state)
            .cancel_connection(&resolved_conn_id)
            .await;
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            1,
            &[],
        )
        .await;
    }
    Ok(receipt)
}

enum TestAccountPrep {
    Replayed(CommandReceipt),
    Verify {
        account: StoreAccountRecord,
        opaque_secret_ref: Option<String>,
        secret_status: Option<String>,
    },
}

fn prepare_test_account_conn(
    conn: &Connection,
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    account_id: &str,
    payload: &TestConnectorAccountPayload,
) -> Result<TestAccountPrep, StoreError> {
    let daemon = check_daemon_guard_conn(conn, cmd, &[account_id])?;
    if let Some(replayed) = check_test_account_replay_conn(
        conn,
        actor_id,
        cmd,
        account_id,
        payload,
        daemon.authority_generation,
    )? {
        return Ok(TestAccountPrep::Replayed(replayed));
    }
    let acc = read_connector_account_sql(conn, account_id)?
        .ok_or_else(|| StoreError::NotFound(String::from("compte connecteur introuvable")))?;
    if acc.state == StoreAccountState::Disconnected {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: format!(
                "impossible de tester le compte déconnecté '{}'",
                acc.connector_account_id
            ),
        });
    }
    if let Some(expected_provider) = payload.provider
        && wire_to_store_provider(expected_provider)? != acc.provider_kind
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::AccountIdentityMismatch),
            message: String::from("fournisseur différent du compte connecteur enregistré"),
        });
    }
    if acc.revision != cmd.expected_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: acc.revision,
            expected_revision: cmd.expected_revision,
            command_id: Some(cmd.command_id),
        });
    }
    let (opaque_secret_ref, secret_status) = match acc.secret_ref_id.as_deref() {
        Some(sec_id) => conn
            .query_row(
                "SELECT opaque_secret_ref, status FROM secret_references WHERE secret_ref_id = ?1",
                [sec_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
            .map_or((None, None), |(o, s)| (Some(o), Some(s))),
        None => (None, None),
    };
    Ok(TestAccountPrep::Verify {
        account: acc,
        opaque_secret_ref,
        secret_status,
    })
}

async fn cmd_test_account(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    preflight_command_guard(&state.store, cmd).await?;
    if session.allowed_projects.is_some() {
        return Err(access_denied_projection().with_command_id(cmd.command_id));
    }
    let payload: TestConnectorAccountPayload = decode_command_payload(
        cmd,
        "Charge utile TestConnectorAccount invalide ou champs inconnus",
    )?;
    if payload.max_items == Some(0) {
        return Err(invalid_cmd(
            cmd.command_id,
            "TestConnectorAccount exige max_items >= 1",
        ));
    }
    let account_id = payload
        .connector_account_id
        .clone()
        .unwrap_or_else(|| cmd.aggregate_id.to_string());
    if account_id.trim().is_empty() {
        return Err(invalid_cmd(
            cmd.command_id,
            "connector_account_id ne peut pas être vide",
        ));
    }

    let prep = {
        let store = Arc::clone(&state.store);
        let actor_id = session.actor_id.clone();
        let cmd_clone = cmd.clone();
        let account_id_preflight = account_id.clone();
        let payload_preflight = payload.clone();
        tokio::task::spawn_blocking(move || {
            store.read_snapshot(|conn, _| {
                prepare_test_account_conn(
                    conn,
                    &actor_id,
                    &cmd_clone,
                    &account_id_preflight,
                    &payload_preflight,
                )
            })
        })
        .await
        .map_err(|_| internal_ipc_error("TestConnectorAccount interrompu", Some(cmd.command_id)))?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?
    };

    let (account, opaque_secret_ref, secret_status) = match prep {
        TestAccountPrep::Replayed(r) => return Ok(r),
        TestAccountPrep::Verify {
            account,
            opaque_secret_ref,
            secret_status,
        } => (account, opaque_secret_ref, secret_status),
    };

    // Vérification distante attribuée et résolution KeyringPort HORS verrou SQLite (SEC-004).
    let registry = runtime_for_state(state);
    let verif_input = VerificationAccountInput {
        account,
        opaque_secret_ref,
        secret_status,
        keyring: Arc::clone(&state.provider_transport.keyring),
        runtime: Arc::clone(&registry),
        detail_hint: payload.auth_mode.clone(),
    };
    let verdict = registry
        .verification_port()
        .verify_account(&verif_input)
        .await;

    commit_test_account_verdict(
        state,
        &session.actor_id,
        cmd,
        account_id,
        payload.auth_mode,
        verdict,
    )
    .await
}

async fn commit_test_account_verdict(
    state: &Arc<DaemonRuntimeState>,
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    account_id: String,
    auth_mode: Option<String>,
    verdict: AccountVerificationVerdict,
) -> Result<CommandReceipt, IpcError> {
    let store = Arc::clone(&state.store);
    let actor = actor_id.clone();
    let cmd_clone = cmd.clone();
    let (receipt, num_events) = tokio::task::spawn_blocking(move || {
        let ctx = connector_ctx(&actor, &cmd_clone);
        let res =
            store.test_connector_account_attributed(TestConnectorAccountAttributedRequest {
                command: ctx,
                connector_account_id: account_id,
                expected_revision: cmd_clone.expected_revision,
                outcome: verdict.outcome,
                verification: verdict.verification,
                auth_mode,
                detail: verdict.detail,
            })?;
        let rid_str = res.receipt_id.to_string();
        let receipt = read_committed_receipt_conn(&store, &actor, cmd_clone.command_id)?;
        let num_events = store.read_snapshot(|conn, _| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM events WHERE causation_receipt_id = ?1",
                [&rid_str],
                |r| r.get(0),
            )?;
            Ok(usize::try_from(count.max(1)).unwrap_or(1))
        })?;
        Ok::<_, StoreError>((receipt, num_events))
    })
    .await
    .map_err(|_| internal_ipc_error("TestConnectorAccount interrompu", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    publish_committed_events_ordered(
        state,
        receipt.event_cursor.stream_id,
        receipt.event_cursor.sequence.as_u64(),
        num_events,
        &[],
    )
    .await;
    Ok(receipt)
}

#[expect(
    clippy::too_many_lines,
    reason = "Révocation DisconnectAccount atomique en 1 tx writer : compte, affectations, veilles, connexions ouvertes, secret_references, outbox et reçu"
)]
async fn cmd_disconnect_account(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    preflight_command_guard(&state.store, cmd).await?;
    if session.allowed_projects.is_some() {
        return Err(access_denied_projection().with_command_id(cmd.command_id));
    }
    let payload: DisconnectAccountPayload = decode_command_payload(
        cmd,
        "Charge utile DisconnectAccount invalide ou champs inconnus",
    )?;
    let account_id = payload
        .connector_account_id
        .clone()
        .unwrap_or_else(|| cmd.aggregate_id.to_string());
    if account_id.trim().is_empty() {
        return Err(invalid_cmd(
            cmd.command_id,
            "connector_account_id ne peut pas être vide",
        ));
    }
    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let actor_ref = session.actor_ref.clone();
    let client_kind = session.client_kind;
    let cmd_clone = cmd.clone();
    let account_id_post = account_id.clone();

    let (receipt, newly_committed, num_events, secret_purge_info) = tokio::task::spawn_blocking(move || {
        let id_gen = Arc::clone(&store.config().id_generator);
        let consumer_ver = store.config().consumer_version.clone();
        let retention_days = store.config().default_receipt_retention_days;

        store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = check_daemon_guard_conn(tx, &cmd_clone, &[&account_id])?;
            if let Some(replay) = check_direct_replay_tx(
                tx,
                &actor_id,
                &cmd_clone,
                wire_digest,
                daemon.authority_generation,
            )? {
                return Ok((replay.receipt, false, 0, None));
            }
            ensure_active_user_principal_tx(tx, client_kind, &actor_ref, &actor_id, now)?;

            let current = read_connector_account_sql(tx, &account_id)?.ok_or_else(|| {
                StoreError::NotFound(String::from("compte connecteur introuvable"))
            })?;
            if current.revision != cmd_clone.expected_revision {
                return Err(StoreError::RevisionConflict {
                    current_revision: current.revision,
                    expected_revision: cmd_clone.expected_revision,
                    command_id: Some(cmd_clone.command_id),
                });
            }

            let next_acc_rev = current.revision.next();
            let next_acc_i64 = i64::try_from(next_acc_rev.as_u64()).map_err(|_| {
                StoreError::InvariantViolation(String::from("account revision overflow"))
            })?;
            tx.execute(
                "UPDATE connector_accounts
                    SET state = 'disconnected',
                        secret_ref_id = NULL,
                        revision = ?1,
                        updated_at_ms = ?2
                  WHERE connector_account_id = ?3",
                params![next_acc_i64, now.as_i64(), account_id],
            )?;

            let receipt_id = ReceiptId::from_uuid(id_gen.new_uuid());
            let first_seq = insert_direct_event_and_outbox_tx(
                tx,
                &daemon,
                &consumer_ver,
                now,
                id_gen.new_uuid(),
                &actor_ref,
                &actor_id,
                &cmd_clone,
                receipt_id,
                DirectEventParams {
                    aggregate_type: "connector_account",
                    aggregate_id: &account_id,
                    aggregate_revision: next_acc_rev,
                    event_ordinal: 0,
                    event_type: "ConnectorAccountDisconnected",
                    project_id: None,
                    sensitivity: "project",
                    payload: &json!({
                        "connector_account_id": account_id,
                        "state": "disconnected",
                        "revocation": payload.revocation,
                        "reason": payload.reason,
                    }),
                    outbox_destinations: &["clients"],
                },
            )?;
            let mut last_seq = first_seq;
            let mut total_events = 1_usize;

            // 1. Cascade sur les affectations actives -> access_revoked
            let mut assign_stmt = tx.prepare(
                "SELECT assignment_id, revision
                   FROM connector_assignments
                  WHERE connector_account_id = ?1 AND state = 'active'
                  ORDER BY assignment_id ASC",
            )?;
            let assignments = assign_stmt
                .query_map([&account_id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            drop(assign_stmt);

            for (assignment_id, rev_i64) in assignments {
                let next_rev = parse_db_revision(rev_i64, "connector_assignments.revision")?.next();
                let next_rev_i64 = i64::try_from(next_rev.as_u64()).map_err(|_| {
                    StoreError::InvariantViolation(String::from("assignment revision overflow"))
                })?;
                tx.execute(
                    "UPDATE connector_assignments
                        SET state = 'access_revoked', revision = ?1, updated_at_ms = ?2
                      WHERE assignment_id = ?3",
                    params![next_rev_i64, now.as_i64(), assignment_id],
                )?;
                last_seq = insert_direct_event_and_outbox_tx(
                    tx,
                    &daemon,
                    &consumer_ver,
                    now,
                    id_gen.new_uuid(),
                    &actor_ref,
                    &actor_id,
                    &cmd_clone,
                    receipt_id,
                    DirectEventParams {
                        aggregate_type: "connector_assignment",
                        aggregate_id: &assignment_id,
                        aggregate_revision: next_rev,
                        event_ordinal: 0,
                        event_type: "DocumentAccessRevoked",
                        project_id: None,
                        sensitivity: "project",
                        payload: &json!({
                            "assignment_id": assignment_id,
                            "connector_account_id": account_id,
                            "state": "access_revoked",
                        }),
                        outbox_destinations: &["clients"],
                    },
                )?;
                total_events = total_events.saturating_add(1);
            }

            // 2. Mise en pause des veilles actives du compte déconnecté
            let mut watch_stmt = tx.prepare(
                "SELECT watch_id, revision
                   FROM connector_watches
                  WHERE connector_account_id = ?1 AND state = 'active'
                  ORDER BY watch_id ASC",
            )?;
            let watches = watch_stmt
                .query_map([&account_id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            drop(watch_stmt);

            for (watch_id, rev_i64) in watches {
                let next_rev = parse_db_revision(rev_i64, "connector_watches.revision")?.next();
                let next_rev_i64 = i64::try_from(next_rev.as_u64()).map_err(|_| {
                    StoreError::InvariantViolation(String::from("watch revision overflow"))
                })?;
                tx.execute(
                    "UPDATE connector_watches
                        SET state = 'paused', revision = ?1, updated_at_ms = ?2
                      WHERE watch_id = ?3",
                    params![next_rev_i64, now.as_i64(), watch_id],
                )?;
                last_seq = insert_direct_event_and_outbox_tx(
                    tx,
                    &daemon,
                    &consumer_ver,
                    now,
                    id_gen.new_uuid(),
                    &actor_ref,
                    &actor_id,
                    &cmd_clone,
                    receipt_id,
                    DirectEventParams {
                        aggregate_type: "connector_watch",
                        aggregate_id: &watch_id,
                        aggregate_revision: next_rev,
                        event_ordinal: 0,
                        event_type: "ConnectorWatchConfigured",
                        project_id: None,
                        sensitivity: "project",
                        payload: &json!({
                            "watch_id": watch_id,
                            "connector_account_id": account_id,
                            "state": "paused",
                        }),
                        outbox_destinations: &["clients"],
                    },
                )?;
                total_events = total_events.saturating_add(1);
            }

            // 3. Annulation des connexions encore ouvertes rattachées au compte
            let mut conn_stmt = tx.prepare(
                "SELECT connection_id, revision
                   FROM connector_account_connections
                  WHERE connector_account_id = ?1
                    AND state IN ('pending', 'user_action_required')
                  ORDER BY connection_id ASC",
            )?;
            let open_conns = conn_stmt
                .query_map([&account_id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            drop(conn_stmt);

            for (open_conn_id, rev_i64) in open_conns {
                let next_rev =
                    parse_db_revision(rev_i64, "connector_account_connections.revision")?.next();
                let next_rev_i64 = i64::try_from(next_rev.as_u64()).map_err(|_| {
                    StoreError::InvariantViolation(String::from("connection revision overflow"))
                })?;
                tx.execute(
                    "UPDATE connector_account_connections
                        SET state = 'cancelled',
                            failure_reason_code = COALESCE(failure_reason_code, 'account_disconnected'),
                            revision = ?1,
                            updated_at_ms = ?2
                      WHERE connection_id = ?3",
                    params![next_rev_i64, now.as_i64(), open_conn_id],
                )?;
                last_seq = insert_direct_event_and_outbox_tx(
                    tx,
                    &daemon,
                    &consumer_ver,
                    now,
                    id_gen.new_uuid(),
                    &actor_ref,
                    &actor_id,
                    &cmd_clone,
                    receipt_id,
                    DirectEventParams {
                        aggregate_type: "connector_connection",
                        aggregate_id: &open_conn_id,
                        aggregate_revision: next_rev,
                        event_ordinal: 0,
                        event_type: "ConnectorAccountConnectionCancelled",
                        project_id: None,
                        sensitivity: "project",
                        payload: &json!({
                            "connection_id": open_conn_id,
                            "connector_account_id": account_id,
                            "state": "cancelled",
                        }),
                        outbox_destinations: &["clients"],
                    },
                )?;
                total_events = total_events.saturating_add(1);
            }

            // 4. Révocation locale du secret lié (Mcp -> remote_revocation_state = 'unsupported')
            let remote_rev_state = if payload.revocation == Some(RevocationScope::LocalAndRemote) {
                if current.provider_kind == StoreProviderKind::Mcp {
                    "unsupported"
                } else {
                    "pending"
                }
            } else {
                "not_applicable"
            };
            let secret_purge_info = if let Some(ref sec_id) = current.secret_ref_id {
                let row: Option<(String, String, String)> = tx
                    .query_row(
                        "SELECT scope_kind, scope_id, opaque_secret_ref FROM secret_references WHERE secret_ref_id = ?1",
                        [sec_id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?;
                tx.execute(
                    "UPDATE secret_references
                        SET status = CASE WHEN status = 'revoked_remote' THEN 'revoked_remote' ELSE 'revoked_local' END,
                            local_revoked_at_ms = COALESCE(local_revoked_at_ms, ?1),
                            remote_revocation_state = CASE
                                WHEN remote_revocation_state = 'confirmed' THEN 'confirmed'
                                ELSE ?2
                            END,
                            local_purge_pending = 1,
                            local_purge_error = NULL,
                            revision = revision + 1,
                            updated_at_ms = ?1
                      WHERE secret_ref_id = ?3",
                    params![now.as_i64(), remote_rev_state, sec_id],
                )?;
                row.map(|(sk, sid, opaque)| {
                    let proj = if sk == "project" {
                        sid.parse::<ProjectId>().ok()
                    } else {
                        None
                    };
                    (sec_id.clone(), opaque, proj)
                })
            } else {
                None
            };

            let agg_uuid = parse_or_derive_uuid(&account_id);
            let receipt = insert_direct_receipt_last_tx(
                tx,
                &daemon,
                retention_days,
                now,
                &actor_id,
                &cmd_clone,
                receipt_id,
                wire_digest,
                agg_uuid,
                next_acc_rev,
                ReceiptState::Completed,
                Some(first_seq),
                Some(last_seq),
                Some(format!("connector-account:{account_id}")),
            )?;
            Ok((receipt, true, total_events, secret_purge_info))
        })
    })
    .await
    .map_err(|_| internal_ipc_error("DisconnectAccount interrompu", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        let registry = runtime_for_state(state);
        registry.cancel_account_connections(&account_id_post).await;
        registry.evict_account_tokens(&account_id_post);
        if let Some((ref sec_id, ref opaque, proj)) = secret_purge_info
            && let Ok(parsed_ref) = SecretRef::new(opaque)
        {
            let _ = crate::connector_runtime::purge_revoked_secret_in_keyring(
                state,
                sec_id,
                &parsed_ref,
                proj,
                None,
            )
            .await;
        }
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            num_events,
            &[],
        )
        .await;
    }
    Ok(receipt)
}

async fn cmd_assign_resource(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    preflight_command_guard(&state.store, cmd).await?;
    let payload: AssignResourcePayload = decode_command_payload(
        cmd,
        "Charge utile AssignResource invalide ou champs inconnus",
    )?;
    if cmd.aggregate_id.is_nil() {
        return Err(invalid_cmd(
            cmd.command_id,
            "AssignResource requiert un aggregate_id non nul",
        ));
    }
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        let was_replayed = store.read_snapshot(|conn, _| {
            let _ = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
            let owner_proj = enforce_owner_scope_sql(
                conn,
                payload.owner_type,
                &payload.owner_id,
                cmd_clone.project_id,
                allowed.as_ref(),
            )?;
            let proj_str = owner_proj.map(|p| p.to_string());
            if let Some(ref ps) = proj_str {
                let _ = check_daemon_guard_conn(conn, &cmd_clone, &[ps.as_str()])?;
            }
            has_command_receipt_conn(conn, &actor_id, cmd_clone.command_id)
        })?;
        let ctx = connector_ctx(&actor_id, &cmd_clone);
        let _res = store.assign_resource(AssignResourceRequest {
            command: ctx,
            assignment_id: cmd_clone.aggregate_id.to_string(),
            connector_account_id: payload.connector_account_id,
            resource_id: payload.resource_id,
            owner_type: wire_to_store_owner(payload.owner_type)?,
            owner_id: payload.owner_id,
            access_mode: wire_to_store_access_mode(payload.access_mode)?,
            revision_policy: wire_to_store_revision_policy(payload.revision_policy)?,
            pinned_snapshot_id: payload.pinned_snapshot_id,
            expected_revision: cmd_clone.expected_revision,
        })?;
        let receipt = read_committed_receipt_conn(&store, &actor_id, cmd_clone.command_id)?;
        Ok::<_, StoreError>((receipt, !was_replayed))
    })
    .await
    .map_err(|_| internal_ipc_error("AssignResource interrompu", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            1,
            &[],
        )
        .await;
    }
    Ok(receipt)
}

async fn cmd_assign_document_scope(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    preflight_command_guard(&state.store, cmd).await?;
    let payload: AssignDocumentScopePayload = decode_command_payload(
        cmd,
        "Charge utile AssignDocumentScope invalide ou champs inconnus",
    )?;
    if cmd.aggregate_id.is_nil() || payload.root.trim().is_empty() {
        return Err(invalid_cmd(
            cmd.command_id,
            "AssignDocumentScope requiert un aggregate_id et un root non vides",
        ));
    }
    let owner_type = payload.owner_type.unwrap_or(ConnectorOwnerType::Project);
    let owner_id = resolve_document_scope_owner(cmd, owner_type, payload.owner_id.as_deref())?;

    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        let (was_replayed, account_id) = store.read_snapshot(|conn, _| {
            let _ = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
            let owner_proj = enforce_owner_scope_sql(
                conn,
                owner_type,
                &owner_id,
                cmd_clone.project_id,
                allowed.as_ref(),
            )?;
            let proj_str = owner_proj.map(|p| p.to_string());
            if let Some(ref ps) = proj_str {
                let _ = check_daemon_guard_conn(conn, &cmd_clone, &[ps.as_str()])?;
            }
            let rep = has_command_receipt_conn(conn, &actor_id, cmd_clone.command_id)?;
            let acc = match payload.connector_account_id {
                Some(id) => id,
                None => resolve_single_active_account_conn(conn)?,
            };
            Ok((rep, acc))
        })?;
        let scope_descriptor = json!({
            "root": payload.root,
            "filters": payload.filters.unwrap_or_default(),
        });
        let ctx = connector_ctx(&actor_id, &cmd_clone);
        let _res = store.assign_document_scope(AssignDocumentScopeRequest {
            command: ctx,
            assignment_id: cmd_clone.aggregate_id.to_string(),
            connector_account_id: account_id,
            scope_descriptor,
            owner_type: wire_to_store_owner(owner_type)?,
            owner_id,
            access_mode: wire_to_store_access_mode(payload.access_mode)?,
            revision_policy: wire_to_store_revision_policy(
                payload
                    .revision_policy
                    .unwrap_or(RevisionPolicy::LatestAtActivation),
            )?,
            pinned_snapshot_id: None,
            expected_revision: cmd_clone.expected_revision,
        })?;
        let receipt = read_committed_receipt_conn(&store, &actor_id, cmd_clone.command_id)?;
        Ok::<_, StoreError>((receipt, !was_replayed))
    })
    .await
    .map_err(|_| internal_ipc_error("AssignDocumentScope interrompu", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            1,
            &[],
        )
        .await;
    }
    Ok(receipt)
}

async fn cmd_remove_assignment(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    preflight_command_guard(&state.store, cmd).await?;
    let payload: RemoveAssignmentPayload = decode_command_payload(
        cmd,
        "Charge utile RemoveAssignment invalide ou champs inconnus",
    )?;
    let assignment_id = payload
        .assignment_id
        .clone()
        .unwrap_or_else(|| cmd.aggregate_id.to_string());
    if assignment_id.trim().is_empty() {
        return Err(invalid_cmd(cmd.command_id, "assignment_id vide"));
    }
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        let was_replayed = store.read_snapshot(|conn, _| {
            let _ = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
            if let Some(ep) = cmd_clone.project_id
                && allowed.as_ref().is_some_and(|set| !set.contains(&ep))
            {
                return Err(StoreError::ScopeDenied {
                    reason: Some(ReasonCode::AccessDenied),
                    message: String::from("Projet hors du périmètre autorisé"),
                });
            }
            let row: Option<(String, String)> = conn
                .query_row(
                    "SELECT owner_type, owner_id FROM connector_assignments WHERE assignment_id = ?1",
                    [&assignment_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((ot_raw, oid)) = row {
                let ot = parse_wire_owner_type(&ot_raw)?;
                if let Some(owner_proj) =
                    resolve_existing_owner_project_id_sql(conn, ot, &oid)?
                {
                    let pid_str = owner_proj.to_string();
                    let _ = check_daemon_guard_conn(conn, &cmd_clone, &[&pid_str])?;
                    enforce_target_project_visibility(
                        Some(owner_proj),
                        cmd_clone.project_id,
                        allowed.as_ref(),
                        "affectation introuvable",
                    )?;
                } else if (allowed.is_some() || cmd_clone.project_id.is_some())
                    && !is_repository_owner_visible_to_scope(
                        conn,
                        ot,
                        &oid,
                        cmd_clone.project_id,
                        allowed.as_ref(),
                    )?
                {
                    return Err(StoreError::NotFound(String::from(
                        "affectation introuvable",
                    )));
                }
            }
            has_command_receipt_conn(conn, &actor_id, cmd_clone.command_id)
        })?;
        let ctx = connector_ctx(&actor_id, &cmd_clone);
        let _res = store.remove_assignment(RemoveAssignmentRequest {
            command: ctx,
            assignment_id,
            expected_revision: cmd_clone.expected_revision,
        })?;
        let receipt = read_committed_receipt_conn(&store, &actor_id, cmd_clone.command_id)?;
        Ok::<_, StoreError>((receipt, !was_replayed))
    })
    .await
    .map_err(|_| internal_ipc_error("RemoveAssignment interrompu", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            1,
            &[],
        )
        .await;
    }
    Ok(receipt)
}

async fn cmd_configure_watch(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    preflight_command_guard(&state.store, cmd).await?;
    if session.allowed_projects.is_some() {
        return Err(access_denied_projection().with_command_id(cmd.command_id));
    }
    let payload: ConfigureWatchPayload = decode_command_payload(
        cmd,
        "Charge utile ConfigureWatch invalide ou champs inconnus",
    )?;
    if cmd.aggregate_id.is_nil() {
        return Err(invalid_cmd(
            cmd.command_id,
            "ConfigureWatch requiert un aggregate_id non nul",
        ));
    }
    if payload.connector_account_id.trim().is_empty() {
        return Err(invalid_cmd(
            cmd.command_id,
            "ConfigureWatch requiert connector_account_id non vide",
        ));
    }
    if !(MIN_WATCH_POLL_INTERVAL_S..=MAX_WATCH_POLL_INTERVAL_S).contains(&payload.poll_interval_s) {
        return Err(invalid_cmd(
            cmd.command_id,
            "poll_interval_s hors bornes autorisées [30..=86400]",
        ));
    }
    let desired_state = match payload.state.unwrap_or(ConnectorWatchState::Active) {
        ConnectorWatchState::Active => StoreWatchState::Active,
        ConnectorWatchState::Paused => StoreWatchState::Paused,
        _ => {
            return Err(invalid_cmd(
                cmd.command_id,
                "ConfigureWatch n'accepte que les états active ou paused",
            ));
        }
    };

    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let actor_ref = session.actor_ref.clone();
    let client_kind = session.client_kind;
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        let id_gen = Arc::clone(&store.config().id_generator);
        let consumer_ver = store.config().consumer_version.clone();
        let retention_days = store.config().default_receipt_retention_days;
        let scope_json = serde_json::to_string(&Value::Object(payload.scope))?;
        let acc_id = payload.connector_account_id;
        let poll_interval_s = payload.poll_interval_s;

        store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            configure_watch_tx(
                tx,
                id_gen.as_ref(),
                &consumer_ver,
                retention_days,
                now,
                client_kind,
                &actor_ref,
                &actor_id,
                &cmd_clone,
                wire_digest,
                &acc_id,
                &scope_json,
                poll_interval_s,
                desired_state,
            )
        })
    })
    .await
    .map_err(|_| internal_ipc_error("ConfigureWatch interrompu", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            1,
            &[],
        )
        .await;
    }
    Ok(receipt)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Transaction atomique ConfigureWatch (garde daemon, idempotence, upsert, événement, reçu)"
)]
fn configure_watch_tx(
    tx: &rusqlite::Transaction<'_>,
    id_gen: &dyn unleash_domain::IdGeneratorPort,
    consumer_ver: &str,
    retention_days: u32,
    now: TimestampMs,
    client_kind: unleash_protocol::ClientKind,
    actor_ref: &str,
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    wire_digest: Sha256Digest,
    connector_account_id: &str,
    scope_json: &str,
    poll_interval_s: u32,
    desired_state: StoreWatchState,
) -> Result<(CommandReceipt, bool), StoreError> {
    let daemon = check_daemon_guard_conn(tx, cmd, &[connector_account_id])?;
    if let Some(replay) =
        check_direct_replay_tx(tx, actor_id, cmd, wire_digest, daemon.authority_generation)?
    {
        return Ok((replay.receipt, false));
    }
    ensure_active_user_principal_tx(tx, client_kind, actor_ref, actor_id, now)?;
    let _ = ensure_active_account_sql(tx, connector_account_id)?;

    let watch_id = cmd.aggregate_id.to_string();
    let next_rev = upsert_watch_row_tx(
        tx,
        now,
        cmd,
        &watch_id,
        connector_account_id,
        scope_json,
        poll_interval_s,
        desired_state,
    )?;

    let receipt_id = ReceiptId::from_uuid(id_gen.new_uuid());
    let seq = insert_direct_event_and_outbox_tx(
        tx,
        &daemon,
        consumer_ver,
        now,
        id_gen.new_uuid(),
        actor_ref,
        actor_id,
        cmd,
        receipt_id,
        DirectEventParams {
            aggregate_type: "connector_watch",
            aggregate_id: &watch_id,
            aggregate_revision: next_rev,
            event_ordinal: 0,
            event_type: "ConnectorWatchConfigured",
            project_id: None,
            sensitivity: "project",
            payload: &json!({
                "watch_id": watch_id,
                "connector_account_id": connector_account_id,
                "poll_interval_s": poll_interval_s,
                "state": desired_state.as_str(),
            }),
            outbox_destinations: &["clients"],
        },
    )?;
    let receipt = insert_direct_receipt_last_tx(
        tx,
        &daemon,
        retention_days,
        now,
        actor_id,
        cmd,
        receipt_id,
        wire_digest,
        cmd.aggregate_id,
        next_rev,
        ReceiptState::Completed,
        Some(seq),
        Some(seq),
        Some(format!("connector-watch:{watch_id}")),
    )?;
    Ok((receipt, true))
}

#[expect(
    clippy::too_many_arguments,
    reason = "Upsert strict d'une surveillance connecteur préservant curseur et compteurs"
)]
fn upsert_watch_row_tx(
    tx: &rusqlite::Transaction<'_>,
    now: TimestampMs,
    cmd: &CommandEnvelope,
    watch_id: &str,
    connector_account_id: &str,
    scope_json: &str,
    poll_interval_s: u32,
    desired_state: StoreWatchState,
) -> Result<Revision, StoreError> {
    let existing: Option<(String, Option<String>, Option<i64>, Option<String>, i64)> = tx
        .query_row(
            "SELECT connector_account_id, provider_cursor, last_poll_at_ms, last_error_code, revision
               FROM connector_watches
              WHERE watch_id = ?1",
            [watch_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;

    let Some((existing_acc, provider_cursor, last_poll_ms, last_error_code, rev_i64)) = existing
    else {
        if cmd.expected_revision != Revision::INITIAL {
            return Err(StoreError::RevisionConflict {
                current_revision: Revision::INITIAL,
                expected_revision: cmd.expected_revision,
                command_id: Some(cmd.command_id),
            });
        }
        tx.execute(
            "INSERT INTO connector_watches(
                watch_id, connector_account_id, scope_json, provider_cursor, poll_interval_s,
                state, last_poll_at_ms, last_error_code, revision, updated_at_ms
             ) VALUES(?1, ?2, ?3, NULL, ?4, ?5, NULL, NULL, 1, ?6)",
            params![
                watch_id,
                connector_account_id,
                scope_json,
                i64::from(poll_interval_s),
                desired_state.as_str(),
                now.as_i64(),
            ],
        )?;
        return Ok(Revision::new(1));
    };

    if existing_acc != connector_account_id {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: String::from("un watch ne peut pas être réaffecté à un autre compte"),
        });
    }
    let cur_rev = parse_db_revision(rev_i64, "connector_watches.revision")?;
    if cur_rev != cmd.expected_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: cur_rev,
            expected_revision: cmd.expected_revision,
            command_id: Some(cmd.command_id),
        });
    }
    let next_rev = cur_rev.next();
    let next_rev_i64 = i64::try_from(next_rev.as_u64())
        .map_err(|_| StoreError::InvariantViolation(String::from("watch revision overflow")))?;
    tx.execute(
        "UPDATE connector_watches
            SET scope_json = ?1,
                provider_cursor = ?2,
                poll_interval_s = ?3,
                state = ?4,
                last_poll_at_ms = ?5,
                last_error_code = ?6,
                revision = ?7,
                updated_at_ms = ?8
          WHERE watch_id = ?9",
        params![
            scope_json,
            provider_cursor,
            i64::from(poll_interval_s),
            desired_state.as_str(),
            last_poll_ms,
            last_error_code,
            next_rev_i64,
            now.as_i64(),
            watch_id,
        ],
    )?;
    Ok(next_rev)
}

#[expect(
    clippy::too_many_lines,
    reason = "RefreshResource F013 (rejeu, lecture distante DocumentConnector hors transaction SQLite, publication CAS et commit atomique ASTRA-141)"
)]
async fn cmd_refresh_resource(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    preflight_command_guard(&state.store, cmd).await?;
    let payload: RefreshResourcePayload = decode_command_payload(
        cmd,
        "Charge utile RefreshResource invalide ou champs inconnus",
    )?;
    if let Some(ref mode) = payload.mode
        && !matches!(mode.as_str(), "delta_sync" | "snapshot_refresh")
    {
        return Err(invalid_cmd(
            cmd.command_id,
            "mode RefreshResource doit valoir delta_sync ou snapshot_refresh",
        ));
    }
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();
    let runtime = runtime_for_state(state);

    let prep_store = Arc::clone(&store);
    let prep_actor = actor_id.clone();
    let prep_cmd = cmd_clone.clone();
    let prep_payload = payload.clone();
    let prep_allowed = allowed.clone();
    let prep = tokio::task::spawn_blocking(move || {
        prep_store.read_snapshot(|conn, _| {
            let daemon = check_daemon_guard_conn(conn, &prep_cmd, &[])?;
            if let Some(replayed) = check_refresh_resource_replay_conn(
                conn,
                &prep_actor,
                &prep_cmd,
                &prep_payload,
                prep_allowed.as_ref(),
                daemon.authority_generation,
            )? {
                return Ok(RefreshPrep::Replayed(replayed));
            }
            let target =
                resolve_refresh_target_conn(conn, &prep_payload, &prep_cmd, prep_allowed.as_ref())?;
            let account = ensure_active_account_sql(conn, &target.resource.connector_account_id)?;
            let _ = check_daemon_guard_conn(
                conn,
                &prep_cmd,
                &[
                    target.resource.connector_account_id.as_str(),
                    target.resource.resource_id.as_str(),
                ],
            )?;
            Ok(RefreshPrep::Execute {
                target: Box::new(target),
                account,
            })
        })
    })
    .await
    .map_err(|_| internal_ipc_error("RefreshResource interrompu", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    let (mut target_res, account) = match prep {
        RefreshPrep::Replayed(r) => return Ok(r),
        RefreshPrep::Execute { target, account } => (*target, account),
    };

    // ASTRA-141 : si un adaptateur DocumentConnector est enregistré pour ce fournisseur, exécuter
    // la lecture distante (get_metadata + read_document) HORS transaction SQLite, conserver la
    // date précédente en cas de panne et séparer l'horodatage distant de la date locale.
    let mut remote_source_observed = false;
    let mut effective_revision_ref = format!("refresh:{}", cmd_clone.command_id);
    if let Some(connector) = runtime.document_connector_for(target_res.resource.provider_kind) {
        let now_ms = state.store.config().clock.now_ms();
        let root_id = target_res
            .resource
            .parent_refs
            .first()
            .cloned()
            .or_else(|| target_res.resource.container_id.clone())
            .unwrap_or_else(|| target_res.resource.provider_object_id.clone());
        let mut allowed_roots = BTreeSet::new();
        allowed_roots.insert(root_id.clone());
        allowed_roots.insert(target_res.resource.provider_object_id.clone());
        if let Some(ref cid) = target_res.resource.container_id {
            allowed_roots.insert(cid.clone());
        }
        let grant = crate::connector_runtime::build_document_read_grant(
            &account,
            allowed_roots,
            &runtime,
            now_ms,
        )
        .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

        let meta_req = unleash_connectors::DocumentTargetRequest {
            root_id: root_id.clone(),
            document_id: target_res.resource.provider_object_id.clone(),
            container_id: target_res.resource.container_id.clone(),
        };
        let meta = connector
            .get_metadata(&grant, meta_req)
            .await
            .map_err(|err| map_connector_read_err_to_ipc(&err, cmd.command_id))?;

        let read_req = unleash_connectors::ReadDocumentRequest {
            root_id,
            document_id: target_res.resource.provider_object_id.clone(),
            container_id: meta
                .container_id
                .clone()
                .or_else(|| target_res.resource.container_id.clone()),
            expected_revision: meta.remote_revision_or_etag.clone(),
            max_bytes: 16 * 1024 * 1024,
        };
        let doc_payload = connector
            .read_document(&grant, read_req)
            .await
            .map_err(|err| map_connector_read_err_to_ipc(&err, cmd.command_id))?;

        let media = doc_payload
            .metadata
            .mime_type
            .clone()
            .or_else(|| target_res.resource.mime_type.clone())
            .unwrap_or_else(|| "application/octet-stream".to_owned());
        let pub_store = Arc::clone(&store);
        let content_bytes = doc_payload.content;
        let res_owner = target_res.resource.resource_id.clone();
        let (new_hash, new_bytes) = tokio::task::spawn_blocking(move || {
            crate::connector_runtime::publish_connector_document_object(
                &pub_store,
                &content_bytes,
                &media,
                &res_owner,
            )
        })
        .await
        .map_err(|_| {
            internal_ipc_error(
                "Publication CAS RefreshResource interrompue",
                Some(cmd.command_id),
            )
        })?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

        target_res.resource.title = doc_payload.metadata.title;
        target_res.resource.mime_type = doc_payload.metadata.mime_type;
        if let Some(url) = doc_payload.metadata.source_uri {
            target_res.resource.display_url = Some(url);
        }
        target_res.content_hash = new_hash;
        target_res.byte_count = new_bytes;
        target_res.capture_consistency = crate::connector_runtime::map_capture_consistency(
            doc_payload.provenance.capture_consistency,
            !doc_payload.partial_capture_warnings.is_empty(),
        );
        target_res.extraction_version = if doc_payload.partial_capture_warnings.is_empty() {
            format!("remote:{}", doc_payload.provenance.provider)
        } else {
            format!(
                "remote_partial:{}:{}",
                doc_payload.provenance.provider,
                doc_payload.partial_capture_warnings.len()
            )
        };
        target_res.observed_at_ms = doc_payload.provenance.retrieved_at_ms;
        effective_revision_ref = doc_payload
            .metadata
            .remote_revision_or_etag
            .or(doc_payload.provenance.remote_revision_or_etag)
            .or(meta.remote_revision_or_etag)
            .unwrap_or(effective_revision_ref);
        remote_source_observed = true;
    } else if !target_res
        .extraction_version
        .starts_with("local_revalidation:")
    {
        target_res.extraction_version =
            format!("local_revalidation:{}", target_res.extraction_version);
    }

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        let snapshot_id = format!("snap-{}", cmd_clone.command_id);
        let ctx = connector_ctx(&actor_id, &cmd_clone);
        let _res = store.refresh_resource_with_observed_at(
            RefreshResourceRequest {
                command: ctx,
                resource_id: target_res.resource.resource_id,
                connector_account_id: target_res.resource.connector_account_id,
                provider_kind: target_res.resource.provider_kind,
                resource_kind: target_res.resource.resource_kind,
                provider_object_id: target_res.resource.provider_object_id,
                container_id: target_res.resource.container_id,
                title: target_res.resource.title,
                mime_type: target_res.resource.mime_type,
                parent_refs: target_res.resource.parent_refs,
                display_url: target_res.resource.display_url,
                revision_hint: Some(effective_revision_ref.clone()),
                capabilities: target_res.resource.capabilities,
                access_state: target_res.resource.access_state,
                permissions_observed_at_ms: target_res.observed_at_ms,
                snapshot_id,
                revision_ref: effective_revision_ref,
                content_hash: target_res.content_hash,
                extraction_version: target_res.extraction_version,
                capture_consistency: target_res.capture_consistency,
                byte_count: target_res.byte_count,
                evidence_ref: target_res.evidence_ref,
            },
            Some(target_res.observed_at_ms),
            remote_source_observed,
        )?;
        let receipt = read_committed_receipt_conn(&store, &actor_id, cmd_clone.command_id)?;
        Ok::<_, StoreError>((receipt, true))
    })
    .await
    .map_err(|_| internal_ipc_error("RefreshResource interrompu", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            1,
            &[],
        )
        .await;
    }
    Ok(receipt)
}

// ============================================================================
// Helpers locaux F013
// ============================================================================

fn map_connector_read_err_to_ipc(
    err: &unleash_connectors::ConnectorError,
    command_id: unleash_domain::CommandId,
) -> IpcError {
    let (code, reason, retry) = err.to_wire_mapping();
    IpcError::new(code, Some(reason), err.to_string(), retry).with_command_id(command_id)
}

enum RefreshPrep {
    Replayed(CommandReceipt),
    Execute {
        target: Box<ResolvedRefreshTarget>,
        account: StoreAccountRecord,
    },
}

struct ResolvedRefreshTarget {
    resource: ConnectorResourceRecord,
    content_hash: Sha256Digest,
    extraction_version: String,
    capture_consistency: unleash_store::connectors::CaptureConsistency,
    byte_count: u64,
    evidence_ref: Option<unleash_domain::EvidenceId>,
    observed_at_ms: TimestampMs,
}

fn resolve_refresh_target_conn(
    conn: &Connection,
    payload: &RefreshResourcePayload,
    cmd: &CommandEnvelope,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<ResolvedRefreshTarget, StoreError> {
    if let Some(ep) = cmd.project_id
        && allowed.is_some_and(|set| !set.contains(&ep))
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }
    let resource_id = if let Some(rid) = &payload.resource_id {
        if rid.trim().is_empty() {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: String::from("resource_id vide"),
            });
        }
        if let Some(ref req_acc) = payload.connector_account_id {
            let _ = ensure_active_account_sql(conn, req_acc)?;
        }
        ensure_resource_visible_in_scope(conn, rid, allowed, cmd.project_id)?;
        rid.clone()
    } else {
        let acc_id = payload
            .connector_account_id
            .clone()
            .unwrap_or_else(|| cmd.aggregate_id.to_string());
        let _ = ensure_active_account_sql(conn, &acc_id)?;
        let mut stmt = conn.prepare(
            "SELECT resource_id, connector_account_id, provider_kind, resource_kind,
                    provider_object_id, container_id, title, mime_type, parent_refs_json,
                    display_url, revision_hint, capabilities_json, access_state,
                    permissions_observed_at_ms, updated_at_ms
               FROM connector_resources
              WHERE connector_account_id = ?1 AND access_state = 'accessible'
              ORDER BY updated_at_ms DESC, resource_id ASC",
        )?;
        let rows = stmt
            .query_map([&acc_id], map_resource_row_sql)?
            .collect::<Result<Vec<_>, _>>()?;
        let mut chosen: Option<String> = None;
        for row in rows {
            let rec = row?;
            if (allowed.is_none() && cmd.project_id.is_none())
                || is_resource_assigned_to_projects(conn, &rec, allowed, cmd.project_id)?
            {
                chosen = Some(rec.resource_id);
                break;
            }
        }
        chosen.ok_or_else(|| {
            StoreError::EvidenceUnavailable(String::from(
                "aucune ressource locale autorisée à rafraîchir pour ce compte",
            ))
        })?
    };

    let resource = read_resource_sql(conn, &resource_id)?
        .ok_or_else(|| StoreError::NotFound(String::from("ressource connecteur introuvable")))?;
    if resource.access_state == ConnectorResourceAccessState::MissingOrHidden {
        return Err(StoreError::NotFound(String::from(
            "ressource connecteur introuvable",
        )));
    }
    if let Some(ref req_acc) = payload.connector_account_id
        && &resource.connector_account_id != req_acc
    {
        return Err(StoreError::NotFound(String::from(
            "ressource connecteur introuvable",
        )));
    }
    let _ = ensure_active_account_sql(conn, &resource.connector_account_id)?;
    if resource.access_state != ConnectorResourceAccessState::Accessible {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::ConnectorAccessRevoked,
            message: String::from("ressource connecteur inaccessible"),
        });
    }

    let snap = read_latest_snapshot_sql(conn, &resource.resource_id)?.ok_or_else(|| {
        StoreError::EvidenceUnavailable(String::from(
            "aucun snapshot préalable disponible pour rafraîchir la ressource",
        ))
    })?;
    Ok(ResolvedRefreshTarget {
        resource,
        content_hash: snap.content_hash,
        extraction_version: snap.extraction_version,
        capture_consistency: snap.capture_consistency,
        byte_count: snap.byte_count,
        evidence_ref: snap.evidence_ref,
        observed_at_ms: snap.observed_at_ms,
    })
}

fn ensure_resource_visible_in_scope(
    conn: &Connection,
    resource_id: &str,
    allowed: Option<&HashSet<ProjectId>>,
    explicit_project: Option<ProjectId>,
) -> Result<(), StoreError> {
    if let Some(ep) = explicit_project
        && allowed.is_some_and(|set| !set.contains(&ep))
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }
    if allowed.is_none() && explicit_project.is_none() {
        return Ok(());
    }
    let Some(res) = read_resource_sql(conn, resource_id)? else {
        return Err(StoreError::NotFound(String::from(
            "ressource connecteur introuvable",
        )));
    };
    if is_resource_assigned_to_projects(conn, &res, allowed, explicit_project)? {
        Ok(())
    } else {
        Err(StoreError::NotFound(String::from(
            "ressource connecteur introuvable",
        )))
    }
}

fn resource_canonical_path(rec: &ConnectorResourceRecord) -> String {
    match rec.container_id.as_deref() {
        Some(container) if !container.is_empty() => format!("/{container}/{}", rec.title),
        _ => format!("/{}", rec.title),
    }
}

fn match_document_scope(
    rec: &ConnectorResourceRecord,
    scope_json: &str,
) -> Result<bool, StoreError> {
    let val: Value = serde_json::from_str(scope_json).map_err(|e| {
        StoreError::StorageCorrupt(format!(
            "connector_assignments.scope_descriptor_json corrompu : {e}"
        ))
    })?;
    let Some(obj) = val.as_object() else {
        return Err(StoreError::StorageCorrupt(String::from(
            "connector_assignments.scope_descriptor_json doit être un objet",
        )));
    };
    let root = obj
        .get("root")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            StoreError::StorageCorrupt(String::from("scope_descriptor_json.root absent"))
        })?;

    let path = resource_canonical_path(rec);
    let root_norm = root.trim_end_matches('/');
    let root_matches = if root == "/" {
        true
    } else {
        path == root_norm
            || path.starts_with(&format!("{root_norm}/"))
            || rec.container_id.as_deref().is_some_and(|c| {
                let c_slash = format!("/{c}");
                c == root_norm.trim_start_matches('/') || c_slash == root_norm
            })
    };
    if !root_matches {
        return Ok(false);
    }

    if let Some(filters) = obj.get("filters").and_then(Value::as_object) {
        if let Some(arr) = filters.get("containers").and_then(Value::as_array) {
            let list = extract_filter_strings(arr, "containers")?;
            if !list.is_empty()
                && !rec
                    .container_id
                    .as_deref()
                    .is_some_and(|c| list.contains(&c))
            {
                return Ok(false);
            }
        }
        if let Some(arr) = filters.get("resource_kinds").and_then(Value::as_array) {
            let list = extract_filter_strings(arr, "resource_kinds")?;
            if !list.is_empty() && !list.iter().any(|x| x == &rec.resource_kind) {
                return Ok(false);
            }
        }
        if let Some(arr) = filters.get("mime_types").and_then(Value::as_array) {
            let list = extract_filter_strings(arr, "mime_types")?;
            if !list.is_empty() && !rec.mime_type.as_deref().is_some_and(|m| list.contains(&m)) {
                return Ok(false);
            }
        }
        let include_arr = filters
            .get("include_prefixes")
            .or_else(|| filters.get("prefixes"))
            .and_then(Value::as_array);
        if let Some(arr) = include_arr {
            let list = extract_filter_strings(arr, "include_prefixes")?;
            if !list.is_empty()
                && !list
                    .iter()
                    .any(|pfx| path.starts_with(pfx) || rec.title.starts_with(pfx))
            {
                return Ok(false);
            }
        }
        if let Some(arr) = filters.get("exclude_prefixes").and_then(Value::as_array) {
            let list = extract_filter_strings(arr, "exclude_prefixes")?;
            if list
                .iter()
                .any(|pfx| path.starts_with(pfx) || rec.title.starts_with(pfx))
            {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn extract_filter_strings<'a>(arr: &'a [Value], field: &str) -> Result<Vec<&'a str>, StoreError> {
    let mut out = Vec::with_capacity(arr.len());
    for v in arr {
        let s = v.as_str().ok_or_else(|| {
            StoreError::StorageCorrupt(format!("filtre document_scope.{field} non textuel"))
        })?;
        out.push(s);
    }
    Ok(out)
}

fn is_resource_assigned_to_projects(
    conn: &Connection,
    rec: &ConnectorResourceRecord,
    allowed: Option<&HashSet<ProjectId>>,
    explicit_project: Option<ProjectId>,
) -> Result<bool, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT owner_type, owner_id, target_kind, scope_descriptor_json
           FROM connector_assignments
          WHERE state = 'active'
            AND (
                (target_kind = 'resource' AND resource_id = ?1)
                OR (target_kind = 'document_scope' AND connector_account_id = ?2)
            )",
    )?;
    let rows = stmt
        .query_map(params![rec.resource_id, rec.connector_account_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (owner_type_raw, owner_id, target_kind, scope_desc_opt) in rows {
        if target_kind == "document_scope" {
            let Some(ref scope_json) = scope_desc_opt else {
                return Err(StoreError::StorageCorrupt(String::from(
                    "document_scope sans scope_descriptor_json",
                )));
            };
            if !match_document_scope(rec, scope_json)? {
                continue;
            }
        }
        let ot = parse_wire_owner_type(&owner_type_raw)?;
        if let Some(pid) = resolve_existing_owner_project_id_sql(conn, ot, &owner_id)? {
            let allowed_ok = allowed.is_none_or(|set| set.contains(&pid));
            let explicit_ok = explicit_project.is_none_or(|p| p == pid);
            if allowed_ok && explicit_ok {
                return Ok(true);
            }
        } else if is_repository_owner_visible_to_scope(
            conn,
            ot,
            &owner_id,
            explicit_project,
            allowed,
        )? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn enforce_owner_scope_sql(
    conn: &Connection,
    owner_type: ConnectorOwnerType,
    owner_id: &str,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Option<ProjectId>, StoreError> {
    if let Some(ep) = explicit_project
        && let Some(set) = allowed
        && !set.contains(&ep)
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }
    let resolved = resolve_client_owner_project_id_sql(conn, owner_type, owner_id)?;
    match resolved {
        OwnerScopeResolution::Project(pid) => {
            if explicit_project.is_some_and(|ep| ep != pid)
                || allowed.is_some_and(|set| !set.contains(&pid))
            {
                return Err(StoreError::NotFound(String::from(
                    "entité cible d'affectation introuvable",
                )));
            }
            Ok(Some(pid))
        }
        OwnerScopeResolution::RepositoryProjects(pids) => {
            if let Some(ep) = explicit_project {
                if !pids.contains(&ep) {
                    return Err(StoreError::NotFound(String::from(
                        "entité cible d'affectation introuvable",
                    )));
                }
                return Ok(Some(ep));
            }
            if let Some(set) = allowed {
                let visible = pids.iter().find(|p| set.contains(p)).copied();
                let Some(found) = visible else {
                    return Err(StoreError::NotFound(String::from(
                        "entité cible d'affectation introuvable",
                    )));
                };
                return Ok(Some(found));
            }
            Ok(pids.into_iter().next())
        }
        OwnerScopeResolution::Global => {
            if explicit_project.is_some() || allowed.is_some() {
                return Err(StoreError::ScopeDenied {
                    reason: Some(ReasonCode::AccessDenied),
                    message: String::from("Affectation globale interdite sous portée restreinte"),
                });
            }
            Ok(None)
        }
    }
}

enum OwnerScopeResolution {
    Project(ProjectId),
    RepositoryProjects(BTreeSet<ProjectId>),
    Global,
}

fn parse_db_project_id(raw: &str, column: &str) -> Result<ProjectId, StoreError> {
    raw.parse::<ProjectId>()
        .map_err(|_| StoreError::StorageCorrupt(format!("{column} invalide en base")))
}

fn parse_db_revision(raw: i64, column: &str) -> Result<Revision, StoreError> {
    u64::try_from(raw)
        .map(Revision::new)
        .map_err(|_| StoreError::StorageCorrupt(format!("{column} négative en base")))
}

fn resolve_client_owner_project_id_sql(
    conn: &Connection,
    owner_type: ConnectorOwnerType,
    owner_id: &str,
) -> Result<OwnerScopeResolution, StoreError> {
    let trimmed = owner_id.trim();
    if trimmed.is_empty() {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: String::from("owner_id vide"),
        });
    }
    match owner_type {
        ConnectorOwnerType::Project => {
            let pid: ProjectId = trimmed.parse().map_err(|_| StoreError::InvalidArgument {
                reason: None,
                message: String::from("owner_id projet UUID invalide"),
            })?;
            let exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM projects WHERE project_id = ?1)",
                [pid.to_string()],
                |r| r.get(0),
            )?;
            if !exists {
                return Err(StoreError::NotFound(String::from(
                    "entité cible d'affectation introuvable",
                )));
            }
            Ok(OwnerScopeResolution::Project(pid))
        }
        ConnectorOwnerType::Mission => {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT project_id FROM missions WHERE mission_id = ?1",
                    [trimmed],
                    |r| r.get(0),
                )
                .optional()?;
            let pid_str = raw.ok_or_else(|| {
                StoreError::NotFound(String::from("entité cible d'affectation introuvable"))
            })?;
            Ok(OwnerScopeResolution::Project(parse_db_project_id(
                &pid_str,
                "missions.project_id",
            )?))
        }
        ConnectorOwnerType::Run => {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT m.project_id
                       FROM workflow_runs r
                       JOIN missions m ON m.mission_id = r.mission_id
                      WHERE r.run_id = ?1",
                    [trimmed],
                    |r| r.get(0),
                )
                .optional()?;
            let pid_str = raw.ok_or_else(|| {
                StoreError::NotFound(String::from("entité cible d'affectation introuvable"))
            })?;
            Ok(OwnerScopeResolution::Project(parse_db_project_id(
                &pid_str,
                "missions.project_id",
            )?))
        }
        ConnectorOwnerType::Agent => {
            let raw: Option<Option<String>> = conn
                .query_row(
                    "SELECT project_id FROM agents WHERE agent_id = ?1",
                    [trimmed],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(pid_opt) = raw else {
                return Err(StoreError::NotFound(String::from(
                    "entité cible d'affectation introuvable",
                )));
            };
            match pid_opt {
                Some(s) => Ok(OwnerScopeResolution::Project(parse_db_project_id(
                    &s,
                    "agents.project_id",
                )?)),
                None => Ok(OwnerScopeResolution::Global),
            }
        }
        ConnectorOwnerType::Role | ConnectorOwnerType::Skill => {
            let entry_kind = if owner_type == ConnectorOwnerType::Role {
                "role"
            } else {
                "skill"
            };
            resolve_registry_owner_scope_sql(conn, entry_kind, trimmed)
        }
        ConnectorOwnerType::Workflow => resolve_workflow_owner_scope_sql(conn, trimmed),
        _ => Err(StoreError::InvalidArgument {
            reason: None,
            message: String::from("owner_type connecteur non supporté"),
        }),
    }
}

fn resolve_workflow_owner_scope_sql(
    conn: &Connection,
    trimmed: &str,
) -> Result<OwnerScopeResolution, StoreError> {
    let wf_row: Option<Option<String>> = conn
        .query_row(
            "SELECT publication_project_id FROM workflow_versions WHERE workflow_version_id = ?1",
            [trimmed],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(pid_opt) = wf_row {
        return match pid_opt {
            Some(s) => Ok(OwnerScopeResolution::Project(parse_db_project_id(
                &s,
                "workflow_versions.publication_project_id",
            )?)),
            None => Ok(OwnerScopeResolution::Global),
        };
    }
    let auto_row: Option<(String, String)> = conn
        .query_row(
            "SELECT rv.scope_kind, rv.scope_owner_key
               FROM automation_versions av
               JOIN registry_versions rv ON rv.registry_version_id = av.registry_version_id
              WHERE av.automation_version_id = ?1",
            [trimmed],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((sk, owner)) = auto_row {
        return resolve_registry_tuple_scope_sql(conn, &sk, &owner);
    }
    resolve_registry_owner_scope_sql(conn, "automation", trimmed)
}

fn resolve_registry_owner_scope_sql(
    conn: &Connection,
    entry_kind: &str,
    owner_id: &str,
) -> Result<OwnerScopeResolution, StoreError> {
    let parsed_uuid = Uuid::parse_str(owner_id).ok();
    let mut stmt = conn.prepare(
        "SELECT registry_version_id, scope_kind, scope_owner_key
           FROM registry_versions
          WHERE entry_kind = ?1",
    )?;
    let ver_rows = stmt
        .query_map([entry_kind], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (rvid, sk, owner) in ver_rows {
        if rvid == owner_id || parsed_uuid.is_some_and(|u| deterministic_version_uuid(&rvid) == u) {
            return resolve_registry_tuple_scope_sql(conn, &sk, &owner);
        }
    }

    let mut entry_stmt = conn.prepare(
        "SELECT scope_kind, scope_owner_key
           FROM registry_entries
          WHERE entry_kind = ?1 AND entry_id = ?2
          ORDER BY CASE scope_kind WHEN 'project' THEN 0 WHEN 'repository' THEN 1 ELSE 2 END ASC",
    )?;
    let entry_rows = entry_stmt
        .query_map(params![entry_kind, owner_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    if let Some((sk, owner)) = entry_rows.into_iter().next() {
        return resolve_registry_tuple_scope_sql(conn, &sk, &owner);
    }

    Err(StoreError::NotFound(String::from(
        "entité cible d'affectation introuvable",
    )))
}

fn resolve_registry_tuple_scope_sql(
    conn: &Connection,
    scope_kind: &str,
    scope_owner_key: &str,
) -> Result<OwnerScopeResolution, StoreError> {
    match scope_kind {
        "global" => Ok(OwnerScopeResolution::Global),
        "project" => Ok(OwnerScopeResolution::Project(parse_db_project_id(
            scope_owner_key,
            "registry.scope_owner_key",
        )?)),
        "repository" => {
            let pids = resolve_repository_project_ids_conn(conn, scope_owner_key)?;
            Ok(OwnerScopeResolution::RepositoryProjects(pids))
        }
        other => Err(StoreError::StorageCorrupt(format!(
            "scope_kind inconnu en base : {other}"
        ))),
    }
}

fn resolve_repository_project_ids_conn(
    conn: &Connection,
    repo_id: &str,
) -> Result<BTreeSet<ProjectId>, StoreError> {
    let mut stmt = conn.prepare("SELECT project_id, repositories_json FROM projects")?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut found = BTreeSet::new();
    for (pid_raw, repos_json) in rows {
        let pid = parse_db_project_id(&pid_raw, "projects.project_id")?;
        let repos: Vec<Value> = serde_json::from_str(&repos_json).map_err(|e| {
            StoreError::StorageCorrupt(format!("projects.repositories_json corrompu : {e}"))
        })?;
        let matches = repos.iter().any(|entry| {
            entry
                .get("repo_id")
                .or_else(|| entry.get("id"))
                .and_then(Value::as_str)
                == Some(repo_id)
        });
        if matches {
            found.insert(pid);
        }
    }
    Ok(found)
}

fn resolve_existing_owner_project_id_sql(
    conn: &Connection,
    owner_type: ConnectorOwnerType,
    owner_id: &str,
) -> Result<Option<ProjectId>, StoreError> {
    match resolve_client_owner_project_id_sql(conn, owner_type, owner_id) {
        Ok(OwnerScopeResolution::Project(pid)) => Ok(Some(pid)),
        Ok(OwnerScopeResolution::RepositoryProjects(_) | OwnerScopeResolution::Global)
        | Err(StoreError::NotFound(_)) => Ok(None),
        Err(err) => Err(err),
    }
}

fn is_repository_owner_visible_to_scope(
    conn: &Connection,
    owner_type: ConnectorOwnerType,
    owner_id: &str,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<bool, StoreError> {
    match resolve_client_owner_project_id_sql(conn, owner_type, owner_id) {
        Ok(OwnerScopeResolution::RepositoryProjects(pids)) => Ok(pids.iter().any(|p| {
            explicit_project.is_none_or(|ep| ep == *p) && allowed.is_none_or(|set| set.contains(p))
        })),
        Ok(OwnerScopeResolution::Global) => Ok(explicit_project.is_none() && allowed.is_none()),
        Ok(OwnerScopeResolution::Project(_)) | Err(StoreError::NotFound(_)) => Ok(false),
        Err(err) => Err(err),
    }
}

fn resolve_single_active_account_conn(conn: &Connection) -> Result<String, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT connector_account_id FROM connector_accounts
          WHERE state = 'active'
          ORDER BY created_at_ms ASC, connector_account_id ASC
          LIMIT 2",
    )?;
    let ids = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    match ids.as_slice() {
        [] => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::ConnectorAuthRequired,
            message: String::from("aucun compte connecteur actif disponible"),
        }),
        [only] => Ok(only.clone()),
        _ => Err(StoreError::InvalidArgument {
            reason: None,
            message: String::from(
                "plusieurs comptes connecteurs actifs : préciser connector_account_id",
            ),
        }),
    }
}

fn ensure_active_account_sql(
    conn: &Connection,
    account_id: &str,
) -> Result<StoreAccountRecord, StoreError> {
    let account = read_connector_account_sql(conn, account_id)?
        .ok_or_else(|| StoreError::NotFound(String::from("compte connecteur introuvable")))?;
    match account.state {
        StoreAccountState::Active => Ok(account),
        StoreAccountState::AccessRevoked => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::ConnectorAccessRevoked,
            message: String::from("accès révoqué sur le compte connecteur"),
        }),
        StoreAccountState::AccessUnverified => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::ConnectorAccessUnverified,
            message: String::from("accès non vérifié sur le compte connecteur"),
        }),
        StoreAccountState::IdentityMismatch => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::AccountIdentityMismatch,
            message: String::from("identité divergente sur le compte connecteur"),
        }),
        StoreAccountState::AuthRequired | StoreAccountState::Disconnected => {
            Err(StoreError::CapabilityDenied {
                reason: ReasonCode::ConnectorAuthRequired,
                message: String::from("compte connecteur non actif"),
            })
        }
    }
}

fn ensure_bound_secret_ref_tx(
    conn: &Connection,
    secret_ref_id: &str,
    target_account_id: &str,
) -> Result<(), StoreError> {
    let row: Option<(String, String, String, String, String)> = conn
        .query_row(
            "SELECT status, namespace, purpose, target_kind, target_id
               FROM secret_references
              WHERE secret_ref_id = ?1",
            [secret_ref_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((status, namespace, purpose, target_kind, target_id)) = row else {
        return Err(StoreError::NotFound(String::from(
            "référence de secret introuvable",
        )));
    };
    if status != "active" {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::SecretAccessDenied,
            message: String::from("référence de secret inactive ou révoquée"),
        });
    }
    if namespace != "connectors" || purpose != "connector_auth" || target_kind != "connector" {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::SecretAccessDenied,
            message: String::from(
                "référence de secret incompatible avec l'authentification d'un connecteur",
            ),
        });
    }
    if target_id != target_account_id {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::SecretAccessDenied,
            message: String::from("référence de secret liée à un autre compte connecteur"),
        });
    }
    let already_bound: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM connector_accounts
             WHERE secret_ref_id = ?1
               AND connector_account_id != ?2
               AND state != 'disconnected'
         )",
        params![secret_ref_id, target_account_id],
        |r| r.get(0),
    )?;
    if already_bound {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::SecretAccessDenied,
            message: String::from("référence de secret déjà rattachée à un autre compte actif"),
        });
    }
    Ok(())
}

fn validate_page_size_query(page_size: Option<u32>) -> Result<(), IpcError> {
    if let Some(limit) = page_size
        && (limit == 0 || limit > MAX_CONNECTOR_PAGE_SIZE)
    {
        return Err(invalid_projection());
    }
    Ok(())
}

fn connector_ctx(actor_id: &ActorId, cmd: &CommandEnvelope) -> ConnectorCommandContext {
    ConnectorCommandContext {
        actor_id: actor_id.clone(),
        command_id: cmd.command_id,
        request_id: cmd.request_id,
        authority_generation: cmd.authority_generation,
    }
}

fn parse_or_derive_uuid(raw: &str) -> Uuid {
    Uuid::parse_str(raw.trim()).unwrap_or_else(|_| derive_uuid(Uuid::NAMESPACE_OID, raw))
}

fn resolve_client_profile(
    payload: &ConnectAccountPayload,
) -> Result<StoreClientProfile, StoreError> {
    match payload.client_profile {
        Some(p) => wire_to_store_client_profile(p),
        None => {
            if payload.secret_ref_id.is_some() || payload.auth_mode.as_deref() == Some("secret_ref")
            {
                Ok(StoreClientProfile::InternalToken)
            } else {
                Ok(StoreClientProfile::OvptOfficial)
            }
        }
    }
}

// ============================================================================
// Lectures SQL directes et conversions Store <-> Protocol DTOs fermés
// ============================================================================

fn read_connector_account_sql(
    conn: &Connection,
    account_id: &str,
) -> Result<Option<StoreAccountRecord>, StoreError> {
    conn.query_row(
        "SELECT connector_account_id, provider_kind, client_profile, profile_ref,
                principal_issuer, principal_subject_type, principal_subject_id,
                tenant_or_workspace_id, binding_digest, auth_generation, secret_ref_id,
                consented_scopes_json, state, revision, created_at_ms, updated_at_ms
           FROM connector_accounts
          WHERE connector_account_id = ?1",
        [account_id],
        |row| {
            let connector_account_id: String = row.get(0)?;
            let provider_str: String = row.get(1)?;
            let client_str: String = row.get(2)?;
            let profile_ref: Option<String> = row.get(3)?;
            let principal_issuer: String = row.get(4)?;
            let subject_type_str: String = row.get(5)?;
            let principal_subject_id: String = row.get(6)?;
            let tenant_or_workspace_id: Option<String> = row.get(7)?;
            let binding_digest: String = row.get(8)?;
            let auth_gen_i64: i64 = row.get(9)?;
            let secret_ref_id: Option<String> = row.get(10)?;
            let scopes_json: String = row.get(11)?;
            let state_str: String = row.get(12)?;
            let rev_i64: i64 = row.get(13)?;
            let created_ms: i64 = row.get(14)?;
            let updated_ms: i64 = row.get(15)?;
            Ok((|| {
                let auth_generation = u64::try_from(auth_gen_i64).map_err(|_| {
                    StoreError::StorageCorrupt(String::from(
                        "connector_accounts.auth_generation négative",
                    ))
                })?;
                let consented_scopes: Vec<String> =
                    serde_json::from_str(&scopes_json).map_err(|e| {
                        StoreError::StorageCorrupt(format!(
                            "connector_accounts.consented_scopes_json corrompu : {e}"
                        ))
                    })?;
                let revision = parse_db_revision(rev_i64, "connector_accounts.revision")?;
                Ok(StoreAccountRecord {
                    connector_account_id,
                    provider_kind: parse_store_provider(&provider_str)?,
                    client_profile: parse_store_client_profile(&client_str)?,
                    profile_ref,
                    principal_binding: ProviderPrincipalBinding {
                        principal_issuer,
                        principal_subject_type: parse_subject_type(&subject_type_str)?,
                        principal_subject_id,
                        tenant_or_workspace_id,
                    },
                    binding_digest,
                    auth_generation,
                    secret_ref_id,
                    consented_scopes,
                    state: parse_store_account_state(&state_str)?,
                    revision,
                    created_at_ms: TimestampMs::new(created_ms),
                    updated_at_ms: TimestampMs::new(updated_ms),
                })
            })())
        },
    )
    .optional()?
    .transpose()
}

fn read_connection_sql(
    conn: &Connection,
    connection_id: &str,
) -> Result<Option<ConnectorConnectionRecord>, StoreError> {
    conn.query_row(
        "SELECT connection_id, connector_account_id, provider_kind, client_profile, profile_ref,
                requested_scopes_json, state, consent_url, remediation_json, failure_reason_code,
                command_receipt_id, expires_at_ms, created_by_actor, revision, created_at_ms,
                updated_at_ms
           FROM connector_account_connections
          WHERE connection_id = ?1",
        [connection_id],
        |row| {
            let connection_id: String = row.get(0)?;
            let connector_account_id: Option<String> = row.get(1)?;
            let provider_str: String = row.get(2)?;
            let client_str: String = row.get(3)?;
            let profile_ref: Option<String> = row.get(4)?;
            let scopes_json: String = row.get(5)?;
            let state_str: String = row.get(6)?;
            let consent_url: Option<String> = row.get(7)?;
            let remediation_raw: Option<String> = row.get(8)?;
            let failure_reason_code: Option<String> = row.get(9)?;
            let receipt_raw: Option<String> = row.get(10)?;
            let expires_ms: i64 = row.get(11)?;
            let created_by_actor: String = row.get(12)?;
            let rev_i64: i64 = row.get(13)?;
            let created_ms: i64 = row.get(14)?;
            let updated_ms: i64 = row.get(15)?;
            Ok((|| {
                let requested_scopes: Vec<String> =
                    serde_json::from_str(&scopes_json).map_err(|e| {
                        StoreError::StorageCorrupt(format!(
                            "connector_account_connections.requested_scopes_json corrompu : {e}"
                        ))
                    })?;
                let remediation = remediation_raw
                    .as_deref()
                    .map(|s| {
                        serde_json::from_str(s).map_err(|e| {
                            StoreError::StorageCorrupt(format!(
                                "connector_account_connections.remediation_json corrompu : {e}"
                            ))
                        })
                    })
                    .transpose()?;
                let command_receipt_id = receipt_raw
                    .as_deref()
                    .map(|s| {
                        s.parse::<ReceiptId>().map_err(|_| {
                            StoreError::StorageCorrupt(String::from(
                                "connector_account_connections.command_receipt_id invalide",
                            ))
                        })
                    })
                    .transpose()?;
                let revision =
                    parse_db_revision(rev_i64, "connector_account_connections.revision")?;
                Ok(ConnectorConnectionRecord {
                    connection_id,
                    connector_account_id,
                    provider_kind: parse_store_provider(&provider_str)?,
                    client_profile: parse_store_client_profile(&client_str)?,
                    profile_ref,
                    requested_scopes,
                    state: parse_store_connection_state(&state_str)?,
                    consent_url,
                    remediation,
                    failure_reason_code,
                    command_receipt_id,
                    expires_at_ms: TimestampMs::new(expires_ms),
                    created_by_actor,
                    revision,
                    created_at_ms: TimestampMs::new(created_ms),
                    updated_at_ms: TimestampMs::new(updated_ms),
                })
            })())
        },
    )
    .optional()?
    .transpose()
}

fn map_resource_row_sql(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<ConnectorResourceRecord, StoreError>> {
    let resource_id: String = row.get(0)?;
    let connector_account_id: String = row.get(1)?;
    let provider_str: String = row.get(2)?;
    let resource_kind: String = row.get(3)?;
    let provider_object_id: String = row.get(4)?;
    let container_id: Option<String> = row.get(5)?;
    let title: String = row.get(6)?;
    let mime_type: Option<String> = row.get(7)?;
    let parent_refs_json: String = row.get(8)?;
    let display_url: Option<String> = row.get(9)?;
    let revision_hint: Option<String> = row.get(10)?;
    let capabilities_json: String = row.get(11)?;
    let access_str: String = row.get(12)?;
    let perm_obs_ms: i64 = row.get(13)?;
    let updated_ms: i64 = row.get(14)?;
    Ok((|| {
        let parent_refs: Vec<String> = serde_json::from_str(&parent_refs_json).map_err(|e| {
            StoreError::StorageCorrupt(format!(
                "connector_resources.parent_refs_json corrompu : {e}"
            ))
        })?;
        let capabilities: Vec<String> = serde_json::from_str(&capabilities_json).map_err(|e| {
            StoreError::StorageCorrupt(format!(
                "connector_resources.capabilities_json corrompu : {e}"
            ))
        })?;
        Ok(ConnectorResourceRecord {
            resource_id,
            connector_account_id,
            provider_kind: parse_store_provider(&provider_str)?,
            resource_kind,
            provider_object_id,
            container_id,
            title,
            mime_type,
            parent_refs,
            display_url,
            revision_hint,
            capabilities,
            access_state: parse_resource_access_state(&access_str)?,
            permissions_observed_at_ms: TimestampMs::new(perm_obs_ms),
            updated_at_ms: TimestampMs::new(updated_ms),
        })
    })())
}

fn read_resource_sql(
    conn: &Connection,
    resource_id: &str,
) -> Result<Option<ConnectorResourceRecord>, StoreError> {
    conn.query_row(
        "SELECT resource_id, connector_account_id, provider_kind, resource_kind,
                provider_object_id, container_id, title, mime_type, parent_refs_json,
                display_url, revision_hint, capabilities_json, access_state,
                permissions_observed_at_ms, updated_at_ms
           FROM connector_resources
          WHERE resource_id = ?1",
        [resource_id],
        map_resource_row_sql,
    )
    .optional()?
    .transpose()
}

fn read_latest_snapshot_sql(
    conn: &Connection,
    resource_id: &str,
) -> Result<Option<ConnectorResourceSnapshotRecord>, StoreError> {
    conn.query_row(
        "SELECT snapshot_id, resource_id, connector_account_id, auth_generation, revision_ref,
                content_hash, extraction_version, capture_consistency, byte_count, evidence_ref,
                observed_at_ms
           FROM connector_resource_snapshots
          WHERE resource_id = ?1
          ORDER BY observed_at_ms DESC, snapshot_id DESC
          LIMIT 1",
        [resource_id],
        |row| {
            let snapshot_id: String = row.get(0)?;
            let resource_id: String = row.get(1)?;
            let connector_account_id: String = row.get(2)?;
            let auth_gen_i64: i64 = row.get(3)?;
            let revision_ref: String = row.get(4)?;
            let content_hash_raw: String = row.get(5)?;
            let extraction_version: String = row.get(6)?;
            let consistency_str: String = row.get(7)?;
            let byte_count_i64: i64 = row.get(8)?;
            let evidence_raw: Option<String> = row.get(9)?;
            let observed_ms: i64 = row.get(10)?;
            Ok((|| {
                let auth_generation = u64::try_from(auth_gen_i64).map_err(|_| {
                    StoreError::StorageCorrupt(String::from(
                        "connector_resource_snapshots.auth_generation négative",
                    ))
                })?;
                let byte_count = u64::try_from(byte_count_i64).map_err(|_| {
                    StoreError::StorageCorrupt(String::from(
                        "connector_resource_snapshots.byte_count négatif",
                    ))
                })?;
                let content_hash: Sha256Digest = content_hash_raw.parse().map_err(|_| {
                    StoreError::StorageCorrupt(String::from(
                        "connector_resource_snapshots.content_hash invalide",
                    ))
                })?;
                let evidence_ref = evidence_raw
                    .as_deref()
                    .map(|s| {
                        s.parse::<unleash_domain::EvidenceId>().map_err(|_| {
                            StoreError::StorageCorrupt(String::from(
                                "connector_resource_snapshots.evidence_ref invalide",
                            ))
                        })
                    })
                    .transpose()?;
                Ok(ConnectorResourceSnapshotRecord {
                    snapshot_id,
                    resource_id,
                    connector_account_id,
                    auth_generation,
                    revision_ref,
                    content_hash,
                    extraction_version,
                    capture_consistency: parse_consistency(&consistency_str)?,
                    byte_count,
                    evidence_ref,
                    observed_at_ms: TimestampMs::new(observed_ms),
                })
            })())
        },
    )
    .optional()?
    .transpose()
}

fn store_account_to_wire(acc: &StoreAccountRecord) -> ConnectorAccountProjection {
    let scope = if acc.consented_scopes.is_empty() {
        String::from("none")
    } else {
        acc.consented_scopes.join(", ")
    };
    ConnectorAccountProjection {
        account_id: acc.connector_account_id.clone(),
        provider: store_to_wire_provider(acc.provider_kind),
        client_profile: store_to_wire_client_profile(acc.client_profile),
        profile_ref: acc.profile_ref.clone(),
        principal_issuer: acc.principal_binding.principal_issuer.clone(),
        principal_subject_type: acc
            .principal_binding
            .principal_subject_type
            .as_str()
            .to_owned(),
        principal_subject_id: acc.principal_binding.principal_subject_id.clone(),
        tenant_or_workspace_id: acc.principal_binding.tenant_or_workspace_id.clone(),
        binding_digest: acc.binding_digest.clone(),
        auth_generation: acc.auth_generation,
        secret_ref_id: acc.secret_ref_id.clone(),
        consented_scopes: acc.consented_scopes.clone(),
        scope,
        status: store_to_wire_account_state(acc.state),
        revision: acc.revision.as_u64(),
        created_at_ms: acc.created_at_ms.as_i64(),
        updated_at_ms: acc.updated_at_ms.as_i64(),
    }
}

fn store_connection_to_wire(c: &ConnectorConnectionRecord) -> AccountConnectionProjection {
    AccountConnectionProjection {
        connection_id: c.connection_id.clone(),
        connector_account_id: c.connector_account_id.clone(),
        provider_kind: store_to_wire_provider(c.provider_kind),
        client_profile: store_to_wire_client_profile(c.client_profile),
        profile_ref: c.profile_ref.clone(),
        requested_scopes: c.requested_scopes.clone(),
        state: store_to_wire_connection_state(c.state),
        consent_url: c.consent_url.clone(),
        remediation: c.remediation.clone(),
        failure_reason_code: c.failure_reason_code.clone(),
        command_receipt_id: c.command_receipt_id,
        expires_at_ms: c.expires_at_ms.as_i64(),
        created_by_actor: c.created_by_actor.clone(),
        revision: c.revision.as_u64(),
        created_at_ms: c.created_at_ms.as_i64(),
        updated_at_ms: c.updated_at_ms.as_i64(),
    }
}

fn store_resource_to_wire(
    rec: &ConnectorResourceRecord,
    snap: Option<&ConnectorResourceSnapshotRecord>,
) -> ConnectorResourceProjection {
    let path = resource_canonical_path(rec);
    ConnectorResourceProjection {
        resource_id: rec.resource_id.clone(),
        connector_account_id: rec.connector_account_id.clone(),
        provider_kind: store_to_wire_provider(rec.provider_kind),
        resource_kind: rec.resource_kind.clone(),
        provider_object_id: rec.provider_object_id.clone(),
        container_id: rec.container_id.clone(),
        title: rec.title.clone(),
        path,
        mime_type: rec.mime_type.clone(),
        parent_refs: rec.parent_refs.clone(),
        display_url: rec.display_url.clone(),
        revision_hint: rec.revision_hint.clone(),
        capabilities: rec.capabilities.clone(),
        access_state: store_to_wire_resource_access(rec.access_state),
        latest_snapshot: snap.map(store_snapshot_to_wire),
        permissions_observed_at_ms: rec.permissions_observed_at_ms.as_i64(),
        updated_at_ms: rec.updated_at_ms.as_i64(),
    }
}

fn store_snapshot_to_wire(
    snap: &ConnectorResourceSnapshotRecord,
) -> ConnectorResourceSnapshotProjection {
    ConnectorResourceSnapshotProjection {
        snapshot_id: snap.snapshot_id.clone(),
        resource_id: snap.resource_id.clone(),
        connector_account_id: snap.connector_account_id.clone(),
        auth_generation: snap.auth_generation,
        revision_ref: snap.revision_ref.clone(),
        content_hash: snap.content_hash,
        extraction_version: snap.extraction_version.clone(),
        capture_consistency: store_to_wire_consistency(snap.capture_consistency),
        byte_count: snap.byte_count,
        evidence_ref: snap.evidence_ref,
        observed_at_ms: snap.observed_at_ms.as_i64(),
    }
}

fn wire_to_store_provider(kind: ConnectorProviderKind) -> Result<StoreProviderKind, StoreError> {
    match kind {
        ConnectorProviderKind::GoogleDrive => Ok(StoreProviderKind::GoogleDrive),
        ConnectorProviderKind::MicrosoftGraph => Ok(StoreProviderKind::MicrosoftGraph),
        ConnectorProviderKind::Notion => Ok(StoreProviderKind::Notion),
        ConnectorProviderKind::Mcp => Ok(StoreProviderKind::Mcp),
        _ => Err(StoreError::InvalidArgument {
            reason: None,
            message: String::from("fournisseur connecteur non supporté"),
        }),
    }
}

const fn store_to_wire_provider(kind: StoreProviderKind) -> ConnectorProviderKind {
    match kind {
        StoreProviderKind::GoogleDrive => ConnectorProviderKind::GoogleDrive,
        StoreProviderKind::MicrosoftGraph => ConnectorProviderKind::MicrosoftGraph,
        StoreProviderKind::Notion => ConnectorProviderKind::Notion,
        StoreProviderKind::Mcp => ConnectorProviderKind::Mcp,
    }
}

fn wire_to_store_client_profile(
    profile: ConnectorClientProfile,
) -> Result<StoreClientProfile, StoreError> {
    match profile {
        ConnectorClientProfile::OvptOfficial => Ok(StoreClientProfile::OvptOfficial),
        ConnectorClientProfile::BringYourOwn => Ok(StoreClientProfile::BringYourOwn),
        ConnectorClientProfile::InternalToken => Ok(StoreClientProfile::InternalToken),
        _ => Err(StoreError::InvalidArgument {
            reason: None,
            message: String::from("profil client connecteur inconnu"),
        }),
    }
}

const fn store_to_wire_client_profile(profile: StoreClientProfile) -> ConnectorClientProfile {
    match profile {
        StoreClientProfile::OvptOfficial => ConnectorClientProfile::OvptOfficial,
        StoreClientProfile::BringYourOwn => ConnectorClientProfile::BringYourOwn,
        StoreClientProfile::InternalToken => ConnectorClientProfile::InternalToken,
    }
}

fn wire_to_store_account_state(
    state: ConnectorAccountState,
) -> Result<StoreAccountState, StoreError> {
    match state {
        ConnectorAccountState::Active => Ok(StoreAccountState::Active),
        ConnectorAccountState::AuthRequired => Ok(StoreAccountState::AuthRequired),
        ConnectorAccountState::AccessRevoked => Ok(StoreAccountState::AccessRevoked),
        ConnectorAccountState::AccessUnverified => Ok(StoreAccountState::AccessUnverified),
        ConnectorAccountState::IdentityMismatch => Ok(StoreAccountState::IdentityMismatch),
        ConnectorAccountState::Disconnected => Ok(StoreAccountState::Disconnected),
        _ => Err(StoreError::InvalidArgument {
            reason: None,
            message: String::from("état de compte connecteur inconnu"),
        }),
    }
}

const fn store_to_wire_account_state(state: StoreAccountState) -> ConnectorAccountState {
    match state {
        StoreAccountState::Active => ConnectorAccountState::Active,
        StoreAccountState::AuthRequired => ConnectorAccountState::AuthRequired,
        StoreAccountState::AccessRevoked => ConnectorAccountState::AccessRevoked,
        StoreAccountState::AccessUnverified => ConnectorAccountState::AccessUnverified,
        StoreAccountState::IdentityMismatch => ConnectorAccountState::IdentityMismatch,
        StoreAccountState::Disconnected => ConnectorAccountState::Disconnected,
    }
}

const fn store_to_wire_connection_state(state: ConnectorConnectionState) -> AccountConnectionState {
    match state {
        ConnectorConnectionState::Pending => AccountConnectionState::Pending,
        ConnectorConnectionState::UserActionRequired => AccountConnectionState::UserActionRequired,
        ConnectorConnectionState::Connected => AccountConnectionState::Connected,
        ConnectorConnectionState::Cancelled => AccountConnectionState::Cancelled,
        ConnectorConnectionState::Expired => AccountConnectionState::Expired,
        ConnectorConnectionState::Failed => AccountConnectionState::Failed,
    }
}

const fn store_to_wire_resource_access(state: ConnectorResourceAccessState) -> ResourceAccessState {
    match state {
        ConnectorResourceAccessState::Accessible => ResourceAccessState::Accessible,
        ConnectorResourceAccessState::Revoked => ResourceAccessState::Revoked,
        ConnectorResourceAccessState::Unverified => ResourceAccessState::Unverified,
        ConnectorResourceAccessState::MissingOrHidden => ResourceAccessState::MissingOrHidden,
    }
}

const fn store_to_wire_consistency(
    consistency: unleash_store::connectors::CaptureConsistency,
) -> CaptureConsistency {
    match consistency {
        unleash_store::connectors::CaptureConsistency::ImmutableVersionCoherent => {
            CaptureConsistency::ImmutableVersionCoherent
        }
        unleash_store::connectors::CaptureConsistency::Unverified => CaptureConsistency::Unverified,
        unleash_store::connectors::CaptureConsistency::Inconsistent => {
            CaptureConsistency::Inconsistent
        }
    }
}

fn resolve_document_scope_owner(
    cmd: &CommandEnvelope,
    owner_type: ConnectorOwnerType,
    owner_id: Option<&str>,
) -> Result<String, IpcError> {
    match owner_id {
        Some(id) if !id.trim().is_empty() => Ok(id.to_owned()),
        _ if owner_type == ConnectorOwnerType::Project => cmd
            .project_id
            .ok_or_else(|| {
                invalid_cmd(
                    cmd.command_id,
                    "owner_id ou project_id requis pour AssignDocumentScope",
                )
            })
            .map(|pid| pid.to_string()),
        _ => Err(invalid_cmd(
            cmd.command_id,
            "owner_id explicite requis pour ce owner_type",
        )),
    }
}

fn wire_to_store_owner(owner: ConnectorOwnerType) -> Result<StoreOwnerType, StoreError> {
    match owner {
        ConnectorOwnerType::Project => Ok(StoreOwnerType::Project),
        ConnectorOwnerType::Mission => Ok(StoreOwnerType::Mission),
        ConnectorOwnerType::Agent => Ok(StoreOwnerType::Agent),
        ConnectorOwnerType::Run => Ok(StoreOwnerType::Run),
        ConnectorOwnerType::Role => Ok(StoreOwnerType::Role),
        ConnectorOwnerType::Skill => Ok(StoreOwnerType::Skill),
        ConnectorOwnerType::Workflow => Ok(StoreOwnerType::Workflow),
        _ => Err(StoreError::InvalidArgument {
            reason: None,
            message: String::from("owner_type connecteur inconnu"),
        }),
    }
}

fn wire_to_store_access_mode(mode: ConnectorAccessMode) -> Result<StoreAccessMode, StoreError> {
    match mode {
        ConnectorAccessMode::ReadOnly => Ok(StoreAccessMode::ReadOnly),
        ConnectorAccessMode::ReadSnapshotPinned => Ok(StoreAccessMode::ReadSnapshotPinned),
        _ => Err(StoreError::InvalidArgument {
            reason: None,
            message: String::from("access_mode inconnu"),
        }),
    }
}

fn wire_to_store_revision_policy(
    policy: RevisionPolicy,
) -> Result<StoreRevisionPolicy, StoreError> {
    match policy {
        RevisionPolicy::LatestAtActivation => Ok(StoreRevisionPolicy::LatestAtActivation),
        RevisionPolicy::PinnedRevision => Ok(StoreRevisionPolicy::PinnedRevision),
        _ => Err(StoreError::InvalidArgument {
            reason: None,
            message: String::from("revision_policy inconnu"),
        }),
    }
}

fn parse_wire_owner_type(raw: &str) -> Result<ConnectorOwnerType, StoreError> {
    match raw {
        "project" => Ok(ConnectorOwnerType::Project),
        "mission" => Ok(ConnectorOwnerType::Mission),
        "agent" => Ok(ConnectorOwnerType::Agent),
        "run" => Ok(ConnectorOwnerType::Run),
        "role" => Ok(ConnectorOwnerType::Role),
        "skill" => Ok(ConnectorOwnerType::Skill),
        "workflow" => Ok(ConnectorOwnerType::Workflow),
        other => Err(StoreError::StorageCorrupt(format!(
            "connector_assignments.owner_type inconnu : {other}"
        ))),
    }
}

fn parse_store_provider(raw: &str) -> Result<StoreProviderKind, StoreError> {
    match raw {
        "google_drive" => Ok(StoreProviderKind::GoogleDrive),
        "microsoft_graph" => Ok(StoreProviderKind::MicrosoftGraph),
        "notion" => Ok(StoreProviderKind::Notion),
        "mcp" => Ok(StoreProviderKind::Mcp),
        other => Err(StoreError::StorageCorrupt(format!(
            "provider_kind inconnu : {other}"
        ))),
    }
}

fn parse_store_client_profile(raw: &str) -> Result<StoreClientProfile, StoreError> {
    match raw {
        "ovpt_official" => Ok(StoreClientProfile::OvptOfficial),
        "bring_your_own" => Ok(StoreClientProfile::BringYourOwn),
        "internal_token" => Ok(StoreClientProfile::InternalToken),
        other => Err(StoreError::StorageCorrupt(format!(
            "client_profile inconnu : {other}"
        ))),
    }
}

fn parse_subject_type(raw: &str) -> Result<PrincipalSubjectType, StoreError> {
    match raw {
        "user" => Ok(PrincipalSubjectType::User),
        "integration" => Ok(PrincipalSubjectType::Integration),
        "service" => Ok(PrincipalSubjectType::Service),
        other => Err(StoreError::StorageCorrupt(format!(
            "principal_subject_type inconnu : {other}"
        ))),
    }
}

fn parse_store_account_state(raw: &str) -> Result<StoreAccountState, StoreError> {
    match raw {
        "active" => Ok(StoreAccountState::Active),
        "auth_required" => Ok(StoreAccountState::AuthRequired),
        "access_revoked" => Ok(StoreAccountState::AccessRevoked),
        "access_unverified" => Ok(StoreAccountState::AccessUnverified),
        "identity_mismatch" => Ok(StoreAccountState::IdentityMismatch),
        "disconnected" => Ok(StoreAccountState::Disconnected),
        other => Err(StoreError::StorageCorrupt(format!(
            "connector_accounts.state inconnu : {other}"
        ))),
    }
}

fn parse_store_connection_state(raw: &str) -> Result<ConnectorConnectionState, StoreError> {
    match raw {
        "pending" => Ok(ConnectorConnectionState::Pending),
        "user_action_required" => Ok(ConnectorConnectionState::UserActionRequired),
        "connected" => Ok(ConnectorConnectionState::Connected),
        "cancelled" => Ok(ConnectorConnectionState::Cancelled),
        "expired" => Ok(ConnectorConnectionState::Expired),
        "failed" => Ok(ConnectorConnectionState::Failed),
        other => Err(StoreError::StorageCorrupt(format!(
            "connector_account_connections.state inconnu : {other}"
        ))),
    }
}

fn parse_resource_access_state(raw: &str) -> Result<ConnectorResourceAccessState, StoreError> {
    match raw {
        "accessible" => Ok(ConnectorResourceAccessState::Accessible),
        "revoked" => Ok(ConnectorResourceAccessState::Revoked),
        "unverified" => Ok(ConnectorResourceAccessState::Unverified),
        "missing_or_hidden" => Ok(ConnectorResourceAccessState::MissingOrHidden),
        other => Err(StoreError::StorageCorrupt(format!(
            "connector_resources.access_state inconnu : {other}"
        ))),
    }
}

fn parse_consistency(
    raw: &str,
) -> Result<unleash_store::connectors::CaptureConsistency, StoreError> {
    match raw {
        "immutable_version_coherent" => {
            Ok(unleash_store::connectors::CaptureConsistency::ImmutableVersionCoherent)
        }
        "unverified" => Ok(unleash_store::connectors::CaptureConsistency::Unverified),
        "inconsistent" => Ok(unleash_store::connectors::CaptureConsistency::Inconsistent),
        other => Err(StoreError::StorageCorrupt(format!(
            "capture_consistency inconnu : {other}"
        ))),
    }
}

fn check_test_account_replay_conn(
    conn: &Connection,
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    account_id: &str,
    payload: &TestConnectorAccountPayload,
    expected_auth_gen: unleash_domain::AuthorityGeneration,
) -> Result<Option<CommandReceipt>, StoreError> {
    let Some(meta) = lookup_verified_command_receipt_meta_conn(
        conn,
        actor_id,
        cmd,
        expected_auth_gen,
        Some(account_id),
    )?
    else {
        return Ok(None);
    };
    let Some(seq) = meta.last_event_seq else {
        return Err(StoreError::StorageCorrupt(String::from(
            "command_receipts.last_event_seq absent pour TestConnectorAccount",
        )));
    };
    let ev_json: String = conn.query_row(
        "SELECT payload_json FROM events WHERE sequence = ?1",
        [seq],
        |r| r.get(0),
    )?;
    let ev_val: Value = serde_json::from_str(&ev_json).map_err(|e| {
        StoreError::StorageCorrupt(format!("events.payload_json corrompu au rejeu : {e}"))
    })?;
    let outcome = match ev_val.get("state").and_then(Value::as_str) {
        Some("active") => ConnectorAccountTestOutcome::Active,
        Some("access_revoked") => ConnectorAccountTestOutcome::AccessRevoked,
        Some("auth_required") => ConnectorAccountTestOutcome::AuthRequired,
        Some("access_unverified") => ConnectorAccountTestOutcome::AccessUnverified,
        Some("identity_mismatch") => ConnectorAccountTestOutcome::IdentityMismatch,
        other => {
            return Err(StoreError::StorageCorrupt(format!(
                "état d'événement TestConnectorAccount invalide au rejeu : {other:?}"
            )));
        }
    };
    if let Some(exp_prov) = payload.provider {
        let account = read_connector_account_sql(conn, account_id)?.ok_or_else(|| {
            StoreError::StorageCorrupt(String::from("compte connecteur absent au rejeu"))
        })?;
        if wire_to_store_provider(exp_prov)? != account.provider_kind {
            return Err(StoreError::IdempotencyConflict {
                command_id: cmd.command_id,
            });
        }
    }
    let verification: Option<AttributedAccountVerification> =
        serde_json::from_value(ev_val.get("verification").cloned().unwrap_or(Value::Null))
            .map_err(|e| {
                StoreError::StorageCorrupt(format!(
                    "verification TestConnectorAccount invalide au rejeu : {e}"
                ))
            })?;
    let detail: Option<String> = serde_json::from_value(
        ev_val.get("detail").cloned().unwrap_or(Value::Null),
    )
    .map_err(|e| {
        StoreError::StorageCorrupt(format!(
            "detail TestConnectorAccount invalide au rejeu : {e}"
        ))
    })?;
    let req = TestConnectorAccountAttributedRequest {
        command: connector_ctx(actor_id, cmd),
        connector_account_id: account_id.to_owned(),
        expected_revision: cmd.expected_revision,
        outcome,
        verification,
        auth_mode: payload.auth_mode.clone(),
        detail,
    };
    let digest = compute_store_request_digest("TestConnectorAccount", &req, true)?;
    finalize_verified_replay_receipt(cmd.command_id, meta, digest).map(Some)
}

struct CommittedRefreshSnapRow {
    resource_id: String,
    account_id: String,
    revision_ref: String,
    content_hash: String,
    extraction_version: String,
    capture_consistency: String,
    byte_count: i64,
    evidence_ref: Option<String>,
    observed_at_ms: i64,
}

fn read_refresh_replay_snapshot_conn(
    conn: &Connection,
    snap_id: &str,
) -> Result<CommittedRefreshSnapRow, StoreError> {
    let row: Option<CommittedRefreshSnapRow> = conn
        .query_row(
            "SELECT resource_id, connector_account_id, revision_ref, content_hash,
                    extraction_version, capture_consistency, byte_count, evidence_ref,
                    observed_at_ms
               FROM connector_resource_snapshots
              WHERE snapshot_id = ?1",
            [snap_id],
            |r| {
                Ok(CommittedRefreshSnapRow {
                    resource_id: r.get(0)?,
                    account_id: r.get(1)?,
                    revision_ref: r.get(2)?,
                    content_hash: r.get(3)?,
                    extraction_version: r.get(4)?,
                    capture_consistency: r.get(5)?,
                    byte_count: r.get(6)?,
                    evidence_ref: r.get(7)?,
                    observed_at_ms: r.get(8)?,
                })
            },
        )
        .optional()?;
    row.ok_or_else(|| {
        StoreError::StorageCorrupt(String::from("snapshot RefreshResource absent au rejeu"))
    })
}

fn build_refresh_replay_request_conn(
    conn: &Connection,
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    snap_id: String,
    row: CommittedRefreshSnapRow,
) -> Result<RefreshResourceRequest, StoreError> {
    let observed_at_ms = TimestampMs::new(row.observed_at_ms);
    let resource = read_resource_sql(conn, &row.resource_id)?.ok_or_else(|| {
        StoreError::StorageCorrupt(String::from("ressource connecteur absente au rejeu"))
    })?;
    if resource.connector_account_id != row.account_id {
        return Err(StoreError::StorageCorrupt(String::from(
            "compte connecteur divergent sur ressource au rejeu",
        )));
    }
    let content_hash: Sha256Digest = row.content_hash.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("snapshot.content_hash invalide au rejeu"))
    })?;
    let byte_count = u64::try_from(row.byte_count).map_err(|_| {
        StoreError::StorageCorrupt(String::from("snapshot.byte_count négatif au rejeu"))
    })?;
    let evidence_ref = row
        .evidence_ref
        .as_deref()
        .map(|s| {
            s.parse::<unleash_domain::EvidenceId>().map_err(|_| {
                StoreError::StorageCorrupt(String::from("snapshot.evidence_ref invalide au rejeu"))
            })
        })
        .transpose()?;
    let revision_ref = row.revision_ref;
    Ok(RefreshResourceRequest {
        command: connector_ctx(actor_id, cmd),
        resource_id: row.resource_id,
        connector_account_id: row.account_id,
        provider_kind: resource.provider_kind,
        resource_kind: resource.resource_kind,
        provider_object_id: resource.provider_object_id,
        container_id: resource.container_id,
        title: resource.title,
        mime_type: resource.mime_type,
        parent_refs: resource.parent_refs,
        display_url: resource.display_url,
        revision_hint: Some(revision_ref.clone()),
        capabilities: resource.capabilities,
        access_state: resource.access_state,
        permissions_observed_at_ms: observed_at_ms,
        snapshot_id: snap_id,
        revision_ref,
        content_hash,
        extraction_version: row.extraction_version,
        capture_consistency: parse_consistency(&row.capture_consistency)?,
        byte_count,
        evidence_ref,
    })
}

fn check_refresh_resource_replay_conn(
    conn: &Connection,
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    payload: &RefreshResourcePayload,
    allowed: Option<&HashSet<ProjectId>>,
    expected_auth_gen: unleash_domain::AuthorityGeneration,
) -> Result<Option<CommandReceipt>, StoreError> {
    if let Some(ep) = cmd.project_id
        && allowed.is_some_and(|set| !set.contains(&ep))
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }
    let Some(meta) = lookup_verified_command_receipt_meta_conn(
        conn,
        actor_id,
        cmd,
        expected_auth_gen,
        payload.resource_id.as_deref(),
    )?
    else {
        return Ok(None);
    };
    let snap_id = format!("snap-{}", cmd.command_id);
    let expected_ref = format!("connector-snapshot:{snap_id}");
    let row = read_refresh_replay_snapshot_conn(conn, &snap_id)?;
    let agg_ok = meta.stored_aggregate_id == row.resource_id;
    let result_ref_matches = meta.result_ref.as_deref() == Some(expected_ref.as_str());
    let resource_matches = payload
        .resource_id
        .as_deref()
        .is_none_or(|r| r == row.resource_id);
    let acc_ok = payload
        .connector_account_id
        .as_deref()
        .is_none_or(|a| a == row.account_id);
    let default_acc_ok = !(payload.resource_id.is_none()
        && payload.connector_account_id.is_none()
        && cmd.aggregate_id.to_string() != row.account_id);
    if !agg_ok || !result_ref_matches || !resource_matches || !acc_ok || !default_acc_ok {
        return Err(StoreError::IdempotencyConflict {
            command_id: cmd.command_id,
        });
    }
    let _ = check_daemon_guard_conn(conn, cmd, &[&row.account_id, &row.resource_id])?;
    let req = build_refresh_replay_request_conn(conn, actor_id, cmd, snap_id, row)?;
    let digest = compute_store_request_digest("RefreshResource", &req, true)?;
    finalize_verified_replay_receipt(cmd.command_id, meta, digest).map(Some)
}

// SPDX-License-Identifier: Apache-2.0
//! Handlers IPC pour les connecteurs documentaires F013 (16 opérations : 7 requêtes, 9 commandes).
//!
//! ## Garanties sécurité
//! - Aucun jeton d'accès, `refresh_token`, `client_secret` ou `code_verifier` n'est jamais exposé ni
//!   persisté : seule une référence opaque active vers `secret_references` est admise.
//! - Toute ressource `missing_or_hidden`, `revoked`, `unverified` ou portée par un compte inactif
//!   est masquée ou refusée sans divulgation d'existence.
//! - `DisconnectAccount` révoque en cascade les affectations actives (`access_revoked`), met en
//!   pause les veilles actives et révoque localement (et marque en attente distante si demandé) la
//!   référence de secret associée dans la même fenêtre transactionnelle.

use std::collections::HashSet;
use std::sync::Arc;

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use unleash_domain::{
    ActorId, CommandId, ProjectId, ReceiptId, Revision, Sequence, Sha256Digest, StreamId,
    TimestampMs,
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
    CommandEnvelope, CommandReceipt, ErrorCode, EventCursor, IpcError, QueryEnvelope,
    QueryResponse, ReasonCode, RetryClass, canonical_sha256, canonicalize_to_vec,
};
use unleash_store::connectors::{
    AssignDocumentScopeRequest, AssignResourceRequest, BrowseResourcesQuery as StoreBrowseQuery,
    CancelAccountConnectionRequest, CompleteAccountConnectionRequest, ConfigureWatchRequest,
    ConnectAccountRequest, ConnectorAccessMode as StoreAccessMode,
    ConnectorAccountRecord as StoreAccountRecord, ConnectorAccountState as StoreAccountState,
    ConnectorAccountTestOutcome, ConnectorClientProfile as StoreClientProfile,
    ConnectorCommandContext, ConnectorConnectionInitialState, ConnectorConnectionRecord,
    ConnectorConnectionState, ConnectorOwnerType as StoreOwnerType,
    ConnectorProviderKind as StoreProviderKind, ConnectorResourceAccessState,
    ConnectorResourceRecord, ConnectorResourceSnapshotRecord,
    ConnectorRevisionPolicy as StoreRevisionPolicy, ConnectorWatchState as StoreWatchState,
    DisconnectAccountRequest, ListConnectorAccountsQuery as StoreListAccountsQuery,
    MAX_CONNECTOR_PAGE_SIZE, MAX_WATCH_POLL_INTERVAL_S, MIN_WATCH_POLL_INTERVAL_S,
    PrincipalSubjectType, ProviderPrincipalBinding, RefreshResourceRequest,
    RemoveAssignmentRequest, SearchResourcesQuery as StoreSearchQuery, TestConnectorAccountRequest,
};
use unleash_store::{
    PrepareObjectRequest, PublishObjectReferenceRequest, StoreError, UnleashStore, WriteCriticality,
};
use uuid::Uuid;

use crate::auth::AuthenticatedSession;
use crate::error::store_error_to_ipc_error;

use super::{
    DaemonRuntimeState, DispatchRequest, DispatchResponse, access_denied_projection,
    decode_command_payload, decode_query_payload, internal_ipc_error, invalid_projection,
    publish_committed_events_ordered, query_projection_response,
};

const DEFAULT_PAGE_SIZE: u32 = 50;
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
            let record = read_connector_account_sql(conn, &account_id)?
                .ok_or_else(|| StoreError::NotFound("compte connecteur".to_owned()))?;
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
            read_connection_sql(conn, &conn_id)?
                .ok_or_else(|| StoreError::NotFound("connexion connecteur".to_owned()))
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

    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store = Arc::clone(&state.store);
    let page = tokio::task::spawn_blocking(move || {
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
            None => store.read_snapshot(|conn, _| resolve_single_active_account_conn(conn))?,
        };
        let raw_page = store.browse_resources(StoreBrowseQuery {
            connector_account_id: account_id,
            container_id: input.container_id,
            parent_ref: input.path,
            limit: input.page_size,
            opaque_cursor: input.opaque_cursor,
        })?;
        enrich_and_filter_resource_page(
            &store,
            raw_page.items,
            raw_page.opaque_next_cursor,
            raw_page.watermark,
            allowed.as_ref(),
            explicit_project,
        )
    })
    .await
    .map_err(|_| internal_ipc_error("Navigation des ressources connecteur interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(
        query.request_id,
        unleash_store::SnapshotProjection {
            value: BrowseResourcesResponse {
                items: page.0,
                next_cursor: page.1,
            },
            cursor: page.2,
        },
    )
}

async fn query_search_resources(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let input: WireSearchResourcesQuery = decode_query_payload(query)?;
    validate_page_size_query(input.page_size)?;
    ensure_query_project_scope(session, query.project_id)?;

    let allowed = session.allowed_projects.clone();
    let explicit_project = query.project_id;
    let store = Arc::clone(&state.store);
    let page = tokio::task::spawn_blocking(move || {
        let raw_page = store.search_resources(StoreSearchQuery {
            connector_account_id: input.connector_account_id,
            provider_kind: None,
            resource_kind: input.resource_kind,
            query: input.query.unwrap_or_default(),
            limit: input.page_size,
            opaque_cursor: input.opaque_cursor,
        })?;
        enrich_and_filter_resource_page(
            &store,
            raw_page.items,
            raw_page.opaque_next_cursor,
            raw_page.watermark,
            allowed.as_ref(),
            explicit_project,
        )
    })
    .await
    .map_err(|_| internal_ipc_error("Recherche des ressources connecteur interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    query_projection_response(
        query.request_id,
        unleash_store::SnapshotProjection {
            value: SearchResourcesResponse {
                items: page.0,
                next_cursor: page.1,
            },
            cursor: page.2,
        },
    )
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
            return Err(StoreError::NotFound("ressource connecteur".to_owned()));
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
        let (preview_text, truncated) = if preview.object_state == "live" {
            let bytes = store.read_verified_object_bytes(preview.snapshot.content_hash)?;
            let slice_len = bytes.len().min(max_bytes);
            let slice = bytes.get(..slice_len).unwrap_or(&[]);
            (
                Some(String::from_utf8_lossy(slice).into_owned()),
                bytes.len() > max_bytes,
            )
        } else {
            (None, false)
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

#[expect(
    clippy::too_many_lines,
    reason = "Orchestration atomique ConnectAccount (OAuth PKCE ou liaison directe secret_ref active + idempotence)"
)]
async fn cmd_connect_account(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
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
    let wire_digest = compute_wire_digest(cmd)?;

    let store = Arc::clone(&state.store);
    let cmd_clone = cmd.clone();
    let actor_id = session.actor_id.clone();

    let (receipt, newly_committed, num_events) = tokio::task::spawn_blocking(move || {
        if let Some(replayed) = check_ipc_wire_replay(&store, &actor_id, &cmd_clone, wire_digest)? {
            return Ok::<_, StoreError>((replayed, false, 0));
        }
        let store_provider = wire_to_store_provider(payload.provider)?;
        let client_profile = resolve_client_profile(&payload)?;
        if client_profile == StoreClientProfile::BringYourOwn
            && payload
                .profile_ref
                .as_deref()
                .is_none_or(|p| p.trim().is_empty())
        {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: String::from(
                    "client_profile=bring_your_own exige un profile_ref non vide",
                ),
            });
        }
        if payload.auth_mode.as_deref() == Some("secret_ref") && payload.secret_ref_id.is_none() {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: String::from("auth_mode=secret_ref exige secret_ref_id"),
            });
        }
        let existing_account = match payload.account_id.as_deref() {
            Some(acc_id) => Some(store.get_connector_account(acc_id)?),
            None => None,
        };
        let now_ms = store.read_snapshot(|conn, _| {
            let max_ts: i64 = conn.query_row(
                "SELECT COALESCE(MAX(recorded_at_ms), 0) FROM events",
                [],
                |r| r.get(0),
            )?;
            let sys_now = Utc::now().timestamp_millis();
            Ok(TimestampMs::new(sys_now.max(max_ts)))
        })?;

        let immediate_secret_bind = payload.secret_ref_id.is_some() && payload.pkce != Some(true);
        let connection_id = format!("conn-{}", cmd_clone.aggregate_id);
        let ctx = connector_ctx(&actor_id, &cmd_clone);

        if immediate_secret_bind {
            let secret_ref_id =
                payload
                    .secret_ref_id
                    .clone()
                    .ok_or_else(|| StoreError::InvalidArgument {
                        reason: None,
                        message: String::from("secret_ref_id absent"),
                    })?;
            store.read_snapshot(|conn, _| ensure_active_secret_ref_sql(conn, &secret_ref_id))?;

            let target_account_id = payload
                .account_id
                .clone()
                .unwrap_or_else(|| cmd_clone.aggregate_id.to_string());
            let (existing_conn_rev, expected_acc_rev, principal_binding) =
                store.read_snapshot(|conn, _| {
                    let conn_rev = read_connection_sql(conn, &connection_id)?
                        .map_or(Revision::INITIAL, |c| c.revision);
                    let acc = read_connector_account_sql(conn, &target_account_id)?;
                    let acc_rev = acc.as_ref().map(|a| a.revision);
                    let binding = acc.map_or_else(
                        || {
                            default_secret_principal_binding(
                                store_provider,
                                &target_account_id,
                                &secret_ref_id,
                            )
                        },
                        |a| a.principal_binding,
                    );
                    Ok((conn_rev, acc_rev, binding))
                })?;

            let init_command_id =
                CommandId::from_uuid(derive_uuid(cmd_clone.command_id.as_uuid(), "connect-init"));
            let mut init_ctx = ctx.clone();
            init_ctx.command_id = init_command_id;

            let conn_res = store.connect_account(ConnectAccountRequest {
                command: init_ctx,
                connection_id: connection_id.clone(),
                connector_account_id: existing_account
                    .as_ref()
                    .map(|a| a.connector_account_id.clone()),
                provider_kind: store_provider,
                client_profile,
                profile_ref: payload.profile_ref.clone(),
                requested_scopes: payload.requested_scopes.clone(),
                initial_state: ConnectorConnectionInitialState::Pending,
                consent_url: None,
                remediation: None,
                expires_at_ms: TimestampMs::new(now_ms.as_i64().saturating_add(CONNECTION_TTL_MS)),
                expected_revision: existing_conn_rev,
            })?;

            let consented_scopes = if payload.requested_scopes.is_empty() {
                vec![String::from("read:metadata"), String::from("read:content")]
            } else {
                payload.requested_scopes.clone()
            };
            let _acc_res = store.complete_account_connection(CompleteAccountConnectionRequest {
                command: ctx,
                connection_id,
                connector_account_id: target_account_id,
                expected_connection_revision: conn_res.connection.revision,
                expected_account_revision: expected_acc_rev,
                principal_binding,
                secret_ref_id: Some(secret_ref_id),
                consented_scopes,
            })?;
            let final_receipt =
                record_and_read_committed_receipt(&store, &actor_id, &cmd_clone, wire_digest)?;
            Ok((final_receipt, true, 2))
        } else {
            let consent_url = if payload.pkce == Some(true) {
                Some(format!(
                    "https://oauth.ovpt.invalid/authorize/{}/{}",
                    store_provider.as_str(),
                    connection_id
                ))
            } else {
                None
            };
            let _conn_res = store.connect_account(ConnectAccountRequest {
                command: ctx,
                connection_id,
                connector_account_id: existing_account.map(|a| a.connector_account_id),
                provider_kind: store_provider,
                client_profile,
                profile_ref: payload.profile_ref,
                requested_scopes: payload.requested_scopes,
                initial_state: ConnectorConnectionInitialState::UserActionRequired,
                consent_url,
                remediation: None,
                expires_at_ms: TimestampMs::new(now_ms.as_i64().saturating_add(CONNECTION_TTL_MS)),
                expected_revision: cmd_clone.expected_revision,
            })?;
            let final_receipt =
                record_and_read_committed_receipt(&store, &actor_id, &cmd_clone, wire_digest)?;
            Ok((final_receipt, true, 1))
        }
    })
    .await
    .map_err(|_| {
        internal_ipc_error(
            "ConnectAccount interrompu pendant l'engagement",
            Some(cmd.command_id),
        )
    })?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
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

async fn cmd_cancel_connection(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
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
    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        if let Some(replayed) = check_ipc_wire_replay(&store, &actor_id, &cmd_clone, wire_digest)? {
            return Ok::<_, StoreError>((replayed, false));
        }
        // Compatibilité aussi si connection_id == cmd.aggregate_id.to_string()
        let resolved_conn_id = store.read_snapshot(|conn, _| {
            if read_connection_sql(conn, &connection_id)?.is_some() {
                Ok(connection_id)
            } else {
                Ok(cmd_clone.aggregate_id.to_string())
            }
        })?;
        let ctx = connector_ctx(&actor_id, &cmd_clone);
        let _res = store.cancel_account_connection(CancelAccountConnectionRequest {
            command: ctx,
            connection_id: resolved_conn_id,
            expected_revision: cmd_clone.expected_revision,
            reason_code: payload.reason,
        })?;
        let receipt =
            record_and_read_committed_receipt(&store, &actor_id, &cmd_clone, wire_digest)?;
        Ok((receipt, true))
    })
    .await
    .map_err(|_| internal_ipc_error("CancelAccountConnection interrompu", Some(cmd.command_id)))?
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

async fn cmd_test_account(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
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
    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        if let Some(replayed) = check_ipc_wire_replay(&store, &actor_id, &cmd_clone, wire_digest)? {
            return Ok::<_, StoreError>((replayed, false));
        }
        let outcome = store.read_snapshot(|conn, _| {
            determine_test_account_outcome_sql(conn, &account_id, payload.provider)
        })?;
        let ctx = connector_ctx(&actor_id, &cmd_clone);
        let _res = store.test_connector_account(TestConnectorAccountRequest {
            command: ctx,
            connector_account_id: account_id,
            expected_revision: cmd_clone.expected_revision,
            outcome,
            observed_scopes: None,
            detail: payload.auth_mode,
        })?;
        let receipt =
            record_and_read_committed_receipt(&store, &actor_id, &cmd_clone, wire_digest)?;
        Ok((receipt, true))
    })
    .await
    .map_err(|_| internal_ipc_error("TestConnectorAccount interrompu", Some(cmd.command_id)))?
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
    clippy::too_many_lines,
    reason = "Révocation DisconnectAccount atomique + cascade affectations access_revoked, watches en pause et secret_references"
)]
async fn cmd_disconnect_account(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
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
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed, num_events, end_seq) = tokio::task::spawn_blocking(move || {
        if let Some(replayed) = check_ipc_wire_replay(&store, &actor_id, &cmd_clone, wire_digest)? {
            return Ok::<_, StoreError>((replayed, false, 0, 0));
        }
        let old_secret_ref = store.read_snapshot(|conn, _| {
            let acc = read_connector_account_sql(conn, &account_id)?
                .ok_or_else(|| StoreError::NotFound("compte connecteur".to_owned()))?;
            Ok(acc.secret_ref_id)
        })?;

        let ctx = connector_ctx(&actor_id, &cmd_clone);
        let disc_res = store.disconnect_account(DisconnectAccountRequest {
            command: ctx.clone(),
            connector_account_id: account_id.clone(),
            expected_revision: cmd_clone.expected_revision,
        })?;

        let remote_rev_state = if payload.revocation == Some(RevocationScope::LocalAndRemote) {
            "pending"
        } else {
            "not_applicable"
        };
        let id_gen = Arc::clone(&store.config().id_generator);
        let (last_seq_opt, emitted) =
            store.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
                let mut total_events = 1_usize;
                let mut last_seq_opt: Option<i64> = None;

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
                    let next_rev = u64::try_from(rev_i64).unwrap_or(0).saturating_add(1);
                    let next_rev_i64 = i64::try_from(next_rev).unwrap_or(i64::MAX);
                    tx.execute(
                        "UPDATE connector_assignments
                            SET state = 'access_revoked', revision = ?1, updated_at_ms = ?2
                          WHERE assignment_id = ?3",
                        params![next_rev_i64, now.as_i64(), assignment_id],
                    )?;
                    let seq = insert_command_event_tx(
                        tx,
                        now,
                        id_gen.new_uuid(),
                        &ctx,
                        disc_res.receipt_id,
                        "connector_assignment",
                        &assignment_id,
                        Revision::new(next_rev),
                        "DocumentAccessRevoked",
                        None,
                        &json!({
                            "assignment_id": assignment_id,
                            "connector_account_id": account_id,
                            "state": "access_revoked",
                        }),
                    )?;
                    last_seq_opt = Some(seq);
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
                    let next_rev = u64::try_from(rev_i64).unwrap_or(0).saturating_add(1);
                    let next_rev_i64 = i64::try_from(next_rev).unwrap_or(i64::MAX);
                    tx.execute(
                        "UPDATE connector_watches
                            SET state = 'paused', revision = ?1, updated_at_ms = ?2
                          WHERE watch_id = ?3",
                        params![next_rev_i64, now.as_i64(), watch_id],
                    )?;
                    let seq = insert_command_event_tx(
                        tx,
                        now,
                        id_gen.new_uuid(),
                        &ctx,
                        disc_res.receipt_id,
                        "connector_watch",
                        &watch_id,
                        Revision::new(next_rev),
                        "ConnectorWatchConfigured",
                        None,
                        &json!({
                            "watch_id": watch_id,
                            "connector_account_id": account_id,
                            "state": "paused",
                        }),
                    )?;
                    last_seq_opt = Some(seq);
                    total_events = total_events.saturating_add(1);
                }

                // 3. Révocation locale du secret lié
                if let Some(ref sec_id) = old_secret_ref {
                    tx.execute(
                        "UPDATE secret_references
                            SET status = CASE WHEN status = 'revoked_remote' THEN 'revoked_remote' ELSE 'revoked_local' END,
                                local_revoked_at_ms = COALESCE(local_revoked_at_ms, ?1),
                                remote_revocation_state = CASE
                                    WHEN remote_revocation_state = 'confirmed' THEN 'confirmed'
                                    ELSE ?2
                                END,
                                revision = revision + 1,
                                updated_at_ms = ?1
                          WHERE secret_ref_id = ?3",
                        params![now.as_i64(), remote_rev_state, sec_id],
                    )?;
                }

                Ok((last_seq_opt, total_events))
            })?;
        let final_receipt =
            record_and_read_committed_receipt(&store, &actor_id, &cmd_clone, wire_digest)?;
        let publish_end_seq = last_seq_opt.map_or_else(
            || final_receipt.event_cursor.sequence.as_u64(),
            |s| u64::try_from(s).unwrap_or(0),
        );
        Ok((final_receipt, true, emitted, publish_end_seq))
    })
    .await
    .map_err(|_| internal_ipc_error("DisconnectAccount interrompu", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            end_seq,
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
    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        if let Some(replayed) = check_ipc_wire_replay(&store, &actor_id, &cmd_clone, wire_digest)? {
            return Ok::<_, StoreError>((replayed, false));
        }
        store.read_snapshot(|conn, _| {
            enforce_owner_scope_sql(
                conn,
                payload.owner_type,
                &payload.owner_id,
                cmd_clone.project_id,
                allowed.as_ref(),
            )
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
        let receipt =
            record_and_read_committed_receipt(&store, &actor_id, &cmd_clone, wire_digest)?;
        Ok((receipt, true))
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

    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        if let Some(replayed) = check_ipc_wire_replay(&store, &actor_id, &cmd_clone, wire_digest)? {
            return Ok::<_, StoreError>((replayed, false));
        }
        let account_id = store.read_snapshot(|conn, _| {
            enforce_owner_scope_sql(
                conn,
                owner_type,
                &owner_id,
                cmd_clone.project_id,
                allowed.as_ref(),
            )?;
            match payload.connector_account_id {
                Some(id) => Ok(id),
                None => resolve_single_active_account_conn(conn),
            }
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
        let receipt =
            record_and_read_committed_receipt(&store, &actor_id, &cmd_clone, wire_digest)?;
        Ok((receipt, true))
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
    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        if let Some(replayed) = check_ipc_wire_replay(&store, &actor_id, &cmd_clone, wire_digest)? {
            return Ok::<_, StoreError>((replayed, false));
        }
        store.read_snapshot(|conn, _| {
            let row: Option<(String, String)> = conn
                .query_row(
                    "SELECT owner_type, owner_id FROM connector_assignments WHERE assignment_id = ?1",
                    [&assignment_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((ot_raw, oid)) = row {
                let ot = parse_wire_owner_type(&ot_raw)?;
                enforce_owner_scope_sql(conn, ot, &oid, cmd_clone.project_id, allowed.as_ref())?;
            }
            Ok(())
        })?;
        let ctx = connector_ctx(&actor_id, &cmd_clone);
        let _res = store.remove_assignment(RemoveAssignmentRequest {
            command: ctx,
            assignment_id,
            expected_revision: cmd_clone.expected_revision,
        })?;
        let receipt =
            record_and_read_committed_receipt(&store, &actor_id, &cmd_clone, wire_digest)?;
        Ok((receipt, true))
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
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        if let Some(replayed) = check_ipc_wire_replay(&store, &actor_id, &cmd_clone, wire_digest)? {
            return Ok::<_, StoreError>((replayed, false));
        }
        let watch_id = cmd_clone.aggregate_id.to_string();
        let (provider_cursor, last_poll_at_ms, last_error_code) =
            store.read_snapshot(|conn, _| {
                let row: Option<(Option<String>, Option<i64>, Option<String>)> = conn
                    .query_row(
                        "SELECT provider_cursor, last_poll_at_ms, last_error_code
                       FROM connector_watches WHERE watch_id = ?1",
                        [&watch_id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?;
                Ok(row.unwrap_or((None, None, None)))
            })?;

        let ctx = connector_ctx(&actor_id, &cmd_clone);
        let _res = store.configure_watch(ConfigureWatchRequest {
            command: ctx,
            watch_id,
            connector_account_id: payload.connector_account_id,
            scope: Value::Object(payload.scope),
            provider_cursor,
            poll_interval_s: payload.poll_interval_s,
            state: desired_state,
            last_poll_at_ms: last_poll_at_ms.map(TimestampMs::new),
            last_error_code,
            expected_revision: cmd_clone.expected_revision,
        })?;
        let receipt =
            record_and_read_committed_receipt(&store, &actor_id, &cmd_clone, wire_digest)?;
        Ok((receipt, true))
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

async fn cmd_refresh_resource(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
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
    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        if let Some(replayed) = check_ipc_wire_replay(&store, &actor_id, &cmd_clone, wire_digest)? {
            return Ok::<_, StoreError>((replayed, false));
        }
        let target_res = store.read_snapshot(|conn, _| {
            resolve_refresh_target_conn(conn, &payload, &cmd_clone, allowed.as_ref())
        })?;
        let snapshot_id = format!("snap-{}", cmd_clone.command_id);
        let revision_ref = format!("refresh:{}", cmd_clone.command_id);
        let ctx = connector_ctx(&actor_id, &cmd_clone);
        let _res = store.refresh_resource(RefreshResourceRequest {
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
            revision_hint: Some(revision_ref.clone()),
            capabilities: target_res.resource.capabilities,
            access_state: target_res.resource.access_state,
            permissions_observed_at_ms: target_res.observed_at_ms,
            snapshot_id,
            revision_ref,
            content_hash: target_res.content_hash,
            extraction_version: target_res.extraction_version,
            capture_consistency: target_res.capture_consistency,
            byte_count: target_res.byte_count,
            evidence_ref: target_res.evidence_ref,
        })?;
        let receipt =
            record_and_read_committed_receipt(&store, &actor_id, &cmd_clone, wire_digest)?;
        Ok((receipt, true))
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
    let resource_id = if let Some(rid) = &payload.resource_id {
        if rid.trim().is_empty() {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: String::from("resource_id vide"),
            });
        }
        if let Some(ref req_acc) = payload.connector_account_id {
            ensure_active_account_sql(conn, req_acc)?;
        }
        ensure_resource_visible_in_scope(conn, rid, allowed, cmd.project_id)?;
        rid.clone()
    } else {
        let acc_id = payload
            .connector_account_id
            .clone()
            .unwrap_or_else(|| cmd.aggregate_id.to_string());
        ensure_active_account_sql(conn, &acc_id)?;
        let candidate: Option<String> = conn
            .query_row(
                "SELECT resource_id FROM connector_resources
                  WHERE connector_account_id = ?1 AND access_state = 'accessible'
                  ORDER BY updated_at_ms DESC, resource_id ASC
                  LIMIT 1",
                [&acc_id],
                |r| r.get(0),
            )
            .optional()?;
        let rid = candidate.ok_or_else(|| {
            StoreError::EvidenceUnavailable(String::from(
                "aucune ressource locale capturée à rafraîchir pour ce compte",
            ))
        })?;
        ensure_resource_visible_in_scope(conn, &rid, allowed, cmd.project_id)?;
        rid
    };

    let resource = read_resource_sql(conn, &resource_id)?
        .ok_or_else(|| StoreError::NotFound("ressource connecteur".to_owned()))?;
    if resource.access_state == ConnectorResourceAccessState::MissingOrHidden {
        return Err(StoreError::NotFound("ressource connecteur".to_owned()));
    }
    if let Some(ref req_acc) = payload.connector_account_id
        && &resource.connector_account_id != req_acc
    {
        return Err(StoreError::NotFound("ressource connecteur".to_owned()));
    }
    ensure_active_account_sql(conn, &resource.connector_account_id)?;
    if resource.access_state != ConnectorResourceAccessState::Accessible {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::ConnectorAccessRevoked,
            message: format!(
                "ressource '{}' inaccessible ({})",
                resource.resource_id,
                resource.access_state.as_str()
            ),
        });
    }

    let snap = read_latest_snapshot_sql(conn, &resource.resource_id)?.ok_or_else(|| {
        StoreError::EvidenceUnavailable(format!(
            "aucun snapshot préalable disponible pour rafraîchir '{}'",
            resource.resource_id
        ))
    })?;
    let max_ts: i64 = conn.query_row(
        "SELECT COALESCE(MAX(recorded_at_ms), 0) FROM events",
        [],
        |r| r.get(0),
    )?;
    let now_i64 = Utc::now().timestamp_millis().max(max_ts);
    Ok(ResolvedRefreshTarget {
        resource,
        content_hash: snap.content_hash,
        extraction_version: snap.extraction_version,
        capture_consistency: snap.capture_consistency,
        byte_count: snap.byte_count,
        evidence_ref: snap.evidence_ref,
        observed_at_ms: TimestampMs::new(now_i64),
    })
}

fn enrich_and_filter_resource_page(
    store: &UnleashStore,
    items: Vec<ConnectorResourceRecord>,
    next_cursor: Option<String>,
    watermark: EventCursor,
    allowed: Option<&HashSet<ProjectId>>,
    explicit_project: Option<ProjectId>,
) -> Result<
    (
        Vec<ConnectorResourceProjection>,
        Option<String>,
        EventCursor,
    ),
    StoreError,
> {
    store.read_snapshot(|conn, _| {
        let mut out = Vec::with_capacity(items.len());
        for rec in items {
            if (allowed.is_some() || explicit_project.is_some())
                && !is_resource_assigned_to_projects(
                    conn,
                    &rec.resource_id,
                    &rec.connector_account_id,
                    allowed,
                    explicit_project,
                )?
            {
                continue;
            }
            let snap = read_latest_snapshot_sql(conn, &rec.resource_id)?;
            out.push(store_resource_to_wire(&rec, snap.as_ref()));
        }
        Ok((out, next_cursor, watermark))
    })
}

fn ensure_resource_visible_in_scope(
    conn: &Connection,
    resource_id: &str,
    allowed: Option<&HashSet<ProjectId>>,
    explicit_project: Option<ProjectId>,
) -> Result<(), StoreError> {
    if allowed.is_none() && explicit_project.is_none() {
        return Ok(());
    }
    let Some(res) = read_resource_sql(conn, resource_id)? else {
        return Err(StoreError::NotFound("ressource connecteur".to_owned()));
    };
    if is_resource_assigned_to_projects(
        conn,
        resource_id,
        &res.connector_account_id,
        allowed,
        explicit_project,
    )? {
        Ok(())
    } else {
        Err(StoreError::CapabilityDenied {
            reason: ReasonCode::AccessDenied,
            message: String::from("Ressource connecteur hors du périmètre projet autorisé"),
        })
    }
}

fn is_resource_assigned_to_projects(
    conn: &Connection,
    resource_id: &str,
    account_id: &str,
    allowed: Option<&HashSet<ProjectId>>,
    explicit_project: Option<ProjectId>,
) -> Result<bool, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT owner_type, owner_id
           FROM connector_assignments
          WHERE state = 'active'
            AND (
                (target_kind = 'resource' AND resource_id = ?1)
                OR (target_kind = 'document_scope' AND connector_account_id = ?2)
            )",
    )?;
    let rows = stmt
        .query_map(params![resource_id, account_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (owner_type_raw, owner_id) in rows {
        let Ok(ot) = parse_wire_owner_type(&owner_type_raw) else {
            continue;
        };
        if let Some(pid) = resolve_owner_project_id_sql(conn, ot, &owner_id)? {
            let allowed_ok = allowed.is_none_or(|set| set.contains(&pid));
            let explicit_ok = explicit_project.is_none_or(|p| p == pid);
            if allowed_ok && explicit_ok {
                return Ok(true);
            }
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
) -> Result<(), StoreError> {
    if let Some(ep) = explicit_project
        && let Some(set) = allowed
        && !set.contains(&ep)
    {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::AccessDenied,
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }
    let resolved_pid = resolve_owner_project_id_sql(conn, owner_type, owner_id)?;
    match (resolved_pid, explicit_project, allowed) {
        (Some(pid), Some(ep), _) if pid != ep => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::AccessDenied,
            message: String::from("Cible hors du projet de l'enveloppe"),
        }),
        (Some(pid), _, Some(set)) if !set.contains(&pid) => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::AccessDenied,
            message: String::from("Cible hors du périmètre projet autorisé"),
        }),
        (None, _, Some(_)) => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::AccessDenied,
            message: String::from("Affectation non rattachée à un projet autorisé"),
        }),
        _ => Ok(()),
    }
}

fn resolve_owner_project_id_sql(
    conn: &Connection,
    owner_type: ConnectorOwnerType,
    owner_id: &str,
) -> Result<Option<ProjectId>, StoreError> {
    match owner_type {
        ConnectorOwnerType::Project => Ok(owner_id.parse::<ProjectId>().ok()),
        ConnectorOwnerType::Mission => {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT project_id FROM missions WHERE mission_id = ?1",
                    [owner_id],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(raw.and_then(|s| s.parse().ok()))
        }
        ConnectorOwnerType::Run => {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT m.project_id
                       FROM workflow_runs r
                       JOIN missions m ON m.mission_id = r.mission_id
                      WHERE r.run_id = ?1",
                    [owner_id],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(raw.and_then(|s| s.parse().ok()))
        }
        ConnectorOwnerType::Agent => {
            let raw: Option<Option<String>> = conn
                .query_row(
                    "SELECT project_id FROM agents WHERE agent_id = ?1",
                    [owner_id],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(raw.flatten().and_then(|s| s.parse().ok()))
        }
        _ => Ok(None),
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
        .ok_or_else(|| StoreError::NotFound("compte connecteur".to_owned()))?;
    match account.state {
        StoreAccountState::Active => Ok(account),
        StoreAccountState::AccessRevoked => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::ConnectorAccessRevoked,
            message: format!("accès révoqué sur le compte '{account_id}'"),
        }),
        StoreAccountState::AccessUnverified => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::ConnectorAccessUnverified,
            message: format!("accès non vérifié sur le compte '{account_id}'"),
        }),
        StoreAccountState::IdentityMismatch => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::AccountIdentityMismatch,
            message: format!("identité divergente sur le compte '{account_id}'"),
        }),
        StoreAccountState::AuthRequired | StoreAccountState::Disconnected => {
            Err(StoreError::CapabilityDenied {
                reason: ReasonCode::ConnectorAuthRequired,
                message: format!("compte '{account_id}' non actif"),
            })
        }
    }
}

fn ensure_active_secret_ref_sql(conn: &Connection, secret_ref_id: &str) -> Result<(), StoreError> {
    let status: Option<String> = conn
        .query_row(
            "SELECT status FROM secret_references WHERE secret_ref_id = ?1",
            [secret_ref_id],
            |r| r.get(0),
        )
        .optional()?;
    match status.as_deref() {
        Some("active") => Ok(()),
        Some(_) => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::SecretAccessDenied,
            message: format!("référence de secret '{secret_ref_id}' inactive ou révoquée"),
        }),
        None => Err(StoreError::NotFound("référence de secret".to_owned())),
    }
}

fn ensure_query_project_scope(
    session: &AuthenticatedSession,
    project_id: Option<ProjectId>,
) -> Result<(), IpcError> {
    if let Some(pid) = project_id
        && session
            .allowed_projects
            .as_ref()
            .is_some_and(|allowed| !allowed.contains(&pid))
    {
        return Err(access_denied_projection());
    }
    Ok(())
}

fn validate_page_size_query(page_size: Option<u32>) -> Result<(), IpcError> {
    if let Some(limit) = page_size
        && (limit == 0 || limit > MAX_CONNECTOR_PAGE_SIZE)
    {
        return Err(invalid_projection());
    }
    let _ = DEFAULT_PAGE_SIZE;
    Ok(())
}

fn invalid_cmd(command_id: CommandId, message: &str) -> IpcError {
    IpcError::new(ErrorCode::InvalidArgument, None, message, RetryClass::Never)
        .with_command_id(command_id)
}

fn connector_ctx(
    actor_id: &unleash_domain::ActorId,
    cmd: &CommandEnvelope,
) -> ConnectorCommandContext {
    ConnectorCommandContext {
        actor_id: actor_id.clone(),
        command_id: cmd.command_id,
        request_id: cmd.request_id,
        authority_generation: cmd.authority_generation,
    }
}

fn compute_wire_digest(cmd: &CommandEnvelope) -> Result<Sha256Digest, IpcError> {
    canonical_sha256(&json!({
        "command_type": cmd.command_type,
        "project_id": cmd.project_id,
        "aggregate_id": cmd.aggregate_id,
        "expected_revision": cmd.expected_revision,
        "payload": cmd.payload,
    }))
    .map_err(|e| store_error_to_ipc_error(&StoreError::from(e), Some(cmd.command_id)))
}

fn derive_uuid(base: Uuid, tag: &str) -> Uuid {
    let mut input = Vec::with_capacity(16 + 1 + tag.len());
    input.extend_from_slice(base.as_bytes());
    input.push(b':');
    input.extend_from_slice(tag.as_bytes());
    let digest = Sha256Digest::from_bytes(&input);
    let mut raw = [0_u8; 16];
    for (dst, src) in raw.iter_mut().zip(digest.as_raw_bytes().iter()) {
        *dst = *src;
    }
    raw[6] = (raw[6] & 0x0f) | 0x50;
    raw[8] = (raw[8] & 0x3f) | 0x80;
    Uuid::from_bytes(raw)
}

fn read_snapshot_projection<T>(
    store: &UnleashStore,
    read: impl FnOnce(&Connection) -> Result<T, StoreError>,
) -> Result<unleash_store::SnapshotProjection<T>, StoreError> {
    store.read_snapshot(|conn, _| {
        let (stream_str, high): (String, i64) = conn.query_row(
            "SELECT d.stream_id, COALESCE((SELECT MAX(sequence) FROM events WHERE stream_id = d.stream_id), 0)
               FROM daemon_state d
              WHERE d.singleton = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let stream_id: StreamId = stream_str.parse()?;
        let seq = Sequence::new(u64::try_from(high).unwrap_or(0));
        let value = read(conn)?;
        Ok(unleash_store::SnapshotProjection {
            value,
            cursor: EventCursor::new(stream_id, seq),
        })
    })
}

const WIRE_REPLAY_OWNER_KIND: &str = "ipc_wire_replay";
const WIRE_REPLAY_SOURCE_FIELD: &str = "wire_digest";

fn wire_replay_owner_id(actor_id: &ActorId, command_id: CommandId) -> String {
    format!("{}:{}", actor_id.as_str(), command_id)
}

fn wire_replay_object_bytes(
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    wire_digest: Sha256Digest,
) -> Result<Vec<u8>, StoreError> {
    Ok(canonicalize_to_vec(&json!({
        "actor_id": actor_id.as_str(),
        "command_id": cmd.command_id,
        "authority_generation": cmd.authority_generation.to_string(),
        "command_type": cmd.command_type,
        "wire_digest": wire_digest.as_prefixed_str(),
    }))?)
}

fn stage_wire_replay_cas_object(
    store: &UnleashStore,
    bytes: &[u8],
    owner_id: &str,
) -> Result<(), StoreError> {
    let digest = Sha256Digest::from_bytes(bytes);
    let byte_length = u64::try_from(bytes.len()).map_err(|_| StoreError::InvalidArgument {
        reason: None,
        message: String::from("taille d'objet wire_replay hors bornes"),
    })?;
    let handle = store.prepare_object(PrepareObjectRequest {
        object_hash: digest,
        byte_length,
        media_type: String::from("application/json"),
        owner_kind: String::from(WIRE_REPLAY_OWNER_KIND),
        owner_id: owner_id.to_owned(),
    })?;
    if !handle.already_live && handle.is_physical_writer {
        store.write_prepared_object_bytes(&handle, bytes)?;
    }
    store.publish_object_reference(PublishObjectReferenceRequest {
        pin_id: handle.pin_id,
        object_hash: digest,
        object_generation: handle.object_generation,
        owner_kind: String::from(WIRE_REPLAY_OWNER_KIND),
        owner_id: owner_id.to_owned(),
        source_field: String::from(WIRE_REPLAY_SOURCE_FIELD),
    })
}

fn check_ipc_wire_replay(
    store: &UnleashStore,
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    wire_digest: Sha256Digest,
) -> Result<Option<CommandReceipt>, StoreError> {
    let expected_bytes = wire_replay_object_bytes(actor_id, cmd, wire_digest)?;
    let expected_obj_hash = Sha256Digest::from_bytes(&expected_bytes).as_prefixed_str();
    let owner_id = wire_replay_owner_id(actor_id, cmd.command_id);
    store.read_snapshot(|conn, _| {
        let daemon_auth: String = conn.query_row(
            "SELECT authority_generation FROM daemon_state WHERE singleton = 1",
            [],
            |r| r.get(0),
        )?;
        let expected_gen: unleash_domain::AuthorityGeneration = daemon_auth.parse()?;
        if cmd.authority_generation != expected_gen {
            return Err(StoreError::StaleAuthorityGeneration {
                expected: expected_gen,
                actual: cmd.authority_generation,
                command_id: Some(cmd.command_id),
            });
        }
        let existing: Option<(String, String, String, String, Option<String>, String)> = conn
            .query_row(
                "SELECT receipt_id, command_type, command_digest, response_state, response_json, authority_generation
                   FROM command_receipts
                  WHERE actor_id = ?1 AND command_id = ?2",
                params![actor_id.as_str(), cmd.command_id.to_string()],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .optional()?;
        let Some((receipt_id, existing_type, existing_digest, response_state, response_json, auth_gen)) =
            existing
        else {
            return Ok(None);
        };
        if auth_gen != daemon_auth {
            return Err(StoreError::IdempotencyConflict {
                command_id: cmd.command_id,
            });
        }
        let stored_wire_hash: Option<String> = conn
            .query_row(
                "SELECT object_hash
                   FROM object_references
                  WHERE owner_kind = ?1
                    AND owner_id = ?2
                    AND source_field = ?3
                    AND state = 'live'
                  ORDER BY reference_id ASC
                  LIMIT 1",
                params![WIRE_REPLAY_OWNER_KIND, owner_id, WIRE_REPLAY_SOURCE_FIELD],
                |r| r.get(0),
            )
            .optional()?;
        let matches = match stored_wire_hash {
            Some(hash) => hash == expected_obj_hash,
            None => {
                existing_type == cmd.command_type
                    && existing_digest == wire_digest.as_prefixed_str()
            }
        };
        if !matches {
            return Err(StoreError::IdempotencyConflict {
                command_id: cmd.command_id,
            });
        }
        if response_state == "tombstone" {
            return Err(StoreError::IdempotencyWindowExpired {
                command_id: cmd.command_id,
                receipt_id: receipt_id.parse()?,
            });
        }
        let raw = response_json.ok_or_else(|| {
            StoreError::InvariantViolation(String::from("reçu sans response_json"))
        })?;
        let receipt: CommandReceipt = serde_json::from_str(&raw)?;
        Ok(Some(receipt))
    })
}

fn record_and_read_committed_receipt(
    store: &UnleashStore,
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    wire_digest: Sha256Digest,
) -> Result<CommandReceipt, StoreError> {
    let wire_bytes = wire_replay_object_bytes(actor_id, cmd, wire_digest)?;
    let owner_id = wire_replay_owner_id(actor_id, cmd.command_id);
    stage_wire_replay_cas_object(store, &wire_bytes, &owner_id)?;
    store.read_snapshot(|conn, _| {
        let raw_json: String = conn.query_row(
            "SELECT response_json FROM command_receipts WHERE actor_id = ?1 AND command_id = ?2",
            params![actor_id.as_str(), cmd.command_id.to_string()],
            |r| r.get(0),
        )?;
        Ok(serde_json::from_str(&raw_json)?)
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "Écriture canonique atomique d'événement sur un agrégat lors d'une cascade connecteur"
)]
fn insert_command_event_tx(
    tx: &Transaction<'_>,
    now: TimestampMs,
    event_id: Uuid,
    ctx: &ConnectorCommandContext,
    receipt_id: ReceiptId,
    aggregate_type: &str,
    aggregate_id: &str,
    aggregate_revision: Revision,
    event_type: &str,
    project_id: Option<&str>,
    payload: &Value,
) -> Result<i64, StoreError> {
    let stream_id: String = tx.query_row(
        "SELECT stream_id FROM daemon_state WHERE singleton = 1",
        [],
        |r| r.get(0),
    )?;
    let payload_json = serde_json::to_string(payload)?;
    let payload_hash = canonical_sha256(payload)?.as_prefixed_str();
    let receipt_str = receipt_id.to_string();
    let agg_rev = i64::try_from(aggregate_revision.as_u64()).unwrap_or(i64::MAX);
    tx.execute(
        "INSERT INTO events(
            event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision, event_ordinal,
            event_type, schema_version, project_id, actor_ref, actor_id, occurred_at_ms,
            recorded_at_ms, payload_json, payload_state, payload_hash, sensitivity,
            command_actor_id, command_id, causation_kind, causation_id, causation_receipt_id,
            correlation_id
         ) VALUES(
            ?1, ?2, ?3, ?4, ?5, 0,
            ?6, 1, ?7, ?8, ?8, ?9,
            ?9, ?10, 'full', ?11, 'project',
            ?8, ?12, 'command', ?13, ?13, ?14
         )",
        params![
            event_id.to_string(),
            stream_id,
            aggregate_type,
            aggregate_id,
            agg_rev,
            event_type,
            project_id,
            ctx.actor_id.as_str(),
            now.as_i64(),
            payload_json,
            payload_hash,
            ctx.command_id.to_string(),
            receipt_str,
            ctx.request_id.to_string(),
        ],
    )?;
    Ok(tx.last_insert_rowid())
}

fn default_secret_principal_binding(
    provider: StoreProviderKind,
    account_id: &str,
    secret_ref_id: &str,
) -> ProviderPrincipalBinding {
    ProviderPrincipalBinding {
        principal_issuer: format!("local-secret:{}", provider.as_str()),
        principal_subject_type: PrincipalSubjectType::Integration,
        principal_subject_id: format!("{account_id}:{secret_ref_id}"),
        tenant_or_workspace_id: None,
    }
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
                    auth_generation: u64::try_from(auth_gen_i64).unwrap_or(1),
                    secret_ref_id,
                    consented_scopes: serde_json::from_str(&scopes_json)?,
                    state: parse_store_account_state(&state_str)?,
                    revision: Revision::new(u64::try_from(rev_i64).unwrap_or(0)),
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
                let remediation = remediation_raw
                    .as_deref()
                    .map(serde_json::from_str)
                    .transpose()?;
                let command_receipt_id = receipt_raw
                    .as_deref()
                    .map(str::parse::<ReceiptId>)
                    .transpose()?;
                Ok(ConnectorConnectionRecord {
                    connection_id,
                    connector_account_id,
                    provider_kind: parse_store_provider(&provider_str)?,
                    client_profile: parse_store_client_profile(&client_str)?,
                    profile_ref,
                    requested_scopes: serde_json::from_str(&scopes_json)?,
                    state: parse_store_connection_state(&state_str)?,
                    consent_url,
                    remediation,
                    failure_reason_code,
                    command_receipt_id,
                    expires_at_ms: TimestampMs::new(expires_ms),
                    created_by_actor,
                    revision: Revision::new(u64::try_from(rev_i64).unwrap_or(0)),
                    created_at_ms: TimestampMs::new(created_ms),
                    updated_at_ms: TimestampMs::new(updated_ms),
                })
            })())
        },
    )
    .optional()?
    .transpose()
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
        |row| {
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
                Ok(ConnectorResourceRecord {
                    resource_id,
                    connector_account_id,
                    provider_kind: parse_store_provider(&provider_str)?,
                    resource_kind,
                    provider_object_id,
                    container_id,
                    title,
                    mime_type,
                    parent_refs: serde_json::from_str(&parent_refs_json)?,
                    display_url,
                    revision_hint,
                    capabilities: serde_json::from_str(&capabilities_json)?,
                    access_state: parse_resource_access_state(&access_str)?,
                    permissions_observed_at_ms: TimestampMs::new(perm_obs_ms),
                    updated_at_ms: TimestampMs::new(updated_ms),
                })
            })())
        },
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
                let evidence_ref = evidence_raw.as_deref().map(str::parse).transpose()?;
                Ok(ConnectorResourceSnapshotRecord {
                    snapshot_id,
                    resource_id,
                    connector_account_id,
                    auth_generation: u64::try_from(auth_gen_i64).unwrap_or(1),
                    revision_ref,
                    content_hash: content_hash_raw.parse()?,
                    extraction_version,
                    capture_consistency: parse_consistency(&consistency_str)?,
                    byte_count: u64::try_from(byte_count_i64).unwrap_or(0),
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
    let path = match rec.container_id.as_deref() {
        Some(container) if !container.is_empty() => format!("/{container}/{}", rec.title),
        _ => format!("/{}", rec.title),
    };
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

fn determine_test_account_outcome_sql(
    conn: &Connection,
    account_id: &str,
    expected_provider: Option<ConnectorProviderKind>,
) -> Result<ConnectorAccountTestOutcome, StoreError> {
    let acc = read_connector_account_sql(conn, account_id)?
        .ok_or_else(|| StoreError::NotFound("compte connecteur".to_owned()))?;
    if let Some(provider) = expected_provider
        && wire_to_store_provider(provider)? != acc.provider_kind
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::AccountIdentityMismatch),
            message: String::from("fournisseur différent du compte connecteur enregistré"),
        });
    }
    if acc.state == StoreAccountState::AccessRevoked {
        return Ok(ConnectorAccountTestOutcome::AccessRevoked);
    }
    if acc.state == StoreAccountState::Disconnected {
        return Ok(ConnectorAccountTestOutcome::AuthRequired);
    }
    let Some(sec_id) = acc.secret_ref_id.as_deref() else {
        return Ok(ConnectorAccountTestOutcome::AuthRequired);
    };
    let status: Option<String> = conn
        .query_row(
            "SELECT status FROM secret_references WHERE secret_ref_id = ?1",
            [sec_id],
            |r| r.get(0),
        )
        .optional()?;
    match status.as_deref() {
        Some("active") => Ok(ConnectorAccountTestOutcome::Active),
        Some("revoked_local" | "revoked_remote") => Ok(ConnectorAccountTestOutcome::AccessRevoked),
        _ => Ok(ConnectorAccountTestOutcome::AuthRequired),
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

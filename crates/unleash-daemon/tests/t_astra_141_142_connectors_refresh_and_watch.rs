// SPDX-License-Identifier: Apache-2.0
//! Preuves `ASTRA-141` (actualisation manuelle fondée sur `DocumentConnector` hors transaction
//! `SQLite`, séparation date distante/locale, pannes, captures partielles, rejeu, `AC-F013-006`)
//! et `ASTRA-142` (pilote de surveillance `list_changes` : intervalles, pause, modification,
//! suppression, page dupliquée, curseur expiré, redémarrage et limitation de débit).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::indexing_slicing
)]

use std::collections::{BTreeMap, VecDeque};
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value, json};
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_connectors::{
    BoxFuture, CaptureConsistency, ConnectorError, ConnectorGrant, ConnectorProvider,
    DocumentChangesPage, DocumentConnector, DocumentListPage, DocumentMetadata, DocumentPayload,
    DocumentProvenance, DocumentTargetRequest, ListChangesRequest, ListDocumentsRequest,
    ReadDocumentRequest, WriteDocumentRequest, WriteDocumentResult,
};
use unleash_daemon::{
    ConnectorRuntimeConfig, ConnectorWatchRunner, DaemonConfig, DaemonStartOutcome, StoreOverrides,
    UnleashDaemon,
};
use unleash_domain::{
    ClockPort, CommandId, ProjectId, RequestId, Revision, Sha256Digest, TimestampMs,
};
use unleash_protocol::dto::connectors::PreviewResourceResponse;
use unleash_protocol::{
    ClientKind, CommandEnvelope, ProtocolVersion, QueryEnvelope, ReasonCode, ReceiptState,
};
use unleash_store::{
    PrepareObjectRequest, PublishObjectReferenceRequest, StoreConfig, UnleashStore,
    WriteCriticality,
};
use unleash_testkit::{ManualClock, local_test_dir};
use uuid::Uuid;

struct MockDocumentState {
    metadata_calls: AtomicUsize,
    read_calls: AtomicUsize,
    changes_calls: AtomicUsize,
    last_target_id: Mutex<Option<String>>,
    next_metadata_err: Mutex<Option<ConnectorError>>,
    next_read_err: Mutex<Option<ConnectorError>>,
    current_doc: Mutex<(String, Vec<u8>, TimestampMs, Vec<String>)>,
    change_pages: Mutex<VecDeque<Result<DocumentChangesPage, ConnectorError>>>,
    docs_by_id: Mutex<BTreeMap<String, (String, Vec<u8>, TimestampMs)>>,
}

struct FakeDocumentConnector {
    state: Arc<MockDocumentState>,
}

impl DocumentConnector for FakeDocumentConnector {
    fn provider(&self) -> ConnectorProvider {
        ConnectorProvider::GoogleDrive
    }

    fn list_documents<'a>(
        &'a self,
        _grant: &'a ConnectorGrant,
        _request: ListDocumentsRequest,
    ) -> BoxFuture<'a, Result<DocumentListPage, ConnectorError>> {
        Box::pin(async {
            Ok(DocumentListPage {
                items: Vec::new(),
                next_cursor: None,
                has_more: false,
                observed_at_ms: TimestampMs::new(1_767_225_600_000),
                filtered_out_of_scope_count: 0,
            })
        })
    }

    fn list_changes<'a>(
        &'a self,
        _grant: &'a ConnectorGrant,
        _request: ListChangesRequest,
    ) -> BoxFuture<'a, Result<DocumentChangesPage, ConnectorError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            state.changes_calls.fetch_add(1, Ordering::SeqCst);
            state
                .change_pages
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| {
                    Ok(DocumentChangesPage {
                        changes: Vec::new(),
                        tombstones: Vec::new(),
                        next_cursor: None,
                        has_more: false,
                        observed_at_ms: TimestampMs::new(1_767_225_600_000),
                        filtered_out_of_scope_count: 0,
                    })
                })
        })
    }

    fn get_metadata<'a>(
        &'a self,
        _grant: &'a ConnectorGrant,
        request: DocumentTargetRequest,
    ) -> BoxFuture<'a, Result<DocumentMetadata, ConnectorError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            state.metadata_calls.fetch_add(1, Ordering::SeqCst);
            *state.last_target_id.lock().unwrap() = Some(request.document_id.clone());
            if let Some(err) = state.next_metadata_err.lock().unwrap().take() {
                return Err(err);
            }
            let (rev, body, obs_ms, _) = state.current_doc.lock().unwrap().clone();
            Ok(DocumentMetadata {
                provider: ConnectorProvider::GoogleDrive,
                account_id: "acc-141".to_owned(),
                remote_id: request.document_id,
                container_id: request.container_id,
                parent_ids: vec![request.root_id],
                title: format!("Spec {rev}"),
                mime_type: Some("text/markdown".to_owned()),
                remote_revision_or_etag: Some(rev),
                byte_len: Some(body.len() as u64),
                modified_at: Some(obs_ms.as_i64().to_string()),
                source_uri: Some("https://docs.example.test/141".to_owned()),
                capabilities: vec![unleash_connectors::ConnectorCapability::Read],
                supported_content: true,
                unsupported_reason: None,
            })
        })
    }

    fn read_document<'a>(
        &'a self,
        _grant: &'a ConnectorGrant,
        request: ReadDocumentRequest,
    ) -> BoxFuture<'a, Result<DocumentPayload, ConnectorError>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            state.read_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(err) = state.next_read_err.lock().unwrap().take() {
                return Err(err);
            }
            let (rev, body, obs_ms, warnings) = {
                let by_id = state.docs_by_id.lock().unwrap();
                if let Some((r, b, ts)) = by_id.get(&request.document_id) {
                    (r.clone(), b.clone(), *ts, Vec::new())
                } else {
                    state.current_doc.lock().unwrap().clone()
                }
            };
            let sha = Sha256Digest::from_bytes(&body);
            let byte_len = body.len() as u64;
            Ok(DocumentPayload {
                metadata: DocumentMetadata {
                    provider: ConnectorProvider::GoogleDrive,
                    account_id: "acc-141".to_owned(),
                    remote_id: request.document_id.clone(),
                    container_id: request.container_id.clone(),
                    parent_ids: vec![request.root_id],
                    title: format!("Spec {rev}"),
                    mime_type: Some("text/markdown".to_owned()),
                    remote_revision_or_etag: Some(rev.clone()),
                    byte_len: Some(byte_len),
                    modified_at: Some(obs_ms.as_i64().to_string()),
                    source_uri: Some("https://docs.example.test/141".to_owned()),
                    capabilities: vec![unleash_connectors::ConnectorCapability::Read],
                    supported_content: true,
                    unsupported_reason: None,
                },
                provenance: DocumentProvenance {
                    provider: ConnectorProvider::GoogleDrive,
                    account_id: "acc-141".to_owned(),
                    remote_id: request.document_id,
                    container_id: request.container_id,
                    remote_revision_or_etag: Some(rev),
                    content_sha256: sha,
                    byte_len,
                    retrieved_at_ms: obs_ms,
                    source_uri: "https://docs.example.test/141".to_owned(),
                    auth_generation: 1,
                    binding_digest: None,
                    capture_consistency: CaptureConsistency::ImmutableVersionCoherent,
                    extraction_version: "mock-v1".to_owned(),
                },
                content: body,
                partial_capture_warnings: warnings,
            })
        })
    }

    fn write_document<'a>(
        &'a self,
        _grant: &'a ConnectorGrant,
        _request: WriteDocumentRequest,
    ) -> BoxFuture<'a, Result<WriteDocumentResult, ConnectorError>> {
        Box::pin(async { Err(ConnectorError::ReadOnlyGrant) })
    }
}

fn cmd_env(
    cli: &UnleashClient,
    id: u128,
    proj: Option<ProjectId>,
    agg: Uuid,
    cmd_type: &str,
    payload: &Value,
) -> CommandEnvelope {
    let map = payload.as_object().cloned().unwrap_or_else(Map::new);
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        command_id: CommandId::from_u128(id),
        authority_generation: cli.hello().authority_generation,
        actor_ref: None,
        project_id: proj,
        aggregate_id: agg,
        expected_revision: Revision::INITIAL,
        command_type: cmd_type.to_owned(),
        payload: map,
    }
}

fn query_env(
    id: u128,
    proj: Option<ProjectId>,
    query_type: &str,
    payload: &Value,
) -> QueryEnvelope {
    let map = payload.as_object().cloned().unwrap_or_else(Map::new);
    QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        project_id: proj,
        query_type: query_type.to_owned(),
        payload: map,
    }
}

#[tokio::test]
async fn t_astra_141_manual_refresh_uses_document_connector_double_and_preserves_v1_context() {
    let dir = local_test_dir("astra-141-refresh").unwrap();
    let data_dir = dir.path().join("data");
    let rdv_dir = dir.path().join("run");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&rdv_dir).unwrap();
    std::fs::set_permissions(&rdv_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let remote_t1 = TimestampMs::new(1_767_200_000_000);
    let remote_t2 = TimestampMs::new(1_767_200_123_456);
    let remote_t3 = TimestampMs::new(1_767_200_222_000);
    let clock = Arc::new(ManualClock::new(1_767_999_000_000));

    let mock_state = Arc::new(MockDocumentState {
        metadata_calls: AtomicUsize::new(0),
        read_calls: AtomicUsize::new(0),
        changes_calls: AtomicUsize::new(0),
        last_target_id: Mutex::new(None),
        next_metadata_err: Mutex::new(None),
        next_read_err: Mutex::new(None),
        current_doc: Mutex::new((
            "rev-v2".to_owned(),
            b"# Spec V2 Updated".to_vec(),
            remote_t2,
            Vec::new(),
        )),
        change_pages: Mutex::new(VecDeque::new()),
        docs_by_id: Mutex::new(BTreeMap::new()),
    });
    let mut connectors: BTreeMap<ConnectorProvider, Arc<dyn DocumentConnector>> = BTreeMap::new();
    connectors.insert(
        ConnectorProvider::GoogleDrive,
        Arc::new(FakeDocumentConnector {
            state: Arc::clone(&mock_state),
        }),
    );

    let proj_id = ProjectId::from_u128(0x1410_0001);
    let acc_agg = Uuid::from_u128(0x1410_0002);
    let acc_id = "acc-141";
    let res_id = "res-141";

    // Préparer V1 en local + contexte d'invocation déjà engagé pointant sur V1 (AC-F013-006).
    let v1_bytes = b"# Spec V1 Initial";
    let v1_hash = Sha256Digest::from_bytes(v1_bytes);
    {
        let data_for_seed = data_dir.clone();
        let clock_for_seed = clock.clone();
        tokio::task::spawn_blocking(move || {
            let mut seed_cfg = StoreConfig::new(&data_for_seed);
            seed_cfg.clock = clock_for_seed;
            let store = UnleashStore::open(seed_cfg).unwrap();
            let h_obj = store
                .prepare_object(PrepareObjectRequest {
                    object_hash: v1_hash,
                    byte_length: v1_bytes.len() as u64,
                    media_type: "text/markdown".to_owned(),
                    owner_kind: "connector_snapshot".to_owned(),
                    owner_id: "snap-v1".to_owned(),
                })
                .unwrap();
            store.write_prepared_object_bytes(&h_obj, v1_bytes).unwrap();
            store
                .publish_object_reference(PublishObjectReferenceRequest {
                    object_hash: v1_hash,
                    pin_id: h_obj.pin_id,
                    object_generation: h_obj.object_generation,
                    owner_kind: "connector_snapshot".to_owned(),
                    owner_id: "snap-v1".to_owned(),
                    source_field: "content_hash".to_owned(),
                })
                .unwrap();
            store
                .execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
                    tx.execute(
                        "INSERT INTO projects(project_id, name, state, revision, created_at_ms, updated_at_ms)
                         VALUES(?1, 'Projet 141', 'active', 1, ?2, ?2)",
                        rusqlite::params![proj_id.to_string(), now.as_i64()],
                    )?;
                    tx.execute(
                        "INSERT INTO connector_accounts(
                            connector_account_id, provider_kind, client_profile, principal_issuer,
                            principal_subject_type, principal_subject_id, binding_digest, auth_generation,
                            consented_scopes_json, state, revision, created_at_ms, updated_at_ms
                         ) VALUES(?1, 'google_drive', 'ovpt_official', 'https://accounts.google.com',
                                  'user', 'sub-141', 'sha256:0000000000000000000000000000000000000000000000000000000000000141',
                                  1, '[\"drive.readonly\"]', 'active', 1, ?2, ?2)",
                        rusqlite::params![acc_id, now.as_i64()],
                    )?;
                    tx.execute(
                        "INSERT INTO connector_resources(
                            resource_id, connector_account_id, provider_kind, resource_kind,
                            provider_object_id, container_id, title, mime_type, parent_refs_json,
                            capabilities_json, access_state, permissions_observed_at_ms, updated_at_ms
                         ) VALUES(?1, ?2, 'google_drive', 'document', 'gd-doc-141', 'drive-1', 'Spec V1',
                                  'text/markdown', '[\"root-141\"]', '[\"read\"]', 'accessible', ?3, ?4)",
                        rusqlite::params![res_id, acc_id, remote_t1.as_i64(), now.as_i64()],
                    )?;
                    tx.execute(
                        "INSERT INTO connector_resource_snapshots(
                            snapshot_id, resource_id, connector_account_id, auth_generation, revision_ref,
                            content_hash, extraction_version, capture_consistency, byte_count, observed_at_ms
                         ) VALUES('snap-v1', ?1, ?2, 1, 'rev-v1', ?3, 'v1', 'immutable_version_coherent', ?4, ?5)",
                        rusqlite::params![
                            res_id,
                            acc_id,
                            v1_hash.as_prefixed_str(),
                            i64::try_from(v1_bytes.len()).unwrap(),
                            remote_t1.as_i64()
                        ],
                    )?;
                    tx.execute(
                        "INSERT INTO connector_assignments(
                            assignment_id, connector_account_id, target_kind, resource_id, owner_type,
                            owner_id, access_mode, revision_policy, state, revision, created_at_ms, updated_at_ms
                         ) VALUES('assign-141', ?1, 'resource', ?2, 'project', ?3, 'read_only',
                                  'latest_at_activation', 'active', 1, ?4, ?4)",
                        rusqlite::params![acc_id, res_id, proj_id.to_string(), now.as_i64()],
                    )?;
                    Ok(())
                })
                .unwrap();
            store.shutdown().unwrap();
        })
        .await
        .unwrap();
    }

    let daemon_cfg = DaemonConfig {
        data_root: Some(data_dir.clone()),
        rendezvous_dir: Some(rdv_dir),
        store_overrides: StoreOverrides {
            clock: Some(clock.clone()),
            ..StoreOverrides::default()
        },
        connector_runtime: Arc::new(ConnectorRuntimeConfig {
            document_connectors: connectors,
            ..ConnectorRuntimeConfig::default()
        }),
        ..DaemonConfig::default()
    };

    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(daemon_cfg).await.unwrap()
    else {
        panic!("daemon must start");
    };
    let db_path = data_dir.join("unleash-authority.db");
    let open_ro = || {
        rusqlite::Connection::open_with_flags(&db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap()
    };

    let mut cli = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "t_astra_141",
    ))
    .await
    .unwrap();

    // 1) RefreshResource appelle le double (V1 -> V2) et sépare la date distante de l'heure locale.
    let refresh_v2_cmd = cmd_env(
        &cli,
        0x1411,
        Some(proj_id),
        acc_agg,
        "RefreshResource",
        &json!({"connector_account_id": acc_id, "resource_id": res_id, "mode": "snapshot_refresh"}),
    );
    let rcpt_v2 = cli.send_command(&refresh_v2_cmd).await.unwrap();
    assert_eq!(rcpt_v2.state, ReceiptState::Completed);
    assert_eq!(mock_state.metadata_calls.load(Ordering::SeqCst), 1);
    assert_eq!(mock_state.read_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        mock_state.last_target_id.lock().unwrap().as_deref(),
        Some("gd-doc-141")
    );

    let (latest_rev, latest_hash, latest_obs): (String, String, i64) = open_ro()
        .query_row(
            "SELECT revision_ref, content_hash, observed_at_ms
               FROM connector_resource_snapshots
              WHERE resource_id = 'res-141'
              ORDER BY rowid DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(latest_rev, "rev-v2");
    assert_eq!(
        latest_hash,
        Sha256Digest::from_bytes(b"# Spec V2 Updated").as_prefixed_str()
    );
    assert_eq!(
        latest_obs,
        remote_t2.as_i64(),
        "la date d'observation distante doit être distincte de l'horloge locale"
    );

    // AC-F013-006 : le snapshot V1 initial reste intact tandis que les nouvelles lectures servent V2.
    let v1_still_present: bool = open_ro()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM connector_resource_snapshots WHERE snapshot_id = 'snap-v1' AND content_hash = ?1)",
            [v1_hash.as_prefixed_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert!(v1_still_present);
    let preview: PreviewResourceResponse = serde_json::from_value(
        cli.query(&query_env(
            0x1412,
            Some(proj_id),
            "PreviewResource",
            &json!({"resource_id": res_id, "max_bytes": 64}),
        ))
        .await
        .unwrap()
        .result,
    )
    .unwrap();
    assert_eq!(preview.preview_text.as_deref(), Some("# Spec V2 Updated"));

    // 2) Rejeu exact de la commande RefreshResource : 0 nouvel appel distant !
    let mut replay_cmd = refresh_v2_cmd.clone();
    replay_cmd.request_id = RequestId::from_u128(0x1411_0001);
    let rcpt_replay = cli.send_command(&replay_cmd).await.unwrap();
    assert_eq!(rcpt_replay, rcpt_v2);
    assert_eq!(mock_state.metadata_calls.load(Ordering::SeqCst), 1);
    assert_eq!(mock_state.read_calls.load(Ordering::SeqCst), 1);

    // 3) Capture partielle avec avertissement -> dégradée en `unverified`.
    *mock_state.current_doc.lock().unwrap() = (
        "rev-v2-partial".to_owned(),
        b"# Spec V2 Partial".to_vec(),
        remote_t3,
        vec!["unsupported_notion_block".to_owned()],
    );
    let rcpt_partial = cli
        .send_command(&cmd_env(
            &cli,
            0x1413,
            Some(proj_id),
            acc_agg,
            "RefreshResource",
            &json!({"connector_account_id": acc_id, "resource_id": res_id, "mode": "snapshot_refresh"}),
        ))
        .await
        .unwrap();
    assert_eq!(rcpt_partial.state, ReceiptState::Completed);
    let partial_consistency: String = open_ro()
        .query_row(
            "SELECT capture_consistency FROM connector_resource_snapshots
              WHERE resource_id = 'res-141' ORDER BY rowid DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(partial_consistency, "unverified");

    // 4) Panne fournisseur (`TransportUnavailable`) & refus qualifié (`AccessRevoked`) :
    //    erreur explicite et conservation de la dernière date distante `remote_t3`.
    *mock_state.next_metadata_err.lock().unwrap() = Some(ConnectorError::TransportUnavailable {
        reason: "upstream timeout".to_owned(),
    });
    let err_outage = cli
        .send_command(&cmd_env(
            &cli,
            0x1414,
            Some(proj_id),
            acc_agg,
            "RefreshResource",
            &json!({"connector_account_id": acc_id, "resource_id": res_id, "mode": "snapshot_refresh"}),
        ))
        .await
        .unwrap_err();
    assert!(
        matches!(err_outage, ClientError::Remote(ref e) if e.reason_code == Some(ReasonCode::ProviderUnavailable)),
        "expected ProviderUnavailable, got {err_outage:?}"
    );

    *mock_state.next_metadata_err.lock().unwrap() = Some(ConnectorError::AccessRevoked {
        reason: "permission revoked".to_owned(),
    });
    let err_revoked = cli
        .send_command(&cmd_env(
            &cli,
            0x1415,
            Some(proj_id),
            acc_agg,
            "RefreshResource",
            &json!({"connector_account_id": acc_id, "resource_id": res_id, "mode": "snapshot_refresh"}),
        ))
        .await
        .unwrap_err();
    assert!(
        matches!(err_revoked, ClientError::Remote(ref e) if e.reason_code == Some(ReasonCode::ConnectorAccessRevoked)),
        "expected ConnectorAccessRevoked, got {err_revoked:?}"
    );

    let obs_after_errors: i64 = open_ro()
        .query_row(
            "SELECT observed_at_ms FROM connector_resource_snapshots
              WHERE resource_id = 'res-141' ORDER BY rowid DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(obs_after_errors, remote_t3.as_i64());

    handle.shutdown_graceful("astra_141_done").await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_astra_142_watch_runner_intervals_pause_modify_delete_dup_expired_cursor_restart_and_rate_limit()
 {
    let dir = local_test_dir("astra-142-watch").unwrap();
    let clock = Arc::new(ManualClock::new(1_767_300_000_000));
    let mut store_cfg = StoreConfig::new(dir.path().join("store"));
    store_cfg.clock = clock.clone();
    let cfg_open = store_cfg.clone();
    let store = Arc::new(
        tokio::task::spawn_blocking(move || UnleashStore::open(cfg_open).unwrap())
            .await
            .unwrap(),
    );
    let proj_id = ProjectId::from_u128(0x1420_0001);

    // Seed compte, projet, source_snapshot + index_generations actif, ressource à supprimer, watch active (60 s).
    let init_bytes = b"initial doc to be tombstoned";
    let init_hash = Sha256Digest::from_bytes(init_bytes);
    {
        let store_seed = Arc::clone(&store);
        tokio::task::spawn_blocking(move || {
            let h_obj = store_seed
                .prepare_object(PrepareObjectRequest {
                    object_hash: init_hash,
                    byte_length: init_bytes.len() as u64,
                    media_type: "text/plain".to_owned(),
                    owner_kind: "connector_snapshot".to_owned(),
                    owner_id: "snap-del".to_owned(),
                })
                .unwrap();
            store_seed
                .write_prepared_object_bytes(&h_obj, init_bytes)
                .unwrap();
            store_seed
                .publish_object_reference(PublishObjectReferenceRequest {
                    object_hash: init_hash,
                    pin_id: h_obj.pin_id,
                    object_generation: h_obj.object_generation,
                    owner_kind: "connector_snapshot".to_owned(),
                    owner_id: "snap-del".to_owned(),
                    source_field: "content_hash".to_owned(),
                })
                .unwrap();
            store_seed
                .execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
                    let t = now.as_i64();
                    tx.execute(
                        "INSERT INTO projects(project_id, name, state, revision, created_at_ms, updated_at_ms)
                         VALUES(?1, 'Projet 142', 'active', 1, ?2, ?2)",
                        rusqlite::params![proj_id.to_string(), t],
                    )?;
                    tx.execute(
                        "INSERT INTO source_snapshots(
                            snapshot_id, project_id, source_kind, source_ref, content_digest,
                            generation, consistency, policy_revision, revision, observed_at_ms, state
                         ) VALUES('src-snap-142', ?1, 'resource_snapshot', 'root-142', ?2,
                                  1, 'immutable_version_coherent', 1, 1, ?3, 'live')",
                        rusqlite::params![proj_id.to_string(), init_hash.as_prefixed_str(), t],
                    )?;
                    let stream_id: String = tx.query_row(
                        "SELECT stream_id FROM daemon_state WHERE singleton = 1",
                        [],
                        |r| r.get(0),
                    )?;
                    tx.execute(
                        "INSERT INTO index_generations(
                            generation_id, project_id, snapshot_id, index_db_relpath, analyzer_profile_json,
                            watermark_stream_id, watermark_sequence, state, revision, created_at_ms, updated_at_ms
                         ) VALUES('idx-gen-1', ?1, 'src-snap-142', 'index/gen1.db', '{}', ?2, 1, 'active', 1, ?3, ?3)",
                        rusqlite::params![proj_id.to_string(), stream_id, t],
                    )?;
                    tx.execute(
                        "INSERT INTO connector_accounts(
                            connector_account_id, provider_kind, client_profile, principal_issuer,
                            principal_subject_type, principal_subject_id, binding_digest, auth_generation,
                            consented_scopes_json, state, revision, created_at_ms, updated_at_ms
                         ) VALUES('acc-142', 'google_drive', 'ovpt_official', 'https://accounts.google.com',
                                  'user', 'sub-142', 'sha256:0000000000000000000000000000000000000000000000000000000000000142',
                                  1, '[\"drive.readonly\"]', 'active', 1, ?1, ?1)",
                        [t],
                    )?;
                    tx.execute(
                        "INSERT INTO connector_resources(
                            resource_id, connector_account_id, provider_kind, resource_kind,
                            provider_object_id, container_id, title, parent_refs_json, capabilities_json,
                            access_state, permissions_observed_at_ms, updated_at_ms
                         ) VALUES('res-del-1', 'acc-142', 'google_drive', 'document', 'gd-del-1', 'drive-1',
                                  'To Delete', '[\"root-142\"]', '[\"read\"]', 'accessible', ?1, ?1)",
                        [t],
                    )?;
                    tx.execute(
                        "INSERT INTO connector_assignments(
                            assignment_id, connector_account_id, target_kind, scope_descriptor_json, owner_type,
                            owner_id, access_mode, revision_policy, state, revision, created_at_ms, updated_at_ms
                         ) VALUES('assign-scope-142', 'acc-142', 'document_scope', '{\"root_id\":\"root-142\"}',
                                  'project', ?1, 'read_only', 'latest_at_activation', 'active', 1, ?2, ?2)",
                        rusqlite::params![proj_id.to_string(), t],
                    )?;
                    tx.execute(
                        "INSERT INTO connector_watches(
                            watch_id, connector_account_id, scope_json, provider_cursor, poll_interval_s,
                            state, last_poll_at_ms, revision, updated_at_ms
                         ) VALUES('watch-142', 'acc-142', '{\"root_id\":\"root-142\",\"container_id\":\"drive-1\"}',
                                  NULL, 60, 'active', NULL, 1, ?1)",
                        [t],
                    )?;
                    Ok(())
                })
                .unwrap();
        })
        .await
        .unwrap();
    }

    let t0 = clock.now_ms();
    let doc_meta = |doc_id: &str, rev: &str, ts: TimestampMs| DocumentMetadata {
        provider: ConnectorProvider::GoogleDrive,
        account_id: "acc-142".to_owned(),
        remote_id: doc_id.to_owned(),
        container_id: Some("drive-1".to_owned()),
        parent_ids: vec!["root-142".to_owned()],
        title: format!("Doc {doc_id} {rev}"),
        mime_type: Some("text/markdown".to_owned()),
        remote_revision_or_etag: Some(rev.to_owned()),
        byte_len: Some(16),
        modified_at: Some(ts.as_i64().to_string()),
        source_uri: None,
        capabilities: vec![unleash_connectors::ConnectorCapability::Read],
        supported_content: true,
        unsupported_reason: None,
    };

    let mut docs_by_id = BTreeMap::new();
    docs_by_id.insert(
        "gd-mod-1".to_owned(),
        ("rev-2".to_owned(), b"watch payload v2".to_vec(), t0),
    );
    let mock_state = Arc::new(MockDocumentState {
        metadata_calls: AtomicUsize::new(0),
        read_calls: AtomicUsize::new(0),
        changes_calls: AtomicUsize::new(0),
        last_target_id: Mutex::new(None),
        next_metadata_err: Mutex::new(None),
        next_read_err: Mutex::new(None),
        current_doc: Mutex::new((
            "rev-2".to_owned(),
            b"watch payload v2".to_vec(),
            t0,
            Vec::new(),
        )),
        change_pages: Mutex::new(VecDeque::from([
            // Intervalle 1, page 1 (has_more=true) -> rev-2
            Ok(DocumentChangesPage {
                changes: vec![doc_meta("gd-mod-1", "rev-2", t0)],
                tombstones: Vec::new(),
                next_cursor: Some("cur-1".to_owned()),
                has_more: true,
                observed_at_ms: t0,
                filtered_out_of_scope_count: 0,
            }),
            // Intervalle 1, page 2 (dupliquée rev-2, has_more=false) -> dédupliquée !
            Ok(DocumentChangesPage {
                changes: vec![doc_meta("gd-mod-1", "rev-2", t0)],
                tombstones: Vec::new(),
                next_cursor: Some("cur-2".to_owned()),
                has_more: false,
                observed_at_ms: t0,
                filtered_out_of_scope_count: 0,
            }),
        ])),
        docs_by_id: Mutex::new(docs_by_id),
    });

    let make_runner = |st: &Arc<MockDocumentState>| {
        let mut map: BTreeMap<ConnectorProvider, Arc<dyn DocumentConnector>> = BTreeMap::new();
        map.insert(
            ConnectorProvider::GoogleDrive,
            Arc::new(FakeDocumentConnector {
                state: Arc::clone(st),
            }),
        );
        ConnectorWatchRunner::new(ConnectorRuntimeConfig {
            document_connectors: map,
            ..ConnectorRuntimeConfig::default()
        })
    };
    let runner = make_runner(&mock_state);

    // 1) Intervalle 1 (T0) : 2 pages engagées, 1 seule application pour rev-2, index invalidé.
    let s1 = runner.poll_due_watches_once(&store, t0).await.unwrap();
    assert_eq!(s1.watches_polled, 1);
    assert_eq!(s1.pages_committed, 2);
    assert_eq!(s1.changes_applied, 1);
    assert_eq!(s1.index_generations_invalidated, 1);
    let idx_state_after_s1: String = tokio::task::block_in_place(|| {
        store
            .read_snapshot(|conn, _| {
                Ok(conn.query_row(
                    "SELECT state FROM index_generations WHERE generation_id = 'idx-gen-1'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap()
    });
    assert_eq!(idx_state_after_s1, "obsolete");

    // 2) Avant échéance (T0 + 30 s < 60 s) -> 0 consultation.
    clock.advance(Duration::from_secs(30));
    let s_early = runner
        .poll_due_watches_once(&store, clock.now_ms())
        .await
        .unwrap();
    assert_eq!(s_early.watches_polled, 0);

    // 3) Pause de la surveillance -> même après 120 s, 0 consultation distante !
    tokio::task::block_in_place(|| {
        store
            .execute_in_writer_tx(WriteCriticality::Normal, |tx, now| {
                tx.execute(
                    "UPDATE connector_watches SET state = 'paused', revision = revision + 1, updated_at_ms = ?1
                     WHERE watch_id = 'watch-142'",
                    [now.as_i64()],
                )?;
                Ok(())
            })
            .unwrap();
    });
    clock.advance(Duration::from_secs(120));
    let calls_before_pause = mock_state.changes_calls.load(Ordering::SeqCst);
    let s_paused = runner
        .poll_due_watches_once(&store, clock.now_ms())
        .await
        .unwrap();
    assert_eq!(s_paused.watches_polled, 0);
    assert_eq!(
        mock_state.changes_calls.load(Ordering::SeqCst),
        calls_before_pause
    );

    // 4) Reprise + Intervalle 2 : modification rev-3 + suppression tombstone gd-del-1.
    let t2 = clock.now_ms();
    tokio::task::block_in_place(|| {
        store
            .execute_in_writer_tx(WriteCriticality::Normal, |tx, now| {
                tx.execute(
                    "UPDATE connector_watches SET state = 'active', revision = revision + 1, updated_at_ms = ?1
                     WHERE watch_id = 'watch-142'",
                    [now.as_i64()],
                )?;
                Ok(())
            })
            .unwrap();
    });
    mock_state.docs_by_id.lock().unwrap().insert(
        "gd-mod-1".to_owned(),
        ("rev-3".to_owned(), b"watch payload v3".to_vec(), t2),
    );
    mock_state
        .change_pages
        .lock()
        .unwrap()
        .push_back(Ok(DocumentChangesPage {
            changes: vec![doc_meta("gd-mod-1", "rev-3", t2)],
            tombstones: vec!["gd-del-1".to_owned()],
            next_cursor: Some("cur-3".to_owned()),
            has_more: false,
            observed_at_ms: t2,
            filtered_out_of_scope_count: 0,
        }));
    let s2 = runner.poll_due_watches_once(&store, t2).await.unwrap();
    assert_eq!(s2.changes_applied, 1);
    assert_eq!(s2.tombstones_applied, 1);
    let del_state: String = tokio::task::block_in_place(|| {
        store
            .read_snapshot(|conn, _| {
                Ok(conn.query_row(
                    "SELECT access_state FROM connector_resources WHERE resource_id = 'res-del-1'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap()
    });
    assert_eq!(del_state, "missing_or_hidden");

    // 4b) Échec transitoire de read_document : le curseur NE doit PAS avancer et last_error_code est enregistré,
    // puis le document est bien ingéré à la passe suivante sans perte silencieuse.
    clock.advance(Duration::from_secs(65));
    let t2b = clock.now_ms();
    mock_state.docs_by_id.lock().unwrap().insert(
        "gd-mod-1".to_owned(),
        ("rev-4".to_owned(), b"watch payload v4".to_vec(), t2b),
    );
    mock_state
        .change_pages
        .lock()
        .unwrap()
        .push_back(Ok(DocumentChangesPage {
            changes: vec![doc_meta("gd-mod-1", "rev-4", t2b)],
            tombstones: Vec::new(),
            next_cursor: Some("cur-4".to_owned()),
            has_more: false,
            observed_at_ms: t2b,
            filtered_out_of_scope_count: 0,
        }));
    *mock_state.next_read_err.lock().unwrap() = Some(ConnectorError::TransportUnavailable {
        reason: "503 temporary read failure".to_owned(),
    });
    let s2_err = runner.poll_due_watches_once(&store, t2b).await.unwrap();
    assert_eq!(s2_err.pages_committed, 0);
    assert_eq!(s2_err.changes_applied, 0);
    let (cur_after_read_err, last_err_after_read_err): (Option<String>, Option<String>) =
        tokio::task::block_in_place(|| {
            store
                .read_snapshot(|conn, _| {
                    Ok(conn.query_row(
                        "SELECT provider_cursor, last_error_code FROM connector_watches WHERE watch_id = 'watch-142'",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )?)
                })
                .unwrap()
        });
    assert_eq!(cur_after_read_err.as_deref(), Some("cur-3"));
    assert!(last_err_after_read_err.is_some());

    // Reprise après rétablissement de read_document : rev-4 ingéré et curseur avancé à cur-4.
    clock.advance(Duration::from_secs(65));
    let t2c = clock.now_ms();
    mock_state
        .change_pages
        .lock()
        .unwrap()
        .push_back(Ok(DocumentChangesPage {
            changes: vec![doc_meta("gd-mod-1", "rev-4", t2c)],
            tombstones: Vec::new(),
            next_cursor: Some("cur-4".to_owned()),
            has_more: false,
            observed_at_ms: t2c,
            filtered_out_of_scope_count: 0,
        }));
    let s2_ok = runner.poll_due_watches_once(&store, t2c).await.unwrap();
    assert_eq!(s2_ok.pages_committed, 1);
    assert_eq!(s2_ok.changes_applied, 1);

    // 5) Réponse RateLimited (120 s) -> conserve cur-4, backoff compte respecté, pas de saut.
    clock.advance(Duration::from_secs(65));
    mock_state
        .change_pages
        .lock()
        .unwrap()
        .push_back(Err(ConnectorError::RateLimited {
            retry_after_ms: Some(120_000),
        }));
    let s_rl = runner
        .poll_due_watches_once(&store, clock.now_ms())
        .await
        .unwrap();
    assert_eq!(s_rl.rate_limits_observed, 1);
    clock.advance(Duration::from_secs(60)); // Toujours dans le backoff de 120 s
    let s_rl_skip = runner
        .poll_due_watches_once(&store, clock.now_ms())
        .await
        .unwrap();
    assert_eq!(s_rl_skip.watches_skipped_rate_limited, 1);
    assert_eq!(s_rl_skip.watches_polled, 0);

    // 6) Redémarrage Store + pilote neuf + curseur expiré -> bascule resync_required & curseur NULL.
    drop(runner);
    let reopened = tokio::task::block_in_place(|| {
        Arc::try_unwrap(store).unwrap().shutdown().unwrap();
        Arc::new(UnleashStore::open(store_cfg).unwrap())
    });
    let cur_after_reopen: Option<String> = tokio::task::block_in_place(|| {
        reopened
            .read_snapshot(|conn, _| {
                Ok(conn.query_row(
                    "SELECT provider_cursor FROM connector_watches WHERE watch_id = 'watch-142'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap()
    });
    assert_eq!(cur_after_reopen.as_deref(), Some("cur-4"));

    let runner2 = make_runner(&mock_state);
    clock.advance(Duration::from_secs(120));
    mock_state
        .change_pages
        .lock()
        .unwrap()
        .push_back(Err(ConnectorError::CursorExpired {
            reason: "410 invalidPageToken".to_owned(),
        }));
    let s_exp = runner2
        .poll_due_watches_once(&reopened, clock.now_ms())
        .await
        .unwrap();
    assert_eq!(s_exp.watches_marked_resync_required, 1);
    let (w_state, w_cur): (String, Option<String>) = tokio::task::block_in_place(|| {
        reopened
            .read_snapshot(|conn, _| {
                Ok(conn.query_row(
                    "SELECT state, provider_cursor FROM connector_watches WHERE watch_id = 'watch-142'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?)
            })
            .unwrap()
    });
    assert_eq!(w_state, "resync_required");
    assert_eq!(w_cur, None);
    drop(runner2);
    tokio::task::block_in_place(|| {
        Arc::try_unwrap(reopened).unwrap().shutdown().unwrap();
    });
}

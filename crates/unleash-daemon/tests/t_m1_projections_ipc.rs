// SPDX-License-Identifier: Apache-2.0
//! REQ-CORE-003/004/010 et REQ-REC-009 : projections IPC et watermark cohérent.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::indexing_slicing
)]
use serde_json::{Map, Value, json};
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::{
    AuthVerifierPort, AuthenticatedSession, DaemonConfig, DaemonStartOutcome, PeerUidAuthVerifier,
    UnleashDaemon,
};
use unleash_domain::{CommandId, ProjectId, RequestId, Revision};
use unleash_protocol::{ClientKind, CommandEnvelope, ErrorCode, ProtocolVersion, QueryEnvelope};
use unleash_testkit::local_test_dir;

struct ScopedTestVerifier;
impl AuthVerifierPort for ScopedTestVerifier {
    fn authenticate_peer(
        &self,
        peer: unleash_platform::PeerCredentials,
        hello: &unleash_protocol::HelloRequest,
    ) -> Result<AuthenticatedSession, unleash_protocol::IpcError> {
        let mut session = PeerUidAuthVerifier.authenticate_peer(peer, hello)?;
        if hello.client_kind == ClientKind::Tui {
            session.allowed_projects = Some([ProjectId::from_u128(0x91)].into_iter().collect());
        }
        Ok(session)
    }
}

fn query(name: &str, project_id: Option<ProjectId>, payload: Value) -> QueryEnvelope {
    let Value::Object(payload) = payload else {
        panic!("objet attendu")
    };
    QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(10),
        query_type: name.into(),
        project_id,
        payload,
    }
}

#[tokio::test]
async fn projections_share_watermark_and_reject_unknown_payload_and_unauthorized_peer() {
    use std::os::unix::fs::PermissionsExt;
    let rdv = local_test_dir("m1-proj-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("m1-proj-data").unwrap();
    let cfg = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        auth_verifier: std::sync::Arc::new(ScopedTestVerifier),
        ..DaemonConfig::default()
    };
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(cfg).await.unwrap() else {
        panic!("daemon attendu")
    };
    let mut client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "test",
    ))
    .await
    .unwrap();
    let pid = ProjectId::from_u128(0x91);
    let receipt = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(1),
            command_id: CommandId::from_u128(2),
            authority_generation: client.hello().authority_generation,
            actor_ref: None,
            project_id: Some(pid),
            aggregate_id: pid.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "CreateProject".into(),
            payload: json!({"name":"IPC", "weight":1})
                .as_object()
                .unwrap()
                .clone(),
        })
        .await
        .unwrap();
    let list = client
        .query(&query("ListProjects", None, json!({})))
        .await
        .unwrap();
    assert_eq!(list.watermark, Some(receipt.event_cursor));
    assert_eq!(list.result.as_array().unwrap().len(), 1);
    for name in ["GetDaemonStatus", "GetHealth", "GetStateSnapshot"] {
        assert!(
            matches!(client.query(&query(name, None, json!({"unexpected":"DO_NOT_ECHO"}))).await, Err(ClientError::Remote(e)) if e.code == ErrorCode::InvalidArgument && !e.message.contains("DO_NOT_ECHO"))
        );
    }
    let one = client
        .query(&query("GetProject", Some(pid), json!({})))
        .await
        .unwrap();
    assert_eq!(one.watermark, Some(receipt.event_cursor));
    assert_eq!(one.result["name"], "IPC");
    let invalid_receipt = query(
        "GetCommandReceipt",
        None,
        json!({"command_id":CommandId::from_u128(2), "unexpected":"DO_NOT_ECHO"}),
    );
    assert!(
        matches!(client.query(&invalid_receipt).await, Err(ClientError::Remote(e)) if e.code == ErrorCode::InvalidArgument && !e.message.contains("DO_NOT_ECHO"))
    );
    for q in [
        query(
            "ReadSettings",
            None,
            json!({"scope_kind":"user", "scope_id":"default"}),
        ),
        query("ReadPolicySummary", None, json!({})),
        query("InspectRecovery", None, json!({})),
    ] {
        let result = client.query(&q).await.unwrap();
        assert_eq!(result.watermark, Some(receipt.event_cursor));
        assert!(result.result.is_object());
    }
    let absent_guard = client
        .query(&query("ReadGuardHealth", None, json!({})))
        .await
        .unwrap();
    assert!(absent_guard.result.is_null());
    assert_eq!(absent_guard.watermark, Some(receipt.event_cursor));
    for name in [
        "ListProjects",
        "GetProject",
        "ReadPolicySummary",
        "InspectRecovery",
        "ReadGuardHealth",
    ] {
        assert!(
            matches!(client.query(&query(name, Some(pid), json!({"surprise":"secret"}))).await, Err(ClientError::Remote(e)) if e.code == ErrorCode::InvalidArgument && !e.message.contains("secret"))
        );
    }
    assert!(
        matches!(client.query(&query("GetProject", None, json!({}))).await, Err(ClientError::Remote(e)) if e.code == ErrorCode::InvalidArgument)
    );
    let mut probe = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Probe,
        "test",
    ))
    .await
    .unwrap();
    assert!(
        matches!(probe.query(&query("ListProjects", None, json!({}))).await, Err(ClientError::Remote(e)) if e.code == ErrorCode::CapabilityDenied)
    );
    let socket = handle.socket_path().to_path_buf();
    let binary = std::path::PathBuf::from(env!("CARGO_BIN_EXE_unleashd")).with_file_name("unleash");
    let cli_list = tokio::task::spawn_blocking(move || {
        std::process::Command::new(binary)
            .arg("--socket")
            .arg(socket)
            .args(["--json", "project", "list"])
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(
        cli_list.status.success(),
        "CLI failed: {}",
        String::from_utf8_lossy(&cli_list.stderr)
    );
    let list_json: Value = serde_json::from_slice(&cli_list.stdout).unwrap();
    assert_eq!(list_json["result"][0]["name"], "IPC");
    assert_eq!(
        list_json["watermark"]["sequence"],
        receipt.event_cursor.sequence.as_u64()
    );
    let other_pid = ProjectId::from_u128(0x92);
    client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(11),
            command_id: CommandId::from_u128(12),
            authority_generation: client.hello().authority_generation,
            actor_ref: None,
            project_id: Some(other_pid),
            aggregate_id: other_pid.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "CreateProject".into(),
            payload: json!({"name":"autre", "weight":1})
                .as_object()
                .unwrap()
                .clone(),
        })
        .await
        .unwrap();
    let mut scoped = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Tui,
        "test",
    ))
    .await
    .unwrap();
    let restricted = scoped
        .query(&query("ListProjects", None, json!({})))
        .await
        .unwrap();
    assert_eq!(restricted.result.as_array().unwrap().len(), 1);
    assert_eq!(restricted.result[0]["project_id"], pid.to_string());
    assert!(
        matches!(scoped.query(&query("GetProject", Some(other_pid), json!({}))).await, Err(ClientError::Remote(e)) if e.code == ErrorCode::ScopeDenied)
    );
    // Déclarer un projet permis ne prouve pas la provenance du reçu créé dans un autre projet.
    for claimed_project in [Some(pid), None] {
        let receipt_query = query(
            "GetCommandReceipt",
            claimed_project,
            json!({"command_id":CommandId::from_u128(12)}),
        );
        assert!(
            matches!(scoped.query(&receipt_query).await, Err(ClientError::Remote(e)) if e.code == ErrorCode::ScopeDenied)
        );
    }
    for q in [
        query("ReadPolicySummary", Some(pid), json!({})),
        query("InspectRecovery", None, json!({})),
        query("ReadGuardHealth", None, json!({})),
        query(
            "ReadSettings",
            None,
            json!({"scope_kind":"user", "scope_id":"default"}),
        ),
    ] {
        assert!(
            matches!(scoped.query(&q).await, Err(ClientError::Remote(e)) if e.code == ErrorCode::ScopeDenied)
        );
    }
    let _ = Map::<String, Value>::new();
    handle.shutdown_graceful("test").await.unwrap();
}

#[tokio::test]
async fn q14_inspect_recovery_4096_capsule_actions_fits_ipc_frame_without_disconnect() {
    use std::os::unix::fs::PermissionsExt;
    use unleash_domain::{
        ActionId, AuthorityGeneration, BackupId, DaemonEpoch, Fence, RestoreId, Sequence,
        Sha256Digest, StreamId, TimestampMs,
    };
    use unleash_protocol::MAX_FRAME_BYTES;
    use unleash_store::{
        CapsuleActionDelta, CapsuleCoverage, CapsuleDispatchDelta, RestoreCapsule, StoreConfig,
        UnleashStore, WriteCriticality,
    };

    let rdv = local_test_dir("q14-rec-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("q14-rec-data").unwrap();

    // Seed 1 active ledger unknown action + 1 capsule containing 4 096 actions & 12 288 dispatches
    let payload_hash = Sha256Digest::from_bytes(b"q14-4096-recovery-payload");
    let ph_str = payload_hash.as_prefixed_str();
    let active_aid = ActionId::from_u128(0x6ea0_0001);
    let mut actions = Vec::with_capacity(4096);
    let mut dispatches = Vec::with_capacity(4096 * 3);
    for idx in 0_u128..4096 {
        let aid = ActionId::from_u128((0x6ea1 << 96) | (100 + idx));
        actions.push(CapsuleActionDelta {
            source_state: Some(String::from("dispatching")),
            run_id: None,
            invocation_id: None,
            project_id: None,
            payload_hash: Some(payload_hash),
            source_revision: 5,
            action_id: aid,
            scope_id: String::from("audit"),
            state: String::from("outcome_unknown"),
            reconcile_strategy: String::from("observe_then_decide"),
            settled_micros: None,
            reserved_unknown_micros: None,
            account_id: None,
        });
        for (ordinal, label) in [(9, "first-nine"), (7, "seven"), (9, "last-nine")] {
            dispatches.push(CapsuleDispatchDelta {
                dispatch_id: format!("{label}-{idx}"),
                action_id: aid,
                ordinal,
                adapter_id: String::from("audit-fixture"),
                request_hash: payload_hash,
                provider_request_id: None,
                started_at_ms: TimestampMs::new(1),
                ended_at_ms: None,
                transport_state: String::from("unknown"),
                receipt_hash: (label == "last-nine").then_some(payload_hash),
            });
        }
    }

    let restore_id = RestoreId::from_u128(0x6ea1_0001);
    let rcpt_id = unleash_domain::ReceiptId::from_u128(0x6ea1_0002);
    let backup_id = BackupId::from_u128(0x6ea1_0003);
    let src_auth = AuthorityGeneration::from_u128(0x6ea1_0004);
    let capsule = RestoreCapsule {
        restore_id,
        command_receipt_id: rcpt_id,
        backup_id,
        source_authority_generation: src_auth,
        snapshot_stream_id: StreamId::from_u128(0x6ea1_0005),
        snapshot_sequence: Sequence::new(0),
        coverage: CapsuleCoverage::Complete,
        affected_scopes: vec![String::from("audit")],
        actions,
        dispatches,
        tombstones: Vec::new(),
        manifest_entries: Vec::new(),
        budget_reservations: Vec::new(),
        receipts: Vec::new(),
        inbox_consumptions: Vec::new(),
        sealed_at_ms: TimestampMs::new(100),
    };
    let cap_bytes = serde_json::to_vec(&capsule).unwrap();
    let cap_digest = Sha256Digest::from_bytes(&cap_bytes);

    let data_path = data.path().to_path_buf();
    tokio::task::spawn_blocking(move || {
        let store_cfg = StoreConfig::new(&data_path);
        let store = UnleashStore::open(store_cfg.clone()).unwrap();
        store
            .register_principal("p-q14", "user", "user:q14")
            .unwrap();
        let tgt_auth = store.active_authority_generation().unwrap();
        std::fs::create_dir_all(&store_cfg.artifacts_dir).unwrap();
        let cap_name = "q14-capsule-4096.json";
        std::fs::write(store_cfg.artifacts_dir.join(cap_name), &cap_bytes).unwrap();
        let cap_len = i64::try_from(cap_bytes.len()).unwrap();
        let cap_hash_s = cap_digest.as_prefixed_str();
        let active_aid_s = active_aid.to_string();
        let auth_s = tgt_auth.to_string();
        let epoch_i = i64::try_from(DaemonEpoch::new(1).as_u64()).unwrap();
        let fence_i = i64::try_from(Fence::new(1).as_u64()).unwrap();
        let rid_s = restore_id.to_string();
        let rcpt_s = rcpt_id.to_string();
        let bid_s = backup_id.to_string();
        let src_auth_s = src_auth.to_string();

        store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                tx.execute(
                    "INSERT INTO actions(
                        action_id, origin_kind, control_principal_id, action_type, payload_hash,
                        policy_revision, authority_generation, daemon_epoch, fence,
                        state, reconcile_strategy, revision, created_at_ms, updated_at_ms
                     ) VALUES(
                        ?1, 'control_plane', 'p-q14', 'webhook', ?2,
                        1, ?3, ?4, ?5, 'outcome_unknown', 'observe_then_decide', 1, ?6, ?6
                     )",
                    rusqlite::params![active_aid_s, ph_str, auth_s, epoch_i, fence_i, now.as_i64()],
                )?;
                tx.execute(
                    "INSERT INTO object_records(
                        object_hash, object_generation, relative_path, byte_length,
                        media_type, state, created_at_ms
                     ) VALUES(?1, 1, ?2, ?3, 'application/json', 'live', ?4)",
                    rusqlite::params![cap_hash_s, cap_name, cap_len, now.as_i64()],
                )?;
                tx.execute(
                    "INSERT INTO restore_imports(
                        restore_id, command_receipt_id, backup_id,
                        source_authority_generation, target_authority_generation,
                        capsule_object_hash, coverage, state, frozen_scopes_json, revision
                     ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, 'complete', 'activated', '[]', 1)",
                    rusqlite::params![rid_s, rcpt_s, bid_s, src_auth_s, auth_s, cap_hash_s],
                )?;
                Ok(())
            })
            .unwrap();
        store.shutdown().unwrap();
    })
    .await
    .unwrap();

    let cfg = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        ..DaemonConfig::default()
    };
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(cfg).await.unwrap() else {
        panic!("daemon attendu démarré");
    };

    let mut client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "q14-test",
    ))
    .await
    .unwrap();

    let resp = client
        .query(&query("InspectRecovery", None, json!({})))
        .await
        .expect("InspectRecovery ne doit jamais couper l'IPC pour 4 096 actions");
    let frame_bytes = serde_json::to_vec(&resp).unwrap().len();
    assert!(
        frame_bytes <= MAX_FRAME_BYTES,
        "la trame QueryResponse ({frame_bytes}) dépasse MAX_FRAME_BYTES ({MAX_FRAME_BYTES})"
    );
    assert!(
        resp.result["truncation_warning"].as_str().is_some(),
        "un avertissement explicite truncation_warning est attendu"
    );
    let imports = resp.result["restore_imports"].as_array().unwrap();
    assert_eq!(imports.len(), 1);
    assert!(imports[0]["capsule_error"].is_null());
    assert_eq!(
        imports[0]["capsule_object_hash"],
        cap_digest.as_prefixed_str()
    );

    let items = resp.result["items"].as_array().unwrap();
    assert_eq!(items.len(), 4097);
    assert_eq!(items[0]["action_id"], active_aid.to_string());
    assert_eq!(
        items[1]["action_id"],
        ActionId::from_u128((0x6ea1 << 96) | 0x0064).to_string()
    );
    assert_eq!(
        items[4096]["action_id"],
        ActionId::from_u128((0x6ea1 << 96) | 0x1063).to_string()
    );

    // La connexion client reste vivante et saine après InspectRecovery dense.
    let health = client
        .query(&query("GetHealth", None, json!({})))
        .await
        .expect("client encore connecté après InspectRecovery");
    assert!(health.result.is_object());

    // La commande CLI réelle `unleash --json recovery` sort avec code 0 et JSON valide.
    let socket = handle.socket_path().to_path_buf();
    let binary = std::path::PathBuf::from(env!("CARGO_BIN_EXE_unleashd")).with_file_name("unleash");
    let cli_rec = tokio::task::spawn_blocking(move || {
        std::process::Command::new(binary)
            .arg("--socket")
            .arg(socket)
            .args(["--json", "recovery"])
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(
        cli_rec.status.success(),
        "CLI recovery failed ({:?}): {}",
        cli_rec.status,
        String::from_utf8_lossy(&cli_rec.stderr)
    );
    let cli_json: Value = serde_json::from_slice(&cli_rec.stdout).unwrap();
    assert_eq!(cli_json["result"]["items"].as_array().unwrap().len(), 4097);

    handle.shutdown_graceful("q14 done").await.unwrap();
}

#[tokio::test]
async fn sec_p2_1_scoped_session_does_not_leak_foreign_dead_letters_or_global_telemetry() {
    use std::os::unix::fs::PermissionsExt;
    use unleash_store::{StoreConfig, UnleashStore, WriteCriticality};

    let rdv = local_test_dir("sec-p2-1-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("sec-p2-1-data").unwrap();
    let allowed_pid = ProjectId::from_u128(0x91);
    let foreign_pid = ProjectId::from_u128(0x92);

    // D'abord injecter une dead letter appartenant au projet étranger (0x92).
    {
        let data_clone = data.path().to_path_buf();
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(StoreConfig::new(data_clone)).unwrap();
            let stream_id = store.daemon_state().unwrap().stream_id;
            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    let foreign_event_id = uuid::Uuid::from_u128(0xDEAD_0092).to_string();
                    let foreign_proj = foreign_pid.to_string();
                    let payload_hash = format!("sha256:{:064x}", 1_u64);
                    tx.execute(
                        "INSERT INTO events(event_id,stream_id,aggregate_type,aggregate_id,aggregate_revision,
                            event_ordinal,event_type,schema_version,project_id,actor_ref,actor_id,
                            occurred_at_ms,recorded_at_ms,payload_json,payload_state,payload_hash,sensitivity,
                            causation_kind,causation_id,correlation_id)
                         VALUES(?1,?2,'project',?3,1,0,'ProjectCreated',1,?3,'user:seed','user:seed',
                            ?4,?4,'{\"secret\":\"foreign-dlq\"}','full',?5,'project','external',?1,?1)",
                        rusqlite::params![foreign_event_id, stream_id.to_string(), foreign_proj, now.as_i64(), payload_hash],
                    )?;
                    tx.execute(
                        "INSERT INTO outbox(event_id,destination,state,delivery_attempt,next_attempt_at_ms,delivery_key,last_error)
                         VALUES(?1,'foreign-hook','dead_letter',3,?2,'key-foreign-dlq','secret foreign error')",
                        rusqlite::params![foreign_event_id, now.as_i64()],
                    )?;
                    Ok(())
                })
                .unwrap();
            store.shutdown().unwrap();
        })
        .await
        .unwrap();
    }

    let cfg = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        auth_verifier: std::sync::Arc::new(ScopedTestVerifier),
        ..DaemonConfig::default()
    };
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(cfg).await.unwrap() else {
        panic!("daemon attendu");
    };

    // Un client non restreint (Cli) voit la dead letter étrangère et la télémétrie globale.
    let mut admin = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "sec-p2-1-admin",
    ))
    .await
    .unwrap();
    let admin_status = admin
        .query(&query("GetDaemonStatus", None, json!({})))
        .await
        .unwrap();
    assert_eq!(admin_status.result["dead_letter_count"], 1);
    assert_eq!(
        admin_status.result["dead_letter"].as_array().unwrap().len(),
        1
    );
    assert!(admin_status.result["owner_uid"].is_number());
    assert!(admin_status.result["daemon_instance_id"].is_string());

    let admin_health = admin
        .query(&query("GetHealth", None, json!({})))
        .await
        .unwrap();
    assert_eq!(
        admin_health.result["dead_letter"].as_array().unwrap().len(),
        1
    );
    assert_eq!(admin_health.result["status"], "degraded");
    assert!(admin_health.result["sqlite_runtime"].is_object());
    assert!(admin_health.result["wal_telemetry"].is_object());

    // Une session restreinte à 0x91 ne doit voir NI les dead letters de 0x92, NI la télémétrie globale.
    let mut scoped = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Tui,
        "sec-p2-1-scoped",
    ))
    .await
    .unwrap();
    let scoped_status = scoped
        .query(&query("GetDaemonStatus", None, json!({})))
        .await
        .unwrap();
    assert_eq!(scoped_status.result["dead_letter_count"], 0);
    assert!(
        scoped_status.result["dead_letter"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(scoped_status.result["owner_uid"].is_null());
    assert!(scoped_status.result["daemon_instance_id"].is_null());

    let scoped_health = scoped
        .query(&query("GetHealth", None, json!({})))
        .await
        .unwrap();
    assert!(
        scoped_health.result["dead_letter"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(scoped_health.result["status"], "healthy");
    assert!(scoped_health.result["sqlite_runtime"].is_null());
    assert!(scoped_health.result["wal_telemetry"].is_null());
    assert!(scoped_health.result["browser_runtimes"].is_null());

    // Si une dead letter appartient au projet autorisé 0x91, elle seule devient visible au client restreint.
    admin
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0x9101),
            command_id: CommandId::from_u128(0x9102),
            authority_generation: admin.hello().authority_generation,
            actor_ref: None,
            project_id: Some(allowed_pid),
            aggregate_id: allowed_pid.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "CreateProject".into(),
            payload: json!({"name": "Allowed", "weight": 1})
                .as_object()
                .unwrap()
                .clone(),
        })
        .await
        .unwrap();
    handle
        .shutdown_graceful("restart-with-allowed-dlq")
        .await
        .unwrap();

    {
        let data_clone = data.path().to_path_buf();
        tokio::task::spawn_blocking(move || {
            let store = UnleashStore::open(StoreConfig::new(data_clone)).unwrap();
            let stream_id = store.daemon_state().unwrap().stream_id;
            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                    let allowed_event_id = uuid::Uuid::from_u128(0xDEAD_0091).to_string();
                    let payload_hash = format!("sha256:{:064x}", 2_u64);
                    tx.execute(
                        "INSERT INTO events(event_id,stream_id,aggregate_type,aggregate_id,aggregate_revision,
                            event_ordinal,event_type,schema_version,project_id,actor_ref,actor_id,
                            occurred_at_ms,recorded_at_ms,payload_json,payload_state,payload_hash,sensitivity,
                            causation_kind,causation_id,correlation_id)
                         VALUES(?1,?2,'project',?3,2,0,'ProjectUpdated',1,?3,'user:seed','user:seed',
                            ?4,?4,'{}','full',?5,'project','external',?1,?1)",
                        rusqlite::params![allowed_event_id, stream_id.to_string(), allowed_pid.to_string(), now.as_i64(), payload_hash],
                    )?;
                    tx.execute(
                        "INSERT INTO outbox(event_id,destination,state,delivery_attempt,next_attempt_at_ms,delivery_key,last_error)
                         VALUES(?1,'allowed-hook','dead_letter',3,?2,'key-allowed-dlq','allowed project err')",
                        rusqlite::params![allowed_event_id, now.as_i64()],
                    )?;
                    Ok(())
                })
                .unwrap();
            store.shutdown().unwrap();
        })
        .await
        .unwrap();
    }

    let cfg2 = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        auth_verifier: std::sync::Arc::new(ScopedTestVerifier),
        ..DaemonConfig::default()
    };
    let DaemonStartOutcome::Started(handle2) = UnleashDaemon::start(cfg2).await.unwrap() else {
        panic!("daemon 2 attendu");
    };
    let mut scoped2 = UnleashClient::connect(ClientConfig::new(
        handle2.socket_path().to_path_buf(),
        ClientKind::Tui,
        "sec-p2-1-scoped-2",
    ))
    .await
    .unwrap();
    let status2 = scoped2
        .query(&query("GetDaemonStatus", None, json!({})))
        .await
        .unwrap();
    assert_eq!(status2.result["dead_letter_count"], 1);
    let health2 = scoped2
        .query(&query("GetHealth", None, json!({})))
        .await
        .unwrap();
    let dls = health2.result["dead_letter"].as_array().unwrap();
    assert_eq!(dls.len(), 1);
    assert_eq!(dls[0]["consumer_id"], "allowed-hook");
    assert_eq!(health2.result["status"], "degraded");

    handle2.shutdown_graceful("sec-p2-1 done").await.unwrap();
}

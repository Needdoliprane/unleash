// SPDX-License-Identifier: Apache-2.0
//! REQ-CORE-004 : preuve administrative liée au daemon et contrôlée sur UDS.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::indexing_slicing
)]
use serde_json::{Map, json};
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::{DaemonConfig, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{CommandId, ProjectId, RequestId, Revision};
use unleash_platform::read_admin_credential;
use unleash_protocol::{
    AdminProof, ClientKind, CommandEnvelope, ErrorCode, HelloRequest, HelloResponse,
    ProtocolVersion, QueryEnvelope,
};
use unleash_testkit::local_test_dir;

async fn raw_hello(socket: &std::path::Path, kind: ClientKind, proof: AdminProof) -> HelloResponse {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::UnixStream::connect(socket).await.unwrap();
    let request = HelloRequest {
        protocol_version: ProtocolVersion,
        client_kind: kind,
        client_version: "test".into(),
        capabilities: Vec::new(),
        admin_proof: Some(proof),
    };
    let bytes = serde_json::to_vec(&request).unwrap();
    stream
        .write_all(&(u32::try_from(bytes.len()).unwrap()).to_be_bytes())
        .await
        .unwrap();
    stream.write_all(&bytes).await.unwrap();
    let mut length = [0_u8; 4];
    stream.read_exact(&mut length).await.unwrap();
    let mut response = vec![0; u32::from_be_bytes(length) as usize];
    stream.read_exact(&mut response).await.unwrap();
    serde_json::from_slice(&response).unwrap()
}

async fn malformed_hello_does_not_echo(socket: &std::path::Path) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let marker = "sensitive-invalid-proof";
    let body = json!({"protocol_version":"unleash.ipc.v2", "client_kind":"cli", "client_version":"test", "capabilities":[], "admin_proof":marker}).to_string();
    let mut stream = tokio::net::UnixStream::connect(socket).await.unwrap();
    stream
        .write_all(&u32::try_from(body.len()).unwrap().to_be_bytes())
        .await
        .unwrap();
    stream.write_all(body.as_bytes()).await.unwrap();
    let mut len = [0_u8; 4];
    stream.read_exact(&mut len).await.unwrap();
    let mut response = vec![0_u8; u32::from_be_bytes(len) as usize];
    stream.read_exact(&mut response).await.unwrap();
    let response = std::str::from_utf8(&response).unwrap();
    assert!(!response.contains(marker));
    assert!(response.contains("Handshake Hello invalide"));
}

#[tokio::test]
async fn admin_requires_proof_and_reloads_after_daemon_rotation() {
    use std::os::unix::fs::PermissionsExt;
    let rdv = local_test_dir("m1-admin-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("m1-admin-data").unwrap();
    let cfg = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        ..DaemonConfig::default()
    };
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(cfg.clone()).await.unwrap()
    else {
        panic!("daemon attendu")
    };
    let proof1 = read_admin_credential(rdv.path()).unwrap().unwrap();
    let socket = handle.socket_path().to_path_buf();
    malformed_hello_does_not_echo(&socket).await;
    let wrong = raw_hello(&socket, ClientKind::Cli, AdminProof::from_bytes([0; 32])).await;
    assert!(!wrong.capabilities.iter().any(|cap| cap == "administer"));
    let probe_with_proof = raw_hello(
        &socket,
        ClientKind::Probe,
        AdminProof::from_hex(&proof1).unwrap(),
    )
    .await;
    assert!(
        !probe_with_proof
            .capabilities
            .iter()
            .any(|cap| cap == "administer")
    );
    let worker_with_proof = raw_hello(
        &socket,
        ClientKind::Worker,
        AdminProof::from_hex(&proof1).unwrap(),
    )
    .await;
    assert!(
        !worker_with_proof
            .capabilities
            .iter()
            .any(|cap| cap == "administer")
    );
    let mut unprivileged = UnleashClient::connect(
        ClientConfig::new(socket.clone(), ClientKind::Cli, "test").without_admin_credential(),
    )
    .await
    .unwrap();
    let status = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(1),
        query_type: "GetDaemonStatus".into(),
        project_id: None,
        payload: Map::new(),
    };
    assert!(unprivileged.query(&status).await.is_ok());
    let private = QueryEnvelope {
        query_type: "ListProjects".into(),
        ..status.clone()
    };
    assert!(
        matches!(unprivileged.query(&private).await, Err(ClientError::Remote(e)) if e.code == ErrorCode::CapabilityDenied)
    );
    let credential_path = rdv.path().join(unleash_platform::ADMIN_PROOF_FILENAME);
    std::fs::remove_file(&credential_path).unwrap();
    let mut missing =
        UnleashClient::connect(ClientConfig::new(socket.clone(), ClientKind::Cli, "test"))
            .await
            .unwrap();
    assert!(missing.query(&status).await.is_ok());
    assert!(
        matches!(missing.query(&private).await, Err(ClientError::Remote(e)) if e.code == ErrorCode::CapabilityDenied)
    );
    unleash_platform::write_private_file_atomic(&credential_path, b"invalid").unwrap();
    let mut malformed =
        UnleashClient::connect(ClientConfig::new(socket.clone(), ClientKind::Cli, "test"))
            .await
            .unwrap();
    assert!(malformed.query(&status).await.is_ok());
    assert!(
        matches!(malformed.query(&private).await, Err(ClientError::Remote(e)) if e.code == ErrorCode::CapabilityDenied && !e.message.contains("invalid"))
    );
    unleash_platform::write_private_file_atomic(&credential_path, proof1.as_bytes()).unwrap();
    std::fs::set_permissions(&credential_path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let mut insecure_file =
        UnleashClient::connect(ClientConfig::new(socket.clone(), ClientKind::Cli, "test"))
            .await
            .unwrap();
    assert!(
        matches!(insecure_file.query(&private).await, Err(ClientError::Remote(e)) if e.code == ErrorCode::CapabilityDenied)
    );
    std::fs::set_permissions(&credential_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let mut unsafe_config = ClientConfig::new(socket.clone(), ClientKind::Cli, "test");
    unsafe_config.verify_socket_security = false;
    let mut unsafe_connection = UnleashClient::connect(unsafe_config).await.unwrap();
    assert!(
        matches!(unsafe_connection.query(&private).await, Err(ClientError::Remote(e)) if e.code == ErrorCode::CapabilityDenied)
    );
    let pid = ProjectId::from_u128(0xa1);
    let cmd = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(2),
        command_id: CommandId::from_u128(3),
        authority_generation: unprivileged.hello().authority_generation,
        actor_ref: None,
        project_id: Some(pid),
        aggregate_id: pid.as_uuid(),
        expected_revision: Revision::INITIAL,
        command_type: "CreateProject".into(),
        payload: json!({"name":"authed", "weight":1})
            .as_object()
            .unwrap()
            .clone(),
    };
    let mut denied_cmd = cmd.clone();
    denied_cmd
        .payload
        .insert("untrusted_secret".into(), json!("DO_NOT_RECORD_ME"));
    for _ in 0..2 {
        assert!(
            matches!(unprivileged.send_command(&denied_cmd).await, Err(ClientError::Remote(e)) if e.code == ErrorCode::CapabilityDenied)
        );
    }
    // Une panne du writer ne transforme pas le refus en succès ni en faux audit.
    let blocker = rusqlite::Connection::open(data.path().join("unleash-authority.db")).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
    let mut failed_audit = denied_cmd.clone();
    failed_audit.command_id = CommandId::from_u128(99);
    assert!(
        matches!(unprivileged.send_command(&failed_audit).await, Err(ClientError::Remote(e)) if e.code == ErrorCode::CapabilityDenied && e.message.contains("audit"))
    );
    blocker.execute_batch("ROLLBACK").unwrap();
    let mut admin =
        UnleashClient::connect(ClientConfig::new(socket.clone(), ClientKind::Cli, "test"))
            .await
            .unwrap();
    let before = admin.query(&private).await.unwrap();
    assert!(before.result.as_array().unwrap().is_empty());
    admin.send_command(&cmd).await.unwrap();
    assert_eq!(
        admin
            .query(&private)
            .await
            .unwrap()
            .result
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let mut probe = UnleashClient::connect(ClientConfig::new(socket, ClientKind::Probe, "test"))
        .await
        .unwrap();
    assert!(
        matches!(probe.query(&private).await, Err(ClientError::Remote(e)) if e.code == ErrorCode::CapabilityDenied)
    );
    handle.shutdown_graceful("test").await.unwrap();
    assert!(read_admin_credential(rdv.path()).unwrap().is_none());
    let DaemonStartOutcome::Started(handle2) = UnleashDaemon::start(cfg).await.unwrap() else {
        panic!("daemon redémarré attendu")
    };
    let proof2 = read_admin_credential(rdv.path()).unwrap().unwrap();
    assert!(*proof1 != *proof2);
    let conn = rusqlite::Connection::open(data.path().join("unleash-authority.db")).unwrap();
    let (count, text): (i64, String) = conn.query_row("SELECT COUNT(*), COALESCE(GROUP_CONCAT(alert_id || subject_kind || subject_id || summary), '') FROM alerts WHERE kind = 'security_denial'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!(count, 1);
    assert!(!text.contains("DO_NOT_RECORD_ME"));
    let stale = raw_hello(
        handle2.socket_path(),
        ClientKind::Cli,
        AdminProof::from_hex(&proof1).unwrap(),
    )
    .await;
    assert!(!stale.capabilities.iter().any(|cap| cap == "administer"));
    admin.reconnect().await.unwrap();
    assert_eq!(
        admin
            .query(&private)
            .await
            .unwrap()
            .result
            .as_array()
            .unwrap()
            .len(),
        1
    );
    handle2.shutdown_graceful("test").await.unwrap();
}

#[tokio::test]
async fn web_operator_identity_records_distinct_actors_and_rejects_forgery() {
    use rusqlite::{Connection, OpenFlags};
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use unleash_action_broker::{GUARD_PORT_PROTOCOL_VERSION, GuardConstraint};
    use unleash_guard_adapter::wire::{
        GuardEvaluateResponseV1_1, ReasonEntryV1_1, WireCapabilitiesResponse,
    };
    use unleash_guard_adapter::{
        APPROVAL_V1_PROFILE_ID, CONTRACT_VERSION_V1_1, DEFAULT_CONTRACT_VERSION,
        GuardHealthResponse, WireGuardDecision, WireHealthStatus,
    };

    // Tiny typed GuardPort returning Phase 1 RequireApproval (and Allow on Phase 2)
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let guard_addr = listener.local_addr().unwrap();
    let guard_task = tokio::spawn(async move {
        let mut seq = 0u64;
        while let Ok((mut stream, _)) = listener.accept().await {
            seq += 1;
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut buf = [0_u8; 4096];
                let mut header_end = None;
                let mut content_len = 0_usize;
                loop {
                    let Ok(Ok(n)) = tokio::time::timeout(
                        std::time::Duration::from_secs(2),
                        stream.read(&mut buf),
                    )
                    .await
                    else {
                        break;
                    };
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if header_end.is_none()
                        && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let head = String::from_utf8_lossy(&raw[..pos]);
                        content_len = head
                            .lines()
                            .find_map(|line| {
                                let (k, v) = line.split_once(':')?;
                                k.eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                    }
                    if let Some(end) = header_end
                        && raw.len() >= end + content_len
                    {
                        break;
                    }
                }
                let Some(end) = header_end else { return };
                let head = String::from_utf8_lossy(&raw[..end - 4]);
                let path = head
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("");
                let body = &raw[end..(end + content_len).min(raw.len())];
                let now_ms = chrono::Utc::now().timestamp_millis();
                let resp = match path {
                    "/v1/capabilities" => serde_json::to_string(&WireCapabilitiesResponse {
                        schema_version: String::from(DEFAULT_CONTRACT_VERSION),
                        protocol_version: String::from(GUARD_PORT_PROTOCOL_VERSION),
                        contract_versions: vec![
                            String::from(DEFAULT_CONTRACT_VERSION),
                            String::from(CONTRACT_VERSION_V1_1),
                        ],
                        mapping_profiles: vec![String::from(APPROVAL_V1_PROFILE_ID)],
                        default_mapping_profile: String::from(APPROVAL_V1_PROFILE_ID),
                        supports_revocation: true,
                        supports_suspend_resume: false,
                        supports_execute_authorized_action: false,
                        supports_remote_approval: true,
                        supports_remote_policy_write: false,
                        supports_policy_summary: true,
                        supports_audit_reference: true,
                        supported_obligations: Vec::new(),
                        supported_effect_classes: vec![String::from("local_write")],
                        max_timeout_ms: 60_000,
                        recommended_timeout_ms: 5_000,
                        checked_at_ms: now_ms,
                        signature_sha256: None,
                    })
                    .unwrap(),
                    "/v1/health" => serde_json::to_string(&GuardHealthResponse {
                        schema_version: String::from(DEFAULT_CONTRACT_VERSION),
                        status: WireHealthStatus::Healthy,
                        contract_version: String::from(DEFAULT_CONTRACT_VERSION),
                        policy_version: String::from("1"),
                        checked_at_ms: now_ms,
                        signature_sha256: None,
                    })
                    .unwrap(),
                    "/v1/evaluate" => {
                        let req_json: serde_json::Value =
                            serde_json::from_slice(body).unwrap_or(json!({}));
                        let req_id = req_json["request_id"].as_str().unwrap().to_owned();
                        let intent_digest = req_json["intent_digest"].as_str().unwrap().to_owned();
                        let auth_eval_id = req_json["authorization_evaluation_id"]
                            .as_str()
                            .unwrap()
                            .to_owned();
                        let is_phase2 = req_json["approval_resolution"].is_object();
                        let guard_eval_id = format!("guard-op-{seq}");
                        if is_phase2 {
                            serde_json::to_string(&GuardEvaluateResponseV1_1 {
                                schema_version: String::from(CONTRACT_VERSION_V1_1),
                                request_id: req_id,
                                authorization_evaluation_id: auth_eval_id,
                                decision: WireGuardDecision::Allow,
                                evaluation_id: guard_eval_id,
                                policy_version: String::from("1"),
                                policy_revision: 1,
                                reason_code: String::from("APPROVAL_GRANTED"),
                                reason_message: String::from("ok"),
                                reasons: vec![ReasonEntryV1_1 {
                                    code: String::from("APPROVAL_GRANTED"),
                                    message: String::from("ok"),
                                    source: String::from("approval"),
                                }],
                                expires_at_ms: Some(now_ms + 120_000),
                                constraints: Vec::new(),
                                audit_ref: format!("audit:op:{seq}"),
                                request_hash: format!("sha256:{}", "a".repeat(64)),
                                signature_sha256: None,
                            })
                            .unwrap()
                        } else {
                            let approval_request_id = format!("apr_op_{seq}");
                            let mut params = BTreeMap::new();
                            params.insert(
                                String::from("profile"),
                                String::from(APPROVAL_V1_PROFILE_ID),
                            );
                            params.insert(
                                String::from("approval_request_id"),
                                approval_request_id.clone(),
                            );
                            params.insert(String::from("approval_digest"), intent_digest);
                            params.insert(String::from("evaluation_id"), guard_eval_id.clone());
                            params.insert(String::from("tenant_id"), String::from("local"));
                            params.insert(String::from("subject_key"), String::from("uid:test"));
                            params.insert(
                                String::from("expires_at_ms"),
                                (now_ms + 120_000).to_string(),
                            );
                            serde_json::to_string(&GuardEvaluateResponseV1_1 {
                                schema_version: String::from(CONTRACT_VERSION_V1_1),
                                request_id: req_id,
                                authorization_evaluation_id: auth_eval_id,
                                decision: WireGuardDecision::RequireApproval,
                                evaluation_id: guard_eval_id,
                                policy_version: String::from("1"),
                                policy_revision: 1,
                                reason_code: String::from("POLICY_APPROVAL_REQUIRED"),
                                reason_message: String::from("operator approval required"),
                                reasons: vec![ReasonEntryV1_1 {
                                    code: String::from("POLICY_APPROVAL_REQUIRED"),
                                    message: String::from("operator approval required"),
                                    source: String::from("policy"),
                                }],
                                expires_at_ms: Some(now_ms + 120_000),
                                constraints: vec![GuardConstraint {
                                    constraint_id: approval_request_id,
                                    kind: String::from("unleash.approval_v1.request"),
                                    parameters: params,
                                    contradiction_group: None,
                                    continuous: false,
                                }],
                                audit_ref: format!("audit:op:{seq}"),
                                request_hash: format!("sha256:{}", "a".repeat(64)),
                                signature_sha256: None,
                            })
                            .unwrap()
                        }
                    }
                    _ => String::from("{}"),
                };
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}",
                    resp.len()
                );
                let _ = stream.write_all(reply.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    let rdv = local_test_dir("m1-web-op-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("m1-web-op-data").unwrap();
    let cfg = DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        allow_loopback_http_guard: true,
        ..DaemonConfig::default()
    };
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(cfg).await.unwrap() else {
        panic!("daemon attendu");
    };
    let socket = handle.socket_path().to_path_buf();

    // 1. Forged operator identity without AdminProof OR via non-GUI ClientKind MUST fail closed
    assert!(
        UnleashClient::connect(
            ClientConfig::new(socket.clone(), ClientKind::Gui, "web-forgery")
                .without_admin_credential()
                .with_capabilities(vec![String::from("unleash.operator:oidc:alice")]),
        )
        .await
        .is_err(),
        "AUD-UNL-022: GUI sans AdminProof ne doit jamais pouvoir attester un opérateur"
    );
    assert!(
        UnleashClient::connect(
            ClientConfig::new(socket.clone(), ClientKind::Cli, "cli-forgery")
                .with_capabilities(vec![String::from("unleash.operator:oidc:alice")]),
        )
        .await
        .is_err(),
        "AUD-UNL-022: client non-GUI ne doit jamais pouvoir usurper unleash.operator:"
    );
    assert!(
        UnleashClient::connect(
            ClientConfig::new(socket.clone(), ClientKind::Gui, "web-invalid-prefix")
                .with_capabilities(vec![String::from("unleash.operator:spoof:alice")]),
        )
        .await
        .is_err(),
        "AUD-UNL-022: préfixe opérateur inconnu doit être rejeté"
    );

    // 2. Two distinct attested OIDC operators with the SAME command_id record isolated principals/receipts
    let mut alice = UnleashClient::connect(
        ClientConfig::new(socket.clone(), ClientKind::Gui, "unleash-web")
            .with_operator_actor("oidc:alice"),
    )
    .await
    .unwrap();
    let mut bob = UnleashClient::connect(
        ClientConfig::new(socket.clone(), ClientKind::Gui, "unleash-web")
            .with_operator_actor("oidc:bob"),
    )
    .await
    .unwrap();
    let auth_gen = alice.hello().authority_generation;

    let shared_cmd_id = CommandId::from_u128(0xABCD_0001);
    let p_alice = ProjectId::from_u128(0xABCD_1001);
    let p_bob = ProjectId::from_u128(0xABCD_1002);

    alice
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(10),
            command_id: shared_cmd_id,
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: Some(p_alice),
            aggregate_id: p_alice.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "CreateProject".into(),
            payload: json!({"name": "Projet Alice", "weight": 1})
                .as_object()
                .unwrap()
                .clone(),
        })
        .await
        .unwrap();

    bob.send_command(&CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(11),
        command_id: shared_cmd_id,
        authority_generation: auth_gen,
        actor_ref: None,
        project_id: Some(p_bob),
        aggregate_id: p_bob.as_uuid(),
        expected_revision: Revision::INITIAL,
        command_type: "CreateProject".into(),
        payload: json!({"name": "Projet Bob", "weight": 1})
            .as_object()
            .unwrap()
            .clone(),
    })
    .await
    .unwrap();

    // 3. Configure Guard and run two RequestBackups approved by oidc:alice and oidc:bob respectively
    alice
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(12),
            command_id: CommandId::from_u128(0xABCD_0002),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: None,
            aggregate_id: auth_gen.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "ConfigureGuard".into(),
            payload: json!({"config": {
                "config_id": "default",
                "guard_mode": "guard_required",
                "endpoint": format!("http://{guard_addr}"),
                "transport": "https_tls",
                "secret_ref_id": null,
                "evaluate_timeout_ms": 5000,
                "health_check_interval_s": 30,
                "decision_cache_max_age_s": 0,
                "fallback_policy_ref": null,
                "guard_mapping_profile": "unleash.guard_mapping.approval_v1",
                "reason": "operator attribution test"
            }})
            .as_object()
            .unwrap()
            .clone(),
        })
        .await
        .unwrap();

    let b1 = uuid::Uuid::from_u128(0xABCD_2001);
    let b2 = uuid::Uuid::from_u128(0xABCD_2002);
    for (idx, (client_ref, bid)) in [(&mut alice, b1), (&mut bob, b2)].into_iter().enumerate() {
        client_ref
            .send_command(&CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(20 + idx as u128),
                command_id: CommandId::from_u128(0xABCD_3001 + idx as u128),
                authority_generation: auth_gen,
                actor_ref: None,
                project_id: None,
                aggregate_id: bid,
                expected_revision: Revision::INITIAL,
                command_type: "RequestBackup".into(),
                payload: Map::new(),
            })
            .await
            .unwrap();
    }

    for (idx, (client_ref, bid, name)) in [(&mut alice, b1, "alice"), (&mut bob, b2, "bob")]
        .into_iter()
        .enumerate()
    {
        let dl = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        let (aid, scope, dig, rev) = loop {
            let db = Connection::open_with_flags(
                data.path().join("unleash-authority.db"),
                OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .unwrap();
            let row: Option<(String, String, Option<String>, String, i64)> = db
                .query_row(
                    "SELECT a.action_id, a.state, a.approval_scope, a.payload_hash, a.revision
                     FROM backup_requests b JOIN actions a ON a.action_id = b.action_id
                     WHERE b.backup_id = ?1",
                    [bid.to_string()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .ok();
            if let Some((aid, st, Some(sc), dig, rv)) = row
                && st == "approval_required"
            {
                break (aid, sc, dig, u64::try_from(rv).unwrap());
            }
            assert!(tokio::time::Instant::now() < dl);
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        };

        client_ref
            .send_command(&CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(30 + idx as u128),
                command_id: CommandId::from_u128(0xABCD_4001 + idx as u128),
                authority_generation: auth_gen,
                actor_ref: None,
                project_id: None,
                aggregate_id: aid.parse::<uuid::Uuid>().unwrap(),
                expected_revision: Revision::new(rev),
                command_type: "ResolveActionApproval".into(),
                payload: json!({
                    "action_id": aid,
                    "approval_scope": scope,
                    "payload_digest": dig,
                    "decision": "approve",
                    "reason": format!("approved by {name}")
                })
                .as_object()
                .unwrap()
                .clone(),
            })
            .await
            .unwrap();
    }

    let db = Connection::open_with_flags(
        data.path().join("unleash-authority.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let mut actors: Vec<String> = Vec::new();
    let mut stmt = db
        .prepare(
            "SELECT actor_id FROM command_receipts WHERE command_id = ?1 ORDER BY actor_id ASC",
        )
        .unwrap();
    let rows = stmt
        .query_map([shared_cmd_id.to_string()], |r| r.get::<_, String>(0))
        .unwrap();
    for row in rows {
        actors.push(row.unwrap());
    }
    assert_eq!(
        actors,
        vec![String::from("oidc:alice"), String::from("oidc:bob")],
        "AUD-UNL-022: deux opérateurs OIDC distincts doivent produire deux actor_id distincts et isolés"
    );

    let mut deciders: Vec<String> = Vec::new();
    let mut stmt2 = db
        .prepare("SELECT decided_by_actor FROM approval_resolutions ORDER BY decided_by_actor ASC")
        .unwrap();
    let rows2 = stmt2.query_map([], |r| r.get::<_, String>(0)).unwrap();
    for row in rows2 {
        deciders.push(row.unwrap());
    }
    assert_eq!(
        deciders,
        vec![String::from("oidc:alice"), String::from("oidc:bob")],
        "AUD-UNL-022: approval_resolutions.decided_by_actor doit imputer chaque approbation à l'opérateur OIDC distinct"
    );

    guard_task.abort();
    handle.shutdown_graceful("web operator test").await.unwrap();
}

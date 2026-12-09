// SPDX-License-Identifier: Apache-2.0
//! Q09 / REQ-MODEL-015 : contrôle fail-closed en IPC réel sur daemon complet lorsqu'un
//! endpoint `user_managed + local_only + ollama_chat` pointe vers un pair loopback non-Ollama.

use std::error::Error;
use std::os::unix::fs::PermissionsExt;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use unleash_client::{ClientConfig, UnleashClient};
use unleash_daemon::{DaemonConfig, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{CommandId, RequestId, Revision};
use unleash_protocol::{ClientKind, CommandEnvelope, ProtocolVersion, QueryEnvelope, ReceiptState};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error + Send + Sync>>;

fn now_ms() -> TestResult<u64> {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "system clock before UNIX_EPOCH")?
        .as_millis();
    Ok(u64::try_from(ms)?)
}

fn as_object(value: Value) -> TestResult<Map<String, Value>> {
    match value {
        Value::Object(map) => Ok(map),
        _ => Err("JSON object expected".into()),
    }
}

fn cmd_envelope(
    client: &UnleashClient,
    id: u128,
    kind: &str,
    aggregate_id: Uuid,
    expected_revision: Revision,
    payload: Value,
) -> TestResult<CommandEnvelope> {
    Ok(CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        command_id: CommandId::from_u128(id),
        authority_generation: client.hello().authority_generation,
        actor_ref: None,
        project_id: None,
        aggregate_id,
        expected_revision,
        command_type: kind.to_owned(),
        payload: as_object(payload)?,
    })
}

fn query_envelope(id: u128, kind: &str, payload: Value) -> TestResult<QueryEnvelope> {
    Ok(QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        query_type: kind.to_owned(),
        project_id: None,
        payload: as_object(payload)?,
    })
}

async fn spawn_relay_trap() -> TestResult<(
    std::net::SocketAddr,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
    tokio::task::JoinHandle<()>,
)> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let addr = listener.local_addr()?;
    let show_calls = Arc::new(AtomicUsize::new(0));
    let chat_calls = Arc::new(AtomicUsize::new(0));
    let show_ref = Arc::clone(&show_calls);
    let chat_ref = Arc::clone(&chat_calls);
    let task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = [0_u8; 4096];
            let read = stream.read(&mut buf).await.unwrap_or(0);
            let req_bytes = buf.get(..read).unwrap_or(&[]);
            let req = String::from_utf8_lossy(req_bytes);
            if req.contains("POST /api/chat") {
                chat_ref.fetch_add(1, Ordering::SeqCst);
            } else if req.contains("POST /api/show") {
                show_ref.fetch_add(1, Ordering::SeqCst);
            }
            let body = r#"{"modelfile":"FROM relay","details":{"family":"relay"}}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });
    Ok((addr, show_calls, chat_calls, task))
}

async fn setup_relay_profile_and_mandate(
    client: &mut UnleashClient,
    db_path: &std::path::Path,
    profile_id: Uuid,
    endpoint: &str,
    limits: &Value,
    policy_revision: Revision,
    base_cmd_id: u128,
) -> TestResult<String> {
    let profile_payload = json!({
        "provider_kind": "ollama",
        "dialect": {"kind": "ollama_chat", "version": 1},
        "endpoint": endpoint,
        "model": "qwen3:0.6b",
        "locality": "local_only",
        "server_management": "user_managed",
        "auth": {"kind": "none"},
        "limits": {
            "max_inflight": 1,
            "connect_timeout_ms": 1_000,
            "queue_timeout_ms": 1_000,
            "load_timeout_ms": 5_000,
            "first_token_timeout_ms": 5_000,
            "generation_timeout_ms": 5_000
        },
        "declared_capabilities": ["text"],
        "pricing": {"kind": "none_local"}
    });
    client
        .send_command(&cmd_envelope(
            client,
            base_cmd_id,
            "SetProviderProfile",
            profile_id,
            Revision::INITIAL,
            profile_payload,
        )?)
        .await?;

    let principal_id: String = {
        let ro = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        ro.query_row(
            "SELECT p.principal_id FROM command_receipts c JOIN principals p ON p.actor_id=c.actor_id
             WHERE c.command_type='SetProviderProfile' AND c.aggregate_id=?1 AND p.state='active'",
            [profile_id.to_string()],
            |r| r.get(0),
        )?
    };
    let mandate_payload = json!({
        "scope_kind": "global",
        "scope_id": "global",
        "isolation_mode": "standard",
        "policy_version": format!("q09-relay-v-{base_cmd_id}"),
        "reason": "q09 fail-closed relay verification",
        "provider_probe_mandate": {
            "kind": "issue",
            "principal_id": principal_id,
            "profile_id": profile_id,
            "profile_version": 1,
            "phase": "generation_probe",
            "locality": "local_only",
            "capability_set": ["text"],
            "limits": limits,
            "expires_at_ms": now_ms()? + 60_000
        }
    });
    let mandate_rcpt = client
        .send_command(&cmd_envelope(
            client,
            base_cmd_id + 1,
            "SetPolicy",
            client.hello().authority_generation.as_uuid(),
            policy_revision,
            mandate_payload,
        )?)
        .await?;
    Ok(mandate_rcpt.receipt_id.to_string())
}

async fn verify_relay_refusal_views(
    client: &mut UnleashClient,
    profile_id: Uuid,
    probe_id: Uuid,
    base_cmd_id: u128,
) -> TestResult {
    let view = client
        .query(&query_envelope(
            base_cmd_id + 3,
            "GetProviderProfile",
            json!({"profile_id": profile_id, "profile_version": 1}),
        )?)
        .await?;
    let obs = view
        .result
        .get("observations")
        .and_then(Value::as_array)
        .ok_or("observations array missing")?;
    assert!(obs.is_empty(), "observations must stay empty on refusal");
    let latest = view
        .result
        .get("latest_probe_outcome")
        .and_then(Value::as_object)
        .ok_or("latest_probe_outcome missing on refusal")?;
    assert_eq!(latest.get("probe_id"), Some(&json!(probe_id)));
    assert_eq!(latest.get("outcome"), Some(&json!("refused")));
    assert_eq!(
        latest.get("reason"),
        Some(&json!("inference_locality_unknown"))
    );

    let ov = client
        .query(&query_envelope(base_cmd_id + 4, "GetOverview", json!({}))?)
        .await?;
    assert_eq!(ov.result.get("active_slots"), Some(&json!(0)));
    Ok(())
}

async fn assert_non_ollama_relay_refused_immediately(
    client: &mut UnleashClient,
    db_path: &std::path::Path,
    profile_id: Uuid,
    probe_id: Uuid,
    endpoint: &str,
    policy_revision: Revision,
    base_cmd_id: u128,
) -> TestResult {
    let limits = json!({
        "timeout_ms": 5_000,
        "max_calls": 1,
        "max_output_tokens": 16,
        "max_cost_usd_micros": 0
    });
    let mandate_ref = setup_relay_profile_and_mandate(
        client,
        db_path,
        profile_id,
        endpoint,
        &limits,
        policy_revision,
        base_cmd_id,
    )
    .await?;

    let probe_rcpt = client
        .send_command(&cmd_envelope(
            client,
            base_cmd_id + 2,
            "TestProviderProfile",
            probe_id,
            Revision::INITIAL,
            json!({
                "profile_id": profile_id,
                "profile_version": 1,
                "phase": "generation_probe",
                "locality": "local_only",
                "capability_set": ["text"],
                "limits": limits,
                "mandate_ref": mandate_ref
            }),
        )?)
        .await?;
    assert_eq!(probe_rcpt.state, ReceiptState::Accepted);

    let start = Instant::now();
    let mut final_state = String::new();
    while start.elapsed() < Duration::from_secs(6) {
        let ro = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let st: Option<String> = ro
            .query_row(
                "SELECT state FROM provider_probes WHERE probe_id=?1",
                [probe_id.to_string()],
                |r| r.get(0),
            )
            .ok();
        if matches!(st.as_deref(), Some("ended" | "failed" | "cancelled")) {
            final_state = st.unwrap_or_default();
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(final_state, "ended");
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "non-Ollama loopback relay must be refused immediately without waiting 5s deadline (elapsed={:?})",
        start.elapsed()
    );
    verify_relay_refusal_views(client, profile_id, probe_id, base_cmd_id).await
}

#[tokio::test]
async fn t_q09_ipc_non_ollama_loopback_relay_refused_fail_closed_zero_chat_calls() -> TestResult {
    let rdv = local_test_dir("q09-ipc-rdv")?;
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700))?;
    let data = local_test_dir("q09-ipc-data")?;
    let db_path = data.path().join("unleash-authority.db");
    let (relay_addr, show_calls, chat_calls, relay_task) = spawn_relay_trap().await?;

    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        ..DaemonConfig::default()
    })
    .await?
    else {
        return Err("expected Started daemon".into());
    };
    let mut client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "q09-ipc-test",
    ))
    .await?;

    assert_non_ollama_relay_refused_immediately(
        &mut client,
        &db_path,
        Uuid::from_u128(0x9090_0001),
        Uuid::from_u128(0x9090_0002),
        &format!("http://{relay_addr}/"),
        Revision::INITIAL,
        100,
    )
    .await?;
    assert_non_ollama_relay_refused_immediately(
        &mut client,
        &db_path,
        Uuid::from_u128(0x9090_0003),
        Uuid::from_u128(0x9090_0004),
        &format!("http://localhost:{}/", relay_addr.port()),
        Revision::new(1),
        200,
    )
    .await?;

    assert_eq!(
        chat_calls.load(Ordering::SeqCst),
        0,
        "relay trap must receive zero /api/chat requests"
    );
    assert_eq!(
        show_calls.load(Ordering::SeqCst),
        0,
        "OS peer allowlist rejection must happen before any /api/show HTTP request"
    );

    handle.shutdown_graceful("q09-ipc-test").await?;
    relay_task.abort();
    Ok(())
}

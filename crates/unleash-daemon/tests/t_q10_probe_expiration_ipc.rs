// SPDX-License-Identifier: Apache-2.0
//! Q10 / REQ-MODEL-011 / REQ-MODEL-016 : témoin d'intégration IPC vérifiant qu'aucun probe
//! expiré ne reste bloqué `queued` après échéance et que `GetProviderProfile.latest_probe_outcome`
//! projette l'issue sans polluer `observations`.

use std::error::Error;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value, json};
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

async fn setup_q10_ipc_profile_and_mandate(
    client: &mut UnleashClient,
    db_path: &std::path::Path,
    profile_id: Uuid,
    endpoint: &str,
) -> TestResult<String> {
    let profile_payload = json!({
        "provider_kind": "ollama",
        "dialect": {"kind": "ollama_chat", "version": 1},
        "endpoint": endpoint,
        "model": "qwen3:0.6b",
        "locality": "local_only",
        "server_management": "unleash_managed",
        "auth": {"kind": "none"},
        "limits": {
            "max_inflight": 1,
            "connect_timeout_ms": 200,
            "queue_timeout_ms": 200,
            "load_timeout_ms": 1_000,
            "first_token_timeout_ms": 1_000,
            "generation_timeout_ms": 1_000
        },
        "declared_capabilities": ["text"],
        "pricing": {"kind": "none_local"}
    });
    let set_prof = cmd_envelope(
        client,
        10,
        "SetProviderProfile",
        profile_id,
        Revision::INITIAL,
        profile_payload,
    )?;
    client.send_command(&set_prof).await?;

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
        "policy_version": "q10-ipc-v1",
        "reason": "q10 expiration verification",
        "provider_probe_mandate": {
            "kind": "issue",
            "principal_id": principal_id,
            "profile_id": profile_id,
            "profile_version": 1,
            "phase": "generation_probe",
            "locality": "local_only",
            "capability_set": ["text"],
            "limits": {
                "timeout_ms": 250,
                "max_calls": 1,
                "max_output_tokens": 16,
                "max_cost_usd_micros": 0
            },
            "expires_at_ms": now_ms()? + 60_000
        }
    });
    let mandate_cmd = cmd_envelope(
        client,
        12,
        "SetPolicy",
        client.hello().authority_generation.as_uuid(),
        Revision::INITIAL,
        mandate_payload,
    )?;
    let mandate_rcpt = client.send_command(&mandate_cmd).await?;
    Ok(mandate_rcpt.receipt_id.to_string())
}

async fn wait_for_probe_terminal_state(
    db_path: &std::path::Path,
    probe_id: Uuid,
) -> TestResult<String> {
    for _ in 0..70 {
        let ro = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let st: Option<String> = ro
            .query_row(
                "SELECT state FROM provider_probes WHERE probe_id=?1",
                [probe_id.to_string()],
                |r| r.get(0),
            )
            .ok();
        if matches!(st.as_deref(), Some("ended" | "failed" | "cancelled")) {
            return Ok(st.unwrap_or_default());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(String::new())
}

#[tokio::test]
async fn t_q10_ipc_overdue_unplaced_generation_probe_expires_durably_and_projects_outcome()
-> TestResult {
    let rdv = local_test_dir("q10-ipc-rdv")?;
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700))?;
    let data = local_test_dir("q10-ipc-data")?;
    let unused_listener = TcpListener::bind(("127.0.0.1", 0))?;
    let endpoint = format!("http://{}/api/chat", unused_listener.local_addr()?);
    let db_path = data.path().join("unleash-authority.db");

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
        "q10-ipc-test",
    ))
    .await?;

    let profile_id = Uuid::from_u128(0x9101_0001);
    let mandate_ref =
        setup_q10_ipc_profile_and_mandate(&mut client, &db_path, profile_id, &endpoint).await?;

    let probe_id = Uuid::from_u128(0x9101_0002);
    let probe_cmd = cmd_envelope(
        &client,
        13,
        "TestProviderProfile",
        probe_id,
        Revision::INITIAL,
        json!({
            "profile_id": profile_id,
            "profile_version": 1,
            "phase": "generation_probe",
            "locality": "local_only",
            "capability_set": ["text"],
            "limits": {
                "timeout_ms": 250,
                "max_calls": 1,
                "max_output_tokens": 16,
                "max_cost_usd_micros": 0
            },
            "mandate_ref": mandate_ref
        }),
    )?;
    let probe_rcpt = client.send_command(&probe_cmd).await?;
    assert_eq!(probe_rcpt.state, ReceiptState::Accepted);

    let final_state = wait_for_probe_terminal_state(&db_path, probe_id).await?;
    assert_eq!(
        final_state, "ended",
        "overdue unplaced generation probe must settle to ended promptly"
    );

    let after = client
        .query(&query_envelope(
            14,
            "GetProviderProfile",
            json!({"profile_id": profile_id, "profile_version": 1}),
        )?)
        .await?;
    let obs = after
        .result
        .get("observations")
        .and_then(Value::as_array)
        .ok_or("observations must be array")?;
    assert!(obs.is_empty(), "observations must stay empty on timeout");
    let latest = after
        .result
        .get("latest_probe_outcome")
        .and_then(Value::as_object)
        .ok_or("latest_probe_outcome must be present after expiry")?;
    assert_eq!(latest.get("probe_id"), Some(&json!(probe_id)));
    assert_eq!(latest.get("outcome"), Some(&json!("refused")));
    assert_eq!(
        latest.get("reason"),
        Some(&json!("provider_probe_queue_deadline_expired"))
    );

    let ov = client
        .query(&query_envelope(15, "GetOverview", json!({}))?)
        .await?;
    assert_eq!(ov.result.get("active_slots"), Some(&json!(0)));

    handle.shutdown_graceful("q10-ipc-test").await?;
    Ok(())
}

// SPDX-License-Identifier: Apache-2.0
//! Real daemon/socket and HTTP-trap tests. A fixture is never disguised as Ollama.
#![expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "Contract test fixtures and assertions"
)]
use serde_json::{Value, json};
use std::{
    error::Error,
    os::unix::fs::PermissionsExt,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use unleash_client::{ClientConfig, UnleashClient};
use unleash_daemon::{DaemonConfig, DaemonHandle, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{CommandId, RequestId, Revision, Sha256Digest};
use unleash_protocol::{
    ClientKind, CommandEnvelope, ProtocolVersion, QueryEnvelope, ReasonCode, ReceiptState,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;
type ResultT<T = ()> = Result<T, Box<dyn Error + Send + Sync>>;
// Missing fixture evidence must fail immediately, rather than become JSON null.
fn required<'a>(value: &'a Value, path: &str) -> &'a Value {
    value
        .pointer(path)
        .unwrap_or_else(|| panic!("required contract field {path} missing"))
}
#[expect(
    clippy::print_stdout,
    reason = "Benchmark handshake publishes the retained ledger path for read-only proof inspection"
)]
fn print_retained_ledger(path: &std::path::Path) {
    println!("chat_test_ledger_retained={}", path.display());
}
#[expect(
    clippy::print_stdout,
    reason = "Benchmark handshake confirms the completed retained-ledger scenario"
)]
fn print_retained_result() {
    println!("chat_test_result=passed_with_unknown_retained_no_retry");
}
fn command(
    client: &UnleashClient,
    id: u128,
    kind: &str,
    target: Uuid,
    revision: u64,
    payload: &Value,
) -> CommandEnvelope {
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        command_id: CommandId::from_u128(id),
        authority_generation: client.hello().authority_generation,
        actor_ref: None,
        project_id: None,
        aggregate_id: target,
        expected_revision: Revision::new(revision),
        command_type: kind.into(),
        payload: payload.as_object().unwrap().clone(),
    }
}
fn query(id: u128, kind: &str, payload: &Value) -> QueryEnvelope {
    QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        query_type: kind.into(),
        project_id: None,
        payload: payload.as_object().unwrap().clone(),
    }
}

// T-F004-005 / REQ-ORCH-005 — fidélité des références durables du message.
#[tokio::test]
async fn t_chat_typed_attachments_keep_version_and_digest_across_restart() -> ResultT {
    let sandbox = local_test_dir("chat-attachments")?;
    let data = sandbox.path().join("data");
    let rdv = sandbox.path().join("rdv");
    let (handle, mut client) = start(&data, &rdv).await?;
    let conversation_id = Uuid::from_u128(0x100);
    let digest = Sha256Digest::from_bytes(b"workflow version fixture").as_prefixed_str();
    let citation = "evidence:qualification-snapshot";
    let attachments = json!([
        {"kind":"workflow_version", "id":"workflow:fixture:7", "version":"7", "digest":digest},
        {"kind":"evidence", "id":"report:fixture", "digest":digest},
        {"kind":"workflow_version", "id":"workflow:fixture:8", "version":digest},
        {"kind":"project", "id":"project:fixture"},
    ]);
    let request = command(
        &client,
        0x101,
        "SendHumanMessage",
        conversation_id,
        0,
        &json!({
            "conversation_id": conversation_id,
            "body": "Références versionnées promises avec leurs empreintes",
            "audience": "project",
            "attachments": attachments,
            "citations": [citation],
        }),
    );
    let receipt = client.send_command(&request).await?;
    assert_eq!(receipt.state, ReceiptState::Completed);
    let message_id: Uuid = receipt
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("message:")
        .unwrap()
        .parse()?;
    let mut expected = attachments;
    expected.as_array_mut().unwrap().push(json!({
        "kind": "citation", "id": citation, "version": citation,
    }));
    let first = client
        .query(&query(
            0x102,
            "GetConversation",
            &json!({"conversation_id":conversation_id}),
        ))
        .await?;
    let message = required(&first.result, "/messages/0");
    assert_eq!(message.get("message_id"), Some(&json!(message_id)));
    assert_eq!(message.get("attachments"), Some(&expected));
    assert_eq!(first.result.get("assistant_turns"), Some(&json!([])));
    handle.shutdown_graceful("chat attachments restart").await?;

    let (handle, mut client) = start(&data, &rdv).await?;
    let restored = client
        .query(&query(
            0x103,
            "GetMessage",
            &json!({"message_id":message_id,"conversation_id":conversation_id}),
        ))
        .await?;
    assert_eq!(&restored.result, message);
    handle
        .shutdown_graceful("chat attachments complete")
        .await?;
    Ok(())
}

async fn start(
    data: &std::path::Path,
    rdv: &std::path::Path,
) -> ResultT<(DaemonHandle, UnleashClient)> {
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data.into()),
        rendezvous_dir: Some(rdv.into()),
        ..DaemonConfig::default()
    })
    .await?
    else {
        panic!("new daemon expected")
    };
    let client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().into(),
        ClientKind::Cli,
        "chat-ipc-contract",
    ))
    .await?;
    Ok((handle, client))
}
async fn configure(client: &mut UnleashClient, endpoint: &str, model: &str) -> ResultT {
    configure_profile(client, endpoint, model, Uuid::from_u128(10), 100).await
}
async fn configure_profile(
    client: &mut UnleashClient,
    endpoint: &str,
    model: &str,
    profile: Uuid,
    id: u128,
) -> ResultT {
    let cmd = command(
        client,
        id,
        "SetProviderProfile",
        profile,
        0,
        &json!({
 "provider_kind":"ollama","dialect":{"kind":"ollama_chat","version":1},"endpoint":endpoint,"model":model,"locality":"local_only","server_management":"user_managed","auth":{"kind":"none"},
 "limits":{"max_inflight":2,"connect_timeout_ms":1000,"queue_timeout_ms":60000,"load_timeout_ms":60000,"first_token_timeout_ms":60000,"generation_timeout_ms":60000},
 "declared_capabilities":["text"],"pricing":{"kind":"none_local"}}),
    );
    client.send_command(&cmd).await?;
    Ok(())
}
fn ask(
    client: &UnleashClient,
    id: u128,
    conversation: Uuid,
    revision: u64,
    body: &str,
    policy: &str,
    max: u64,
) -> CommandEnvelope {
    command(
        client,
        id,
        "SendHumanMessage",
        conversation,
        revision,
        &json!({"conversation_id":conversation,"body":body,
 "assistant_request":{"profile_id":Uuid::from_u128(10),"profile_version":1,"model_policy":policy,"max_output_tokens":max,"timeout_ms":60000}}),
    )
}
async fn wait_terminal(client: &mut UnleashClient, conversation: Uuid) -> ResultT<Value> {
    tokio::time::timeout(Duration::from_secs(65), async {
        loop {
            let view = client
                .query(&query(
                    500,
                    "GetConversation",
                    &json!({"conversation_id":conversation}),
                ))
                .await?;
            let state = required(&view.result, "/assistant_turns/0/state")
                .as_str()
                .unwrap_or("");
            if matches!(
                state,
                "succeeded" | "failed" | "cancelled" | "outcome_unknown"
            ) {
                return Ok(view.result);
            }
            tokio::task::yield_now().await;
        }
    })
    .await?
}
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "One daemon lifecycle preserves refusal, replay and restart assertions against the same socket trap"
)]
async fn t_chat_socket_forbidden_and_unattested_http_pair_send_zero_prompts_and_reopen() -> ResultT
{
    let data = local_test_dir("chat-ipc-data")?;
    let rdv = local_test_dir("chat-ipc-rdv")?;
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700))?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let calls = Arc::new(AtomicUsize::new(0));
    let received = Arc::clone(&calls);
    let trap = tokio::spawn(async move {
        while let Ok((_stream, _)) = listener.accept().await {
            received.fetch_add(1, Ordering::SeqCst);
        }
    });
    let (handle, mut client) = start(data.path(), rdv.path()).await?;
    configure(&mut client, &format!("http://{address}"), "chat-fixture").await?;
    let mut forged = ask(
        &client,
        99,
        Uuid::from_u128(99),
        0,
        "Client cannot attest a server",
        "allowed_bounded",
        64,
    );
    forged
        .payload
        .get_mut("assistant_request")
        .unwrap()
        .as_object_mut()
        .unwrap()
        .insert("local_server_key".into(), json!("client-selected-server"));
    assert!(
        client.send_command(&forged).await.is_err(),
        "closed IPC payload must reject a client server identity"
    );
    let db = rusqlite::Connection::open_with_flags(
        data.path().join("unleash-authority.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let turns: i64 = db.query_row("SELECT count(*) FROM conversation_turns", [], |r| r.get(0))?;
    assert_eq!(
        turns, 0,
        "forged server metadata must not activate any turn"
    );
    drop(db);
    let forbidden = ask(
        &client,
        101,
        Uuid::from_u128(11),
        0,
        "Never send this prompt",
        "forbidden",
        64,
    );
    let refusal = client
        .send_command(&forbidden)
        .await
        .expect_err("forbidden request refused");
    assert!(
        matches!(refusal,unleash_client::ClientError::Remote(error) if error.reason_code==Some(ReasonCode::ModelCallsForbidden))
    );
    let conversation = Uuid::from_u128(12);
    let allowed = ask(
        &client,
        102,
        conversation,
        0,
        "The test server is not an attested model",
        "allowed_bounded",
        64,
    );
    client.send_command(&allowed).await?;
    let view = wait_terminal(&mut client, conversation).await?;
    assert_eq!(required(&view, "/assistant_turns/0/state"), "failed");
    assert_eq!(
        required(&view, "/assistant_turns/0/reason"),
        "inference_locality_unknown"
    );
    assert_eq!(required(&view, "/messages").as_array().unwrap().len(), 1);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "foreign executable refused before /api/show and /api/chat"
    );
    client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().into(),
        ClientKind::Cli,
        "chat-reconnected",
    ))
    .await?;
    client.send_command(&allowed).await?;
    let replay = client
        .query(&query(
            501,
            "GetConversation",
            &json!({"conversation_id":conversation}),
        ))
        .await?;
    assert_eq!(
        required(&replay.result, "/assistant_turns")
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let overview = client.query(&query(502, "GetOverview", &json!({}))).await?;
    assert_eq!(required(&overview.result, "/active_slots"), 0);
    drop(client);
    handle.shutdown_graceful("chat refusal restart").await?;
    let (handle, mut client) = start(data.path(), rdv.path()).await?;
    let reopened = client
        .query(&query(
            503,
            "GetConversation",
            &json!({"conversation_id":conversation}),
        ))
        .await?;
    assert_eq!(
        required(&reopened.result, "/assistant_turns/0/state"),
        "failed"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    drop(client);
    handle.shutdown_graceful("chat refusal complete").await?;
    trap.abort();
    Ok(())
}
/// Requires a real owned Ollama process; no cloud and no renamed protocol fixture.
#[tokio::test]
#[ignore = "real local Ollama supplied explicitly by UNLEASH_CHAT_LOCAL_ENDPOINT and UNLEASH_CHAT_LOCAL_MODEL"]
#[expect(
    clippy::too_many_lines,
    reason = "One real-server lifecycle preserves interruption, restart and cross-profile ledger evidence"
)]
async fn local_ollama_e2e_chat_success_stop_unknown_and_restart_no_automatic_retry() -> ResultT {
    let endpoint = std::env::var("UNLEASH_CHAT_LOCAL_ENDPOINT")?;
    let model = std::env::var("UNLEASH_CHAT_LOCAL_MODEL")?;
    let ledger_root = std::env::var_os("UNLEASH_CHAT_KEEP_TEST_LEDGER_DIR");
    let keep_ledger = ledger_root.is_some();
    let (data, _cleanup) = if let Some(root) = ledger_root {
        let runtime_root = std::path::PathBuf::from(root).canonicalize()?;
        let directory = tempfile::Builder::new()
            .prefix("chat-real-data")
            .tempdir_in(&runtime_root)?;
        let canonical_path = directory.path().canonicalize()?;
        assert_eq!(
            canonical_path.parent(),
            Some(runtime_root.as_path()),
            "retained ledger must stay directly under the benchmark runtime"
        );
        let path = directory.keep();
        assert_eq!(path, canonical_path);
        print_retained_ledger(&path);
        (path, None)
    } else {
        let directory = local_test_dir("chat-real-data")?;
        (directory.path().to_path_buf(), Some(directory))
    };
    let rdv = local_test_dir("chat-real-rdv")?;
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700))?;
    let (handle, mut client) = start(&data, rdv.path()).await?;
    configure(&mut client, &endpoint, &model).await?;
    let conversation = Uuid::from_u128(13);
    let success = ask(
        &client,
        103,
        conversation,
        0,
        "Reply with a short greeting.",
        "allowed_bounded",
        128,
    );
    client.send_command(&success).await?;
    let view = wait_terminal(&mut client, conversation).await?;
    assert_eq!(
        required(&view, "/assistant_turns/0/state"),
        "succeeded",
        "{view}"
    );
    assert_eq!(required(&view, "/messages").as_array().unwrap().len(), 2);
    assert_eq!(required(&view, "/messages/1/author"), "assistant");
    assert!(
        !required(&view, "/messages/1/body")
            .as_str()
            .unwrap_or("")
            .trim()
            .is_empty()
    );
    assert_eq!(
        required(&view, "/assistant_turns/0/observed_locality"),
        "local_only"
    );
    let overview = client.query(&query(504, "GetOverview", &json!({}))).await?;
    assert_eq!(required(&overview.result, "/active_slots"), 0);
    let second = Uuid::from_u128(14);
    let slow = ask(
        &client,
        104,
        second,
        0,
        "Write the integers from one to one thousand, each on a separate line, without stopping before one thousand.",
        "allowed_bounded",
        4096,
    );
    client.send_command(&slow).await?;
    let invocation = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let view = client
                .query(&query(
                    505,
                    "GetConversation",
                    &json!({"conversation_id":second}),
                ))
                .await?;
            if required(&view.result, "/assistant_turns/0/state") == "running" {
                let db = rusqlite::Connection::open_with_flags(
                    data.join("unleash-authority.db"),
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                )?;
                let dispatched: i64 = db.query_row(
                    "SELECT count(*) FROM broker_dispatches d JOIN conversation_turns t USING(action_id) WHERE t.conversation_id=?1",
                    [second.to_string()],
                    |row| row.get(0),
                )?;
                if dispatched == 1 {
                    return Ok::<_, Box<dyn Error + Send + Sync>>(
                        required(&view.result, "/assistant_turns/0/invocation_id")
                            .as_str()
                            .unwrap()
                            .parse::<Uuid>()?,
                    );
                }
            }
            tokio::task::yield_now().await;
        }
    })
    .await??;
    let inv = client
        .query(&query(
            506,
            "GetInvocation",
            &json!({"invocation_id":invocation}),
        ))
        .await?;
    let revision = inv
        .result
        .pointer("/invocation/revision")
        .and_then(Value::as_u64)
        .or_else(|| inv.result.get("revision").and_then(Value::as_u64))
        .ok_or("invocation revision missing")?;
    let stop = command(
        &client,
        105,
        "RequestInterruption",
        invocation,
        revision,
        &json!({"target_kind":"invocation","target_id":invocation,"reason":"Stop this real local answer"}),
    );
    client.send_command(&stop).await?;
    let stopped = wait_terminal(&mut client, second).await?;
    assert_eq!(
        required(&stopped, "/assistant_turns/0/state"),
        "outcome_unknown",
        "disconnect cannot prove model neutralization"
    );
    assert_eq!(required(&stopped, "/messages").as_array().unwrap().len(), 1);
    drop(client);
    handle.shutdown_graceful("chat unknown restart").await?;
    let (handle, mut client) = start(&data, rdv.path()).await?;
    let reopened = client
        .query(&query(
            507,
            "GetConversation",
            &json!({"conversation_id":second}),
        ))
        .await?;
    assert_eq!(
        required(&reopened.result, "/assistant_turns/0/state"),
        "outcome_unknown"
    );
    let db = rusqlite::Connection::open_with_flags(
        data.join("unleash-authority.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let attempts: i64 = db.query_row(
        "SELECT count(*) FROM invocation_attempts WHERE invocation_id=?1",
        [invocation.to_string()],
        |r| r.get(0),
    )?;
    assert_eq!(attempts, 1, "restart must not dispatch the prompt again");
    drop(db);
    // A second configured profile cannot split the physical server after an uncertain dispatch.
    let alias_profile = Uuid::from_u128(20);
    configure_profile(&mut client, &endpoint, &model, alias_profile, 106).await?;
    let alias_conversation = Uuid::from_u128(15);
    let mut alias = ask(
        &client,
        107,
        alias_conversation,
        0,
        "This prompt must not reach a server with an unresolved call.",
        "allowed_bounded",
        64,
    );
    let assistant_request = alias
        .payload
        .get_mut("assistant_request")
        .unwrap()
        .as_object_mut()
        .unwrap();
    assistant_request.insert("profile_id".into(), json!(alias_profile));
    assistant_request.insert("timeout_ms".into(), json!(2000));
    client.send_command(&alias).await?;
    let blocked = wait_terminal(&mut client, alias_conversation).await?;
    assert_eq!(
        required(&blocked, "/assistant_turns/0/state"),
        "failed",
        "{blocked}"
    );
    assert_eq!(
        required(&blocked, "/assistant_turns/0/reason"),
        "conversation_queue_timeout",
        "{blocked}"
    );
    assert_eq!(required(&blocked, "/messages").as_array().unwrap().len(), 1);
    let db = rusqlite::Connection::open_with_flags(
        data.join("unleash-authority.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let (keys,dispatches):(i64,i64)=db.query_row(
        "SELECT (SELECT count(DISTINCT local_server_key) FROM conversation_turns WHERE conversation_id IN (?1,?2)),(SELECT count(*) FROM broker_dispatches d JOIN conversation_turns t USING(action_id) WHERE t.conversation_id=?2)",
        rusqlite::params![second.to_string(),alias_conversation.to_string()],|r|Ok((r.get(0)?,r.get(1)?)))?;
    assert_eq!(
        keys, 1,
        "native producer must bind the same physical OS server across profiles"
    );
    let bound:i64=db.query_row("SELECT count(*) FROM conversation_turns WHERE conversation_id IN (?1,?2) AND local_server_key IS NOT NULL",rusqlite::params![second.to_string(),alias_conversation.to_string()],|r|r.get(0))?;
    assert_eq!(
        bound, 2,
        "both profiles must use the actual OS producer, never client metadata"
    );
    assert_eq!(
        dispatches, 0,
        "an unresolved local call excludes all aliases of the server"
    );
    drop(db);
    drop(client);
    handle.shutdown_graceful("chat real complete").await?;
    if keep_ledger {
        print_retained_result();
    }
    Ok(())
}

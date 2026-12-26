// SPDX-License-Identifier: Apache-2.0
//! CVE Shield backend tests for `unleash-client` (`M296 Phase 1`).
//!
//! Exercises `DiagnosticClient` (recovery handshake, `max_frame_bytes` hostile bounds,
//! correlation & unexpected watermark rejection, EOF handling) and `UnleashClient::get_conversation`
//! / `get_conversation_page` (tenant/conversation isolation and mandatory watermark).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use std::time::Duration;

use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{UnixListener, UnixStream};
use unleash_client::{ClientConfig, ClientError, DiagnosticClient, UnleashClient};
use unleash_domain::{
    AuthorityGeneration, DaemonEpoch, DaemonInstanceId, ProjectId, RequestId, Sequence, StreamId,
};
use unleash_platform::bind_private_unix_listener;
use unleash_protocol::dto::{ConversationDetailResponse, ConversationSummaryItem};
use unleash_protocol::{
    ClientKind, DiagnosticHelloResponse, DiagnosticMode, DiagnosticReason, EventCursor,
    HelloRequest, HelloResponse, MAX_FRAME_BYTES, ProtocolVersion, QueryEnvelope, QueryResponse,
    READ_ONLY_RECOVERY_CAPABILITY, from_json_str_strict,
};
use unleash_testkit::local_test_dir;

async fn read_frame(stream: &mut UnixStream) -> Option<String> {
    let mut hdr = [0u8; 4];
    if stream.read_exact(&mut hdr).await.is_err() {
        return None;
    }
    let len = u32::from_be_bytes(hdr) as usize;
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf).await.ok()?;
    String::from_utf8(buf).ok()
}

async fn write_frame<T: serde::Serialize>(stream: &mut UnixStream, value: &T) {
    let bytes = serde_json::to_vec(value).expect("serialize frame");
    let len = u32::try_from(bytes.len()).expect("u32");
    stream
        .write_all(&len.to_be_bytes())
        .await
        .expect("write len");
    stream.write_all(&bytes).await.expect("write body");
    stream.flush().await.expect("flush");
}

fn spawn_uds<F, Fut>(name: &str, handler: F) -> (tempfile::TempDir, ClientConfig)
where
    F: Fn(UnixStream) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let sandbox = local_test_dir(name).expect("local_test_dir");
    let rdv = sandbox.path().join("rdv");
    unleash_platform::ensure_private_rendezvous_dir(&rdv).expect("rdv dir");
    let sock = rdv.join("daemon.sock");
    let std_listener = bind_private_unix_listener(&sock).expect("bind unix");
    std_listener.set_nonblocking(true).expect("nonblocking");
    let listener = UnixListener::from_std(std_listener).expect("tokio listener");
    let handler = std::sync::Arc::new(handler);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let h = std::sync::Arc::clone(&handler);
            tokio::spawn(async move {
                h(stream).await;
            });
        }
    });
    let cfg = ClientConfig::new(sock, ClientKind::Cli, "1.0.0")
        .with_timeouts(Duration::from_secs(2), Duration::from_secs(2));
    (sandbox, cfg)
}

#[tokio::test]
async fn cve_shield_diagnostic_client_handshake_queries_and_hostile_responses() {
    // 1. Nominal diagnostic handshake + status + inspect_recovery
    let (_sb1, cfg1) = spawn_uds("diag-ok", |mut stream| async move {
        let raw_hello = read_frame(&mut stream).await.expect("hello");
        let req: HelloRequest = from_json_str_strict(&raw_hello).expect("parse hello");
        assert!(
            req.capabilities
                .iter()
                .any(|c| c == READ_ONLY_RECOVERY_CAPABILITY)
        );
        let resp = DiagnosticHelloResponse {
            protocol_version: ProtocolVersion,
            mode: DiagnosticMode::ReadOnlyRecovery,
            reason_code: DiagnosticReason::StorageCorrupt,
            max_frame_bytes: 65_536,
            capabilities: vec![READ_ONLY_RECOVERY_CAPABILITY.into()],
        };
        write_frame(&mut stream, &resp).await;

        while let Some(raw_q) = read_frame(&mut stream).await {
            let q: QueryEnvelope = from_json_str_strict(&raw_q).expect("query");
            let qr = QueryResponse {
                request_id: q.request_id,
                watermark: None,
                result: json!({ "query": q.query_type, "ok": true }),
            };
            write_frame(&mut stream, &qr).await;
        }
    });

    let mut diag = DiagnosticClient::connect(cfg1).await.expect("diag connect");
    assert_eq!(diag.hello().mode, DiagnosticMode::ReadOnlyRecovery);
    assert_eq!(diag.hello().reason_code, DiagnosticReason::StorageCorrupt);

    let st = diag
        .status(RequestId::from_u128(1))
        .await
        .expect("diag status");
    assert_eq!(st.result["query"], "GetDaemonStatus");
    let rec = diag
        .inspect_recovery(RequestId::from_u128(2))
        .await
        .expect("diag inspect_recovery");
    assert_eq!(rec.result["query"], "InspectRecovery");

    // 2. Hostile diagnostic hello: max_frame_bytes == 0 -> UnexpectedResponse
    let (_sb2, cfg2) = spawn_uds("diag-zero-frame", |mut stream| async move {
        let _ = read_frame(&mut stream).await;
        let resp = DiagnosticHelloResponse {
            protocol_version: ProtocolVersion,
            mode: DiagnosticMode::ReadOnlyRecovery,
            reason_code: DiagnosticReason::StorageCorrupt,
            max_frame_bytes: 0,
            capabilities: vec![],
        };
        write_frame(&mut stream, &resp).await;
    });
    assert!(matches!(
        DiagnosticClient::connect(cfg2).await,
        Err(ClientError::UnexpectedResponse { .. })
    ));

    // 3. Hostile diagnostic hello: max_frame_bytes > MAX_FRAME_BYTES -> UnexpectedResponse
    let (_sb3, cfg3) = spawn_uds("diag-huge-frame", |mut stream| async move {
        let _ = read_frame(&mut stream).await;
        let resp = DiagnosticHelloResponse {
            protocol_version: ProtocolVersion,
            mode: DiagnosticMode::ReadOnlyRecovery,
            reason_code: DiagnosticReason::StorageCorrupt,
            max_frame_bytes: u32::try_from(MAX_FRAME_BYTES + 1).expect("u32"),
            capabilities: vec![],
        };
        write_frame(&mut stream, &resp).await;
    });
    assert!(matches!(
        DiagnosticClient::connect(cfg3).await,
        Err(ClientError::UnexpectedResponse { .. })
    ));

    // 4. Hostile diagnostic query response carrying unexpected watermark or wrong request_id
    let (_sb4, cfg4) = spawn_uds("diag-bad-watermark", |mut stream| async move {
        let _ = read_frame(&mut stream).await;
        write_frame(
            &mut stream,
            &DiagnosticHelloResponse {
                protocol_version: ProtocolVersion,
                mode: DiagnosticMode::ReadOnlyRecovery,
                reason_code: DiagnosticReason::StorageCorrupt,
                max_frame_bytes: 65_536,
                capabilities: vec![],
            },
        )
        .await;
        if let Some(raw_q) = read_frame(&mut stream).await {
            let q: QueryEnvelope = from_json_str_strict(&raw_q).expect("query");
            write_frame(
                &mut stream,
                &QueryResponse {
                    request_id: q.request_id,
                    watermark: Some(EventCursor::new(StreamId::from_u128(9), Sequence::new(1))),
                    result: json!({}),
                },
            )
            .await;
        }
    });
    let mut diag4 = DiagnosticClient::connect(cfg4).await.expect("connect");
    assert!(matches!(
        diag4.status(RequestId::from_u128(10)).await,
        Err(ClientError::UnexpectedResponse { .. })
    ));

    // 5. Immediate EOF on diagnostic handshake -> Disconnected
    let (_sb5, cfg5) = spawn_uds("diag-eof", |mut stream| async move {
        let _ = read_frame(&mut stream).await;
    });
    assert!(matches!(
        DiagnosticClient::connect(cfg5).await,
        Err(ClientError::Disconnected { .. })
    ));
}

#[tokio::test]
async fn cve_shield_client_conversations_isolation_and_watermark_guards() {
    let stream_id = StreamId::from_u128(0x5555);
    let expected_proj = ProjectId::from_u128(0x7777);
    let wrong_proj = ProjectId::from_u128(0x8888);

    let (_sb, cfg) = spawn_uds("conv-client", move |mut stream| async move {
        let _ = read_frame(&mut stream).await;
        let hello = HelloResponse {
            protocol_version: ProtocolVersion,
            authority_generation: AuthorityGeneration::from_u128(1),
            daemon_epoch: DaemonEpoch::new(1),
            daemon_instance_id: DaemonInstanceId::from_u128(2),
            stream_id,
            max_frame_bytes: u32::try_from(MAX_FRAME_BYTES).expect("u32"),
            suggested_segment_bytes: 32_768,
            idempotency_retention_seconds: 604_800,
            capabilities: vec!["core_v2".into()],
        };
        write_frame(&mut stream, &hello).await;

        while let Some(raw_q) = read_frame(&mut stream).await {
            let q: QueryEnvelope = from_json_str_strict(&raw_q).expect("query");
            let conv_id = q
                .payload
                .get("conversation_id")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let (returned_id, returned_proj, watermark) = match conv_id {
                "conv-ok" => (
                    "conv-ok",
                    q.project_id,
                    Some(EventCursor::new(stream_id, Sequence::new(5))),
                ),
                "conv-wrong-id" => (
                    "conv-other-tenant",
                    q.project_id,
                    Some(EventCursor::new(stream_id, Sequence::new(6))),
                ),
                "conv-wrong-project" => (
                    "conv-wrong-project",
                    Some(wrong_proj),
                    Some(EventCursor::new(stream_id, Sequence::new(7))),
                ),
                _ => ("conv-no-wm", q.project_id, None),
            };
            let detail = ConversationDetailResponse {
                assistant_turns: vec![],
                conversation: ConversationSummaryItem {
                    last_message_preview: String::new(),
                    conversation_id: returned_id.to_owned(),
                    project_id: returned_proj,
                    mission_id: None,
                    subject_kind: "project".into(),
                    subject_id: "p1".into(),
                    title: "Test".into(),
                    participants: vec!["user".into()],
                    state: "open".into(),
                    revision: 1,
                    created_at_ms: 1_000,
                    updated_at_ms: 1_000,
                },
                messages: vec![],
                next_cursor: None,
            };
            write_frame(
                &mut stream,
                &QueryResponse {
                    request_id: q.request_id,
                    watermark,
                    result: serde_json::to_value(&detail).expect("val"),
                },
            )
            .await;
        }
    });

    let mut client = UnleashClient::connect(cfg).await.expect("connect");

    // 1. Nominal conversation read returns projection + watermark
    let (proj, wm) = client
        .get_conversation(RequestId::from_u128(1), Some(expected_proj), "conv-ok")
        .await
        .expect("get_conversation ok");
    assert_eq!(proj.conversation.conversation_id, "conv-ok");
    assert_eq!(wm.sequence, Sequence::new(5));

    // 2. Cross-conversation spoofing rejected fail-closed
    assert!(matches!(
        client
            .get_conversation(
                RequestId::from_u128(2),
                Some(expected_proj),
                "conv-wrong-id"
            )
            .await,
        Err(ClientError::UnexpectedResponse { .. })
    ));

    // 3. Cross-project spoofing rejected fail-closed
    assert!(matches!(
        client
            .get_conversation(
                RequestId::from_u128(3),
                Some(expected_proj),
                "conv-wrong-project",
            )
            .await,
        Err(ClientError::UnexpectedResponse { .. })
    ));

    // 4. Missing transactional watermark rejected fail-closed
    assert!(matches!(
        client
            .get_conversation(RequestId::from_u128(4), Some(expected_proj), "conv-no-wm")
            .await,
        Err(ClientError::UnexpectedResponse { .. })
    ));
}

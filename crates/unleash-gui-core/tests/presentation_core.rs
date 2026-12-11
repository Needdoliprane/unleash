// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration du cœur de présentation agnostique `unleash-gui-core`
//! (`ADR-27`, `REQ-UI-012`, `REQ-UI-013`, `REQ-UI-014`, `REQ-CORE-010`).

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines,
    clippy::similar_names
)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use unleash_client::{ClientConfig, CommandCorrelationQueue, UnleashClient};
use unleash_domain::{
    AuthorityGeneration, CommandId, DaemonEpoch, DaemonInstanceId, OperationId, ProjectId,
    ReceiptId, RequestId, Revision, Sequence, Sha256Digest, StreamId,
};
use unleash_gui_core::{
    BeginSecretImportMeta, EventStreamSink, FORBIDDEN_GUI_OPERATIONS, GuiCommandInput,
    GuiErrorPayload, GuiQueryInput, GuiStreamNotification, GuiSubscribeInput, MAX_AST_DEPTH,
    MAX_AST_NODES, MAX_GUI_PAYLOAD_BYTES, MAX_MARKDOWN_INPUT_BYTES, MarkdownBlockNode,
    PresentationCore, PresentationError, StreamLimits, ensure_operation_kind,
    exposed_gui_operations, exposed_gui_parity_groups, extract_begin_secret_import_meta,
    parse_markdown_ast, prepare_command_payload, sanitize_external_url, tauri_command_name,
    validate_exposed_operation, validate_webview_payload,
};
use unleash_platform::{bind_private_unix_listener, verify_same_uid_peer};
use unleash_protocol::{
    ClientKind, ClientUploadSegment, CommandEnvelope, CommandReceipt, ErrorCode, EventCausation,
    EventCursor, EventEnvelope, HelloRequest, HelloResponse, MAX_FRAME_BYTES, OperationKind,
    OperationName, ProtocolVersion, QueryEnvelope, QueryResponse, ReasonCode, ReceiptState,
    RetryClass, Sensitivity, SubscribeEventsFrame, SubscribeEventsRequest, from_json_str_strict,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

struct ChannelSink {
    tx: mpsc::UnboundedSender<GuiStreamNotification>,
    closed: AtomicBool,
}

impl ChannelSink {
    fn pair() -> (Arc<Self>, mpsc::UnboundedReceiver<GuiStreamNotification>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            Arc::new(Self {
                tx,
                closed: AtomicBool::new(false),
            }),
            rx,
        )
    }

    fn mark_closed(&self) {
        self.closed.store(true, Ordering::SeqCst);
    }
}

impl EventStreamSink for ChannelSink {
    fn send(&self, notification: GuiStreamNotification) -> Result<(), String> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(String::from("sink fermé"));
        }
        self.tx
            .send(notification)
            .map_err(|_| String::from("récepteur sink fermé"))
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst) || self.tx.is_closed()
    }
}

struct CoreFixtureState {
    active_stream: StreamId,
    snapshot_seq: u64,
    snapshot_calls: usize,
    stall_next_query_ms: u64,
    stall_next_command_ms: u64,
    close_after_next_query: bool,
    drop_next_command_without_reply: bool,
    command_count: u64,
    received_upload_segments: Vec<ClientUploadSegment>,
    received_commands: Vec<CommandEnvelope>,
    stream_connections: u64,
    total_connections: u64,
}

struct CoreFixtureDaemon {
    socket_path: PathBuf,
    state: Arc<Mutex<CoreFixtureState>>,
    accept_task: JoinHandle<()>,
    _sandbox: tempfile::TempDir,
}

impl Drop for CoreFixtureDaemon {
    fn drop(&mut self) {
        self.accept_task.abort();
    }
}

impl CoreFixtureDaemon {
    fn start(active_stream: StreamId) -> Self {
        let sandbox = local_test_dir("gui-core-daemon").expect("temp dir local");
        let rdv = sandbox.path().join("rdv");
        unleash_platform::ensure_private_rendezvous_dir(&rdv).expect("rdv dir");
        let socket_path = rdv.join("daemon.sock");
        let std_listener = bind_private_unix_listener(&socket_path).expect("unix bind");
        std_listener.set_nonblocking(true).expect("nonblocking");
        let listener = UnixListener::from_std(std_listener).expect("tokio listener");

        let state = Arc::new(Mutex::new(CoreFixtureState {
            active_stream,
            snapshot_seq: 1,
            snapshot_calls: 0,
            stall_next_query_ms: 0,
            stall_next_command_ms: 0,
            close_after_next_query: false,
            drop_next_command_without_reply: false,
            command_count: 0,
            received_upload_segments: Vec::new(),
            received_commands: Vec::new(),
            stream_connections: 0,
            total_connections: 0,
        }));
        let bg = Arc::clone(&state);
        let accept_task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let st = Arc::clone(&bg);
                tokio::spawn(async move {
                    let _ = handle_conn(stream, st).await;
                });
            }
        });
        Self {
            socket_path,
            state,
            accept_task,
            _sandbox: sandbox,
        }
    }

    fn client_config(&self, request_timeout: Duration) -> ClientConfig {
        ClientConfig::new(self.socket_path.clone(), ClientKind::Gui, "1.0.0")
            .with_timeouts(Duration::from_secs(3), request_timeout)
    }
}

async fn read_frame(stream: &mut UnixStream) -> std::io::Result<Option<String>> {
    let mut header = [0u8; 4];
    match stream.read_exact(&mut header).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_be_bytes(header) as usize;
    assert!(len <= MAX_FRAME_BYTES);
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body).await?;
    Ok(Some(String::from_utf8(body).expect("utf8")))
}

async fn write_json<T: serde::Serialize>(
    stream: &mut UnixStream,
    value: &T,
) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(value).expect("serialize");
    let len = u32::try_from(bytes.len()).expect("u32 len");
    stream.write_all(&len.to_be_bytes()).await?;
    stream.write_all(&bytes).await?;
    stream.flush().await
}

fn make_event(
    stream_id: StreamId,
    seq: u64,
    event_id_seed: u128,
    event_type: String,
    project_id: Option<ProjectId>,
    actor_ref: &str,
) -> EventEnvelope {
    EventEnvelope {
        event_id: Uuid::from_u128(event_id_seed),
        stream_id,
        sequence: Sequence::new(seq),
        event_type,
        schema_version: 1,
        occurred_at: Utc::now(),
        recorded_at: Utc::now(),
        project_id,
        aggregate_id: Uuid::from_u128(1),
        aggregate_revision: Revision::new(seq),
        actor_ref: actor_ref.to_owned(),
        correlation_id: Uuid::from_u128(0xCC00_0000 + u128::from(seq)),
        causation: EventCausation::from_command_receipt(ReceiptId::from_u128(1)),
        command_id: None,
        payload_hash: Sha256Digest::from_bytes(b"core-test"),
        payload: Map::new(),
        sensitivity: Sensitivity::Public,
    }
}

async fn handle_conn(
    mut stream: UnixStream,
    state: Arc<Mutex<CoreFixtureState>>,
) -> std::io::Result<()> {
    verify_same_uid_peer(&stream)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e))?;
    let peer_actor_ref = format!("uid:{}", unleash_platform::effective_uid());
    let Some(hello_raw) = read_frame(&mut stream).await? else {
        return Ok(());
    };
    let _hello: HelloRequest = from_json_str_strict(&hello_raw)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;

    let active_stream = {
        let mut st = state.lock().expect("lock");
        st.total_connections += 1;
        st.active_stream
    };
    let authority_generation = AuthorityGeneration::from_u128(0x2700_0001);
    let hello_resp = HelloResponse {
        protocol_version: ProtocolVersion,
        authority_generation,
        daemon_epoch: DaemonEpoch::new(1),
        daemon_instance_id: DaemonInstanceId::from_u128(0xD027_0001),
        stream_id: active_stream,
        max_frame_bytes: u32::try_from(MAX_FRAME_BYTES).expect("u32"),
        suggested_segment_bytes: 32 * 1024,
        idempotency_retention_seconds: 604_800,
        capabilities: vec![String::from("core_v2"), String::from("events")],
    };
    write_json(&mut stream, &hello_resp).await?;

    while let Some(raw) = read_frame(&mut stream).await? {
        if let Ok(query) = from_json_str_strict::<QueryEnvelope>(&raw) {
            let (cur_stream, snap_seq, stall_ms, close_after) = {
                let mut st = state.lock().expect("lock");
                if query.query_type == "GetStateSnapshot" {
                    st.snapshot_calls += 1;
                }
                let stall = st.stall_next_query_ms;
                st.stall_next_query_ms = 0;
                let close = st.close_after_next_query;
                st.close_after_next_query = false;
                (st.active_stream, st.snapshot_seq, stall, close)
            };
            if stall_ms > 0 {
                tokio::time::sleep(Duration::from_millis(stall_ms)).await;
            }
            let resp = QueryResponse {
                request_id: query.request_id,
                watermark: Some(EventCursor::new(cur_stream, Sequence::new(snap_seq))),
                result: json!({
                    "query_type": query.query_type,
                    "snapshot_seq": snap_seq,
                    "mode": "ready",
                }),
            };
            write_json(&mut stream, &resp).await?;
            if close_after {
                break;
            }
        } else if let Ok(sub_req) = from_json_str_strict::<SubscribeEventsRequest>(&raw) {
            let (cur_stream, snap_seq, conn_num) = {
                let mut st = state.lock().expect("lock");
                st.stream_connections += 1;
                (st.active_stream, st.snapshot_seq, st.stream_connections)
            };
            if sub_req.stream_id != cur_stream {
                let resync = SubscribeEventsFrame::ResyncRequired {
                    stream_id: cur_stream,
                    current_watermark: EventCursor::new(cur_stream, Sequence::new(snap_seq)),
                    reason: String::from("stale_stream_id"),
                };
                write_json(&mut stream, &resync).await?;
                break;
            }
            let base = sub_req.after_sequence.as_u64();
            let dup_id = 0xE100_0000 + u128::from(conn_num) * 1000 + u128::from(base + 1);
            let frame1 = SubscribeEventsFrame::Events {
                events: vec![
                    // Stale sequence (should be deduplicated)
                    make_event(
                        cur_stream,
                        base,
                        dup_id - 1,
                        format!("Stale{conn_num}"),
                        sub_req.project_id,
                        &peer_actor_ref,
                    ),
                    // Valid next event
                    make_event(
                        cur_stream,
                        base + 1,
                        dup_id,
                        format!("FirstBatch{conn_num}"),
                        sub_req.project_id,
                        &peer_actor_ref,
                    ),
                    // Duplicate event_id (should be deduplicated)
                    make_event(
                        cur_stream,
                        base + 2,
                        dup_id,
                        format!("DupBatch{conn_num}"),
                        sub_req.project_id,
                        &peer_actor_ref,
                    ),
                ],
                cursor: EventCursor::new(cur_stream, Sequence::new(base + 2)),
            };
            write_json(&mut stream, &frame1).await?;

            // Push periodic live batches while the subscription remains open
            let mut next_seq = base + 3;
            for tick in 1..=6u64 {
                tokio::time::sleep(Duration::from_millis(60)).await;
                let frame = SubscribeEventsFrame::Events {
                    events: vec![make_event(
                        cur_stream,
                        next_seq,
                        0xE200_0000 + u128::from(conn_num) * 1000 + u128::from(tick),
                        format!("LiveTick{tick}"),
                        sub_req.project_id,
                        &peer_actor_ref,
                    )],
                    cursor: EventCursor::new(cur_stream, Sequence::new(next_seq)),
                };
                if write_json(&mut stream, &frame).await.is_err() {
                    break;
                }
                next_seq += 1;
            }
            let _ = read_frame(&mut stream).await;
            break;
        } else if let Ok(seg) = from_json_str_strict::<ClientUploadSegment>(&raw) {
            state
                .lock()
                .expect("lock")
                .received_upload_segments
                .push(seg);
        } else if let Ok(cmd) = from_json_str_strict::<CommandEnvelope>(&raw) {
            let (stall_ms, drop_reply, count, cur_stream) = {
                let mut st = state.lock().expect("lock");
                st.received_commands.push(cmd.clone());
                st.command_count += 1;
                let stall = st.stall_next_command_ms;
                st.stall_next_command_ms = 0;
                let drop_r = st.drop_next_command_without_reply;
                st.drop_next_command_without_reply = false;
                (stall, drop_r, st.command_count, st.active_stream)
            };
            if stall_ms > 0 {
                tokio::time::sleep(Duration::from_millis(stall_ms)).await;
            }
            if drop_reply {
                break;
            }
            let receipt = CommandReceipt {
                receipt_id: ReceiptId::from_u128(0x9027_0000 + u128::from(count)),
                command_id: cmd.command_id,
                accepted_at: Utc::now(),
                aggregate_id: cmd.aggregate_id,
                new_revision: cmd.expected_revision.next(),
                operation_id: Some(OperationId::from_u128(0x8027_0001)),
                state: ReceiptState::Accepted,
                event_cursor: EventCursor::new(cur_stream, Sequence::new(count)),
                result_ref: Some(format!("ok:{count}")),
            };
            let _ = write_json(&mut stream, &receipt).await;
        } else {
            break;
        }
    }
    Ok(())
}

// T-REQ-UI-012 / ADR-27 : exactitude du registre 200 opérations / 58 groupes PAR-* / 4 interdites
#[test]
fn t_req_ui_012_registry_200_operations_58_parity_groups_and_4_forbidden() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let catalog_path = root.join(".claude/catalog/operations.json");
    let raw = fs::read_to_string(&catalog_path).expect("operations.json lisible");
    let catalog: Value = serde_json::from_str(&raw).expect("JSON catalogue valide");
    let ops = catalog["operations"].as_array().expect("liste operations");

    let expected_exposed: BTreeSet<String> = ops
        .iter()
        .filter(|o| {
            o["parity_group_ids"]
                .as_array()
                .is_some_and(|pgs| !pgs.is_empty())
        })
        .map(|o| o["name"].as_str().expect("nom").to_owned())
        .collect();
    assert_eq!(expected_exposed.len(), 200);

    let exposed = exposed_gui_operations();
    assert_eq!(exposed.len(), 200);
    let exposed_names: BTreeSet<String> = exposed.iter().map(|o| o.as_str().to_owned()).collect();
    assert_eq!(exposed_names, expected_exposed);

    let parity_groups = exposed_gui_parity_groups();
    assert_eq!(parity_groups.len(), 58);

    assert_eq!(FORBIDDEN_GUI_OPERATIONS.len(), 4);
    for forbidden in [
        OperationName::Hello,
        OperationName::RecordClaim,
        OperationName::RecordObservation,
        OperationName::RecordJudgment,
    ] {
        assert!(FORBIDDEN_GUI_OPERATIONS.contains(&forbidden));
        let err = validate_exposed_operation(forbidden.as_str())
            .expect_err("opération interdite doit être rejetée");
        assert!(matches!(err, PresentationError::ForbiddenOperation { .. }));
        let payload = GuiErrorPayload::from(&err);
        assert_eq!(payload.code, ErrorCode::CapabilityDenied);
        assert_eq!(payload.reason_code, Some(ReasonCode::UnauthorizedAction));
        assert_eq!(payload.retry_class, RetryClass::Never);
    }

    assert!(matches!(
        validate_exposed_operation("GenericAdminProxy"),
        Err(PresentationError::ForbiddenOperation { .. })
    ));
    assert!(matches!(
        ensure_operation_kind(OperationName::GetOverview, OperationKind::Command),
        Err(PresentationError::InvalidInput { .. })
    ));
    assert_eq!(
        tauri_command_name(OperationName::GetDaemonStatus),
        "op_get_daemon_status"
    );
}

// T-REQ-UI-014 / ADR-27 : validation payloads, actor_ref, upload inline CSV et BeginSecretImportMeta
#[test]
fn t_req_ui_014_payload_validation_inline_upload_and_begin_secret_meta() {
    let mut forged = Map::new();
    forged.insert(String::from("actor_ref"), json!("root:spoof"));
    assert!(matches!(
        validate_webview_payload(&forged),
        Err(PresentationError::InvalidInput { .. })
    ));
    assert!(matches!(
        prepare_command_payload(OperationName::CreateProject, &forged),
        Err(PresentationError::InvalidInput { .. })
    ));

    let mut forged_delegated = Map::new();
    forged_delegated.insert(String::from("delegated_actor"), json!("oidc:mallory"));
    assert!(matches!(
        validate_webview_payload(&forged_delegated),
        Err(PresentationError::InvalidInput { .. })
    ));
    assert!(matches!(
        prepare_command_payload(OperationName::ResolveActionApproval, &forged_delegated),
        Err(PresentationError::InvalidInput { .. })
    ));

    // Rejet récursif borné d'actor_ref et delegated_actor dans les objets et tableaux imbriqués (m-2, AUD-UNL-022)
    let mut nested_obj = Map::new();
    nested_obj.insert(
        String::from("meta"),
        json!({ "inner": { "actor_ref": "root:nested" } }),
    );
    assert!(matches!(
        validate_webview_payload(&nested_obj),
        Err(PresentationError::InvalidInput { .. })
    ));
    assert!(matches!(
        prepare_command_payload(OperationName::CreateProject, &nested_obj),
        Err(PresentationError::InvalidInput { .. })
    ));

    let mut nested_delegated_obj = Map::new();
    nested_delegated_obj.insert(
        String::from("meta"),
        json!({ "inner": { "delegated_actor": "oidc:mallory" } }),
    );
    assert!(matches!(
        validate_webview_payload(&nested_delegated_obj),
        Err(PresentationError::InvalidInput { .. })
    ));
    assert!(matches!(
        prepare_command_payload(OperationName::ResolveActionApproval, &nested_delegated_obj),
        Err(PresentationError::InvalidInput { .. })
    ));

    let mut nested_arr = Map::new();
    nested_arr.insert(
        String::from("items"),
        json!([1, "ok", { "actor_ref": "root:in_array" }]),
    );
    assert!(matches!(
        validate_webview_payload(&nested_arr),
        Err(PresentationError::InvalidInput { .. })
    ));
    assert!(matches!(
        prepare_command_payload(OperationName::CreateProject, &nested_arr),
        Err(PresentationError::InvalidInput { .. })
    ));

    let mut nested_delegated_arr = Map::new();
    nested_delegated_arr.insert(
        String::from("items"),
        json!([1, "ok", { "delegated_actor": "oidc:mallory" }]),
    );
    assert!(matches!(
        validate_webview_payload(&nested_delegated_arr),
        Err(PresentationError::InvalidInput { .. })
    ));
    assert!(matches!(
        prepare_command_payload(OperationName::ResolveActionApproval, &nested_delegated_arr),
        Err(PresentationError::InvalidInput { .. })
    ));

    // Profondeur excessive (> 32) rejetée fail-closed
    let mut deep_val = json!("leaf");
    for _ in 0..40 {
        deep_val = json!({ "child": deep_val });
    }
    let mut too_deep = Map::new();
    too_deep.insert(String::from("root"), deep_val);
    assert!(matches!(
        validate_webview_payload(&too_deep),
        Err(PresentationError::InvalidInput { .. })
    ));

    let mut oversized = Map::new();
    oversized.insert(
        String::from("blob"),
        Value::String("a".repeat(MAX_GUI_PAYLOAD_BYTES + 1)),
    );
    assert!(matches!(
        validate_webview_payload(&oversized),
        Err(PresentationError::InvalidInput { .. })
    ));

    // client_upload_inline autorisé uniquement pour ImportAutomationData
    let csv = "sku,qty\nA,2\n";
    let mut inline_payload = Map::new();
    inline_payload.insert(
        String::from("source"),
        json!({ "kind": "client_upload_inline", "csv_utf8": csv }),
    );
    assert!(matches!(
        prepare_command_payload(OperationName::CreateProject, &inline_payload),
        Err(PresentationError::InvalidInput { .. })
    ));

    let (effective, bytes) =
        prepare_command_payload(OperationName::ImportAutomationData, &inline_payload)
            .expect("ImportAutomationData client_upload_inline valide");
    assert_eq!(bytes.as_deref(), Some(csv.as_bytes()));
    assert_eq!(effective["source"]["kind"], "client_upload");
    assert_eq!(effective["source"]["byte_length"], csv.len() as u64);

    // Champs inconnus dans client_upload_inline refusés
    let mut bad_inline = Map::new();
    bad_inline.insert(
        String::from("source"),
        json!({ "kind": "client_upload_inline", "csv_utf8": csv, "extra": 1 }),
    );
    assert!(prepare_command_payload(OperationName::ImportAutomationData, &bad_inline).is_err());

    // BeginSecretImportMeta
    let agg = Uuid::from_u128(0xBBBB_0001);
    assert_eq!(
        extract_begin_secret_import_meta(OperationName::CreateProject, &Map::new(), agg),
        None
    );
    let mut bsi_default = Map::new();
    bsi_default.insert(String::from("purpose"), json!("api_key"));
    assert_eq!(
        extract_begin_secret_import_meta(OperationName::BeginSecretImport, &bsi_default, agg),
        Some(BeginSecretImportMeta {
            session_id: agg.to_string(),
            target_ref: agg.to_string(),
            purpose: Some(String::from("api_key")),
        })
    );
    let mut bsi_target = Map::new();
    bsi_target.insert(String::from("purpose"), json!("connector_auth"));
    bsi_target.insert(String::from("target_id"), json!("conn-42"));
    assert_eq!(
        extract_begin_secret_import_meta(OperationName::BeginSecretImport, &bsi_target, agg),
        Some(BeginSecretImportMeta {
            session_id: agg.to_string(),
            target_ref: String::from("conn-42"),
            purpose: Some(String::from("connector_auth")),
        })
    );
}

// T-REQ-UI-014 / ADR-27 : neutralisation Markdown AST (HTML/SVG/URLs hostiles et bornes)
#[test]
fn t_req_ui_014_markdown_ast_neutralizes_html_svg_urls_and_enforces_bounds() {
    for bad_url in [
        "",
        "javascript:alert(1)",
        "data:text/html,<script>alert(1)</script>",
        "file:///etc/passwd",
        "vbscript:msgbox(1)",
        "https://user:pass@example.com/secret",
        "https://@example.com/",
        "https://",
        "http:///no-host",
        "https://example.com/\nfoo",
    ] {
        assert_eq!(
            sanitize_external_url(bad_url),
            None,
            "URL hostile doit être refusée : {bad_url}"
        );
    }
    assert_eq!(
        sanitize_external_url(" https://example.org/docs?q=1#top "),
        Some(String::from("https://example.org/docs?q=1#top"))
    );

    let hostile_md = concat!(
        "# Rapport\n\n",
        "<script>alert(1)</script>\n\n",
        "<svg onload=\"alert(2)\"></svg>\n\n",
        "[JS](javascript:alert(3)) [Data](data:text/html,hi) [File](file:///etc/passwd) ",
        "[Creds](https://u:p@example.com) [Safe](https://example.org/ok)\n"
    );
    let ast = parse_markdown_ast(hostile_md).expect("parsing AST réussit");
    assert!(ast.blocked_raw_html_count >= 2);
    assert_eq!(ast.blocked_url_count, 4);
    assert!(!ast.truncated);
    assert!(matches!(
        ast.blocks.first(),
        Some(MarkdownBlockNode::Heading { level: 1, .. })
    ));

    // Dépassement MAX_MARKDOWN_INPUT_BYTES refusé
    let too_big = "x".repeat(MAX_MARKDOWN_INPUT_BYTES + 1);
    assert!(matches!(
        parse_markdown_ast(&too_big),
        Err(PresentationError::InvalidInput { .. })
    ));

    // Profondeur excessive bornée à MAX_AST_DEPTH
    let deep = format!("{}texte", "> ".repeat(MAX_AST_DEPTH + 10));
    let deep_ast = parse_markdown_ast(&deep).expect("profondeur bornée");
    assert!(deep_ast.truncated);

    // Nombre excessif de nœuds borné à MAX_AST_NODES
    let many_nodes = "- item\n".repeat(MAX_AST_NODES);
    let wide_ast = parse_markdown_ast(&many_nodes).expect("nombre de nœuds borné");
    assert!(wide_ast.truncated);
    assert!(wide_ast.total_nodes <= MAX_AST_NODES);
}

// T-REQ-UI-013 / A04-001 : requêtes, commandes corrélées, upload inline CSV, timeout OutcomeUnknown
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_req_ui_013_presentation_core_query_command_timeout_and_daemon_survival() {
    let stream_id = StreamId::from_u128(0x2701);
    let daemon = CoreFixtureDaemon::start(stream_id);
    let core = PresentationCore::new(
        Some(daemon.client_config(Duration::from_millis(120))),
        CommandCorrelationQueue::in_memory(),
        StreamLimits::default(),
    );

    // 1. Requête valide
    let resp = core
        .execute_query(
            OperationName::GetOverview,
            GuiQueryInput {
                project_id: None,
                payload: Map::new(),
            },
        )
        .await
        .expect("GetOverview réussit");
    assert_eq!(resp.result["mode"], "ready");

    // 2. Opération interdite rejetée avant tout envoi
    assert!(matches!(
        core.execute_query(
            OperationName::Hello,
            GuiQueryInput {
                project_id: None,
                payload: Map::new(),
            },
        )
        .await,
        Err(PresentationError::ForbiddenOperation { .. })
    ));

    // 3. Commande BeginSecretImport retourne CommandReceipt + BeginSecretImportMeta et actor_ref=None
    let agg_id = Uuid::from_u128(0xAAAA_0001);
    let mut bsi_payload = Map::new();
    bsi_payload.insert(String::from("purpose"), json!("api_key"));
    bsi_payload.insert(String::from("target_id"), json!("sec-openai"));
    let (receipt, meta) = core
        .submit_command(
            OperationName::BeginSecretImport,
            GuiCommandInput {
                project_id: None,
                aggregate_id: agg_id,
                expected_revision: 0,
                command_id: CommandId::from_u128(0xC001),
                payload: bsi_payload,
            },
        )
        .await
        .expect("BeginSecretImport réussit");
    assert_eq!(receipt.state, ReceiptState::Accepted);
    assert_eq!(
        meta,
        Some(BeginSecretImportMeta {
            session_id: agg_id.to_string(),
            target_ref: String::from("sec-openai"),
            purpose: Some(String::from("api_key")),
        })
    );
    assert!(
        daemon.state.lock().expect("lock").received_commands[0]
            .actor_ref
            .is_none(),
        "actor_ref ne doit jamais être défini par le client"
    );

    // 4. Timeout post-dispatch -> CommandOutcomeUnknown + réinitialisation socket sans CorrelationMismatch
    daemon.state.lock().expect("lock").stall_next_command_ms = 400;
    let stalled_cmd_id = CommandId::from_u128(0xC002);
    let err = core
        .submit_command(
            OperationName::CreateProject,
            GuiCommandInput {
                project_id: None,
                aggregate_id: Uuid::from_u128(0xAAAA_0002),
                expected_revision: 0,
                command_id: stalled_cmd_id,
                payload: Map::new(),
            },
        )
        .await
        .expect_err("timeout après dispatch doit renvoyer CommandOutcomeUnknown");
    assert!(matches!(
        err,
        PresentationError::CommandOutcomeUnknown { command_id, .. } if command_id == stalled_cmd_id
    ));
    let wire = GuiErrorPayload::from(&err);
    assert_eq!(wire.code, ErrorCode::OutcomeUnknown);
    assert_eq!(wire.retry_class, RetryClass::AfterReconciliation);

    tokio::time::sleep(Duration::from_millis(350)).await;
    let post_timeout = core
        .execute_query(
            OperationName::GetDaemonStatus,
            GuiQueryInput {
                project_id: None,
                payload: Map::new(),
            },
        )
        .await
        .expect("la connexion réinitialisée doit réussir sans CorrelationMismatch");
    assert_eq!(post_timeout.result["mode"], "ready");

    // 5. Upload inline CSV (ImportAutomationData) segmenté via PresentationCore
    let csv = "sku,qty\nSKU-1,10\n";
    let mut upload_payload = Map::new();
    upload_payload.insert(
        String::from("source"),
        json!({ "kind": "client_upload_inline", "csv_utf8": csv }),
    );
    let (upload_receipt, upload_meta) = core
        .submit_command(
            OperationName::ImportAutomationData,
            GuiCommandInput {
                project_id: None,
                aggregate_id: Uuid::from_u128(0xAAAA_0003),
                expected_revision: 0,
                command_id: CommandId::from_u128(0xC003),
                payload: upload_payload,
            },
        )
        .await
        .expect("ImportAutomationData inline CSV réussit");
    assert_eq!(upload_receipt.state, ReceiptState::Accepted);
    assert_eq!(upload_meta, None);
    {
        let st = daemon.state.lock().expect("lock");
        assert_eq!(st.received_upload_segments.len(), 1);
        let last_cmd = st.received_commands.last().expect("commande reçue");
        assert_eq!(last_cmd.payload["source"]["kind"], "client_upload");
        assert_eq!(last_cmd.payload["source"]["byte_length"], csv.len() as u64);
    }
}

// T-ADR-27 : isolation multi-sessions, quotas max_per_session / max_global, drop immédiat et cancel_session_streams
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_adr27_multi_session_streams_quotas_cancellation_and_sink_closure() {
    let stream_id = StreamId::from_u128(0x2702);
    let daemon = CoreFixtureDaemon::start(stream_id);
    let core = PresentationCore::new(
        Some(daemon.client_config(Duration::from_secs(2))),
        CommandCorrelationQueue::in_memory(),
        StreamLimits {
            max_per_session: 2,
            max_global: 3,
        },
    );

    let sub_input = || GuiSubscribeInput {
        project_id: None,
        aggregate_id: None,
        batch_limit: Some(50),
    };

    // Session A : 2 abonnements autorisés
    let (sink_a1, mut rx_a1) = ChannelSink::pair();
    let (_, lease_a1) = core
        .subscribe_events_with_sink("session-a", sub_input(), None, sink_a1)
        .await
        .expect("session-a #1");
    let (sink_a2, mut rx_a2) = ChannelSink::pair();
    let (_, lease_a2) = core
        .subscribe_events_with_sink("session-a", sub_input(), None, sink_a2)
        .await
        .expect("session-a #2");

    // 3e abonnement sur session-a refusé par max_per_session = 2
    let (sink_a3, _rx_a3) = ChannelSink::pair();
    let err_session = core
        .subscribe_events_with_sink("session-a", sub_input(), None, sink_a3)
        .await
        .expect_err("dépassement max_per_session doit échouer");
    assert!(matches!(
        err_session,
        PresentationError::StreamCapacityExceeded {
            scope: "session",
            limit: 2
        }
    ));
    let err_wire = GuiErrorPayload::from(&err_session);
    assert_eq!(err_wire.code, ErrorCode::ResourceBusy);
    assert_eq!(err_wire.retry_class, RetryClass::AfterBackoff);

    // Session B : 1er abonnement autorisé (global = 3), 2e refusé par max_global = 3
    let (sink_b1, mut rx_b1) = ChannelSink::pair();
    let (_, lease_b1) = core
        .subscribe_events_with_sink("session-b", sub_input(), None, sink_b1)
        .await
        .expect("session-b #1");

    let (sink_b2, _rx_b2) = ChannelSink::pair();
    let err_global = core
        .subscribe_events_with_sink("session-b", sub_input(), None, sink_b2)
        .await
        .expect_err("dépassement max_global doit échouer");
    assert!(matches!(
        err_global,
        PresentationError::StreamCapacityExceeded {
            scope: "global",
            limit: 3
        }
    ));

    let (total, by_session) = core.active_stream_counts();
    assert_eq!(total, 3);
    assert_eq!(
        by_session,
        BTreeMap::from([
            (String::from("session-a"), 2usize),
            (String::from("session-b"), 1usize),
        ])
    );

    // Relâcher lease_a1 libère immédiatement 1 place sans interrompre a2 ni b1
    drop(lease_a1);
    let (total_after_drop, by_session_after_drop) = core.active_stream_counts();
    assert_eq!(total_after_drop, 2);
    assert_eq!(by_session_after_drop.get("session-a"), Some(&1));
    assert_eq!(by_session_after_drop.get("session-b"), Some(&1));

    // Session B peut immédiatement ouvrir son 2e abonnement
    let (sink_b2_ok, mut rx_b2_ok) = ChannelSink::pair();
    let (_, lease_b2) = core
        .subscribe_events_with_sink(
            "session-b",
            sub_input(),
            None,
            Arc::clone(&sink_b2_ok) as Arc<dyn EventStreamSink>,
        )
        .await
        .expect("session-b #2 réussit dès libération du quota");

    // Marquer sink_b2_ok comme fermé libère la place sur la vérification suivante
    sink_b2_ok.mark_closed();
    let (total_after_close, by_session_after_close) = core.active_stream_counts();
    assert_eq!(total_after_close, 2);
    assert_eq!(by_session_after_close.get("session-b"), Some(&1));
    drop(lease_b2);

    // Vérifier que les snapshots initiaux sont bien reçus
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(2), rx_a1.recv()).await,
        Ok(Some(GuiStreamNotification::SnapshotLoaded { .. }))
    ));
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(2), rx_a2.recv()).await,
        Ok(Some(GuiStreamNotification::SnapshotLoaded { .. }))
    ));
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(2), rx_b1.recv()).await,
        Ok(Some(GuiStreamNotification::SnapshotLoaded { .. }))
    ));
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(2), rx_b2_ok.recv()).await,
        Ok(Some(GuiStreamNotification::SnapshotLoaded { .. }))
    ));

    // cancel_session_streams("session-a") coupe uniquement session-a ; session-b continue à recevoir
    let cancelled = core.cancel_session_streams("session-a");
    assert_eq!(cancelled, 1);
    let (total_after_cancel, by_session_after_cancel) = core.active_stream_counts();
    assert_eq!(total_after_cancel, 1);
    assert!(!by_session_after_cancel.contains_key("session-a"));
    assert_eq!(by_session_after_cancel.get("session-b"), Some(&1));

    let next_b1 = tokio::time::timeout(Duration::from_secs(2), rx_b1.recv())
        .await
        .expect("timeout rx_b1")
        .expect("session-b doit continuer à recevoir des lots après annulation de session-a");
    assert!(matches!(next_b1, GuiStreamNotification::Events { .. }));

    // detach() garde l'abonnement actif jusqu'à set_client_config() / stop_all_streams()
    let detached_id = lease_b1.detach();
    assert!(detached_id.as_u64() > 0);
    assert_eq!(core.active_stream_counts().0, 1);
    core.set_client_config(daemon.client_config(Duration::from_secs(2)))
        .await;
    assert_eq!(
        core.active_stream_counts().0,
        0,
        "set_client_config doit arrêter les flux actifs y compris détachés"
    );

    // cancel() explicite libère immédiatement la place
    let (sink_c, _rx_c) = ChannelSink::pair();
    let (_, lease_c) = core
        .subscribe_events_with_sink("session-c", sub_input(), None, sink_c)
        .await
        .expect("session-c");
    assert_eq!(lease_c.session_key(), "session-c");
    assert_eq!(core.active_stream_counts().0, 1);
    lease_c.cancel();
    assert_eq!(core.active_stream_counts().0, 0);

    drop(lease_a2);
    drop(core);

    // INV-032 : le daemon survit intact après fermeture des flux et de PresentationCore
    let mut cli = UnleashClient::connect(daemon.client_config(Duration::from_secs(2)))
        .await
        .expect("le daemon reste joignable");
    let _ = cli
        .query(&unleash_protocol::QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0x9999),
            query_type: String::from("GetDaemonStatus"),
            project_id: None,
            payload: Map::new(),
        })
        .await
        .expect("daemon toujours sain");
}

// T-REQ-CORE-010 / ADR-27 : reprise EventCursor sans snapshot redondant + gestion ResyncRequired
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_req_core_010_adr27_resume_from_cursor_and_resync_required() {
    let s1 = StreamId::from_u128(0x2710);
    let s2 = StreamId::from_u128(0x2720);
    let daemon = CoreFixtureDaemon::start(s1);
    let core = PresentationCore::new(
        Some(daemon.client_config(Duration::from_secs(2))),
        CommandCorrelationQueue::in_memory(),
        StreamLimits::default(),
    );

    let sub_input = || GuiSubscribeInput {
        project_id: None,
        aggregate_id: None,
        batch_limit: Some(50),
    };

    // 1. Reprise sur curseur valide (s1, seq=5) : aucun GetStateSnapshot initial
    let resume_cursor = EventCursor::new(s1, Sequence::new(5));
    let (sink1, mut rx1) = ChannelSink::pair();
    let (returned_cursor, lease1) = core
        .subscribe_events_with_sink("sse-1", sub_input(), Some(resume_cursor), sink1)
        .await
        .expect("reprise sur curseur valide réussit");
    assert_eq!(returned_cursor, resume_cursor);
    assert_eq!(
        daemon.state.lock().expect("lock").snapshot_calls,
        0,
        "reprise sur curseur ne doit pas déclencher GetStateSnapshot initial"
    );

    // La première notification est directement un lot Events dédupliqué (seq=6 uniquement)
    let first = tokio::time::timeout(Duration::from_secs(2), rx1.recv())
        .await
        .expect("timeout first resumed batch")
        .expect("notification Events");
    match first {
        GuiStreamNotification::Events { events, cursor } => {
            let seqs: Vec<u64> = events.iter().map(|e| e.sequence.as_u64()).collect();
            assert_eq!(seqs, vec![6], "seq=5 et doublon event_id filtrés");
            assert_eq!(cursor, EventCursor::new(s1, Sequence::new(7)));
        }
        other => panic!("Attendu Events direct sans SnapshotLoaded, obtenu {other:?}"),
    }
    drop(lease1);

    // 2. Bascule sur s2 : reprise avec ancien curseur s1 -> ResyncRequired -> SnapshotLoaded puis Events
    {
        let mut st = daemon.state.lock().expect("lock");
        st.active_stream = s2;
        st.snapshot_seq = 40;
    }
    let (sink2, mut rx2) = ChannelSink::pair();
    let (_cursor2, lease2) = core
        .subscribe_events_with_sink("sse-2", sub_input(), Some(resume_cursor), sink2)
        .await
        .expect("ouverture reprise avant ResyncRequired");

    let resync_notif = tokio::time::timeout(Duration::from_secs(2), rx2.recv())
        .await
        .expect("timeout resync snapshot")
        .expect("SnapshotLoaded après ResyncRequired");
    match resync_notif {
        GuiStreamNotification::SnapshotLoaded {
            watermark,
            resync_reason,
            ..
        } => {
            assert_eq!(watermark, EventCursor::new(s2, Sequence::new(40)));
            assert_eq!(resync_reason.as_deref(), Some("stale_stream_id"));
        }
        other => panic!("Attendu SnapshotLoaded sur ResyncRequired, obtenu {other:?}"),
    }
    assert_eq!(daemon.state.lock().expect("lock").snapshot_calls, 1);

    let post_resync = tokio::time::timeout(Duration::from_secs(2), rx2.recv())
        .await
        .expect("timeout post-resync events")
        .expect("Events post-resync sur S2");
    match post_resync {
        GuiStreamNotification::Events { events, cursor } => {
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].stream_id, s2);
            assert_eq!(events[0].sequence, Sequence::new(41));
            assert_eq!(cursor.stream_id, s2);
        }
        other => panic!("Attendu Events sur S2, obtenu {other:?}"),
    }
    drop(lease2);
}

// T-ADR-27-M5-m3 : annulation async en vol ne désynchronise pas l'UDS et resync_conn est paresseux
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_adr27_async_cancel_resets_uds_and_lazy_resync_avoids_extra_socket() {
    let stream_id = StreamId::from_u128(0x2730);
    let daemon = CoreFixtureDaemon::start(stream_id);
    let core = PresentationCore::new(
        Some(daemon.client_config(Duration::from_secs(3))),
        CommandCorrelationQueue::in_memory(),
        StreamLimits::default(),
    );

    // 1. Établir la connexion UDS partagée puis annuler une requête en vol (M-5).
    let first = core
        .execute_query(
            OperationName::GetOverview,
            GuiQueryInput {
                project_id: None,
                payload: Map::new(),
            },
        )
        .await
        .expect("première lecture");
    assert_eq!(first.result["query_type"], "GetOverview");
    let conns_after_first = daemon.state.lock().expect("lock").total_connections;
    assert_eq!(conns_after_first, 1);

    daemon.state.lock().expect("lock").stall_next_query_ms = 350;
    let cancelled = tokio::time::timeout(
        Duration::from_millis(50),
        core.execute_query(
            OperationName::GetOverview,
            GuiQueryInput {
                project_id: None,
                payload: Map::new(),
            },
        ),
    )
    .await;
    assert!(
        cancelled.is_err(),
        "la future en vol doit être annulée par le timeout externe"
    );

    // La requête suivante doit ouvrir une nouvelle socket UDS propre sans CorrelationMismatch.
    let after_cancel = core
        .execute_query(
            OperationName::GetDaemonStatus,
            GuiQueryInput {
                project_id: None,
                payload: Map::new(),
            },
        )
        .await
        .expect("requête après annulation en vol doit réussir sans désynchronisation");
    assert_eq!(after_cancel.result["query_type"], "GetDaemonStatus");
    assert_eq!(
        daemon.state.lock().expect("lock").total_connections,
        2,
        "l'annulation en vol doit avoir fermé l'ancienne socket et ouvert une connexion fraîche"
    );

    // 2. Abonnement repris sur curseur valide : exactement 1 nouvelle socket UDS (aucune resync_conn anticipée, m-3).
    let conns_before_sub = daemon.state.lock().expect("lock").total_connections;
    let resume_cursor = EventCursor::new(stream_id, Sequence::new(5));
    let (sink, mut rx) = ChannelSink::pair();
    let (_cursor, lease) = core
        .subscribe_events_with_sink(
            "lazy-resync-session",
            GuiSubscribeInput {
                project_id: None,
                aggregate_id: None,
                batch_limit: Some(50),
            },
            Some(resume_cursor),
            sink,
        )
        .await
        .expect("abonnement repris");

    // Consommer le premier lot d'événements pour garantir que la boucle de suivi a tourné.
    let notif = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("timeout batch")
        .expect("lot Events");
    assert!(matches!(notif, GuiStreamNotification::Events { .. }));

    let conns_after_sub = daemon.state.lock().expect("lock").total_connections;
    assert_eq!(
        conns_after_sub - conns_before_sub,
        1,
        "un abonnement sain ne doit ouvrir qu'une seule socket UDS (pas de resync_conn avant ResyncRequired)"
    );
    drop(lease);
}

// T-RES-02 : une socket UDS mise en cache fermée par un redémarrage du daemon ne doit provoquer
// ni 503 évitable sur la lecture pure suivante, ni faux CommandOutcomeUnknown sur la commande
// suivante (pré-dispatch), tout en préservant strictement INV-026 en cas de coupure en vol.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_resilience_f_res_02_stale_uds_query_and_command_recover_while_midflight_stays_unknown() {
    let stream_id = StreamId::from_u128(0x2740);
    let daemon = CoreFixtureDaemon::start(stream_id);
    let core = PresentationCore::new(
        Some(daemon.client_config(Duration::from_secs(3))),
        CommandCorrelationQueue::in_memory(),
        StreamLimits::default(),
    );

    // 1. Chauffer la connexion UDS puis fermer côté daemon (simule un redémarrage unleashd).
    daemon.state.lock().expect("lock").close_after_next_query = true;
    let first = core
        .execute_query(
            OperationName::GetDaemonStatus,
            GuiQueryInput {
                project_id: None,
                payload: Map::new(),
            },
        )
        .await
        .expect("lecture initiale");
    assert_eq!(first.result["query_type"], "GetDaemonStatus");
    // Laisser le noyau livrer le FIN/EOF sur la socket en cache.
    tokio::time::sleep(Duration::from_millis(30)).await;

    // 2. La lecture pure suivante doit se reconnecter de manière transparente sans erreur 503.
    daemon.state.lock().expect("lock").close_after_next_query = true;
    let recovered_query = core
        .execute_query(
            OperationName::GetHealth,
            GuiQueryInput {
                project_id: None,
                payload: Map::new(),
            },
        )
        .await
        .expect(
            "F-RES-02 : lecture pure sur socket fermée doit se reconnecter de manière transparente",
        );
    assert_eq!(recovered_query.result["query_type"], "GetHealth");
    tokio::time::sleep(Duration::from_millis(30)).await;

    // 3. Une commande mutante après fermeture côté daemon (avant tout envoi) doit détecter l'EOF
    //    avant l'enveloppe, se reconnecter et réussir sans faux CommandOutcomeUnknown.
    let cmd_after_restart = CommandId::from_u128(0xF040_0001);
    let (receipt, _) = core
        .submit_command(
            OperationName::CreateProject,
            GuiCommandInput {
                command_id: cmd_after_restart,
                project_id: Some(ProjectId::from_u128(0xF040_0001)),
                aggregate_id: Uuid::from_u128(0xF040_0001),
                expected_revision: 0,
                payload: Map::from_iter([(String::from("name"), json!("recovered-project"))]),
            },
        )
        .await
        .expect("F-RES-02 : commande pré-dispatch sur socket déjà fermée doit se reconnecter proprement");
    assert_eq!(receipt.command_id, cmd_after_restart);
    assert_eq!(receipt.state, ReceiptState::Accepted);

    // 4. Une vraie coupure EN VOL (après réception de la commande par le daemon) DOIT toujours
    //    remonter PresentationError::CommandOutcomeUnknown (INV-026 intact).
    daemon
        .state
        .lock()
        .expect("lock")
        .drop_next_command_without_reply = true;
    let midflight_cmd = CommandId::from_u128(0xF040_0002);
    let err = core
        .submit_command(
            OperationName::CreateProject,
            GuiCommandInput {
                command_id: midflight_cmd,
                project_id: Some(ProjectId::from_u128(0xF040_0002)),
                aggregate_id: Uuid::from_u128(0xF040_0002),
                expected_revision: 0,
                payload: Map::from_iter([(String::from("name"), json!("midflight-drop"))]),
            },
        )
        .await
        .expect_err("INV-026 : coupure en vol après dispatch doit rester CommandOutcomeUnknown");
    assert!(
        matches!(
            err,
            PresentationError::CommandOutcomeUnknown { command_id, .. }
                if command_id == midflight_cmd
        ),
        "attendu CommandOutcomeUnknown pour {midflight_cmd}, obtenu {err:?}"
    );
}

// SPDX-License-Identifier: Apache-2.0
//! Tests de qualification Piste D (`unleash-gui`) :
//! - `NATIVE-GUI-002` / `A04-001` : timeout / perte IPC après soumission d'une commande =>
//!   `OutcomeUnknown` + `AfterReconciliation` + réinitialisation socket sans `CorrelationMismatch`.
//! - `A04-201` : plusieurs abonnements `SubscribeEvents` simultanés sans éviction silencieuse.
//! - `A04-110` & `A04-204` : `zoomHotkeysEnabled`, CSP `form-action 'none'` & `style-src` SHA-256.
//! - `UX-CSV-001` : upload inline CSV traduit en `ClientUploadSegment` + `client_upload`.
//! - `UPD-001` : drapeau `--version` / `-V` du binaire `unleash-gui`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use serde_json::{Map, Value, json};
use tauri::Manager as _;
use tauri::ipc::{Channel, InvokeBody, InvokeResponseBody};
use tauri::webview::InvokeRequest;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use unleash_client::ClientConfig;
use unleash_domain::{
    AuthorityGeneration, CommandId, DaemonEpoch, DaemonInstanceId, OperationId, ReceiptId,
    Revision, SecretRef, Sequence, Sha256Digest, StreamId,
};
use unleash_gui::{
    GuiAppState, GuiCommandInput, GuiErrorPayload, GuiQueryInput, GuiSubscribeInput,
    NativeSecretImportOutcome, NativeSecretImportSpec, NativeSecretImportState,
    PlatformSecretPromptReader, complete_native_secret_import, configure_builder,
};
use unleash_platform::keyring::{ExposeSecret as _, KeyringPort, LocalSecureKeyring};
use unleash_platform::{ScriptedSecretPrompt, bind_private_unix_listener, verify_same_uid_peer};
use unleash_protocol::{
    ClientKind, ClientUploadSegment, CommandEnvelope, CommandReceipt, ErrorCode, EventCausation,
    EventCursor, EventEnvelope, HelloRequest, HelloResponse, MAX_FRAME_BYTES, OperationName,
    ProtocolVersion, QueryEnvelope, QueryResponse, ReceiptState, RetryClass, Sensitivity,
    SubscribeEventsFrame, SubscribeEventsRequest, from_json_str_strict,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

#[derive(Default)]
struct TrackDFixtureState {
    stall_next_command_ms: u64,
    command_count: u64,
    received_upload_segments: Vec<ClientUploadSegment>,
    received_commands: Vec<CommandEnvelope>,
    stream_connections: u64,
}

struct TrackDFixtureDaemon {
    socket_path: PathBuf,
    state: Arc<Mutex<TrackDFixtureState>>,
    accept_task: JoinHandle<()>,
    _sandbox: tempfile::TempDir,
}

impl TrackDFixtureDaemon {
    fn start(stall_next_command_ms: u64) -> Self {
        let sandbox = local_test_dir("gui-track-d").expect("répertoire temporaire local");
        let rdv = sandbox.path().join("rdv");
        unleash_platform::ensure_private_rendezvous_dir(&rdv).expect("rendez-vous privé");
        let socket_path = rdv.join("daemon.sock");
        let std_listener = bind_private_unix_listener(&socket_path).expect("socket Unix privé");
        std_listener.set_nonblocking(true).expect("nonblocking");
        let listener = UnixListener::from_std(std_listener).expect("UnixListener Tokio");

        let state = Arc::new(Mutex::new(TrackDFixtureState {
            stall_next_command_ms,
            ..TrackDFixtureState::default()
        }));
        let state_bg = Arc::clone(&state);
        let accept_task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let st = Arc::clone(&state_bg);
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

    fn gui_config(&self, request_timeout: Duration) -> ClientConfig {
        ClientConfig::new(self.socket_path.clone(), ClientKind::Gui, "0.1.0")
            .with_timeouts(Duration::from_secs(2), request_timeout)
    }
}

impl Drop for TrackDFixtureDaemon {
    fn drop(&mut self) {
        self.accept_task.abort();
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
    Ok(Some(String::from_utf8(body).expect("UTF-8 valide")))
}

async fn write_json<T: serde::Serialize>(stream: &mut UnixStream, val: &T) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(val).expect("sérialisation JSON");
    let len = u32::try_from(bytes.len()).expect("longueur trame <= u32::MAX");
    stream.write_all(&len.to_be_bytes()).await?;
    stream.write_all(&bytes).await?;
    stream.flush().await
}

async fn handle_conn(
    mut stream: UnixStream,
    state: Arc<Mutex<TrackDFixtureState>>,
) -> std::io::Result<()> {
    verify_same_uid_peer(&stream)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e))?;
    let peer_actor_ref = format!("uid:{}", unleash_platform::effective_uid());

    let Some(hello_raw) = read_frame(&mut stream).await? else {
        return Ok(());
    };
    let _hello: HelloRequest = from_json_str_strict(&hello_raw)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;

    let stream_id = StreamId::from_u128(0x0D01_0000_0000_0000_0000_0000_0000_0001);
    let authority_generation =
        AuthorityGeneration::from_u128(0x2D00_0000_0000_0000_0000_0000_0000_0001);
    let hello_resp = HelloResponse {
        protocol_version: ProtocolVersion,
        authority_generation,
        daemon_epoch: DaemonEpoch::new(1),
        daemon_instance_id: DaemonInstanceId::from_u128(0xD000_0042),
        stream_id,
        max_frame_bytes: u32::try_from(MAX_FRAME_BYTES).expect("u32"),
        suggested_segment_bytes: 32 * 1024,
        idempotency_retention_seconds: 604_800,
        capabilities: vec![String::from("core_v2"), String::from("events")],
    };
    write_json(&mut stream, &hello_resp).await?;

    while let Some(raw) = read_frame(&mut stream).await? {
        if let Ok(query) = from_json_str_strict::<QueryEnvelope>(&raw) {
            let resp = if query.query_type == "GetStateSnapshot" {
                QueryResponse {
                    request_id: query.request_id,
                    watermark: Some(EventCursor::new(stream_id, Sequence::new(1))),
                    result: json!({
                        "snapshot_ready": true,
                        "agents": 1,
                    }),
                }
            } else {
                QueryResponse {
                    request_id: query.request_id,
                    watermark: Some(EventCursor::new(stream_id, Sequence::new(1))),
                    result: json!({
                        "mode": "ready",
                        "authority_generation": authority_generation,
                    }),
                }
            };
            write_json(&mut stream, &resp).await?;
        } else if let Ok(sub_req) = from_json_str_strict::<SubscribeEventsRequest>(&raw) {
            let stream_num = {
                let mut st = state.lock().expect("lock state");
                st.stream_connections += 1;
                st.stream_connections
            };
            let start_seq = sub_req.after_sequence.as_u64().saturating_add(1);
            let ev = EventEnvelope {
                event_id: Uuid::from_u128(0xED00_0000 + u128::from(stream_num)),
                stream_id,
                sequence: Sequence::new(start_seq),
                event_type: format!("StreamPing{stream_num}"),
                schema_version: 1,
                occurred_at: Utc::now(),
                recorded_at: Utc::now(),
                project_id: sub_req.project_id,
                aggregate_id: Uuid::from_u128(1),
                aggregate_revision: Revision::new(start_seq),
                actor_ref: peer_actor_ref.clone(),
                correlation_id: Uuid::from_u128(0xCD00_0000 + u128::from(stream_num)),
                causation: EventCausation::from_command_receipt(ReceiptId::from_u128(1)),
                command_id: None,
                payload_hash: Sha256Digest::from_bytes(b"ping"),
                payload: Map::new(),
                sensitivity: Sensitivity::Public,
            };
            let frame1 = SubscribeEventsFrame::Events {
                events: vec![ev],
                cursor: EventCursor::new(stream_id, Sequence::new(start_seq)),
            };
            write_json(&mut stream, &frame1).await?;
            // Attend un second événement envoyé plus tard après le démarrage d'un autre abonnement
            tokio::time::sleep(Duration::from_millis(120)).await;
            let ev2 = EventEnvelope {
                event_id: Uuid::from_u128(0xED00_1000 + u128::from(stream_num)),
                stream_id,
                sequence: Sequence::new(start_seq + 1),
                event_type: format!("StreamAfterSecond{stream_num}"),
                schema_version: 1,
                occurred_at: Utc::now(),
                recorded_at: Utc::now(),
                project_id: sub_req.project_id,
                aggregate_id: Uuid::from_u128(1),
                aggregate_revision: Revision::new(start_seq + 1),
                actor_ref: peer_actor_ref.clone(),
                correlation_id: Uuid::from_u128(0xCD00_1000 + u128::from(stream_num)),
                causation: EventCausation::from_command_receipt(ReceiptId::from_u128(2)),
                command_id: None,
                payload_hash: Sha256Digest::from_bytes(b"ping2"),
                payload: Map::new(),
                sensitivity: Sensitivity::Public,
            };
            let frame2 = SubscribeEventsFrame::Events {
                events: vec![ev2],
                cursor: EventCursor::new(stream_id, Sequence::new(start_seq + 1)),
            };
            let _ = write_json(&mut stream, &frame2).await;
            let _ = read_frame(&mut stream).await;
            break;
        } else if let Ok(seg) = from_json_str_strict::<ClientUploadSegment>(&raw) {
            state
                .lock()
                .expect("lock state")
                .received_upload_segments
                .push(seg);
        } else if let Ok(cmd) = from_json_str_strict::<CommandEnvelope>(&raw) {
            let (stall_ms, count) = {
                let mut st = state.lock().expect("lock state");
                st.received_commands.push(cmd.clone());
                st.command_count += 1;
                let stall = st.stall_next_command_ms;
                st.stall_next_command_ms = 0;
                (stall, st.command_count)
            };
            if stall_ms > 0 {
                // Simule un daemon gelé qui répond tardivement après le timeout client
                tokio::time::sleep(Duration::from_millis(stall_ms)).await;
            }
            let receipt = CommandReceipt {
                receipt_id: ReceiptId::from_u128(0x9D00_0000 + u128::from(count)),
                command_id: cmd.command_id,
                accepted_at: Utc::now(),
                aggregate_id: cmd.aggregate_id,
                new_revision: cmd.expected_revision.next(),
                operation_id: Some(OperationId::from_u128(0x8D00_0001)),
                state: ReceiptState::Accepted,
                event_cursor: EventCursor::new(stream_id, Sequence::new(count)),
                result_ref: Some(format!("ok:{count}")),
            };
            let _ = write_json(&mut stream, &receipt).await;
        } else {
            break;
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_native_gui_002_timeout_returns_outcome_unknown_and_resets_connection() {
    let daemon = TrackDFixtureDaemon::start(500);
    let gui_state = GuiAppState::new(Some(daemon.gui_config(Duration::from_millis(120))));

    let cmd_id = CommandId::from_u128(0xD002_0000_0000_4000_8000_0000_0000_0001);
    let mut payload = Map::new();
    payload.insert(String::from("name"), json!("Projet gelé"));

    let err = gui_state
        .submit_command(
            OperationName::CreateProject,
            GuiCommandInput {
                project_id: None,
                aggregate_id: Uuid::from_u128(0xD002_0000_0000_4000_8000_0000_0000_0002),
                expected_revision: 0,
                command_id: cmd_id,
                payload,
            },
        )
        .await
        .expect_err("le dépassement de délai après dispatch doit retourner une erreur");

    let wire_err = GuiErrorPayload::from(&err);
    assert_eq!(
        wire_err.code,
        ErrorCode::OutcomeUnknown,
        "NATIVE-GUI-002 / A04-001: un timeout post-dispatch doit être OutcomeUnknown, reçu {wire_err:?}"
    );
    assert_eq!(
        wire_err.retry_class,
        RetryClass::AfterReconciliation,
        "A04-001: la stratégie de reprise doit être AfterReconciliation"
    );
    assert!(
        wire_err.message.contains(&cmd_id.to_string()),
        "Le message doit mentionner command_id pour permettre la réconciliation : {}",
        wire_err.message
    );

    // Attendre que la réponse tardive du daemon sur l'ancienne socket ait été émise
    tokio::time::sleep(Duration::from_millis(450)).await;

    // La requête suivante doit fermer l'ancien socket corrompu et aboutir sans CorrelationMismatch
    let resp = gui_state
        .execute_query(
            OperationName::GetDaemonStatus,
            GuiQueryInput {
                project_id: None,
                payload: Map::new(),
            },
        )
        .await
        .expect("A04-001: la connexion doit avoir été réinitialisée après timeout sans CorrelationMismatch");
    assert_eq!(resp.result["mode"], "ready");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_a04_201_concurrent_subscribe_events_both_receive_continuous_batches() {
    let daemon = TrackDFixtureDaemon::start(0);
    let gui_state = GuiAppState::new(Some(daemon.gui_config(Duration::from_secs(2))));

    let (tx1, mut rx1) = mpsc::unbounded_channel::<Value>();
    let ch1: Channel<unleash_gui::GuiStreamNotification> = Channel::new(move |body| {
        if let InvokeResponseBody::Json(raw) = body {
            let _ = tx1.send(serde_json::from_str(&raw).expect("JSON valide"));
        }
        Ok(())
    });

    let _ = gui_state
        .subscribe_events(
            GuiSubscribeInput {
                project_id: None,
                aggregate_id: None,
                batch_limit: Some(50),
            },
            ch1,
        )
        .await
        .expect("premier abonnement");

    let snap1 = tokio::time::timeout(Duration::from_secs(2), rx1.recv())
        .await
        .expect("timeout snap1")
        .expect("snap1");
    assert_eq!(snap1["kind"], "snapshot_loaded");

    let (tx2, mut rx2) = mpsc::unbounded_channel::<Value>();
    let ch2: Channel<unleash_gui::GuiStreamNotification> = Channel::new(move |body| {
        if let InvokeResponseBody::Json(raw) = body {
            let _ = tx2.send(serde_json::from_str(&raw).expect("JSON valide"));
        }
        Ok(())
    });

    let _ = gui_state
        .subscribe_events(
            GuiSubscribeInput {
                project_id: None,
                aggregate_id: None,
                batch_limit: Some(50),
            },
            ch2,
        )
        .await
        .expect("second abonnement");

    let snap2 = tokio::time::timeout(Duration::from_secs(2), rx2.recv())
        .await
        .expect("timeout snap2")
        .expect("snap2");
    assert_eq!(snap2["kind"], "snapshot_loaded");

    // Le premier flux ne doit pas avoir été évincé silencieusement : il doit recevoir son second lot
    let mut got_second_batch_on_first = false;
    for _ in 0..4 {
        if let Ok(Some(msg)) = tokio::time::timeout(Duration::from_millis(600), rx1.recv()).await {
            assert_ne!(
                msg["kind"], "disconnected",
                "A04-201: le premier abonnement ne doit pas être coupé silencieusement"
            );
            if msg["kind"] == "events"
                && msg["events"].as_array().is_some_and(|arr| {
                    arr.iter().any(|e| {
                        e["event_type"]
                            .as_str()
                            .is_some_and(|t| t.starts_with("StreamAfterSecond"))
                    })
                })
            {
                got_second_batch_on_first = true;
                break;
            }
        }
    }
    assert!(
        got_second_batch_on_first,
        "A04-201: le premier abonnement doit continuer à recevoir des lots après l'ouverture du second"
    );
}

#[test]
fn t_a04_110_a04_204_tauri_conf_zoom_and_csp_hardened() {
    let app = configure_builder(tauri::test::mock_builder(), GuiAppState::new(None))
        .build(tauri::generate_context!())
        .expect("context Tauri");

    let main_win_cfg = app
        .config()
        .app
        .windows
        .iter()
        .find(|w| w.label == "main")
        .expect("fenêtre main configurée");
    assert!(
        main_win_cfg.zoom_hotkeys_enabled,
        "A04-110: zoomHotkeysEnabled doit être true pour le zoom clavier WCAG 1.4.4"
    );

    let csp_str = app
        .config()
        .app
        .security
        .csp
        .as_ref()
        .expect("CSP configurée")
        .to_string();
    assert!(
        csp_str.contains("form-action 'none'"),
        "A04-204: la CSP doit contenir form-action 'none', reçu: {csp_str}"
    );
    assert!(
        csp_str.contains("sha256-38RhXrc7EdReTKsOm23ZPOCUgniTUUcjky8QOOrQx6o="),
        "A04-102: la CSP doit autoriser le hash statique exact du style React Aria: {csp_str}"
    );
    assert!(!csp_str.contains("unsafe-inline"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_ux_csv_001_import_automation_data_client_upload_inline_streams_segments() {
    let daemon = TrackDFixtureDaemon::start(0);
    let gui_state = GuiAppState::new(Some(daemon.gui_config(Duration::from_secs(2))));

    let csv_text = "sku,qty,unit_minor,currency\nSKU-001,5,1200,EUR\n";
    let mut payload = Map::new();
    payload.insert(
        String::from("source"),
        json!({
            "kind": "client_upload_inline",
            "csv_utf8": csv_text,
        }),
    );
    payload.insert(String::from("parser_profile"), json!("rfc4180"));

    let receipt = gui_state
        .submit_command(
            OperationName::ImportAutomationData,
            GuiCommandInput {
                project_id: Some(unleash_domain::ProjectId::from_u128(
                    0xAAAA_0001_0000_4000_8000_0000_0000_0001,
                )),
                aggregate_id: Uuid::from_u128(0xBBBB_0001_0000_4000_8000_0000_0000_0001),
                expected_revision: 0,
                command_id: CommandId::from_u128(0xCCCC_0001_0000_4000_8000_0000_0000_0001),
                payload,
            },
        )
        .await
        .expect("UX-CSV-001: client_upload_inline doit segmenter et soumettre client_upload");
    assert_eq!(receipt.state, ReceiptState::Accepted);

    let st = daemon.state.lock().expect("lock");
    assert_eq!(
        st.received_upload_segments.len(),
        1,
        "Un segment ClientUploadSegment doit avoir été émis"
    );
    assert_eq!(st.received_commands.len(), 1);
    let cmd_source = &st.received_commands[0].payload["source"];
    assert_eq!(cmd_source["kind"], "client_upload");
    assert_eq!(cmd_source["byte_length"], csv_text.len() as u64);
    assert!(
        cmd_source["sha256"]
            .as_str()
            .is_some_and(|s| s.starts_with("sha256:")),
        "Le SHA-256 canonique doit être transmis : {cmd_source}"
    );
}

#[test]
fn t_upd_001_gui_binary_supports_version_flags() {
    for flag in ["--version", "-V"] {
        let output = Command::new(env!("CARGO_BIN_EXE_unleash-gui"))
            .arg(flag)
            .output()
            .expect("exécution unleash-gui --version");
        assert!(
            output.status.success(),
            "unleash-gui {flag} doit sortir avec code 0 : stderr={}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.trim().starts_with("unleash-gui "),
            "unleash-gui {flag} doit afficher 'unleash-gui <version>', reçu: {stdout:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_native_gui_001_submit_begin_secret_import_binds_complete_native_secret_import() {
    const CANARY_PROMPT: &str = "sk-native-gui-001-prompt-secret";
    const CANARY_CONN: &str = "sk-native-gui-001-connector-secret";

    let daemon = TrackDFixtureDaemon::start(0);
    let prompt = ScriptedSecretPrompt::new();
    prompt.push_secret(CANARY_PROMPT);
    prompt.push_secret(CANARY_CONN);
    let keyring = Arc::new(LocalSecureKeyring::new());
    let keyring_port: Arc<dyn KeyringPort> = Arc::clone(&keyring) as Arc<dyn KeyringPort>;
    let reader = Arc::new(PlatformSecretPromptReader::new(prompt));

    let gui_state = GuiAppState::new(Some(daemon.gui_config(Duration::from_secs(2))))
        .with_secret_reader(Arc::clone(&reader) as Arc<_>)
        .with_secret_keyring(Arc::clone(&keyring_port));

    // 1. Cas native_os_prompt sans target_id -> secret_ref_id lié == aggregate_id (import_session_id)
    let session_prompt = Uuid::from_u128(0xEEEE_0001_0000_4000_8000_0000_0000_0001);
    let mut prompt_payload = Map::new();
    prompt_payload.insert(String::from("namespace"), json!("providers.openai"));
    prompt_payload.insert(String::from("purpose"), json!("api_key"));
    prompt_payload.insert(String::from("target_kind"), json!("native_os_prompt"));

    let rcpt1 = gui_state
        .submit_command(
            OperationName::BeginSecretImport,
            GuiCommandInput {
                project_id: None,
                aggregate_id: session_prompt,
                expected_revision: 0,
                command_id: CommandId::from_u128(0xEEEE_1001_0000_4000_8000_0000_0000_0001),
                payload: prompt_payload,
            },
        )
        .await
        .expect("BeginSecretImport native_os_prompt doit réussir");
    assert_eq!(rcpt1.state, ReceiptState::Accepted);

    // 2. Cas connector avec target_id explicite -> secret_ref_id lié == target_id
    let session_conn = Uuid::from_u128(0xEEEE_0002_0000_4000_8000_0000_0000_0002);
    let target_conn = Uuid::from_u128(0xEEEE_9002_0000_4000_8000_0000_0000_0002);
    let mut conn_payload = Map::new();
    conn_payload.insert(String::from("namespace"), json!("connectors"));
    conn_payload.insert(String::from("purpose"), json!("connector_auth"));
    conn_payload.insert(String::from("secret_kind"), json!("bearer_token"));
    conn_payload.insert(String::from("target_kind"), json!("connector"));
    conn_payload.insert(String::from("target_id"), json!(target_conn.to_string()));

    let rcpt2 = gui_state
        .submit_command(
            OperationName::BeginSecretImport,
            GuiCommandInput {
                project_id: None,
                aggregate_id: session_conn,
                expected_revision: 0,
                command_id: CommandId::from_u128(0xEEEE_1002_0000_4000_8000_0000_0000_0002),
                payload: conn_payload,
            },
        )
        .await
        .expect("BeginSecretImport connector doit réussir");
    assert_eq!(rcpt2.state, ReceiptState::Accepted);

    let app = configure_builder(tauri::test::mock_builder(), gui_state)
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .expect("app Tauri mock");
    let main_win = app.get_webview_window("main").unwrap_or_else(|| {
        tauri::WebviewWindowBuilder::new(&app, "main", tauri::WebviewUrl::default())
            .build()
            .expect("fenêtre main")
    });

    let invoke = |body: Value| InvokeRequest {
        cmd: String::from("gui_complete_native_secret_import"),
        callback: tauri::ipc::CallbackFn(1),
        error: tauri::ipc::CallbackFn(2),
        url: "tauri://localhost".parse().expect("url valide"),
        body: InvokeBody::Json(body),
        headers: tauri::http::HeaderMap::new(),
        invoke_key: tauri::test::INVOKE_KEY.to_owned(),
    };

    // Un secret_ref_id divergent est rejeté fail-closed
    let diverged = tauri::test::get_ipc_response(
        &main_win,
        invoke(json!({
            "input": {
                "import_session_id": session_prompt.to_string(),
                "secret_ref_id": Uuid::from_u128(0xDEAD_BEEF).to_string(),
                "prompt_label": "providers.openai (api_key)",
                "purpose": "api_key",
                "max_bytes": null
            }
        })),
    )
    .expect_err("un second UUID distinct de session_prompt doit être rejeté");
    assert!(!diverged.to_string().contains(CANARY_PROMPT));

    // L'identifiant exact lié par submit_command(BeginSecretImport) aboutit pour native_os_prompt
    let resp1 = tauri::test::get_ipc_response(
        &main_win,
        invoke(json!({
            "input": {
                "import_session_id": session_prompt.to_string(),
                "secret_ref_id": session_prompt.to_string(),
                "prompt_label": "providers.openai (api_key)",
                "purpose": "api_key",
                "max_bytes": null
            }
        })),
    )
    .expect("complete_native_secret_import lié à session_prompt doit réussir");
    let outcome1: NativeSecretImportOutcome =
        serde_json::from_value(resp1.deserialize::<Value>().expect("json"))
            .expect("outcome1 valide");
    assert_eq!(outcome1.state, NativeSecretImportState::Completed);
    assert_eq!(outcome1.byte_length_accepted, CANARY_PROMPT.len());

    // Et pour connector avec target_id explicite
    let resp2 = tauri::test::get_ipc_response(
        &main_win,
        invoke(json!({
            "input": {
                "import_session_id": session_conn.to_string(),
                "secret_ref_id": target_conn.to_string(),
                "prompt_label": "connectors (connector_auth)",
                "purpose": "connector_auth",
                "max_bytes": null
            }
        })),
    )
    .expect("complete_native_secret_import lié à target_conn doit réussir");
    let outcome2: NativeSecretImportOutcome =
        serde_json::from_value(resp2.deserialize::<Value>().expect("json"))
            .expect("outcome2 valide");
    assert_eq!(outcome2.state, NativeSecretImportState::Completed);
    assert_eq!(outcome2.byte_length_accepted, CANARY_CONN.len());

    // Vérification coffre + complete_native_secret_import direct sur spec valide
    assert_eq!(
        keyring
            .load(&SecretRef::new(session_prompt.to_string()).expect("ref1"))
            .expect("secret1")
            .expose_secret(),
        CANARY_PROMPT
    );
    assert_eq!(
        keyring
            .load(&SecretRef::new(target_conn.to_string()).expect("ref2"))
            .expect("secret2")
            .expose_secret(),
        CANARY_CONN
    );

    let direct_prompt = ScriptedSecretPrompt::new();
    direct_prompt.push_secret("direct-secret-v1");
    let direct_reader = PlatformSecretPromptReader::new(direct_prompt);
    let direct_outcome = complete_native_secret_import(
        &NativeSecretImportSpec {
            import_session_id: String::from("sis-direct-01"),
            secret_ref_id: String::from("sec-direct-01"),
            prompt_label: String::from("Clé directe"),
            purpose: String::from("api_key"),
            max_bytes: None,
        },
        &direct_reader,
        keyring_port.as_ref(),
    )
    .expect("complete_native_secret_import direct");
    assert_eq!(direct_outcome.state, NativeSecretImportState::Completed);
}

// SPDX-License-Identifier: Apache-2.0
//! Fixtures partagées d'intégration pour `unleash-web` (`ADR-27`).
//!
//! Fournit :
//! - un vrai daemon UDS `0600` (`FixtureDaemon`) parlant `unleash.ipc.v2` ;
//! - un générateur PKI éphémère (`TestPki`) via `openssl` (CA + serveur TLS `0600`) ;
//! - une capture `tracing::Subscriber` en mémoire (`TracingCapture`) pour prouver l'absence
//!   de canaris secrets dans les journaux (`INV-052`) ;
//! - des utilitaires de démarrage/arrêt propre de [`WebServer`] et d'extraction de cookies.

#![allow(
    dead_code,
    unreachable_pub,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use chrono::Utc;
use serde_json::{Map, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};
use unleash_client::ClientConfig;
use unleash_domain::{
    AuthorityGeneration, DaemonEpoch, DaemonInstanceId, OperationId, ProjectId, ReceiptId,
    Revision, Sequence, Sha256Digest, StreamId,
};
use unleash_platform::{bind_private_unix_listener, verify_same_uid_peer};
use unleash_protocol::{
    ClientKind, CommandEnvelope, CommandReceipt, EventCausation, EventCursor, EventEnvelope,
    HelloRequest, HelloResponse, MAX_FRAME_BYTES, ProtocolVersion, QueryEnvelope, QueryResponse,
    ReceiptState, Sensitivity, SubscribeEventsFrame, SubscribeEventsRequest, from_json_str_strict,
};
use unleash_testkit::local_test_dir;
use unleash_web::{WebConfig, WebServer, WebServerControl, WebServerOptions};
use uuid::Uuid;

pub struct FixtureDaemonState {
    pub active_stream: StreamId,
    pub snapshot_seq: u64,
    pub snapshot_calls: usize,
    pub snapshot_delay: Option<Duration>,
    pub received_hellos: Vec<HelloRequest>,
    pub received_queries: Vec<String>,
    pub received_commands: Vec<CommandEnvelope>,
    pub stream_connections: u64,
}

pub struct FixtureDaemon {
    pub socket_path: PathBuf,
    pub state: Arc<Mutex<FixtureDaemonState>>,
    accept_task: JoinHandle<()>,
    _sandbox: tempfile::TempDir,
}

impl Drop for FixtureDaemon {
    fn drop(&mut self) {
        self.accept_task.abort();
    }
}

impl FixtureDaemon {
    pub fn start(active_stream: StreamId) -> Self {
        let sandbox = local_test_dir("web-fixture-daemon").expect("temp dir local");
        let rdv = sandbox.path().join("rdv");
        unleash_platform::ensure_private_rendezvous_dir(&rdv).expect("rdv dir");
        let socket_path = rdv.join("daemon.sock");
        let std_listener = bind_private_unix_listener(&socket_path).expect("unix bind");
        std_listener.set_nonblocking(true).expect("nonblocking");
        let listener = UnixListener::from_std(std_listener).expect("tokio listener");

        let state = Arc::new(Mutex::new(FixtureDaemonState {
            active_stream,
            snapshot_seq: 1,
            snapshot_calls: 0,
            snapshot_delay: None,
            received_hellos: Vec::new(),
            received_queries: Vec::new(),
            received_commands: Vec::new(),
            stream_connections: 0,
        }));
        let bg = Arc::clone(&state);
        let accept_task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let st = Arc::clone(&bg);
                tokio::spawn(async move {
                    let _ = handle_daemon_conn(stream, st).await;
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

    pub fn client_config(&self) -> ClientConfig {
        ClientConfig::new(self.socket_path.clone(), ClientKind::Gui, "1.0.0")
            .with_timeouts(Duration::from_secs(3), Duration::from_secs(3))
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
        payload_hash: Sha256Digest::from_bytes(b"web-test"),
        payload: Map::new(),
        sensitivity: Sensitivity::Public,
    }
}

async fn handle_daemon_conn(
    mut stream: UnixStream,
    state: Arc<Mutex<FixtureDaemonState>>,
) -> std::io::Result<()> {
    verify_same_uid_peer(&stream)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e))?;
    let peer_actor_ref = format!("uid:{}", unleash_platform::effective_uid());
    let Some(hello_raw) = read_frame(&mut stream).await? else {
        return Ok(());
    };
    let hello: HelloRequest = from_json_str_strict(&hello_raw)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;

    let active_stream = {
        let mut st = state.lock().expect("lock");
        st.received_hellos.push(hello);
        st.active_stream
    };
    let authority_generation = AuthorityGeneration::from_u128(0x2700_0002);
    let hello_resp = HelloResponse {
        protocol_version: ProtocolVersion,
        authority_generation,
        daemon_epoch: DaemonEpoch::new(1),
        daemon_instance_id: DaemonInstanceId::from_u128(0xD027_0002),
        stream_id: active_stream,
        max_frame_bytes: u32::try_from(MAX_FRAME_BYTES).expect("u32"),
        suggested_segment_bytes: 32 * 1024,
        idempotency_retention_seconds: 604_800,
        capabilities: vec![String::from("core_v2"), String::from("events")],
    };
    write_json(&mut stream, &hello_resp).await?;

    while let Some(raw) = read_frame(&mut stream).await? {
        if let Ok(query) = from_json_str_strict::<QueryEnvelope>(&raw) {
            let (cur_stream, snap_seq, snap_delay) = {
                let mut st = state.lock().expect("lock");
                st.received_queries.push(query.query_type.clone());
                let delay = if query.query_type == "GetStateSnapshot" {
                    st.snapshot_calls += 1;
                    st.snapshot_delay
                } else {
                    None
                };
                (st.active_stream, st.snapshot_seq, delay)
            };
            if let Some(delay) = snap_delay {
                tokio::time::sleep(delay).await;
            }
            let result_val = if query.query_type == "ListProjects" {
                let st = state.lock().expect("lock");
                let created: Vec<serde_json::Value> = st
                    .received_commands
                    .iter()
                    .filter(|c| c.command_type == "CreateProject")
                    .map(|c| {
                        let pid = c.project_id.map_or(c.aggregate_id, |p| p.as_uuid());
                        let name = c
                            .payload
                            .get("name")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("project");
                        let settings_json = c
                            .payload
                            .get("workspace_slug")
                            .and_then(serde_json::Value::as_str)
                            .map_or_else(|| json!({}), |ws| json!({ "workspace_slug": ws }));
                        json!({
                            "project_id": pid.to_string(),
                            "name": name,
                            "settings_json": settings_json,
                        })
                    })
                    .collect();
                json!({
                    "query_type": query.query_type,
                    "mode": "ready",
                    "snapshot_seq": snap_seq,
                    "items": created,
                    "projects": created,
                })
            } else if query.query_type == "ListMissions" {
                let st = state.lock().expect("lock");
                let missions: Vec<serde_json::Value> = st
                    .received_commands
                    .iter()
                    .filter(|c| c.command_type == "CreateProject")
                    .map(|c| {
                        let pid = c.project_id.map_or(c.aggregate_id, |p| p.as_uuid());
                        json!({
                            "mission_id": Uuid::new_v4().to_string(),
                            "project_id": pid.to_string(),
                            "title": "Mission Projet",
                        })
                    })
                    .collect();
                json!({
                    "query_type": query.query_type,
                    "mode": "ready",
                    "snapshot_seq": snap_seq,
                    "missions": missions,
                    "items": missions,
                })
            } else if query.query_type == "ListWorkflows" {
                // Real DTO WorkflowListItem has NO `project_id` field per item (RBH-002 regression fixture).
                json!({
                    "query_type": query.query_type,
                    "items": [
                        {
                            "workflow_version_id": Uuid::new_v4().to_string(),
                            "workflow_id": "wf.scoped.demo",
                            "version": 1,
                            "visibility": "published"
                        }
                    ],
                    "next_cursor": null
                })
            } else if query.query_type == "ListReports" {
                // Real DTO ReportSummaryItem has NO `project_id` field per item (RBH-002 regression fixture).
                json!({
                    "query_type": query.query_type,
                    "items": [
                        {
                            "report_id": "rep-scoped-01",
                            "title": "Rapport Scoped",
                            "scope": "project",
                            "status": "ready"
                        }
                    ],
                    "next_cursor": null
                })
            } else if query.query_type == "GetOverview" {
                json!({
                    "query_type": query.query_type,
                    "mode": "ready",
                    "effective_isolation_mode": "standard",
                    "projects_count": 99,
                    "active_goals_count": 7,
                    "active_missions_count": 5,
                    "active_runs_count": 3,
                    "active_slots": 0,
                    "configured_limit": 5,
                    "hard_max_limit": 50,
                    "tasks": [
                        { "task_id": "t-1", "title": "Tâche du projet", "status": "open" }
                    ],
                    "alerts": [
                        { "alert_id": "a-1", "severity": "info", "message": "Alerte du projet" }
                    ],
                    "guided_setup_drafts": []
                })
            } else if query.query_type == "GetActivitySnapshot" {
                let st = state.lock().expect("lock");
                let recent_events: Vec<serde_json::Value> = st
                    .received_commands
                    .iter()
                    .filter(|c| c.command_type == "CreateProject")
                    .map(|c| {
                        let pid = c.project_id.map_or(c.aggregate_id, |p| p.as_uuid());
                        json!({
                            "event_type": "ProjectCreated",
                            "project_id": pid.to_string(),
                            "sequence": 1
                        })
                    })
                    .collect();
                json!({
                    "query_type": query.query_type,
                    "stream_id": cur_stream.to_string(),
                    "sequence": snap_seq,
                    "active_runs": 4,
                    "active_terminals": 2,
                    "unknown_outcome_actions": 1,
                    "recent_events": recent_events
                })
            } else if query.query_type == "GetConversation" {
                let target_pid = query
                    .payload
                    .get("target_project_id")
                    .and_then(serde_json::Value::as_str);
                json!({
                    "query_type": query.query_type,
                    "conversation": {
                        "conversation_id": "conv-01",
                        "project_id": target_pid,
                        "subject_kind": "project",
                        "subject_id": target_pid.unwrap_or("none"),
                        "title": "Fil confidentiel"
                    },
                    "messages": [{ "message_id": "m-1", "body": "confidentiel" }],
                    "assistant_turns": []
                })
            } else if query.query_type == "GetWorkflowVersion" {
                let target_pid = query
                    .payload
                    .get("target_project_id")
                    .and_then(serde_json::Value::as_str);
                json!({
                    "query_type": query.query_type,
                    "workflow_version_id": "wv-01",
                    "workflow_id": "wf.secret",
                    "version": 1,
                    "publication_project_id": target_pid
                })
            } else if query.query_type == "ListVersionUsages" {
                let st = state.lock().expect("lock");
                let items: Vec<serde_json::Value> = st
                    .received_commands
                    .iter()
                    .filter(|c| c.command_type == "CreateProject")
                    .map(|c| {
                        let pid = c.project_id.map_or(c.aggregate_id, |p| p.as_uuid());
                        json!({
                            "project_id": pid.to_string(),
                            "run_id": Uuid::new_v4().to_string(),
                            "version_id": "ver-01"
                        })
                    })
                    .collect();
                json!({
                    "query_type": query.query_type,
                    "items": items
                })
            } else if query.query_type == "GetSecretReferenceStatus" {
                let st = state.lock().expect("lock");
                let mut items = vec![json!({
                    "secret_ref_id": "sec-user-global",
                    "namespace": "providers",
                    "scope_kind": "user",
                    "scope_id": "default",
                    "status": "configured"
                })];
                for c in st
                    .received_commands
                    .iter()
                    .filter(|c| c.command_type == "CreateProject")
                {
                    let pid = c.project_id.map_or(c.aggregate_id, |p| p.as_uuid());
                    items.push(json!({
                        "secret_ref_id": format!("sec-{pid}"),
                        "namespace": "providers",
                        "scope_kind": "project",
                        "scope_id": pid.to_string(),
                        "status": "configured"
                    }));
                }
                json!({
                    "query_type": query.query_type,
                    "items": items
                })
            } else if query.query_type == "SearchRoles" {
                let st = state.lock().expect("lock");
                let mut items = vec![
                    json!({
                        "id": "role.builtin.reader",
                        "version": 1,
                        "namespace": "global",
                        "status": "published",
                        "revision": 1
                    }),
                    json!({
                        "id": "role.repo.foreign",
                        "version": 1,
                        "namespace": "/srv/foreign-repo",
                        "status": "published",
                        "revision": 1
                    }),
                ];
                for c in st
                    .received_commands
                    .iter()
                    .filter(|c| c.command_type == "CreateProject")
                {
                    let pid = c.project_id.map_or(c.aggregate_id, |p| p.as_uuid());
                    items.push(json!({
                        "id": format!("role.proj.{pid}"),
                        "version": 1,
                        "namespace": pid.to_string(),
                        "status": "published",
                        "revision": 1
                    }));
                }
                json!({
                    "query_type": query.query_type,
                    "items": items
                })
            } else if query.query_type == "GetRoleDraft" {
                let target_pid = query
                    .payload
                    .get("target_project_id")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("global");
                let scope_kind = if target_pid == "global" {
                    "global"
                } else {
                    "project"
                };
                json!({
                    "query_type": query.query_type,
                    "draft_id": "draft-role-01",
                    "entry_kind": "role",
                    "scope_kind": scope_kind,
                    "namespace": target_pid,
                    "entry_id": "role.secret",
                    "revision": 1
                })
            } else if query.query_type == "GetRun" {
                let st = state.lock().expect("lock");
                let target_pid = query
                    .payload
                    .get("target_project_id")
                    .and_then(serde_json::Value::as_str)
                    .map(ToOwned::to_owned)
                    .or_else(|| {
                        st.received_commands
                            .iter()
                            .find(|c| c.command_type == "CreateProject")
                            .map(|c| {
                                c.project_id
                                    .map_or(c.aggregate_id, |p| p.as_uuid())
                                    .to_string()
                            })
                    });
                json!({
                    "query_type": query.query_type,
                    "run_id": Uuid::new_v4().to_string(),
                    "project_id": target_pid,
                })
            } else {
                json!({
                    "query_type": query.query_type,
                    "mode": "ready",
                    "snapshot_seq": snap_seq,
                })
            };
            let resp = QueryResponse {
                request_id: query.request_id,
                watermark: Some(EventCursor::new(cur_stream, Sequence::new(snap_seq))),
                result: result_val,
            };
            write_json(&mut stream, &resp).await?;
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
            let first_seq = base + 1;
            let frame1 = SubscribeEventsFrame::Events {
                events: vec![make_event(
                    cur_stream,
                    first_seq,
                    0xE100_0000 + u128::from(conn_num) * 1000 + u128::from(first_seq),
                    format!("EventSeq{first_seq}"),
                    sub_req.project_id,
                    &peer_actor_ref,
                )],
                cursor: EventCursor::new(cur_stream, Sequence::new(first_seq)),
            };
            write_json(&mut stream, &frame1).await?;

            // Attendre des événements ou maintenir le flux ouvert jusqu'à déconnexion client
            let mut next_seq = first_seq + 1;
            for tick in 1..=3u64 {
                tokio::time::sleep(Duration::from_millis(80)).await;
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
            // Maintenir la connexion ouverte (le client recevra les heartbeats `: keepalive`)
            let _ = read_frame(&mut stream).await;
            break;
        } else if let Ok(cmd) = from_json_str_strict::<CommandEnvelope>(&raw) {
            let (count, cur_stream) = {
                let mut st = state.lock().expect("lock");
                st.received_commands.push(cmd.clone());
                let count = u64::try_from(st.received_commands.len()).expect("u64");
                (count, st.active_stream)
            };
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
            write_json(&mut stream, &receipt).await?;
        } else {
            break;
        }
    }
    Ok(())
}

pub struct RunningWebServer {
    pub addr: SocketAddr,
    pub control: WebServerControl,
    pub initial_otp: Option<String>,
    /// OPUS-024 : jeton de lancement du mode `none` loopback.
    pub launch_token: Option<String>,
    shutdown_tx: Option<oneshot::Sender<()>>,
    join_handle: Option<JoinHandle<()>>,
}

impl RunningWebServer {
    pub async fn start(
        config: WebConfig,
        client_config: ClientConfig,
        options: WebServerOptions,
    ) -> Self {
        let server = WebServer::bind(config, client_config, options)
            .await
            .expect("WebServer::bind");
        let addr = server.local_addr();
        let control = server.control();
        let initial_otp = server
            .initial_one_time_code()
            .map(|c| c.as_str().to_owned());
        let launch_token = server.initial_launch_token().map(|t| t.as_str().to_owned());
        let (tx, rx) = oneshot::channel::<()>();
        let join_handle = tokio::spawn(async move {
            let _ = server
                .serve_until(async {
                    let _ = rx.await;
                })
                .await;
        });
        Self {
            addr,
            control,
            initial_otp,
            launch_token,
            shutdown_tx: Some(tx),
            join_handle: Some(join_handle),
        }
    }

    /// Client HTTP en clair qui présente le jeton de lancement `none` (`OPUS-024`) s'il existe.
    pub fn http_client(&self) -> reqwest::Client {
        let mut headers = reqwest::header::HeaderMap::new();
        if let Some(ref token) = self.launch_token {
            headers.insert(
                reqwest::header::AUTHORIZATION,
                format!("Bearer {token}")
                    .parse()
                    .expect("en-tête Authorization"),
            );
        }
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .default_headers(headers)
            .build()
            .expect("reqwest http client")
    }

    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.await;
        }
    }
}

impl Drop for RunningWebServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.join_handle.take() {
            handle.abort();
        }
    }
}

pub struct TestPki {
    pub _dir: tempfile::TempDir,
    pub ca_cert_path: PathBuf,
    pub ca_cert_pem: Vec<u8>,
    pub server_cert_path: PathBuf,
    pub server_key_path: PathBuf,
    pub server_cert_pem: Vec<u8>,
    pub server_key_pem: Vec<u8>,
}

impl TestPki {
    pub fn generate() -> Self {
        let dir = local_test_dir("web-test-pki").expect("local temp dir");
        let root = dir.path();
        let openssl = if Path::new("/usr/bin/openssl").is_file() {
            "/usr/bin/openssl"
        } else {
            "openssl"
        };
        let run_ssl = |args: &[&str]| {
            let out = Command::new(openssl)
                .args(args)
                .current_dir(root)
                .output()
                .expect("openssl invocation");
            assert!(
                out.status.success(),
                "openssl {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };

        std::fs::write(
            root.join("ext.cnf"),
            "[req]\ndistinguished_name=dn\n[dn]\n\
             [ca]\nbasicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\n\
             [server]\nbasicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:localhost,IP:127.0.0.1,DNS:unleash.example.com\n",
        )
        .expect("write ext.cnf");

        run_ssl(&[
            "ecparam",
            "-name",
            "prime256v1",
            "-genkey",
            "-noout",
            "-out",
            "ca.key",
        ]);
        run_ssl(&[
            "req",
            "-new",
            "-x509",
            "-key",
            "ca.key",
            "-out",
            "ca.crt",
            "-days",
            "1",
            "-subj",
            "/CN=Unleash-Web-Test-CA",
            "-config",
            "ext.cnf",
            "-extensions",
            "ca",
        ]);

        run_ssl(&[
            "ecparam",
            "-name",
            "prime256v1",
            "-genkey",
            "-noout",
            "-out",
            "server.ec.key",
        ]);
        run_ssl(&[
            "pkcs8",
            "-topk8",
            "-nocrypt",
            "-in",
            "server.ec.key",
            "-out",
            "server.key",
        ]);
        std::fs::set_permissions(
            root.join("server.key"),
            std::fs::Permissions::from_mode(0o600),
        )
        .expect("chmod 0600 server.key");

        run_ssl(&[
            "req",
            "-new",
            "-key",
            "server.key",
            "-out",
            "server.csr",
            "-subj",
            "/CN=127.0.0.1",
            "-config",
            "ext.cnf",
        ]);
        run_ssl(&[
            "x509",
            "-req",
            "-in",
            "server.csr",
            "-CA",
            "ca.crt",
            "-CAkey",
            "ca.key",
            "-CAcreateserial",
            "-out",
            "server.crt",
            "-days",
            "1",
            "-sha256",
            "-extfile",
            "ext.cnf",
            "-extensions",
            "server",
        ]);

        let ca_cert_path = root.join("ca.crt");
        let server_cert_path = root.join("server.crt");
        let server_key_path = root.join("server.key");
        let ca_cert_pem = std::fs::read(&ca_cert_path).expect("read ca.crt");
        let server_cert_pem = std::fs::read(&server_cert_path).expect("read server.crt");
        let server_key_pem = std::fs::read(&server_key_path).expect("read server.key");

        Self {
            _dir: dir,
            ca_cert_path,
            ca_cert_pem,
            server_cert_path,
            server_key_path,
            server_cert_pem,
            server_key_pem,
        }
    }

    pub fn https_client(&self) -> reqwest::Client {
        let certs = reqwest::Certificate::from_pem_bundle(&self.ca_cert_pem).expect("ca bundle");
        reqwest::Client::builder()
            .tls_backend_rustls()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .tls_certs_only(certs)
            .build()
            .expect("reqwest https client")
    }
}

pub fn plain_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("reqwest http client")
}

pub fn with_json<T: serde::Serialize>(
    req: reqwest::RequestBuilder,
    body: &T,
) -> reqwest::RequestBuilder {
    let bytes = serde_json::to_vec(body).expect("serialize json body");
    req.header("content-type", "application/json").body(bytes)
}

pub async fn recv_json<T: serde::de::DeserializeOwned>(resp: reqwest::Response) -> T {
    let bytes = resp.bytes().await.expect("read response bytes");
    serde_json::from_slice(&bytes).expect("parse json response")
}

pub fn extract_set_cookie_pair(
    resp: &reqwest::Response,
    cookie_name: &str,
) -> Option<(String, String)> {
    for val in resp.headers().get_all(reqwest::header::SET_COOKIE) {
        if let Ok(raw) = val.to_str() {
            let first = raw.split(';').next().unwrap_or("").trim();
            if let Some((k, v)) = first.split_once('=')
                && k == cookie_name
            {
                return Some((v.to_owned(), raw.to_owned()));
            }
        }
    }
    None
}

/// Capture en mémoire de tous les événements `tracing` pour vérifier l'absence de fuites de secrets.
#[derive(Clone, Default)]
pub struct TracingCapture {
    entries: Arc<Mutex<Vec<String>>>,
}

impl TracingCapture {
    pub fn global() -> &'static Self {
        static GLOBAL: OnceLock<TracingCapture> = OnceLock::new();
        GLOBAL.get_or_init(|| {
            let cap = Self::default();
            let _ = tracing::subscriber::set_global_default(cap.clone());
            cap
        })
    }

    pub fn snapshot(&self) -> String {
        self.entries
            .lock()
            .expect("lock tracing capture")
            .join("\n")
    }
}

struct StringVisitor(String);

impl Visit for StringVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let _ = write!(self.0, " {}={:?}", field.name(), value);
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        let _ = write!(self.0, " {}={}", field.name(), value);
    }
}

impl Subscriber for TracingCapture {
    fn enabled(&self, _metadata: &Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _span: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _span: &Id, _values: &Record<'_>) {}

    fn record_follows_from(&self, _span: &Id, _follows: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let mut visitor = StringVisitor(format!(
            "[{}] {}",
            event.metadata().level(),
            event.metadata().target()
        ));
        event.record(&mut visitor);
        self.entries
            .lock()
            .expect("lock tracing capture")
            .push(visitor.0);
    }

    fn enter(&self, _span: &Id) {}

    fn exit(&self, _span: &Id) {}
}

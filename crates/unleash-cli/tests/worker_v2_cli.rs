// SPDX-License-Identifier: Apache-2.0
//! Tests binaires bout-en-bout (`CARGO_BIN_EXE_unleash`) des sous-commandes opt-in `ADR-25` :
//! - `unleash worker pair (--hector-intent-file <path|-> | --hector-intent-stdin) --endpoint <https-url> --state-dir <dir>`
//! - `unleash worker run --aifm-config <v2.json> --artifact-file <66 KiB> --json`
//! - `unleash worker run --aifm-config <pod1.json> --step-action-file <require_approval.json> --json`
//!   -> `"status": "waiting_human_approval"`, sortie propre `0`
//! - `unleash worker resume --aifm-config <pod2.json> [--tool-proxy-endpoint <url>] --json`
//!   -> `approved` (`executed`, exit `0`, 1 seul appel C15), re-appel refusé (exit `7`),
//!   coupure Tool Proxy (exit `7` `UncertainStartState`), `denied` (`0` effet, exit `0`)
//! - Refus pré-réseau (`0` appel HTTP) sur `allow_external=false` avec `--requires-external-llm` (exit `2`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::indexing_slicing
)]

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::oneshot;
use unleash_domain::{
    AuthorityGeneration, DaemonEpoch, DaemonInstanceId, DraftId, OperationId, ProjectId, ReceiptId,
    Sequence, Sha256Digest, StreamId,
};
use unleash_platform::{bind_private_unix_listener, ensure_private_rendezvous_dir};
use unleash_protocol::dto::WorkflowVersionProjection;
use unleash_protocol::workflow_validation::{
    WorkflowCatalogueSnapshotRef, WorkflowValidationBounds, WorkflowValidationProfile,
    WorkflowValidationStatus,
};
use unleash_protocol::{
    CommandEnvelope, CommandReceipt, ErrorCode, EventCursor, HelloRequest, HelloResponse, IpcError,
    MAX_FRAME_BYTES, ProtocolVersion, QueryEnvelope, QueryResponse, ReceiptState, RetryClass,
    WorkflowDraftProjection, WorkflowValidationProjection, from_json_str_strict,
};
use unleash_testkit::{OwnedChild, local_test_dir};
use uuid::Uuid;

const UNLEASH_REVISION: &str = "2cc63595453d02f26cd0a8c17d5e8a61de40f295";
const FIXTURE_WORKFLOW: &str = "{\n  \"schema_version\": \"unleash.workflow.v1.2\",\n  \"workflow_id\": \"abc\",\n  \"version\": 1,\n  \"name\": \"CLI v2\",\n  \"description\": \"Workflow v2\",\n  \"model_policy\": \"forbidden\",\n  \"bindings\": {},\n  \"budget\": {\n    \"max_duration_seconds\": 60,\n    \"max_step_activations\": 4,\n    \"max_llm_calls\": 0,\n    \"max_output_tokens\": 0,\n    \"max_cost_microusd\": 0,\n    \"max_agent_executions\": 0,\n    \"max_concurrent_action_executions\": 1\n  },\n  \"body\": {\n    \"id\": \"root\",\n    \"kind\": \"sequence\",\n    \"steps\": [\n      {\n        \"id\": \"step_observe\",\n        \"kind\": \"action\",\n        \"operation\": { \"id\": \"demo.data.observe\", \"version\": 1 },\n        \"contract_profile\": { \"id\": \"demo.contract.observe\", \"version\": 1 },\n        \"scope_key\": \"implementation\",\n        \"inputs\": { \"label\": { \"source\": \"literal\", \"value\": \"ok\" } },\n        \"timeout_seconds\": 30,\n        \"max_attempts\": 1,\n        \"retry_policy\": \"never\"\n      }\n    ]\n  },\n  \"completion\": {\n    \"success_when\": {\n      \"op\": \"eq\",\n      \"path\": \"/results/root/status\",\n      \"value\": \"succeeded\"\n    }\n  }\n}";

fn canonical_sha256(val: &Value) -> String {
    let bytes = serde_jcs::to_vec(val).unwrap();
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("sha256:{}", hex::encode(hasher.finalize()))
}

struct CliMockIpcState {
    authority_generation: AuthorityGeneration,
    stream_id: StreamId,
    projects: HashMap<ProjectId, Value>,
    drafts: HashMap<DraftId, WorkflowDraftProjection>,
    validations: HashMap<Uuid, WorkflowValidationProjection>,
    versions: HashMap<String, WorkflowVersionProjection>,
    version_body_kinds: HashMap<String, String>,
    runs: HashMap<Uuid, Value>,
}

impl CliMockIpcState {
    fn new() -> Self {
        Self {
            authority_generation: AuthorityGeneration::from_uuid(Uuid::from_u128(0xB110_0001)),
            stream_id: StreamId::from_uuid(Uuid::from_u128(0x67E0_0001)),
            projects: HashMap::new(),
            drafts: HashMap::new(),
            validations: HashMap::new(),
            versions: HashMap::new(),
            version_body_kinds: HashMap::new(),
            runs: HashMap::new(),
        }
    }
}

struct CliMockDaemon {
    _dir: tempfile::TempDir,
    rendezvous_dir: PathBuf,
    data_root: PathBuf,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl CliMockDaemon {
    fn start() -> Self {
        let dir = local_test_dir("cli-v2-ipc").unwrap();
        let rdv = dir.path().join("rdv");
        let data = dir.path().join("data");
        ensure_private_rendezvous_dir(&rdv).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        let socket_path = rdv.join("daemon.sock");
        let std_listener = bind_private_unix_listener(&socket_path).unwrap();
        std_listener.set_nonblocking(true).unwrap();
        let (stop_tx, stop_rx) = oneshot::channel();
        let thread = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let listener = UnixListener::from_std(std_listener).unwrap();
                let state = Arc::new(Mutex::new(CliMockIpcState::new()));
                tokio::pin!(stop_rx);
                loop {
                    tokio::select! {
                        _ = &mut stop_rx => break,
                        res = listener.accept() => {
                            let Ok((stream, _)) = res else { break; };
                            let st = Arc::clone(&state);
                            tokio::spawn(async move {
                                let _ = handle_cli_ipc_conn(stream, st).await;
                            });
                        }
                    }
                }
            });
        });
        Self {
            _dir: dir,
            rendezvous_dir: rdv,
            data_root: data,
            stop: Some(stop_tx),
            thread: Some(thread),
        }
    }
}

impl Drop for CliMockDaemon {
    fn drop(&mut self) {
        if let Some(tx) = self.stop.take() {
            let _ = tx.send(());
        }
        if let Some(th) = self.thread.take() {
            let _ = th.join();
        }
    }
}

async fn read_ipc_frame(stream: &mut UnixStream) -> std::io::Result<Option<String>> {
    let mut header = [0_u8; 4];
    match stream.read_exact(&mut header).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_be_bytes(header) as usize;
    let mut body = vec![0_u8; len];
    stream.read_exact(&mut body).await?;
    Ok(Some(String::from_utf8(body).unwrap()))
}

async fn write_ipc_frame(stream: &mut UnixStream, value: &Value) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(value).unwrap();
    let len = u32::try_from(bytes.len()).unwrap();
    stream.write_all(&len.to_be_bytes()).await?;
    stream.write_all(&bytes).await?;
    stream.flush().await
}

async fn handle_cli_ipc_conn(
    mut stream: UnixStream,
    state: Arc<Mutex<CliMockIpcState>>,
) -> std::io::Result<()> {
    let Some(hello_raw) = read_ipc_frame(&mut stream).await? else {
        return Ok(());
    };
    let _req: HelloRequest = from_json_str_strict(&hello_raw).unwrap();
    let hello_resp = {
        let st = state.lock().unwrap();
        HelloResponse {
            protocol_version: ProtocolVersion,
            authority_generation: st.authority_generation,
            daemon_epoch: DaemonEpoch::new(1),
            daemon_instance_id: DaemonInstanceId::from_uuid(Uuid::from_u128(0xD002)),
            stream_id: st.stream_id,
            max_frame_bytes: u32::try_from(MAX_FRAME_BYTES).unwrap(),
            suggested_segment_bytes: 32 * 1024,
            idempotency_retention_seconds: 604_800,
            capabilities: vec![String::from("core_v2")],
        }
    };
    write_ipc_frame(&mut stream, &serde_json::to_value(hello_resp).unwrap()).await?;

    while let Some(raw) = read_ipc_frame(&mut stream).await? {
        if let Ok(cmd) = from_json_str_strict::<CommandEnvelope>(&raw) {
            let reply = process_cli_mock_cmd(&mut state.lock().unwrap(), &cmd);
            write_ipc_frame(&mut stream, &serde_json::to_value(reply).unwrap()).await?;
        } else if let Ok(query) = from_json_str_strict::<QueryEnvelope>(&raw) {
            let reply = process_cli_mock_query(&state.lock().unwrap(), &query);
            let val = match reply {
                Ok(ok) => serde_json::to_value(ok).unwrap(),
                Err(err) => serde_json::to_value(err).unwrap(),
            };
            write_ipc_frame(&mut stream, &val).await?;
        }
    }
    Ok(())
}

fn process_cli_mock_cmd(st: &mut CliMockIpcState, cmd: &CommandEnvelope) -> CommandReceipt {
    let mut result_ref: Option<String> = None;
    match cmd.command_type.as_str() {
        "CreateProject" => {
            let pid = cmd.project_id.unwrap();
            st.projects
                .insert(pid, json!({ "project_id": pid, "revision": 1 }));
        }
        "CreateWorkflowDraft" => {
            let pid = cmd.project_id.unwrap();
            let did = DraftId::from_uuid(cmd.aggregate_id);
            let text = cmd.payload["source"]["text"].as_str().unwrap().to_owned();
            let text_hash = Sha256Digest::from_bytes(text.as_bytes());
            st.drafts.insert(
                did,
                WorkflowDraftProjection {
                    project_id: pid,
                    draft_id: did,
                    revision: cmd.expected_revision.next(),
                    text,
                    text_hash,
                },
            );
        }
        "ValidateWorkflowDraft" => {
            let pid = cmd.project_id.unwrap();
            let did = DraftId::from_uuid(
                Uuid::parse_str(cmd.payload["draft_id"].as_str().unwrap()).unwrap(),
            );
            let draft = st.drafts.get(&did).unwrap().clone();
            let parsed_doc: Value = from_json_str_strict(&draft.text).unwrap();
            let canonical_bytes = serde_jcs::to_vec(&parsed_doc).unwrap();
            let normalized_digest = Sha256Digest::from_bytes(&canonical_bytes);
            st.validations.insert(
                cmd.aggregate_id,
                WorkflowValidationProjection {
                    schema_version: 1,
                    project_id: pid,
                    validation_report_id: cmd.aggregate_id,
                    draft_id: did,
                    draft_revision: draft.revision,
                    draft_digest: draft.text_hash,
                    catalogue_snapshot_ref: WorkflowCatalogueSnapshotRef {
                        schema_version: 1,
                        digest: Sha256Digest::from_bytes(b"cat-v1"),
                    },
                    compiler_version: String::from("1.2.0"),
                    workflow_profile: Some(WorkflowValidationProfile::V1_2),
                    status: WorkflowValidationStatus::Valid,
                    diagnostics: Vec::new(),
                    diagnostics_truncated: false,
                    bounds: Some(WorkflowValidationBounds {
                        activation_upper_bound: 4,
                        max_step_activations: 4,
                        max_agent_executions: 1,
                        max_concurrent_action_executions: 1,
                    }),
                    required_capabilities: Some(Vec::new()),
                    normalized_digest: Some(normalized_digest),
                },
            );
        }
        "PublishWorkflowVersion" => {
            let pid = cmd.project_id.unwrap();
            let wvid = Uuid::new_v4();
            let wvid_str = wvid.hyphenated().to_string();
            let norm: Sha256Digest = cmd.payload["normalized_digest"]
                .as_str()
                .unwrap()
                .parse()
                .unwrap();
            let wf_id = cmd.payload["workflow_id"].as_str().unwrap().to_owned();
            let prev_v = cmd
                .payload
                .get("expected_previous_version")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let next_ver = u32::try_from(prev_v + 1).unwrap();
            st.versions.retain(|_, v| {
                !(v.publication_project_id == Some(pid)
                    && v.workflow_id == wf_id
                    && v.version == next_ver)
            });
            let val_id = cmd.payload["validation_report_id"]
                .as_str()
                .unwrap()
                .to_owned();
            let body_kind = st
                .validations
                .get(&Uuid::parse_str(&val_id).unwrap())
                .and_then(|val| st.drafts.get(&val.draft_id))
                .and_then(|draft| from_json_str_strict::<Value>(&draft.text).ok())
                .and_then(|doc| {
                    doc.get("body")
                        .and_then(|b| b.get("kind"))
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| String::from("fail"));
            st.version_body_kinds.insert(wvid_str.clone(), body_kind);
            st.versions.insert(
                wvid_str.clone(),
                WorkflowVersionProjection {
                    workflow_version_id: wvid_str.clone(),
                    workflow_id: wf_id,
                    version: next_ver,
                    schema_version: 1,
                    visibility: String::from("published"),
                    content_hash: norm,
                    validation_report_id: Some(val_id),
                    publication_project_id: Some(pid),
                    created_at_ms: 1_767_225_600_000,
                },
            );
            result_ref = Some(format!("workflow-version:{wvid_str}"));
        }
        "AssignMission" => {
            let scope = Sha256Digest::from_bytes(cmd.aggregate_id.as_bytes());
            result_ref = Some(format!("mission-scope:{}", scope.as_prefixed_str()));
        }
        "CreateRun" => {
            let pid = cmd.project_id.unwrap();
            let rid = cmd.aggregate_id;
            let src = &cmd.payload["source"];
            let wf_id = src["id"].as_str().unwrap();
            let ver = u32::try_from(src["version"].as_u64().unwrap()).unwrap();
            let norm = src["digest"].as_str().unwrap();
            let wvid = st
                .versions
                .values()
                .find(|v| {
                    v.publication_project_id == Some(pid)
                        && v.workflow_id == wf_id
                        && v.version == ver
                        && v.content_hash.as_prefixed_str() == norm
                })
                .map(|v| v.workflow_version_id.clone())
                .unwrap();
            st.runs.insert(
                rid,
                json!({
                    "run_id": rid.hyphenated().to_string(),
                    "state": "created",
                    "definition_hash": norm,
                    "workflow_version_id": wvid,
                }),
            );
        }
        "StartRun" => {
            let body_kind = st
                .runs
                .get(&cmd.aggregate_id)
                .and_then(|r| r.get("workflow_version_id").and_then(Value::as_str))
                .and_then(|wvid| st.version_body_kinds.get(wvid))
                .cloned()
                .unwrap_or_else(|| String::from("fail"));
            let derived_state = match body_kind.as_str() {
                "sequence" | "action" | "parallel" | "choice" | "for_each" | "succeed" => {
                    "completed"
                }
                _ => "failed",
            };
            if let Some(run) = st.runs.get_mut(&cmd.aggregate_id) {
                run.as_object_mut()
                    .unwrap()
                    .insert(String::from("state"), json!(derived_state));
            }
        }
        _ => {}
    }
    let mut rcpt: CommandReceipt = from_json_str_strict(
        r#"{
            "receipt_id": "00000000-4000-8000-0000-000000000ec1",
            "command_id": "00000000-4000-8000-0000-000000000c01",
            "accepted_at": "2026-12-06T20:00:00Z",
            "aggregate_id": "00000000-4000-8000-0000-000000000a01",
            "new_revision": 1,
            "operation_id": null,
            "state": "completed",
            "event_cursor": {"stream_id": "00000000-4000-8000-0000-00000000057e", "sequence": 1}
        }"#,
    )
    .unwrap();
    rcpt.receipt_id = ReceiptId::from_uuid(Uuid::new_v4());
    rcpt.command_id = cmd.command_id;
    rcpt.aggregate_id = cmd.aggregate_id;
    rcpt.new_revision = cmd.expected_revision.next();
    rcpt.operation_id = Some(OperationId::from_uuid(Uuid::new_v4()));
    rcpt.state = ReceiptState::Completed;
    rcpt.event_cursor = EventCursor::new(st.stream_id, Sequence::new(1));
    rcpt.result_ref = result_ref;
    rcpt
}

fn process_cli_mock_query(
    st: &CliMockIpcState,
    q: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let wm = Some(EventCursor::new(st.stream_id, Sequence::new(1)));
    let result = match q.query_type.as_str() {
        "GetDaemonStatus" => json!({ "mode": "ready" }),
        "GetProject" => {
            let pid = q.project_id.unwrap();
            st.projects.get(&pid).cloned().ok_or_else(|| {
                IpcError::new(
                    ErrorCode::NotFoundOrHidden,
                    None,
                    "missing",
                    RetryClass::Never,
                )
            })?
        }
        "GetWorkflowDraft" => {
            let did = DraftId::from_uuid(
                Uuid::parse_str(q.payload["draft_id"].as_str().unwrap()).unwrap(),
            );
            serde_json::to_value(st.drafts.get(&did).unwrap()).unwrap()
        }
        "GetWorkflowValidation" => {
            let vid = Uuid::parse_str(q.payload["validation_report_id"].as_str().unwrap()).unwrap();
            serde_json::to_value(st.validations.get(&vid).unwrap()).unwrap()
        }
        "GetWorkflowVersion" => {
            let wvid = q.payload["workflow_version_id"].as_str().unwrap();
            serde_json::to_value(st.versions.get(wvid).unwrap()).unwrap()
        }
        "GetRun" => {
            let rid = Uuid::parse_str(q.payload["run_id"].as_str().unwrap()).unwrap();
            st.runs.get(&rid).unwrap().clone()
        }
        other => panic!("unexpected CLI IPC query: {other}"),
    };
    Ok(QueryResponse {
        request_id: q.request_id,
        watermark: wm,
        result,
    })
}

fn generate_certs(dir: &Path) -> (PathBuf, PathBuf, PathBuf, PathBuf, PathBuf) {
    let openssl = if Path::new("/usr/bin/openssl").is_file() {
        "/usr/bin/openssl"
    } else {
        "openssl"
    };
    let run_ssl = |args: &[&str]| {
        let out = Command::new(openssl)
            .args(args)
            .current_dir(dir)
            .output()
            .expect("openssl");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    std::fs::write(
        dir.join("ext.cnf"),
        "[req]\ndistinguished_name=dn\n[dn]\n\
         [ca]\nbasicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\n\
         [server]\nbasicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:localhost,IP:127.0.0.1\n\
         [client]\nbasicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=clientAuth\n",
    )
    .unwrap();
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
        "/CN=CLI-V2-CA",
        "-config",
        "ext.cnf",
        "-extensions",
        "ca",
    ]);
    for (name, ext) in [("server", "server"), ("client", "client")] {
        let key = format!("{name}.key");
        let csr = format!("{name}.csr");
        let crt = format!("{name}.crt");
        let subj = format!("/CN={name}");
        run_ssl(&[
            "ecparam",
            "-name",
            "prime256v1",
            "-genkey",
            "-noout",
            "-out",
            &key,
        ]);
        std::fs::set_permissions(dir.join(&key), PermissionsExt::from_mode(0o600)).unwrap();
        run_ssl(&[
            "req", "-new", "-key", &key, "-out", &csr, "-subj", &subj, "-config", "ext.cnf",
        ]);
        run_ssl(&[
            "x509",
            "-req",
            "-in",
            &csr,
            "-CA",
            "ca.crt",
            "-CAkey",
            "ca.key",
            "-CAcreateserial",
            "-out",
            &crt,
            "-days",
            "1",
            "-sha256",
            "-extfile",
            "ext.cnf",
            "-extensions",
            ext,
        ]);
    }
    let tok = dir.join("bearer-token");
    std::fs::write(&tok, b"cli-fixture-token\n").unwrap();
    std::fs::set_permissions(&tok, PermissionsExt::from_mode(0o600)).unwrap();
    (
        dir.join("ca.crt"),
        dir.join("server.crt"),
        dir.join("server.key"),
        dir.join("client.crt"),
        dir.join("client.key"),
    )
}

const PYTHON_MOCK_SERVER: &str = r#"
import base64, hashlib, http.server, json, os, ssl, sys, threading, time

state_file = sys.argv[1]
ports_file = sys.argv[2]
audit_file = sys.argv[3]
ca_crt, srv_crt, srv_key, cli_crt, cli_key = sys.argv[4:9]

with open(state_file, "r", encoding="utf-8") as f:
    CONF = json.load(f)

LOCK = threading.Lock()
STATE = {
    "acks": {},
    "claims": {},
    "artifacts": {},
    "checkpoints": {},
    "events": [],
    "requests": [],
    "tool_proxy_calls": 0,
    "v2_headers_verified": 0,
}

V2_ROUTES = {
    "/internal/v1/worker-missions/llm-relay",
    "/internal/v1/worker-missions/artifacts",
    "/internal/v1/worker-missions/events",
    "/internal/v1/worker-missions/checkpoint",
    "/internal/v1/worker-missions/resume-context",
    "/internal/v1/worker-missions/tool-proxy/execute",
    "/internal/v1/worker-missions/shard-context",
    "/internal/v1/worker-missions/item-commit",
    "/internal/v1/worker-missions/batch-report",
}

def sha256_prefixed(data: bytes) -> str:
    return "sha256:" + hashlib.sha256(data).hexdigest()

def canonical_utf8_json_bytes(obj) -> bytes:
    return json.dumps(obj, sort_keys=True, separators=(",", ":"), ensure_ascii=False, allow_nan=False).encode("utf-8")

def write_audit():
    tmp = audit_file + ".tmp"
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(STATE, f)
    os.replace(tmp, audit_file)

class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *args):
        pass
    def do_POST(self):
        import uuid as _uuid
        n = int(self.headers.get("Content-Length", "0"))
        body = self.rfile.read(n)
        req = json.loads(body.decode("utf-8"))
        status_code = 200
        is_v2 = self.path in V2_ROUTES
        corr_id = self.headers.get("X-Correlation-Id")
        idem_key = self.headers.get("Idempotency-Key")
        req_digest = self.headers.get("X-Request-Digest")
        with LOCK:
            STATE["requests"].append(self.path)
            if is_v2:
                expected_digest = sha256_prefixed(canonical_utf8_json_bytes(req))
                if not corr_id or not idem_key or req_digest != expected_digest:
                    out = json.dumps({
                        "code": "INVALID_REQUEST",
                        "message": f"missing or invalid v2 headers (got digest={req_digest}, expected={expected_digest})",
                        "correlation_id": corr_id or str(_uuid.uuid4()),
                        "retryable": False,
                    }).encode("utf-8")
                    write_audit()
                    self.send_response(400)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Cache-Control", "no-store")
                    self.send_header("X-Correlation-Id", corr_id or str(_uuid.uuid4()))
                    self.send_header("Content-Length", str(len(out)))
                    self.end_headers()
                    self.wfile.write(out)
                    return
                STATE["v2_headers_verified"] += 1

            if self.path == "/v1/account/personal-workers/pairings/claim":
                resp = {
                    "schema_version": "aifm.hector-pairing-claim.v1",
                    "account_ref": "cli-hector-acct",
                    "tenant_id": CONF["tenant_id"],
                    "generation": 1,
                    "base_url": f"https://127.0.0.1:{MTLS_PORT}",
                    "installation_id": CONF["installation_id"],
                    "client_cert_pem": open(cli_crt, encoding="utf-8").read(),
                    "client_key_pem": open(cli_key, encoding="utf-8").read(),
                    "server_ca_pem": open(ca_crt, encoding="utf-8").read(),
                    "expires_at": int(time.time()) + 86400,
                    "allow_external": False,
                }
                hdr = "X-AIFM-Receipt-SHA256"
            elif self.path == "/internal/v1/worker-missions/fetch":
                m = CONF["missions"][f"{req['mission_id']}:{req['attempt_id']}"]
                wf_bytes = m.get("workflow_json", CONF["workflow"]).encode("utf-8")
                resp = {
                    "schema_version": "aifm.worker-mission.v2",
                    "mission": {
                        "mission_id": m["mission_id"],
                        "tenant_id": CONF["tenant_id"],
                        "project_id": m["project_id"],
                        "run_id": m["run_id"],
                        "attempt_id": m["attempt_id"],
                        "generation": 1,
                        "workflow": "abc",
                        "revision": 7,
                        "installation_id": CONF["installation_id"],
                        "policy_digest": CONF["policy_digest"],
                        "image_digest": CONF["image_digest"],
                        "expires_at": int(time.time()) + 600,
                    },
                    "workflow": {
                        "name": "abc",
                        "revision": 7,
                        "digest": sha256_prefixed(wf_bytes),
                        "content_base64": base64.b64encode(wf_bytes).decode("ascii"),
                        "published_by": CONF["publisher"],
                    },
                    "admission_id": m["admission_id"],
                    "mission_kind": m["mission_kind"],
                    "allow_external": m.get("allow_external", False),
                    "model_policy": m.get("model_policy", "local_only"),
                }
                hdr = "X-AIFM-Manifest-SHA256"
            elif self.path == "/internal/v1/worker-missions/acknowledge":
                m = CONF["missions"][f"{req['mission_id']}:{req['attempt_id']}"]
                report = req["report"]
                resp = {
                    "schema_version": "aifm.worker-acknowledgement.v1",
                    "acknowledgement_id": req["acknowledgement_id"],
                    "status": "WORKER_DECLARATION_RECORDED",
                    "recorded_at": int(time.time()),
                    "server_verified": {
                        "identity": {
                            "issuer": "https://iss.invalid",
                            "subject": "sub",
                            "tenant_id": CONF["tenant_id"],
                            "installation_id": CONF["installation_id"],
                            "instance_id": "pod-cli-worker-01",
                        },
                        "admission_id": report["admission_id"],
                        "publication_digest": report["digest"],
                        "assignment": {
                            "mission_id": m["mission_id"],
                            "attempt_id": m["attempt_id"],
                            "run_id": m["run_id"],
                            "generation": 1,
                            "installation_id": CONF["installation_id"],
                            "workflow": "abc",
                            "revision": 7,
                            "expires_at": report["expires_at"],
                            "policy_digest": CONF["policy_digest"],
                            "image_digest": CONF["image_digest"],
                            "scope": [CONF["tenant_id"], m["project_id"]],
                        },
                    },
                    "worker_report": report,
                }
                STATE["acks"][f"{req['mission_id']}:{req['attempt_id']}"] = resp
                hdr = "X-AIFM-Receipt-SHA256"
            elif self.path == "/internal/v1/worker-missions/claim-start":
                k = f"{req['mission_id']}:{req['attempt_id']}"
                disp = "already_consumed" if k in STATE["claims"] else "emit_once"
                STATE["claims"][k] = req["claim_id"]
                resp = {
                    "schema_version": "aifm.worker-start-claim.v1",
                    "mission_id": req["mission_id"],
                    "attempt_id": req["attempt_id"],
                    "acknowledgement_id": req["acknowledgement_id"],
                    "claim_id": req["claim_id"],
                    "disposition": disp,
                }
                hdr = "X-AIFM-Receipt-SHA256"
            elif self.path == "/internal/v1/worker-missions/artifacts":
                assert req["schema_version"] == "aifm.worker.artifact.submit.v2"
                decoded = base64.b64decode(req["content_base64"])
                assert sha256_prefixed(decoded) == req["sha256"]
                if idem_key in STATE["artifacts"]:
                    status_code = 200
                    resp = STATE["artifacts"][idem_key]
                else:
                    status_code = 201
                    resp = {
                        "schema_version": "aifm.worker.artifact.v2",
                        "correlation_id": corr_id,
                        "artifact_id": str(_uuid.uuid4()),
                        "doc_id": str(_uuid.uuid4()),
                        "sha256": req["sha256"],
                        "byte_length": len(decoded),
                        "scan_status": "CLEAN",
                        "quarantined": False,
                    }
                    STATE["artifacts"][idem_key] = resp
                hdr = "X-AIFM-Receipt-SHA256"
            elif self.path == "/internal/v1/worker-missions/events":
                assert req["schema_version"] == "aifm.worker.event.publish.v2"
                STATE["events"].append(req)
                resp = {
                    "schema_version": "aifm.worker.event.v2",
                    "correlation_id": corr_id,
                    "event_id": str(_uuid.uuid4()),
                    "sequence": req["sequence"],
                    "accepted": True,
                }
                hdr = "X-AIFM-Receipt-SHA256"
            elif self.path == "/internal/v1/worker-missions/checkpoint":
                assert req["schema_version"] == "aifm.worker.checkpoint.save.v2"
                STATE["checkpoints"][req["mission_id"]] = req
                resp = {
                    "schema_version": "aifm.worker.checkpoint.v2",
                    "correlation_id": corr_id,
                    "checkpoint_id": str(_uuid.uuid4()),
                    "mission_id": req["mission_id"],
                    "attempt_id": req["attempt_id"],
                    "checkpoint_digest": req["checkpoint_digest"],
                    "pod_release_requested": True,
                }
                hdr = "X-AIFM-Receipt-SHA256"
            elif self.path == "/internal/v1/worker-missions/resume-context":
                assert req["schema_version"] == "aifm.worker.resume.request.v2"
                k = f"{req['mission_id']}:{req['attempt_id']}"
                m = CONF["missions"][k]
                ckpt = STATE["checkpoints"][req["mission_id"]]
                if m["decision"] != "approved":
                    out = json.dumps({
                        "code": "APPROVAL_DENIED_OR_REVOKED",
                        "message": "human denied approval",
                        "correlation_id": corr_id,
                        "retryable": False,
                    }).encode("utf-8")
                    write_audit()
                    self.send_response(403)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Cache-Control", "no-store")
                    self.send_header("X-Correlation-Id", corr_id)
                    self.send_header("Content-Length", str(len(out)))
                    self.end_headers()
                    self.wfile.write(out)
                    return
                resp = {
                    "schema_version": "aifm.worker.resume.v2",
                    "correlation_id": corr_id,
                    "mission_id": req["mission_id"],
                    "attempt_id": req["attempt_id"],
                    "checkpoint_state": "WAITING_HUMAN_APPROVAL",
                    "checkpoint_digest": ckpt["checkpoint_digest"],
                    "checkpoint_payload_b64": ckpt["checkpoint_payload_b64"],
                    "approval_request_id": ckpt["approval_request_id"],
                    "action_id": ckpt["action_id"],
                    "action_canonical_digest": ckpt["action_canonical_digest"],
                    "approval_receipt_digest": "sha256:" + "9" * 64,
                    "approval_resolution": {
                        "approval_id": m["approval_id"],
                        "previous_evaluation_id": ckpt["previous_evaluation_id"],
                        "decision": "approved",
                        "actor_id": "human:louis",
                        "decided_at_ms": 1767225600500,
                        "approval_digest": "sha256:" + "8" * 64,
                    },
                    "tool_proxy_execution_nonce": str(_uuid.uuid4()),
                }
                hdr = "X-AIFM-Receipt-SHA256"
            elif self.path == "/internal/v1/worker-missions/tool-proxy/execute":
                assert req["schema_version"] == "aifm.worker.tool-proxy.execute.request.v2"
                STATE["tool_proxy_calls"] += 1
                m = CONF["missions"].get(f"{req['mission_id']}:{req['attempt_id']}", {})
                if m.get("drop_proxy"):
                    write_audit()
                    self.connection.close()
                    return
                resp = {
                    "schema_version": "aifm.worker.tool-proxy.execute.response.v2",
                    "correlation_id": corr_id,
                    "mission_id": req["mission_id"],
                    "attempt_id": req["attempt_id"],
                    "action_id": req["action_id"],
                    "connector_id": req["connector_id"],
                    "outcome": "EXECUTED",
                    "execution_id": str(_uuid.uuid4()),
                    "replayed": False,
                    "reconcilable": True,
                    "summary": {"ref": "c15-cli-exec-1"},
                }
                hdr = "X-AIFM-Receipt-SHA256"
            else:
                self.send_response(404)
                self.send_header("Content-Length", "0")
                self.end_headers()
                write_audit()
                return
            out = json.dumps(resp).encode("utf-8")
            write_audit()

        self.send_response(status_code)
        self.send_header("Content-Type", "application/json")
        if is_v2:
            self.send_header("Cache-Control", "no-store")
            self.send_header("X-Correlation-Id", corr_id)
        self.send_header("Content-Length", str(len(out)))
        self.send_header(hdr, sha256_prefixed(out))
        self.end_headers()
        self.wfile.write(out)

mtls_srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
mtls_ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
mtls_ctx.load_cert_chain(srv_crt, srv_key)
mtls_ctx.load_verify_locations(ca_crt)
mtls_ctx.verify_mode = ssl.CERT_REQUIRED
mtls_srv.socket = mtls_ctx.wrap_socket(mtls_srv.socket, server_side=True)
MTLS_PORT = mtls_srv.server_address[1]

tls_srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
tls_ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
tls_ctx.load_cert_chain(srv_crt, srv_key)
tls_srv.socket = tls_ctx.wrap_socket(tls_srv.socket, server_side=True)
PAIR_PORT = tls_srv.server_address[1]

write_audit()
tmp_p = ports_file + ".tmp"
with open(tmp_p, "w", encoding="utf-8") as f:
    json.dump({"mtls_port": MTLS_PORT, "pair_port": PAIR_PORT}, f)
os.replace(tmp_p, ports_file)

threading.Thread(target=tls_srv.serve_forever, daemon=True).start()
mtls_srv.serve_forever()
"#;

#[test]
fn cli_binary_executes_v2_pair_artifact_checkpoint_suspend_and_pod2_resume() {
    let dir = local_test_dir("cli-worker-v2").unwrap();
    let ipc = CliMockDaemon::start();
    let (ca_crt, srv_crt, srv_key, cli_crt, cli_key) = generate_certs(dir.path());
    let bearer_path = dir.path().join("bearer-token");

    let tenant_id = Uuid::new_v4();
    let inst_id = Uuid::new_v4();
    let publisher = Uuid::new_v4();
    let project_id = Uuid::new_v4();
    let policy_digest = format!("sha256:{}", "a".repeat(64));
    let image_digest = format!("sha256:{}", "b".repeat(64));

    let m_art = Uuid::new_v4();
    let a_art = Uuid::new_v4();
    let m_ckpt = Uuid::new_v4();
    let a_pod1 = Uuid::new_v4();
    let a_pod2_ok = Uuid::new_v4();
    let a_pod2_drop = Uuid::new_v4();
    let a_pod2_denied = Uuid::new_v4();
    let m_rev_fail = Uuid::new_v4();
    let a_rev_fail = Uuid::new_v4();
    let failing_commit_review_wf = FIXTURE_WORKFLOW.replacen(
        "\"kind\": \"sequence\",\n    \"steps\": [\n      {\n        \"id\": \"step_observe\",\n        \"kind\": \"action\",\n        \"operation\": { \"id\": \"demo.data.observe\", \"version\": 1 },\n        \"contract_profile\": { \"id\": \"demo.contract.observe\", \"version\": 1 },\n        \"scope_key\": \"implementation\",\n        \"inputs\": { \"label\": { \"source\": \"literal\", \"value\": \"ok\" } },\n        \"timeout_seconds\": 30,\n        \"max_attempts\": 1,\n        \"retry_policy\": \"never\"\n      }\n    ]",
        "\"kind\": \"fail\", \"error\": { \"code\": \"DEMO_FAIL\", \"message\": \"cli fail\" }",
        1,
    );
    assert_ne!(failing_commit_review_wf, FIXTURE_WORKFLOW);

    let server_conf_path = dir.path().join("server-conf.json");
    let ports_file = dir.path().join("ports.json");
    let audit_file = dir.path().join("audit.json");
    let script_path = dir.path().join("mock_aifm.py");
    std::fs::write(&script_path, PYTHON_MOCK_SERVER).unwrap();

    let missions_map = json!({
        format!("{}:{}", m_art.hyphenated(), a_art.hyphenated()): {
            "mission_id": m_art.hyphenated().to_string(),
            "attempt_id": a_art.hyphenated().to_string(),
            "project_id": project_id.hyphenated().to_string(),
            "run_id": Uuid::new_v4().hyphenated().to_string(),
            "admission_id": Uuid::new_v4().hyphenated().to_string(),
            "mission_kind": "web_research",
            "allow_external": false,
            "model_policy": "local_only"
        },
        format!("{}:{}", m_ckpt.hyphenated(), a_pod1.hyphenated()): {
            "mission_id": m_ckpt.hyphenated().to_string(),
            "attempt_id": a_pod1.hyphenated().to_string(),
            "project_id": project_id.hyphenated().to_string(),
            "run_id": Uuid::new_v4().hyphenated().to_string(),
            "admission_id": Uuid::new_v4().hyphenated().to_string(),
            "mission_kind": "workflow_run",
            "allow_external": false,
            "model_policy": "local_only"
        },
        format!("{}:{}", m_ckpt.hyphenated(), a_pod2_ok.hyphenated()): {
            "mission_id": m_ckpt.hyphenated().to_string(),
            "attempt_id": a_pod2_ok.hyphenated().to_string(),
            "project_id": project_id.hyphenated().to_string(),
            "run_id": Uuid::new_v4().hyphenated().to_string(),
            "admission_id": Uuid::new_v4().hyphenated().to_string(),
            "mission_kind": "workflow_run",
            "approval_id": Uuid::new_v4().hyphenated().to_string(),
            "decision": "approved"
        },
        format!("{}:{}", m_ckpt.hyphenated(), a_pod2_drop.hyphenated()): {
            "mission_id": m_ckpt.hyphenated().to_string(),
            "attempt_id": a_pod2_drop.hyphenated().to_string(),
            "project_id": project_id.hyphenated().to_string(),
            "run_id": Uuid::new_v4().hyphenated().to_string(),
            "admission_id": Uuid::new_v4().hyphenated().to_string(),
            "mission_kind": "workflow_run",
            "approval_id": Uuid::new_v4().hyphenated().to_string(),
            "decision": "approved",
            "drop_proxy": true
        },
        format!("{}:{}", m_ckpt.hyphenated(), a_pod2_denied.hyphenated()): {
            "mission_id": m_ckpt.hyphenated().to_string(),
            "attempt_id": a_pod2_denied.hyphenated().to_string(),
            "project_id": project_id.hyphenated().to_string(),
            "run_id": Uuid::new_v4().hyphenated().to_string(),
            "admission_id": Uuid::new_v4().hyphenated().to_string(),
            "mission_kind": "workflow_run",
            "approval_id": Uuid::new_v4().hyphenated().to_string(),
            "decision": "denied"
        },
        format!("{}:{}", m_rev_fail.hyphenated(), a_rev_fail.hyphenated()): {
            "mission_id": m_rev_fail.hyphenated().to_string(),
            "attempt_id": a_rev_fail.hyphenated().to_string(),
            "project_id": project_id.hyphenated().to_string(),
            "run_id": Uuid::new_v4().hyphenated().to_string(),
            "admission_id": Uuid::new_v4().hyphenated().to_string(),
            "mission_kind": "commit_review",
            "allow_external": false,
            "model_policy": "local_only",
            "workflow_json": failing_commit_review_wf
        }
    });
    std::fs::write(
        &server_conf_path,
        serde_json::to_vec(&json!({
            "tenant_id": tenant_id.hyphenated().to_string(),
            "installation_id": inst_id.hyphenated().to_string(),
            "publisher": publisher.hyphenated().to_string(),
            "policy_digest": policy_digest,
            "image_digest": image_digest,
            "workflow": FIXTURE_WORKFLOW,
            "missions": missions_map,
        }))
        .unwrap(),
    )
    .unwrap();

    let server_stderr_path = dir.path().join("mock-server-stderr.log");
    let server_stderr = std::fs::File::create(&server_stderr_path).unwrap();
    let mut server = OwnedChild::new(
        Command::new("python3")
            .arg(&script_path)
            .arg(&server_conf_path)
            .arg(&ports_file)
            .arg(&audit_file)
            .arg(&ca_crt)
            .arg(&srv_crt)
            .arg(&srv_key)
            .arg(&cli_crt)
            .arg(&cli_key)
            .stdout(Stdio::null())
            .stderr(Stdio::from(server_stderr))
            .spawn()
            .expect("spawn python TLS mock server"),
    );

    let deadline = Instant::now() + Duration::from_secs(20);
    let (mtls_port, pair_port) = loop {
        if ports_file.exists() {
            let ports: Value =
                serde_json::from_slice(&std::fs::read(&ports_file).unwrap()).unwrap();
            break (
                ports["mtls_port"].as_u64().unwrap(),
                ports["pair_port"].as_u64().unwrap(),
            );
        }
        if let Some(status) = server.try_wait().unwrap() {
            let stderr_text = std::fs::read_to_string(&server_stderr_path).unwrap_or_default();
            panic!("python TLS mock server exited early ({status}): {stderr_text}");
        }
        assert!(
            Instant::now() < deadline,
            "timeout waiting mock server ports; stderr: {}",
            std::fs::read_to_string(&server_stderr_path).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    let _server = server;

    let bin = env!("CARGO_BIN_EXE_unleash");
    let aifm_origin = format!("https://127.0.0.1:{mtls_port}");
    let pair_dir = dir.path().join("hector-pair-dir");
    let intent_file = dir.path().join("hector-intent.secret");
    std::fs::write(&intent_file, b"secret-pairing-intent-999\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&intent_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    // 1. unleash worker pair (--hector-intent-file en 0600, jamais en argv)
    let pair_out = Command::new(bin)
        .args(["--json", "worker", "pair", "--hector-intent-file"])
        .arg(&intent_file)
        .args([
            "--endpoint",
            &format!("https://127.0.0.1:{pair_port}"),
            "--state-dir",
        ])
        .arg(&pair_dir)
        .arg("--ca-pem")
        .arg(&ca_crt)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(
        pair_out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&pair_out.stderr)
    );
    let pair_stdout = String::from_utf8(pair_out.stdout).unwrap();
    assert!(!pair_stdout.contains("secret-pairing-intent-999"));
    assert!(!pair_stdout.contains("PRIVATE KEY"));
    let pair_json: Value = serde_json::from_str(&pair_stdout).unwrap();
    assert_eq!(pair_json["status"], "paired");
    assert_eq!(pair_json["allow_external"], false);
    assert_eq!(pair_json["model_policy"], "local_only");
    assert_eq!(pair_json["listening_ports_opened"], 0);
    let paired_identity: Value = serde_json::from_str(
        &std::fs::read_to_string(pair_dir.join("paired-identity.json")).unwrap(),
    )
    .unwrap();
    let paired_ca_crt = PathBuf::from(paired_identity["server_ca_pem_path"].as_str().unwrap());
    let paired_cli_crt = PathBuf::from(paired_identity["client_cert_pem_path"].as_str().unwrap());
    let paired_cli_key = PathBuf::from(paired_identity["client_key_pem_path"].as_str().unwrap());
    assert_eq!(
        std::fs::symlink_metadata(&paired_cli_key)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );

    // CDX-UNL-030 : réutiliser directement l'identité mTLS issue de `unleash worker pair`
    // (CA, certificat client et clé privée) pour piloter les runs CLI ultérieurs.
    let write_cfg = |filename: &str, m: Uuid, a: Uuid, state_name: &str| -> PathBuf {
        let p = dir.path().join(filename);
        let cfg = json!({
            "schema_version": "unleash.aifm-bootstrap-config.v2",
            "base_url": aifm_origin,
            "server_ca_pem_path": paired_ca_crt,
            "client_cert_pem_path": paired_cli_crt,
            "client_key_pem_path": paired_cli_key,
            "bearer_token_path": bearer_path,
            "allowed_bootstrap_origins": [aifm_origin],
            "expected_installation_id": inst_id.hyphenated().to_string(),
            "expected_policy_digest": policy_digest,
            "expected_image_digest": image_digest,
            "unleash_revision": UNLEASH_REVISION,
            "mission_id": m.hyphenated().to_string(),
            "attempt_id": a.hyphenated().to_string(),
            "rendezvous_dir": ipc.rendezvous_dir,
            "data_root": ipc.data_root,
            "state_file_path": dir.path().join(state_name),
            "min_free_bytes": 1024,
            "allow_external": false,
            "model_policy": "local_only"
        });
        std::fs::write(&p, serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();
        p
    };

    // 2. unleash worker run --artifact-file (> 32 KiB) & refus pré-réseau --requires-external-llm
    let cfg_art = write_cfg("cfg-art.json", m_art, a_art, "state-art.json");
    let big_art_path = dir.path().join("artifact-66k.bin");
    std::fs::write(&big_art_path, vec![b'B'; 66 * 1024]).unwrap();

    let audit_before: Value = serde_json::from_slice(&std::fs::read(&audit_file).unwrap()).unwrap();
    let reqs_before = audit_before["requests"].as_array().unwrap().len();

    let cloud_refused = Command::new(bin)
        .args(["--json", "worker", "run", "--aifm-config"])
        .arg(&cfg_art)
        .arg("--artifact-file")
        .arg(&big_art_path)
        .arg("--requires-external-llm")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(cloud_refused.status.code(), Some(2));
    let audit_after: Value = serde_json::from_slice(&std::fs::read(&audit_file).unwrap()).unwrap();
    assert_eq!(
        audit_after["requests"].as_array().unwrap().len(),
        reqs_before,
        "allow_external=false + --requires-external-llm ne doit émettre aucune requête HTTP"
    );

    let art_ok = Command::new(bin)
        .args(["--json", "worker", "run", "--aifm-config"])
        .arg(&cfg_art)
        .arg("--artifact-file")
        .arg(&big_art_path)
        .args(["--artifact-content-type", "text/plain"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(
        art_ok.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&art_ok.stderr)
    );
    let art_json: Value = serde_json::from_slice(&art_ok.stdout).unwrap();
    assert_eq!(art_json["status"], "completed");
    assert_eq!(art_json["mission_kind"], "web_research");
    assert_eq!(art_json["artifacts"][0]["byte_length"], 66 * 1024);

    // 3. Pod 1 require_approval -> waiting_human_approval, exit code 0!
    let cfg_pod1 = write_cfg("cfg-pod1.json", m_ckpt, a_pod1, "state-pod1.json");
    let action_id = Uuid::new_v4();
    let action_canonical_digest = canonical_sha256(&json!({
        "verb": "connector.send_email",
        "recipient": "ops@example.invalid"
    }));
    let step_action_path = dir.path().join("require-approval.json");
    std::fs::write(
        &step_action_path,
        serde_json::to_vec(&json!({
            "decision": "require_approval",
            "approval_request_id": "appr_v1_0123456789abcdef0123456789abcdef",
            "action_id": action_id.hyphenated().to_string(),
            "previous_evaluation_id": "eval_cli_phase1_001",
            "action_canonical_digest": action_canonical_digest,
            "guard_approval_digest": format!("sha256:{}", "8".repeat(64)),
            "approval_expires_at": 1_900_000_000_i64,
            "connector_id": "erp-mail",
            "step_id": "send_email",
            "action_verb": "connector.send_email",
            "target_scope": "mail:ops@example.invalid",
            "action_payload": { "recipient": "ops@example.invalid", "subject": "CLI v2" }
        }))
        .unwrap(),
    )
    .unwrap();
    let pod1_out = Command::new(bin)
        .args(["--json", "worker", "run", "--aifm-config"])
        .arg(&cfg_pod1)
        .arg("--step-action-file")
        .arg(&step_action_path)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(
        pod1_out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&pod1_out.stderr)
    );
    let pod1_json: Value = serde_json::from_slice(&pod1_out.stdout).unwrap();
    assert_eq!(pod1_json["status"], "waiting_human_approval");
    assert_eq!(pod1_json["external_effects_executed"], 0);
    let ckpt_digest = pod1_json["checkpoint_digest"].as_str().unwrap().to_owned();

    // 4. Pod 2 : tentative de détournement --connector-id crm refusée fail-closed (exit 6, nonce intact),
    // puis Pod 2 confirmant --connector-id erp-mail -> executed (exit 0), puis second appel refusé (exit 7)!
    let cfg_pod2_ok = write_cfg("cfg-pod2-ok.json", m_ckpt, a_pod2_ok, "state-pod2-ok.json");
    let pod2_wrong_conn = Command::new(bin)
        .args(["--json", "worker", "resume", "--aifm-config"])
        .arg(&cfg_pod2_ok)
        .args(["--checkpoint-digest", &ckpt_digest, "--connector-id", "crm"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(
        pod2_wrong_conn.status.code(),
        Some(6),
        "divergent --connector-id MUST fail closed with exit 6 (stdout={}, stderr={})",
        String::from_utf8_lossy(&pod2_wrong_conn.stdout),
        String::from_utf8_lossy(&pod2_wrong_conn.stderr)
    );
    let pod2_ok = Command::new(bin)
        .args(["--json", "worker", "resume", "--aifm-config"])
        .arg(&cfg_pod2_ok)
        .args([
            "--checkpoint-digest",
            &ckpt_digest,
            "--connector-id",
            "erp-mail",
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(
        pod2_ok.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&pod2_ok.stderr)
    );
    let pod2_ok_json: Value = serde_json::from_slice(&pod2_ok.stdout).unwrap();
    assert_eq!(pod2_ok_json["status"], "executed");
    assert_eq!(pod2_ok_json["external_effects_executed"], 1);

    let pod2_dup = Command::new(bin)
        .args(["--json", "worker", "resume", "--aifm-config"])
        .arg(&cfg_pod2_ok)
        .args(["--checkpoint-digest", &ckpt_digest])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(pod2_dup.status.code(), Some(7));

    // 5. Pod 2 TCP drop sur Tool Proxy -> exit 7 (`UncertainStartState`)!
    let cfg_pod2_drop = write_cfg(
        "cfg-pod2-drop.json",
        m_ckpt,
        a_pod2_drop,
        "state-pod2-drop.json",
    );
    let pod2_drop = Command::new(bin)
        .args(["--json", "worker", "resume", "--aifm-config"])
        .arg(&cfg_pod2_drop)
        .args(["--checkpoint-digest", &ckpt_digest])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(
        pod2_drop.status.code(),
        Some(7),
        "{}",
        String::from_utf8_lossy(&pod2_drop.stderr)
    );

    // 6. Pod 2 denied (HTTP 403 APPROVAL_DENIED_OR_REVOKED) -> 0 effet externe, exit 0!
    let cfg_pod2_denied = write_cfg(
        "cfg-pod2-denied.json",
        m_ckpt,
        a_pod2_denied,
        "state-pod2-denied.json",
    );
    let pod2_denied = Command::new(bin)
        .args(["--json", "worker", "resume", "--aifm-config"])
        .arg(&cfg_pod2_denied)
        .args(["--checkpoint-digest", &ckpt_digest])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(
        pod2_denied.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&pod2_denied.stderr)
    );
    let pod2_denied_json: Value = serde_json::from_slice(&pod2_denied.stdout).unwrap();
    assert_eq!(pod2_denied_json["status"], "denied_or_revoked");
    assert_eq!(
        pod2_denied_json["rejection_code"],
        "APPROVAL_DENIED_OR_REVOKED"
    );
    assert_eq!(pod2_denied_json["external_effects_executed"], 0);

    // 7. AUD-UNL-002 CLI: commit_review avec run local failed + --run-observe-timeout-ms -> échec non-nul + RUN_FAILED
    let cfg_rev_fail = write_cfg(
        "cfg-rev-fail.json",
        m_rev_fail,
        a_rev_fail,
        "state-rev-fail.json",
    );
    let review_md_path = dir.path().join("review-report.md");
    std::fs::write(
        &review_md_path,
        b"# Review\n\nShould not submit on failed local run.\n",
    )
    .unwrap();
    let rev_fail_out = Command::new(bin)
        .args(["--json", "worker", "run", "--aifm-config"])
        .arg(&cfg_rev_fail)
        .arg("--review-report-file")
        .arg(&review_md_path)
        .args(["--run-observe-timeout-ms", "500"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        !rev_fail_out.status.success(),
        "AUD-UNL-002: CLI commit_review with failed local run MUST exit non-zero"
    );

    let final_audit: Value = serde_json::from_slice(&std::fs::read(&audit_file).unwrap()).unwrap();
    // Exactement 2 appels Tool Proxy au total (pod2_ok + pod2_drop) — 0 sur pair, 0 sur pod1, 0 sur dup, 0 sur denied.
    assert_eq!(final_audit["tool_proxy_calls"], 2);
    assert!(final_audit["v2_headers_verified"].as_u64().unwrap() >= 10);
    let m_rev_fail_str = m_rev_fail.hyphenated().to_string();
    let events = final_audit["events"].as_array().unwrap();
    assert!(
        events.iter().any(|e| {
            e["mission_id"] == m_rev_fail_str
                && e["event_kind"] == "RUN_FAILED"
                && e["status"] == "failed"
        }),
        "CLI failed CommitReview must emit RUN_FAILED event: {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|e| e["mission_id"] == m_rev_fail_str && e["event_kind"] == "RUN_COMPLETED"),
        "CLI failed CommitReview must NEVER emit RUN_COMPLETED: {events:?}"
    );
}

#[test]
fn opus_027_worker_mission_executes_initial_and_resume_end_to_end() {
    let dir = local_test_dir("cli-worker-mission-opus027").unwrap();
    let ipc = CliMockDaemon::start();
    let (ca_crt, srv_crt, srv_key, cli_crt, cli_key) = generate_certs(dir.path());
    let bearer_path = dir.path().join("bearer-token");

    let tenant_id = Uuid::new_v4();
    let inst_id = Uuid::new_v4();
    let publisher = Uuid::new_v4();
    let project_id = Uuid::new_v4();
    let policy_digest = format!("sha256:{}", "a".repeat(64));
    let image_digest = format!("sha256:{}", "b".repeat(64));

    let m_init = Uuid::new_v4();
    let a_init = Uuid::new_v4();
    let m_res = Uuid::new_v4();
    let a_pod1 = Uuid::new_v4();
    let a_pod2 = Uuid::new_v4();

    let server_conf_path = dir.path().join("server-conf.json");
    let ports_file = dir.path().join("ports.json");
    let audit_file = dir.path().join("audit.json");
    let script_path = dir.path().join("mock_aifm.py");
    std::fs::write(&script_path, PYTHON_MOCK_SERVER).unwrap();

    let missions_map = json!({
        format!("{}:{}", m_init.hyphenated(), a_init.hyphenated()): {
            "mission_id": m_init.hyphenated().to_string(),
            "attempt_id": a_init.hyphenated().to_string(),
            "project_id": project_id.hyphenated().to_string(),
            "run_id": Uuid::new_v4().hyphenated().to_string(),
            "admission_id": Uuid::new_v4().hyphenated().to_string(),
            "mission_kind": "workflow_run",
            "allow_external": false,
            "model_policy": "local_only"
        },
        format!("{}:{}", m_res.hyphenated(), a_pod1.hyphenated()): {
            "mission_id": m_res.hyphenated().to_string(),
            "attempt_id": a_pod1.hyphenated().to_string(),
            "project_id": project_id.hyphenated().to_string(),
            "run_id": Uuid::new_v4().hyphenated().to_string(),
            "admission_id": Uuid::new_v4().hyphenated().to_string(),
            "mission_kind": "workflow_run",
            "allow_external": false,
            "model_policy": "local_only"
        },
        format!("{}:{}", m_res.hyphenated(), a_pod2.hyphenated()): {
            "mission_id": m_res.hyphenated().to_string(),
            "attempt_id": a_pod2.hyphenated().to_string(),
            "project_id": project_id.hyphenated().to_string(),
            "run_id": Uuid::new_v4().hyphenated().to_string(),
            "admission_id": Uuid::new_v4().hyphenated().to_string(),
            "mission_kind": "workflow_run",
            "approval_id": Uuid::new_v4().hyphenated().to_string(),
            "decision": "approved"
        }
    });
    std::fs::write(
        &server_conf_path,
        serde_json::to_vec(&json!({
            "tenant_id": tenant_id.hyphenated().to_string(),
            "installation_id": inst_id.hyphenated().to_string(),
            "publisher": publisher.hyphenated().to_string(),
            "policy_digest": policy_digest,
            "image_digest": image_digest,
            "workflow": FIXTURE_WORKFLOW,
            "missions": missions_map,
        }))
        .unwrap(),
    )
    .unwrap();

    let server_stderr_path = dir.path().join("mock-server-stderr.log");
    let server_stderr = std::fs::File::create(&server_stderr_path).unwrap();
    let mut server = OwnedChild::new(
        Command::new("python3")
            .arg(&script_path)
            .arg(&server_conf_path)
            .arg(&ports_file)
            .arg(&audit_file)
            .arg(&ca_crt)
            .arg(&srv_crt)
            .arg(&srv_key)
            .arg(&cli_crt)
            .arg(&cli_key)
            .stdout(Stdio::null())
            .stderr(Stdio::from(server_stderr))
            .spawn()
            .expect("spawn python TLS mock server"),
    );

    let deadline = Instant::now() + Duration::from_secs(20);
    let mtls_port = loop {
        if ports_file.exists() {
            let ports: Value =
                serde_json::from_slice(&std::fs::read(&ports_file).unwrap()).unwrap();
            break ports["mtls_port"].as_u64().unwrap();
        }
        if let Some(status) = server.try_wait().unwrap() {
            let stderr_text = std::fs::read_to_string(&server_stderr_path).unwrap_or_default();
            panic!("python TLS mock server exited early ({status}): {stderr_text}");
        }
        assert!(
            Instant::now() < deadline,
            "timeout waiting mock server ports"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    let _server = server;

    let fake_daemon = dir.path().join("fake-unleashd.sh");
    std::fs::write(
        &fake_daemon,
        "#!/bin/sh\nprintf '{\"socket_path\":\"%s\"}\\n' \"$MOCK_SOCKET\"\nexec sleep 600\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake_daemon, PermissionsExt::from_mode(0o755)).unwrap();

    let bin = env!("CARGO_BIN_EXE_unleash");
    let aifm_origin = format!("https://127.0.0.1:{mtls_port}");
    let mock_socket = ipc.rendezvous_dir.join("daemon.sock");

    // 1. Mode `initial` : contrat AIGUARD_* complet -> status=completed, ordre C12 strict, 0 checkpoint.
    let state_init = dir.path().join("mission-initial");
    let init_out = Command::new(bin)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir.path())
        .env("TMPDIR", dir.path())
        .env("MOCK_SOCKET", &mock_socket)
        .env("UNLEASH_DAEMON_BIN", &fake_daemon)
        .env("UNLEASH_GIT_REVISION", UNLEASH_REVISION)
        .env("AIGUARD_EXECUTION_MODE", "initial")
        .env("AIGUARD_MISSION_ID", m_init.hyphenated().to_string())
        .env("AIGUARD_ATTEMPT_ID", a_init.hyphenated().to_string())
        .env("AIGUARD_TENANT_ID", tenant_id.hyphenated().to_string())
        .env("AIGUARD_INSTALLATION_ID", inst_id.hyphenated().to_string())
        .env("AIGUARD_C12_BASE_URL", &aifm_origin)
        .env("AIGUARD_WORKER_EGRESS_MODE", "c12-only")
        .env("AIGUARD_ACTIVE_DEADLINE_SECONDS", "70")
        .env("AIGUARD_WORKER_MTLS_CA_PATH", &ca_crt)
        .env("AIGUARD_WORKER_MTLS_CERT_PATH", &cli_crt)
        .env("AIGUARD_WORKER_MTLS_KEY_PATH", &cli_key)
        .env("AIGUARD_BEARER_TOKEN_PATH", &bearer_path)
        .env("AIGUARD_POLICY_DIGEST", &policy_digest)
        .env("AIGUARD_IMAGE_DIGEST", &image_digest)
        .env("AIGUARD_POD_UID", "pod-uid-mission-initial-01")
        .args(["worker", "mission", "--json", "--state-dir"])
        .arg(&state_init)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(
        init_out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );
    let init_json: Value = serde_json::from_slice(&init_out.stdout).unwrap();
    assert_eq!(init_json["status"], "completed");

    let audit_after_init: Value =
        serde_json::from_slice(&std::fs::read(&audit_file).unwrap()).unwrap();
    let reqs: Vec<&str> = audit_after_init["requests"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let fetch_pos = reqs
        .iter()
        .position(|p| *p == "/internal/v1/worker-missions/fetch")
        .expect("fetch");
    let ack_pos = reqs
        .iter()
        .position(|p| *p == "/internal/v1/worker-missions/acknowledge")
        .expect("acknowledge");
    let claim_pos = reqs
        .iter()
        .position(|p| *p == "/internal/v1/worker-missions/claim-start")
        .expect("claim-start");
    let event_pos = reqs
        .iter()
        .position(|p| *p == "/internal/v1/worker-missions/events")
        .expect("events");
    assert!(
        fetch_pos < ack_pos && ack_pos < claim_pos && claim_pos < event_pos,
        "ordre C12 inattendu : {reqs:?}"
    );
    assert!(
        !reqs.contains(&"/internal/v1/worker-missions/checkpoint"),
        "aucun checkpoint attendu en initial : {reqs:?}"
    );
    let init_events = audit_after_init["events"].as_array().unwrap();
    assert!(
        init_events.iter().any(|e| {
            e["mission_id"] == m_init.hyphenated().to_string()
                && e["step_id"] == "guard_mode"
                && e["status"] == "broker_only"
        }),
        "posture BrokerOnly doit être journalisée dans /events : {init_events:?}"
    );
    assert!(
        init_events.iter().any(|e| {
            e["mission_id"] == m_init.hyphenated().to_string() && e["event_kind"] == "RUN_COMPLETED"
        }),
        "RUN_COMPLETED attendu en initial : {init_events:?}"
    );

    // 2. Amorcer un checkpoint sur le mock C12 pour exercer `unleash worker mission` en mode `resume`.
    let cfg_pod1_path = dir.path().join("cfg-pod1-opus027.json");
    std::fs::write(
        &cfg_pod1_path,
        serde_json::to_vec_pretty(&json!({
            "schema_version": "unleash.aifm-bootstrap-config.v2",
            "base_url": aifm_origin,
            "server_ca_pem_path": ca_crt,
            "client_cert_pem_path": cli_crt,
            "client_key_pem_path": cli_key,
            "bearer_token_path": bearer_path,
            "allowed_bootstrap_origins": [aifm_origin],
            "expected_installation_id": inst_id.hyphenated().to_string(),
            "expected_policy_digest": policy_digest,
            "expected_image_digest": image_digest,
            "unleash_revision": UNLEASH_REVISION,
            "mission_id": m_res.hyphenated().to_string(),
            "attempt_id": a_pod1.hyphenated().to_string(),
            "rendezvous_dir": ipc.rendezvous_dir,
            "data_root": ipc.data_root,
            "state_file_path": dir.path().join("state-pod1-opus027.json"),
            "min_free_bytes": 1024,
            "allow_external": false,
            "model_policy": "local_only"
        }))
        .unwrap(),
    )
    .unwrap();
    let action_id = Uuid::new_v4();
    let action_canonical_digest = canonical_sha256(&json!({
        "verb": "connector.send_email",
        "recipient": "ops@example.invalid"
    }));
    let step_action_path = dir.path().join("require-approval-opus027.json");
    std::fs::write(
        &step_action_path,
        serde_json::to_vec(&json!({
            "decision": "require_approval",
            "approval_request_id": "appr_v1_0123456789abcdef0123456789abcdef",
            "action_id": action_id.hyphenated().to_string(),
            "previous_evaluation_id": "eval_opus027_phase1_001",
            "action_canonical_digest": action_canonical_digest,
            "guard_approval_digest": format!("sha256:{}", "8".repeat(64)),
            "approval_expires_at": 1_900_000_000_i64,
            "connector_id": "erp-mail",
            "step_id": "send_email",
            "action_verb": "connector.send_email",
            "target_scope": "mail:ops@example.invalid",
            "action_payload": { "recipient": "ops@example.invalid", "subject": "OPUS-027" }
        }))
        .unwrap(),
    )
    .unwrap();
    let pod1_out = Command::new(bin)
        .args(["--json", "worker", "run", "--aifm-config"])
        .arg(&cfg_pod1_path)
        .arg("--step-action-file")
        .arg(&step_action_path)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(
        pod1_out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&pod1_out.stderr)
    );
    let pod1_json: Value = serde_json::from_slice(&pod1_out.stdout).unwrap();
    let ckpt_digest = pod1_json["checkpoint_digest"].as_str().unwrap().to_owned();

    // 3. Mode `resume` : premier lancement -> code 0, 1 appel Tool Proxy C15 ; rejeu -> code 7.
    let state_resume = dir.path().join("mission-resume");
    let run_resume_mission = || {
        Command::new(bin)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", dir.path())
            .env("TMPDIR", dir.path())
            .env("MOCK_SOCKET", &mock_socket)
            .env("UNLEASH_DAEMON_BIN", &fake_daemon)
            .env("UNLEASH_GIT_REVISION", UNLEASH_REVISION)
            .env("AIGUARD_EXECUTION_MODE", "resume")
            .env("AIGUARD_MISSION_ID", m_res.hyphenated().to_string())
            .env("AIGUARD_ATTEMPT_ID", a_pod2.hyphenated().to_string())
            .env("AIGUARD_TENANT_ID", tenant_id.hyphenated().to_string())
            .env("AIGUARD_INSTALLATION_ID", inst_id.hyphenated().to_string())
            .env("AIGUARD_C12_BASE_URL", &aifm_origin)
            .env("AIGUARD_WORKER_EGRESS_MODE", "c12-only")
            .env("AIGUARD_ACTIVE_DEADLINE_SECONDS", "70")
            .env("AIGUARD_WORKER_MTLS_CA_PATH", &ca_crt)
            .env("AIGUARD_WORKER_MTLS_CERT_PATH", &cli_crt)
            .env("AIGUARD_WORKER_MTLS_KEY_PATH", &cli_key)
            .env("AIGUARD_BEARER_TOKEN_PATH", &bearer_path)
            .env("AIGUARD_POLICY_DIGEST", &policy_digest)
            .env("AIGUARD_IMAGE_DIGEST", &image_digest)
            .env("AIGUARD_POD_UID", "pod-uid-mission-resume-02")
            .env("AIGUARD_CHECKPOINT_SHA256", &ckpt_digest)
            .args(["worker", "mission", "--json", "--state-dir"])
            .arg(&state_resume)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };

    let res_ok = run_resume_mission();
    assert_eq!(
        res_ok.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&res_ok.stderr)
    );
    let res_json: Value = serde_json::from_slice(&res_ok.stdout).unwrap();
    assert_eq!(res_json["status"], "executed");
    assert_eq!(res_json["external_effects_executed"], 1);

    let res_replay = run_resume_mission();
    assert_eq!(
        res_replay.status.code(),
        Some(7),
        "un second lancement resume doit sortir en 7 : {}",
        String::from_utf8_lossy(&res_replay.stderr)
    );

    let final_audit: Value = serde_json::from_slice(&std::fs::read(&audit_file).unwrap()).unwrap();
    assert_eq!(
        final_audit["tool_proxy_calls"], 1,
        "le Tool Proxy C15 ne doit être appelé qu'une seule fois : {final_audit:?}"
    );
}

// SPDX-License-Identifier: Apache-2.0
//! Audit W3B (`SEC-003` + `SEC-001`) : E2E AI-Guard HTTP/HMAC dans les exécuteurs du daemon,
//! `ReadGuardHealth` / `ReadPolicySummary`, `ResolveActionApproval` après `RequireApproval`,
//! masquage des canaris terminal (`canaries.secret`), rédaction des arguments CLI en `SQLite` et
//! validation `canaries_secret_path`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::indexing_slicing
)]

use rusqlite::{Connection, OpenFlags};
use secrecy::SecretString;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use unleash_action_broker::GuardConstraint;
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::terminal_host_launcher::{PackagedTerminalHostLauncher, TerminalHostLauncher};
use unleash_daemon::{DaemonConfig, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{
    AuthorityGeneration, CommandId, MissionId, ProjectId, RequestId, Revision, SecretRef,
    TerminalId,
};
use unleash_guard_adapter::wire::{
    GuardEvaluateResponseV1_1, ReasonEntryV1_1, WireCapabilitiesResponse,
};
use unleash_guard_adapter::{
    APPROVAL_V1_PROFILE_ID, CONTRACT_VERSION_V1_1, GuardEvaluateResponse, GuardHealthResponse,
    WireGuardDecision, WireHealthStatus,
};
use unleash_platform::keyring::{KeyringPort as _, LocalSecureKeyring};
use unleash_platform::read_private_file_to_string;
use unleash_process_host::{
    HostBootstrapSpec, OsIsolationBackendProbe, OsProcessInspector, ProcessHostServer,
    configure_setsid_pre_exec,
};
use unleash_protocol::{
    ClientKind, CommandEnvelope, ErrorCode, ProtocolVersion, QueryEnvelope, ReceiptState,
};
use unleash_testkit::local_test_dir;

fn obj(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => panic!("JSON object expected"),
    }
}

#[derive(Clone)]
enum MockGuardDecision {
    Allow {
        constraints: Vec<GuardConstraint>,
        expires_at_ms: Option<i64>,
    },
    Deny {
        reason_code: String,
        reason_message: String,
    },
    RequireApproval {
        approval_scope: String,
        reason_message: String,
    },
    Stall {
        delay: Duration,
    },
}

struct MockGuardServer {
    addr: String,
    decision: Mutex<MockGuardDecision>,
    health_status: Mutex<WireHealthStatus>,
    bearer_expected: Mutex<Option<String>>,
    hmac_key: Mutex<Option<Vec<u8>>>,
    seen_evals: AtomicUsize,
    seen_health: AtomicUsize,
    deny_phase2: AtomicBool,
    online: AtomicBool,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Drop for MockGuardServer {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.task.lock()
            && let Some(handle) = guard.take()
        {
            handle.abort();
        }
    }
}

impl MockGuardServer {
    async fn start(
        initial_decision: MockGuardDecision,
        bearer_expected: Option<&str>,
        hmac_key: Option<&[u8]>,
    ) -> Arc<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Self {
            addr,
            decision: Mutex::new(initial_decision),
            health_status: Mutex::new(WireHealthStatus::Healthy),
            bearer_expected: Mutex::new(bearer_expected.map(str::to_owned)),
            hmac_key: Mutex::new(hmac_key.map(<[u8]>::to_vec)),
            seen_evals: AtomicUsize::new(0),
            seen_health: AtomicUsize::new(0),
            deny_phase2: AtomicBool::new(false),
            online: AtomicBool::new(true),
            task: Mutex::new(None),
        });
        let server_state = Arc::clone(&state);
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                if !server_state.online.load(Ordering::SeqCst) {
                    drop(sock);
                    continue;
                }
                let st = Arc::clone(&server_state);
                tokio::spawn(async move {
                    let mut buf = Vec::with_capacity(4096);
                    let mut tmp = [0_u8; 2048];
                    let header_end = loop {
                        let Ok(n) = sock.read(&mut tmp).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
                    let mut lines = head.split("\r\n");
                    let request_line = lines.next().unwrap_or("");
                    let mut req_parts = request_line.split_whitespace();
                    let method = req_parts.next().unwrap_or("");
                    let path = req_parts.next().unwrap_or("");
                    let mut headers = BTreeMap::new();
                    for line in lines {
                        if let Some((k, v)) = line.split_once(':') {
                            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
                        }
                    }
                    let content_len: usize = headers
                        .get("content-length")
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(0);
                    while buf.len() < header_end + content_len {
                        let Ok(n) = sock.read(&mut tmp).await else {
                            return;
                        };
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body = &buf[header_end..buf.len().min(header_end + content_len)];

                    let bearer_expected_opt = st.bearer_expected.lock().unwrap().clone();
                    if let Some(expected_bearer) = bearer_expected_opt.as_deref() {
                        let got = headers.get("authorization").map(String::as_str);
                        let want = format!("Bearer {expected_bearer}");
                        if got != Some(want.as_str()) {
                            let resp = b"HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                            let _ = sock.write_all(resp).await;
                            return;
                        }
                    }

                    let req_id = headers
                        .get("x-unleash-request-id")
                        .cloned()
                        .unwrap_or_else(|| String::from("req-fallback"));

                    if method == "GET" && path == "/v1/capabilities" {
                        let now_ms = chrono::Utc::now().timestamp_millis();
                        let mut caps_dto = WireCapabilitiesResponse {
                            schema_version: String::from("unleash.guard.v1"),
                            protocol_version: String::from("unleash.guard_port.v1"),
                            contract_versions: vec![
                                String::from("unleash.guard.v1"),
                                String::from(CONTRACT_VERSION_V1_1),
                            ],
                            mapping_profiles: vec![
                                String::from("unleash.guard_mapping.none_accepted.v1"),
                                String::from(APPROVAL_V1_PROFILE_ID),
                            ],
                            default_mapping_profile: String::from(
                                "unleash.guard_mapping.none_accepted.v1",
                            ),
                            supports_revocation: true,
                            supports_suspend_resume: false,
                            supports_execute_authorized_action: false,
                            supports_remote_approval: true,
                            supports_remote_policy_write: false,
                            supports_policy_summary: true,
                            supports_audit_reference: true,
                            supported_obligations: Vec::new(),
                            supported_effect_classes: vec![
                                String::from("local_write"),
                                String::from("process_exec"),
                            ],
                            max_timeout_ms: 60_000,
                            recommended_timeout_ms: 5_000,
                            checked_at_ms: now_ms,
                            signature_sha256: None,
                        };
                        let hmac_key_opt = st.hmac_key.lock().unwrap().clone();
                        if let Some(key_bytes) = hmac_key_opt.as_deref() {
                            caps_dto.sign_hmac(key_bytes).unwrap();
                        }
                        let payload = serde_json::to_vec(&caps_dto).unwrap();
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            payload.len()
                        );
                        let _ = sock.write_all(header.as_bytes()).await;
                        let _ = sock.write_all(&payload).await;
                        return;
                    }

                    if method == "GET" && path == "/v1/health" {
                        st.seen_health.fetch_add(1, Ordering::SeqCst);
                        let hs = *st.health_status.lock().unwrap();
                        let now_ms = chrono::Utc::now().timestamp_millis();
                        let mut resp_dto = GuardHealthResponse {
                            schema_version: String::from("unleash.guard.v1"),
                            status: hs,
                            contract_version: String::from("unleash.guard.v1"),
                            policy_version: String::from("1"),
                            checked_at_ms: now_ms,
                            signature_sha256: None,
                        };
                        let hmac_key_opt = st.hmac_key.lock().unwrap().clone();
                        if let Some(key_bytes) = hmac_key_opt.as_deref() {
                            resp_dto.sign_hmac(key_bytes).unwrap();
                        }
                        let payload = serde_json::to_vec(&resp_dto).unwrap();
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            payload.len()
                        );
                        let _ = sock.write_all(header.as_bytes()).await;
                        let _ = sock.write_all(&payload).await;
                        return;
                    }

                    if method == "POST" && path == "/v1/evaluate" {
                        let eval_idx = st.seen_evals.fetch_add(1, Ordering::SeqCst) + 1;
                        let req_json: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
                        let body_req_id = req_json
                            .get("request_id")
                            .and_then(Value::as_str)
                            .map_or(req_id, str::to_owned);
                        let schema_v = req_json
                            .get("schema_version")
                            .and_then(Value::as_str)
                            .unwrap_or("unleash.guard.v1");
                        let auth_eval_id = req_json
                            .get("authorization_evaluation_id")
                            .and_then(Value::as_str)
                            .unwrap_or("auth-eval-w3b")
                            .to_owned();
                        let dec = st.decision.lock().unwrap().clone();
                        let hmac_key_opt = st.hmac_key.lock().unwrap().clone();
                        let payload = if let MockGuardDecision::Stall { delay } = dec {
                            tokio::time::sleep(delay).await;
                            let _ = sock.shutdown().await;
                            return;
                        } else if schema_v == CONTRACT_VERSION_V1_1 {
                            let (
                                decision,
                                evaluation_id,
                                reason_code,
                                reason_message,
                                expires_at_ms,
                                constraints,
                            ) = if let Some(approval) = req_json
                                .get("approval_resolution")
                                .filter(|v| v.is_object())
                            {
                                let approved = !st.deny_phase2.load(Ordering::SeqCst)
                                    && approval.get("decision").and_then(Value::as_str)
                                        == Some("approved");
                                if approved {
                                    (
                                        WireGuardDecision::Allow,
                                        format!("eval-allow-p2-{eval_idx}"),
                                        String::from("OK"),
                                        String::from("approved phase 2 by mock guard"),
                                        Some(chrono::Utc::now().timestamp_millis() + 60_000),
                                        Vec::new(),
                                    )
                                } else {
                                    (
                                        WireGuardDecision::Deny,
                                        format!("eval-deny-p2-{eval_idx}"),
                                        String::from("APPROVAL_DENIED"),
                                        String::from("denied phase 2 by mock guard"),
                                        None,
                                        Vec::new(),
                                    )
                                }
                            } else {
                                match dec {
                                    MockGuardDecision::Allow {
                                        constraints,
                                        expires_at_ms,
                                    } => (
                                        WireGuardDecision::Allow,
                                        format!("eval-allow-{eval_idx}"),
                                        String::from("OK"),
                                        String::from("allowed by mock guard"),
                                        expires_at_ms.or_else(|| {
                                            Some(chrono::Utc::now().timestamp_millis() + 60_000)
                                        }),
                                        constraints,
                                    ),
                                    MockGuardDecision::Deny {
                                        reason_code,
                                        reason_message,
                                    } => (
                                        WireGuardDecision::Deny,
                                        format!("eval-deny-{eval_idx}"),
                                        reason_code,
                                        reason_message,
                                        None,
                                        Vec::new(),
                                    ),
                                    MockGuardDecision::RequireApproval {
                                        approval_scope,
                                        reason_message,
                                    } => (
                                        WireGuardDecision::RequireApproval,
                                        approval_scope,
                                        String::from("APPROVAL_REQUIRED"),
                                        reason_message,
                                        Some(chrono::Utc::now().timestamp_millis() + 120_000),
                                        Vec::new(),
                                    ),
                                    MockGuardDecision::Stall { .. } => unreachable!(),
                                }
                            };
                            let mut resp_dto = GuardEvaluateResponseV1_1 {
                                schema_version: String::from(CONTRACT_VERSION_V1_1),
                                request_id: body_req_id,
                                authorization_evaluation_id: auth_eval_id,
                                decision,
                                evaluation_id,
                                policy_version: String::from("1"),
                                policy_revision: 1,
                                reason_code: reason_code.clone(),
                                reason_message: reason_message.clone(),
                                reasons: vec![ReasonEntryV1_1 {
                                    code: reason_code,
                                    message: reason_message,
                                    source: String::from("policy"),
                                }],
                                expires_at_ms,
                                constraints,
                                audit_ref: format!("audit:mock-w3b:seq:{eval_idx}"),
                                request_hash: format!("sha256:{}", "a".repeat(64)),
                                signature_sha256: None,
                            };
                            if let Some(key_bytes) = hmac_key_opt.as_deref() {
                                resp_dto.sign_hmac(key_bytes).unwrap();
                            }
                            serde_json::to_vec(&resp_dto).unwrap()
                        } else {
                            let mut resp_dto = match dec {
                                MockGuardDecision::Stall { .. } => unreachable!(),
                                MockGuardDecision::Allow {
                                    constraints,
                                    expires_at_ms,
                                } => GuardEvaluateResponse {
                                    schema_version: String::from("unleash.guard.v1"),
                                    request_id: body_req_id,
                                    decision: WireGuardDecision::Allow,
                                    evaluation_id: format!("eval-allow-{eval_idx}"),
                                    policy_version: String::from("1"),
                                    reason_code: String::from("OK"),
                                    reason_message: String::from("allowed by mock guard"),
                                    expires_at_ms,
                                    constraints,
                                    signature_sha256: None,
                                },
                                MockGuardDecision::Deny {
                                    reason_code,
                                    reason_message,
                                } => GuardEvaluateResponse {
                                    schema_version: String::from("unleash.guard.v1"),
                                    request_id: body_req_id,
                                    decision: WireGuardDecision::Deny,
                                    evaluation_id: format!("eval-deny-{eval_idx}"),
                                    policy_version: String::from("1"),
                                    reason_code,
                                    reason_message,
                                    expires_at_ms: None,
                                    constraints: Vec::new(),
                                    signature_sha256: None,
                                },
                                MockGuardDecision::RequireApproval {
                                    approval_scope,
                                    reason_message,
                                } => GuardEvaluateResponse {
                                    schema_version: String::from("unleash.guard.v1"),
                                    request_id: body_req_id,
                                    decision: WireGuardDecision::RequireApproval,
                                    evaluation_id: approval_scope,
                                    policy_version: String::from("1"),
                                    reason_code: String::from("APPROVAL_REQUIRED"),
                                    reason_message,
                                    expires_at_ms: None,
                                    constraints: Vec::new(),
                                    signature_sha256: None,
                                },
                            };
                            if let Some(key_bytes) = hmac_key_opt.as_deref() {
                                resp_dto.sign_hmac(key_bytes).unwrap();
                            }
                            serde_json::to_vec(&resp_dto).unwrap()
                        };
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            payload.len()
                        );
                        let _ = sock.write_all(header.as_bytes()).await;
                        let _ = sock.write_all(&payload).await;
                        return;
                    }
                    let _ = sock
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                        .await;
                });
            }
        });
        *state.task.lock().unwrap() = Some(handle);
        state
    }
}

fn packaged_host_exists(bin_dir: &Path) -> bool {
    bin_dir.join("unleash-process-host").is_file()
}

fn ensure_packaged_host_executable() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("UNLEASH_TEST_PROCESS_HOST_BIN") {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    let current = std::env::current_exe().ok()?;
    let dir = current.parent()?;
    if packaged_host_exists(dir) {
        return Some(dir.join("unleash-process-host"));
    }
    dir.parent().and_then(|p| {
        if packaged_host_exists(p) {
            Some(p.join("unleash-process-host"))
        } else {
            None
        }
    })
}

const ENV_W3B_HOST_BOOTSTRAP: &str = "UNLEASH_W3B_HOST_BOOTSTRAP";

struct ExplicitHostLauncher {
    executable: Option<PathBuf>,
    spawned_pids: Arc<Mutex<Vec<u32>>>,
}

impl TerminalHostLauncher for ExplicitHostLauncher {
    fn spawn(&self, _executable: &Path, bootstrap: &Path) -> std::io::Result<std::process::Child> {
        let child = if let Some(ref exe) = self.executable {
            PackagedTerminalHostLauncher.spawn(exe, bootstrap)?
        } else {
            let self_exe = std::env::current_exe()?;
            let mut command = std::process::Command::new(self_exe);
            command
                .args([
                    "--ignored",
                    "--exact",
                    "w3b_fixture::w3b_process_host_driver",
                    "--nocapture",
                ])
                .env_clear()
                .env(ENV_W3B_HOST_BOOTSTRAP, bootstrap.as_os_str())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            configure_setsid_pre_exec(&mut command);
            command.spawn()?
        };
        if let Ok(mut guard) = self.spawned_pids.lock() {
            guard.push(child.id());
        }
        Ok(child)
    }
}

fn run_w3b_process_host_driver() {
    let Some(bootstrap_env) = std::env::var_os(ENV_W3B_HOST_BOOTSTRAP) else {
        return;
    };
    let bootstrap_path = PathBuf::from(bootstrap_env);
    let raw = read_private_file_to_string(&bootstrap_path)
        .unwrap()
        .expect("bootstrap file present");
    let spec = HostBootstrapSpec::decode(raw.as_bytes()).unwrap();
    let probe = OsIsolationBackendProbe::new();
    let server =
        ProcessHostServer::start(&spec, &probe, Box::new(OsProcessInspector), None).unwrap();
    server.serve_until_shutdown().unwrap();
}

mod w3b_fixture {
    #[test]
    #[ignore = "internal process host self-driver fallback executed by ExplicitHostLauncher"]
    fn w3b_process_host_driver() {
        super::run_w3b_process_host_driver();
    }
}

fn wait_for_process_exit(pid_text: &str, max_attempts: usize) -> bool {
    for _ in 0..max_attempts {
        let Ok(probe) = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", pid_text])
            .output()
        else {
            return true;
        };
        let stat = String::from_utf8_lossy(&probe.stdout);
        let trimmed = stat.trim();
        if trimmed.is_empty() || trimmed.starts_with('Z') {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    false
}

struct HostProcessDropGuard(Arc<Mutex<Vec<u32>>>);

impl Drop for HostProcessDropGuard {
    fn drop(&mut self) {
        let pids = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for pid in pids {
            let pid_text = pid.to_string();
            let Ok(out) = std::process::Command::new("ps")
                .args(["-o", "args=", "-p", &pid_text])
                .output()
            else {
                continue;
            };
            let args = String::from_utf8_lossy(&out.stdout);
            if args.contains("unleash-process-host") || args.contains("w3b_process_host_driver") {
                let _ = std::process::Command::new("kill")
                    .args(["-TERM", "--", &format!("-{pid}"), &pid_text])
                    .output();
                if !wait_for_process_exit(&pid_text, 20) {
                    let _ = std::process::Command::new("kill")
                        .args(["-KILL", "--", &format!("-{pid}"), &pid_text])
                        .output();
                    let _ = wait_for_process_exit(&pid_text, 20);
                }
            }
        }
    }
}

fn configure_terminal_env_cmd(
    generation: AuthorityGeneration,
    cmd_id: u128,
    expected_rev: u64,
) -> CommandEnvelope {
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(cmd_id),
        command_id: CommandId::from_u128(cmd_id),
        authority_generation: generation,
        actor_ref: None,
        project_id: None,
        aggregate_id: generation.as_uuid(),
        expected_revision: Revision::new(expected_rev),
        command_type: "SetSettings".into(),
        payload: obj(json!({
            "scope_kind": "user",
            "scope_id": "default",
            "patch": {
                "terminal_runtime": {
                    "schema_version": 1,
                    "profiles": [{
                        "profile_id": "audit-term",
                        "version": 1,
                        "variables": {"LANG": "C", "TERM": "xterm-256color"}
                    }],
                    "max_hosts": 4,
                    "max_processes": 4,
                    "max_ptys": 4,
                    "lease_ttl_ms": 60000
                }
            }
        })),
    }
}

async fn setup_project_and_mission(
    client: &mut UnleashClient,
    auth_gen: AuthorityGeneration,
    project: ProjectId,
    mission: MissionId,
    proj_root: &Path,
) {
    let canonical_root = proj_root.canonicalize().unwrap();
    let project_path = canonical_root.to_str().unwrap();
    let setup = [
        CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(91),
            command_id: CommandId::from_u128(91),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: project.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: String::from("CreateProject"),
            payload: obj(json!({"name": "Audit W3B", "weight": 1})),
        },
        CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(92),
            command_id: CommandId::from_u128(92),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: project.as_uuid(),
            expected_revision: Revision::new(1),
            command_type: String::from("ReviseProject"),
            payload: obj(json!({
                "name": "Audit W3B",
                "description": "",
                "weight": 1,
                "primary_root_path": project_path,
                "sources": [{"kind": "directory", "path_or_uri": project_path, "label": "fixture", "read_only": false}],
                "repositories": [],
                "settings_json": {}
            })),
        },
        CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(93),
            command_id: CommandId::from_u128(93),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: mission.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: String::from("AssignMission"),
            payload: Map::new(),
        },
    ];
    for cmd in &setup {
        client.send_command(cmd).await.unwrap();
    }
}

#[tokio::test]
async fn t_audit_w3b_sec003_guard_config_health_and_backup_enforcement() {
    let rdv = local_test_dir("w3b-guard-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("w3b-guard-data").unwrap();
    let data_dir = data.path().to_path_buf();

    let bearer = "canary-guard-bearer-w3b-01";
    let hmac_key = b"canary-guard-hmac-key-minimum-16bytes";
    let guard_srv = MockGuardServer::start(
        MockGuardDecision::Deny {
            reason_code: "POLICY_TEST_DENY".into(),
            reason_message: "explicit guard deny".into(),
        },
        Some(bearer),
        Some(hmac_key),
    )
    .await;

    let keyring = Arc::new(LocalSecureKeyring::new());
    let guard_sref = SecretRef::new("os-secret:ovpt-unleash/ai-guard-auth").unwrap();
    let combined_secret = serde_json::json!({
        "bearer_token": bearer,
        "hmac_key": std::str::from_utf8(hmac_key).unwrap(),
    })
    .to_string();
    keyring
        .store(&guard_sref, SecretString::from(combined_secret))
        .unwrap();

    // 1. Default DaemonConfig (`allow_loopback_http_guard = false`) MUST reject http:// endpoint
    {
        let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(DaemonConfig {
            data_root: Some(data_dir.clone()),
            rendezvous_dir: Some(rdv.path().to_path_buf()),
            provider_keyring: Arc::clone(&keyring) as Arc<_>,
            ..DaemonConfig::default()
        })
        .await
        .unwrap() else {
            panic!("daemon expected");
        };
        let mut client = UnleashClient::connect(ClientConfig::new(
            handle.socket_path().to_path_buf(),
            ClientKind::Cli,
            "w3b-test",
        ))
        .await
        .unwrap();
        let auth_gen = client.hello().authority_generation;
        let rej = client
            .send_command(&CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(10),
                command_id: CommandId::from_u128(10),
                authority_generation: auth_gen,
                actor_ref: None,
                project_id: None,
                aggregate_id: auth_gen.as_uuid(),
                expected_revision: Revision::INITIAL,
                command_type: "ConfigureGuard".into(),
                payload: obj(json!({"config": {
                    "config_id": "default",
                    "guard_mode": "guard_required",
                    "endpoint": guard_srv.addr,
                    "transport": "https_tls",
                    "secret_ref_id": null,
                    "evaluate_timeout_ms": 1500,
                    "health_check_interval_s": 30,
                    "decision_cache_max_age_s": 0,
                    "fallback_policy_ref": null,
                    "guard_mapping_profile": "none_accepted",
                    "reason": "must fail without allow_loopback_http_guard"
                }})),
            })
            .await;
        assert!(matches!(rej, Err(ClientError::Remote(e)) if e.code == ErrorCode::InvalidArgument));
        handle.shutdown_graceful("step1").await.unwrap();
    }

    // 2. Restart with `allow_loopback_http_guard: true` + register SecretReference
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data_dir.clone()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        provider_keyring: Arc::clone(&keyring) as Arc<_>,
        allow_loopback_http_guard: true,
        ..DaemonConfig::default()
    })
    .await
    .unwrap() else {
        panic!("daemon expected");
    };
    let mut client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "w3b-test",
    ))
    .await
    .unwrap();
    let auth_gen = client.hello().authority_generation;

    // Register SecretReference for AI-Guard credentials
    let sref_uuid = uuid::Uuid::from_u128(0x9001);
    let set_sref_rcpt = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(11),
            command_id: CommandId::from_u128(11),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: None,
            aggregate_id: sref_uuid,
            expected_revision: Revision::INITIAL,
            command_type: "SetSecretReference".into(),
            payload: obj(json!({
                "secret_ref_id": "guard-cred-01",
                "opaque_secret_ref": guard_sref.as_opaque_str(),
                "target_kind": "guard_config",
                "target_id": "default",
                "scope_kind": "user",
                "scope_id": "default",
                "reason": "ai_guard_http_auth"
            })),
        })
        .await
        .unwrap();
    assert_eq!(set_sref_rcpt.state, ReceiptState::Completed);

    // Reject unknown mapping profile
    let bad_prof = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(12),
            command_id: CommandId::from_u128(12),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: None,
            aggregate_id: auth_gen.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "ConfigureGuard".into(),
            payload: obj(json!({"config": {
                "config_id": "default",
                "guard_mode": "guard_required",
                "endpoint": guard_srv.addr,
                "transport": "https_tls",
                "secret_ref_id": "guard-cred-01",
                "evaluate_timeout_ms": 1500,
                "health_check_interval_s": 30,
                "decision_cache_max_age_s": 0,
                "fallback_policy_ref": null,
                "guard_mapping_profile": "unknown_profile_v99",
                "reason": "bad mapping profile"
            }})),
        })
        .await;
    assert!(
        matches!(bad_prof, Err(ClientError::Remote(e)) if e.code == ErrorCode::InvalidArgument)
    );

    // Reject non-loopback http:// even when allow_loopback_http_guard = true
    let bad_host = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(13),
            command_id: CommandId::from_u128(13),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: None,
            aggregate_id: auth_gen.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "ConfigureGuard".into(),
            payload: obj(json!({"config": {
                "config_id": "default",
                "guard_mode": "guard_required",
                "endpoint": "http://guard.external.invalid:8443",
                "transport": "https_tls",
                "secret_ref_id": "guard-cred-01",
                "evaluate_timeout_ms": 1500,
                "health_check_interval_s": 30,
                "decision_cache_max_age_s": 0,
                "fallback_policy_ref": null,
                "guard_mapping_profile": "none_accepted",
                "reason": "non-loopback http rejected"
            }})),
        })
        .await;
    assert!(
        matches!(bad_host, Err(ClientError::Remote(e)) if e.code == ErrorCode::InvalidArgument)
    );

    // Configure GuardRequired with loopback HTTP + secret_ref_id
    let cfg_rcpt = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(14),
            command_id: CommandId::from_u128(14),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: None,
            aggregate_id: auth_gen.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "ConfigureGuard".into(),
            payload: obj(json!({"config": {
                "config_id": "default",
                "guard_mode": "guard_required",
                "endpoint": guard_srv.addr,
                "transport": "https_tls",
                "secret_ref_id": "guard-cred-01",
                "evaluate_timeout_ms": 800,
                "health_check_interval_s": 30,
                "decision_cache_max_age_s": 0,
                "fallback_policy_ref": null,
                "guard_mapping_profile": "none_accepted",
                "reason": "enable HTTP AI-Guard for audit test"
            }})),
        })
        .await
        .unwrap();
    assert_eq!(cfg_rcpt.new_revision, Revision::new(1));

    // Live ReadGuardHealth & ReadPolicySummary query actual Guard server & never expose endpoint or secrets
    let health = client
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(15),
            query_type: "ReadGuardHealth".into(),
            project_id: None,
            payload: Map::new(),
        })
        .await
        .unwrap();
    assert_eq!(health.result["guard_mode"], "guard_required");
    assert_eq!(health.result["health_status"], "healthy");
    assert_eq!(health.result["negotiated_version"], "unleash.guard_port.v1");
    assert!(health.result.get("endpoint").is_none());
    assert!(!health.result.to_string().contains(bearer));
    assert!(guard_srv.seen_health.load(Ordering::SeqCst) >= 1);

    let policy_summary = client
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(16),
            query_type: "ReadPolicySummary".into(),
            project_id: None,
            payload: Map::new(),
        })
        .await
        .unwrap();
    assert_eq!(
        policy_summary.result["guard_config"]["health_status"],
        "healthy"
    );

    // Guard Deny on RequestBackup -> blocked, zero dispatch, zero backup dir created
    let backup_denied = unleash_domain::BackupId::from_u128(0xB001);
    let rcpt_deny = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(17),
            command_id: CommandId::from_u128(17),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: None,
            aggregate_id: backup_denied.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "RequestBackup".into(),
            payload: Map::new(),
        })
        .await
        .unwrap();
    assert_eq!(rcpt_deny.state, ReceiptState::Accepted);

    let blocked_res = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let r = client
                .query(&QueryEnvelope {
                    protocol_version: ProtocolVersion,
                    request_id: RequestId::from_u128(18),
                    query_type: "GetBackupManifest".into(),
                    project_id: None,
                    payload: obj(json!({"backup_id": backup_denied})),
                })
                .await
                .unwrap();
            if r.result["state"] == "blocked" {
                break r;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(blocked_res.result["blocked_reason"], "authorization_denied");
    assert!(guard_srv.seen_evals.load(Ordering::SeqCst) >= 1);
    let db = Connection::open_with_flags(
        data_dir.join("unleash-authority.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let disp_cnt: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM action_dispatches d JOIN backup_requests r ON r.action_id=d.action_id WHERE r.backup_id=?1",
            [backup_denied.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(disp_cnt, 0);

    // Guard Allow with unsupported constraint under `none_accepted` -> fail closed, zero dispatch
    *guard_srv.decision.lock().unwrap() = MockGuardDecision::Allow {
        constraints: vec![GuardConstraint {
            constraint_id: String::from("c-unsupported"),
            kind: String::from("arbitrary_constraint"),
            parameters: BTreeMap::new(),
            contradiction_group: None,
            continuous: false,
        }],
        expires_at_ms: None,
    };
    let backup_obl = unleash_domain::BackupId::from_u128(0xB002);
    client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(19),
            command_id: CommandId::from_u128(19),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: None,
            aggregate_id: backup_obl.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "RequestBackup".into(),
            payload: Map::new(),
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let r = client
                .query(&QueryEnvelope {
                    protocol_version: ProtocolVersion,
                    request_id: RequestId::from_u128(20),
                    query_type: "GetBackupManifest".into(),
                    project_id: None,
                    payload: obj(json!({"backup_id": backup_obl})),
                })
                .await
                .unwrap();
            if r.result["state"] == "blocked" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        !data_dir
            .join("backups")
            .join(backup_obl.to_string())
            .exists()
    );

    // Guard Timeout under `GuardRequired` -> fail closed, zero dispatch
    *guard_srv.decision.lock().unwrap() = MockGuardDecision::Stall {
        delay: Duration::from_millis(1800),
    };
    let backup_to = unleash_domain::BackupId::from_u128(0xB003);
    client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(21),
            command_id: CommandId::from_u128(21),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: None,
            aggregate_id: backup_to.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "RequestBackup".into(),
            payload: Map::new(),
        })
        .await
        .unwrap();
    let to_blocked = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let r = client
                .query(&QueryEnvelope {
                    protocol_version: ProtocolVersion,
                    request_id: RequestId::from_u128(22),
                    query_type: "GetBackupManifest".into(),
                    project_id: None,
                    payload: obj(json!({"backup_id": backup_to})),
                })
                .await
                .unwrap();
            if r.result["state"] == "blocked" {
                break r;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        to_blocked.result["blocked_reason"],
        "guard_profile_unavailable"
    );

    // GuardOptional + controlled `policy.local.fallback.v1` succeeds when Guard times out!
    let cfg_opt = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(23),
            command_id: CommandId::from_u128(23),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: None,
            aggregate_id: auth_gen.as_uuid(),
            expected_revision: Revision::new(1),
            command_type: "ConfigureGuard".into(),
            payload: obj(json!({"config": {
                "config_id": "default",
                "guard_mode": "guard_optional",
                "endpoint": guard_srv.addr,
                "transport": "https_tls",
                "secret_ref_id": "guard-cred-01",
                "evaluate_timeout_ms": 400,
                "health_check_interval_s": 30,
                "decision_cache_max_age_s": 0,
                "fallback_policy_ref": "policy.local.fallback.v1",
                "guard_mapping_profile": "none_accepted",
                "reason": "test GuardOptional controlled fallback"
            }})),
        })
        .await
        .unwrap();
    assert_eq!(cfg_opt.new_revision, Revision::new(2));

    let backup_fb = unleash_domain::BackupId::from_u128(0xB004);
    client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(24),
            command_id: CommandId::from_u128(24),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: None,
            aggregate_id: backup_fb.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "RequestBackup".into(),
            payload: Map::new(),
        })
        .await
        .unwrap();
    let fb_ok = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let r = client
                .query(&QueryEnvelope {
                    protocol_version: ProtocolVersion,
                    request_id: RequestId::from_u128(25),
                    query_type: "GetBackupManifest".into(),
                    project_id: None,
                    payload: obj(json!({"backup_id": backup_fb})),
                })
                .await
                .unwrap();
            if r.result["state"] == "completed" && r.result["action_state"] == "observed_success" {
                break r;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(fb_ok.result["action_state"], "observed_success");

    // GuardOptional MUST STILL fail closed on explicit `Deny`
    *guard_srv.decision.lock().unwrap() = MockGuardDecision::Deny {
        reason_code: "EXPLICIT_DENY".into(),
        reason_message: "deny even in guard_optional".into(),
    };
    let backup_opt_deny = unleash_domain::BackupId::from_u128(0xB005);
    client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(26),
            command_id: CommandId::from_u128(26),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: None,
            aggregate_id: backup_opt_deny.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "RequestBackup".into(),
            payload: Map::new(),
        })
        .await
        .unwrap();
    let opt_deny_res = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let r = client
                .query(&QueryEnvelope {
                    protocol_version: ProtocolVersion,
                    request_id: RequestId::from_u128(27),
                    query_type: "GetBackupManifest".into(),
                    project_id: None,
                    payload: obj(json!({"backup_id": backup_opt_deny})),
                })
                .await
                .unwrap();
            if r.result["state"] == "blocked" {
                break r;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        opt_deny_res.result["blocked_reason"],
        "authorization_denied"
    );

    // Server goes offline -> ReadGuardHealth reports `unavailable`, NEVER fabricated `healthy`
    guard_srv.online.store(false, Ordering::SeqCst);
    let unavail = client
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(28),
            query_type: "ReadGuardHealth".into(),
            project_id: None,
            payload: Map::new(),
        })
        .await
        .unwrap();
    assert_eq!(unavail.result["health_status"], "unavailable");
    assert!(unavail.result["negotiated_version"].is_null());

    handle.shutdown_graceful("done").await.unwrap();
}

#[tokio::test]
async fn t_audit_w3b_terminal_guard_approval_canary_and_sqlite_arg_redaction() {
    let host_bin = ensure_packaged_host_executable();
    let rdv = local_test_dir("w3b-term-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("w3b-term-data").unwrap();
    let proj_root = data.path().join("project");
    std::fs::create_dir(&proj_root).unwrap();

    let data_dir = data.path().to_path_buf();
    let project = ProjectId::from_u128(0xA3B1);
    let mission = MissionId::from_u128(0xA3B2);

    let canary_tok = "CANARY_TERM_VAL_987654321";
    let arg_token = "sk-live-argcanary-00112233";
    let arg_pw = "super_pw_canary_4455";
    let arg_url_pw = "urlpass_canary_6677";
    let arg_bearer = "bearer_hdr_canary_8899";
    let arg_ghp = "ghp_gitcanary001122334455";
    let arg_env = "env_secret_canary_7788";

    let guard_srv = MockGuardServer::start(
        MockGuardDecision::RequireApproval {
            approval_scope: uuid::Uuid::from_u128(0xA3B0_5000).to_string(),
            reason_message: "terminal launch requires human approval".into(),
        },
        None,
        None,
    )
    .await;

    let spawned_pids = Arc::new(Mutex::new(Vec::new()));
    let _host_guard = HostProcessDropGuard(Arc::clone(&spawned_pids));
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data_dir.clone()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        allow_loopback_http_guard: true,
        terminal_canary_secrets: vec![SecretString::from(canary_tok.to_owned())],
        terminal_host_launcher: Arc::new(ExplicitHostLauncher {
            executable: host_bin,
            spawned_pids,
        }),
        ..DaemonConfig::default()
    })
    .await
    .unwrap() else {
        panic!("daemon expected");
    };
    let mut client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "w3b-term-test",
    ))
    .await
    .unwrap();
    let auth_gen = client.hello().authority_generation;

    setup_project_and_mission(&mut client, auth_gen, project, mission, &proj_root).await;
    let set_cfg = configure_terminal_env_cmd(auth_gen, 101, 0);
    client.send_command(&set_cfg).await.unwrap();

    // Configure GuardRequired with approval-capable mapping profile
    client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(102),
            command_id: CommandId::from_u128(102),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: None,
            aggregate_id: auth_gen.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "ConfigureGuard".into(),
            payload: obj(json!({"config": {
                "config_id": "default",
                "guard_mode": "guard_required",
                "endpoint": guard_srv.addr,
                "transport": "https_tls",
                "secret_ref_id": null,
                "evaluate_timeout_ms": 2000,
                "health_check_interval_s": 30,
                "decision_cache_max_age_s": 0,
                "fallback_policy_ref": null,
                "guard_mapping_profile": "unleash.guard_mapping.approval_v1",
                "reason": "require approval on terminal exec"
            }})),
        })
        .await
        .unwrap();

    // AcquireTerminal passes secrets in CLI arguments AND outputs canary via /bin/sh
    let terminal_id = TerminalId::from_u128(0xA3B3);
    let acq_cmd = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(103),
        command_id: CommandId::from_u128(103),
        authority_generation: auth_gen,
        actor_ref: None,
        project_id: Some(project),
        aggregate_id: terminal_id.as_uuid(),
        expected_revision: Revision::INITIAL,
        command_type: "AcquireTerminal".into(),
        payload: obj(json!({
            "mission_id": mission,
            "invocation_id": null,
            "purpose_key": "audit-canary-term",
            "reuse_policy": "reuse_compatible",
            "scope_id": project.to_string(),
            "scope_revision": 2,
            "worktree_id": null,
            "cwd": ".",
            "program": "/bin/sh",
            "arguments": [
                "-c",
                "printf 'CANARY_OUT:%s|ARG_LEN=%d\n' \"$1\" \"${#2}\"; sleep 2",
                "--",
                canary_tok,
                format!("--token={arg_token}"),
                "--password",
                arg_pw,
                "-H",
                format!("Authorization: Bearer {arg_bearer}"),
                format!("https://alice:{arg_url_pw}@example.com/repo.git"),
                arg_ghp,
                format!("API_KEY={arg_env}")
            ],
            "environment_profile_id": "audit-term",
            "pty": {"rows": 24, "cols": 80},
            "readiness": {"kind": "process_started", "timeout_ms": 10000}
        })),
    };
    let acq_rcpt = client.send_command(&acq_cmd).await.unwrap();
    assert_eq!(acq_rcpt.state, ReceiptState::Accepted);

    // Wait until action reaches `approval_required`, verify ZERO dispatch before approval
    let deadline = Instant::now() + Duration::from_secs(10);
    let (action_id, approval_scope, payload_digest, rev) = loop {
        let rec = client
            .query(&QueryEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(104),
                query_type: "InspectRecovery".into(),
                project_id: None,
                payload: Map::new(),
            })
            .await
            .unwrap();
        let db = Connection::open_with_flags(
            data_dir.join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let row: Option<(String, String, Option<String>, String, i64)> = db
            .query_row(
                "SELECT action_id, state, approval_scope, payload_hash, revision FROM actions ORDER BY created_at_ms DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .ok();
        let _ = rec;
        if let Some((aid, st, Some(scope), dig, rev)) = row
            && st == "approval_required"
        {
            break (aid, scope, dig, rev);
        }
        assert!(
            Instant::now() < deadline,
            "action did not enter approval_required"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };

    {
        let db = Connection::open_with_flags(
            data_dir.join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let dispatches: i64 = db
            .query_row("SELECT COUNT(*) FROM action_dispatches", [], |r| r.get(0))
            .unwrap();
        assert_eq!(dispatches, 0, "zero dispatch before ResolveActionApproval");

        // Verify ZERO raw secret CLI arguments in SQLite right after PrepareTerminalAllocation
        let ctx_json: String = db
            .query_row(
                "SELECT context_json FROM terminal_allocations WHERE terminal_id=?1",
                [terminal_id.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        for secret in [
            canary_tok, arg_token, arg_pw, arg_url_pw, arg_bearer, arg_ghp, arg_env,
        ] {
            assert!(
                !ctx_json.contains(secret),
                "SQLite context_json leaked secret '{secret}': {ctx_json}"
            );
        }
        assert!(ctx_json.contains("[REDACTED]"));
    }

    // Approve via ResolveActionApproval -> dispatches terminal ONCE cleanly!
    let aid_parsed: unleash_domain::ActionId = action_id.parse().unwrap();
    let app_rcpt = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(105),
            command_id: CommandId::from_u128(105),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: aid_parsed.as_uuid(),
            expected_revision: Revision::new(u64::try_from(rev).unwrap()),
            command_type: "ResolveActionApproval".into(),
            payload: obj(json!({
                "action_id": aid_parsed,
                "approval_scope": approval_scope,
                "payload_digest": payload_digest,
                "decision": "approve",
                "reason": "human operator approved terminal execution"
            })),
        })
        .await
        .unwrap();
    assert_eq!(app_rcpt.state, ReceiptState::Completed);

    // Wait for ReadTerminalLog -> proves:
    //  1) Real args executed in memory (ARG_LEN matches unredacted `--token=sk-live-argcanary-001` len!)
    //  2) Canary written to PTY stdout IS masked as `[REDACTED]`!
    let expected_arg_len = format!("--token={arg_token}").len();
    let log_deadline = Instant::now() + Duration::from_secs(10);
    let log_text = loop {
        if let Ok(resp) = client
            .query(&QueryEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(106),
                query_type: "ReadTerminalLog".into(),
                project_id: Some(project),
                payload: obj(json!({
                    "terminal_id": terminal_id,
                    "after_offset": 0,
                    "max_bytes": 4096
                })),
            })
            .await
        {
            let text = resp.result["text"].as_str().unwrap_or("").to_owned();
            if text.contains("ARG_LEN=") {
                break text;
            }
        }
        assert!(
            Instant::now() < log_deadline,
            "terminal log output not observed"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    };

    assert!(
        !log_text.contains(canary_tok),
        "terminal log leaked canary: {log_text}"
    );
    assert!(log_text.contains("CANARY_OUT:[REDACTED]"));
    assert!(
        log_text.contains(&format!("ARG_LEN={expected_arg_len}")),
        "real argument length mismatch (redacted args sent to child?): {log_text}"
    );

    // Confirm `canaries.secret` exists with 0600 inside host runtime dir while session lives
    let host_dir = data_dir.join("process-hosts");
    let mut found_canaries_file = None;
    for entry in std::fs::read_dir(&host_dir).unwrap() {
        let p = entry.unwrap().path().join("canaries.secret");
        if p.exists() {
            let mode = std::fs::symlink_metadata(&p).unwrap().permissions().mode() & 0o7777;
            assert_eq!(mode, 0o600);
            found_canaries_file = Some(p);
        }
    }
    let canaries_path =
        found_canaries_file.expect("canaries.secret 0600 expected in host runtime dir");

    // Teardown / shutdown cleans up `canaries.secret`
    handle.shutdown_graceful("audit complete").await.unwrap();
    assert!(
        !canaries_path.exists(),
        "canaries.secret must be cleaned up on session/daemon teardown"
    );
}

#[tokio::test]
async fn t_audit_w3b_terminal_denial_cleans_volatile_secrets_and_renewal_approval_not_disposed() {
    let rdv = local_test_dir("w3b-deny-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("w3b-deny-data").unwrap();
    let proj_root = data.path().join("project");
    std::fs::create_dir(&proj_root).unwrap();

    let project = ProjectId::from_u128(0xA3C1);
    let mission = MissionId::from_u128(0xA3C2);

    let guard_srv = MockGuardServer::start(
        MockGuardDecision::Allow {
            constraints: Vec::new(),
            expires_at_ms: None,
        },
        None,
        None,
    )
    .await;

    let host_bin = ensure_packaged_host_executable();
    let spawned_pids = Arc::new(Mutex::new(Vec::new()));
    let _host_guard = HostProcessDropGuard(Arc::clone(&spawned_pids));
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        allow_loopback_http_guard: true,
        terminal_canary_secrets: vec![SecretString::from("DENY_CANARY_TOK".to_owned())],
        terminal_host_launcher: Arc::new(ExplicitHostLauncher {
            executable: host_bin,
            spawned_pids,
        }),
        ..DaemonConfig::default()
    })
    .await
    .unwrap() else {
        panic!("daemon expected");
    };
    let mut client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "w3b-deny-test",
    ))
    .await
    .unwrap();
    let auth_gen = client.hello().authority_generation;

    setup_project_and_mission(&mut client, auth_gen, project, mission, &proj_root).await;
    client
        .send_command(&configure_terminal_env_cmd(auth_gen, 201, 0))
        .await
        .unwrap();

    // 1. Configure GuardRequired (approval profile)
    client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(202),
            command_id: CommandId::from_u128(202),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: None,
            aggregate_id: auth_gen.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "ConfigureGuard".into(),
            payload: obj(json!({"config": {
                "config_id": "default",
                "guard_mode": "guard_required",
                "endpoint": guard_srv.addr,
                "transport": "https_tls",
                "secret_ref_id": null,
                "evaluate_timeout_ms": 2000,
                "health_check_interval_s": 30,
                "decision_cache_max_age_s": 0,
                "fallback_policy_ref": null,
                "guard_mapping_profile": "unleash.guard_mapping.approval_v1",
                "reason": "approval test"
            }})),
        })
        .await
        .unwrap();

    // 2. Acquire one live terminal while Guard is `Allow`
    let live_tid = TerminalId::from_u128(0xA3C3);
    client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(203),
            command_id: CommandId::from_u128(203),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: live_tid.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "AcquireTerminal".into(),
            payload: obj(json!({
                "mission_id": mission,
                "invocation_id": null,
                "purpose_key": "live-term-for-resize",
                "reuse_policy": "reuse_compatible",
                "scope_id": project.to_string(),
                "scope_revision": 2,
                "worktree_id": null,
                "cwd": ".",
                "program": "/bin/sh",
                "arguments": ["-c", "sleep 30"],
                "environment_profile_id": "audit-term",
                "pty": {"rows": 24, "cols": 80},
                "readiness": {"kind": "process_started", "timeout_ms": 10000}
            })),
        })
        .await
        .unwrap();

    // Wait until live terminal process is observed running and extract lease_id, process_run_uuid, fence, control_revision
    let meta_deadline = Instant::now() + Duration::from_secs(10);
    let (process_run_uuid, lease_id, fence, control_revision) = loop {
        let db = Connection::open_with_flags(
            data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let row: Option<(String, String, Option<String>, i64, i64)> = db
            .query_row(
                "SELECT t.process_run_uuid, t.lease_id, t.dispatch_id, l.fence, s.control_revision
                 FROM terminal_allocations t
                 JOIN terminal_sessions s ON s.terminal_id = t.terminal_id
                 JOIN resource_leases l ON l.lease_id = s.lease_id
                 WHERE t.terminal_id = ?1",
                [live_tid.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .ok();
        if let Some((run_u, l_id, Some(_), f_val, ctrl_rev)) = row {
            break (run_u, l_id, f_val, u64::try_from(ctrl_rev).unwrap());
        }
        assert!(Instant::now() < meta_deadline, "live terminal not ready");
        tokio::time::sleep(Duration::from_millis(25)).await;
    };

    // 3. Switch Guard to RequireApproval -> ResizeTerminal MUST stay in `approval_required`, NOT disposed!
    *guard_srv.decision.lock().unwrap() = MockGuardDecision::RequireApproval {
        approval_scope: uuid::Uuid::from_u128(0xA3C0_6000).to_string(),
        reason_message: "resize approval required".into(),
    };
    let resize_cmd_1 = CommandId::from_u128(205);
    let resize_rcpt = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(205),
            command_id: resize_cmd_1,
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: live_tid.as_uuid(),
            expected_revision: Revision::new(control_revision),
            command_type: "ResizeTerminal".into(),
            payload: obj(json!({
                "terminal_id": live_tid,
                "process_run_uuid": process_run_uuid,
                "lease_id": lease_id,
                "fence": fence,
                "rows": 30,
                "cols": 100
            })),
        })
        .await
        .unwrap();
    assert_eq!(resize_rcpt.state, ReceiptState::Accepted);

    let renew_deadline = Instant::now() + Duration::from_secs(5);
    let (resize_aid, resize_scope, resize_dig, resize_rev) = loop {
        let db = Connection::open_with_flags(
            data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let row: Option<(String, String, String, Option<String>, String, i64)> = db
            .query_row(
                "SELECT r.state, a.action_id, a.state, a.approval_scope, a.payload_hash, a.revision
                 FROM terminal_renewal_intents r
                 JOIN actions a ON a.action_id = r.action_id
                 WHERE r.command_id = ?1",
                [resize_cmd_1.to_string()],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .ok();
        if let Some((r_state, aid, a_state, Some(scope), dig, rev)) = row
            && a_state == "approval_required"
        {
            assert_eq!(
                r_state, "prepared",
                "ResizeTerminal must stay prepared while awaiting approval, not disposed"
            );
            // Wait briefly to verify async task doesn't subsequently dispose it
            tokio::time::sleep(Duration::from_millis(80)).await;
            let (r_state_after, a_state_after): (String, String) = db
                .query_row(
                    "SELECT r.state, a.state FROM terminal_renewal_intents r JOIN actions a ON a.action_id = r.action_id WHERE r.command_id = ?1",
                    [resize_cmd_1.to_string()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(r_state_after, "prepared");
            assert_eq!(a_state_after, "approval_required");
            break (aid, scope, dig, rev);
        }
        assert!(
            Instant::now() < renew_deadline,
            "ResizeTerminal action did not reach approval_required"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };

    // 3a. Approve pending ResizeTerminal -> resumes cleanly and updates PTY dimensions!
    let resize_action_id: unleash_domain::ActionId = resize_aid.parse().unwrap();
    let approve_resize_rcpt = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(208),
            command_id: CommandId::from_u128(208),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: resize_action_id.as_uuid(),
            expected_revision: Revision::new(u64::try_from(resize_rev).unwrap()),
            command_type: "ResolveActionApproval".into(),
            payload: obj(json!({
                "action_id": resize_action_id,
                "approval_scope": resize_scope,
                "payload_digest": resize_dig,
                "decision": "approve",
                "reason": "human operator approved resize"
            })),
        })
        .await
        .unwrap();
    assert_eq!(approve_resize_rcpt.state, ReceiptState::Completed);

    let approve_deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let db = Connection::open_with_flags(
            data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let row: Option<(String, String, i64, i64)> = db
            .query_row(
                "SELECT r.state, a.state, s.rows, s.cols
                 FROM terminal_renewal_intents r
                 JOIN actions a ON a.action_id = r.action_id
                 JOIN terminal_sessions s ON s.terminal_id = r.terminal_id
                 WHERE r.command_id = ?1",
                [resize_cmd_1.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .ok();
        if let Some((r_state, a_state, rows, cols)) = row
            && r_state == "observed"
        {
            assert_eq!(a_state, "observed_success");
            assert_eq!((rows, cols), (30, 100));
            break;
        }
        assert!(
            Instant::now() < approve_deadline,
            "Approved ResizeTerminal did not complete observation"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // 3b. Second ResizeTerminal under RequireApproval -> Deny via ResolveActionApproval -> must dispose cleanly without wedging!
    let resize_cmd_2 = CommandId::from_u128(209);
    let resize_rcpt_2 = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(209),
            command_id: resize_cmd_2,
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: live_tid.as_uuid(),
            expected_revision: Revision::new(control_revision),
            command_type: "ResizeTerminal".into(),
            payload: obj(json!({
                "terminal_id": live_tid,
                "process_run_uuid": process_run_uuid,
                "lease_id": lease_id,
                "fence": fence,
                "rows": 35,
                "cols": 110
            })),
        })
        .await
        .unwrap();
    assert_eq!(resize_rcpt_2.state, ReceiptState::Accepted);

    let deny_resize_deadline = Instant::now() + Duration::from_secs(5);
    let (deny_resize_aid, deny_resize_scope, deny_resize_dig, deny_resize_rev) = loop {
        let db = Connection::open_with_flags(
            data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let row: Option<(String, String, Option<String>, String, i64)> = db
            .query_row(
                "SELECT a.action_id, a.state, a.approval_scope, a.payload_hash, a.revision
                 FROM terminal_renewal_intents r
                 JOIN actions a ON a.action_id = r.action_id
                 WHERE r.command_id = ?1",
                [resize_cmd_2.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .ok();
        if let Some((aid, st, Some(scope), dig, rev)) = row
            && st == "approval_required"
        {
            break (aid, scope, dig, rev);
        }
        assert!(Instant::now() < deny_resize_deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    };

    let deny_resize_action_id: unleash_domain::ActionId = deny_resize_aid.parse().unwrap();
    let deny_resize_rcpt = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(210),
            command_id: CommandId::from_u128(210),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: deny_resize_action_id.as_uuid(),
            expected_revision: Revision::new(u64::try_from(deny_resize_rev).unwrap()),
            command_type: "ResolveActionApproval".into(),
            payload: obj(json!({
                "action_id": deny_resize_action_id,
                "approval_scope": deny_resize_scope,
                "payload_digest": deny_resize_dig,
                "decision": "deny",
                "reason": "human operator denied second resize"
            })),
        })
        .await
        .unwrap();
    assert_eq!(deny_resize_rcpt.state, ReceiptState::Completed);

    let dispose_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let db = Connection::open_with_flags(
            data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let (a_state, refusal_ev_id, dispatch_id): (String, Option<String>, Option<String>) = db
            .query_row(
                "SELECT a.state, r.refusal_event_id, r.dispatch_id
                 FROM terminal_renewal_intents r
                 JOIN actions a ON a.action_id = r.action_id
                 WHERE r.command_id = ?1",
                [resize_cmd_2.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        if a_state == "denied" && refusal_ev_id.is_some() {
            assert!(dispatch_id.is_none());
            break;
        }
        assert!(
            Instant::now() < dispose_deadline,
            "Denied ResizeTerminal must populate refusal_event_id to unwedge terminal"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // 3c. Third ResizeTerminal under Allow succeeds immediately -> terminal is NOT wedged!
    *guard_srv.decision.lock().unwrap() = MockGuardDecision::Allow {
        constraints: Vec::new(),
        expires_at_ms: None,
    };
    let resize_cmd_3 = CommandId::from_u128(211);
    let resize_rcpt_3 = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(211),
            command_id: resize_cmd_3,
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: live_tid.as_uuid(),
            expected_revision: Revision::new(control_revision),
            command_type: "ResizeTerminal".into(),
            payload: obj(json!({
                "terminal_id": live_tid,
                "process_run_uuid": process_run_uuid,
                "lease_id": lease_id,
                "fence": fence,
                "rows": 40,
                "cols": 120
            })),
        })
        .await
        .unwrap();
    assert_eq!(resize_rcpt_3.state, ReceiptState::Accepted);

    let unwedged_deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let db = Connection::open_with_flags(
            data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let row: Option<(String, String, i64, i64)> = db
            .query_row(
                "SELECT r.state, a.state, s.rows, s.cols
                 FROM terminal_renewal_intents r
                 JOIN actions a ON a.action_id = r.action_id
                 JOIN terminal_sessions s ON s.terminal_id = r.terminal_id
                 WHERE r.command_id = ?1",
                [resize_cmd_3.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .ok();
        if let Some((r_state, a_state, rows, cols)) = row
            && r_state == "observed"
        {
            assert_eq!(a_state, "observed_success");
            assert_eq!((rows, cols), (40, 120));
            break;
        }
        assert!(
            Instant::now() < unwedged_deadline,
            "terminal remained wedged after Deny"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // 3d. Non-async-approval executors (`SendTerminalInput` & `ReleaseTerminal`) MUST fail closed
    // under `RequireApproval` without leaving a wedged pending intent, then subsequent `ReleaseTerminal`
    // under `Allow` must succeed cleanly!
    *guard_srv.decision.lock().unwrap() = MockGuardDecision::RequireApproval {
        approval_scope: uuid::Uuid::from_u128(0xA3C0_6001).to_string(),
        reason_message: "unsupported async approval test".into(),
    };
    let input_cmd_id = CommandId::from_u128(212);
    let input_rcpt = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(212),
            command_id: input_cmd_id,
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: live_tid.as_uuid(),
            expected_revision: Revision::new(control_revision),
            command_type: "SendTerminalInput".into(),
            payload: obj(json!({
                "terminal_id": live_tid,
                "process_run_uuid": process_run_uuid,
                "lease_id": lease_id,
                "fence": fence,
                "input_seq": 1,
                "payload_bytes": [104, 105, 10]
            })),
        })
        .await
        .unwrap();
    assert_eq!(input_rcpt.state, ReceiptState::Accepted);

    let input_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let db = Connection::open_with_flags(
            data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let row: Option<(String, String, Option<String>, Option<String>)> = db
            .query_row(
                "SELECT i.state, a.state, i.dispatch_id, i.disposition_evaluation_id
                 FROM terminal_input_intents i
                 JOIN actions a ON a.action_id = i.action_id
                 WHERE i.command_id = ?1",
                [input_cmd_id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .ok();
        if let Some((i_state, a_state, dispatch_id, eval_id)) = row
            && i_state == "not_dispatched"
        {
            assert_eq!(a_state, "denied");
            assert!(dispatch_id.is_none());
            assert!(eval_id.is_some());
            break;
        }
        assert!(
            Instant::now() < input_deadline,
            "SendTerminalInput under RequireApproval did not fail closed into not_dispatched"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let release_deny_cmd = CommandId::from_u128(213);
    let release_deny_rcpt = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(213),
            command_id: release_deny_cmd,
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: live_tid.as_uuid(),
            expected_revision: Revision::new(control_revision),
            command_type: "ReleaseTerminal".into(),
            payload: obj(json!({
                "terminal_id": live_tid,
                "process_run_uuid": process_run_uuid,
                "lease_id": lease_id,
                "fence": fence
            })),
        })
        .await
        .unwrap();
    assert_eq!(release_deny_rcpt.state, ReceiptState::Accepted);

    let release_deny_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let db = Connection::open_with_flags(
            data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let row: Option<(String, String, Option<String>, Option<String>)> = db
            .query_row(
                "SELECT r.state, a.state, r.dispatch_id, r.refusal_event_id
                 FROM terminal_release_intents r
                 JOIN actions a ON a.action_id = r.action_id
                 WHERE r.command_id = ?1",
                [release_deny_cmd.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .ok();
        if let Some((r_state, a_state, dispatch_id, refusal_ev)) = row
            && r_state == "not_dispatched"
        {
            assert_eq!(a_state, "denied");
            assert!(dispatch_id.is_none());
            assert!(refusal_ev.is_some());
            break;
        }
        assert!(
            Instant::now() < release_deny_deadline,
            "ReleaseTerminal under RequireApproval did not fail closed into not_dispatched"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    *guard_srv.decision.lock().unwrap() = MockGuardDecision::Allow {
        constraints: Vec::new(),
        expires_at_ms: None,
    };
    let release_allow_cmd = CommandId::from_u128(214);
    let release_allow_rcpt = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(214),
            command_id: release_allow_cmd,
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: live_tid.as_uuid(),
            expected_revision: Revision::new(control_revision),
            command_type: "ReleaseTerminal".into(),
            payload: obj(json!({
                "terminal_id": live_tid,
                "process_run_uuid": process_run_uuid,
                "lease_id": lease_id,
                "fence": fence
            })),
        })
        .await
        .unwrap();
    assert_eq!(release_allow_rcpt.state, ReceiptState::Accepted);

    let release_allow_deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let db = Connection::open_with_flags(
            data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let row: Option<(String, String)> = db
            .query_row(
                "SELECT r.state, a.state
                 FROM terminal_release_intents r
                 JOIN actions a ON a.action_id = r.action_id
                 WHERE r.command_id = ?1",
                [release_allow_cmd.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok();
        if let Some((r_state, a_state)) = row
            && r_state == "observed"
        {
            assert_eq!(a_state, "observed_success");
            break;
        }
        assert!(
            Instant::now() < release_allow_deadline,
            "ReleaseTerminal under Allow did not complete (terminal was wedged by prior refusal)"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // 4. Acquire second terminal under RequireApproval -> Deny via ResolveActionApproval -> verify raw args cleaned!
    *guard_srv.decision.lock().unwrap() = MockGuardDecision::RequireApproval {
        approval_scope: uuid::Uuid::from_u128(0xA3C0_6000).to_string(),
        reason_message: "launch approval required".into(),
    };
    let deny_tid = TerminalId::from_u128(0xA3C4);
    client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(206),
            command_id: CommandId::from_u128(206),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: deny_tid.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "AcquireTerminal".into(),
            payload: obj(json!({
                "mission_id": mission,
                "invocation_id": null,
                "purpose_key": "denied-term",
                "reuse_policy": "reuse_compatible",
                "scope_id": project.to_string(),
                "scope_revision": 2,
                "worktree_id": null,
                "cwd": ".",
                "program": "/bin/sh",
                "arguments": ["-c", "echo ok", "--token=sk-deny-arg-1234"],
                "environment_profile_id": "audit-term",
                "pty": {"rows": 24, "cols": 80},
                "readiness": {"kind": "process_started", "timeout_ms": 10000}
            })),
        })
        .await
        .unwrap();

    let deny_deadline = Instant::now() + Duration::from_secs(5);
    let (denied_action_raw, deny_scope, deny_dig, deny_rev) = loop {
        let db = Connection::open_with_flags(
            data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let row: Option<(String, String, Option<String>, String, i64)> = db
            .query_row(
                "SELECT a.action_id, a.state, a.approval_scope, a.payload_hash, a.revision FROM actions a JOIN terminal_allocations t ON t.action_id = a.action_id WHERE t.terminal_id = ?1",
                [deny_tid.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .ok();
        if let Some((aid, st, Some(scope), dig, rev)) = row
            && st == "approval_required"
        {
            break (aid, scope, dig, rev);
        }
        assert!(Instant::now() < deny_deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    };

    let denied_action_id: unleash_domain::ActionId = denied_action_raw.parse().unwrap();
    let deny_rcpt = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(207),
            command_id: CommandId::from_u128(207),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: denied_action_id.as_uuid(),
            expected_revision: Revision::new(u64::try_from(deny_rev).unwrap()),
            command_type: "ResolveActionApproval".into(),
            payload: obj(json!({
                "action_id": denied_action_id,
                "approval_scope": deny_scope,
                "payload_digest": deny_dig,
                "decision": "deny",
                "reason": "human operator denied launch"
            })),
        })
        .await
        .unwrap();
    assert_eq!(deny_rcpt.state, ReceiptState::Completed);

    // Volatile raw args cleared & SQLite remains fully redacted with denied action + no dispatch!
    let db_deny = Connection::open_with_flags(
        data.path().join("unleash-authority.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let (denied_action_state, dispatch_id_after, ctx_json_after): (String, Option<String>, String) =
        db_deny
            .query_row(
                "SELECT a.state, t.dispatch_id, t.context_json
             FROM terminal_allocations t
             JOIN actions a ON a.action_id = t.action_id
             WHERE t.terminal_id = ?1",
                [deny_tid.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
    assert_eq!(denied_action_state, "denied");
    assert!(dispatch_id_after.is_none());
    assert!(!ctx_json_after.contains("sk-deny-arg-1234"));
    assert!(ctx_json_after.contains("[REDACTED]"));

    handle
        .shutdown_graceful("deny test complete")
        .await
        .unwrap();
}

#[tokio::test]
async fn t_audit_w3b_terminal_and_renewal_phase2_deny_prevents_dispatch() {
    let rdv = local_test_dir("w3b-p2deny-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("w3b-p2deny-data").unwrap();
    let proj_root = data.path().join("project");
    std::fs::create_dir(&proj_root).unwrap();

    let project = ProjectId::from_u128(0xA3D1);
    let mission = MissionId::from_u128(0xA3D2);

    let guard_srv = MockGuardServer::start(
        MockGuardDecision::Allow {
            constraints: Vec::new(),
            expires_at_ms: None,
        },
        None,
        None,
    )
    .await;

    let host_bin = ensure_packaged_host_executable();
    let spawned_pids = Arc::new(Mutex::new(Vec::new()));
    let _host_guard = HostProcessDropGuard(Arc::clone(&spawned_pids));
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        allow_loopback_http_guard: true,
        terminal_canary_secrets: Vec::new(),
        terminal_host_launcher: Arc::new(ExplicitHostLauncher {
            executable: host_bin,
            spawned_pids,
        }),
        ..DaemonConfig::default()
    })
    .await
    .unwrap() else {
        panic!("daemon expected");
    };
    let mut client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "w3b-p2deny-test",
    ))
    .await
    .unwrap();
    let auth_gen = client.hello().authority_generation;

    setup_project_and_mission(&mut client, auth_gen, project, mission, &proj_root).await;
    client
        .send_command(&configure_terminal_env_cmd(auth_gen, 301, 0))
        .await
        .unwrap();

    client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(302),
            command_id: CommandId::from_u128(302),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: None,
            aggregate_id: auth_gen.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "ConfigureGuard".into(),
            payload: obj(json!({"config": {
                "config_id": "default",
                "guard_mode": "guard_required",
                "endpoint": guard_srv.addr,
                "transport": "https_tls",
                "secret_ref_id": null,
                "evaluate_timeout_ms": 2000,
                "health_check_interval_s": 30,
                "decision_cache_max_age_s": 0,
                "fallback_policy_ref": null,
                "guard_mapping_profile": "unleash.guard_mapping.approval_v1",
                "reason": "phase 2 deny test"
            }})),
        })
        .await
        .unwrap();

    // 1. Live terminal acquired under Allow for ResizeTerminal Phase 2 Deny check
    let live_tid = TerminalId::from_u128(0xA3D3);
    client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(303),
            command_id: CommandId::from_u128(303),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: live_tid.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "AcquireTerminal".into(),
            payload: obj(json!({
                "mission_id": mission,
                "invocation_id": null,
                "purpose_key": "live-term-p2deny",
                "reuse_policy": "reuse_compatible",
                "scope_id": project.to_string(),
                "scope_revision": 2,
                "worktree_id": null,
                "cwd": ".",
                "program": "/bin/sh",
                "arguments": ["-c", "sleep 30"],
                "environment_profile_id": "audit-term",
                "pty": {"rows": 24, "cols": 80},
                "readiness": {"kind": "process_started", "timeout_ms": 10000}
            })),
        })
        .await
        .unwrap();

    let meta_deadline = Instant::now() + Duration::from_secs(10);
    let (process_run_uuid, lease_id, fence, control_revision): (String, String, i64, u64) = loop {
        let db = Connection::open_with_flags(
            data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let row: Option<(String, String, Option<String>, i64, i64)> = db
            .query_row(
                "SELECT t.process_run_uuid, t.lease_id, t.dispatch_id, l.fence, s.control_revision
                 FROM terminal_allocations t
                 JOIN terminal_sessions s ON s.terminal_id = t.terminal_id
                 JOIN resource_leases l ON l.lease_id = s.lease_id
                 WHERE t.terminal_id = ?1",
                [live_tid.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .ok();
        if let Some((pru, lid, Some(_), f, cr)) = row {
            break (pru, lid, f, u64::try_from(cr).unwrap());
        }
        assert!(Instant::now() < meta_deadline, "live terminal not ready");
        tokio::time::sleep(Duration::from_millis(25)).await;
    };

    // 2. Switch to RequireApproval + deny_phase2 = true, reset eval counter
    *guard_srv.decision.lock().unwrap() = MockGuardDecision::RequireApproval {
        approval_scope: uuid::Uuid::from_u128(0xA3D0_5000).to_string(),
        reason_message: "resize phase 1 requires approval".into(),
    };
    guard_srv.deny_phase2.store(true, Ordering::SeqCst);
    guard_srv.seen_evals.store(0, Ordering::SeqCst);

    let resize_cmd = CommandId::from_u128(304);
    client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(304),
            command_id: resize_cmd,
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: live_tid.as_uuid(),
            expected_revision: Revision::new(control_revision),
            command_type: "ResizeTerminal".into(),
            payload: obj(json!({
                "terminal_id": live_tid,
                "process_run_uuid": process_run_uuid,
                "lease_id": lease_id,
                "fence": fence,
                "rows": 32,
                "cols": 96
            })),
        })
        .await
        .unwrap();

    let r_p1_dl = Instant::now() + Duration::from_secs(10);
    let (resize_aid, resize_scope, resize_dig, resize_rev) = loop {
        let db = Connection::open_with_flags(
            data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let row: Option<(String, String, Option<String>, String, i64)> = db
            .query_row(
                "SELECT a.action_id, a.state, a.approval_scope, a.payload_hash, a.revision
                 FROM terminal_renewal_intents r JOIN actions a ON a.action_id = r.action_id
                 WHERE r.command_id = ?1",
                [resize_cmd.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .ok();
        if let Some((aid, st, Some(scope), dig, rev)) = row
            && st == "approval_required"
        {
            break (aid, scope, dig, u64::try_from(rev).unwrap());
        }
        assert!(
            Instant::now() < r_p1_dl,
            "ResizeTerminal did not enter approval_required"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(guard_srv.seen_evals.load(Ordering::SeqCst), 1);

    let resize_action_id: unleash_domain::ActionId = resize_aid.parse().unwrap();
    client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(305),
            command_id: CommandId::from_u128(305),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: resize_action_id.as_uuid(),
            expected_revision: Revision::new(resize_rev),
            command_type: "ResolveActionApproval".into(),
            payload: obj(json!({
                "action_id": resize_action_id,
                "approval_scope": resize_scope,
                "payload_digest": resize_dig,
                "decision": "approve",
                "reason": "human approved resize; expect guard phase 2 deny"
            })),
        })
        .await
        .unwrap();

    let r_p2_dl = Instant::now() + Duration::from_secs(10);
    loop {
        let db = Connection::open_with_flags(
            data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let (a_st, ref_ev, disp_id): (String, Option<String>, Option<String>) = db
            .query_row(
                "SELECT a.state, r.refusal_event_id, r.dispatch_id
                 FROM terminal_renewal_intents r JOIN actions a ON a.action_id = r.action_id
                 WHERE r.command_id = ?1",
                [resize_cmd.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        if a_st == "denied" && ref_ev.is_some() {
            assert!(disp_id.is_none());
            break;
        }
        assert!(
            Instant::now() < r_p2_dl,
            "ResizeTerminal Phase 2 Deny did not settle"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(guard_srv.seen_evals.load(Ordering::SeqCst), 2);

    // 3. AcquireTerminal under RequireApproval + deny_phase2 = true -> ResolveActionApproval(Approve) -> Phase 2 Deny -> 0 dispatch!
    guard_srv.seen_evals.store(0, Ordering::SeqCst);
    let p2_deny_tid = TerminalId::from_u128(0xA3D4);
    client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(306),
            command_id: CommandId::from_u128(306),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: p2_deny_tid.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "AcquireTerminal".into(),
            payload: obj(json!({
                "mission_id": mission,
                "invocation_id": null,
                "purpose_key": "p2deny-acquire",
                "reuse_policy": "reuse_compatible",
                "scope_id": project.to_string(),
                "scope_revision": 2,
                "worktree_id": null,
                "cwd": ".",
                "program": "/bin/sh",
                "arguments": ["-c", "echo should-not-run"],
                "environment_profile_id": "audit-term",
                "pty": {"rows": 24, "cols": 80},
                "readiness": {"kind": "process_started", "timeout_ms": 10000}
            })),
        })
        .await
        .unwrap();

    let a_p1_dl = Instant::now() + Duration::from_secs(10);
    let (term_aid, term_scope, term_dig, term_rev) = loop {
        let db = Connection::open_with_flags(
            data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let row: Option<(String, String, Option<String>, String, i64)> = db
            .query_row(
                "SELECT a.action_id, a.state, a.approval_scope, a.payload_hash, a.revision
                 FROM actions a JOIN terminal_allocations t ON t.action_id = a.action_id
                 WHERE t.terminal_id = ?1",
                [p2_deny_tid.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .ok();
        if let Some((aid, st, Some(scope), dig, rev)) = row
            && st == "approval_required"
        {
            break (aid, scope, dig, u64::try_from(rev).unwrap());
        }
        assert!(
            Instant::now() < a_p1_dl,
            "AcquireTerminal did not enter approval_required"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(guard_srv.seen_evals.load(Ordering::SeqCst), 1);

    let term_action_id: unleash_domain::ActionId = term_aid.parse().unwrap();
    client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(307),
            command_id: CommandId::from_u128(307),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: term_action_id.as_uuid(),
            expected_revision: Revision::new(term_rev),
            command_type: "ResolveActionApproval".into(),
            payload: obj(json!({
                "action_id": term_action_id,
                "approval_scope": term_scope,
                "payload_digest": term_dig,
                "decision": "approve",
                "reason": "human approved terminal; expect guard phase 2 deny"
            })),
        })
        .await
        .unwrap();

    let a_p2_dl = Instant::now() + Duration::from_secs(10);
    loop {
        let db = Connection::open_with_flags(
            data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let (a_st, t_disp): (String, Option<String>) = db
            .query_row(
                "SELECT a.state, t.dispatch_id
                 FROM terminal_allocations t JOIN actions a ON a.action_id = t.action_id
                 WHERE t.terminal_id = ?1",
                [p2_deny_tid.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        if a_st == "denied" {
            assert!(t_disp.is_none());
            break;
        }
        assert!(
            Instant::now() < a_p2_dl,
            "AcquireTerminal Phase 2 Deny did not settle"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(guard_srv.seen_evals.load(Ordering::SeqCst), 2);
    {
        let db = Connection::open_with_flags(
            data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let dispatches: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM action_dispatches WHERE action_id = ?1",
                [term_aid],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            dispatches, 0,
            "AcquireTerminal Phase 2 Deny ne doit jamais dispatcher"
        );
    }

    handle
        .shutdown_graceful("phase2 deny terminal test complete")
        .await
        .unwrap();
}

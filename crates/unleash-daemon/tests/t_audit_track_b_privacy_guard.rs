// SPDX-License-Identifier: Apache-2.0
//! Suite TDD Track B (`g0011-v1-qualif`) — Confidentialité, mTLS AI-Guard et Approbations terminales :
//! - `PRIV-001` & `A02-002` : propagation automatique des secrets d'argv au `LogSpool` sur daemon par défaut
//! - `A02-001` : suppression/zéroïsation immédiate de `bootstrap.json` (zéro secret brut au repos après launch)
//! - `A02-102` : refus des sauvegardes contenant d'anciens arguments non expurgés + restauration croisée propre des 30 formes
//! - `PRIV-003` : `ConfigureGuard` / `HttpGuardAdapter` avec `https_mtls` réel (fail-closed sans certificat client)
//! - `A04-106` : `ResolveActionApproval(Deny)` retire atomiquement `terminal_allocations`, bail et 3 réservations
//! - `A04-105` : décision d'approbation post-expiration du bail rejetée explicitement, état terminal et capacité libérée

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::indexing_slicing
)]

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags};
use secrecy::SecretString;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio_rustls::rustls::server::WebPkiClientVerifier;
use tokio_rustls::rustls::{RootCertStore, version::TLS13};
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::config::StoreOverrides;
use unleash_daemon::terminal_host_launcher::{PackagedTerminalHostLauncher, TerminalHostLauncher};
use unleash_daemon::{DaemonConfig, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{
    ActionId, AuthorityGeneration, BackupId, CommandId, MissionId, ProjectId, RequestId, Revision,
    SecretRef, TerminalId,
};
use unleash_guard_adapter::wire::{
    GuardEvaluateResponseV1_1, ReasonEntryV1_1, WireCapabilitiesResponse,
};
use unleash_guard_adapter::{
    APPROVAL_V1_PROFILE_ID, CONTRACT_VERSION_V1_1, GuardEvaluateResponse, GuardHealthResponse,
    WireGuardDecision, WireHealthStatus,
};
use unleash_platform::keyring::{KeyringPort as _, LocalSecureKeyring};
use unleash_platform::{
    OsProcessIdentity, ProcessVerification, inspect_process_identity, read_private_file_to_string,
    verify_process_identity,
};
use unleash_process_host::{
    HostBootstrapSpec, OsIsolationBackendProbe, OsProcessInspector, ProcessHostServer,
    configure_setsid_pre_exec,
};
use unleash_protocol::{
    ClientKind, CommandEnvelope, ErrorCode, ProtocolVersion, QueryEnvelope, ReasonCode,
    ReceiptState,
};
use unleash_testkit::{ManualClock, local_test_dir};

fn obj(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => panic!("JSON object expected"),
    }
}

fn find_packaged_host_executable() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("UNLEASH_TEST_PROCESS_HOST_BIN") {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    let current = std::env::current_exe().ok()?;
    let dir = current.parent()?;
    if dir.join("unleash-process-host").is_file() {
        return Some(dir.join("unleash-process-host"));
    }
    dir.parent()
        .map(|p| p.join("unleash-process-host"))
        .filter(|p| p.is_file())
}

const ENV_TRACK_B_BOOTSTRAP: &str = "UNLEASH_TRACK_B_HOST_BOOTSTRAP";

struct TrackBHostLauncher {
    executable: Option<PathBuf>,
    spawned_hosts: Arc<Mutex<Vec<OsProcessIdentity>>>,
}

impl TerminalHostLauncher for TrackBHostLauncher {
    fn spawn(&self, _executable: &Path, bootstrap: &Path) -> std::io::Result<std::process::Child> {
        let child = if let Some(ref exe) = self.executable {
            PackagedTerminalHostLauncher.spawn(exe, bootstrap)?
        } else {
            let self_exe = std::env::current_exe()?;
            let mut command = StdCommand::new(self_exe);
            command
                .args([
                    "--ignored",
                    "--exact",
                    "track_b_fixture::track_b_process_host_driver",
                    "--nocapture",
                ])
                .env_clear()
                .env(ENV_TRACK_B_BOOTSTRAP, bootstrap.as_os_str())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            configure_setsid_pre_exec(&mut command);
            command.spawn()?
        };
        if let Ok(identity) = inspect_process_identity(child.id())
            && let Ok(mut guard) = self.spawned_hosts.lock()
        {
            guard.push(identity);
        }
        Ok(child)
    }
}

mod track_b_fixture {
    use super::*;

    #[test]
    #[ignore = "internal process host driver invoked by TrackBHostLauncher"]
    fn track_b_process_host_driver() {
        let Some(bootstrap_env) = std::env::var_os(super::ENV_TRACK_B_BOOTSTRAP) else {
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
}

struct HostDropGuard(Arc<Mutex<Vec<OsProcessIdentity>>>);

fn is_live_non_zombie(pid_text: &str) -> bool {
    let Ok(out) = StdCommand::new("ps")
        .args(["-o", "stat=", "-p", pid_text])
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let stat = String::from_utf8_lossy(&out.stdout);
    let trimmed = stat.trim();
    !trimmed.is_empty() && !trimmed.starts_with('Z')
}

fn host_still_matches_and_live(identity: &OsProcessIdentity, pid_text: &str) -> bool {
    matches!(
        verify_process_identity(identity),
        Ok(ProcessVerification::Match)
    ) && is_live_non_zombie(pid_text)
}

fn signal_verified_host(identity: &OsProcessIdentity, sig: &str) {
    let pid_text = identity.pid.to_string();
    let pgid_arg =
        (identity.pgid == identity.pid && identity.pgid > 0).then(|| format!("-{}", identity.pgid));
    let mut args = vec![sig, "--"];
    if let Some(ref pgid) = pgid_arg {
        args.push(pgid);
    }
    args.push(&pid_text);
    let _ = StdCommand::new("kill").args(&args).output();
}

impl Drop for HostDropGuard {
    fn drop(&mut self) {
        let hosts = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for identity in hosts {
            let pid_text = identity.pid.to_string();
            if !host_still_matches_and_live(&identity, &pid_text) {
                continue;
            }
            signal_verified_host(&identity, "-TERM");
            for _ in 0..20 {
                if !host_still_matches_and_live(&identity, &pid_text) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            if host_still_matches_and_live(&identity, &pid_text) {
                signal_verified_host(&identity, "-KILL");
                for _ in 0..20 {
                    if !host_still_matches_and_live(&identity, &pid_text) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
        }
    }
}

fn track_b_host_launcher() -> (HostDropGuard, Arc<TrackBHostLauncher>) {
    let spawned_hosts = Arc::new(Mutex::new(Vec::new()));
    let guard = HostDropGuard(Arc::clone(&spawned_hosts));
    let launcher = Arc::new(TrackBHostLauncher {
        executable: find_packaged_host_executable(),
        spawned_hosts,
    });
    (guard, launcher)
}

async fn setup_terminal_env(
    client: &mut UnleashClient,
    auth_gen: AuthorityGeneration,
    project: ProjectId,
    mission: MissionId,
    proj_root: &Path,
    max_slots: u64,
    lease_ttl_ms: i64,
) {
    let canonical_root = proj_root.canonicalize().unwrap();
    let project_path = canonical_root.to_str().unwrap();
    let setup = [
        CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(11),
            command_id: CommandId::from_u128(11),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: project.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "CreateProject".into(),
            payload: obj(json!({"name": "Track B", "weight": 1})),
        },
        CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(12),
            command_id: CommandId::from_u128(12),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: project.as_uuid(),
            expected_revision: Revision::new(1),
            command_type: "ReviseProject".into(),
            payload: obj(json!({
                "name": "Track B",
                "description": "",
                "weight": 1,
                "primary_root_path": project_path,
                "sources": [{"kind": "directory", "path_or_uri": project_path, "label": "root", "read_only": false}],
                "repositories": [],
                "settings_json": {}
            })),
        },
        CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(13),
            command_id: CommandId::from_u128(13),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: mission.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "AssignMission".into(),
            payload: Map::new(),
        },
        CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(14),
            command_id: CommandId::from_u128(14),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: None,
            aggregate_id: auth_gen.as_uuid(),
            expected_revision: Revision::INITIAL,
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
                        "max_hosts": max_slots,
                        "max_processes": max_slots,
                        "max_ptys": max_slots,
                        "lease_ttl_ms": lease_ttl_ms
                    }
                }
            })),
        },
    ];
    for cmd in &setup {
        client.send_command(cmd).await.unwrap();
    }
}

#[derive(Clone)]
enum MockDecision {
    Allow,
    RequireApproval { scope: String },
}

struct MockHttpGuard {
    addr: String,
    decision: Mutex<MockDecision>,
    online: AtomicBool,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Drop for MockHttpGuard {
    fn drop(&mut self) {
        if let Ok(mut g) = self.task.lock()
            && let Some(h) = g.take()
        {
            h.abort();
        }
    }
}

impl MockHttpGuard {
    async fn start(initial: MockDecision) -> Arc<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Self {
            addr,
            decision: Mutex::new(initial),
            online: AtomicBool::new(true),
            task: Mutex::new(None),
        });
        let st = Arc::clone(&state);
        let h = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                if !st.online.load(Ordering::SeqCst) {
                    continue;
                }
                let s = Arc::clone(&st);
                tokio::spawn(async move {
                    let mut buf = Vec::with_capacity(4096);
                    let mut tmp = [0_u8; 2048];
                    let hdr_end = loop {
                        let Ok(n) = sock.read(&mut tmp).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break p + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&buf[..hdr_end]).into_owned();
                    let req_line = head.lines().next().unwrap_or("");
                    let mut parts = req_line.split_whitespace();
                    let method = parts.next().unwrap_or("");
                    let path = parts.next().unwrap_or("");
                    let mut cl = 0_usize;
                    let mut req_id = String::from("req-1");
                    for line in head.lines().skip(1) {
                        if let Some((k, v)) = line.split_once(':') {
                            let kl = k.trim().to_ascii_lowercase();
                            if kl == "content-length" {
                                cl = v.trim().parse().unwrap_or(0);
                            } else if kl == "x-unleash-request-id" {
                                req_id = v.trim().to_owned();
                            }
                        }
                    }
                    while buf.len() < hdr_end + cl {
                        let Ok(n) = sock.read(&mut tmp).await else {
                            return;
                        };
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body = &buf[hdr_end..buf.len().min(hdr_end + cl)];
                    if method == "GET" && path == "/v1/capabilities" {
                        let dto = WireCapabilitiesResponse {
                            schema_version: "unleash.guard.v1".into(),
                            protocol_version: "unleash.guard_port.v1".into(),
                            contract_versions: vec![
                                "unleash.guard.v1".into(),
                                CONTRACT_VERSION_V1_1.into(),
                            ],
                            mapping_profiles: vec![
                                "unleash.guard_mapping.none_accepted.v1".into(),
                                APPROVAL_V1_PROFILE_ID.into(),
                            ],
                            default_mapping_profile: "unleash.guard_mapping.none_accepted.v1"
                                .into(),
                            supports_revocation: true,
                            supports_suspend_resume: false,
                            supports_execute_authorized_action: false,
                            supports_remote_approval: true,
                            supports_remote_policy_write: false,
                            supports_policy_summary: true,
                            supports_audit_reference: true,
                            supported_obligations: vec![],
                            supported_effect_classes: vec![
                                "local_write".into(),
                                "process_exec".into(),
                            ],
                            max_timeout_ms: 60_000,
                            recommended_timeout_ms: 5_000,
                            checked_at_ms: chrono::Utc::now().timestamp_millis(),
                            signature_sha256: None,
                        };
                        let payload = serde_json::to_vec(&dto).unwrap();
                        let rsp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            payload.len()
                        );
                        let _ = sock.write_all(rsp.as_bytes()).await;
                        let _ = sock.write_all(&payload).await;
                        return;
                    }
                    if method == "GET" && path == "/v1/health" {
                        let dto = GuardHealthResponse {
                            schema_version: "unleash.guard.v1".into(),
                            status: WireHealthStatus::Healthy,
                            contract_version: "unleash.guard.v1".into(),
                            policy_version: "1".into(),
                            checked_at_ms: chrono::Utc::now().timestamp_millis(),
                            signature_sha256: None,
                        };
                        let payload = serde_json::to_vec(&dto).unwrap();
                        let rsp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            payload.len()
                        );
                        let _ = sock.write_all(rsp.as_bytes()).await;
                        let _ = sock.write_all(&payload).await;
                        return;
                    }
                    if method == "POST" && path == "/v1/evaluate" {
                        let req_json: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
                        let rid = req_json
                            .get("request_id")
                            .and_then(Value::as_str)
                            .unwrap_or(&req_id)
                            .to_owned();
                        let schema_v = req_json
                            .get("schema_version")
                            .and_then(Value::as_str)
                            .unwrap_or("unleash.guard.v1");
                        let auth_eval_id = req_json
                            .get("authorization_evaluation_id")
                            .and_then(Value::as_str)
                            .unwrap_or("auth-eval-1")
                            .to_owned();
                        let dec = s.decision.lock().unwrap().clone();
                        let payload = if schema_v == CONTRACT_VERSION_V1_1 {
                            let (decision, eval_id, reason_code, reason_message, expires_at_ms) =
                                if let Some(approval) = req_json
                                    .get("approval_resolution")
                                    .filter(|v| v.is_object())
                                {
                                    let approved = approval.get("decision").and_then(Value::as_str)
                                        == Some("approved");
                                    if approved {
                                        (
                                            WireGuardDecision::Allow,
                                            String::from("eval-allow-p2"),
                                            String::from("OK"),
                                            String::from("approved phase 2"),
                                            Some(chrono::Utc::now().timestamp_millis() + 60_000),
                                        )
                                    } else {
                                        (
                                            WireGuardDecision::Deny,
                                            String::from("eval-deny-p2"),
                                            String::from("APPROVAL_DENIED"),
                                            String::from("denied phase 2"),
                                            None,
                                        )
                                    }
                                } else {
                                    match dec {
                                        MockDecision::Allow => (
                                            WireGuardDecision::Allow,
                                            String::from("eval-allow"),
                                            String::from("OK"),
                                            String::from("ok"),
                                            Some(chrono::Utc::now().timestamp_millis() + 60_000),
                                        ),
                                        MockDecision::RequireApproval { scope } => (
                                            WireGuardDecision::RequireApproval,
                                            scope,
                                            String::from("APPROVAL_REQUIRED"),
                                            String::from("approval required"),
                                            Some(chrono::Utc::now().timestamp_millis() + 120_000),
                                        ),
                                    }
                                };
                            let dto = GuardEvaluateResponseV1_1 {
                                schema_version: CONTRACT_VERSION_V1_1.into(),
                                request_id: rid,
                                authorization_evaluation_id: auth_eval_id,
                                decision,
                                evaluation_id: eval_id,
                                policy_version: "1".into(),
                                policy_revision: 1,
                                reason_code: reason_code.clone(),
                                reason_message: reason_message.clone(),
                                reasons: vec![ReasonEntryV1_1 {
                                    code: reason_code,
                                    message: reason_message,
                                    source: String::from("policy"),
                                }],
                                expires_at_ms,
                                constraints: vec![],
                                audit_ref: String::from("audit:mock-track-b:seq:1"),
                                request_hash: format!("sha256:{}", "a".repeat(64)),
                                signature_sha256: None,
                            };
                            serde_json::to_vec(&dto).unwrap()
                        } else {
                            let dto = match dec {
                                MockDecision::Allow => GuardEvaluateResponse {
                                    schema_version: "unleash.guard.v1".into(),
                                    request_id: rid,
                                    decision: WireGuardDecision::Allow,
                                    evaluation_id: "eval-allow".into(),
                                    policy_version: "1".into(),
                                    reason_code: "OK".into(),
                                    reason_message: "ok".into(),
                                    expires_at_ms: None,
                                    constraints: vec![],
                                    signature_sha256: None,
                                },
                                MockDecision::RequireApproval { scope } => GuardEvaluateResponse {
                                    schema_version: "unleash.guard.v1".into(),
                                    request_id: rid,
                                    decision: WireGuardDecision::RequireApproval,
                                    evaluation_id: scope,
                                    policy_version: "1".into(),
                                    reason_code: "APPROVAL_REQUIRED".into(),
                                    reason_message: "approval required".into(),
                                    expires_at_ms: None,
                                    constraints: vec![],
                                    signature_sha256: None,
                                },
                            };
                            serde_json::to_vec(&dto).unwrap()
                        };
                        let rsp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            payload.len()
                        );
                        let _ = sock.write_all(rsp.as_bytes()).await;
                        let _ = sock.write_all(&payload).await;
                    }
                });
            }
        });
        *state.task.lock().unwrap() = Some(h);
        state
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let e = entry.unwrap();
        let target = dst.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir_recursive(&e.path(), &target);
        } else {
            fs::copy(e.path(), target).unwrap();
        }
    }
}

fn scan_files_for_substrings(root: &Path, needles: &[String]) -> Vec<(PathBuf, String)> {
    fn walk(dir: &Path, needles: &[String], hits: &mut Vec<(PathBuf, String)>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                walk(&p, needles, hits);
            } else if p.is_file()
                && let Ok(bytes) = fs::read(&p)
            {
                for n in needles {
                    if !n.is_empty() && bytes.windows(n.len()).any(|w| w == n.as_bytes()) {
                        hits.push((p.clone(), n.clone()));
                    }
                }
            }
        }
    }
    let mut hits = Vec::new();
    walk(root, needles, &mut hits);
    hits
}

fn make_all_30_canary_args(tag_prefix: &str) -> (Vec<String>, Vec<String>) {
    let c = |id: &str| format!("CANARI-{tag_prefix}-{id}-b0dc79fbafae");
    let raw_canaries = vec![
        c("A01"),
        c("A02"),
        c("A03"),
        c("A04"),
        c("A05"),
        c("A06"),
        c("A07"),
        c("A08"),
        c("A09"),
        c("A10"),
        c("A11"),
        c("A12"),
        c("A13"),
        c("A14"),
        c("A15"),
        c("A16"),
        c("A17"),
        c("A18"),
        c("A19"),
        c("A20"),
        c("A21"),
        c("A22"),
        c("A23"),
        c("A24"),
        c("A25"),
        c("A26"),
        c("A27"),
        c("A28"),
        c("A29"),
        c("A30"),
    ];
    let args = vec![
        "-H".into(),
        format!("Authorization: Bearer {}", c("A01")),
        "--header".into(),
        format!("X-Api-Key: {}", c("A02")),
        "-u".into(),
        format!("alice:{}", c("A03")),
        "-p".into(),
        c("A04"),
        format!("-p{}", c("A05")),
        "--api_key".into(),
        c("A06"),
        format!("--api-key={}", c("A07")),
        "-c".into(),
        format!(
            "curl -H \"Authorization: Bearer {}\" https://example.invalid/",
            c("A08")
        ),
        format!("-HAuthorization: Bearer {}", c("A09")),
        format!("--password={}", c("A10")),
        format!("-ualice:{}", c("A11")),
        format!("https://alice:{}@example.invalid/p", c("A12")),
        "--passphrase".into(),
        c("A13"),
        "-H".into(),
        format!("X-Custom-Auth: {}", c("A14")),
        "-c".into(),
        format!("export PGPASSWORD={}; psql", c("A15")),
        "-d".into(),
        format!("{{\"password\":\"{}\"}}", c("A16")),
        "--data-urlencode".into(),
        format!("client_secret={}", c("A17")),
        "-c".into(),
        format!("mysql -p{} -u root", c("A18")),
        "--oauth2-bearer".into(),
        c("A19"),
        "--proxy-user".into(),
        format!("bob:{}", c("A20")),
        "-b".into(),
        format!("session={}", c("A21")),
        "-e".into(),
        format!("SECRET_KEY={}", c("A22")),
        format!("--header=Authorization: Bearer {}", c("A23")),
        "-H".into(),
        format!("authorization:Bearer {}", c("A24")),
        "-c".into(),
        format!("sshpass -p {} ssh host", c("A25")),
        "-c".into(),
        format!("curl -u alice:{} https://example.invalid/", c("A26")),
        "--token".into(),
        c("A27"),
        "-c".into(),
        format!("TOKEN={} ./run", c("A28")),
        "-c".into(),
        format!(
            "curl --header \"X-Api-Key: {}\" https://example.invalid/",
            c("A29")
        ),
        c("A30"),
    ];
    (args, raw_canaries)
}

#[tokio::test]
async fn track_b_priv001_a02_001_a02_002_default_daemon_propagates_argv_secrets_and_deletes_bootstrap()
 {
    let rdv = local_test_dir("tb-priv-rdv").unwrap();
    fs::set_permissions(rdv.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("tb-priv-data").unwrap();
    let proj_root = data.path().join("project");
    fs::create_dir(&proj_root).unwrap();

    let project = ProjectId::from_u128(0xB101);
    let mission = MissionId::from_u128(0xB102);

    let (_host_guard, launcher) = track_b_host_launcher();

    // Notice: DEFAULT `terminal_canary_secrets: vec![]` (no test-only injection!)
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        terminal_host_launcher: launcher,
        ..DaemonConfig::default()
    })
    .await
    .unwrap() else {
        panic!("daemon expected");
    };
    let mut client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "tb-priv",
    ))
    .await
    .unwrap();
    let auth_gen = client.hello().authority_generation;
    setup_terminal_env(
        &mut client,
        auth_gen,
        project,
        mission,
        &proj_root,
        4,
        60_000,
    )
    .await;

    let s_token = "CANARI-TB-TOK-778899aabbcc";
    let s_pass = "CANARI-TB-PAS-112233ddeeff";
    let s_pg = "CANARI-TB-PG-445566778899";
    let s_bearer = "CANARI-TB-BR-998877665544";
    let s_pos = "CANARI-TB-POS-abcdef123456";

    let tid = TerminalId::from_u128(0xB103);
    client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(20),
            command_id: CommandId::from_u128(20),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: tid.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "AcquireTerminal".into(),
            payload: obj(json!({
                "mission_id": mission,
                "invocation_id": null,
                "purpose_key": "tb-priv-spool",
                "reuse_policy": "reuse_compatible",
                "scope_id": project.to_string(),
                "scope_revision": 2,
                "worktree_id": null,
                "cwd": ".",
                "program": "/bin/sh",
                "arguments": [
                    "-c",
                    "printf 'EMIT:%s:%s:%s:%s:%s:DONE\\n' \"$1\" \"$3\" \"$4\" \"$6\" \"$7\"; sleep 1",
                    "--",
                    format!("--token={s_token}"),
                    "--passphrase",
                    s_pass,
                    format!("export PGPASSWORD={s_pg};"),
                    "-H",
                    format!("Authorization: Bearer {s_bearer}"),
                    s_pos,
                    "--exact"
                ],
                "environment_profile_id": "audit-term",
                "pty": {"rows": 24, "cols": 80},
                "readiness": {"kind": "process_started", "timeout_ms": 10_000}
            })),
        })
        .await
        .unwrap();

    // Poll ReadTerminalLog until `:DONE` arrives
    let deadline = Instant::now() + Duration::from_secs(10);
    let (log_text, redaction_count) = loop {
        if let Ok(resp) = client
            .query(&QueryEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(21),
                query_type: "ReadTerminalLog".into(),
                project_id: Some(project),
                payload: obj(json!({"terminal_id": tid, "after_offset": 0, "max_bytes": 16384})),
            })
            .await
        {
            let text = resp.result["text"].as_str().unwrap_or("").to_owned();
            if text.contains(":DONE") {
                let rc = resp.result["log"]["redaction_count"].as_u64().unwrap_or(0);
                break (text, rc);
            }
        }
        assert!(
            Instant::now() < deadline,
            "timeout waiting for terminal output"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    };

    // PRIV-001 & A02-002: recognized argv secret values MUST be automatically masked in LogSpool!
    assert!(
        redaction_count >= 5,
        "expected >= 5 automatic argv redactions in LogSpool, got {redaction_count}; log={log_text:?}"
    );
    for secret in [s_token, s_pass, s_pg, s_bearer, s_pos] {
        assert!(
            !log_text.contains(secret),
            "PRIV-001/A02-002 violated: ReadTerminalLog leaked {secret}: {log_text:?}"
        );
    }

    // A02-001: bootstrap.json must NOT remain on disk after host startup
    for entry in fs::read_dir(data.path().join("process-hosts")).unwrap() {
        let bs = entry.unwrap().path().join("bootstrap.json");
        assert!(
            !bs.exists(),
            "A02-001 violated: bootstrap.json persisted on disk at {}",
            bs.display()
        );
    }

    handle.shutdown_graceful("done").await.unwrap();

    // After daemon shutdown, ZERO canaries anywhere under data_root (SQLite, WAL, spool, process-hosts)
    let all_secrets: Vec<String> = [s_token, s_pass, s_pg, s_bearer, s_pos]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let hits = scan_files_for_substrings(data.path(), &all_secrets);
    assert!(
        hits.is_empty(),
        "A02-001/002/003 violated: raw secrets found under data_root after shutdown: {hits:?}"
    );
}

#[tokio::test]
async fn track_b_a02_102_backup_rejects_unredacted_terminal_args_and_cleanly_restores_all_30_forms()
{
    let rdv1 = local_test_dir("tb-bkp1-rdv").unwrap();
    fs::set_permissions(rdv1.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let data1 = local_test_dir("tb-bkp1-data").unwrap();
    let proj_root1 = data1.path().join("project");
    fs::create_dir(&proj_root1).unwrap();

    let project = ProjectId::from_u128(0xB201);
    let mission = MissionId::from_u128(0xB202);
    let (_host_guard, launcher) = track_b_host_launcher();

    let DaemonStartOutcome::Started(h1) = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data1.path().to_path_buf()),
        rendezvous_dir: Some(rdv1.path().to_path_buf()),
        terminal_host_launcher: launcher,
        ..DaemonConfig::default()
    })
    .await
    .unwrap() else {
        panic!("daemon 1 expected");
    };
    let mut cli1 = UnleashClient::connect(ClientConfig::new(
        h1.socket_path().to_path_buf(),
        ClientKind::Cli,
        "tb-bkp1",
    ))
    .await
    .unwrap();
    let auth1 = cli1.hello().authority_generation;
    setup_terminal_env(&mut cli1, auth1, project, mission, &proj_root1, 4, 60_000).await;

    let (args30, canaries30) = make_all_30_canary_args("B2");
    let mut full_args = vec!["-c".to_owned(), "sleep 30".to_owned(), "--".to_owned()];
    full_args.extend(args30);

    let tid = TerminalId::from_u128(0xB203);
    cli1.send_command(&CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(30),
        command_id: CommandId::from_u128(30),
        authority_generation: auth1,
        actor_ref: None,
        project_id: Some(project),
        aggregate_id: tid.as_uuid(),
        expected_revision: Revision::INITIAL,
        command_type: "AcquireTerminal".into(),
        payload: obj(json!({
            "mission_id": mission,
            "invocation_id": null,
            "purpose_key": "bkp-30-forms",
            "reuse_policy": "reuse_compatible",
            "scope_id": project.to_string(),
            "scope_revision": 2,
            "worktree_id": null,
            "cwd": ".",
            "program": "/bin/sh",
            "arguments": full_args,
            "environment_profile_id": "audit-term",
            "pty": {"rows": 24, "cols": 80},
            "readiness": {"kind": "process_started", "timeout_ms": 10_000}
        })),
    })
    .await
    .unwrap();

    // Wait for process_run_uuid & launch completion, then ReleaseTerminal so backup/restore isn't blocked by active executor
    let launch_dl = Instant::now() + Duration::from_secs(10);
    let (run_uuid, lease_id, fence) = loop {
        let db = Connection::open_with_flags(
            data1.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let row: Option<(String, String, Option<String>, i64)> = db
            .query_row(
                "SELECT t.process_run_uuid, t.lease_id, t.dispatch_id, l.fence
                 FROM terminal_allocations t
                 JOIN resource_leases l ON l.lease_id = t.lease_id
                 WHERE t.terminal_id = ?1",
                [tid.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .ok();
        if let Some((ru, lid, Some(_), f)) = row {
            // Ensure session exists too
            let sess_ok: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM terminal_sessions WHERE terminal_id = ?1)",
                    [tid.to_string()],
                    |r| r.get(0),
                )
                .unwrap_or(false);
            if sess_ok {
                break (ru, lid, f);
            }
        }
        assert!(
            Instant::now() < launch_dl,
            "terminal never reached launch_resolved"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };

    cli1.send_command(&CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(31),
        command_id: CommandId::from_u128(31),
        authority_generation: auth1,
        actor_ref: None,
        project_id: Some(project),
        aggregate_id: tid.as_uuid(),
        expected_revision: Revision::new(0),
        command_type: "ReleaseTerminal".into(),
        payload: obj(json!({
            "terminal_id": tid,
            "process_run_uuid": run_uuid,
            "lease_id": lease_id,
            "fence": fence
        })),
    })
    .await
    .unwrap();

    // Wait briefly for ReleaseTerminal observer before RequestBackup
    tokio::time::sleep(Duration::from_millis(150)).await;

    let backup_id = BackupId::from_u128(0xB204);
    cli1.send_command(&CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(32),
        command_id: CommandId::from_u128(32),
        authority_generation: auth1,
        actor_ref: None,
        project_id: None,
        aggregate_id: backup_id.as_uuid(),
        expected_revision: Revision::INITIAL,
        command_type: "RequestBackup".into(),
        payload: Map::new(),
    })
    .await
    .unwrap();

    let manifest_digest: String = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let r = cli1
                .query(&QueryEnvelope {
                    protocol_version: ProtocolVersion,
                    request_id: RequestId::from_u128(33),
                    query_type: "GetBackupManifest".into(),
                    project_id: None,
                    payload: obj(json!({"backup_id": backup_id})),
                })
                .await
                .unwrap();
            if r.result["state"] == "completed" {
                break r.result["manifest_digest"].as_str().unwrap().to_owned();
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();

    let bkp_dir = data1.path().join("backups").join(backup_id.to_string());
    let bkp_hits = scan_files_for_substrings(&bkp_dir, &canaries30);
    assert!(
        bkp_hits.is_empty(),
        "A02-003/A02-102 violated: backup dir contains raw canaries: {bkp_hits:?}"
    );

    // Simulate a legacy unredacted backup copy with an unredacted `--passphrase` in db.sqlite -> ValidateBackup MUST reject!
    let legacy_bkp_id = BackupId::from_u128(0xB205);
    let legacy_dir = data1.path().join("backups").join(legacy_bkp_id.to_string());
    copy_dir_recursive(&bkp_dir, &legacy_dir);
    let legacy_man_path = legacy_dir.join("manifest.json");
    let mut legacy_man: Value =
        serde_json::from_slice(&fs::read(&legacy_man_path).unwrap()).unwrap();
    legacy_man["backup_id"] = json!(legacy_bkp_id.to_string());
    fs::write(
        &legacy_man_path,
        serde_json::to_vec_pretty(&legacy_man).unwrap(),
    )
    .unwrap();
    {
        let leg_conn = Connection::open(legacy_dir.join("db.sqlite")).unwrap();
        let trigger_sqls: Vec<(String, String)> = leg_conn
            .prepare("SELECT name, sql FROM sqlite_master WHERE type = 'trigger' AND sql IS NOT NULL ORDER BY rowid")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let existing_ctx: String = leg_conn
            .query_row(
                "SELECT context_json FROM terminal_allocations WHERE terminal_id = ?1",
                [tid.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        let mut ctx_val: Value = serde_json::from_str(&existing_ctx).unwrap();
        ctx_val["preparation"]["process_spec"]["arguments"] =
            json!(["--passphrase", "LEGACY_UNREDACTED_SECRET_999"]);
        let new_ctx = serde_json::to_string(&ctx_val).unwrap();
        for (tname, _) in &trigger_sqls {
            leg_conn
                .execute_batch(&format!("DROP TRIGGER IF EXISTS {tname};"))
                .unwrap();
        }
        leg_conn
            .execute(
                "UPDATE terminal_allocations SET context_json = ?1 WHERE terminal_id = ?2",
                [new_ctx, tid.to_string()],
            )
            .unwrap();
        for (_, tsql) in &trigger_sqls {
            leg_conn.execute_batch(tsql).unwrap();
        }
    }
    let val_legacy = cli1
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(34),
            command_id: CommandId::from_u128(34),
            authority_generation: auth1,
            actor_ref: None,
            project_id: None,
            aggregate_id: legacy_bkp_id.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "ValidateBackup".into(),
            payload: obj(json!({
                "backup_id": legacy_bkp_id,
                "manifest_path": legacy_man_path.to_string_lossy()
            })),
        })
        .await;
    assert!(
        matches!(
            val_legacy,
            Err(ClientError::Remote(ref e))
                if e.reason_code == Some(ReasonCode::StorageCorrupt)
                    && e.message.contains("arguments de terminal")
        ),
        "A02-102 violated: ValidateBackup must reject unredacted terminal args with ReasonCode::StorageCorrupt, got {val_legacy:?}"
    );

    // Cross-root restore of clean post-fix backup -> succeeds & contains ZERO canaries
    let rdv2 = local_test_dir("tb-bkp2-rdv").unwrap();
    fs::set_permissions(rdv2.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let data2 = local_test_dir("tb-bkp2-data").unwrap();
    let bkp_copy = data2.path().join("backups").join(backup_id.to_string());
    copy_dir_recursive(&bkp_dir, &bkp_copy);

    h1.shutdown_graceful("src done").await.unwrap();

    let DaemonStartOutcome::Started(h2) = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data2.path().to_path_buf()),
        rendezvous_dir: Some(rdv2.path().to_path_buf()),
        ..DaemonConfig::default()
    })
    .await
    .unwrap() else {
        panic!("daemon 2 expected");
    };
    let mut cli2 = UnleashClient::connect(ClientConfig::new(
        h2.socket_path().to_path_buf(),
        ClientKind::Cli,
        "tb-bkp2",
    ))
    .await
    .unwrap();
    let auth2 = cli2.hello().authority_generation;

    let rest_cmd_id = CommandId::from_u128(40);
    let rest_rcpt = cli2
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(40),
            command_id: rest_cmd_id,
            authority_generation: auth2,
            actor_ref: None,
            project_id: None,
            aggregate_id: backup_id.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "RestoreBackup".into(),
            payload: obj(json!({
                "backup_id": backup_id,
                "expected_manifest_digest": manifest_digest,
                "confirm_exclusive_recovery": true,
                "reason": "A02-102 cross-root verification"
            })),
        })
        .await
        .unwrap();
    assert_eq!(rest_rcpt.state, ReceiptState::Accepted);

    h2.shutdown_graceful("dst done").await.unwrap();

    let restored_hits = scan_files_for_substrings(data2.path(), &canaries30);
    assert!(
        restored_hits.is_empty(),
        "A02-102 violated: restored data_root contains raw canaries: {restored_hits:?}"
    );
}

#[tokio::test]
async fn track_b_priv003_https_mtls_fails_closed_without_client_cert_and_connects_with_real_mtls() {
    let pki_dir = local_test_dir("tb-mtls-pki").unwrap();
    let root = pki_dir.path().to_path_buf();
    let openssl = if Path::new("/usr/bin/openssl").is_file() {
        "/usr/bin/openssl"
    } else {
        "openssl"
    };
    let run_ossl = |args: &[&str]| {
        let out = StdCommand::new(openssl)
            .args(args)
            .current_dir(&root)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "openssl {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    fs::write(
        root.join("ext.cnf"),
        "[req]\ndistinguished_name=dn\n[dn]\n\
         [ca]\nbasicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\n\
         [server]\nbasicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:localhost,IP:127.0.0.1\n\
         [client]\nbasicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=clientAuth\n",
    )
    .unwrap();
    for k in ["ca.key", "server.key", "client.key"] {
        run_ossl(&[
            "ecparam",
            "-name",
            "prime256v1",
            "-genkey",
            "-noout",
            "-out",
            k,
        ]);
    }
    run_ossl(&[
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
        "/CN=TB-CA",
        "-config",
        "ext.cnf",
        "-extensions",
        "ca",
    ]);
    for (name, ext) in [("server", "server"), ("client", "client")] {
        run_ossl(&[
            "req",
            "-new",
            "-key",
            &format!("{name}.key"),
            "-out",
            &format!("{name}.csr"),
            "-subj",
            &format!("/CN={name}"),
            "-config",
            "ext.cnf",
        ]);
        run_ossl(&[
            "x509",
            "-req",
            "-in",
            &format!("{name}.csr"),
            "-CA",
            "ca.crt",
            "-CAkey",
            "ca.key",
            "-CAcreateserial",
            "-out",
            &format!("{name}.crt"),
            "-days",
            "1",
            "-sha256",
            "-extfile",
            "ext.cnf",
            "-extensions",
            ext,
        ]);
        run_ossl(&[
            "pkcs8",
            "-topk8",
            "-nocrypt",
            "-in",
            &format!("{name}.key"),
            "-out",
            &format!("{name}.p8.pem"),
        ]);
    }
    run_ossl(&["x509", "-in", "ca.crt", "-outform", "DER", "-out", "ca.der"]);
    run_ossl(&[
        "x509",
        "-in",
        "server.crt",
        "-outform",
        "DER",
        "-out",
        "server.der",
    ]);
    run_ossl(&[
        "pkcs8",
        "-topk8",
        "-nocrypt",
        "-in",
        "server.key",
        "-outform",
        "DER",
        "-out",
        "server.key.der",
    ]);

    let ca_pem = fs::read_to_string(root.join("ca.crt")).unwrap();
    let client_cert_pem = fs::read_to_string(root.join("client.crt")).unwrap();
    let client_key_pem = fs::read_to_string(root.join("client.p8.pem")).unwrap();

    let ca_der = CertificateDer::from(fs::read(root.join("ca.der")).unwrap());
    let mut client_roots = RootCertStore::empty();
    client_roots.add(ca_der).unwrap();
    let provider = Arc::new(aws_lc_rs::default_provider());
    let verifier =
        WebPkiClientVerifier::builder_with_provider(Arc::new(client_roots), Arc::clone(&provider))
            .build()
            .unwrap();
    let server_cert = CertificateDer::from(fs::read(root.join("server.der")).unwrap());
    let server_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
        fs::read(root.join("server.key.der")).unwrap(),
    ));
    let tls_cfg = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])
        .unwrap()
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![server_cert], server_key)
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(tls_cfg));
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mtls_url = format!("https://127.0.0.1:{}", tcp.local_addr().unwrap().port());
    let seen_mtls = Arc::new(AtomicUsize::new(0));
    let seen_bg = Arc::clone(&seen_mtls);
    let srv_task = tokio::spawn(async move {
        while let Ok((stream, _)) = tcp.accept().await {
            let acc = acceptor.clone();
            let cnt = Arc::clone(&seen_bg);
            tokio::spawn(async move {
                let Ok(mut tls) = acc.accept(stream).await else {
                    return;
                };
                cnt.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0_u8; 4096];
                let Ok(n) = tls.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                let head = String::from_utf8_lossy(&buf[..n]);
                let first_line = head.lines().next().unwrap_or("");
                let path = first_line.split_whitespace().nth(1).unwrap_or("");
                if path == "/v1/capabilities" {
                    let rsp =
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = tls.write_all(rsp).await;
                    let _ = tls.shutdown().await;
                    return;
                }
                let dto = GuardHealthResponse {
                    schema_version: "unleash.guard.v1".into(),
                    status: WireHealthStatus::Healthy,
                    contract_version: "unleash.guard.v1".into(),
                    policy_version: "1".into(),
                    checked_at_ms: chrono::Utc::now().timestamp_millis(),
                    signature_sha256: None,
                };
                let body = serde_json::to_vec(&dto).unwrap();
                let rsp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = tls.write_all(rsp.as_bytes()).await;
                let _ = tls.write_all(&body).await;
                let _ = tls.shutdown().await;
            });
        }
    });

    let rdv = local_test_dir("tb-mtls-rdv").unwrap();
    fs::set_permissions(rdv.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("tb-mtls-data").unwrap();
    let keyring = Arc::new(LocalSecureKeyring::new());

    let bearer_only_ref = SecretRef::new("os-secret:ovpt/tb-mtls-bearer-only").unwrap();
    keyring
        .store(
            &bearer_only_ref,
            SecretString::from(json!({"bearer_token": "tok-no-cert-12345"}).to_string()),
        )
        .unwrap();

    let mtls_ref = SecretRef::new("os-secret:ovpt/tb-mtls-full").unwrap();
    keyring
        .store(
            &mtls_ref,
            SecretString::from(
                json!({
                    "bearer_token": "tok-with-mtls-99999",
                    "client_cert_pem": client_cert_pem,
                    "client_key_pem": client_key_pem,
                    "ca_cert_pem": ca_pem,
                })
                .to_string(),
            ),
        )
        .unwrap();

    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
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
        "tb-mtls",
    ))
    .await
    .unwrap();
    let auth = client.hello().authority_generation;

    // 1. PRIV-003: ConfigureGuard with https_mtls & secret_ref_id=null MUST fail closed (InvalidArgument)!
    let no_secret_res = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(50),
            command_id: CommandId::from_u128(50),
            authority_generation: auth,
            actor_ref: None,
            project_id: None,
            aggregate_id: auth.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "ConfigureGuard".into(),
            payload: obj(json!({"config": {
                "config_id": "default",
                "guard_mode": "guard_required",
                "endpoint": mtls_url,
                "transport": "https_mtls",
                "secret_ref_id": null,
                "evaluate_timeout_ms": 1500,
                "health_check_interval_s": 30,
                "decision_cache_max_age_s": 0,
                "fallback_policy_ref": null,
                "guard_mapping_profile": "none_accepted",
                "reason": "must fail closed without client identity"
            }})),
        })
        .await;
    assert!(
        matches!(no_secret_res, Err(ClientError::Remote(ref e)) if e.code == ErrorCode::InvalidArgument),
        "PRIV-003 violated: https_mtls with null secret_ref_id must fail closed: {no_secret_res:?}"
    );

    // Register both SecretReferences
    client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(51),
            command_id: CommandId::from_u128(51),
            authority_generation: auth,
            actor_ref: None,
            project_id: None,
            aggregate_id: uuid::Uuid::from_u128(0xB301),
            expected_revision: Revision::INITIAL,
            command_type: "SetSecretReference".into(),
            payload: obj(json!({
                "secret_ref_id": "mtls-bearer-only",
                "opaque_secret_ref": bearer_only_ref.as_opaque_str(),
                "target_kind": "guard_config",
                "target_id": "default",
                "scope_kind": "user",
                "scope_id": "default",
                "reason": "client token without tls cert"
            })),
        })
        .await
        .unwrap();
    client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(52),
            command_id: CommandId::from_u128(52),
            authority_generation: auth,
            actor_ref: None,
            project_id: None,
            aggregate_id: uuid::Uuid::from_u128(0xB302),
            expected_revision: Revision::INITIAL,
            command_type: "SetSecretReference".into(),
            payload: obj(json!({
                "secret_ref_id": "mtls-full",
                "opaque_secret_ref": mtls_ref.as_opaque_str(),
                "target_kind": "guard_config",
                "target_id": "default",
                "scope_kind": "user",
                "scope_id": "default",
                "reason": "full mtls identity"
            })),
        })
        .await
        .unwrap();

    // 2. Configure with bearer-only secret under https_mtls -> ReadGuardHealth fails closed (`unavailable`)
    client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(53),
            command_id: CommandId::from_u128(53),
            authority_generation: auth,
            actor_ref: None,
            project_id: None,
            aggregate_id: auth.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "ConfigureGuard".into(),
            payload: obj(json!({"config": {
                "config_id": "default",
                "guard_mode": "guard_required",
                "endpoint": mtls_url,
                "transport": "https_mtls",
                "secret_ref_id": "mtls-bearer-only",
                "evaluate_timeout_ms": 1500,
                "health_check_interval_s": 30,
                "decision_cache_max_age_s": 0,
                "fallback_policy_ref": null,
                "guard_mapping_profile": "none_accepted",
                "reason": "client bundle missing tls cert must fail closed"
            }})),
        })
        .await
        .unwrap();
    let h_fail = client
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(54),
            query_type: "ReadGuardHealth".into(),
            project_id: None,
            payload: Map::new(),
        })
        .await
        .unwrap();
    assert_eq!(h_fail.result["health_status"], "unavailable");
    assert_eq!(seen_mtls.load(Ordering::SeqCst), 0);

    // 3. Configure with full client cert + key + CA -> real TLS 1.3 mTLS handshake succeeds -> `healthy`!
    client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(55),
            command_id: CommandId::from_u128(55),
            authority_generation: auth,
            actor_ref: None,
            project_id: None,
            aggregate_id: auth.as_uuid(),
            expected_revision: Revision::new(1),
            command_type: "ConfigureGuard".into(),
            payload: obj(json!({"config": {
                "config_id": "default",
                "guard_mode": "guard_required",
                "endpoint": mtls_url,
                "transport": "https_mtls",
                "secret_ref_id": "mtls-full",
                "evaluate_timeout_ms": 2000,
                "health_check_interval_s": 30,
                "decision_cache_max_age_s": 0,
                "fallback_policy_ref": null,
                "guard_mapping_profile": "none_accepted",
                "reason": "valid mtls cert and key"
            }})),
        })
        .await
        .unwrap();
    let h_ok = client
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(56),
            query_type: "ReadGuardHealth".into(),
            project_id: None,
            payload: Map::new(),
        })
        .await
        .unwrap();
    assert_eq!(h_ok.result["health_status"], "healthy");
    assert!(seen_mtls.load(Ordering::SeqCst) >= 1);

    srv_task.abort();
    handle.shutdown_graceful("mtls done").await.unwrap();
}

#[tokio::test]
async fn track_b_a04_106_deny_terminal_approval_retires_allocation_and_releases_three_pool_reservations()
 {
    let rdv = local_test_dir("tb-106-rdv").unwrap();
    fs::set_permissions(rdv.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("tb-106-data").unwrap();
    let proj_root = data.path().join("project");
    fs::create_dir(&proj_root).unwrap();

    let guard = MockHttpGuard::start(MockDecision::RequireApproval {
        scope: uuid::Uuid::from_u128(0xB400_1000).to_string(),
    })
    .await;
    let project = ProjectId::from_u128(0xB401);
    let mission = MissionId::from_u128(0xB402);

    let (_host_guard, launcher) = track_b_host_launcher();

    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        allow_loopback_http_guard: true,
        terminal_host_launcher: launcher,
        ..DaemonConfig::default()
    })
    .await
    .unwrap() else {
        panic!("daemon expected");
    };
    let mut client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "tb-106",
    ))
    .await
    .unwrap();
    let auth = client.hello().authority_generation;

    // Pool limit = 3 (`max_hosts=3, max_processes=3, max_ptys=3`)
    setup_terminal_env(&mut client, auth, project, mission, &proj_root, 3, 60_000).await;

    client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(60),
            command_id: CommandId::from_u128(60),
            authority_generation: auth,
            actor_ref: None,
            project_id: None,
            aggregate_id: auth.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "ConfigureGuard".into(),
            payload: obj(json!({"config": {
                "config_id": "default",
                "guard_mode": "guard_required",
                "endpoint": guard.addr,
                "transport": "https_tls",
                "secret_ref_id": null,
                "evaluate_timeout_ms": 2000,
                "health_check_interval_s": 30,
                "decision_cache_max_age_s": 0,
                "fallback_policy_ref": null,
                "guard_mapping_profile": "unleash.guard_mapping.approval_v1",
                "reason": "approval for pool limit test"
            }})),
        })
        .await
        .unwrap();

    // Perform 3 consecutive AcquireTerminal -> RequireApproval -> ResolveActionApproval(Deny)
    for idx in 1_u128..=3 {
        let tid = TerminalId::from_u128(0xB410 + idx);
        let cmd_n = 70 + idx * 10;
        client
            .send_command(&CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(cmd_n),
                command_id: CommandId::from_u128(cmd_n),
                authority_generation: auth,
                actor_ref: None,
                project_id: Some(project),
                aggregate_id: tid.as_uuid(),
                expected_revision: Revision::INITIAL,
                command_type: "AcquireTerminal".into(),
                payload: obj(json!({
                    "mission_id": mission,
                    "invocation_id": null,
                    "purpose_key": format!("deny-cap-{idx}"),
                    "reuse_policy": "reuse_compatible",
                    "scope_id": project.to_string(),
                    "scope_revision": 2,
                    "worktree_id": null,
                    "cwd": ".",
                    "program": "/bin/sh",
                    "arguments": ["-c", "echo never"],
                    "environment_profile_id": "audit-term",
                    "pty": {"rows": 24, "cols": 80},
                    "readiness": {"kind": "process_started", "timeout_ms": 10_000}
                })),
            })
            .await
            .unwrap();

        let dl = Instant::now() + Duration::from_secs(5);
        let (aid_s, scope, dig, rev) = loop {
            let db = Connection::open_with_flags(
                data.path().join("unleash-authority.db"),
                OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .unwrap();
            let row: Option<(String, String, Option<String>, String, i64)> = db
                .query_row(
                    "SELECT a.action_id, a.state, a.approval_scope, a.payload_hash, a.revision
                     FROM terminal_allocations t JOIN actions a ON a.action_id = t.action_id
                     WHERE t.terminal_id = ?1",
                    [tid.to_string()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .ok();
            if let Some((aid, st, Some(sc), d, rv)) = row
                && st == "approval_required"
            {
                break (aid, sc, d, rv);
            }
            assert!(Instant::now() < dl);
            tokio::time::sleep(Duration::from_millis(20)).await;
        };

        let aid: ActionId = aid_s.parse().unwrap();
        // Send Deny with bad expected_revision on first iteration -> must fail without mutating DB or leaking prep pin!
        if idx == 1 {
            let bad_deny = client
                .send_command(&CommandEnvelope {
                    protocol_version: ProtocolVersion,
                    request_id: RequestId::from_u128(cmd_n + 50),
                    command_id: CommandId::from_u128(cmd_n + 50),
                    authority_generation: auth,
                    actor_ref: None,
                    project_id: Some(project),
                    aggregate_id: aid.as_uuid(),
                    expected_revision: Revision::new(u64::try_from(rev).unwrap() + 99),
                    command_type: "ResolveActionApproval".into(),
                    payload: obj(json!({
                        "action_id": aid,
                        "approval_scope": scope,
                        "payload_digest": dig,
                        "decision": "deny",
                        "reason": "stale revision deny"
                    })),
                })
                .await;
            assert!(
                bad_deny.is_err(),
                "ResolveActionApproval(Deny) with bad expected_revision must fail"
            );
            let db = Connection::open_with_flags(
                data.path().join("unleash-authority.db"),
                OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .unwrap();
            let (a_st, t_st, held_pins): (String, String, i64) = db
                .query_row(
                    "SELECT a.state, t.state,
                            (SELECT COUNT(*) FROM object_pins
                             WHERE owner_kind = 'terminal_disposition_observation'
                               AND state IN ('held', 'reconciling'))
                     FROM actions a JOIN terminal_allocations t ON t.action_id = a.action_id
                     WHERE a.action_id = ?1",
                    [aid.to_string()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap();
            assert_eq!(
                (a_st.as_str(), t_st.as_str()),
                ("approval_required", "allocated")
            );
            assert_eq!(
                held_pins, 0,
                "failed Deny must release temporary disposition pin"
            );
        }

        let rcpt = client
            .send_command(&CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(cmd_n + 1),
                command_id: CommandId::from_u128(cmd_n + 1),
                authority_generation: auth,
                actor_ref: None,
                project_id: Some(project),
                aggregate_id: aid.as_uuid(),
                expected_revision: Revision::new(u64::try_from(rev).unwrap()),
                command_type: "ResolveActionApproval".into(),
                payload: obj(json!({
                    "action_id": aid,
                    "approval_scope": scope,
                    "payload_digest": dig,
                    "decision": "deny",
                    "reason": "operator denied"
                })),
            })
            .await
            .unwrap();
        assert_eq!(rcpt.state, ReceiptState::Completed);

        let db = Connection::open_with_flags(
            data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let (t_state, held_pins): (String, i64) = db
            .query_row(
                "SELECT t.state,
                        (SELECT COUNT(*) FROM object_pins
                         WHERE owner_kind = 'terminal_disposition_observation'
                           AND state IN ('held', 'reconciling'))
                 FROM terminal_allocations t WHERE t.terminal_id = ?1",
                [tid.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            t_state, "retired",
            "A04-106 violated: denied terminal_allocation {tid} stayed '{t_state}'"
        );
        assert_eq!(
            held_pins, 0,
            "A04-106: disposition pin must be released after single-TX Deny"
        );
        let held_count: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM capacity_reservations WHERE state != 'released'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            held_count, 0,
            "A04-106 violated: {held_count} unreleased capacity_reservations after Deny"
        );
    }

    // 4th AcquireTerminal MUST succeed without CapacityBlocked because all 3 slots were released!
    *guard.decision.lock().unwrap() = MockDecision::Allow;
    let tid4 = TerminalId::from_u128(0xB420);
    let rcpt4 = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(150),
            command_id: CommandId::from_u128(150),
            authority_generation: auth,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: tid4.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "AcquireTerminal".into(),
            payload: obj(json!({
                "mission_id": mission,
                "invocation_id": null,
                "purpose_key": "after-three-denies",
                "reuse_policy": "reuse_compatible",
                "scope_id": project.to_string(),
                "scope_revision": 2,
                "worktree_id": null,
                "cwd": ".",
                "program": "/bin/sh",
                "arguments": ["-c", "echo fourth ok"],
                "environment_profile_id": "audit-term",
                "pty": {"rows": 24, "cols": 80},
                "readiness": {"kind": "process_started", "timeout_ms": 10_000}
            })),
        })
        .await
        .unwrap();
    assert_eq!(rcpt4.state, ReceiptState::Accepted);

    handle.shutdown_graceful("106 done").await.unwrap();
}

#[tokio::test]
async fn track_b_a04_105_post_expiry_terminal_approval_rejects_clearly_terminates_action_and_frees_capacity()
 {
    let rdv = local_test_dir("tb-105-rdv").unwrap();
    fs::set_permissions(rdv.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("tb-105-data").unwrap();
    let proj_root = data.path().join("project");
    fs::create_dir(&proj_root).unwrap();

    let clock = Arc::new(ManualClock::new(1_760_000_000_000));
    let guard = MockHttpGuard::start(MockDecision::RequireApproval {
        scope: uuid::Uuid::from_u128(0xB500_1000).to_string(),
    })
    .await;
    let project = ProjectId::from_u128(0xB501);
    let mission = MissionId::from_u128(0xB502);

    let (_host_guard, launcher) = track_b_host_launcher();

    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        allow_loopback_http_guard: true,
        store_overrides: StoreOverrides {
            clock: Some(Arc::clone(&clock) as Arc<_>),
            ..StoreOverrides::default()
        },
        terminal_host_launcher: launcher,
        ..DaemonConfig::default()
    })
    .await
    .unwrap() else {
        panic!("daemon expected");
    };
    let mut client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "tb-105",
    ))
    .await
    .unwrap();
    let auth = client.hello().authority_generation;

    // Set lease_ttl_ms = 5_000 (5s) and pool max = 1
    setup_terminal_env(&mut client, auth, project, mission, &proj_root, 1, 5_000).await;

    client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(60),
            command_id: CommandId::from_u128(60),
            authority_generation: auth,
            actor_ref: None,
            project_id: None,
            aggregate_id: auth.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "ConfigureGuard".into(),
            payload: obj(json!({"config": {
                "config_id": "default",
                "guard_mode": "guard_required",
                "endpoint": guard.addr,
                "transport": "https_tls",
                "secret_ref_id": null,
                "evaluate_timeout_ms": 2000,
                "health_check_interval_s": 30,
                "decision_cache_max_age_s": 0,
                "fallback_policy_ref": null,
                "guard_mapping_profile": "unleash.guard_mapping.approval_v1",
                "reason": "approval expiry test"
            }})),
        })
        .await
        .unwrap();

    let tid = TerminalId::from_u128(0xB503);
    client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(70),
            command_id: CommandId::from_u128(70),
            authority_generation: auth,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: tid.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "AcquireTerminal".into(),
            payload: obj(json!({
                "mission_id": mission,
                "invocation_id": null,
                "purpose_key": "late-approval",
                "reuse_policy": "reuse_compatible",
                "scope_id": project.to_string(),
                "scope_revision": 2,
                "worktree_id": null,
                "cwd": ".",
                "program": "/bin/sh",
                "arguments": ["-c", "echo late"],
                "environment_profile_id": "audit-term",
                "pty": {"rows": 24, "cols": 80},
                "readiness": {"kind": "process_started", "timeout_ms": 2_000}
            })),
        })
        .await
        .unwrap();

    let dl = Instant::now() + Duration::from_secs(5);
    let (aid_s, scope, dig, rev) = loop {
        let db = Connection::open_with_flags(
            data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let row: Option<(String, String, Option<String>, String, i64)> = db
            .query_row(
                "SELECT a.action_id, a.state, a.approval_scope, a.payload_hash, a.revision
                 FROM terminal_allocations t JOIN actions a ON a.action_id = t.action_id
                 WHERE t.terminal_id = ?1",
                [tid.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .ok();
        if let Some((aid, st, Some(sc), d, rv)) = row
            && st == "approval_required"
        {
            break (aid, sc, d, rv);
        }
        assert!(Instant::now() < dl);
        tokio::time::sleep(Duration::from_millis(20)).await;
    };

    // Advance ManualClock well past 5_000ms terminal lease expiry!
    clock.advance_ms(30_000);

    let aid: ActionId = aid_s.parse().unwrap();
    // 1. Expired Approve with WRONG expected_revision MUST return RevisionConflict and leave DB UNMUTATED!
    let bad_rev_res = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(78),
            command_id: CommandId::from_u128(78),
            authority_generation: auth,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: aid.as_uuid(),
            expected_revision: Revision::new(u64::try_from(rev).unwrap() + 42),
            command_type: "ResolveActionApproval".into(),
            payload: obj(json!({
                "action_id": aid,
                "approval_scope": scope,
                "payload_digest": dig,
                "decision": "approve",
                "reason": "wrong revision after expiry"
            })),
        })
        .await;
    assert!(
        matches!(
            bad_rev_res,
            Err(ClientError::Remote(ref err)) if err.code == ErrorCode::RevisionConflict
        ),
        "expired Approve with wrong expected_revision must fail with RevisionConflict, got: {bad_rev_res:?}"
    );
    // 2. Expired Approve with WRONG approval_scope MUST fail ContractViolation without mutating DB!
    let bad_scope_res = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(79),
            command_id: CommandId::from_u128(79),
            authority_generation: auth,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: aid.as_uuid(),
            expected_revision: Revision::new(u64::try_from(rev).unwrap()),
            command_type: "ResolveActionApproval".into(),
            payload: obj(json!({
                "action_id": aid,
                "approval_scope": "wrong:scope:mismatch",
                "payload_digest": dig,
                "decision": "approve",
                "reason": "wrong scope after expiry"
            })),
        })
        .await;
    assert!(
        bad_scope_res.is_err(),
        "expired Approve with wrong approval_scope must fail: {bad_scope_res:?}"
    );
    {
        let db = Connection::open_with_flags(
            data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let (a_st, t_st, held): (String, String, i64) = db
            .query_row(
                "SELECT a.state, t.state, (SELECT COUNT(*) FROM capacity_reservations WHERE state = 'held')
                 FROM actions a JOIN terminal_allocations t ON t.action_id = a.action_id WHERE a.action_id = ?1",
                [aid.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            (a_st.as_str(), t_st.as_str(), held),
            ("approval_required", "allocated", 3),
            "invalid expired Approve requests must NOT mutate action/allocation/capacity before CAS/contract checks"
        );
    }

    // 3. Valid CAS + scope + digest after expiry rejects StaleEpoch AND triggers cleanup!
    let late_approve_res = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(80),
            command_id: CommandId::from_u128(80),
            authority_generation: auth,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: aid.as_uuid(),
            expected_revision: Revision::new(u64::try_from(rev).unwrap()),
            command_type: "ResolveActionApproval".into(),
            payload: obj(json!({
                "action_id": aid,
                "approval_scope": scope,
                "payload_digest": dig,
                "decision": "approve",
                "reason": "too late"
            })),
        })
        .await;

    // A04-105: late approval MUST NOT return Completed + leave action stuck in `authorized`!
    assert!(
        matches!(
            late_approve_res,
            Err(ClientError::Remote(ref err)) if err.reason_code == Some(ReasonCode::StaleEpoch)
        ),
        "A04-105 violated: late ResolveActionApproval(Approve) must return StaleEpoch, got: {late_approve_res:?}"
    );

    let db = Connection::open_with_flags(
        data.path().join("unleash-authority.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let (a_state, t_state): (String, String) = db
        .query_row(
            "SELECT a.state, t.state FROM actions a JOIN terminal_allocations t ON t.action_id = a.action_id WHERE a.action_id = ?1",
            [aid.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(
        matches!(
            a_state.as_str(),
            "cancelled" | "denied" | "observed_failure"
        ),
        "A04-105 violated: action stayed in non-terminal state '{a_state}'"
    );
    assert_eq!(t_state, "retired");
    let held_count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM capacity_reservations WHERE state != 'released'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(held_count, 0);

    // Next AcquireTerminal under Allow with max_slots = 1 succeeds cleanly!
    *guard.decision.lock().unwrap() = MockDecision::Allow;
    let tid2 = TerminalId::from_u128(0xB504);
    let rcpt2 = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(90),
            command_id: CommandId::from_u128(90),
            authority_generation: auth,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: tid2.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "AcquireTerminal".into(),
            payload: obj(json!({
                "mission_id": mission,
                "invocation_id": null,
                "purpose_key": "late-approval",
                "reuse_policy": "reuse_compatible",
                "scope_id": project.to_string(),
                "scope_revision": 2,
                "worktree_id": null,
                "cwd": ".",
                "program": "/bin/sh",
                "arguments": ["-c", "echo recovered"],
                "environment_profile_id": "audit-term",
                "pty": {"rows": 24, "cols": 80},
                "readiness": {"kind": "process_started", "timeout_ms": 2_000}
            })),
        })
        .await
        .unwrap();
    assert_eq!(rcpt2.state, ReceiptState::Accepted);

    handle.shutdown_graceful("105 done").await.unwrap();
}

#[tokio::test]
async fn track_b_a04_105_expired_renewal_approval_rejects_stale_and_disposes_pending_renewal() {
    let rdv = local_test_dir("tb-105-ren-rdv").unwrap();
    fs::set_permissions(rdv.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let data = local_test_dir("tb-105-ren-data").unwrap();
    let proj_root = data.path().join("project");
    fs::create_dir(&proj_root).unwrap();

    let clock = Arc::new(ManualClock::new(1_760_000_000_000));
    let guard = MockHttpGuard::start(MockDecision::Allow).await;
    let project = ProjectId::from_u128(0xB511);
    let mission = MissionId::from_u128(0xB512);

    let (_host_guard, launcher) = track_b_host_launcher();
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        allow_loopback_http_guard: true,
        store_overrides: StoreOverrides {
            clock: Some(Arc::clone(&clock) as Arc<_>),
            ..StoreOverrides::default()
        },
        terminal_host_launcher: launcher,
        ..DaemonConfig::default()
    })
    .await
    .unwrap() else {
        panic!("daemon expected");
    };
    let mut client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "tb-105-ren",
    ))
    .await
    .unwrap();
    let auth = client.hello().authority_generation;

    setup_terminal_env(&mut client, auth, project, mission, &proj_root, 2, 5_000).await;

    client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(60),
            command_id: CommandId::from_u128(60),
            authority_generation: auth,
            actor_ref: None,
            project_id: None,
            aggregate_id: auth.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "ConfigureGuard".into(),
            payload: obj(json!({"config": {
                "config_id": "default",
                "guard_mode": "guard_required",
                "endpoint": guard.addr,
                "transport": "https_tls",
                "secret_ref_id": null,
                "evaluate_timeout_ms": 2000,
                "health_check_interval_s": 30,
                "decision_cache_max_age_s": 0,
                "fallback_policy_ref": null,
                "guard_mapping_profile": "unleash.guard_mapping.approval_v1",
                "reason": "renewal approval expiry test"
            }})),
        })
        .await
        .unwrap();

    // Launch a live terminal under Allow.
    let tid = TerminalId::from_u128(0xB513);
    client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(70),
            command_id: CommandId::from_u128(70),
            authority_generation: auth,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: tid.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "AcquireTerminal".into(),
            payload: obj(json!({
                "mission_id": mission,
                "invocation_id": null,
                "purpose_key": "renewal-expiry",
                "reuse_policy": "reuse_compatible",
                "scope_id": project.to_string(),
                "scope_revision": 2,
                "worktree_id": null,
                "cwd": ".",
                "program": "/bin/sh",
                "arguments": ["-c", "sleep 30"],
                "environment_profile_id": "audit-term",
                "pty": {"rows": 24, "cols": 80},
                "readiness": {"kind": "process_started", "timeout_ms": 2_000}
            })),
        })
        .await
        .unwrap();

    let sess_dl = Instant::now() + Duration::from_secs(10);
    let (run_uuid, lease_id, fence, ctrl_rev) = loop {
        let db = Connection::open_with_flags(
            data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let row: Option<(String, String, i64, i64)> = db
            .query_row(
                "SELECT p.process_run_uuid, s.lease_id, l.fence, s.control_revision
                 FROM terminal_sessions s
                 JOIN processes p ON p.process_id = s.process_id
                 JOIN resource_leases l ON l.lease_id = s.lease_id
                 WHERE s.terminal_id = ?1 AND s.state = 'ready' AND p.state = 'live'",
                [tid.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .ok();
        if let Some((ru, lid, f, cr)) = row {
            break (ru, lid, f, cr);
        }
        assert!(
            Instant::now() < sess_dl,
            "live terminal session did not appear"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };

    // RequireApproval for ResizeTerminal -> wait until ResizeTerminal hits approval_required.
    *guard.decision.lock().unwrap() = MockDecision::RequireApproval {
        scope: uuid::Uuid::from_u128(0xB510_1000).to_string(),
    };
    let resize_cmd = CommandId::from_u128(75);
    client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(75),
            command_id: resize_cmd,
            authority_generation: auth,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: tid.as_uuid(),
            expected_revision: Revision::new(u64::try_from(ctrl_rev).unwrap()),
            command_type: "ResizeTerminal".into(),
            payload: obj(json!({
                "terminal_id": tid,
                "process_run_uuid": run_uuid,
                "lease_id": lease_id,
                "fence": fence,
                "rows": 35,
                "cols": 110
            })),
        })
        .await
        .unwrap();

    let renew_dl = Instant::now() + Duration::from_secs(5);
    let (aid_s, scope, dig, rev) = loop {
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
        if let Some((aid, st, Some(sc), d, rv)) = row
            && st == "approval_required"
        {
            break (aid, sc, d, rv);
        }
        assert!(Instant::now() < renew_dl);
        tokio::time::sleep(Duration::from_millis(20)).await;
    };

    // Advance clock past session lease expiry!
    clock.advance_ms(30_000);

    let aid: ActionId = aid_s.parse().unwrap();
    // 1. Bad expected_revision after expiry -> RevisionConflict, renewal stays prepared + unmutated.
    let bad_rev_res = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(76),
            command_id: CommandId::from_u128(76),
            authority_generation: auth,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: aid.as_uuid(),
            expected_revision: Revision::new(u64::try_from(rev).unwrap() + 10),
            command_type: "ResolveActionApproval".into(),
            payload: obj(json!({
                "action_id": aid,
                "approval_scope": scope,
                "payload_digest": dig,
                "decision": "approve",
                "reason": "wrong rev renewal"
            })),
        })
        .await;
    assert!(matches!(
        bad_rev_res,
        Err(ClientError::Remote(ref err)) if err.code == ErrorCode::RevisionConflict
    ));
    {
        let db = Connection::open_with_flags(
            data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let (a_st, ref_ev): (String, Option<String>) = db
            .query_row(
                "SELECT a.state, r.refusal_event_id FROM terminal_renewal_intents r JOIN actions a ON a.action_id = r.action_id WHERE r.action_id = ?1",
                [aid.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(a_st, "approval_required");
        assert!(ref_ev.is_none());
    }

    // 2. Valid Approve after expiry -> StaleEpoch AND cancels action + disposes pending renewal intent!
    let stale_res = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(77),
            command_id: CommandId::from_u128(77),
            authority_generation: auth,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: aid.as_uuid(),
            expected_revision: Revision::new(u64::try_from(rev).unwrap()),
            command_type: "ResolveActionApproval".into(),
            payload: obj(json!({
                "action_id": aid,
                "approval_scope": scope,
                "payload_digest": dig,
                "decision": "approve",
                "reason": "late renewal approve"
            })),
        })
        .await;
    assert!(
        matches!(
            stale_res,
            Err(ClientError::Remote(ref err)) if err.reason_code == Some(ReasonCode::StaleEpoch)
        ),
        "expired renewal Approve must fail with StaleEpoch, got: {stale_res:?}"
    );

    let db = Connection::open_with_flags(
        data.path().join("unleash-authority.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let (a_state, ref_ev, disp_id): (String, Option<String>, Option<String>) = db
        .query_row(
            "SELECT a.state, r.refusal_event_id, r.dispatch_id
             FROM terminal_renewal_intents r JOIN actions a ON a.action_id = r.action_id
             WHERE r.action_id = ?1",
            [aid.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(a_state, "cancelled");
    assert!(
        ref_ev.is_some(),
        "expired pending renewal approval must set refusal_event_id after StaleEpoch"
    );
    assert!(disp_id.is_none());

    handle.shutdown_graceful("105 renewal done").await.unwrap();
}

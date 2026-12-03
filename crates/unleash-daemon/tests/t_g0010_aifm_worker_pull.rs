// SPDX-License-Identifier: Apache-2.0
//! T-G0010 — Suite de qualification AIFM Worker Pull (Tranche 1, `ADR-24`).
//!
//! Vérifie de bout en bout avec un double HTTPS `mTLS` (`tokio-rustls`) fidèle au contrat
//! `/Volumes/personal_folder/ovpt-aifm/infra/orchestration/{worker_http,missions}.py`, le vrai
//! daemon `unleashd` et le vrai binaire CLI `unleash` :
//! 1. Autonomie complète par défaut sans configuration AIFM ni AI-Guard.
//! 2. Pull réel au démarrage + application + relecture + acquittement `abc@7`, épinglage après
//!    publication de `abc@8` + version locale 2, 0 run avant confirmation et <= 1 effet au départ.
//! 3. `503 MISSION_UNAVAILABLE` avec `Retry-After: 1` (transitoire puis persistant).
//! 4. Digest workflow divergent et en-tête `X-AIFM-Manifest-SHA256` falsifié.
//! 5. Rejet `403 MISSION_NOT_ADMITTED` avant toute mutation daemon.
//! 6. Deux Pods du même `ServiceAccount` (`pod-one` admis vs `pod-two` refusé `403`).
//! 7. Révocation en vol entre `/fetch` et `/acknowledge`.
//! 8. Reprise sur perte de réponse `/acknowledge` via `/acknowledgement` + fichier d'état `0600`.
//! 9. Conflit `409 ACKNOWLEDGEMENT_CONFLICT`, origines hors allowlist, URL non conformes, `.claude/` et permissions `0644`.
//! 10. Coupure avant persistance serveur + rejeu identique avec `max_503_retries = 0`, `503` sur `/acknowledgement` et échéance.
//! 11. Fetch `abc@7` quand `abc@8` est déjà publié et sonde `/acknowledgement` prioritaire sur état `ack_dispatched && !ack_confirmed`.
//! 12. Entrée binaire CLI réelle (`#[ignore]`, `UNLEASH_TEST_CLI_BIN` + `CARGO_BIN_EXE_unleashd`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::indexing_slicing
)]

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio_rustls::rustls::server::WebPkiClientVerifier;
use tokio_rustls::rustls::{RootCertStore, ServerConfig};
use unleash_aifm_bootstrap::{
    AifmBootstrapConfig, AppliedWorkflowReport, BootstrapError, BootstrapOptions,
    run_worker_bootstrap_with_options,
};
use unleash_client::{ClientConfig, UnleashClient};
use unleash_daemon::{DaemonConfig, DaemonHandle, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{CommandId, MissionId, ProjectId, RequestId, Revision, RunId, Sha256Digest};
use unleash_protocol::{
    ClientKind, CommandEnvelope, ProtocolVersion, QueryEnvelope, ReceiptState, from_json_str_strict,
};
use unleash_testkit::{OwnedChild, local_test_dir};
use uuid::Uuid;

// Octets exacts de la fixture `abc` extraits d'`ovpt-aifm/infra/orchestration/test_worker_http.py`.
const FIXTURE_ABC_V7_CONTENT: &str = "{\n  \"schema_version\": \"unleash.workflow.v1.1\",\n  \"workflow_id\": \"abc\",\n  \"version\": 1,\n  \"name\": \"Fixture abc\",\n  \"description\": \"Definition locale sans execution\",\n  \"model_policy\": \"forbidden\",\n  \"bindings\": {},\n  \"budget\": {\n    \"max_duration_seconds\": 60,\n    \"max_step_activations\": 1,\n    \"max_llm_calls\": 0,\n    \"max_output_tokens\": 0,\n    \"max_cost_microusd\": 0,\n    \"max_agent_executions\": 0,\n    \"max_concurrent_action_executions\": 0\n  },\n  \"body\": {\n    \"id\": \"root\",\n    \"kind\": \"fail\",\n    \"code\": \"FIXTURE_FAIL\",\n    \"message\": \"Fin locale de fixture\"\n  },\n  \"completion\": {\n    \"success_when\": {\n      \"op\": \"exists\",\n      \"path\": \"/results/root/status\"\n    }\n  }\n}";
const EXPECTED_ABC_V7_RAW_DIGEST: &str =
    "sha256:47b8b4ac6ba49097d669aaa4856c7ca886422b8797260c3da623cf1411b47e73";
const EXPECTED_ABC_V7_NORMALIZED_DIGEST: &str =
    "sha256:6023892fc2e316a13c44758dbc965fb51af40fa04543999222fad1028b003b35";

const FIXTURE_ABC_V8_LOCAL_V2_CONTENT: &str = "{\n  \"schema_version\": \"unleash.workflow.v1.1\",\n  \"workflow_id\": \"abc\",\n  \"version\": 2,\n  \"name\": \"Fixture abc rev8\",\n  \"description\": \"Revision 8 locale v2 sans execution\",\n  \"model_policy\": \"forbidden\",\n  \"bindings\": {},\n  \"budget\": {\n    \"max_duration_seconds\": 60,\n    \"max_step_activations\": 1,\n    \"max_llm_calls\": 0,\n    \"max_output_tokens\": 0,\n    \"max_cost_microusd\": 0,\n    \"max_agent_executions\": 0,\n    \"max_concurrent_action_executions\": 0\n  },\n  \"body\": {\n    \"id\": \"root\",\n    \"kind\": \"fail\",\n    \"code\": \"FIXTURE_FAIL_V8\",\n    \"message\": \"Fin locale rev8\"\n  },\n  \"completion\": {\n    \"success_when\": {\n      \"op\": \"exists\",\n      \"path\": \"/results/root/status\"\n    }\n  }\n}";

const UNLEASH_REVISION_FIXTURE: &str = "2cc63595453d02f26cd0a8c17d5e8a61de40f295";
const BEARER_TOKEN: &str = "fixture-token";
const POD_ISSUER: &str = "https://issuer.cluster.example.invalid";
const POD_SUBJECT: &str = "system:serviceaccount:aifm-recette:unleash-worker";

struct PkiMaterial {
    _dir: tempfile::TempDir,
    ca_pem_path: PathBuf,
    pod_one_cert_path: PathBuf,
    pod_one_key_path: PathBuf,
    pod_one_fp: String,
    pod_two_cert_path: PathBuf,
    pod_two_key_path: PathBuf,
    pod_two_fp: String,
    bearer_token_path: PathBuf,
    server_config: Arc<ServerConfig>,
}

impl PkiMaterial {
    fn generate() -> Self {
        let dir = local_test_dir("aifm-pki").unwrap();
        let root = dir.path().to_path_buf();
        let openssl_bin = if Path::new("/usr/bin/openssl").is_file() {
            "/usr/bin/openssl"
        } else {
            "openssl"
        };
        let run_openssl = |args: &[&str]| {
            let output = Command::new(openssl_bin)
                .args(args)
                .current_dir(&root)
                .output()
                .expect("exécution openssl");
            assert!(
                output.status.success(),
                "openssl {:?} a échoué : {}",
                args,
                String::from_utf8_lossy(&output.stderr)
            );
        };
        let gen_key = |name: &str| {
            run_openssl(&[
                "ecparam",
                "-name",
                "prime256v1",
                "-genkey",
                "-noout",
                "-out",
                name,
            ]);
            std::fs::set_permissions(root.join(name), PermissionsExt::from_mode(0o600)).unwrap();
        };

        std::fs::write(
            root.join("ext.cnf"),
            "[req]\ndistinguished_name=dn\n[dn]\n\
             [ca]\nbasicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\n\
             [server]\nbasicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:localhost,IP:127.0.0.1\n\
             [client]\nbasicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=clientAuth\n",
        )
        .unwrap();

        gen_key("ca.key");
        run_openssl(&[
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
            "/CN=AIFM-Test-CA",
            "-config",
            "ext.cnf",
            "-extensions",
            "ca",
        ]);
        run_openssl(&["x509", "-in", "ca.crt", "-outform", "DER", "-out", "ca.der"]);

        let sign_leaf = |name: &str, ext: &str| -> String {
            let key = format!("{name}.key");
            let csr = format!("{name}.csr");
            let crt = format!("{name}.crt");
            let der = format!("{name}.der");
            let subj = format!("/CN={name}");
            gen_key(&key);
            run_openssl(&[
                "req", "-new", "-key", &key, "-out", &csr, "-subj", &subj, "-config", "ext.cnf",
            ]);
            run_openssl(&[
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
            run_openssl(&["x509", "-in", &crt, "-outform", "DER", "-out", &der]);
            sha256_hex(&std::fs::read(root.join(&der)).unwrap())
        };

        let _server_fp = sign_leaf("server", "server");
        run_openssl(&[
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
        let pod_one_fp = sign_leaf("pod-one", "client");
        let pod_two_fp = sign_leaf("pod-two", "client");

        let bearer_token_path = root.join("bearer-token");
        std::fs::write(&bearer_token_path, format!("{BEARER_TOKEN}\n")).unwrap();
        std::fs::set_permissions(&bearer_token_path, PermissionsExt::from_mode(0o600)).unwrap();

        let ca_der = CertificateDer::from(std::fs::read(root.join("ca.der")).unwrap());
        let mut client_roots = RootCertStore::empty();
        client_roots.add(ca_der).unwrap();

        let provider = Arc::new(aws_lc_rs::default_provider());
        let verifier = WebPkiClientVerifier::builder_with_provider(
            Arc::new(client_roots),
            Arc::clone(&provider),
        )
        .build()
        .unwrap();

        let server_cert = CertificateDer::from(std::fs::read(root.join("server.der")).unwrap());
        let server_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            std::fs::read(root.join("server.key.der")).unwrap(),
        ));

        let server_config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_client_cert_verifier(verifier)
            .with_single_cert(vec![server_cert], server_key)
            .unwrap();

        Self {
            _dir: dir,
            ca_pem_path: root.join("ca.crt"),
            pod_one_cert_path: root.join("pod-one.crt"),
            pod_one_key_path: root.join("pod-one.key"),
            pod_one_fp,
            pod_two_cert_path: root.join("pod-two.crt"),
            pod_two_key_path: root.join("pod-two.key"),
            pod_two_fp,
            bearer_token_path,
            server_config: Arc::new(server_config),
        }
    }
}

#[derive(Clone)]
struct MockPublication {
    workflow: String,
    revision: i64,
    content: Vec<u8>,
    digest: String,
    published_by: String,
}

#[derive(Clone)]
struct MockAssignment {
    mission_id: Uuid,
    tenant_id: Uuid,
    project_id: Uuid,
    run_id: Uuid,
    attempt_id: Uuid,
    generation: i64,
    workflow: String,
    revision: i64,
    installation_id: Uuid,
    policy_digest: String,
    image_digest: String,
    expires_at: i64,
    admission_id: Uuid,
}

#[derive(Clone)]
struct StoredMockReceipt {
    acknowledgement_id: String,
    recorded_by_fp: String,
    recorded_admission_id: String,
    worker_report: AppliedWorkflowReport,
    raw_bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
struct RequestAuditEntry {
    path: String,
    peer_fp: String,
    status: u16,
    acknowledgement_id: Option<String>,
    dropped_without_response: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AckDropMode {
    None,
    BeforePersist,
    AfterPersist,
}

struct MockAifmState {
    publications: BTreeMap<(String, i64), MockPublication>,
    assignments: BTreeMap<Uuid, MockAssignment>,
    withdrawn_missions: BTreeSet<Uuid>,
    peers: BTreeMap<String, String>, // cert_fp -> instance_id ("pod-one" / "pod-two")
    admitted_peer_fp: String,
    expected_bearer: String,
    fetch_503_remaining: u32,
    ack_503_remaining: u32,
    read_ack_503_remaining: u32,
    tamper_manifest_sha: bool,
    tamper_workflow_digest: bool,
    ack_drop_mode: AckDropMode,
    auto_withdraw_after_fetch: BTreeSet<Uuid>,
    receipts: BTreeMap<Uuid, StoredMockReceipt>,
    audit: Vec<RequestAuditEntry>,
}

impl MockAifmState {
    fn new(pki: &PkiMaterial) -> Self {
        let mut peers = BTreeMap::new();
        peers.insert(pki.pod_one_fp.clone(), String::from("pod-one"));
        peers.insert(pki.pod_two_fp.clone(), String::from("pod-two"));
        Self {
            publications: BTreeMap::new(),
            assignments: BTreeMap::new(),
            withdrawn_missions: BTreeSet::new(),
            peers,
            admitted_peer_fp: pki.pod_one_fp.clone(),
            expected_bearer: String::from(BEARER_TOKEN),
            fetch_503_remaining: 0,
            ack_503_remaining: 0,
            read_ack_503_remaining: 0,
            tamper_manifest_sha: false,
            tamper_workflow_digest: false,
            ack_drop_mode: AckDropMode::None,
            auto_withdraw_after_fetch: BTreeSet::new(),
            receipts: BTreeMap::new(),
            audit: Vec::new(),
        }
    }

    fn publish(&mut self, workflow: &str, revision: i64, content: &[u8]) {
        let digest = prefixed_sha256(content);
        self.publications.insert(
            (workflow.to_owned(), revision),
            MockPublication {
                workflow: workflow.to_owned(),
                revision,
                content: content.to_vec(),
                digest,
                published_by: String::from("00000008-abcd-4abc-8123-000000000001"),
            },
        );
    }

    fn assign(&mut self, assignment: MockAssignment) {
        self.assignments.insert(assignment.mission_id, assignment);
    }
}

struct MockAifmServer {
    addr: SocketAddr,
    state: Arc<Mutex<MockAifmState>>,
    task: JoinHandle<()>,
}

impl Drop for MockAifmServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl MockAifmServer {
    async fn start(pki: &PkiMaterial) -> Self {
        let state = Arc::new(Mutex::new(MockAifmState::new(pki)));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let acceptor = TlsAcceptor::from(Arc::clone(&pki.server_config));
        let state_bg = Arc::clone(&state);

        let task = tokio::spawn(async move {
            while let Ok((stream, _peer_addr)) = listener.accept().await {
                let acceptor = acceptor.clone();
                let st = Arc::clone(&state_bg);
                tokio::spawn(async move {
                    if let Ok(tls) = acceptor.accept(stream).await {
                        handle_mock_connection(tls, st).await;
                    }
                });
            }
        });

        Self { addr, state, task }
    }

    fn base_url(&self) -> String {
        format!("https://localhost:{}", self.addr.port())
    }
}

async fn handle_mock_connection(
    mut stream: tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
    state: Arc<Mutex<MockAifmState>>,
) {
    let peer_fp = stream
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|certs| certs.first())
        .map(|c| sha256_hex(c.as_ref()))
        .unwrap_or_default();
    if peer_fp.is_empty() {
        return;
    }

    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let header_end = loop {
        match stream.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if raw.len() > 16_384 {
                    let _ = send_problem(&mut stream, 413, "BODY_TOO_LARGE").await;
                    return;
                }
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos;
                }
            }
        }
    };

    let Ok(head_str) = std::str::from_utf8(&raw[..header_end]) else {
        let _ = send_problem(&mut stream, 400, "INVALID_REQUEST").await;
        return;
    };
    let mut lines = head_str.split("\r\n");
    let Some(request_line) = lines.next() else {
        let _ = send_problem(&mut stream, 400, "INVALID_REQUEST").await;
        return;
    };
    let mut parts = request_line.split_whitespace();
    let (Some(method), Some(path_raw), Some(_ver)) = (parts.next(), parts.next(), parts.next())
    else {
        let _ = send_problem(&mut stream, 400, "INVALID_REQUEST").await;
        return;
    };
    if method != "POST" {
        let _ = send_problem(&mut stream, 405, "METHOD_NOT_ALLOWED").await;
        return;
    }
    if path_raw.contains('?') {
        let _ = send_problem(&mut stream, 400, "INVALID_REQUEST").await;
        return;
    }
    if !matches!(
        path_raw,
        "/internal/v1/worker-missions/fetch"
            | "/internal/v1/worker-missions/acknowledge"
            | "/internal/v1/worker-missions/acknowledgement"
    ) {
        let _ = send_problem(&mut stream, 404, "NOT_FOUND").await;
        return;
    }
    let path = path_raw.to_owned();

    let mut content_lengths = Vec::new();
    let mut content_types = Vec::new();
    let mut authorizations = Vec::new();
    let mut has_transfer_encoding = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_owned();
            match key.as_str() {
                "content-length" => content_lengths.push(val),
                "content-type" => content_types.push(val),
                "authorization" => authorizations.push(val),
                "transfer-encoding" => has_transfer_encoding = true,
                _ => {}
            }
        }
    }

    if has_transfer_encoding || content_lengths.len() != 1 {
        let _ = send_problem(&mut stream, 400, "INVALID_REQUEST").await;
        return;
    }
    let Ok(body_len) = content_lengths[0].parse::<usize>() else {
        let _ = send_problem(&mut stream, 400, "INVALID_REQUEST").await;
        return;
    };
    if body_len == 0 || body_len > 4_096 {
        let _ = send_problem(&mut stream, 413, "BODY_TOO_LARGE").await;
        return;
    }
    if content_types.as_slice() != ["application/json"] {
        let _ = send_problem(&mut stream, 415, "UNSUPPORTED_MEDIA_TYPE").await;
        return;
    }

    let body_start = header_end + 4;
    while raw.len() < body_start + body_len {
        match stream.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
        }
    }
    let body_bytes = &raw[body_start..body_start + body_len];
    let Ok(body_str) = std::str::from_utf8(body_bytes) else {
        let _ = send_problem(&mut stream, 400, "INVALID_REQUEST").await;
        return;
    };
    let Ok(doc) = from_json_str_strict::<Value>(body_str) else {
        let _ = send_problem(&mut stream, 400, "INVALID_REQUEST").await;
        return;
    };

    let token = if authorizations.len() == 1 {
        authorizations[0].strip_prefix("Bearer ").map(str::to_owned)
    } else {
        None
    };

    let action = process_mock_request(&state, &path, &peer_fp, token.as_deref(), &doc);
    match action {
        MockAction::Send {
            status,
            headers,
            body,
        } => {
            let _ = send_http(&mut stream, status, &headers, &body).await;
        }
        MockAction::DropConnection => {
            drop(stream);
        }
    }
}

enum MockAction {
    Send {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    DropConnection,
}

fn mock_err_action(status: u16, code: &str) -> MockAction {
    let body = serde_json::to_vec(&json!({
        "schema_version": "aifm.worker-mission-error.v1",
        "code": code,
        "retryable": status == 503,
    }))
    .unwrap();
    let mut headers = Vec::new();
    if status == 503 {
        headers.push((String::from("Retry-After"), String::from("1")));
    }
    MockAction::Send {
        status,
        headers,
        body,
    }
}

fn push_audit(
    audit: &mut Vec<RequestAuditEntry>,
    path: &str,
    peer_fp: &str,
    ack_id_in_req: Option<&str>,
    status: u16,
    dropped: bool,
) {
    audit.push(RequestAuditEntry {
        path: path.to_owned(),
        peer_fp: peer_fp.to_owned(),
        status,
        acknowledgement_id: ack_id_in_req.map(str::to_owned),
        dropped_without_response: dropped,
    });
}

fn process_mock_request(
    state_mutex: &Arc<Mutex<MockAifmState>>,
    path: &str,
    peer_fp: &str,
    token: Option<&str>,
    doc: &Value,
) -> MockAction {
    let mut state = state_mutex.lock().unwrap();
    let now = unix_now_secs();
    let ack_id_in_req = doc
        .get("acknowledgement_id")
        .and_then(Value::as_str)
        .map(str::to_owned);

    if path == "/internal/v1/worker-missions/fetch" && state.fetch_503_remaining > 0 {
        state.fetch_503_remaining -= 1;
        push_audit(
            &mut state.audit,
            path,
            peer_fp,
            ack_id_in_req.as_deref(),
            503,
            false,
        );
        return mock_err_action(503, "MISSION_UNAVAILABLE");
    }
    if path == "/internal/v1/worker-missions/acknowledge" && state.ack_503_remaining > 0 {
        state.ack_503_remaining -= 1;
        push_audit(
            &mut state.audit,
            path,
            peer_fp,
            ack_id_in_req.as_deref(),
            503,
            false,
        );
        return mock_err_action(503, "MISSION_UNAVAILABLE");
    }
    if path == "/internal/v1/worker-missions/acknowledgement" && state.read_ack_503_remaining > 0 {
        state.read_ack_503_remaining -= 1;
        push_audit(
            &mut state.audit,
            path,
            peer_fp,
            ack_id_in_req.as_deref(),
            503,
            false,
        );
        return mock_err_action(503, "MISSION_UNAVAILABLE");
    }

    let Some(instance_id) = state.peers.get(peer_fp).cloned() else {
        push_audit(
            &mut state.audit,
            path,
            peer_fp,
            ack_id_in_req.as_deref(),
            403,
            false,
        );
        return mock_err_action(403, "MISSION_NOT_ADMITTED");
    };
    if token != Some(state.expected_bearer.as_str()) {
        push_audit(
            &mut state.audit,
            path,
            peer_fp,
            ack_id_in_req.as_deref(),
            403,
            false,
        );
        return mock_err_action(403, "MISSION_NOT_ADMITTED");
    }

    let Some(mission_str) = doc.get("mission_id").and_then(Value::as_str) else {
        push_audit(
            &mut state.audit,
            path,
            peer_fp,
            ack_id_in_req.as_deref(),
            400,
            false,
        );
        return mock_err_action(400, "INVALID_REQUEST");
    };
    let Some(attempt_str) = doc.get("attempt_id").and_then(Value::as_str) else {
        push_audit(
            &mut state.audit,
            path,
            peer_fp,
            ack_id_in_req.as_deref(),
            400,
            false,
        );
        return mock_err_action(400, "INVALID_REQUEST");
    };
    let (Ok(mission_uuid), Ok(attempt_uuid)) =
        (Uuid::parse_str(mission_str), Uuid::parse_str(attempt_str))
    else {
        push_audit(
            &mut state.audit,
            path,
            peer_fp,
            ack_id_in_req.as_deref(),
            400,
            false,
        );
        return mock_err_action(400, "INVALID_REQUEST");
    };

    let Some(assignment) = state.assignments.get(&mission_uuid).cloned() else {
        push_audit(
            &mut state.audit,
            path,
            peer_fp,
            ack_id_in_req.as_deref(),
            403,
            false,
        );
        return mock_err_action(403, "MISSION_NOT_ADMITTED");
    };
    if assignment.attempt_id != attempt_uuid
        || assignment.expires_at <= now
        || state.withdrawn_missions.contains(&mission_uuid)
        || peer_fp != state.admitted_peer_fp
    {
        push_audit(
            &mut state.audit,
            path,
            peer_fp,
            ack_id_in_req.as_deref(),
            403,
            false,
        );
        return mock_err_action(403, "MISSION_NOT_ADMITTED");
    }

    let Some(pub_entry) = state
        .publications
        .get(&(assignment.workflow.clone(), assignment.revision))
        .cloned()
    else {
        push_audit(
            &mut state.audit,
            path,
            peer_fp,
            ack_id_in_req.as_deref(),
            403,
            false,
        );
        return mock_err_action(403, "MISSION_NOT_ADMITTED");
    };

    match path {
        "/internal/v1/worker-missions/fetch" => {
            if doc.get("schema_version").and_then(Value::as_str)
                != Some("aifm.worker-mission-request.v1")
            {
                push_audit(
                    &mut state.audit,
                    path,
                    peer_fp,
                    ack_id_in_req.as_deref(),
                    400,
                    false,
                );
                return mock_err_action(400, "INVALID_REQUEST");
            }
            let digest_out = if state.tamper_workflow_digest {
                format!("sha256:{}", "0".repeat(64))
            } else {
                pub_entry.digest.clone()
            };
            let manifest = json!({
                "schema_version": "aifm.worker-mission.v1",
                "mission": {
                    "mission_id": assignment.mission_id.hyphenated().to_string(),
                    "tenant_id": assignment.tenant_id.hyphenated().to_string(),
                    "project_id": assignment.project_id.hyphenated().to_string(),
                    "run_id": assignment.run_id.hyphenated().to_string(),
                    "attempt_id": assignment.attempt_id.hyphenated().to_string(),
                    "generation": assignment.generation,
                    "workflow": assignment.workflow,
                    "revision": assignment.revision,
                    "installation_id": assignment.installation_id.hyphenated().to_string(),
                    "policy_digest": assignment.policy_digest,
                    "image_digest": assignment.image_digest,
                    "expires_at": assignment.expires_at,
                },
                "workflow": {
                    "name": pub_entry.workflow,
                    "revision": pub_entry.revision,
                    "digest": digest_out,
                    "content_base64": BASE64_STANDARD.encode(&pub_entry.content),
                    "published_by": pub_entry.published_by,
                },
                "admission_id": assignment.admission_id.hyphenated().to_string(),
            });
            let body = serde_json::to_vec(&manifest).unwrap();
            let sha_hdr = if state.tamper_manifest_sha {
                format!("sha256:{}", "f".repeat(64))
            } else {
                prefixed_sha256(&body)
            };
            if state.auto_withdraw_after_fetch.contains(&mission_uuid) {
                state.withdrawn_missions.insert(mission_uuid);
            }
            push_audit(
                &mut state.audit,
                path,
                peer_fp,
                ack_id_in_req.as_deref(),
                200,
                false,
            );
            MockAction::Send {
                status: 200,
                headers: vec![(String::from("X-AIFM-Manifest-SHA256"), sha_hdr)],
                body,
            }
        }
        "/internal/v1/worker-missions/acknowledge" => {
            if doc.get("schema_version").and_then(Value::as_str)
                != Some("aifm.worker-acknowledgement-request.v1")
            {
                push_audit(
                    &mut state.audit,
                    path,
                    peer_fp,
                    ack_id_in_req.as_deref(),
                    400,
                    false,
                );
                return mock_err_action(400, "INVALID_REQUEST");
            }
            let Some(ack_id) = ack_id_in_req.clone() else {
                push_audit(
                    &mut state.audit,
                    path,
                    peer_fp,
                    ack_id_in_req.as_deref(),
                    400,
                    false,
                );
                return mock_err_action(400, "INVALID_REQUEST");
            };
            let Ok(report) = serde_json::from_value::<AppliedWorkflowReport>(
                doc.get("report").cloned().unwrap_or(Value::Null),
            ) else {
                push_audit(
                    &mut state.audit,
                    path,
                    peer_fp,
                    ack_id_in_req.as_deref(),
                    400,
                    false,
                );
                return mock_err_action(400, "INVALID_REQUEST");
            };
            if report.revision != assignment.revision
                || report.generation != assignment.generation
                || report.expires_at != assignment.expires_at
                || report.admission_id != assignment.admission_id.hyphenated().to_string()
                || report.workflow_id != assignment.workflow
                || report.digest != pub_entry.digest
                || report.draft_digest != pub_entry.digest
                || report.normalized_digest != report.content_hash
            {
                push_audit(
                    &mut state.audit,
                    path,
                    peer_fp,
                    ack_id_in_req.as_deref(),
                    409,
                    false,
                );
                return mock_err_action(409, "ACKNOWLEDGEMENT_CONFLICT");
            }

            if let Some(existing) = state.receipts.get(&mission_uuid).cloned() {
                if existing.acknowledgement_id != ack_id
                    || existing.worker_report != report
                    || existing.recorded_by_fp != peer_fp
                {
                    push_audit(
                        &mut state.audit,
                        path,
                        peer_fp,
                        ack_id_in_req.as_deref(),
                        409,
                        false,
                    );
                    return mock_err_action(409, "ACKNOWLEDGEMENT_CONFLICT");
                }
                push_audit(
                    &mut state.audit,
                    path,
                    peer_fp,
                    ack_id_in_req.as_deref(),
                    200,
                    false,
                );
                let sha_hdr = prefixed_sha256(&existing.raw_bytes);
                return MockAction::Send {
                    status: 200,
                    headers: vec![(String::from("X-AIFM-Receipt-SHA256"), sha_hdr)],
                    body: existing.raw_bytes,
                };
            }

            if state.ack_drop_mode == AckDropMode::BeforePersist {
                state.ack_drop_mode = AckDropMode::None;
                push_audit(
                    &mut state.audit,
                    path,
                    peer_fp,
                    ack_id_in_req.as_deref(),
                    0,
                    true,
                );
                return MockAction::DropConnection;
            }

            let receipt_val = json!({
                "schema_version": "aifm.worker-acknowledgement.v1",
                "status": "WORKER_DECLARATION_RECORDED",
                "acknowledgement_id": ack_id,
                "recorded_at": now,
                "server_verified": {
                    "assignment": {
                        "mission_id": assignment.mission_id.hyphenated().to_string(),
                        "scope": [
                            assignment.tenant_id.hyphenated().to_string(),
                            assignment.project_id.hyphenated().to_string(),
                        ],
                        "run_id": assignment.run_id.hyphenated().to_string(),
                        "attempt_id": assignment.attempt_id.hyphenated().to_string(),
                        "generation": assignment.generation,
                        "workflow": assignment.workflow,
                        "revision": assignment.revision,
                        "installation_id": assignment.installation_id.hyphenated().to_string(),
                        "policy_digest": assignment.policy_digest,
                        "image_digest": assignment.image_digest,
                        "expires_at": assignment.expires_at,
                    },
                    "identity": {
                        "issuer": POD_ISSUER,
                        "subject": POD_SUBJECT,
                        "tenant_id": assignment.tenant_id.hyphenated().to_string(),
                        "installation_id": assignment.installation_id.hyphenated().to_string(),
                        "instance_id": instance_id,
                    },
                    "admission_id": assignment.admission_id.hyphenated().to_string(),
                    "publication_digest": pub_entry.digest,
                },
                "worker_report": report,
            });
            let body = serde_json::to_vec(&receipt_val).unwrap();
            let sha_hdr = prefixed_sha256(&body);
            state.receipts.insert(
                mission_uuid,
                StoredMockReceipt {
                    acknowledgement_id: ack_id,
                    recorded_by_fp: peer_fp.to_owned(),
                    recorded_admission_id: assignment.admission_id.hyphenated().to_string(),
                    worker_report: report,
                    raw_bytes: body.clone(),
                },
            );

            if state.ack_drop_mode == AckDropMode::AfterPersist {
                state.ack_drop_mode = AckDropMode::None;
                push_audit(
                    &mut state.audit,
                    path,
                    peer_fp,
                    ack_id_in_req.as_deref(),
                    200,
                    true,
                );
                return MockAction::DropConnection;
            }
            push_audit(
                &mut state.audit,
                path,
                peer_fp,
                ack_id_in_req.as_deref(),
                200,
                false,
            );
            MockAction::Send {
                status: 200,
                headers: vec![(String::from("X-AIFM-Receipt-SHA256"), sha_hdr)],
                body,
            }
        }
        "/internal/v1/worker-missions/acknowledgement" => {
            if doc.get("schema_version").and_then(Value::as_str)
                != Some("aifm.worker-acknowledgement-read.v1")
            {
                push_audit(
                    &mut state.audit,
                    path,
                    peer_fp,
                    ack_id_in_req.as_deref(),
                    400,
                    false,
                );
                return mock_err_action(400, "INVALID_REQUEST");
            }
            let Some(existing) = state.receipts.get(&mission_uuid).cloned() else {
                push_audit(
                    &mut state.audit,
                    path,
                    peer_fp,
                    ack_id_in_req.as_deref(),
                    409,
                    false,
                );
                return mock_err_action(409, "ACKNOWLEDGEMENT_CONFLICT");
            };
            if existing.recorded_by_fp != peer_fp
                || existing.recorded_admission_id
                    != assignment.admission_id.hyphenated().to_string()
            {
                push_audit(
                    &mut state.audit,
                    path,
                    peer_fp,
                    ack_id_in_req.as_deref(),
                    403,
                    false,
                );
                return mock_err_action(403, "MISSION_NOT_ADMITTED");
            }
            push_audit(
                &mut state.audit,
                path,
                peer_fp,
                ack_id_in_req.as_deref(),
                200,
                false,
            );
            let sha_hdr = prefixed_sha256(&existing.raw_bytes);
            MockAction::Send {
                status: 200,
                headers: vec![(String::from("X-AIFM-Receipt-SHA256"), sha_hdr)],
                body: existing.raw_bytes,
            }
        }
        _ => mock_err_action(404, "NOT_FOUND"),
    }
}

async fn send_problem(
    stream: &mut tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
    status: u16,
    code: &str,
) -> std::io::Result<()> {
    let body = serde_json::to_vec(&json!({
        "schema_version": "aifm.worker-mission-error.v1",
        "code": code,
        "retryable": status == 503,
    }))
    .unwrap();
    send_http(stream, status, &[], &body).await
}

async fn send_http(
    stream: &mut tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
    status: u16,
    extra_headers: &[(String, String)],
    body: &[u8],
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        503 => "Service Unavailable",
        _ => "Error",
    };
    let mut header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in extra_headers {
        use std::fmt::Write as _;
        let _ = write!(header, "{k}: {v}\r\n");
    }
    header.push_str("\r\n");
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.shutdown().await?;
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn prefixed_sha256(bytes: &[u8]) -> String {
    format!("sha256:{}", sha256_hex(bytes))
}

fn unix_now_secs() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap()
}

fn strict_cli_fixture_bin() -> PathBuf {
    let binary = PathBuf::from(
        std::env::var_os("UNLEASH_TEST_CLI_BIN")
            .expect("UNLEASH_TEST_CLI_BIN doit être fourni (chemin absolu vers `unleash`)"),
    );
    assert!(
        binary.is_absolute() && binary.is_file(),
        "UNLEASH_TEST_CLI_BIN doit désigner le binaire `unleash` construit depuis le même arbre ({})",
        binary.display()
    );
    binary
}

fn spawn_unleashd(data_root: &Path, rdv_dir: &Path) -> (OwnedChild, Value) {
    let mut child = OwnedChild::new(
        Command::new(env!("CARGO_BIN_EXE_unleashd"))
            .arg("--data-root")
            .arg(data_root)
            .arg("--rendezvous-dir")
            .arg(rdv_dir)
            .arg("--foreground")
            .arg("--ready-json")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("démarrage unleashd"),
    );
    let stdout = child.stdout.take().expect("stdout pipe");
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let n = reader.read_line(&mut line).expect("lecture --ready-json");
    assert!(n > 0, "unleashd n'a émis aucune ligne --ready-json");
    let ready: Value = serde_json::from_str(line.trim()).expect("JSON --ready-json invalide");
    assert_eq!(ready.get("status").and_then(Value::as_str), Some("ready"));
    (child, ready)
}

async fn start_in_proc_daemon() -> (
    tempfile::TempDir,
    tempfile::TempDir,
    DaemonHandle,
    UnleashClient,
) {
    let data = local_test_dir("g0010-data").unwrap();
    let rdv = local_test_dir("g0010-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), PermissionsExt::from_mode(0o700)).unwrap();
    let DaemonStartOutcome::Started(daemon) = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        ..DaemonConfig::default()
    })
    .await
    .unwrap() else {
        panic!("DaemonHandle attendu");
    };
    let client = UnleashClient::connect(ClientConfig::new(
        daemon.socket_path().to_path_buf(),
        ClientKind::Cli,
        "0.1.0",
    ))
    .await
    .unwrap();
    (data, rdv, daemon, client)
}

fn default_assignment(seed: u128, expires_at: i64) -> MockAssignment {
    MockAssignment {
        mission_id: Uuid::from_u128(0xA1F0_0000_0000_0000_0000_0000_0000_0001 + seed * 0x10),
        tenant_id: Uuid::from_u128(0x0000_0001_ABCD_4ABC_8123_0000_0000_0001),
        project_id: Uuid::from_u128(0x0000_0002_ABCD_4ABC_8123_0000_0000_0001),
        run_id: Uuid::from_u128(0x0000_0003_ABCD_4ABC_8123_0000_0000_0001 + seed * 0x10),
        attempt_id: Uuid::from_u128(0x2222_2222_2222_4222_8222_2222_2222_0001 + seed * 0x10),
        generation: 1,
        workflow: String::from("abc"),
        revision: 7,
        installation_id: Uuid::from_u128(0x0000_0004_ABCD_4ABC_8123_0000_0000_0001),
        policy_digest: format!("sha256:{}", "a".repeat(64)),
        image_digest: format!("sha256:{}", "b".repeat(64)),
        expires_at,
        admission_id: Uuid::from_u128(0x4444_4444_4444_4444_8444_4444_4444_0001 + seed * 0x10),
    }
}

fn config_for(
    pki: &PkiMaterial,
    base_url: String,
    assignment: &MockAssignment,
    rdv_dir: &Path,
    data_root: &Path,
    state_file_path: Option<PathBuf>,
) -> AifmBootstrapConfig {
    AifmBootstrapConfig {
        schema_version: Some(String::from("unleash.aifm-bootstrap-config.v1")),
        base_url: base_url.clone(),
        server_ca_pem_path: pki.ca_pem_path.clone(),
        client_cert_pem_path: pki.pod_one_cert_path.clone(),
        client_key_pem_path: pki.pod_one_key_path.clone(),
        bearer_token_path: Some(pki.bearer_token_path.clone()),
        allowed_bootstrap_origins: vec![base_url],
        expected_installation_id: assignment.installation_id,
        expected_policy_digest: assignment.policy_digest.clone(),
        expected_image_digest: assignment.image_digest.clone(),
        unleash_revision: Some(String::from(UNLEASH_REVISION_FIXTURE)),
        mission_id: assignment.mission_id,
        attempt_id: assignment.attempt_id,
        rendezvous_dir: rdv_dir.to_path_buf(),
        data_root: data_root.to_path_buf(),
        state_file_path,
        min_free_bytes: Some(1_024),
    }
}

fn count_sqlite_rows(data_root: &Path) -> (i64, i64, i64, i64, i64) {
    let db_path = data_root.join("unleash-authority.db");
    let conn = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let projects: i64 = conn
        .query_row("SELECT count(*) FROM projects", [], |r| r.get(0))
        .unwrap();
    let drafts: i64 = conn
        .query_row("SELECT count(*) FROM workflow_drafts", [], |r| r.get(0))
        .unwrap();
    let versions: i64 = conn
        .query_row("SELECT count(*) FROM workflow_versions", [], |r| r.get(0))
        .unwrap();
    let runs: i64 = conn
        .query_row("SELECT count(*) FROM workflow_runs", [], |r| r.get(0))
        .unwrap();
    let actions: i64 = conn
        .query_row("SELECT count(*) FROM actions", [], |r| r.get(0))
        .unwrap();
    (projects, drafts, versions, runs, actions)
}

async fn confirm_and_verify_single_pinned_run(
    sock: &Path,
    data_root: &Path,
    a7: &MockAssignment,
    expected_v1_workflow_version_id: &str,
) {
    let mut ipc = UnleashClient::connect(ClientConfig::new(
        sock.to_path_buf(),
        ClientKind::Cli,
        "0.1.0",
    ))
    .await
    .unwrap();
    let auth = ipc.hello().authority_generation;
    let project = ProjectId::from_uuid(a7.project_id);
    let mission_local = MissionId::from_uuid(a7.mission_id);
    let assign_rcpt = ipc
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0x2101),
            command_id: CommandId::from_u128(0x2101),
            authority_generation: auth,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: mission_local.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: String::from("AssignMission"),
            payload: serde_json::from_value(json!({
                "completion_policy": "mechanical",
                "scopes": {"implementation": {"kind": "project", "revision": 1}},
            }))
            .unwrap(),
        })
        .await
        .unwrap();
    let scope_ref: Sha256Digest = assign_rcpt
        .result_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("mission-scope:"))
        .unwrap()
        .parse()
        .unwrap();

    let run_id = RunId::from_uuid(a7.run_id);
    let created = ipc
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0x2102),
            command_id: CommandId::from_u128(0x2102),
            authority_generation: auth,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: run_id.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: String::from("CreateRun"),
            payload: serde_json::from_value(json!({
                "mission_id": mission_local,
                "source": {
                    "kind": "workflow_version",
                    "id": "abc",
                    "version": 1,
                    "digest": EXPECTED_ABC_V7_NORMALIZED_DIGEST,
                },
                "purpose": "operational",
                "predecessor_run_id": null,
                "selection_reason": "Confirmation explicite abc@7",
                "scope_ref": scope_ref,
            }))
            .unwrap(),
        })
        .await
        .unwrap();
    assert!(matches!(
        created.state,
        ReceiptState::Completed | ReceiptState::Accepted
    ));

    let started = ipc
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0x2103),
            command_id: CommandId::from_u128(0x2103),
            authority_generation: auth,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: run_id.as_uuid(),
            expected_revision: created.new_revision,
            command_type: String::from("StartRun"),
            payload: Map::new(),
        })
        .await
        .unwrap();
    assert!(matches!(
        started.state,
        ReceiptState::Completed | ReceiptState::Accepted
    ));

    let deadline = Instant::now() + Duration::from_secs(5);
    let run_read = loop {
        let resp = ipc
            .query(&QueryEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(0x2104),
                query_type: String::from("GetRun"),
                project_id: Some(project),
                payload: serde_json::from_value(json!({"run_id": run_id})).unwrap(),
            })
            .await
            .unwrap();
        if resp.result["state"] == json!("failed") || Instant::now() >= deadline {
            break resp;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(
        run_read.result["definition_hash"],
        json!(EXPECTED_ABC_V7_NORMALIZED_DIGEST)
    );
    assert_eq!(
        run_read.result["workflow_version_id"],
        json!(expected_v1_workflow_version_id)
    );
    assert_eq!(run_read.result["state"], json!("failed"));

    // Exactement 1 run créé, <= 1 effet local et 0 appel modèle.
    let (_proj, _drafts, _vers, runs, actions) = count_sqlite_rows(data_root);
    assert_eq!(runs, 1);
    assert!(actions <= 1);
    let db = Connection::open_with_flags(
        data_root.join("unleash-authority.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let (steps_used, model_calls_count, invocations): (i64, i64, i64) = db
        .query_row(
            "SELECT coalesce(r.step_activations_used, 0), (SELECT count(*) FROM model_calls), (SELECT count(*) FROM invocations WHERE run_id = r.run_id) FROM workflow_runs r WHERE r.run_id = ?1",
            [run_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert!(steps_used <= 1);
    assert_eq!(model_calls_count, 0);
    assert_eq!(invocations, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_g0010_01_standalone_default_without_aifm_config() {
    let (data, _rdv, daemon, mut client) = start_in_proc_daemon().await;
    let auth = client.hello().authority_generation;

    let status = client
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0x101),
            query_type: String::from("GetDaemonStatus"),
            project_id: None,
            payload: Map::new(),
        })
        .await
        .unwrap();
    assert_eq!(status.result.get("mode"), Some(&json!("ready")));

    let project_id = ProjectId::from_u128(0x5700_0001);
    let create_proj = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0x102),
            command_id: CommandId::from_u128(0x102),
            authority_generation: auth,
            actor_ref: None,
            project_id: Some(project_id),
            aggregate_id: project_id.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: String::from("CreateProject"),
            payload: serde_json::from_value(json!({"name": "standalone-only", "weight": 1}))
                .unwrap(),
        })
        .await
        .unwrap();
    assert_eq!(create_proj.state, ReceiptState::Completed);

    drop(client);
    daemon.shutdown_graceful("standalone done").await.unwrap();
    assert_eq!(count_sqlite_rows(data.path()), (1, 0, 0, 0, 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_g0010_02_real_startup_pull_ack_abc_7_pinning_v8_and_single_effect() {
    let pki = PkiMaterial::generate();
    let mock = MockAifmServer::start(&pki).await;
    let a7 = default_assignment(2, unix_now_secs() + 600);
    {
        let mut st = mock.state.lock().unwrap();
        st.publish("abc", 7, FIXTURE_ABC_V7_CONTENT.as_bytes());
        st.assign(a7.clone());
    }

    let (data, rdv, daemon, client) = start_in_proc_daemon().await;
    let auth_gen = client.hello().authority_generation;
    drop(client);

    let state_dir = local_test_dir("g0010-v7-state").unwrap();
    let state_file = state_dir.path().join("bootstrap-state.json");
    let cfg = config_for(
        &pki,
        mock.base_url(),
        &a7,
        rdv.path(),
        data.path(),
        Some(state_file.clone()),
    );

    let outcome =
        run_worker_bootstrap_with_options(&cfg, BootstrapOptions::default(), unix_now_secs)
            .await
            .expect("bootstrap abc@7");
    assert_eq!(outcome.status, "bootstrapped");
    assert_eq!(outcome.aifm_revision, 7);
    assert_eq!(outcome.business_runs_started, 0);
    assert!(outcome.start_admission_required);
    assert_eq!(outcome.pinned_workflow.workflow_id, "abc");
    assert_eq!(outcome.pinned_workflow.local_version, 1);
    assert_eq!(
        outcome.pinned_workflow.raw_digest.as_prefixed_str(),
        EXPECTED_ABC_V7_RAW_DIGEST
    );
    assert_eq!(
        outcome.pinned_workflow.normalized_digest.as_prefixed_str(),
        EXPECTED_ABC_V7_NORMALIZED_DIGEST
    );
    assert_eq!(outcome.daemon.authority_generation, auth_gen);
    assert_eq!(
        outcome.acknowledgement.status,
        "WORKER_DECLARATION_RECORDED"
    );
    assert_eq!(
        state_file.metadata().unwrap().permissions().mode() & 0o7777,
        0o600
    );

    // Zéro exécution métier avant confirmation d'admission.
    assert_eq!(count_sqlite_rows(data.path()), (1, 1, 1, 0, 0));

    // Publier ensuite `abc@8` dans AIFM : la tentative `a7` reste figée sur `abc@7`.
    let a8 = MockAssignment {
        mission_id: Uuid::from_u128(0xA1F0_0000_0000_0000_0000_0000_0000_0088),
        attempt_id: Uuid::from_u128(0x2222_2222_2222_4222_8222_2222_2222_0088),
        run_id: Uuid::from_u128(0x0000_0003_ABCD_4ABC_8123_0000_0000_0088),
        revision: 8,
        admission_id: Uuid::from_u128(0x4444_4444_4444_4444_8444_4444_4444_0088),
        ..a7.clone()
    };
    {
        let mut st = mock.state.lock().unwrap();
        st.publish("abc", 8, FIXTURE_ABC_V8_LOCAL_V2_CONTENT.as_bytes());
        st.assign(a8.clone());
    }

    let cfg_v8 = config_for(&pki, mock.base_url(), &a8, rdv.path(), data.path(), None);
    let outcome_v8 =
        run_worker_bootstrap_with_options(&cfg_v8, BootstrapOptions::default(), unix_now_secs)
            .await
            .expect("bootstrap abc@8 local v2");
    assert_eq!(outcome_v8.aifm_revision, 8);
    assert_eq!(outcome_v8.pinned_workflow.local_version, 2);
    assert_eq!(outcome_v8.business_runs_started, 0);
    assert_eq!(count_sqlite_rows(data.path()), (1, 2, 2, 0, 0));

    let v1_id = outcome
        .pinned_workflow
        .workflow_version_id
        .hyphenated()
        .to_string();
    confirm_and_verify_single_pinned_run(daemon.socket_path(), data.path(), &a7, &v1_id).await;
    daemon
        .shutdown_graceful("abc@7 and abc@8 pinned done")
        .await
        .unwrap();
}

#[tokio::test]
async fn t_g0010_03_aifm_unavailable_503_retry_after() {
    let pki = PkiMaterial::generate();
    let mock = MockAifmServer::start(&pki).await;
    let a = default_assignment(3, unix_now_secs() + 600);
    {
        let mut st = mock.state.lock().unwrap();
        st.publish("abc", 7, FIXTURE_ABC_V7_CONTENT.as_bytes());
        st.assign(a.clone());
        st.fetch_503_remaining = 2;
    }

    let (data, rdv, daemon, _client) = start_in_proc_daemon().await;
    let cfg = config_for(&pki, mock.base_url(), &a, rdv.path(), data.path(), None);

    // 503 transitoire (2 fois avec Retry-After: 1, puis 200) -> succès.
    let outcome = run_worker_bootstrap_with_options(
        &cfg,
        BootstrapOptions {
            max_503_retries: 2,
            ..BootstrapOptions::default()
        },
        unix_now_secs,
    )
    .await
    .expect("reprise 503 transitoire attendue");
    assert_eq!(outcome.aifm_revision, 7);
    assert_eq!(outcome.business_runs_started, 0);
    daemon
        .shutdown_graceful("transient 503 done")
        .await
        .unwrap();

    // 503 persistant -> échec propre avant toute écriture dans unleashd.
    let a_persist = default_assignment(30, unix_now_secs() + 600);
    {
        let mut st = mock.state.lock().unwrap();
        st.assign(a_persist.clone());
        st.fetch_503_remaining = 10;
    }
    let (data2, rdv2, daemon2, _client2) = start_in_proc_daemon().await;
    let cfg2 = config_for(
        &pki,
        mock.base_url(),
        &a_persist,
        rdv2.path(),
        data2.path(),
        None,
    );
    let err = run_worker_bootstrap_with_options(
        &cfg2,
        BootstrapOptions {
            max_503_retries: 1,
            ..BootstrapOptions::default()
        },
        unix_now_secs,
    )
    .await
    .unwrap_err();
    assert!(matches!(
        err,
        BootstrapError::AifmUnavailable {
            last_status: Some(503),
            attempts: 2,
            ..
        }
    ));
    daemon2
        .shutdown_graceful("persistent 503 done")
        .await
        .unwrap();
    assert_eq!(count_sqlite_rows(data2.path()), (0, 0, 0, 0, 0));
}

#[tokio::test]
async fn t_g0010_04_divergent_digest_and_tampered_manifest_sha256() {
    let pki = PkiMaterial::generate();
    let mock = MockAifmServer::start(&pki).await;
    let a = default_assignment(4, unix_now_secs() + 600);
    {
        let mut st = mock.state.lock().unwrap();
        st.publish("abc", 7, FIXTURE_ABC_V7_CONTENT.as_bytes());
        st.assign(a.clone());
        st.tamper_workflow_digest = true;
    }

    let (data, rdv, daemon, _client) = start_in_proc_daemon().await;
    let cfg = config_for(&pki, mock.base_url(), &a, rdv.path(), data.path(), None);

    let err_wf =
        run_worker_bootstrap_with_options(&cfg, BootstrapOptions::default(), unix_now_secs)
            .await
            .unwrap_err();
    assert!(matches!(err_wf, BootstrapError::IntegrityViolation { .. }));

    {
        let mut st = mock.state.lock().unwrap();
        st.tamper_workflow_digest = false;
        st.tamper_manifest_sha = true;
    }
    let err_hdr =
        run_worker_bootstrap_with_options(&cfg, BootstrapOptions::default(), unix_now_secs)
            .await
            .unwrap_err();
    assert!(matches!(err_hdr, BootstrapError::IntegrityViolation { .. }));

    daemon.shutdown_graceful("tamper checked").await.unwrap();
    assert_eq!(count_sqlite_rows(data.path()), (0, 0, 0, 0, 0));
}

#[tokio::test]
async fn t_g0010_05_wrong_mission_403_rejected_before_daemon_mutation() {
    let pki = PkiMaterial::generate();
    let mock = MockAifmServer::start(&pki).await;
    let admitted = default_assignment(5, unix_now_secs() + 600);
    let wrong_mission = default_assignment(55, unix_now_secs() + 600);
    {
        let mut st = mock.state.lock().unwrap();
        st.publish("abc", 7, FIXTURE_ABC_V7_CONTENT.as_bytes());
        st.assign(admitted);
    }

    let (data, rdv, daemon, _client) = start_in_proc_daemon().await;
    let cfg = config_for(
        &pki,
        mock.base_url(),
        &wrong_mission,
        rdv.path(),
        data.path(),
        None,
    );
    let err = run_worker_bootstrap_with_options(&cfg, BootstrapOptions::default(), unix_now_secs)
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        BootstrapError::AifmRejected {
            status: 403,
            retryable: false,
            ..
        }
    ));

    {
        let audit = &mock.state.lock().unwrap().audit;
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0].status, 403);
    }

    daemon.shutdown_graceful("403 done").await.unwrap();
    assert_eq!(count_sqlite_rows(data.path()), (0, 0, 0, 0, 0));
}

#[tokio::test]
async fn t_g0010_06_two_pods_same_service_account_pod_one_vs_pod_two() {
    let pki = PkiMaterial::generate();
    let mock = MockAifmServer::start(&pki).await;
    let a = default_assignment(6, unix_now_secs() + 600);
    {
        let mut st = mock.state.lock().unwrap();
        st.publish("abc", 7, FIXTURE_ABC_V7_CONTENT.as_bytes());
        st.assign(a.clone());
    }

    let (data1, rdv1, daemon1, _c1) = start_in_proc_daemon().await;
    let cfg_one = config_for(&pki, mock.base_url(), &a, rdv1.path(), data1.path(), None);
    let out1 =
        run_worker_bootstrap_with_options(&cfg_one, BootstrapOptions::default(), unix_now_secs)
            .await
            .expect("pod-one admis doit réussir");
    assert_eq!(
        out1.acknowledgement
            .receipt
            .server_verified
            .identity
            .instance_id,
        "pod-one"
    );
    assert_eq!(
        out1.acknowledgement
            .receipt
            .server_verified
            .identity
            .subject,
        POD_SUBJECT
    );
    daemon1.shutdown_graceful("pod-one done").await.unwrap();

    // pod-two présente un certificat distinct signé par la même CA (même ServiceAccount/bearer),
    // mais pas l'instance_id admis par Guard -> 403 sur /fetch, et 0 écriture sur son daemon.
    let (data2, rdv2, daemon2, _c2) = start_in_proc_daemon().await;
    let mut cfg_two = config_for(&pki, mock.base_url(), &a, rdv2.path(), data2.path(), None);
    cfg_two.client_cert_pem_path = pki.pod_two_cert_path.clone();
    cfg_two.client_key_pem_path = pki.pod_two_key_path.clone();

    let err =
        run_worker_bootstrap_with_options(&cfg_two, BootstrapOptions::default(), unix_now_secs)
            .await
            .unwrap_err();
    assert!(matches!(
        err,
        BootstrapError::AifmRejected { status: 403, .. }
    ));

    // Vérifier aussi que pod-two est refusé s'il tente /acknowledgement directement.
    let (validated2, material2) = cfg_two.validate_and_load().unwrap();
    let http2 = unleash_aifm_bootstrap::AifmHttpClient::new(&validated2.trust, &material2).unwrap();
    let direct_read_err = http2
        .read_acknowledgement(
            &unleash_aifm_bootstrap::WorkerAcknowledgementReadRequest::new(
                a.mission_id,
                a.attempt_id,
            ),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        direct_read_err,
        BootstrapError::AifmRejected { status: 403, .. }
    ));

    {
        let audit = &mock.state.lock().unwrap().audit;
        assert!(
            audit
                .iter()
                .any(|e| e.peer_fp == pki.pod_one_fp && e.status == 200)
        );
        assert!(
            audit
                .iter()
                .any(|e| e.peer_fp == pki.pod_two_fp && e.status == 403)
        );
    }

    daemon2.shutdown_graceful("pod-two done").await.unwrap();
    assert_eq!(count_sqlite_rows(data2.path()), (0, 0, 0, 0, 0));
}

#[tokio::test]
async fn t_g0010_07_mid_flight_revocation_between_fetch_and_acknowledge() {
    let pki = PkiMaterial::generate();
    let mock = MockAifmServer::start(&pki).await;
    let a = default_assignment(7, unix_now_secs() + 600);
    {
        let mut st = mock.state.lock().unwrap();
        st.publish("abc", 7, FIXTURE_ABC_V7_CONTENT.as_bytes());
        st.assign(a.clone());
        // Retrait atomique enregistré au moment précis où /fetch renvoie le manifeste 200.
        st.auto_withdraw_after_fetch.insert(a.mission_id);
    }

    let (data, rdv, daemon, _c) = start_in_proc_daemon().await;
    let cfg = config_for(&pki, mock.base_url(), &a, rdv.path(), data.path(), None);

    let err = run_worker_bootstrap_with_options(&cfg, BootstrapOptions::default(), unix_now_secs)
        .await
        .unwrap_err();

    assert!(matches!(
        err,
        BootstrapError::AifmRejected { status: 403, .. }
    ));
    {
        let st = mock.state.lock().unwrap();
        assert!(
            st.receipts.is_empty(),
            "aucun reçu ne doit être enregistré après révocation"
        );
        let fetch_ok = st
            .audit
            .iter()
            .filter(|e| e.path == "/internal/v1/worker-missions/fetch" && e.status == 200)
            .count();
        let ack_rejected = st
            .audit
            .iter()
            .filter(|e| e.path == "/internal/v1/worker-missions/acknowledge" && e.status == 403)
            .count();
        assert_eq!(fetch_ok, 1);
        assert_eq!(ack_rejected, 1);
    }
    daemon.shutdown_graceful("revoked").await.unwrap();
    // Aucun run métier n'a été démarré.
    let (_p, _d, _v, runs, actions) = count_sqlite_rows(data.path());
    assert_eq!((runs, actions), (0, 0));
}

#[tokio::test]
async fn t_g0010_08_ack_lost_response_recovery_via_acknowledgement() {
    let pki = PkiMaterial::generate();
    let mock = MockAifmServer::start(&pki).await;
    let a = default_assignment(8, unix_now_secs() + 600);
    {
        let mut st = mock.state.lock().unwrap();
        st.publish("abc", 7, FIXTURE_ABC_V7_CONTENT.as_bytes());
        st.assign(a.clone());
        st.ack_drop_mode = AckDropMode::AfterPersist;
    }

    let (data, rdv, daemon, _c) = start_in_proc_daemon().await;
    let state_dir = local_test_dir("g0010-lost-ack-state").unwrap();
    let state_file = state_dir.path().join("ack-state.json");

    let cfg = config_for(
        &pki,
        mock.base_url(),
        &a,
        rdv.path(),
        data.path(),
        Some(state_file.clone()),
    );
    let outcome =
        run_worker_bootstrap_with_options(&cfg, BootstrapOptions::default(), unix_now_secs)
            .await
            .expect("la relecture /acknowledgement doit récupérer le reçu perdu");

    assert!(outcome.acknowledgement.recovered_via_read);
    assert_eq!(
        outcome.acknowledgement.status,
        "WORKER_DECLARATION_RECORDED"
    );
    assert_eq!(outcome.business_runs_started, 0);
    assert_eq!(
        state_file.metadata().unwrap().permissions().mode() & 0o7777,
        0o600
    );

    // Une seule tentative /acknowledge (zéro second UUID généré), suivie d'une relecture /acknowledgement.
    let ack_ids: BTreeSet<String> = {
        let st = mock.state.lock().unwrap();
        let ack_calls: Vec<_> = st
            .audit
            .iter()
            .filter(|e| e.path == "/internal/v1/worker-missions/acknowledge")
            .collect();
        assert_eq!(ack_calls.len(), 1);
        assert!(ack_calls[0].dropped_without_response);
        let read_calls: Vec<_> = st
            .audit
            .iter()
            .filter(|e| e.path == "/internal/v1/worker-missions/acknowledgement")
            .collect();
        assert_eq!(read_calls.len(), 1);
        assert_eq!(read_calls[0].status, 200);
        ack_calls
            .into_iter()
            .filter_map(|e| e.acknowledgement_id.clone())
            .collect()
    };
    assert_eq!(ack_ids.len(), 1);

    // Rejeu après redémarrage : réutilise exactement le même acknowledgement_id depuis state_file_path.
    let replayed =
        run_worker_bootstrap_with_options(&cfg, BootstrapOptions::default(), unix_now_secs)
            .await
            .expect("rejeu avec state_file_path conservé");
    assert_eq!(
        replayed.acknowledgement.acknowledgement_id,
        outcome.acknowledgement.acknowledgement_id
    );
    assert_eq!(replayed.business_runs_started, 0);

    daemon
        .shutdown_graceful("lost ack recovered")
        .await
        .unwrap();
    let (_p, _d, _v, runs, _a) = count_sqlite_rows(data.path());
    assert_eq!(runs, 0);
}

fn insert_conflicting_receipt(st: &mut MockAifmState, pki: &PkiMaterial, a: &MockAssignment) {
    let dummy_report = AppliedWorkflowReport {
        revision: 7,
        digest: EXPECTED_ABC_V7_RAW_DIGEST.to_owned(),
        admission_id: a.admission_id.hyphenated().to_string(),
        generation: 1,
        expires_at: a.expires_at,
        unleash_revision: UNLEASH_REVISION_FIXTURE.to_owned(),
        authority_generation: Uuid::from_u128(1).hyphenated().to_string(),
        daemon_epoch: 1,
        daemon_instance_id: Uuid::from_u128(2).hyphenated().to_string(),
        workflow_id: String::from("abc"),
        workflow_version_id: Uuid::from_u128(3).hyphenated().to_string(),
        version: 1,
        visibility: String::from("published"),
        draft_digest: EXPECTED_ABC_V7_RAW_DIGEST.to_owned(),
        normalized_digest: EXPECTED_ABC_V7_NORMALIZED_DIGEST.to_owned(),
        content_hash: EXPECTED_ABC_V7_NORMALIZED_DIGEST.to_owned(),
        validation_report_id: Uuid::from_u128(4).hyphenated().to_string(),
        publication_project_id: a.project_id.hyphenated().to_string(),
    };
    st.receipts.insert(
        a.mission_id,
        StoredMockReceipt {
            acknowledgement_id: Uuid::from_u128(0x9999_9999).hyphenated().to_string(),
            recorded_by_fp: pki.pod_one_fp.clone(),
            recorded_admission_id: a.admission_id.hyphenated().to_string(),
            worker_report: dummy_report,
            raw_bytes: b"{}".to_vec(),
        },
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_g0010_09_conflict_409_and_validation_rejects_bad_urls_and_claude_paths() {
    let pki = PkiMaterial::generate();
    let mock = MockAifmServer::start(&pki).await;
    let a = default_assignment(9, unix_now_secs() + 600);
    {
        let mut st = mock.state.lock().unwrap();
        st.publish("abc", 7, FIXTURE_ABC_V7_CONTENT.as_bytes());
        st.assign(a.clone());
        insert_conflicting_receipt(&mut st, &pki, &a);
    }

    let (data, rdv, daemon, _client) = start_in_proc_daemon().await;
    let cfg = config_for(&pki, mock.base_url(), &a, rdv.path(), data.path(), None);

    let err = run_worker_bootstrap_with_options(&cfg, BootstrapOptions::default(), unix_now_secs)
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        BootstrapError::AifmConflict {
            status: 409,
            ref code,
            ..
        } if code == "ACKNOWLEDGEMENT_CONFLICT"
    ));

    {
        let st = mock.state.lock().unwrap();
        let ack_calls: Vec<_> = st
            .audit
            .iter()
            .filter(|e| e.path == "/internal/v1/worker-missions/acknowledge")
            .collect();
        assert_eq!(
            ack_calls.len(),
            1,
            "un seul acknowledgement_id doit avoir été tenté"
        );
        assert_eq!(ack_calls[0].status, 409);
    }

    daemon.shutdown_graceful("409 done").await.unwrap();
    let (_p, _d, _v, runs, _a) = count_sqlite_rows(data.path());
    assert_eq!(runs, 0);

    // Validations négatives de configuration : URLs interdites, allowlist, chemins `.claude/` et permissions 0644.
    let mut bad_origin = cfg.clone();
    bad_origin.allowed_bootstrap_origins = vec![String::from("https://other.invalid:8443")];
    assert!(bad_origin.validate_and_load().is_err());

    let mut bad_scheme = cfg.clone();
    bad_scheme.base_url = String::from("http://localhost:8443");
    assert!(bad_scheme.validate_and_load().is_err());

    let mut bad_userinfo = cfg.clone();
    bad_userinfo.base_url = String::from("https://secret@localhost:8443");
    assert!(bad_userinfo.validate_and_load().is_err());

    let mut bad_query = cfg.clone();
    bad_query.base_url = format!("{}?token=leak", cfg.base_url);
    assert!(bad_query.validate_and_load().is_err());

    let bad_dir = local_test_dir("g0010-bad-cfg").unwrap();
    let mut claude_state = cfg.clone();
    claude_state.state_file_path = Some(bad_dir.path().join(".claude/state.json"));
    assert!(claude_state.validate_and_load().is_err());

    let mut claude_data = cfg.clone();
    claude_data.data_root = bad_dir.path().join(".claude/data");
    assert!(claude_data.validate_and_load().is_err());

    let bad_key = bad_dir.path().join("exposed.key");
    std::fs::write(&bad_key, b"key").unwrap();
    std::fs::set_permissions(&bad_key, PermissionsExt::from_mode(0o644)).unwrap();
    let mut wide_key_cfg = cfg.clone();
    wide_key_cfg.client_key_pem_path = bad_key;
    assert!(matches!(
        wide_key_cfg.validate_and_load().unwrap_err(),
        BootstrapError::ConfigValidation { .. }
    ));

    let bad_tok = bad_dir.path().join("exposed.token");
    std::fs::write(&bad_tok, b"token\n").unwrap();
    std::fs::set_permissions(&bad_tok, PermissionsExt::from_mode(0o644)).unwrap();
    let mut wide_tok_cfg = cfg;
    wide_tok_cfg.bearer_token_path = Some(bad_tok);
    assert!(matches!(
        wide_tok_cfg.validate_and_load().unwrap_err(),
        BootstrapError::ConfigValidation { .. }
    ));
}

#[tokio::test]
async fn t_g0010_10_pre_commit_drop_and_acknowledgement_503_recovery() {
    let pki = PkiMaterial::generate();
    let mock = MockAifmServer::start(&pki).await;

    // A) Coupure TCP avant persistance serveur (/acknowledgement = 409) : rejeu identique même avec max_503_retries = 0.
    let a = default_assignment(10, unix_now_secs() + 600);
    {
        let mut st = mock.state.lock().unwrap();
        st.publish("abc", 7, FIXTURE_ABC_V7_CONTENT.as_bytes());
        st.assign(a.clone());
        st.ack_drop_mode = AckDropMode::BeforePersist;
    }
    let (data_a, rdv_a, daemon_a, _ca) = start_in_proc_daemon().await;
    let cfg_a = config_for(&pki, mock.base_url(), &a, rdv_a.path(), data_a.path(), None);
    let out_a = run_worker_bootstrap_with_options(
        &cfg_a,
        BootstrapOptions {
            max_503_retries: 0,
            ..BootstrapOptions::default()
        },
        unix_now_secs,
    )
    .await
    .expect("le rejeu après coupure pré-commit doit réussir même avec max_503_retries=0");
    assert!(!out_a.acknowledgement.recovered_via_read);
    assert_eq!(out_a.business_runs_started, 0);
    {
        let st = mock.state.lock().unwrap();
        let ack_calls: Vec<_> = st
            .audit
            .iter()
            .filter(|e| e.path == "/internal/v1/worker-missions/acknowledge")
            .collect();
        let read_calls: Vec<_> = st
            .audit
            .iter()
            .filter(|e| e.path == "/internal/v1/worker-missions/acknowledgement")
            .collect();
        assert_eq!(ack_calls.len(), 2);
        assert!(ack_calls[0].dropped_without_response);
        assert_eq!(ack_calls[1].status, 200);
        assert_eq!(
            ack_calls[0].acknowledgement_id,
            ack_calls[1].acknowledgement_id
        );
        assert_eq!(read_calls.len(), 1);
        assert_eq!(read_calls[0].status, 409);
    }
    daemon_a
        .shutdown_graceful("pre-commit drop done")
        .await
        .unwrap();

    // B) Coupure après persistance + 503 transitoire sur /acknowledgement -> retente /acknowledgement (sans réémettre /acknowledge).
    let b = default_assignment(11, unix_now_secs() + 600);
    {
        let mut st = mock.state.lock().unwrap();
        st.assign(b.clone());
        st.audit.clear();
        st.ack_drop_mode = AckDropMode::AfterPersist;
        st.read_ack_503_remaining = 1;
    }
    let (data_b, rdv_b, daemon_b, _cb) = start_in_proc_daemon().await;
    let cfg_b = config_for(&pki, mock.base_url(), &b, rdv_b.path(), data_b.path(), None);
    let out_b = run_worker_bootstrap_with_options(
        &cfg_b,
        BootstrapOptions {
            max_503_retries: 1,
            ..BootstrapOptions::default()
        },
        unix_now_secs,
    )
    .await
    .expect("la relecture /acknowledgement après 503 doit récupérer le reçu");
    assert!(out_b.acknowledgement.recovered_via_read);
    {
        let st = mock.state.lock().unwrap();
        let ack_calls: Vec<_> = st
            .audit
            .iter()
            .filter(|e| e.path == "/internal/v1/worker-missions/acknowledge")
            .collect();
        let read_calls: Vec<_> = st
            .audit
            .iter()
            .filter(|e| e.path == "/internal/v1/worker-missions/acknowledgement")
            .collect();
        assert_eq!(ack_calls.len(), 1);
        assert_eq!(read_calls.len(), 2);
        assert_eq!(read_calls[0].status, 503);
        assert_eq!(read_calls[1].status, 200);
    }
    daemon_b
        .shutdown_graceful("ack-read 503 done")
        .await
        .unwrap();

    // C) Garde d'échéance sur /acknowledgement 503 : si clock_now + Retry-After >= expires_at, échec immédiat sans dormir.
    let now = unix_now_secs();
    let c = default_assignment(12, now + 1);
    {
        let mut st = mock.state.lock().unwrap();
        st.assign(c.clone());
        st.audit.clear();
        st.ack_drop_mode = AckDropMode::AfterPersist;
        st.read_ack_503_remaining = 2;
    }
    let (data_c, rdv_c, daemon_c, _cc) = start_in_proc_daemon().await;
    let cfg_c = config_for(&pki, mock.base_url(), &c, rdv_c.path(), data_c.path(), None);
    let started_at = Instant::now();
    let err_c = run_worker_bootstrap_with_options(
        &cfg_c,
        BootstrapOptions {
            max_503_retries: 2,
            ..BootstrapOptions::default()
        },
        move || now,
    )
    .await
    .unwrap_err();
    assert!(started_at.elapsed() < Duration::from_secs(1));
    assert!(matches!(
        err_c,
        BootstrapError::AifmUnavailable {
            last_status: Some(503),
            ..
        }
    ));
    daemon_c
        .shutdown_graceful("expiry guard done")
        .await
        .unwrap();
}

#[tokio::test]
async fn t_g0010_11_fetch_abc_7_after_abc_8_already_published_and_state_probe_first() {
    let pki = PkiMaterial::generate();
    let mock = MockAifmServer::start(&pki).await;
    let a7 = default_assignment(13, unix_now_secs() + 600);
    {
        let mut st = mock.state.lock().unwrap();
        // Publier BOTH abc@7 et abc@8 AVANT le fetch de a7.
        st.publish("abc", 7, FIXTURE_ABC_V7_CONTENT.as_bytes());
        st.publish("abc", 8, FIXTURE_ABC_V8_LOCAL_V2_CONTENT.as_bytes());
        st.assign(a7.clone());
    }

    let (data, rdv, daemon, _client) = start_in_proc_daemon().await;
    let state_dir = local_test_dir("g0010-probe-first").unwrap();
    let state_file = state_dir.path().join("state.json");
    let cfg = config_for(
        &pki,
        mock.base_url(),
        &a7,
        rdv.path(),
        data.path(),
        Some(state_file.clone()),
    );

    let first = run_worker_bootstrap_with_options(&cfg, BootstrapOptions::default(), unix_now_secs)
        .await
        .expect("a7 doit tirer abc@7 même si abc@8 existe déjà");
    assert_eq!(first.aifm_revision, 7);
    assert_eq!(
        first.pinned_workflow.raw_digest.as_prefixed_str(),
        EXPECTED_ABC_V7_RAW_DIGEST
    );
    assert_eq!(first.business_runs_started, 0);

    // Simuler un arrêt juste après ack_dispatched=true mais avant ack_confirmed=true :
    // le redémarrage doit sonder POST /acknowledgement EN PREMIER sans réémettre /acknowledge.
    let mut state_val: Value =
        serde_json::from_slice(&std::fs::read(&state_file).unwrap()).unwrap();
    assert_eq!(state_val["ack_dispatched"], json!(true));
    assert_eq!(state_val["ack_confirmed"], json!(true));
    state_val["ack_confirmed"] = json!(false);
    std::fs::write(&state_file, serde_json::to_vec_pretty(&state_val).unwrap()).unwrap();
    std::fs::set_permissions(&state_file, PermissionsExt::from_mode(0o600)).unwrap();
    {
        mock.state.lock().unwrap().audit.clear();
    }

    let resumed =
        run_worker_bootstrap_with_options(&cfg, BootstrapOptions::default(), unix_now_secs)
            .await
            .expect("reprise avec ack_dispatched && !ack_confirmed");
    assert!(resumed.acknowledgement.recovered_via_read);
    assert_eq!(
        resumed.acknowledgement.acknowledgement_id,
        first.acknowledgement.acknowledgement_id
    );
    assert_eq!(resumed.business_runs_started, 0);

    {
        let st = mock.state.lock().unwrap();
        let ack_calls = st
            .audit
            .iter()
            .filter(|e| e.path == "/internal/v1/worker-missions/acknowledge")
            .count();
        let read_calls: Vec<_> = st
            .audit
            .iter()
            .filter(|e| e.path == "/internal/v1/worker-missions/acknowledgement")
            .collect();
        assert_eq!(ack_calls, 0);
        assert_eq!(read_calls.len(), 1);
        assert_eq!(read_calls[0].status, 200);
    }

    let updated_state: Value =
        serde_json::from_slice(&std::fs::read(&state_file).unwrap()).unwrap();
    assert_eq!(updated_state["ack_confirmed"], json!(true));

    daemon.shutdown_graceful("probe-first done").await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "fournir UNLEASH_TEST_CLI_BIN construit depuis le même arbre que unleashd"]
async fn t_g0010_cli_binary_entrypoint_abc_v7_and_v8_pinning() {
    let cli_bin = strict_cli_fixture_bin();
    let pki = PkiMaterial::generate();
    let mock = MockAifmServer::start(&pki).await;
    let a7 = default_assignment(20, unix_now_secs() + 600);
    {
        let mut st = mock.state.lock().unwrap();
        st.publish("abc", 7, FIXTURE_ABC_V7_CONTENT.as_bytes());
        st.assign(a7.clone());
    }

    let rdv = local_test_dir("g0010-cli-rdv").unwrap();
    std::fs::set_permissions(rdv.path(), PermissionsExt::from_mode(0o700)).unwrap();
    let data = local_test_dir("g0010-cli-data").unwrap();
    let state_dir = local_test_dir("g0010-cli-state").unwrap();
    let cfg_path = state_dir.path().join("aifm-bootstrap.json");
    let state_file = state_dir.path().join("bootstrap-state.json");

    let (mut daemon_child, ready) = spawn_unleashd(data.path(), rdv.path());
    let auth_gen_str = ready["authority_generation"].as_str().unwrap().to_owned();
    let sock = rdv.path().join("daemon.sock");

    // 1. La CLI standard fonctionne sans aucune configuration AIFM.
    let cli_for_status = cli_bin.clone();
    let sock_for_status = sock.clone();
    let status_out = tokio::task::spawn_blocking(move || {
        Command::new(&cli_for_status)
            .arg("--socket")
            .arg(&sock_for_status)
            .args(["--json", "status"])
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(status_out.status.success());
    let status_json: Value = serde_json::from_slice(&status_out.stdout).unwrap();
    assert_eq!(status_json.get("mode"), Some(&json!("ready")));

    // 2. Pull + application + acquittement réel de `abc@7` via `unleash worker bootstrap`.
    let cfg = config_for(
        &pki,
        mock.base_url(),
        &a7,
        rdv.path(),
        data.path(),
        Some(state_file.clone()),
    );
    std::fs::write(&cfg_path, serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();
    let cli_for_v7 = cli_bin.clone();
    let cfg_v7_arg = cfg_path.clone();
    let out_v7 = tokio::task::spawn_blocking(move || {
        Command::new(&cli_for_v7)
            .args(["--json", "worker", "bootstrap", "--aifm-config"])
            .arg(&cfg_v7_arg)
            .output()
            .expect("exécution `unleash worker bootstrap`")
    })
    .await
    .unwrap();
    assert!(
        out_v7.status.success(),
        "worker bootstrap a échoué ({}): stderr={}",
        out_v7.status,
        String::from_utf8_lossy(&out_v7.stderr)
    );
    let outcome: Value = serde_json::from_slice(&out_v7.stdout).expect("JSON BootstrapOutcome");
    assert_eq!(outcome["status"], json!("bootstrapped"));
    assert_eq!(outcome["aifm_revision"], json!(7));
    assert_eq!(outcome["business_runs_started"], json!(0));
    assert_eq!(outcome["start_admission_required"], json!(true));
    assert_eq!(outcome["pinned_workflow"]["workflow_id"], json!("abc"));
    assert_eq!(outcome["pinned_workflow"]["local_version"], json!(1));
    assert_eq!(
        outcome["daemon"]["authority_generation"],
        json!(auth_gen_str)
    );
    assert_eq!(
        state_file.metadata().unwrap().permissions().mode() & 0o7777,
        0o600
    );
    assert_eq!(count_sqlite_rows(data.path()), (1, 1, 1, 0, 0));

    // 3. Publication d'une révision 8 puis bootstrap via le binaire CLI sur le même daemon.
    let a8 = MockAssignment {
        mission_id: Uuid::from_u128(0xA1F0_0000_0000_0000_0000_0000_0000_0880),
        attempt_id: Uuid::from_u128(0x2222_2222_2222_4222_8222_2222_2222_0880),
        run_id: Uuid::from_u128(0x0000_0003_ABCD_4ABC_8123_0000_0000_0880),
        revision: 8,
        admission_id: Uuid::from_u128(0x4444_4444_4444_4444_8444_4444_4444_0880),
        ..a7.clone()
    };
    {
        let mut st = mock.state.lock().unwrap();
        st.publish("abc", 8, FIXTURE_ABC_V8_LOCAL_V2_CONTENT.as_bytes());
        st.assign(a8.clone());
    }
    let cfg_v8_path = state_dir.path().join("aifm-bootstrap-v8.json");
    let cfg_v8 = config_for(&pki, mock.base_url(), &a8, rdv.path(), data.path(), None);
    std::fs::write(&cfg_v8_path, serde_json::to_vec_pretty(&cfg_v8).unwrap()).unwrap();
    let cli_for_v8 = cli_bin.clone();
    let cfg_v8_arg = cfg_v8_path.clone();
    let out_v8 = tokio::task::spawn_blocking(move || {
        Command::new(&cli_for_v8)
            .args(["--json", "worker", "bootstrap", "--aifm-config"])
            .arg(&cfg_v8_arg)
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(out_v8.status.success());
    let outcome_v8: Value = serde_json::from_slice(&out_v8.stdout).unwrap();
    assert_eq!(outcome_v8["aifm_revision"], json!(8));
    assert_eq!(outcome_v8["pinned_workflow"]["local_version"], json!(2));
    assert_eq!(count_sqlite_rows(data.path()), (1, 2, 2, 0, 0));

    let v1_id = outcome["pinned_workflow"]["workflow_version_id"]
        .as_str()
        .unwrap()
        .to_owned();
    confirm_and_verify_single_pinned_run(&sock, data.path(), &a7, &v1_id).await;

    let stop = Command::new(&cli_bin)
        .arg("--socket")
        .arg(&sock)
        .args(["--json", "daemon", "stop"])
        .output()
        .unwrap();
    assert!(stop.status.success());
    assert!(daemon_child.wait().unwrap().success());

    // 4. Conflit 409 via binaire CLI sur un daemon vierge -> exit code 4 (CliExit::Conflict).
    let rdv_conflict = local_test_dir("g0010-cli-409-rdv").unwrap();
    std::fs::set_permissions(rdv_conflict.path(), PermissionsExt::from_mode(0o700)).unwrap();
    let data_conflict = local_test_dir("g0010-cli-409-data").unwrap();
    let (mut daemon_conflict, _ready_conflict) =
        spawn_unleashd(data_conflict.path(), rdv_conflict.path());
    let sock_conflict = rdv_conflict.path().join("daemon.sock");

    let a_conflict = default_assignment(21, unix_now_secs() + 600);
    {
        let mut st = mock.state.lock().unwrap();
        st.assign(a_conflict.clone());
        insert_conflicting_receipt(&mut st, &pki, &a_conflict);
    }
    let cfg_conflict_path = state_dir.path().join("conflict.json");
    let cfg_conflict = config_for(
        &pki,
        mock.base_url(),
        &a_conflict,
        rdv_conflict.path(),
        data_conflict.path(),
        None,
    );
    std::fs::write(
        &cfg_conflict_path,
        serde_json::to_vec_pretty(&cfg_conflict).unwrap(),
    )
    .unwrap();
    let cli_for_conflict = cli_bin.clone();
    let conflict_arg = cfg_conflict_path.clone();
    let out_conflict = tokio::task::spawn_blocking(move || {
        Command::new(&cli_for_conflict)
            .args(["--json", "worker", "bootstrap", "--aifm-config"])
            .arg(&conflict_arg)
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert_eq!(out_conflict.status.code(), Some(4));
    let err_json: Value = serde_json::from_slice(&out_conflict.stderr).unwrap();
    assert_eq!(err_json["http_status"], json!(409));
    assert_eq!(err_json["aifm_code"], json!("ACKNOWLEDGEMENT_CONFLICT"));

    let stop_conflict = Command::new(&cli_bin)
        .arg("--socket")
        .arg(&sock_conflict)
        .args(["--json", "daemon", "stop"])
        .output()
        .unwrap();
    assert!(stop_conflict.status.success());
    assert!(daemon_conflict.wait().unwrap().success());
}

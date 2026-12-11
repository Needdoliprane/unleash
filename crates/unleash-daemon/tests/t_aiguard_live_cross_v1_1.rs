// SPDX-License-Identifier: Apache-2.0
// AUD-UNL-001 / AUD-UNL-005 / AUD-UNL-006 (A1 = A)
//! Test croisé réel `UnleashDaemon` <-> vrai binaire `agentsandbox` (`ai-guard`) :
//! Phase 1 `RequireApproval` -> décision opérateur réelle dans `ai-guard`
//! (`/api/v1/human/approvals/{id}/decide`) -> `ResolveActionApproval` Unleash ->
//! Phase 2 `POST /v1/evaluate` (`approval_v1` sur mTLS + Bearer + HMAC RFC 8785) :
//! - Scénario 1 : `approve` dans `ai-guard` -> Phase 2 `Allow` -> `dispatch_count == 1`, sauvegarde `verified`.
//! - Scénario 2 : `deny` dans `ai-guard` -> même avec `ResolveActionApproval(approve)` côté Unleash,
//!   Phase 2 `Deny` -> `dispatch_count == 0`, sauvegarde `blocked` (`authorization_denied`).
//!
//! Exécution explicite :
//! `UNLEASH_TEST_AIGUARD_BIN=/chemin/vers/agentsandbox cargo test -p unleash-daemon --test t_aiguard_live_cross_v1_1 --locked -- --ignored --nocapture`

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::error::Error;
use std::fmt::Write as _;
use std::fs::{self, Permissions};
use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};
use secrecy::SecretString;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::{
    CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName,
};
use tokio_rustls::rustls::{ClientConfig as RustlsClientConfig, RootCertStore};
use unleash_client::{ClientConfig, UnleashClient};
use unleash_daemon::{DaemonConfig, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{CommandId, RequestId, Revision, SecretRef};
use unleash_platform::keyring::{KeyringPort as _, LocalSecureKeyring};
use unleash_protocol::{ClientKind, CommandEnvelope, ProtocolVersion, QueryEnvelope, ReceiptState};
use unleash_testkit::{OwnedChild, local_test_dir};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const HMAC_KEY: &str = "aiguard-daemon-cross-hmac-key-0123456789abcd";
const RUNNER_TOKEN: &str = "aiguard-daemon-cross-runner-token-0123456789ef";

fn obj(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => panic!("JSON object expected"),
    }
}

fn require_aiguard_bin() -> Result<PathBuf, Box<dyn Error>> {
    let raw = std::env::var("UNLEASH_TEST_AIGUARD_BIN")
        .map_err(|_| "UNLEASH_TEST_AIGUARD_BIN absent : chemin vers agentsandbox requis")?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("UNLEASH_TEST_AIGUARD_BIN vide".into());
    }
    let path = PathBuf::from(trimmed);
    if !path.is_file() {
        return Err(format!("Binaire agentsandbox introuvable : {}", path.display()).into());
    }
    Ok(path)
}

fn write_private_file(path: &Path, content: &[u8]) -> Result<(), Box<dyn Error>> {
    fs::write(path, content)?;
    fs::set_permissions(path, Permissions::from_mode(0o600))?;
    Ok(())
}

fn encode_hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

struct MtlsFixture {
    ca_cert_path: PathBuf,
    ca_der: Vec<u8>,
    ca_pem_str: String,
    server_cert_path: PathBuf,
    server_key_path: PathBuf,
    client_der: Vec<u8>,
    client_pk8_der: Vec<u8>,
    client_identity_pem_str: String,
    client_sha256_identity: String,
}

fn generate_mtls_fixture(pki_dir: &Path) -> Result<MtlsFixture, Box<dyn Error>> {
    fs::create_dir_all(pki_dir)?;
    fs::set_permissions(pki_dir, Permissions::from_mode(0o700))?;

    let run_openssl = |args: &[&str]| -> Result<(), Box<dyn Error>> {
        let out = Command::new("openssl")
            .current_dir(pki_dir)
            .args(args)
            .output()?;
        if !out.status.success() {
            return Err(format!(
                "openssl {:?} a échoué ({}) : {}",
                args,
                out.status,
                String::from_utf8_lossy(&out.stderr)
            )
            .into());
        }
        Ok(())
    };

    run_openssl(&[
        "req",
        "-x509",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-keyout",
        "ca.key",
        "-out",
        "ca.crt",
        "-days",
        "2",
        "-subj",
        "/CN=unleash-daemon-cross-ca",
    ])?;
    fs::set_permissions(pki_dir.join("ca.key"), Permissions::from_mode(0o600))?;

    write_private_file(
        &pki_dir.join("ext.cnf"),
        b"[server]\n\
          basicConstraints = CA:FALSE\n\
          keyUsage = digitalSignature, keyEncipherment\n\
          extendedKeyUsage = serverAuth\n\
          subjectAltName = DNS:localhost,IP:127.0.0.1\n\
          [client]\n\
          basicConstraints = CA:FALSE\n\
          keyUsage = digitalSignature, keyEncipherment\n\
          extendedKeyUsage = clientAuth\n",
    )?;

    for (name, subj, ext) in [
        ("server", "/CN=localhost", "server"),
        ("client", "/CN=unleash-daemon-cross", "client"),
    ] {
        let key = format!("{name}.key");
        let csr = format!("{name}.csr");
        let crt = format!("{name}.crt");
        run_openssl(&[
            "req", "-newkey", "rsa:2048", "-nodes", "-keyout", &key, "-out", &csr, "-subj", subj,
        ])?;
        fs::set_permissions(pki_dir.join(&key), Permissions::from_mode(0o600))?;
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
            "2",
            "-sha256",
            "-extfile",
            "ext.cnf",
            "-extensions",
            ext,
        ])?;
        fs::set_permissions(pki_dir.join(&crt), Permissions::from_mode(0o600))?;
    }

    run_openssl(&["x509", "-in", "ca.crt", "-outform", "DER", "-out", "ca.der"])?;
    run_openssl(&[
        "x509",
        "-in",
        "client.crt",
        "-outform",
        "DER",
        "-out",
        "client.der",
    ])?;
    run_openssl(&[
        "pkcs8",
        "-topk8",
        "-nocrypt",
        "-in",
        "client.key",
        "-outform",
        "DER",
        "-out",
        "client.pk8.der",
    ])?;

    let ca_cert_path = pki_dir.join("ca.crt");
    let ca_pem_str = fs::read_to_string(&ca_cert_path)?;
    let ca_der = fs::read(pki_dir.join("ca.der"))?;
    let server_cert_path = pki_dir.join("server.crt");
    let server_key_path = pki_dir.join("server.key");
    let client_crt_str = fs::read_to_string(pki_dir.join("client.crt"))?;
    let client_key_str = fs::read_to_string(pki_dir.join("client.key"))?;
    let client_identity_pem_str = format!("{client_crt_str}\n{client_key_str}");
    let client_der = fs::read(pki_dir.join("client.der"))?;
    let client_pk8_der = fs::read(pki_dir.join("client.pk8.der"))?;
    let client_sha256_identity =
        format!("sha256:{}", encode_hex_lower(&Sha256::digest(&client_der)));

    Ok(MtlsFixture {
        ca_cert_path,
        ca_der,
        ca_pem_str,
        server_cert_path,
        server_key_path,
        client_der,
        client_pk8_der,
        client_identity_pem_str,
        client_sha256_identity,
    })
}

struct RunningAiGuardGateway {
    _child: OwnedChild,
    addr: SocketAddr,
    base_url: String,
    operator_token: String,
    _drain_handle: std::thread::JoinHandle<()>,
}

fn spawn_aiguard_gateway(
    bin: &Path,
    root: &Path,
    mtls: &MtlsFixture,
) -> Result<RunningAiGuardGateway, Box<dyn Error>> {
    let install_dir = root.join("install");
    let init_out = Command::new(bin)
        .env_clear()
        .args([
            "human-sources",
            "initialize-native",
            "--tenant-id",
            "tenant-a",
            "--initial-operator-name",
            "E2E Operator",
            "--initial-operator-organization",
            "unleash-e2e",
            "--initial-operator-capabilities",
            "read-metadata,read-tenant-metadata,read-configuration,approve-launch",
            "--output-dir",
        ])
        .arg(&install_dir)
        .output()?;
    if !init_out.status.success() {
        return Err(format!(
            "agentsandbox human-sources initialize-native a échoué ({}) : {}",
            init_out.status,
            String::from_utf8_lossy(&init_out.stderr)
        )
        .into());
    }
    let init_json: Value = serde_json::from_slice(&init_out.stdout)?;
    let tenants_file = init_json
        .get("tenants_file")
        .and_then(Value::as_str)
        .ok_or("tenants_file absent")?;
    let manifest_file = init_json
        .get("human_sources_manifest")
        .and_then(Value::as_str)
        .ok_or("human_sources_manifest absent")?;
    let control_rev = init_json
        .get("human_control_config_revision")
        .and_then(Value::as_u64)
        .ok_or("human_control_config_revision absent")?;
    let operator_cred_file = init_json
        .get("initial_operator")
        .and_then(|v| v.get("credential_file"))
        .and_then(Value::as_str)
        .ok_or("initial_operator.credential_file absent")?;
    let operator_token = fs::read_to_string(operator_cred_file)?.trim().to_owned();

    let cfg_dir = root.join("cfg");
    fs::create_dir_all(&cfg_dir)?;
    fs::set_permissions(&cfg_dir, Permissions::from_mode(0o700))?;

    let hmac_file = cfg_dir.join("guard_hmac.key");
    write_private_file(&hmac_file, HMAC_KEY.as_bytes())?;
    let token_file = cfg_dir.join("guard_runner.token");
    write_private_file(&token_file, RUNNER_TOKEN.as_bytes())?;
    let policy_file = cfg_dir.join("policy.json");
    write_private_file(
        &policy_file,
        br#"{"allowed_argv":[["/usr/bin/id"]],"denied_executables":["sudo","rm"]}"#,
    )?;

    let isolated_root = root.join("isolated-only-workspace");
    fs::create_dir_all(&isolated_root)?;
    let guard_cfg_file = cfg_dir.join("guard_v1.json");
    let guard_cfg = json!({
        "default_tenant": {
            "hmac_key_file": hmac_file,
            "runner_token_file": token_file,
            "mtls_allowed_identities": [mtls.client_sha256_identity],
            "rules": {
                "policy_revision": 11,
                "profile": "strict",
                "allowed_workspace_roots": [isolated_root],
                "allowed_executables": ["id"],
                "denied_executables": ["sudo", "rm"],
                "allowed_egress_hosts": [],
                "allowed_model_providers": ["ollama"],
                "model_local_only": true,
                "default_allow_ttl_ms": 60_000,
                "default_approval_ttl_ms": 300_000,
                "default_server_budget_ms": 15_000,
                "jev_fail_mode": "unavailable",
                "denied_paths": [],
                "denied_connectors": []
            }
        }
    });
    write_private_file(
        &guard_cfg_file,
        serde_json::to_vec_pretty(&guard_cfg)?.as_slice(),
    )?;

    let mut child = OwnedChild::new(
        Command::new(bin)
            .env_clear()
            .args([
                "gateway",
                "--listen",
                "127.0.0.1:0",
                "--human-source-mode",
                "owned_sources",
                "--jev-backend",
                "rust-rules",
                "--tenants-file",
                tenants_file,
                "--human-sources-manifest",
                manifest_file,
                "--human-control-config-revision",
                &control_rev.to_string(),
            ])
            .arg("--policy")
            .arg(&policy_file)
            .arg("--tls-cert")
            .arg(&mtls.server_cert_path)
            .arg("--tls-key")
            .arg(&mtls.server_key_path)
            .arg("--mtls-ca-cert")
            .arg(&mtls.ca_cert_path)
            .arg("--guard-v1-config")
            .arg(&guard_cfg_file)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?,
    );

    let stderr = child.stderr.take().ok_or("stderr agentsandbox absent")?;
    let (tx, rx) = mpsc::channel::<Result<SocketAddr, String>>();
    let drain_handle = std::thread::spawn(move || {
        let reader = BufReader::new(stderr);
        let mut reported = false;
        let mut boot_logs = Vec::new();
        for line_res in reader.lines() {
            let Ok(line) = line_res else {
                break;
            };
            if !reported {
                if let Some(addr_str) = line
                    .strip_prefix("Gateway ")
                    .and_then(|tail| tail.split_whitespace().next())
                    && let Ok(addr) = addr_str.parse::<SocketAddr>()
                {
                    let _ = tx.send(Ok(addr));
                    reported = true;
                    continue;
                }
                if boot_logs.len() < 24 {
                    boot_logs.push(line);
                }
            }
        }
        if !reported {
            let _ = tx.send(Err(boot_logs.join(" | ")));
        }
    });

    let addr = rx
        .recv_timeout(Duration::from_secs(15))
        .map_err(|_| "timeout attente écoute agentsandbox gateway")?
        .map_err(|diag| format!("agentsandbox gateway arrêté avant écoute : {diag}"))?;

    Ok(RunningAiGuardGateway {
        _child: child,
        addr,
        base_url: format!("https://127.0.0.1:{}", addr.port()),
        operator_token,
        _drain_handle: drain_handle,
    })
}

fn decode_chunked(mut bytes: &[u8]) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut out = Vec::new();
    loop {
        let crlf = bytes
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or("chunk header CRLF absent")?;
        let size_line = std::str::from_utf8(bytes.get(..crlf).ok_or("chunk header hors bornes")?)?;
        let size_hex = size_line.split(';').next().unwrap_or(size_line).trim();
        let len = usize::from_str_radix(size_hex, 16)?;
        bytes = bytes.get(crlf + 2..).ok_or("chunk tronqué après CRLF")?;
        if len == 0 {
            break;
        }
        let payload_slice = bytes.get(..len).ok_or("chunk tronqué")?;
        out.extend_from_slice(payload_slice);
        bytes = bytes.get(len + 2..).ok_or("chunk CRLF final absent")?;
    }
    Ok(out)
}

async fn mtls_operator_json_request(
    addr: SocketAddr,
    mtls: &MtlsFixture,
    operator_token: &str,
    context_header: Option<&str>,
    method: &str,
    path: &str,
    json_body: Option<&Value>,
) -> Result<(u16, Value), Box<dyn Error>> {
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(mtls.ca_der.clone()))?;
    let tls_cfg =
        RustlsClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_client_auth_cert(
                vec![CertificateDer::from(mtls.client_der.clone())],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(mtls.client_pk8_der.clone())),
            )?;
    let connector = TlsConnector::from(Arc::new(tls_cfg));
    let tcp = TcpStream::connect(addr).await?;
    let server_name = ServerName::try_from("127.0.0.1").unwrap();
    let mut tls = connector.connect(server_name, tcp).await?;

    let body_bytes = match json_body {
        Some(v) => serde_json::to_vec(v)?,
        None => Vec::new(),
    };
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {operator_token}\r\nConnection: close\r\n",
        addr.port()
    );
    if let Some(ctx) = context_header {
        let _ = write!(req, "x-aiguard-context: {ctx}\r\n");
    }
    if json_body.is_some() {
        let _ = write!(
            req,
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body_bytes.len()
        );
    }
    req.push_str("\r\n");

    tls.write_all(req.as_bytes()).await?;
    if !body_bytes.is_empty() {
        tls.write_all(&body_bytes).await?;
    }
    tls.flush().await?;

    let mut raw = Vec::new();
    let mut buf = [0_u8; 4096];
    loop {
        match tls.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                if let Some(chunk) = buf.get(..n) {
                    raw.extend_from_slice(chunk);
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof && !raw.is_empty() => {
                break;
            }
            Err(err) => return Err(err.into()),
        }
    }
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("séparateur HTTP absent")?;
    let head = String::from_utf8_lossy(raw.get(..sep).ok_or("en-tête HTTP hors bornes")?);
    let status: u16 = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .ok_or("statut HTTP absent")?;
    let is_chunked = head.lines().any(|l| {
        l.to_ascii_lowercase().starts_with("transfer-encoding:")
            && l.to_ascii_lowercase().contains("chunked")
    });
    let raw_body = raw.get(sep + 4..).ok_or("corps HTTP hors bornes")?;
    let body = if is_chunked {
        decode_chunked(raw_body)?
    } else {
        raw_body.to_vec()
    };
    let parsed: Value = serde_json::from_slice(&body)?;
    Ok((status, parsed))
}

#[tokio::test]
#[ignore = "requiert UNLEASH_TEST_AIGUARD_BIN=/chemin/vers/agentsandbox"]
async fn t_aiguard_live_cross_v1_1_daemon_phase1_human_decision_and_phase2_approval() -> TestResult
{
    let bin = require_aiguard_bin()?;
    let root_dir = local_test_dir("unleash-daemon-aiguard-cross")?;
    let root = root_dir.path().canonicalize()?;
    fs::set_permissions(&root, Permissions::from_mode(0o700))?;
    let pki_dir = root.join("pki");
    let mtls = generate_mtls_fixture(&pki_dir)?;
    let gw = spawn_aiguard_gateway(&bin, &root, &mtls)?;

    // Resolve the AI-Guard operator administration context once over mTLS.
    let (id_status, id_body) = mtls_operator_json_request(
        gw.addr,
        &mtls,
        &gw.operator_token,
        None,
        "GET",
        "/api/v1/human/identity",
        None,
    )
    .await?;
    assert_eq!(id_status, 200, "GET /api/v1/human/identity: {id_body}");
    let admin_ctx_id = id_body
        .get("contexts")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .find(|c| c.get("mode").and_then(Value::as_str) == Some("administration"))
        })
        .and_then(|c| c.get("id"))
        .and_then(Value::as_str)
        .ok_or("contexte administration absent dans /api/v1/human/identity")?
        .to_owned();

    // Prepare UnleashDaemon keyring bundle with mTLS client cert, CA root cert, Bearer & HMAC.
    let keyring = Arc::new(LocalSecureKeyring::new());
    let guard_sref = SecretRef::new("keychain://ovpt/test/aiguard-cross-cred").unwrap();
    let cred_bundle = json!({
        "bearer_token": RUNNER_TOKEN,
        "hmac_key": HMAC_KEY,
        "client_identity_pem": mtls.client_identity_pem_str,
        "ca_cert_pem": mtls.ca_pem_str,
    });
    keyring
        .store(&guard_sref, SecretString::from(cred_bundle.to_string()))
        .unwrap();

    let rdv = local_test_dir("unleash-cross-rdv")?;
    fs::set_permissions(rdv.path(), Permissions::from_mode(0o700))?;
    let data = local_test_dir("unleash-cross-data")?;
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        provider_keyring: keyring,
        ..DaemonConfig::default()
    })
    .await?
    else {
        panic!("daemon attendu");
    };

    let mut admin = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "aiguard-cross-v1-1",
    ))
    .await?;
    let auth_gen = admin.hello().authority_generation;

    let set_sref_rcpt = admin
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(101),
            command_id: CommandId::from_u128(101),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: None,
            aggregate_id: Uuid::from_u128(0xC001_0001),
            expected_revision: Revision::INITIAL,
            command_type: "SetSecretReference".into(),
            payload: obj(json!({
                "secret_ref_id": "aiguard-cross-cred",
                "opaque_secret_ref": guard_sref.as_opaque_str(),
                "target_kind": "guard_config",
                "target_id": "default",
                "scope_kind": "user",
                "scope_id": "default",
                "reason": "live cross mTLS + HMAC test"
            })),
        })
        .await?;
    assert_eq!(set_sref_rcpt.state, ReceiptState::Completed);

    let cfg_rcpt = admin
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
            payload: obj(json!({
                "config": {
                    "config_id": "default",
                    "guard_mode": "guard_required",
                    "endpoint": gw.base_url,
                    "transport": "https_mtls",
                    "secret_ref_id": "aiguard-cross-cred",
                    "evaluate_timeout_ms": 5000,
                    "health_check_interval_s": 30,
                    "decision_cache_max_age_s": 0,
                    "fallback_policy_ref": null,
                    "guard_mapping_profile": "unleash.guard_mapping.approval_v1",
                    "reason": "live cross test v1.1"
                }
            })),
        })
        .await?;
    assert!(matches!(
        cfg_rcpt.state,
        ReceiptState::Accepted | ReceiptState::Completed
    ));

    // Scenario 1: Phase 1 RequireApproval -> AI-Guard human APPROVE -> Unleash ResolveActionApproval(approve)
    //             -> Phase 2 Allow -> backup verified, dispatch_count == 1.
    let backup_ok_id = Uuid::from_u128(0xC002_0001);
    admin
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(201),
            command_id: CommandId::from_u128(201),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: None,
            aggregate_id: backup_ok_id,
            expected_revision: Revision::INITIAL,
            command_type: "RequestBackup".into(),
            payload: Map::new(),
        })
        .await?;

    let p1_ok_dl = tokio::time::Instant::now() + Duration::from_secs(15);
    let (aid_ok, scope_ok, hash_ok, rev_ok) = loop {
        let db = Connection::open_with_flags(
            data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let row: Option<(String, String, Option<String>, String, i64)> = db
            .query_row(
                "SELECT a.action_id, a.state, a.approval_scope, a.payload_hash, a.revision
                 FROM backup_requests b JOIN actions a ON a.action_id = b.action_id
                 WHERE b.backup_id = ?1",
                [backup_ok_id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .ok();
        if let Some((aid, st, Some(sc), dig, rv)) = row
            && st == "approval_required"
        {
            break (aid, sc, dig, u64::try_from(rv).unwrap());
        }
        assert!(
            tokio::time::Instant::now() < p1_ok_dl,
            "Phase 1 backup_ok did not reach approval_required"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };

    // Fetch pending approval ID from real AI-Guard human API and approve it!
    let (list_st, list_body) = mtls_operator_json_request(
        gw.addr,
        &mtls,
        &gw.operator_token,
        Some(&admin_ctx_id),
        "GET",
        "/api/v1/human/approvals",
        None,
    )
    .await?;
    assert_eq!(list_st, 200, "GET /api/v1/human/approvals: {list_body}");
    let approval_id_1 = list_body
        .get("items")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .find(|item| item.get("status").and_then(Value::as_str) == Some("pending"))
                .and_then(|item| item.get("approval_id"))
                .and_then(Value::as_str)
        })
        .ok_or_else(|| format!("aucune approbation pending dans ai-guard : {list_body}"))?
        .to_owned();

    let (dec_ok_st, dec_ok_body) = mtls_operator_json_request(
        gw.addr,
        &mtls,
        &gw.operator_token,
        Some(&admin_ctx_id),
        "POST",
        &format!("/api/v1/human/approvals/{approval_id_1}/decide"),
        Some(&json!({
            "version": 1,
            "operation_id": Uuid::new_v4().to_string(),
            "decision": "approve",
            "reason": "Approbation opérateur réelle dans ai-guard"
        })),
    )
    .await?;
    assert_eq!(
        dec_ok_st, 200,
        "POST /api/v1/human/approvals/{{id}}/decide approve: {dec_ok_body}"
    );
    assert_eq!(
        dec_ok_body.get("decision").and_then(Value::as_str),
        Some("approve")
    );

    admin
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(202),
            command_id: CommandId::from_u128(202),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: None,
            aggregate_id: aid_ok.parse::<Uuid>().unwrap(),
            expected_revision: Revision::new(rev_ok),
            command_type: "ResolveActionApproval".into(),
            payload: obj(json!({
                "action_id": aid_ok,
                "approval_scope": scope_ok,
                "payload_digest": hash_ok,
                "decision": "approve",
                "reason": "Relais Phase 2 après approbation ai-guard"
            })),
        })
        .await?;

    let p2_ok_dl = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let m = admin
            .query(&QueryEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(203),
                query_type: "GetBackupManifest".into(),
                project_id: None,
                payload: obj(json!({ "backup_id": backup_ok_id })),
            })
            .await?;
        let state_str = m.result.get("state").and_then(Value::as_str);
        let action_state_str = m.result.get("action_state").and_then(Value::as_str);
        if state_str == Some("completed") && action_state_str == Some("observed_success") {
            break;
        }
        assert_ne!(
            state_str,
            Some("blocked"),
            "backup_ok bloqué inopinément : {:?}",
            m.result
        );
        assert!(
            tokio::time::Instant::now() < p2_ok_dl,
            "backup_ok non complété à temps : {:?}",
            m.result
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    {
        let db = Connection::open_with_flags(
            data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let dispatches_ok: i64 = db.query_row(
            "SELECT COUNT(*) FROM action_dispatches WHERE action_id = ?1",
            [&aid_ok],
            |r| r.get(0),
        )?;
        assert_eq!(
            dispatches_ok, 1,
            "Phase 2 Allow doit produire exactement 1 dispatch"
        );
    }

    // Scenario 2: Phase 1 RequireApproval -> AI-Guard human DENY ->
    //             even if Unleash operator calls ResolveActionApproval(approve),
    //             real agentsandbox Phase 2 returns Deny -> dispatch_count == 0, backup blocked.
    let backup_deny_id = Uuid::from_u128(0xC003_0001);
    admin
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(301),
            command_id: CommandId::from_u128(301),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: None,
            aggregate_id: backup_deny_id,
            expected_revision: Revision::INITIAL,
            command_type: "RequestBackup".into(),
            payload: Map::new(),
        })
        .await?;

    let p1_deny_dl = tokio::time::Instant::now() + Duration::from_secs(15);
    let (aid_deny, scope_deny, hash_deny, rev_deny) = loop {
        let db = Connection::open_with_flags(
            data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let row: Option<(String, String, Option<String>, String, i64)> = db
            .query_row(
                "SELECT a.action_id, a.state, a.approval_scope, a.payload_hash, a.revision
                 FROM backup_requests b JOIN actions a ON a.action_id = b.action_id
                 WHERE b.backup_id = ?1",
                [backup_deny_id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .ok();
        if let Some((aid, st, Some(sc), dig, rv)) = row
            && st == "approval_required"
        {
            break (aid, sc, dig, u64::try_from(rv).unwrap());
        }
        assert!(
            tokio::time::Instant::now() < p1_deny_dl,
            "Phase 1 backup_deny did not reach approval_required"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };

    let (list_st2, list_body2) = mtls_operator_json_request(
        gw.addr,
        &mtls,
        &gw.operator_token,
        Some(&admin_ctx_id),
        "GET",
        "/api/v1/human/approvals",
        None,
    )
    .await?;
    assert_eq!(list_st2, 200, "GET /api/v1/human/approvals 2: {list_body2}");
    let approval_id_2 = list_body2
        .get("items")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .find(|item| item.get("status").and_then(Value::as_str) == Some("pending"))
                .and_then(|item| item.get("approval_id"))
                .and_then(Value::as_str)
        })
        .ok_or_else(|| format!("aucune seconde approbation pending : {list_body2}"))?
        .to_owned();

    let (dec_deny_st, dec_deny_body) = mtls_operator_json_request(
        gw.addr,
        &mtls,
        &gw.operator_token,
        Some(&admin_ctx_id),
        "POST",
        &format!("/api/v1/human/approvals/{approval_id_2}/decide"),
        Some(&json!({
            "version": 1,
            "operation_id": Uuid::new_v4().to_string(),
            "decision": "deny",
            "reason": "Refus opérateur réel dans ai-guard"
        })),
    )
    .await?;
    assert_eq!(
        dec_deny_st, 200,
        "POST /api/v1/human/approvals/{{id}}/decide deny: {dec_deny_body}"
    );
    assert_eq!(
        dec_deny_body.get("decision").and_then(Value::as_str),
        Some("deny")
    );

    admin
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(302),
            command_id: CommandId::from_u128(302),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: None,
            aggregate_id: aid_deny.parse::<Uuid>().unwrap(),
            expected_revision: Revision::new(rev_deny),
            command_type: "ResolveActionApproval".into(),
            payload: obj(json!({
                "action_id": aid_deny,
                "approval_scope": scope_deny,
                "payload_digest": hash_deny,
                "decision": "approve",
                "reason": "Tentative Unleash après refus dans ai-guard"
            })),
        })
        .await?;

    let p2_deny_dl = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let m = admin
            .query(&QueryEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(303),
                query_type: "GetBackupManifest".into(),
                project_id: None,
                payload: obj(json!({ "backup_id": backup_deny_id })),
            })
            .await?;
        let state_str = m.result.get("state").and_then(Value::as_str);
        if state_str == Some("blocked") {
            assert_eq!(
                m.result.get("blocked_reason").and_then(Value::as_str),
                Some("authorization_denied")
            );
            break;
        }
        assert_ne!(
            state_str,
            Some("completed"),
            "backup_deny NE DOIT JAMAIS être complété après refus Phase 2 : {:?}",
            m.result
        );
        assert!(
            tokio::time::Instant::now() < p2_deny_dl,
            "backup_deny non bloqué à temps : {:?}",
            m.result
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    {
        let db = Connection::open_with_flags(
            data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let dispatches_deny: i64 = db.query_row(
            "SELECT COUNT(*) FROM action_dispatches WHERE action_id = ?1",
            [&aid_deny],
            |r| r.get(0),
        )?;
        assert_eq!(
            dispatches_deny, 0,
            "Phase 2 Deny d'agentsandbox ne doit jamais produire de dispatch"
        );
    }

    handle.shutdown_graceful("live cross test complete").await?;
    Ok(())
}

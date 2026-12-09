// SPDX-License-Identifier: Apache-2.0
//! Intégration daemon IPC `F-FUNC-04a` : sonde passive `TestProviderProfile(phase=Inventory)`
//! de bout en bout pour Ollama (`/api/tags`), OpenAI-compatible local (`/v1/models`),
//! `OpenRouter` (`/api/v1/models` + Bearer + `extra_headers`), auto-hébergé HTTPS avec CA PEM
//! privée (`ProviderTlsConfig`) + `CustomHeader` + `None` (fail-closed sur cloud), et Google
//! Gemini natif (`/v1beta/models` strictement via en-tête `x-goog-api-key`, zéro `?key=`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::indexing_slicing
)]

use std::error::Error;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags};
use secrecy::SecretString;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio_rustls::rustls::{ServerConfig, crypto::aws_lc_rs};
use unleash_client::{ClientConfig, UnleashClient};
use unleash_daemon::{DaemonConfig, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{ActorId, CommandId, RequestId, Revision, SecretRef};
use unleash_platform::KeyringPort;
use unleash_protocol::{ClientKind, CommandEnvelope, ProtocolVersion, QueryEnvelope, ReceiptState};
use unleash_store::{
    AggregateKind, CallerAuthority, CallerRole, CommandMutation, CommitCommandRequest,
    SecretReferenceInput, StoreConfig, UnleashStore,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error + Send + Sync>>;

struct LocalTlsPki {
    _dir: tempfile::TempDir,
    ca_pem_path: PathBuf,
    ca_der: Vec<u8>,
    server: Arc<ServerConfig>,
}

fn run_openssl(root: &Path, args: &[&str]) -> TestResult {
    let bin = if Path::new("/usr/bin/openssl").is_file() {
        "/usr/bin/openssl"
    } else {
        "openssl"
    };
    let mut cmd = Command::new(bin);
    for arg in args {
        if let Some(rel) = arg.strip_prefix('@') {
            cmd.arg(root.join(rel));
        } else {
            cmd.arg(arg);
        }
    }
    let out = cmd.output()?;
    if !out.status.success() {
        return Err(format!("openssl failed: {}", String::from_utf8_lossy(&out.stderr)).into());
    }
    Ok(())
}

fn generate_tls_pki() -> TestResult<LocalTlsPki> {
    let dir = local_test_dir("f04a-daemon-tls")?;
    let root = dir.path();
    std::fs::write(
        root.join("fixture.cnf"),
        concat!(
            "[req]\ndistinguished_name=dn\n[dn]\n[ca]\n",
            "basicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\n",
            "[server]\nbasicConstraints=critical,CA:FALSE\n",
            "keyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\n",
            "subjectAltName=DNS:localhost\n"
        ),
    )?;
    for args in [
        vec![
            "ecparam",
            "-name",
            "prime256v1",
            "-genkey",
            "-noout",
            "-out",
            "@ca.key",
        ],
        vec![
            "req",
            "-new",
            "-x509",
            "-key",
            "@ca.key",
            "-out",
            "@ca.pem",
            "-days",
            "1",
            "-subj",
            "/CN=Unleash F04a Test CA",
            "-config",
            "@fixture.cnf",
            "-extensions",
            "ca",
        ],
        vec![
            "x509", "-in", "@ca.pem", "-outform", "DER", "-out", "@ca.der",
        ],
        vec![
            "ecparam",
            "-name",
            "prime256v1",
            "-genkey",
            "-noout",
            "-out",
            "@server.key",
        ],
        vec![
            "req",
            "-new",
            "-key",
            "@server.key",
            "-out",
            "@server.csr",
            "-subj",
            "/CN=localhost",
        ],
        vec![
            "x509",
            "-req",
            "-in",
            "@server.csr",
            "-CA",
            "@ca.pem",
            "-CAkey",
            "@ca.key",
            "-CAcreateserial",
            "-out",
            "@server.pem",
            "-days",
            "1",
            "-sha256",
            "-extfile",
            "@fixture.cnf",
            "-extensions",
            "server",
        ],
        vec![
            "x509",
            "-in",
            "@server.pem",
            "-outform",
            "DER",
            "-out",
            "@cert.der",
        ],
        vec![
            "pkcs8",
            "-topk8",
            "-nocrypt",
            "-in",
            "@server.key",
            "-outform",
            "DER",
            "-out",
            "@key.der",
        ],
    ] {
        run_openssl(root, &args)?;
    }
    let server = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(std::fs::read(root.join("cert.der"))?)],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(std::fs::read(
                root.join("key.der"),
            )?)),
        )?;
    let ca_der = std::fs::read(root.join("ca.der"))?;
    let ca_pem_path = root.join("ca.pem");
    Ok(LocalTlsPki {
        _dir: dir,
        ca_pem_path,
        ca_der,
        server: Arc::new(server),
    })
}

async fn read_http_head<S: AsyncRead + Unpin>(stream: &mut S) -> Option<String> {
    let mut bytes = Vec::new();
    let mut buf = [0_u8; 4096];
    while bytes.len() < 65_536 {
        let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf))
            .await
            .ok()?
            .ok()?;
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&buf[..n]);
        if bytes.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn http_ok_json(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    )
}

async fn spawn_http_mock(
    body: String,
) -> TestResult<(u16, Arc<Mutex<Vec<String>>>, JoinHandle<()>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen);
    let response = http_ok_json(&body);
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut tcp, _)) = listener.accept().await else {
                break;
            };
            if let Some(req) = read_http_head(&mut tcp).await {
                seen_clone.lock().unwrap().push(req);
                let _ = tcp.write_all(response.as_bytes()).await;
                let _ = tcp.shutdown().await;
            }
        }
    });
    Ok((port, seen, task))
}

async fn spawn_https_mock(
    server_cfg: Arc<ServerConfig>,
    body: String,
) -> TestResult<(u16, Arc<Mutex<Vec<String>>>, JoinHandle<()>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen);
    let response = http_ok_json(&body);
    let acceptor = TlsAcceptor::from(server_cfg);
    let task = tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                break;
            };
            let acceptor = acceptor.clone();
            let seen_clone = Arc::clone(&seen_clone);
            let response = response.clone();
            tokio::spawn(async move {
                let Ok(Ok(mut tls)) =
                    tokio::time::timeout(Duration::from_secs(5), acceptor.accept(tcp)).await
                else {
                    return;
                };
                if let Some(req) = read_http_head(&mut tls).await {
                    seen_clone.lock().unwrap().push(req);
                    let _ = tls.write_all(response.as_bytes()).await;
                    let _ = tls.shutdown().await;
                }
            });
        }
    });
    Ok((port, seen, task))
}

fn seed_secrets(data_root: &Path, entries: &[(u128, &str, SecretRef, Uuid)]) -> TestResult {
    let store = UnleashStore::open(StoreConfig::new(data_root))?;
    let actor = ActorId::new(format!("user:uid:{}", unleash_platform::effective_uid()))?;
    for (cmd_num, ref_id, secret_ref, profile_id) in entries {
        store.commit_command(CommitCommandRequest {
            actor_id: actor.clone(),
            envelope: CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(*cmd_num),
                command_id: CommandId::from_u128(*cmd_num),
                authority_generation: store.active_authority_generation()?,
                actor_ref: Some(actor.to_string()),
                project_id: None,
                aggregate_id: Uuid::from_u128(*cmd_num),
                expected_revision: Revision::INITIAL,
                command_type: "SetSecretReference".to_owned(),
                payload: serde_json::Map::new(),
            },
            target_aggregate: AggregateKind::SecretReference,
            operation_id: None,
            receipt_state: ReceiptState::Completed,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::SetSecretReference {
                input: SecretReferenceInput {
                    secret_ref_id: (*ref_id).to_owned(),
                    secret_ref: secret_ref.clone(),
                    namespace: "provider".to_owned(),
                    purpose: "api_key".to_owned(),
                    secret_kind: "bearer_token".to_owned(),
                    target_kind: "provider_profile".to_owned(),
                    target_id: profile_id.to_string(),
                    scope_kind: "user".to_owned(),
                    scope_id: "default".to_owned(),
                    backend_kind: "os_keychain".to_owned(),
                },
                caller: CallerAuthority {
                    actor_id: actor.clone(),
                    role: CallerRole::HumanOperator,
                },
            },
            events: vec![],
            capacity_reservations: vec![],
            budget_reservations: vec![],
        })?;
    }
    store.shutdown()?;
    Ok(())
}

fn cmd_env(
    client: &UnleashClient,
    seq: u128,
    aggregate_id: Uuid,
    expected_revision: Revision,
    command_type: &str,
    payload: Value,
) -> CommandEnvelope {
    let Value::Object(payload) = payload else {
        panic!("payload objet attendu");
    };
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(seq),
        command_id: CommandId::from_u128(seq),
        authority_generation: client.hello().authority_generation,
        actor_ref: None,
        project_id: None,
        aggregate_id,
        expected_revision,
        command_type: command_type.to_owned(),
        payload,
    }
}

fn query_env(seq: u128, query_type: &str, payload: Value) -> QueryEnvelope {
    let Value::Object(payload) = payload else {
        panic!("payload objet attendu");
    };
    QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(seq),
        project_id: None,
        query_type: query_type.to_owned(),
        payload,
    }
}

async fn wait_probe_ended(
    data_root: &Path,
    probe_id: Uuid,
) -> TestResult<(String, Option<String>)> {
    let db = Connection::open_with_flags(
        data_root.join("unleash-authority.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let start = Instant::now();
    loop {
        let row: (String, Option<String>) = db.query_row(
            "SELECT p.state,
                    (SELECT a.state FROM provider_probe_transport_contexts c
                     JOIN actions a ON a.action_id = c.action_id
                     WHERE c.probe_id = p.probe_id)
             FROM provider_probes p WHERE p.probe_id = ?1",
            [probe_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if matches!(row.0.as_str(), "ended" | "failed" | "cancelled") {
            return Ok(row);
        }
        if start.elapsed() > Duration::from_secs(10) {
            return Err(format!("timeout waiting for probe {probe_id}: {row:?}").into());
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn t_f_func_04a_daemon_ipc_extended_inventory_ollama_openai_openrouter_private_ca_and_gemini()
-> TestResult {
    let pki_cloud = generate_tls_pki()?;
    let pki_selfhosted = generate_tls_pki()?;
    let pki_wrong = generate_tls_pki()?;

    let (ollama_port, ollama_seen, t_ollama) =
        spawn_http_mock(r#"{"models":[{"name":"smollm2:135m"}]}"#.to_owned()).await?;
    let (local_oai_port, local_oai_seen, t_local_oai) = spawn_http_mock(
        r#"{"data":[{"id":"qwen2.5-coder-local","owned_by":"lmstudio"}]}"#.to_owned(),
    )
    .await?;
    let (openrouter_port, openrouter_seen, t_openrouter) = spawn_https_mock(
        Arc::clone(&pki_cloud.server),
        r#"{"data":[{"id":"anthropic/claude-sonnet-4","owned_by":"openrouter"}]}"#.to_owned(),
    )
    .await?;
    let (vllm_port, vllm_seen, t_vllm) = spawn_https_mock(
        Arc::clone(&pki_selfhosted.server),
        r#"{"data":[{"id":"mistral-small-corp","owned_by":"vllm"}]}"#.to_owned(),
    )
    .await?;
    let (gemini_port, gemini_seen, t_gemini) = spawn_https_mock(
        Arc::clone(&pki_cloud.server),
        r#"{"models":[{"name":"models/gemini-2.5-flash","displayName":"Gemini 2.5 Flash","supportedGenerationMethods":["generateContent","streamGenerateContent"]}]}"#.to_owned(),
    )
    .await?;

    let p_ollama = Uuid::from_u128(0xf04a_0001);
    let p_local_oai = Uuid::from_u128(0xf04a_0002);
    let p_openrouter = Uuid::from_u128(0xf04a_0003);
    let p_vllm_custom = Uuid::from_u128(0xf04a_0004);
    let p_vllm_none = Uuid::from_u128(0xf04a_0005);
    let p_vllm_bad_ca = Uuid::from_u128(0xf04a_0006);
    let p_gemini = Uuid::from_u128(0xf04a_0007);

    let sref_or = SecretRef::new("secret:f04a:openrouter")?;
    let sref_vllm = SecretRef::new("secret:f04a:vllm")?;
    let sref_gemini = SecretRef::new("secret:f04a:gemini")?;

    let data = local_test_dir("f04a-ipc-data")?;
    let rdv = local_test_dir("f04a-ipc-rdv")?;
    std::fs::set_permissions(rdv.path(), std::fs::Permissions::from_mode(0o700))?;

    let keyring = Arc::new(unleash_platform::keyring::LocalSecureKeyring::new());
    keyring.store(&sref_or, SecretString::from("sk-or-test-key".to_owned()))?;
    keyring.store(
        &sref_vllm,
        SecretString::from("corp-vllm-secret".to_owned()),
    )?;
    keyring.store(
        &sref_gemini,
        SecretString::from("AIzaTestGeminiHeaderKey".to_owned()),
    )?;

    let root = data.path().to_path_buf();
    let seed_entries = vec![
        (1, "sref-or", sref_or.clone(), p_openrouter),
        (2, "sref-vllm", sref_vllm.clone(), p_vllm_custom),
        (3, "sref-gemini", sref_gemini.clone(), p_gemini),
    ];
    tokio::task::spawn_blocking(move || seed_secrets(&root, &seed_entries)).await??;

    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(DaemonConfig {
        data_root: Some(data.path().to_path_buf()),
        rendezvous_dir: Some(rdv.path().to_path_buf()),
        provider_fixture_tls_roots: vec![pki_cloud.ca_der.clone()],
        provider_keyring: keyring,
        ..DaemonConfig::default()
    })
    .await?
    else {
        panic!("daemon expected");
    };

    let mut client = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "f04a-ipc-test",
    ))
    .await?;
    let _ = client.hello();

    let default_limits = json!({
        "max_inflight": 2,
        "connect_timeout_ms": 2000,
        "queue_timeout_ms": 1000,
        "load_timeout_ms": 180_000,
        "first_token_timeout_ms": 60_000,
        "generation_timeout_ms": 60_000
    });
    let cloud_pricing = json!({
        "kind": "user_declared",
        "stale_policy": "warn",
        "entry": {
            "currency": "USD",
            "input_micros_per_million": 100_000,
            "cached_input_micros_per_million": null,
            "cache_write_micros_per_million": null,
            "output_micros_per_million": 200_000,
            "observed_at_ms": 1_700_000_000_000_u64,
            "valid_until_ms": 2_000_000_000_000_u64,
            "source_url": null
        }
    });

    let profiles = vec![
        (
            10_u128,
            p_ollama,
            "local_only",
            json!({
                "provider_kind": "ollama",
                "dialect": {"kind": "ollama_chat", "version": 1},
                "endpoint": format!("http://127.0.0.1:{ollama_port}/"),
                "model": "smollm2:135m",
                "locality": "local_only",
                "server_management": "user_managed",
                "auth": {"kind": "none"},
                "limits": default_limits,
                "declared_capabilities": ["text"],
                "pricing": {"kind": "none_local"}
            }),
        ),
        (
            11,
            p_local_oai,
            "local_only",
            json!({
                "provider_kind": "lmstudio",
                "dialect": {"kind": "openai_chat_completions", "version": 1},
                "endpoint": format!("http://127.0.0.1:{local_oai_port}/v1"),
                "model": "qwen2.5-coder-local",
                "locality": "local_only",
                "server_management": "user_managed",
                "auth": {"kind": "none"},
                "limits": default_limits,
                "declared_capabilities": ["text"],
                "pricing": {"kind": "none_local"}
            }),
        ),
        (
            12,
            p_openrouter,
            "approved_remote",
            json!({
                "provider_kind": "openrouter",
                "dialect": {"kind": "openai_chat_completions", "version": 1},
                "endpoint": format!("https://localhost:{openrouter_port}/api/v1"),
                "model": "anthropic/claude-sonnet-4",
                "locality": "approved_remote",
                "server_management": "user_managed",
                "auth": {"kind": "secret_ref", "secret_ref": sref_or.as_opaque_str()},
                "limits": default_limits,
                "declared_capabilities": ["text"],
                "pricing": cloud_pricing,
                "extra_headers": {"HTTP-Referer": "https://unleash.local", "X-Title": "OVPT Unleash"}
            }),
        ),
        (
            13,
            p_vllm_custom,
            "approved_remote",
            json!({
                "provider_kind": "vllm",
                "dialect": {"kind": "openai_chat_completions", "version": 1},
                "endpoint": format!("https://localhost:{vllm_port}/openai/v1"),
                "model": "mistral-small-corp",
                "locality": "approved_remote",
                "server_management": "user_managed",
                "auth": {"kind": "custom_header", "header_name": "x-corp-key", "secret_ref": sref_vllm.as_opaque_str()},
                "limits": default_limits,
                "declared_capabilities": ["text"],
                "pricing": {"kind": "none_local"},
                "placement_class": "self_hosted_private",
                "tls": {"ca_cert_file": pki_selfhosted.ca_pem_path.display().to_string()}
            }),
        ),
        (
            14,
            p_vllm_none,
            "approved_remote",
            json!({
                "provider_kind": "vllm",
                "dialect": {"kind": "openai_chat_completions", "version": 1},
                "endpoint": format!("https://localhost:{vllm_port}/openai/v1"),
                "model": "mistral-small-corp",
                "locality": "approved_remote",
                "server_management": "user_managed",
                "auth": {"kind": "none"},
                "limits": default_limits,
                "declared_capabilities": ["text"],
                "pricing": {"kind": "none_local"},
                "placement_class": "self_hosted_private",
                "tls": {"ca_cert_file": pki_selfhosted.ca_pem_path.display().to_string()}
            }),
        ),
        (
            15,
            p_vllm_bad_ca,
            "approved_remote",
            json!({
                "provider_kind": "vllm",
                "dialect": {"kind": "openai_chat_completions", "version": 1},
                "endpoint": format!("https://localhost:{vllm_port}/openai/v1"),
                "model": "mistral-small-corp",
                "locality": "approved_remote",
                "server_management": "user_managed",
                "auth": {"kind": "none"},
                "limits": default_limits,
                "declared_capabilities": ["text"],
                "pricing": {"kind": "none_local"},
                "placement_class": "self_hosted_private",
                "tls": {"ca_cert_file": pki_wrong.ca_pem_path.display().to_string()}
            }),
        ),
        (
            16,
            p_gemini,
            "approved_remote",
            json!({
                "provider_kind": "google_gemini",
                "dialect": {"kind": "google_gemini_native", "version": 1},
                "endpoint": format!("https://localhost:{gemini_port}/v1beta"),
                "model": "gemini-2.5-flash",
                "locality": "approved_remote",
                "server_management": "user_managed",
                "auth": {"kind": "secret_ref", "secret_ref": sref_gemini.as_opaque_str()},
                "limits": default_limits,
                "declared_capabilities": ["text"],
                "pricing": cloud_pricing
            }),
        ),
    ];

    for (seq, pid, _, payload) in &profiles {
        client
            .send_command(&cmd_env(
                &client,
                *seq,
                *pid,
                Revision::INITIAL,
                "SetProviderProfile",
                payload.clone(),
            ))
            .await?;
    }

    // Negative check: cloud profile without auth MUST be refused at SetProviderProfile.
    let bad_cloud = client
        .send_command(&cmd_env(
            &client,
            19,
            Uuid::from_u128(0xf04a_00ff),
            Revision::INITIAL,
            "SetProviderProfile",
            json!({
                "provider_kind": "openrouter",
                "dialect": {"kind": "openai_chat_completions", "version": 1},
                "endpoint": "https://openrouter.ai/api/v1",
                "model": "anthropic/claude-sonnet-4",
                "locality": "approved_remote",
                "server_management": "user_managed",
                "auth": {"kind": "none"},
                "limits": default_limits,
                "declared_capabilities": ["text"],
                "pricing": cloud_pricing
            }),
        ))
        .await;
    assert!(
        bad_cloud.is_err(),
        "cloud profile sans auth doit être refusé"
    );

    let db = Connection::open_with_flags(
        data.path().join("unleash-authority.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let principal: String = db.query_row(
        "SELECT principal_id FROM provider_profiles WHERE profile_id=?1",
        [p_ollama.to_string()],
        |r| r.get(0),
    )?;
    drop(db);

    let expires =
        u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())? + 60_000;
    let probe_limits = json!({
        "timeout_ms": 5000,
        "max_calls": 0,
        "max_output_tokens": 0,
        "max_cost_usd_micros": 0
    });
    let auth_gen = client.hello().authority_generation.as_uuid();

    let mut policy_rev = Revision::INITIAL;
    let mut seq = 100_u128;
    for (_, pid, locality, _) in &profiles {
        seq += 1;
        let grant = client
            .send_command(&cmd_env(
                &client,
                seq,
                auth_gen,
                policy_rev,
                "SetPolicy",
                json!({
                    "scope_kind": "global",
                    "scope_id": "global",
                    "isolation_mode": "standard",
                    "policy_version": format!("f04a-v{seq}"),
                    "reason": "extended inventory mandate",
                    "provider_probe_mandate": {
                        "kind": "issue",
                        "principal_id": principal,
                        "profile_id": pid,
                        "profile_version": 1,
                        "phase": "inventory",
                        "locality": locality,
                        "capability_set": [],
                        "limits": probe_limits,
                        "expires_at_ms": expires
                    }
                }),
            ))
            .await?;
        policy_rev = grant.new_revision;

        // Negative sovereignty check: trying local_only TestProviderProfile on approved_remote profile MUST fail!
        if *locality == "approved_remote" && *pid == p_openrouter {
            seq += 1;
            let refused = client
                .send_command(&cmd_env(
                    &client,
                    seq,
                    Uuid::from_u128(0xf04a_9900 + seq),
                    Revision::INITIAL,
                    "TestProviderProfile",
                    json!({
                        "profile_id": pid,
                        "profile_version": 1,
                        "phase": "inventory",
                        "locality": "local_only",
                        "capability_set": [],
                        "limits": probe_limits,
                        "mandate_ref": grant.receipt_id.to_string()
                    }),
                ))
                .await;
            assert!(
                refused.is_err(),
                "local_only doit refuser le profil cloud openrouter"
            );
        }

        seq += 1;
        let probe_id = Uuid::from_u128(0xf04a_5000 + seq);
        let receipt = client
            .send_command(&cmd_env(
                &client,
                seq,
                probe_id,
                Revision::INITIAL,
                "TestProviderProfile",
                json!({
                    "profile_id": pid,
                    "profile_version": 1,
                    "phase": "inventory",
                    "locality": locality,
                    "capability_set": [],
                    "limits": probe_limits,
                    "mandate_ref": grant.receipt_id.to_string()
                }),
            ))
            .await?;
        assert_eq!(receipt.state, ReceiptState::Accepted);

        let (probe_state, action_state) = wait_probe_ended(data.path(), probe_id).await?;
        if *pid == p_vllm_bad_ca {
            assert_eq!(probe_state, "ended");
            assert_eq!(
                action_state.as_deref(),
                Some("observed_failure"),
                "mauvaise CA PEM privée doit échouer en fail-closed"
            );
            continue;
        }
        assert_eq!(
            probe_state, "ended",
            "profile {pid} failed: {action_state:?}"
        );
        assert_eq!(action_state.as_deref(), Some("observed_success"));

        seq += 1;
        let view = client
            .query(&query_env(
                seq,
                "GetProviderProfile",
                json!({"profile_id": pid, "profile_version": 1}),
            ))
            .await?
            .result;
        let models = view
            .pointer("/observations/0/inventory/models")
            .and_then(Value::as_array)
            .ok_or("observations/0/inventory/models manquant")?;
        let names: Vec<&str> = models
            .iter()
            .filter_map(|m| m.get("name").and_then(Value::as_str))
            .collect();
        if *pid == p_ollama {
            assert_eq!(names, vec!["smollm2:135m"]);
        } else if *pid == p_local_oai {
            assert_eq!(names, vec!["qwen2.5-coder-local"]);
        } else if *pid == p_openrouter {
            assert_eq!(names, vec!["anthropic/claude-sonnet-4"]);
        } else if *pid == p_vllm_custom || *pid == p_vllm_none {
            assert_eq!(names, vec!["mistral-small-corp"]);
        } else if *pid == p_gemini {
            assert_eq!(names, vec!["gemini-2.5-flash"]);
            assert_eq!(
                models[0].get("model").and_then(Value::as_str),
                Some("models/gemini-2.5-flash")
            );
        }
    }

    // Verify exact wire requests received by each mock server!
    assert!(ollama_seen.lock().unwrap()[0].starts_with("GET /api/tags HTTP/1.1\r\n"));
    assert!(local_oai_seen.lock().unwrap()[0].starts_with("GET /v1/models HTTP/1.1\r\n"));
    {
        let or_req = &openrouter_seen.lock().unwrap()[0];
        assert!(or_req.starts_with("GET /api/v1/models HTTP/1.1\r\n"));
        assert!(
            or_req
                .to_ascii_lowercase()
                .contains("authorization: bearer sk-or-test-key")
        );
        assert!(
            or_req
                .to_ascii_lowercase()
                .contains("http-referer: https://unleash.local")
        );
    }
    {
        let vllm_reqs = vllm_seen.lock().unwrap();
        assert_eq!(
            vllm_reqs.len(),
            2,
            "custom_header + none (bad CA refusée avant HTTP)"
        );
        assert!(vllm_reqs[0].starts_with("GET /openai/v1/models HTTP/1.1\r\n"));
        assert!(
            vllm_reqs[0]
                .to_ascii_lowercase()
                .contains("x-corp-key: corp-vllm-secret")
        );
        assert!(!vllm_reqs[1].to_ascii_lowercase().contains("authorization:"));
    }
    {
        let gem_req = &gemini_seen.lock().unwrap()[0];
        assert!(gem_req.starts_with("GET /v1beta/models HTTP/1.1\r\n"));
        assert!(!gem_req.contains("?key=") && !gem_req.contains("?api_key="));
        assert!(
            gem_req
                .to_ascii_lowercase()
                .contains("x-goog-api-key: aizatestgeminiheaderkey")
        );
    }

    drop(client);
    handle.shutdown_graceful("f04a_test_done").await?;
    t_ollama.abort();
    t_local_oai.abort();
    t_openrouter.abort();
    t_vllm.abort();
    t_gemini.abort();
    Ok(())
}

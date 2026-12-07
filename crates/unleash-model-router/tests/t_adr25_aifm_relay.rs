// SPDX-License-Identifier: Apache-2.0
//! ADR-25 Lot 1 — Contract tests for standalone-safe `aifm_c14_relay` backend.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use std::collections::{BTreeMap, VecDeque};
use std::error::Error;
use std::fs;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio_rustls::rustls::server::WebPkiClientVerifier;
use tokio_rustls::rustls::{RootCertStore, ServerConfig, crypto::aws_lc_rs};
use unleash_domain::{DataLocality, ModelPolicy};
use unleash_model_router::aifm_relay::{
    AifmC14RelayConfig, AifmC14RelayTransport, AifmLlmRelayRequest, AifmLlmRelayResponse,
    AifmRelayError, AifmRelayMessage, AifmRelayTokenProvider, AifmRelayToolCall,
    AifmRelayUsageReceipt, LLM_RELAY_PATH, SCHEMA_LLM_RELAY_REQUEST_V2,
    SCHEMA_LLM_RELAY_RESPONSE_V2,
};
use unleash_testkit::local_test_dir;
use zeroize::Zeroizing;

type TestResult = Result<(), Box<dyn Error>>;

struct MtlsTestMaterial {
    _dir: tempfile::TempDir,
    ca_pem: Vec<u8>,
    client_identity_pem: Zeroizing<Vec<u8>>,
    server_config: Arc<ServerConfig>,
}

fn generate_mtls_test_material() -> Result<MtlsTestMaterial, Box<dyn Error>> {
    let dir = local_test_dir("adr25-aifm-relay-mtls")?;
    let root = dir.path();
    let openssl_bin = if Path::new("/usr/bin/openssl").is_file() {
        "/usr/bin/openssl"
    } else {
        "openssl"
    };
    let run_openssl = |args: &[&str]| -> Result<(), Box<dyn Error>> {
        let out = Command::new(openssl_bin)
            .args(args)
            .current_dir(root)
            .output()?;
        if !out.status.success() {
            return Err(format!(
                "openssl {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            )
            .into());
        }
        Ok(())
    };
    let gen_pkcs8_key = |name: &str| -> Result<(), Box<dyn Error>> {
        let ec_name = format!("{name}.ec");
        run_openssl(&[
            "ecparam",
            "-name",
            "prime256v1",
            "-genkey",
            "-noout",
            "-out",
            &ec_name,
        ])?;
        run_openssl(&["pkcs8", "-topk8", "-nocrypt", "-in", &ec_name, "-out", name])?;
        fs::remove_file(root.join(&ec_name))?;
        fs::set_permissions(root.join(name), fs::Permissions::from_mode(0o600))?;
        Ok(())
    };

    fs::write(
        root.join("ext.cnf"),
        br"[req]
distinguished_name=dn
[dn]
[ca]
basicConstraints=critical,CA:TRUE
keyUsage=critical,keyCertSign,cRLSign
[server]
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature
extendedKeyUsage=serverAuth
subjectAltName=DNS:localhost,IP:127.0.0.1
[client]
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature
extendedKeyUsage=clientAuth
",
    )?;

    gen_pkcs8_key("ca.key")?;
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
        "/CN=Unleash-Relay-Test-CA",
        "-config",
        "ext.cnf",
        "-extensions",
        "ca",
    ])?;

    for (name, ext) in [("server", "server"), ("client", "client")] {
        let key = format!("{name}.key");
        let csr = format!("{name}.csr");
        let crt = format!("{name}.crt");
        let der = format!("{name}.der");
        let key_der = format!("{name}-key.der");
        gen_pkcs8_key(&key)?;
        run_openssl(&[
            "req",
            "-new",
            "-key",
            &key,
            "-out",
            &csr,
            "-subj",
            &format!("/CN={name}.local"),
        ])?;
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
        ])?;
        run_openssl(&["x509", "-in", &crt, "-outform", "DER", "-out", &der])?;
        run_openssl(&[
            "pkcs8", "-topk8", "-nocrypt", "-in", &key, "-outform", "DER", "-out", &key_der,
        ])?;
    }
    run_openssl(&["x509", "-in", "ca.crt", "-outform", "DER", "-out", "ca.der"])?;

    let ca_pem = fs::read(root.join("ca.crt"))?;
    let mut client_identity_pem = fs::read(root.join("client.crt"))?;
    client_identity_pem.push(b'\n');
    client_identity_pem.extend_from_slice(&fs::read(root.join("client.key"))?);

    let mut client_roots = RootCertStore::empty();
    client_roots.add(CertificateDer::from(fs::read(root.join("ca.der"))?))?;
    let verifier = WebPkiClientVerifier::builder_with_provider(
        Arc::new(client_roots),
        Arc::new(aws_lc_rs::default_provider()),
    )
    .build()?;

    let server_cert = CertificateDer::from(fs::read(root.join("server.der"))?);
    let server_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(fs::read(
        root.join("server-key.der"),
    )?));
    let server_config =
        ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()?
            .with_client_cert_verifier(verifier)
            .with_single_cert(vec![server_cert], server_key)?;

    Ok(MtlsTestMaterial {
        _dir: dir,
        ca_pem,
        client_identity_pem: Zeroizing::new(client_identity_pem),
        server_config: Arc::new(server_config),
    })
}

#[derive(Debug, Clone)]
struct CapturedRelayHttp {
    method: String,
    path: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
    had_client_cert: bool,
}

#[derive(Debug, Clone)]
enum ScriptedReply {
    Raw(Vec<u8>),
    TruncatedAfterHeaders {
        declared_len: usize,
        partial: Vec<u8>,
    },
    Hang(Duration),
}

struct LoopbackMtlsRelayServer {
    addr: SocketAddr,
    requests_received: Arc<AtomicUsize>,
    captured: Arc<Mutex<Vec<CapturedRelayHttp>>>,
    replies: Arc<Mutex<VecDeque<ScriptedReply>>>,
    shutdown: Arc<Notify>,
}

impl LoopbackMtlsRelayServer {
    async fn start(tls: Arc<ServerConfig>) -> Result<Self, Box<dyn Error>> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let requests_received = Arc::new(AtomicUsize::new(0));
        let captured = Arc::new(Mutex::new(Vec::new()));
        let replies = Arc::new(Mutex::new(VecDeque::new()));
        let shutdown = Arc::new(Notify::new());

        let count_c = Arc::clone(&requests_received);
        let cap_c = Arc::clone(&captured);
        let rep_c = Arc::clone(&replies);
        let shut_c = Arc::clone(&shutdown);

        tokio::spawn(async move {
            let acceptor = TlsAcceptor::from(tls);
            loop {
                tokio::select! {
                    () = shut_c.notified() => break,
                    accepted = listener.accept() => {
                        let Ok((tcp, _)) = accepted else {
                            break;
                        };
                        let acceptor = acceptor.clone();
                        let count_req = Arc::clone(&count_c);
                        let cap_req = Arc::clone(&cap_c);
                        let rep_req = Arc::clone(&rep_c);
                        tokio::spawn(async move {
                            let Ok(mut tls_stream) = acceptor.accept(tcp).await else {
                                return;
                            };
                            let had_client_cert = tls_stream
                                .get_ref()
                                .1
                                .peer_certificates()
                                .is_some_and(|certs| !certs.is_empty());

                            let mut raw = Vec::new();
                            let mut buf = [0_u8; 4096];
                            let mut header_end = None;
                            let mut content_len = 0_usize;

                            loop {
                                match tokio::time::timeout(
                                    Duration::from_secs(2),
                                    tls_stream.read(&mut buf),
                                ).await {
                                    Ok(Ok(0) | Err(_)) | Err(_) => break,
                                    Ok(Ok(n)) => {
                                        raw.extend_from_slice(&buf[..n]);
                                        if header_end.is_none()
                                            && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                                        {
                                            header_end = Some(pos + 4);
                                            let head = String::from_utf8_lossy(&raw[..pos]);
                                            content_len = head
                                                .lines()
                                                .find_map(|line| {
                                                    let (k, v) = line.split_once(':')?;
                                                    k.eq_ignore_ascii_case("content-length")
                                                        .then(|| v.trim().parse::<usize>().ok())
                                                        .flatten()
                                                })
                                                .unwrap_or(0);
                                        }
                                        if let Some(end) = header_end
                                            && raw.len() >= end + content_len
                                        {
                                            break;
                                        }
                                    }
                                }
                            }

                            count_req.fetch_add(1, Ordering::SeqCst);
                            if let Some(end) = header_end {
                                let head_str = String::from_utf8_lossy(&raw[..end - 4]);
                                let mut lines = head_str.lines();
                                let req_line = lines.next().unwrap_or("");
                                let mut parts = req_line.split_whitespace();
                                let method = parts.next().unwrap_or("").to_owned();
                                let path = parts.next().unwrap_or("").to_owned();
                                let mut headers = BTreeMap::new();
                                for line in lines {
                                    if let Some((k, v)) = line.split_once(':') {
                                        headers.insert(
                                            k.trim().to_ascii_lowercase(),
                                            v.trim().to_owned(),
                                        );
                                    }
                                }
                                let body_end = (end + content_len).min(raw.len());
                                let body = raw[end..body_end].to_vec();
                                cap_req.lock().unwrap().push(CapturedRelayHttp {
                                    method,
                                    path,
                                    headers,
                                    body,
                                    had_client_cert,
                                });
                            }

                            let reply = rep_req
                                .lock()
                                .unwrap()
                                .pop_front()
                                .unwrap_or_else(|| {
                                    ScriptedReply::Raw(http_json("500 Internal Server Error", "", r#"{"error":"empty"}"#))
                                });

                            match reply {
                                ScriptedReply::Raw(bytes) => {
                                    let _ = tls_stream.write_all(&bytes).await;
                                    let _ = tls_stream.shutdown().await;
                                }
                                ScriptedReply::TruncatedAfterHeaders { declared_len, partial } => {
                                    let head = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {declared_len}\r\nConnection: close\r\n\r\n"
                                    );
                                    let _ = tls_stream.write_all(head.as_bytes()).await;
                                    let _ = tls_stream.write_all(&partial).await;
                                    let _ = tls_stream.flush().await;
                                    drop(tls_stream);
                                }
                                ScriptedReply::Hang(dur) => {
                                    tokio::time::sleep(dur).await;
                                }
                            }
                        });
                    }
                }
            }
        });

        Ok(Self {
            addr,
            requests_received,
            captured,
            replies,
            shutdown,
        })
    }

    fn base_url(&self) -> String {
        format!("https://127.0.0.1:{}", self.addr.port())
    }

    fn push_reply(&self, reply: ScriptedReply) {
        self.replies.lock().unwrap().push_back(reply);
    }

    fn push_json(&self, body: &str) {
        self.push_reply(ScriptedReply::Raw(http_json("200 OK", "", body)));
    }

    fn count(&self) -> usize {
        self.requests_received.load(Ordering::SeqCst)
    }

    fn captured(&self) -> Vec<CapturedRelayHttp> {
        self.captured.lock().unwrap().clone()
    }
}

impl Drop for LoopbackMtlsRelayServer {
    fn drop(&mut self) {
        self.shutdown.notify_waiters();
    }
}

fn http_json(status: &str, extra_headers: &str, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{extra_headers}\r\n{body}",
        body.len()
    )
    .into_bytes()
}

struct RotatingTokenProvider {
    tokens: Mutex<VecDeque<String>>,
    calls: AtomicUsize,
}

impl RotatingTokenProvider {
    fn new(tokens: impl IntoIterator<Item = &'static str>) -> Self {
        Self {
            tokens: Mutex::new(tokens.into_iter().map(str::to_owned).collect()),
            calls: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl AifmRelayTokenProvider for RotatingTokenProvider {
    fn read_bearer_token(&self) -> Result<Zeroizing<String>, AifmRelayError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut q = self.tokens.lock().unwrap();
        let next = q
            .pop_front()
            .ok_or_else(|| AifmRelayError::TokenUnavailable {
                reason: String::from("no token left in test queue"),
            })?;
        Ok(Zeroizing::new(next))
    }
}

fn sample_request(idempotency_key: &str, allow_external: bool) -> AifmLlmRelayRequest {
    AifmLlmRelayRequest {
        schema_version: String::from(SCHEMA_LLM_RELAY_REQUEST_V2),
        mission_id: String::from("0193a8c0-0001-7000-8000-000000000001"),
        attempt_id: String::from("0193a8c0-0002-7000-8000-000000000002"),
        step_id: String::from("step-summarize-diff"),
        idempotency_key: idempotency_key.to_owned(),
        model_hint: Some(String::from("claude-haiku-5-5")),
        messages: vec![AifmRelayMessage {
            role: String::from("user"),
            content: String::from("SECRET_PROMPT_PAYLOAD_CANARY_98765"),
        }],
        max_output_tokens: 512,
        allow_external,
    }
}

fn sample_response_json(idempotency_key: &str) -> String {
    let resp = AifmLlmRelayResponse {
        schema_version: String::from(SCHEMA_LLM_RELAY_RESPONSE_V2),
        mission_id: String::from("0193a8c0-0001-7000-8000-000000000001"),
        attempt_id: String::from("0193a8c0-0002-7000-8000-000000000002"),
        step_id: String::from("step-summarize-diff"),
        idempotency_key: idempotency_key.to_owned(),
        model_used: String::from("claude-haiku-5-5"),
        assistant_text: String::from("SECRET_ASSISTANT_PAYLOAD_CANARY_54321"),
        tool_calls: vec![AifmRelayToolCall {
            id: String::from("call_1"),
            name: String::from("read_file"),
            arguments: serde_json::json!({"path": "SECRET_ARG_CANARY_111"}),
        }],
        finish_reason: String::from("stop"),
        usage_receipt: AifmRelayUsageReceipt {
            input_tokens: 120,
            output_tokens: 45,
            cache_read_tokens: 30,
            cache_write_tokens: 10,
            duration_ms: 420,
            budget_debited_micro_usd: Some(850),
        },
    };
    serde_json::to_string(&resp).unwrap()
}

#[tokio::test]
async fn t_adr25_lot1_nominal_mtls_relay_token_rotation_and_redacted_debug() -> TestResult {
    let mtls = generate_mtls_test_material()?;
    let server = LoopbackMtlsRelayServer::start(Arc::clone(&mtls.server_config)).await?;

    let token_canary_1 = "canary-pod-token-v1-never-log";
    let token_canary_2 = "canary-pod-token-v2-rotated-never-log";
    let tokens = Arc::new(RotatingTokenProvider::new([token_canary_1, token_canary_2]));

    let cfg = AifmC14RelayConfig::new(
        server.base_url(),
        mtls.ca_pem.clone(),
        mtls.client_identity_pem.clone(),
    )
    .with_connect_timeout(Duration::from_secs(2))
    .with_request_timeout(Duration::from_secs(2));

    let cfg_dbg = format!("{cfg:?}");
    let cfg_disp = format!("{cfg}");
    assert!(!cfg_dbg.contains("BEGIN PRIVATE KEY"));
    assert!(!cfg_disp.contains("BEGIN PRIVATE KEY"));

    let transport =
        AifmC14RelayTransport::new(cfg, Arc::clone(&tokens) as Arc<dyn AifmRelayTokenProvider>)?;
    let transport_dbg = format!("{transport:?}");
    assert!(!transport_dbg.contains(token_canary_1));
    assert!(!transport_dbg.contains(token_canary_2));

    // Request 1: token v1
    let req1 = sample_request("idem-1", true);
    let req1_dbg = format!("{req1:?}");
    assert!(!req1_dbg.contains("SECRET_PROMPT_PAYLOAD_CANARY_98765"));

    server.push_json(&sample_response_json("idem-1"));
    let resp1 = transport
        .relay(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            &req1,
        )
        .await?;
    let resp1_dbg = format!("{resp1:?}");
    assert!(!resp1_dbg.contains("SECRET_ASSISTANT_PAYLOAD_CANARY_54321"));
    assert!(!resp1_dbg.contains("SECRET_ARG_CANARY_111"));

    assert_eq!(resp1.model_used, "claude-haiku-5-5");
    assert_eq!(resp1.usage_receipt.input_tokens, 120);
    assert_eq!(resp1.usage_receipt.output_tokens, 45);
    assert_eq!(resp1.usage_receipt.cache_read_tokens, 30);
    assert_eq!(resp1.usage_receipt.cache_write_tokens, 10);
    assert_eq!(resp1.usage_receipt.duration_ms, 420);
    assert_eq!(resp1.usage_receipt.budget_debited_micro_usd, Some(850));

    // Request 2: dynamic token reread gets rotated token v2!
    let req2 = sample_request("idem-2", true);
    server.push_json(&sample_response_json("idem-2"));
    let resp2 = transport
        .relay(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            &req2,
        )
        .await?;
    assert_eq!(resp2.idempotency_key, "idem-2");
    assert_eq!(tokens.calls(), 2);

    let captured = server.captured();
    assert_eq!(captured.len(), 2);
    assert_eq!(captured[0].method, "POST");
    assert_eq!(captured[0].path, LLM_RELAY_PATH);
    assert!(captured[0].had_client_cert);
    assert_eq!(
        captured[0].headers.get("authorization").map(String::as_str),
        Some("Bearer canary-pod-token-v1-never-log")
    );
    assert!(captured[1].had_client_cert);
    assert_eq!(
        captured[1].headers.get("authorization").map(String::as_str),
        Some("Bearer canary-pod-token-v2-rotated-never-log")
    );
    let sent_req1: AifmLlmRelayRequest = serde_json::from_slice(&captured[0].body)?;
    assert_eq!(sent_req1.idempotency_key, "idem-1");
    assert!(sent_req1.allow_external);

    Ok(())
}

#[tokio::test]
async fn t_adr25_lot1_policy_and_locality_block_before_network_io() -> TestResult {
    let mtls = generate_mtls_test_material()?;
    let server = LoopbackMtlsRelayServer::start(Arc::clone(&mtls.server_config)).await?;
    let tokens = Arc::new(RotatingTokenProvider::new(["unused-token-canary"]));
    let cfg = AifmC14RelayConfig::new(
        server.base_url(),
        mtls.ca_pem.clone(),
        mtls.client_identity_pem.clone(),
    );
    let transport =
        AifmC14RelayTransport::new(cfg, Arc::clone(&tokens) as Arc<dyn AifmRelayTokenProvider>)?;

    // 1. ModelPolicy::Forbidden => 0 HTTP calls, 0 token reads
    let req_ok = sample_request("idem-forbid", true);
    let err_forbidden = transport
        .relay(
            ModelPolicy::Forbidden,
            DataLocality::ApprovedRemote,
            &req_ok,
        )
        .await
        .unwrap_err();
    assert!(matches!(err_forbidden, AifmRelayError::PolicyForbidden));
    assert!(!err_forbidden.is_retryable());
    assert_eq!(server.count(), 0);
    assert_eq!(tokens.calls(), 0);

    // 2. DataLocality::LocalOnly => 0 HTTP calls, 0 token reads
    let err_local_only = transport
        .relay(
            ModelPolicy::AllowedBounded,
            DataLocality::LocalOnly,
            &req_ok,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err_local_only,
        AifmRelayError::LocalOnlyBlocksCloudRelay
    ));
    assert!(!err_local_only.is_retryable());
    assert_eq!(server.count(), 0);
    assert_eq!(tokens.calls(), 0);

    // 3. allow_external == false => 0 HTTP calls, 0 token reads
    let req_no_ext = sample_request("idem-no-ext", false);
    let err_no_ext = transport
        .relay(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            &req_no_ext,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err_no_ext,
        AifmRelayError::LocalOnlyBlocksCloudRelay
    ));
    assert!(!err_no_ext.is_retryable());
    assert_eq!(server.count(), 0);
    assert_eq!(tokens.calls(), 0);

    Ok(())
}

#[tokio::test]
async fn t_adr25_lot1_closed_schema_correlation_mid_drop_and_http_errors() -> TestResult {
    let mtls = generate_mtls_test_material()?;
    let server = LoopbackMtlsRelayServer::start(Arc::clone(&mtls.server_config)).await?;
    let tokens = Arc::new(RotatingTokenProvider::new([
        "tok-1", "tok-2", "tok-3", "tok-4", "tok-5", "tok-6", "tok-7", "tok-8",
    ]));
    let cfg = AifmC14RelayConfig::new(
        server.base_url(),
        mtls.ca_pem.clone(),
        mtls.client_identity_pem.clone(),
    )
    .with_connect_timeout(Duration::from_millis(300))
    .with_request_timeout(Duration::from_millis(300));
    let transport = AifmC14RelayTransport::new(cfg, tokens)?;

    // 1. Unknown field in response rejected (deny_unknown_fields)
    let mut val: serde_json::Value = serde_json::from_str(&sample_response_json("idem-unk"))?;
    val.as_object_mut()
        .unwrap()
        .insert(String::from("unexpected_extra"), serde_json::json!("bad"));
    server.push_json(&val.to_string());
    let err_unk = transport
        .relay(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            &sample_request("idem-unk", true),
        )
        .await
        .unwrap_err();
    assert!(matches!(err_unk, AifmRelayError::MalformedResponse { .. }));

    // 2. Correlation mismatch (idempotency_key altered) -> MalformedResponse
    server.push_json(&sample_response_json("idem-wrong-key"));
    let err_corr = transport
        .relay(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            &sample_request("idem-expected-key", true),
        )
        .await
        .unwrap_err();
    assert!(matches!(err_corr, AifmRelayError::MalformedResponse { .. }));

    // 3. Mid-response drop -> OutcomeUnknown (no retry!)
    server.push_reply(ScriptedReply::TruncatedAfterHeaders {
        declared_len: 500,
        partial: b"{\"schema_version\":\"aifm.worker".to_vec(),
    });
    let count_before_drop = server.count();
    let err_drop = transport
        .relay(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            &sample_request("idem-drop", true),
        )
        .await
        .unwrap_err();
    assert!(matches!(err_drop, AifmRelayError::OutcomeUnknown { .. }));
    assert!(!err_drop.is_retryable());
    assert_eq!(server.count() - count_before_drop, 1);

    // 4. Request timeout after send -> OutcomeUnknown (no retry!)
    server.push_reply(ScriptedReply::Hang(Duration::from_secs(2)));
    let count_before_to = server.count();
    let err_to = transport
        .relay(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            &sample_request("idem-timeout", true),
        )
        .await
        .unwrap_err();
    assert!(matches!(err_to, AifmRelayError::OutcomeUnknown { .. }));
    assert!(!err_to.is_retryable());
    assert_eq!(server.count() - count_before_to, 1);

    // 5. HTTP 401 -> Unauthorized
    server.push_reply(ScriptedReply::Raw(http_json(
        "401 Unauthorized",
        "",
        r#"{"schema_version":"aifm.worker-mission-error.v1","code":"UNAUTHORIZED","retryable":false}"#,
    )));
    let err_401 = transport
        .relay(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            &sample_request("idem-401", true),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err_401,
        AifmRelayError::Unauthorized { status: 401, .. }
    ));
    assert!(!err_401.is_retryable());

    // 6. HTTP 403 MISSION_REVOKED -> MissionRevoked
    server.push_reply(ScriptedReply::Raw(http_json(
        "403 Forbidden",
        "",
        r#"{"schema_version":"aifm.worker-mission-error.v1","code":"MISSION_REVOKED","retryable":false}"#,
    )));
    let err_rev = transport
        .relay(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            &sample_request("idem-rev", true),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err_rev,
        AifmRelayError::MissionRevoked { status: 403, ref code } if code == "MISSION_REVOKED"
    ));
    assert!(!err_rev.is_retryable());

    // 7. HTTP 402 -> BudgetExceeded
    server.push_reply(ScriptedReply::Raw(http_json(
        "402 Payment Required",
        "",
        r#"{"schema_version":"aifm.worker-mission-error.v1","code":"BUDGET_EXHAUSTED","retryable":false}"#,
    )));
    let err_402 = transport
        .relay(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            &sample_request("idem-402", true),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err_402,
        AifmRelayError::BudgetExceeded { status: 402, .. }
    ));
    assert!(!err_402.is_retryable());

    // 8. HTTP 429 with Retry-After -> RateLimited (no automatic retry!)
    let count_before_429 = server.count();
    server.push_reply(ScriptedReply::Raw(http_json(
        "429 Too Many Requests",
        "Retry-After: 17\r\n",
        r#"{"schema_version":"aifm.worker-mission-error.v1","code":"RATE_LIMITED","retryable":false}"#,
    )));
    let err_429 = transport
        .relay(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            &sample_request("idem-429", true),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err_429,
        AifmRelayError::RateLimited {
            retry_after_s: Some(17),
            ..
        }
    ));
    assert!(!err_429.is_retryable());
    assert_eq!(server.count() - count_before_429, 1);

    // Request DTO deny_unknown_fields check
    let bad_req_json = serde_json::json!({
        "schema_version": SCHEMA_LLM_RELAY_REQUEST_V2,
        "mission_id": "m1",
        "attempt_id": "a1",
        "step_id": "s1",
        "idempotency_key": "k1",
        "model_hint": null,
        "messages": [{"role": "user", "content": "hi"}],
        "max_output_tokens": 10,
        "allow_external": true,
        "extra_field": 123
    })
    .to_string();
    assert!(serde_json::from_str::<AifmLlmRelayRequest>(&bad_req_json).is_err());

    Ok(())
}

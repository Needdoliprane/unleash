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
    AifmRelayError, AifmRelayTokenProvider, LLM_RELAY_PATH, LlmRelayAccountingStatus,
    LlmRelayCapability, LlmRelayEgressClass, SCHEMA_LLM_RELAY_REQUEST_V2,
    SCHEMA_LLM_RELAY_RESPONSE_V2, prefixed_sha256_bytes,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;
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
                                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nCache-Control: no-store\r\nX-Correlation-Id: 0193a8c0-0009-7000-8000-000000000009\r\nContent-Length: {declared_len}\r\nConnection: close\r\n\r\n"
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

    fn push_v2_json(&self, correlation_id: &str, body: &str) {
        let receipt_sha = prefixed_sha256_bytes(body.as_bytes());
        let extra = format!(
            "Cache-Control: no-store\r\nX-Correlation-Id: {correlation_id}\r\nX-AIFM-Receipt-SHA256: {receipt_sha}\r\n"
        );
        self.push_reply(ScriptedReply::Raw(http_json("200 OK", &extra, body)));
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

const CORR_1: &str = "0193a8c0-0009-7000-8000-000000000001";
const CORR_2: &str = "0193a8c0-0009-7000-8000-000000000002";
const CORR_DROP: &str = "0193a8c0-0009-7000-8000-000000000009";
const RECEIPT_1: &str = "0193a8c0-0008-7000-8000-000000000001";

fn sample_request(allow_external: bool) -> AifmLlmRelayRequest {
    AifmLlmRelayRequest {
        schema_version: String::from(SCHEMA_LLM_RELAY_REQUEST_V2),
        mission_id: String::from("0193a8c0-0001-7000-8000-000000000001"),
        attempt_id: String::from("0193a8c0-0002-7000-8000-000000000002"),
        step_id: String::from("step-summarize-diff"),
        capability: LlmRelayCapability::Generate,
        prompt: String::from("SECRET_PROMPT_PAYLOAD_CANARY_98765 — Synthétiser le relevé."),
        documents: None,
        max_output_tokens: Some(512),
        provider_id: Some(String::from("c14-haiku")),
        workspace_id: None,
        allow_external,
    }
}

fn sample_response_json(correlation_id: &str) -> String {
    let resp = AifmLlmRelayResponse {
        schema_version: String::from(SCHEMA_LLM_RELAY_RESPONSE_V2),
        correlation_id: correlation_id.to_owned(),
        mission_id: String::from("0193a8c0-0001-7000-8000-000000000001"),
        attempt_id: String::from("0193a8c0-0002-7000-8000-000000000002"),
        step_id: String::from("step-summarize-diff"),
        capability: LlmRelayCapability::Generate,
        provider_id: String::from("c14-haiku"),
        egress_class: LlmRelayEgressClass::ExternalCloud,
        accounting_status: LlmRelayAccountingStatus::Observed,
        input_tokens: Some(120),
        output_tokens: Some(45),
        receipt_id: String::from(RECEIPT_1),
        output_text: Some(String::from("SECRET_ASSISTANT_PAYLOAD_CANARY_54321")),
        embedding: None,
        embedding_space_id: None,
        scores: None,
    };
    serde_json::to_string(&resp).unwrap()
}

fn v2_error_json(code: &str, message: &str, correlation_id: &str, retryable: bool) -> String {
    serde_json::json!({
        "code": code,
        "message": message,
        "correlation_id": correlation_id,
        "retryable": retryable,
    })
    .to_string()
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

    // Request 1: token v1 + mandatory v2 headers + UTF-8 canonical digest
    let req1 = sample_request(true);
    let req1_dbg = format!("{req1:?}");
    assert!(!req1_dbg.contains("SECRET_PROMPT_PAYLOAD_CANARY_98765"));

    let corr1 = Uuid::parse_str(CORR_1)?;
    server.push_v2_json(CORR_1, &sample_response_json(CORR_1));
    let resp1 = transport
        .relay_with_correlation(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            "idem-1",
            corr1,
            &req1,
        )
        .await?;
    let resp1_dbg = format!("{resp1:?}");
    assert!(!resp1_dbg.contains("SECRET_ASSISTANT_PAYLOAD_CANARY_54321"));

    assert_eq!(resp1.provider_id, "c14-haiku");
    assert_eq!(resp1.egress_class, LlmRelayEgressClass::ExternalCloud);
    assert_eq!(resp1.accounting_status, LlmRelayAccountingStatus::Observed);
    assert_eq!(resp1.input_tokens, Some(120));
    assert_eq!(resp1.output_tokens, Some(45));
    assert_eq!(
        resp1.output_text.as_deref(),
        Some("SECRET_ASSISTANT_PAYLOAD_CANARY_54321")
    );

    // Request 2: dynamic token reread gets rotated token v2!
    let corr2 = Uuid::parse_str(CORR_2)?;
    let req2 = sample_request(true);
    server.push_v2_json(CORR_2, &sample_response_json(CORR_2));
    let resp2 = transport
        .relay_with_correlation(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            "idem-2",
            corr2,
            &req2,
        )
        .await?;
    assert_eq!(resp2.correlation_id, CORR_2);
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
    assert_eq!(
        captured[0]
            .headers
            .get("x-correlation-id")
            .map(String::as_str),
        Some(CORR_1)
    );
    assert_eq!(
        captured[0]
            .headers
            .get("idempotency-key")
            .map(String::as_str),
        Some("idem-1")
    );
    assert_eq!(
        captured[0]
            .headers
            .get("x-request-digest")
            .map(String::as_str),
        Some(prefixed_sha256_bytes(&captured[0].body).as_str())
    );
    // Ensure idempotency_key is NOT present in JSON body (HTTP header only per OpenAPI v2)
    let raw_val: serde_json::Value = serde_json::from_slice(&captured[0].body)?;
    assert!(raw_val.get("idempotency_key").is_none());
    assert_eq!(
        raw_val.get("schema_version").and_then(|v| v.as_str()),
        Some(SCHEMA_LLM_RELAY_REQUEST_V2)
    );

    assert!(captured[1].had_client_cert);
    assert_eq!(
        captured[1].headers.get("authorization").map(String::as_str),
        Some("Bearer canary-pod-token-v2-rotated-never-log")
    );
    assert_eq!(
        captured[1]
            .headers
            .get("idempotency-key")
            .map(String::as_str),
        Some("idem-2")
    );
    let sent_req1: AifmLlmRelayRequest = serde_json::from_slice(&captured[0].body)?;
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
    let req_ok = sample_request(true);
    let err_forbidden = transport
        .relay(
            ModelPolicy::Forbidden,
            DataLocality::ApprovedRemote,
            "idem-forbid",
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
            "idem-local",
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
    let req_no_ext = sample_request(false);
    let err_no_ext = transport
        .relay(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            "idem-no-ext",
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
        "tok-1", "tok-2", "tok-3", "tok-4", "tok-5", "tok-6", "tok-7", "tok-8", "tok-9", "tok-10",
        "tok-11", "tok-12", "tok-13", "tok-14", "tok-15", "tok-16",
    ]));
    let cfg = AifmC14RelayConfig::new(
        server.base_url(),
        mtls.ca_pem.clone(),
        mtls.client_identity_pem.clone(),
    )
    .with_connect_timeout(Duration::from_millis(300))
    .with_request_timeout(Duration::from_millis(300));
    let transport = AifmC14RelayTransport::new(cfg, tokens)?;
    let corr1 = Uuid::parse_str(CORR_1)?;
    let corr_drop = Uuid::parse_str(CORR_DROP)?;

    // 1. Unknown field in response rejected (deny_unknown_fields)
    let mut val: serde_json::Value = serde_json::from_str(&sample_response_json(CORR_1))?;
    val.as_object_mut()
        .unwrap()
        .insert(String::from("unexpected_extra"), serde_json::json!("bad"));
    server.push_v2_json(CORR_1, &val.to_string());
    let err_unk = transport
        .relay_with_correlation(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            "idem-unk",
            corr1,
            &sample_request(true),
        )
        .await
        .unwrap_err();
    assert!(matches!(err_unk, AifmRelayError::MalformedResponse { .. }));

    // 2a. HTTP header X-Correlation-Id mismatch -> MalformedResponse
    server.push_v2_json(CORR_2, &sample_response_json(CORR_2));
    let err_hdr_corr = transport
        .relay_with_correlation(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            "idem-expected-key",
            corr1,
            &sample_request(true),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err_hdr_corr,
        AifmRelayError::MalformedResponse { .. }
    ));

    // 2b. Nil body correlation_id -> MalformedResponse
    server.push_v2_json(
        CORR_1,
        &sample_response_json("00000000-0000-0000-0000-000000000000"),
    );
    let err_nil_corr = transport
        .relay_with_correlation(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            "idem-nil-corr",
            corr1,
            &sample_request(true),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err_nil_corr,
        AifmRelayError::MalformedResponse { .. }
    ));

    // 2c. Real C12 cross-process idempotent replay: HTTP header X-Correlation-Id matches sent corr1,
    //     while cached JSON body preserves original non-nil CORR_2 with matching domain fields -> Ok
    server.push_v2_json(CORR_1, &sample_response_json(CORR_2));
    let replayed = transport
        .relay_with_correlation(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            "idem-cross-process-replay",
            corr1,
            &sample_request(true),
        )
        .await?;
    assert_eq!(replayed.correlation_id, CORR_2);
    assert_eq!(replayed.mission_id, "0193a8c0-0001-7000-8000-000000000001");
    assert_eq!(replayed.attempt_id, "0193a8c0-0002-7000-8000-000000000002");

    // 3. Tampered X-AIFM-Receipt-SHA256 header -> MalformedResponse
    let body_ok = sample_response_json(CORR_1);
    server.push_reply(ScriptedReply::Raw(http_json(
        "200 OK",
        &format!(
            "Cache-Control: no-store\r\nX-Correlation-Id: {CORR_1}\r\nX-AIFM-Receipt-SHA256: sha256:{}\r\n",
            "0".repeat(64)
        ),
        &body_ok,
    )));
    let err_sha = transport
        .relay_with_correlation(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            "idem-bad-sha",
            corr1,
            &sample_request(true),
        )
        .await
        .unwrap_err();
    assert!(matches!(err_sha, AifmRelayError::MalformedResponse { .. }));

    // 4. Mid-response drop -> OutcomeUnknown (no retry!)
    server.push_reply(ScriptedReply::TruncatedAfterHeaders {
        declared_len: 500,
        partial: b"{\"schema_version\":\"aifm.worker".to_vec(),
    });
    let count_before_drop = server.count();
    let err_drop = transport
        .relay_with_correlation(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            "idem-drop",
            corr_drop,
            &sample_request(true),
        )
        .await
        .unwrap_err();
    assert!(matches!(err_drop, AifmRelayError::OutcomeUnknown { .. }));
    assert!(!err_drop.is_retryable());
    assert_eq!(server.count() - count_before_drop, 1);

    // 5. Request timeout after send -> OutcomeUnknown (no retry!)
    server.push_reply(ScriptedReply::Hang(Duration::from_secs(2)));
    let count_before_to = server.count();
    let err_to = transport
        .relay_with_correlation(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            "idem-timeout",
            corr1,
            &sample_request(true),
        )
        .await
        .unwrap_err();
    assert!(matches!(err_to, AifmRelayError::OutcomeUnknown { .. }));
    assert!(!err_to.is_retryable());
    assert_eq!(server.count() - count_before_to, 1);

    // 6. HTTP 400 SECRET_MATERIAL_FORBIDDEN -> Rejected (non-retryable)
    server.push_reply(ScriptedReply::Raw(http_json(
        "400 Bad Request",
        &format!("Cache-Control: no-store\r\nX-Correlation-Id: {CORR_1}\r\n"),
        &v2_error_json(
            "SECRET_MATERIAL_FORBIDDEN",
            "secret rejected",
            CORR_1,
            false,
        ),
    )));
    let err_400 = transport
        .relay_with_correlation(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            "idem-400",
            corr1,
            &sample_request(true),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err_400,
        AifmRelayError::Rejected { status: 400, ref code, retryable: false } if code == "SECRET_MATERIAL_FORBIDDEN"
    ));

    // 7. HTTP 401 -> Unauthorized
    server.push_reply(ScriptedReply::Raw(http_json(
        "401 Unauthorized",
        &format!("Cache-Control: no-store\r\nX-Correlation-Id: {CORR_1}\r\n"),
        &v2_error_json("UNAUTHORIZED", "bad token", CORR_1, false),
    )));
    let err_401 = transport
        .relay_with_correlation(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            "idem-401",
            corr1,
            &sample_request(true),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err_401,
        AifmRelayError::Unauthorized { status: 401, .. }
    ));
    assert!(!err_401.is_retryable());

    // 8. HTTP 403 MISSION_REVOKED -> MissionRevoked
    server.push_reply(ScriptedReply::Raw(http_json(
        "403 Forbidden",
        &format!("Cache-Control: no-store\r\nX-Correlation-Id: {CORR_1}\r\n"),
        &v2_error_json("MISSION_REVOKED", "mission revoked", CORR_1, false),
    )));
    let err_rev = transport
        .relay_with_correlation(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            "idem-rev",
            corr1,
            &sample_request(true),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err_rev,
        AifmRelayError::MissionRevoked { status: 403, ref code } if code == "MISSION_REVOKED"
    ));
    assert!(!err_rev.is_retryable());

    // 9. HTTP 402 -> BudgetExceeded
    server.push_reply(ScriptedReply::Raw(http_json(
        "402 Payment Required",
        &format!("Cache-Control: no-store\r\nX-Correlation-Id: {CORR_1}\r\n"),
        &v2_error_json("BUDGET_EXHAUSTED", "budget exhausted", CORR_1, false),
    )));
    let err_402 = transport
        .relay_with_correlation(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            "idem-402",
            corr1,
            &sample_request(true),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err_402,
        AifmRelayError::BudgetExceeded { status: 402, .. }
    ));
    assert!(!err_402.is_retryable());

    // 10. HTTP 409 idempotency_conflict -> Rejected(409, "idempotency_conflict", false)
    server.push_reply(ScriptedReply::Raw(http_json(
        "409 Conflict",
        &format!("Cache-Control: no-store\r\nX-Correlation-Id: {CORR_1}\r\n"),
        &v2_error_json("idempotency_conflict", "digest mismatch", CORR_1, false),
    )));
    let err_409 = transport
        .relay_with_correlation(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            "idem-409",
            corr1,
            &sample_request(true),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err_409,
        AifmRelayError::Rejected { status: 409, ref code, retryable: false } if code == "idempotency_conflict"
    ));

    // 11. HTTP 503 provider_unavailable_no_external_fallback -> Rejected(503, non-retryable)
    server.push_reply(ScriptedReply::Raw(http_json(
        "503 Service Unavailable",
        &format!("Cache-Control: no-store\r\nX-Correlation-Id: {CORR_1}\r\n"),
        &v2_error_json(
            "provider_unavailable_no_external_fallback",
            "no external fallback permitted",
            CORR_1,
            false,
        ),
    )));
    let err_503 = transport
        .relay_with_correlation(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            "idem-503",
            corr1,
            &sample_request(true),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err_503,
        AifmRelayError::Rejected { status: 503, ref code, retryable: false }
            if code == "provider_unavailable_no_external_fallback"
    ));
    assert!(!err_503.is_retryable());

    // 12. HTTP 429 with Retry-After -> RateLimited (no automatic retry!)
    let count_before_429 = server.count();
    server.push_reply(ScriptedReply::Raw(http_json(
        "429 Too Many Requests",
        &format!("Cache-Control: no-store\r\nX-Correlation-Id: {CORR_1}\r\nRetry-After: 17\r\n"),
        &v2_error_json("RATE_LIMITED", "too many requests", CORR_1, false),
    )));
    let err_429 = transport
        .relay_with_correlation(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            "idem-429",
            corr1,
            &sample_request(true),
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
        "mission_id": "0193a8c0-0001-7000-8000-000000000001",
        "attempt_id": "0193a8c0-0002-7000-8000-000000000002",
        "step_id": "s1",
        "capability": "generate",
        "prompt": "hi",
        "max_output_tokens": 10,
        "allow_external": true,
        "extra_field": 123
    })
    .to_string();
    assert!(serde_json::from_str::<AifmLlmRelayRequest>(&bad_req_json).is_err());

    // 13. Real C12 returns HTTP 403 BUDGET_EXCEEDED -> must classify as BudgetExceeded (not Forbidden)
    server.push_reply(ScriptedReply::Raw(http_json(
        "403 Forbidden",
        &format!("Cache-Control: no-store\r\nX-Correlation-Id: {CORR_1}\r\n"),
        &v2_error_json(
            "BUDGET_EXCEEDED",
            "Run token budget exceeded",
            CORR_1,
            false,
        ),
    )));
    let err_403_budget = transport
        .relay_with_correlation(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            "idem-403-budget",
            corr1,
            &sample_request(true),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err_403_budget, AifmRelayError::BudgetExceeded { ref code, .. } if code == "BUDGET_EXCEEDED"),
        "expected BudgetExceeded on 403 BUDGET_EXCEEDED, got: {err_403_budget:?}"
    );

    // 14. Multi-byte UTF-8 ErrorResponse.message (300 'é' = 600 bytes <= 512 Unicode chars) must be accepted
    let utf8_msg = "é".repeat(300);
    server.push_reply(ScriptedReply::Raw(http_json(
        "403 Forbidden",
        &format!("Cache-Control: no-store\r\nX-Correlation-Id: {CORR_1}\r\n"),
        &v2_error_json("MISSION_REVOKED", &utf8_msg, CORR_1, false),
    )));
    let err_utf8 = transport
        .relay_with_correlation(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            "idem-utf8-msg",
            corr1,
            &sample_request(true),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err_utf8, AifmRelayError::MissionRevoked { status: 403, ref code } if code == "MISSION_REVOKED"),
        "expected MissionRevoked with 300-char UTF-8 message, got: {err_utf8:?}"
    );

    Ok(())
}

#[test]
fn t_adr25_canonical_utf8_json_uses_serde_json_ryu_floats_and_unicode() -> TestResult {
    let val = serde_json::json!({
        "small": 1e-5_f64,
        "tiny": 1e-7_f64,
        "large16": 1e16_f64,
        "large20": 1e20_f64,
        "neg_zero": -0.0_f64,
        "emoji": "🚀",
        "accent": "é",
        "del": "\u{007f}"
    });
    let bytes = unleash_model_router::aifm_relay::canonical_utf8_json_bytes_for(&val)?;
    let text = std::str::from_utf8(&bytes)?;
    assert_eq!(
        text,
        "{\"accent\":\"é\",\"del\":\"\u{007f}\",\"emoji\":\"🚀\",\"large16\":1e+16,\"large20\":1e+20,\"neg_zero\":-0.0,\"small\":0.00001,\"tiny\":1e-7}"
    );
    Ok(())
}

#[tokio::test]
async fn t_m55_c14_relay_enforces_workspace_least_privilege_before_network_io() -> TestResult {
    let mat = generate_mtls_test_material()?;
    let server = LoopbackMtlsRelayServer::start(Arc::clone(&mat.server_config)).await?;
    let ws_b = Uuid::from_u128(0xbbbb_bbbb_bbbb_4bbb_8bbb_bbbb_bbbb_bbbb);
    let ws_c = Uuid::from_u128(0xcccc_cccc_cccc_4ccc_8ccc_cccc_cccc_cccc);
    let ws_d = Uuid::from_u128(0xdddd_dddd_dddd_4ddd_8ddd_dddd_dddd_dddd);
    let ws_pub = Uuid::from_u128(0x1111_1111_1111_4111_8111_1111_1111_1111);

    let tokens: Arc<dyn AifmRelayTokenProvider> =
        Arc::new(RotatingTokenProvider::new(["m55-tok-1", "m55-tok-2"]));
    let cfg = AifmC14RelayConfig::new(
        server.base_url(),
        mat.ca_pem.clone(),
        mat.client_identity_pem.clone(),
    )
    .with_locked_workspace_scope(ws_b, true, Some(ws_pub));
    let transport = AifmC14RelayTransport::new(cfg, Arc::clone(&tokens))?;
    let corr1 = Uuid::parse_str(CORR_1)?;

    // 1. Call without override -> auto-attaches X-OVPT-Workspace-Id: B and JSON body workspace_id: B.
    server.push_v2_json(CORR_1, &sample_response_json(CORR_1));
    let resp_b = transport
        .relay_with_correlation(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            "idem-m55-ws-b",
            corr1,
            &sample_request(true),
        )
        .await?;
    assert_eq!(resp_b.correlation_id, CORR_1);
    let captured_b = server.captured();
    assert_eq!(captured_b.len(), 1);
    assert_eq!(
        captured_b[0]
            .headers
            .get("x-ovpt-workspace-id")
            .map(String::as_str),
        Some(ws_b.hyphenated().to_string().as_str())
    );
    let body_b_json: serde_json::Value = serde_json::from_slice(&captured_b[0].body)?;
    assert_eq!(
        body_b_json.get("workspace_id").and_then(|v| v.as_str()),
        Some(ws_b.hyphenated().to_string().as_str())
    );

    // 2. Read targeting public workspace P -> allowed when allow_public_workspace_read == true.
    server.push_v2_json(CORR_1, &sample_response_json(CORR_1));
    let req_pub = sample_request(true).with_workspace_id(ws_pub)?;
    let resp_pub = transport
        .relay_with_correlation(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            "idem-m55-ws-pub",
            corr1,
            &req_pub,
        )
        .await?;
    assert_eq!(resp_pub.correlation_id, CORR_1);
    let captured_pub = server.captured();
    assert_eq!(captured_pub.len(), 2);
    assert_eq!(
        captured_pub[1]
            .headers
            .get("x-ovpt-workspace-id")
            .map(String::as_str),
        Some(ws_pub.hyphenated().to_string().as_str())
    );

    // 3. Prompt/tool override attempting to query workspace D or C -> REJECTED LOCALLY with 0 TCP hits!
    for forbidden_ws in [ws_d, ws_c] {
        let req_override = sample_request(true).with_workspace_id(forbidden_ws)?;
        let err = transport
            .relay_with_correlation(
                ModelPolicy::AllowedBounded,
                DataLocality::ApprovedRemote,
                "idem-m55-override",
                corr1,
                &req_override,
            )
            .await
            .expect_err("cross-workspace override must fail closed before network I/O");
        assert!(
            matches!(err, AifmRelayError::WorkspaceScopeViolation { .. }),
            "expected WorkspaceScopeViolation for {forbidden_ws}, got {err:?}"
        );
    }
    assert_eq!(
        server.captured().len(),
        2,
        "0 TCP requests may leave the worker on cross-workspace override attempts"
    );

    // 4. When allow_public_workspace_read == false, even public workspace P is denied locally (0 hits).
    let strict_cfg =
        AifmC14RelayConfig::new(server.base_url(), mat.ca_pem, mat.client_identity_pem)
            .with_locked_workspace_scope(ws_b, false, Some(ws_pub));
    let strict_transport = AifmC14RelayTransport::new(strict_cfg, tokens)?;
    let err_pub_denied = strict_transport
        .relay_with_correlation(
            ModelPolicy::AllowedBounded,
            DataLocality::ApprovedRemote,
            "idem-m55-pub-denied",
            corr1,
            &req_pub,
        )
        .await
        .expect_err("public read must be denied when allow_public_workspace_read=false");
    assert!(matches!(
        err_pub_denied,
        AifmRelayError::WorkspaceScopeViolation { .. }
    ));
    assert_eq!(server.captured().len(), 2);

    Ok(())
}

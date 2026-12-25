// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration `RED -> GREEN` pour le connecteur natif mandaté `Unleash <-> DAM`
//! (`INT-015`, `INT-T11`, `INT-006`, `INT-007`, `INV-035`, `INV-052`, `OPTIONAL-INTEGRATIONS.md` §10).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use ring::signature::{ED25519, Ed25519KeyPair, UnparsedPublicKey};
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::server::WebPkiClientVerifier;
use tokio_rustls::rustls::version::{TLS12, TLS13};
use tokio_rustls::rustls::{RootCertStore, ServerConfig};
use unleash_connectors::{
    ConnectorError, DamActorContext, DamAuditEventKind, DamAuthzTuple, DamGrantExecuteInput,
    DamGrantExecutionLedger, DamGrantExecutionOutcome, DamGrantOperation, DamGrantProposal,
    DamMandatedGrant, HttpTimeouts, OVPT_DAM_AUDIENCE, OVPT_DAM_CONTRACT,
    OVPT_DAM_FORBIDDEN_AUDIENCE_AIFM, OvptDamConfig, OvptDamConnector, OvptDamEndpointPolicy,
};
use unleash_domain::{ClockPort, TimestampMs};
use uuid::Uuid;

struct AtomicClock(AtomicI64);

impl AtomicClock {
    fn shared(initial_ms: i64) -> Arc<Self> {
        Arc::new(Self(AtomicI64::new(initial_ms)))
    }

    fn advance_ms(&self, delta: i64) {
        self.0.fetch_add(delta, Ordering::SeqCst);
    }
}

impl ClockPort for AtomicClock {
    fn now_ms(&self) -> TimestampMs {
        TimestampMs::new(self.0.load(Ordering::SeqCst))
    }
}

struct TestPki {
    ca_pem: Vec<u8>,
    server_cert_pem: Vec<u8>,
    server_key_pem: Vec<u8>,
    client_cert_pem: Vec<u8>,
    client_key_pem: Vec<u8>,
    client_signing_key_pem: Vec<u8>,
    client_signing_pub_raw: [u8; 32],
    dam_response_keypair: Arc<Ed25519KeyPair>,
    dam_response_pub_pem: Vec<u8>,
}

fn run_openssl(dir: &Path, args: &[&str]) {
    let out = Command::new("openssl")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("openssl binary must exist for mTLS integration test");
    assert!(
        out.status.success(),
        "openssl {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn generate_test_pki() -> TestPki {
    let tmp = tempfile::tempdir().expect("tempdir");
    let d = tmp.path();

    // 1. Self-signed ECDSA P-256 CA
    run_openssl(
        d,
        &[
            "ecparam",
            "-name",
            "prime256v1",
            "-genkey",
            "-noout",
            "-out",
            "ca.key",
        ],
    );
    run_openssl(
        d,
        &[
            "req",
            "-x509",
            "-new",
            "-key",
            "ca.key",
            "-sha256",
            "-days",
            "2",
            "-subj",
            "/CN=test-dam-ca",
            "-addext",
            "basicConstraints=critical,CA:TRUE",
            "-addext",
            "keyUsage=critical,keyCertSign,cRLSign",
            "-out",
            "ca.crt",
        ],
    );

    // 2. Server cert for 127.0.0.1
    std::fs::write(
        d.join("srv.ext"),
        "basicConstraints=CA:FALSE\nkeyUsage=digitalSignature\nextendedKeyUsage=serverAuth\nsubjectAltName=IP:127.0.0.1,DNS:localhost\n",
    )
    .expect("write srv.ext");
    run_openssl(
        d,
        &[
            "ecparam",
            "-name",
            "prime256v1",
            "-genkey",
            "-noout",
            "-out",
            "srv.key",
        ],
    );
    run_openssl(
        d,
        &[
            "req",
            "-new",
            "-key",
            "srv.key",
            "-subj",
            "/CN=127.0.0.1",
            "-out",
            "srv.csr",
        ],
    );
    run_openssl(
        d,
        &[
            "x509",
            "-req",
            "-in",
            "srv.csr",
            "-CA",
            "ca.crt",
            "-CAkey",
            "ca.key",
            "-CAcreateserial",
            "-out",
            "srv.crt",
            "-days",
            "2",
            "-sha256",
            "-extfile",
            "srv.ext",
        ],
    );

    // 3. Client mTLS cert with SPIFFE URI SAN
    std::fs::write(
        d.join("cli.ext"),
        "basicConstraints=CA:FALSE\nkeyUsage=digitalSignature\nextendedKeyUsage=clientAuth\nsubjectAltName=URI:spiffe://dev.k8s.home.arpa/unleash/unleash-dam-connector\n",
    )
    .expect("write cli.ext");
    run_openssl(
        d,
        &[
            "ecparam",
            "-name",
            "prime256v1",
            "-genkey",
            "-noout",
            "-out",
            "cli.key",
        ],
    );
    run_openssl(
        d,
        &[
            "req",
            "-new",
            "-key",
            "cli.key",
            "-subj",
            "/CN=unleash-dam-dev",
            "-out",
            "cli.csr",
        ],
    );
    run_openssl(
        d,
        &[
            "x509",
            "-req",
            "-in",
            "cli.csr",
            "-CA",
            "ca.crt",
            "-CAkey",
            "ca.key",
            "-CAcreateserial",
            "-out",
            "cli.crt",
            "-days",
            "2",
            "-sha256",
            "-extfile",
            "cli.ext",
        ],
    );

    // 4. Client Ed25519 signing key generated with `openssl genpkey` (PKCS#8 v1!)
    run_openssl(
        d,
        &["genpkey", "-algorithm", "ED25519", "-out", "signing.key"],
    );
    run_openssl(
        d,
        &[
            "pkey",
            "-in",
            "signing.key",
            "-pubout",
            "-outform",
            "DER",
            "-out",
            "signing.pub.der",
        ],
    );
    let client_pub_der = std::fs::read(d.join("signing.pub.der")).expect("read signing.pub.der");
    let client_signing_pub_raw: [u8; 32] = client_pub_der[client_pub_der.len() - 32..]
        .try_into()
        .expect("32B Ed25519 pubkey");

    // 5. DAM response signing key generated with `openssl genpkey` + SPKI PEM
    run_openssl(
        d,
        &["genpkey", "-algorithm", "ED25519", "-out", "dam-resp.key"],
    );
    run_openssl(
        d,
        &[
            "pkey",
            "-in",
            "dam-resp.key",
            "-pubout",
            "-out",
            "dam-response.pub",
        ],
    );
    run_openssl(
        d,
        &[
            "pkey",
            "-in",
            "dam-resp.key",
            "-outform",
            "DER",
            "-out",
            "dam-resp.der",
        ],
    );
    let resp_der = std::fs::read(d.join("dam-resp.der")).expect("read dam-resp.der");
    let dam_response_keypair = Arc::new(
        Ed25519KeyPair::from_pkcs8_maybe_unchecked(&resp_der).expect("Ed25519 response keypair"),
    );

    TestPki {
        ca_pem: std::fs::read(d.join("ca.crt")).expect("ca.crt"),
        server_cert_pem: std::fs::read(d.join("srv.crt")).expect("srv.crt"),
        server_key_pem: std::fs::read(d.join("srv.key")).expect("srv.key"),
        client_cert_pem: std::fs::read(d.join("cli.crt")).expect("cli.crt"),
        client_key_pem: std::fs::read(d.join("cli.key")).expect("cli.key"),
        client_signing_key_pem: std::fs::read(d.join("signing.key")).expect("signing.key"),
        client_signing_pub_raw,
        dam_response_keypair,
        dam_response_pub_pem: std::fs::read(d.join("dam-response.pub")).expect("dam-response.pub"),
    }
}

#[derive(Debug, Clone)]
enum ServerBehavior {
    Normal,
    TamperResponseSignature,
    WrongCorrelationId,
    LeakS3CredsOnReadContent,
    DropAfterReceivingOnce { commit_before_drop: bool },
}

struct MockDamState {
    behavior: ServerBehavior,
    revoked_grants: HashSet<Uuid>,
    expired_grants: HashSet<Uuid>,
    seen_nonces: HashSet<String>,
    seen_nonces_ordered: Vec<String>,
    idempotency_cache: HashMap<(Uuid, String), (String, u16, Value)>,
    commit_count: usize,
    total_http_hits: usize,
    drop_remaining: usize,
    require_approval_remaining: usize,
}

impl MockDamState {
    fn new() -> Self {
        Self {
            behavior: ServerBehavior::Normal,
            revoked_grants: HashSet::new(),
            expired_grants: HashSet::new(),
            seen_nonces: HashSet::new(),
            seen_nonces_ordered: Vec::new(),
            idempotency_cache: HashMap::new(),
            commit_count: 0,
            total_http_hits: 0,
            drop_remaining: 0,
            require_approval_remaining: 0,
        }
    }
}

struct ParsedHttpRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

async fn read_http_request<S: tokio::io::AsyncRead + Unpin>(
    stream: &mut S,
) -> Option<ParsedHttpRequest> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end;
    loop {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
    }
    let head = std::str::from_utf8(&buf[..header_end]).ok()?;
    let mut lines = head.split("\r\n");
    let req_line = lines.next()?;
    let mut parts = req_line.split_whitespace();
    let method = parts.next()?.to_owned();
    let path = parts.next()?.to_owned();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    let content_len = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = buf[header_end..].to_vec();
    while body.len() < content_len {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(content_len);
    Some(ParsedHttpRequest {
        method,
        path,
        headers,
        body,
    })
}

fn verify_client_rfc9421(
    req: &ParsedHttpRequest,
    pub_raw: &[u8; 32],
    state: &mut MockDamState,
) -> Result<(), (u16, &'static str)> {
    let contract = req
        .headers
        .get("x-ovpt-contract")
        .ok_or((400, "CONTRACT_UNSUPPORTED"))?;
    if contract != OVPT_DAM_CONTRACT {
        return Err((400, "CONTRACT_UNSUPPORTED"));
    }
    let sig_input = req
        .headers
        .get("signature-input")
        .ok_or((401, "SIGNATURE_INVALID"))?;
    let sig_hdr = req
        .headers
        .get("signature")
        .ok_or((401, "SIGNATURE_INVALID"))?;
    let raw_params = sig_input
        .strip_prefix("sig1=")
        .ok_or((401, "SIGNATURE_INVALID"))?;
    let (list_part, rest) = raw_params
        .strip_prefix('(')
        .and_then(|s| s.split_once(')'))
        .ok_or((401, "SIGNATURE_INVALID"))?;
    let covered: Vec<String> = list_part
        .split_whitespace()
        .map(|tok| tok.trim_matches('"').to_owned())
        .collect();
    if req.headers.contains_key("idempotency-key")
        && !covered.iter().any(|c| c == "idempotency-key")
    {
        return Err((401, "SIGNATURE_INVALID"));
    }
    if !req.body.is_empty() {
        let expected_digest = format!("sha-256=:{}:", STANDARD.encode(Sha256::digest(&req.body)));
        if req.headers.get("content-digest").map(String::as_str) != Some(expected_digest.as_str()) {
            return Err((401, "SIGNATURE_INVALID"));
        }
        if !covered.iter().any(|c| c == "content-digest")
            || !covered.iter().any(|c| c == "content-type")
        {
            return Err((401, "SIGNATURE_INVALID"));
        }
    }
    let mut nonce_val = None;
    for part in rest.trim_start_matches(';').split(';') {
        if let Some((k, v)) = part.split_once('=')
            && k == "nonce"
        {
            nonce_val = Some(v.trim_matches('"').to_owned());
        }
    }
    let nonce = nonce_val.ok_or((401, "SIGNATURE_INVALID"))?;
    if !state.seen_nonces.insert(nonce.clone()) {
        return Err((401, "SIGNATURE_REPLAY"));
    }
    state.seen_nonces_ordered.push(nonce);

    let host = req.headers.get("host").ok_or((400, "INVALID_REQUEST"))?;
    let target_uri = format!("https://{host}{}", req.path);
    let mut base = String::new();
    for comp in &covered {
        let val = match comp.as_str() {
            "@method" => req.method.as_str(),
            "@target-uri" => target_uri.as_str(),
            hdr => req
                .headers
                .get(hdr)
                .map(String::as_str)
                .ok_or((401, "SIGNATURE_INVALID"))?,
        };
        let _ = writeln!(base, "\"{comp}\": {val}");
    }
    let _ = write!(base, "\"@signature-params\": {raw_params}");

    let sig_b64 = sig_hdr
        .strip_prefix("sig1=:")
        .and_then(|s| s.strip_suffix(':'))
        .ok_or((401, "SIGNATURE_INVALID"))?;
    let sig_bytes = STANDARD
        .decode(sig_b64)
        .map_err(|_| (401, "SIGNATURE_INVALID"))?;
    UnparsedPublicKey::new(&ED25519, pub_raw)
        .verify(base.as_bytes(), &sig_bytes)
        .map_err(|_| (401, "SIGNATURE_INVALID"))?;
    Ok(())
}

fn build_signed_http_response(
    status: u16,
    body_json: &Value,
    correlation_id: &str,
    now_unix: i64,
    response_kp: &Ed25519KeyPair,
    tamper_sig: bool,
) -> Vec<u8> {
    let body = serde_json::to_vec(body_json).expect("serialize response");
    let content_digest = format!("sha-256=:{}:", STANDARD.encode(Sha256::digest(&body)));
    let nonce = URL_SAFE_NO_PAD.encode([0x42u8; 32]);
    let created = now_unix;
    let expires = created + 30;
    let sig_params = format!(
        "(\"@status\" \"x-ovpt-contract\" \"x-ovpt-correlation-id\" \"content-digest\");created={created};expires={expires};keyid=\"dam-resp-dev\";alg=\"ed25519\";nonce=\"{nonce}\""
    );
    let base = format!(
        "\"@status\": {status}\n\"x-ovpt-contract\": {OVPT_DAM_CONTRACT}\n\"x-ovpt-correlation-id\": {correlation_id}\n\"content-digest\": {content_digest}\n\"@signature-params\": {sig_params}"
    );
    let mut sig_bytes = response_kp.sign(base.as_bytes()).as_ref().to_vec();
    if tamper_sig {
        sig_bytes[0] ^= 0xff;
    }
    let reason = match status {
        200 => "OK",
        201 => "Created",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        409 => "Conflict",
        _ => "Error",
    };
    let mut out = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         content-type: application/json\r\n\
         content-length: {}\r\n\
         x-ovpt-contract: {OVPT_DAM_CONTRACT}\r\n\
         x-ovpt-correlation-id: {correlation_id}\r\n\
         content-digest: {content_digest}\r\n\
         signature-input: sig1={sig_params}\r\n\
         signature: sig1=:{}: \r\n\
         connection: close\r\n\r\n",
        body.len(),
        STANDARD.encode(&sig_bytes)
    )
    .replace(": \r\n", ":\r\n")
    .into_bytes();
    out.extend_from_slice(&body);
    out
}

async fn start_mock_dam_mtls_server(
    pki: &TestPki,
    state: Arc<Mutex<MockDamState>>,
    clock: Arc<AtomicClock>,
) -> (String, tokio::task::JoinHandle<()>) {
    let provider = Arc::new(tokio_rustls::rustls::crypto::aws_lc_rs::default_provider());
    let server_certs: Vec<CertificateDer<'static>> =
        CertificateDer::pem_slice_iter(&pki.server_cert_pem)
            .collect::<Result<Vec<_>, _>>()
            .expect("server certs");
    let server_key =
        PrivateKeyDer::from_pem_slice(&pki.server_key_pem).expect("server private key");
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(&pki.ca_pem) {
        roots.add(cert.expect("ca cert")).expect("add ca");
    }
    let client_verifier =
        WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone())
            .build()
            .expect("client verifier");
    let mut tls_cfg = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13, &TLS12])
        .expect("tls versions")
        .with_client_cert_verifier(client_verifier)
        .with_single_cert(server_certs, server_key)
        .expect("single cert");
    tls_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    let acceptor = TlsAcceptor::from(Arc::new(tls_cfg));

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let client_pub = pki.client_signing_pub_raw;
    let resp_kp = Arc::clone(&pki.dam_response_keypair);

    let handle = tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let acc = acceptor.clone();
            let st = Arc::clone(&state);
            let kp = Arc::clone(&resp_kp);
            let clk = Arc::clone(&clock);
            tokio::spawn(async move {
                let Ok(mut tls) = acc.accept(tcp).await else {
                    return;
                };
                let Some(req) = read_http_request(&mut tls).await else {
                    return;
                };
                let now_unix = clk.now_ms().as_i64() / 1000;
                let corr_in = req
                    .headers
                    .get("x-ovpt-correlation-id")
                    .cloned()
                    .unwrap_or_else(|| Uuid::new_v4().to_string());

                let (drop_conn, status, payload, corr_out, tamper_sig) = {
                    let mut guard = st.lock().expect("lock state");
                    guard.total_http_hits += 1;

                    if let Err((code, err_code)) =
                        verify_client_rfc9421(&req, &client_pub, &mut guard)
                    {
                        (
                            false,
                            code,
                            json!({"code": err_code, "title": "Signature verification failed", "status": code}),
                            corr_in,
                            false,
                        )
                    } else if req.method == "GET"
                        && req.path == "/service/v1/integrations/capabilities"
                    {
                        let tamper =
                            matches!(guard.behavior, ServerBehavior::TamperResponseSignature);
                        let corr = if matches!(guard.behavior, ServerBehavior::WrongCorrelationId) {
                            Uuid::new_v4().to_string()
                        } else {
                            corr_in
                        };
                        (
                            false,
                            200,
                            json!({
                                "contract": OVPT_DAM_CONTRACT,
                                "peer_id": "unleash-dam-dev",
                                "kind": "unleash",
                                "product_profile": "ovpt-suite",
                                "capabilities": ["grants.execute", "authorization.check", "integrations.capabilities"],
                                "limits": {
                                    "max_authz_tuples": 100,
                                    "max_snapshot_page": 100,
                                    "max_changes_page": 100,
                                    "max_collection_assets": 50
                                }
                            }),
                            corr,
                            tamper,
                        )
                    } else if req.method == "POST" && req.path.ends_with("/authorization/check") {
                        let body_val: Value =
                            serde_json::from_slice(&req.body).unwrap_or(Value::Null);
                        let tuples = body_val["tuples"].as_array().cloned().unwrap_or_default();
                        let decisions: Vec<Value> = tuples
                            .iter()
                            .map(|t| {
                                json!({
                                    "asset_id": t["asset_id"],
                                    "version_id": t.get("version_id").cloned().unwrap_or(Value::Null),
                                    "action": t["action"],
                                    "decision": "allow"
                                })
                            })
                            .collect();
                        (
                            false,
                            200,
                            json!({
                                "workspace_id": req.path.split('/').nth(4).unwrap_or_default(),
                                "policy_revision": 7,
                                "checked_at": "2026-12-24T22:00:00Z",
                                "decisions": decisions
                            }),
                            corr_in,
                            false,
                        )
                    } else if req.method == "POST" && req.path.ends_with("/grants/execute") {
                        let body_val: Value =
                            serde_json::from_slice(&req.body).unwrap_or(Value::Null);
                        let grant_id: Uuid = body_val["grant_id"]
                            .as_str()
                            .and_then(|s| s.parse().ok())
                            .unwrap_or_else(Uuid::nil);
                        let op = body_val["operation"].as_str().unwrap_or("");
                        let idem = req
                            .headers
                            .get("idempotency-key")
                            .cloned()
                            .unwrap_or_default();
                        let req_hash = hex::encode(Sha256::digest(&req.body));

                        // INT-T11: check revoked/expired BEFORE idempotency replay!
                        if guard.revoked_grants.contains(&grant_id) {
                            (
                                false,
                                403,
                                json!({"code": "GRANT_REVOKED", "title": "Grant has been revoked", "status": 403}),
                                corr_in,
                                false,
                            )
                        } else if guard.expired_grants.contains(&grant_id) {
                            (
                                false,
                                403,
                                json!({"code": "GRANT_EXPIRED", "title": "Grant has expired", "status": 403}),
                                corr_in,
                                false,
                            )
                        } else if guard.require_approval_remaining > 0 {
                            guard.require_approval_remaining -= 1;
                            (
                                false,
                                409,
                                json!({
                                    "code": "GUARD_APPROVAL_REQUIRED",
                                    "title": "Action requires explicit AI-Guard approval",
                                    "status": 409,
                                    "correlation_id": corr_in,
                                    "evaluation_id": "eval-aig-183",
                                    "audit_ref": "audit-aig-183",
                                    "constraints": []
                                }),
                                corr_in,
                                false,
                            )
                        } else if let Some((prev_hash, prev_st, prev_body)) = guard
                            .idempotency_cache
                            .get(&(grant_id, idem.clone()))
                            .cloned()
                        {
                            if prev_hash == req_hash {
                                (false, prev_st, prev_body, corr_in, false)
                            } else {
                                (
                                    false,
                                    409,
                                    json!({"code": "IDEMPOTENCY_CONFLICT", "title": "Different body", "status": 409}),
                                    corr_in,
                                    false,
                                )
                            }
                        } else {
                            let resp_status = if op == "propose_metadata" { 201 } else { 200 };
                            let resp_body = match op {
                                "read_metadata" => json!({
                                    "grant_id": grant_id,
                                    "run_id": body_val["run_id"],
                                    "operation": "read_metadata",
                                    "asset": {
                                        "asset_id": body_val["asset_id"],
                                        "version_id": body_val["version_id"],
                                        "name": "contrat-asterive.pdf",
                                        "mime_type": "application/pdf",
                                        "asset_revision": 3,
                                        "version_number": 1,
                                        "size_bytes": "2048",
                                        "sha256": "b".repeat(64)
                                    },
                                    "metadata": [],
                                    "guard_evaluation_id": null,
                                    "guard_audit_ref": null
                                }),
                                "read_content" => {
                                    if matches!(
                                        guard.behavior,
                                        ServerBehavior::LeakS3CredsOnReadContent
                                    ) {
                                        json!({
                                            "grant_id": grant_id,
                                            "run_id": body_val["run_id"],
                                            "operation": "read_content",
                                            "content_manifest": {
                                                "asset_id": body_val["asset_id"],
                                                "version_id": body_val["version_id"],
                                                "name": "secret.pdf",
                                                "mime_type": "application/pdf",
                                                "version_number": 1,
                                                "size_bytes": "128",
                                                "sha256": "c".repeat(64),
                                                "storage_credentials": "granted",
                                                "aws_secret_access_key": "LEAKED"
                                            }
                                        })
                                    } else {
                                        json!({
                                            "grant_id": grant_id,
                                            "run_id": body_val["run_id"],
                                            "operation": "read_content",
                                            "content_manifest": {
                                                "asset_id": body_val["asset_id"],
                                                "version_id": body_val["version_id"],
                                                "name": "contrat-asterive.pdf",
                                                "mime_type": "application/pdf",
                                                "version_number": 1,
                                                "size_bytes": "2048",
                                                "sha256": "b".repeat(64),
                                                "storage_credentials": "forbidden"
                                            },
                                            "guard_evaluation_id": null,
                                            "guard_audit_ref": null
                                        })
                                    }
                                }
                                "propose_metadata" => json!({
                                    "grant_id": grant_id,
                                    "run_id": body_val["run_id"],
                                    "operation": "propose_metadata",
                                    "proposal_id": Uuid::new_v4(),
                                    "state": "pending",
                                    "requires_human_approval": true,
                                    "guard_evaluation_id": "eval-aig-183",
                                    "guard_audit_ref": "audit-aig-183"
                                }),
                                _ => json!({"code": "INVALID_REQUEST", "status": 400}),
                            };
                            if guard.drop_remaining > 0 {
                                guard.drop_remaining -= 1;
                                if let ServerBehavior::DropAfterReceivingOnce { commit_before_drop } =
                                    guard.behavior
                                    && commit_before_drop
                                {
                                    guard.commit_count += 1;
                                    guard.idempotency_cache.insert(
                                        (grant_id, idem),
                                        (req_hash, resp_status, resp_body.clone()),
                                    );
                                }
                                (true, 0, Value::Null, corr_in, false)
                            } else {
                                guard.commit_count += 1;
                                guard.idempotency_cache.insert(
                                    (grant_id, idem),
                                    (req_hash, resp_status, resp_body.clone()),
                                );
                                (false, resp_status, resp_body, corr_in, false)
                            }
                        }
                    } else {
                        (
                            false,
                            404,
                            json!({"code": "RESOURCE_NOT_FOUND", "status": 404}),
                            corr_in,
                            false,
                        )
                    }
                };

                if drop_conn {
                    drop(tls);
                    return;
                }
                let raw = build_signed_http_response(
                    status, &payload, &corr_out, now_unix, &kp, tamper_sig,
                );
                let _ = tls.write_all(&raw).await;
                let _ = tls.shutdown().await;
            });
        }
    });

    (format!("https://127.0.0.1:{}", addr.port()), handle)
}

fn build_config(
    dam_url: &str,
    pki: &TestPki,
    clock: Arc<AtomicClock>,
) -> Result<OvptDamConfig, ConnectorError> {
    OvptDamConfig::new(
        dam_url,
        OVPT_DAM_CONTRACT,
        OVPT_DAM_AUDIENCE,
        vec![OVPT_DAM_FORBIDDEN_AUDIENCE_AIFM.to_owned()],
        "unleash-dam-dev",
        Some("dam-resp-dev".to_owned()),
        Some("unleash-dam-dev".to_owned()),
        Some("spiffe://dev.k8s.home.arpa/unleash/unleash-dam-connector".to_owned()),
        pki.ca_pem.clone(),
        pki.client_cert_pem.clone(),
        pki.client_key_pem.clone(),
        pki.client_signing_key_pem.clone(),
        pki.dam_response_pub_pem.clone(),
        OvptDamEndpointPolicy::LoopbackMtlsHttpsForTest,
        HttpTimeouts::default(),
        clock,
    )
}

fn sample_actor(tenant_id: Uuid) -> DamActorContext {
    DamActorContext::new(
        "https://sso.dev.k8s.home.arpa/realms/unleash",
        "unleash-operator-sub",
        tenant_id,
    )
    .expect("valid actor")
}

#[tokio::test]
async fn t_m183_int015_mtls_rfc9421_capabilities_and_security_guards() {
    let pki = generate_test_pki();
    let clock = AtomicClock::shared(1_798_000_000_000);
    let state = Arc::new(Mutex::new(MockDamState::new()));
    let (url, handle) =
        start_mock_dam_mtls_server(&pki, Arc::clone(&state), Arc::clone(&clock)).await;

    let cfg = build_config(&url, &pki, Arc::clone(&clock)).expect("valid mTLS config");
    // Secrets must NEVER leak in Debug output!
    let dbg = format!("{cfg:?}");
    assert!(
        !dbg.contains("BEGIN PRIVATE KEY"),
        "private key leaked in Debug"
    );
    assert!(
        !dbg.contains("BEGIN EC PRIVATE KEY"),
        "client key leaked in Debug"
    );

    let connector = OvptDamConnector::new(cfg).expect("connector");
    let caps = connector
        .get_capabilities()
        .await
        .expect("GET capabilities PASS");
    assert_eq!(caps.contract, OVPT_DAM_CONTRACT);
    assert_eq!(caps.kind, "unleash");
    assert_eq!(caps.limits.max_authz_tuples, 100);

    // Negative 1: tampered response Ed25519 signature MUST fail closed!
    state.lock().unwrap().behavior = ServerBehavior::TamperResponseSignature;
    let err_sig = connector
        .get_capabilities()
        .await
        .expect_err("tampered signature must fail closed");
    assert!(matches!(err_sig, ConnectorError::ContractViolation { .. }));

    // Negative 2: mismatched correlation-id MUST fail closed!
    state.lock().unwrap().behavior = ServerBehavior::WrongCorrelationId;
    let err_corr = connector
        .get_capabilities()
        .await
        .expect_err("mismatched correlation_id must fail closed");
    assert!(matches!(err_corr, ConnectorError::ContractViolation { .. }));

    // Negative 3: forbidden audience `aifm.engine.v1`, port 3000, HTTP, SMB/S3 URLs rejected!
    let bad_aud = OvptDamConfig::new(
        &url,
        OVPT_DAM_CONTRACT,
        OVPT_DAM_FORBIDDEN_AUDIENCE_AIFM,
        vec![OVPT_DAM_FORBIDDEN_AUDIENCE_AIFM.to_owned()],
        "unleash-dam-dev",
        Some("dam-resp-dev".to_owned()),
        None,
        None,
        pki.ca_pem.clone(),
        pki.client_cert_pem.clone(),
        pki.client_key_pem.clone(),
        pki.client_signing_key_pem.clone(),
        pki.dam_response_pub_pem.clone(),
        OvptDamEndpointPolicy::LoopbackMtlsHttpsForTest,
        HttpTimeouts::default(),
        clock.clone() as Arc<dyn ClockPort>,
    );
    assert!(matches!(bad_aud, Err(ConnectorError::ScopeDenied { .. })));

    for bad_url in [
        "http://127.0.0.1:3443",
        "https://ovpt-dam.ovpt-dam.svc.cluster.local:3000",
        "smb://gateway/workspace",
        "s3://dam-bucket/assets",
        "https://169.254.169.254:3443",
    ] {
        let res = OvptDamConfig::new(
            bad_url,
            OVPT_DAM_CONTRACT,
            OVPT_DAM_AUDIENCE,
            vec![OVPT_DAM_FORBIDDEN_AUDIENCE_AIFM.to_owned()],
            "unleash-dam-dev",
            None,
            None,
            None,
            pki.ca_pem.clone(),
            pki.client_cert_pem.clone(),
            pki.client_key_pem.clone(),
            pki.client_signing_key_pem.clone(),
            pki.dam_response_pub_pem.clone(),
            OvptDamEndpointPolicy::ClusterMtlsHttps,
            HttpTimeouts::default(),
            clock.clone() as Arc<dyn ClockPort>,
        );
        assert!(res.is_err(), "must reject forbidden DAM url {bad_url}");
    }

    handle.abort();
}

#[tokio::test]
async fn t_m183_int015_mandated_grant_budget_ai_guard_and_zero_storage_creds() {
    let pki = generate_test_pki();
    let clock = AtomicClock::shared(1_798_000_000_000);
    let state = Arc::new(Mutex::new(MockDamState::new()));
    let (url, handle) =
        start_mock_dam_mtls_server(&pki, Arc::clone(&state), Arc::clone(&clock)).await;

    let cfg = build_config(&url, &pki, Arc::clone(&clock)).expect("valid config");
    let connector = OvptDamConnector::new(cfg).expect("connector");

    let tenant = Uuid::new_v4();
    let ws = Uuid::new_v4();
    let grant_id = Uuid::new_v4();
    let asset_id = Uuid::new_v4();
    let other_asset = Uuid::new_v4();
    let version_id = Uuid::new_v4();
    let field_id = Uuid::new_v4();
    let actor = sample_actor(tenant);

    // 1. Authorization check <= 100 tuples works; > 100 tuples rejected locally without network call
    let authz = connector
        .authorization_check(
            ws,
            &actor,
            &[DamAuthzTuple {
                asset_id,
                version_id: Some(version_id),
                action: DamGrantOperation::ReadMetadata,
            }],
        )
        .await
        .expect("authz check");
    assert_eq!(authz.decisions.len(), 1);
    assert_eq!(authz.decisions[0].decision, "allow");

    let too_many: Vec<DamAuthzTuple> = (0..101)
        .map(|_| DamAuthzTuple {
            asset_id,
            version_id: None,
            action: DamGrantOperation::ReadMetadata,
        })
        .collect();
    let hits_before = state.lock().unwrap().total_http_hits;
    assert!(
        connector
            .authorization_check(ws, &actor, &too_many)
            .await
            .is_err()
    );
    assert_eq!(state.lock().unwrap().total_http_hits, hits_before);

    // 2. Register bounded grant (max 3 actions, max 4096 bytes)
    let mut ledger = DamGrantExecutionLedger::default();
    ledger.register_grant(
        DamMandatedGrant::new(
            grant_id,
            ws,
            "run-m183-01",
            BTreeSet::from([
                DamGrantOperation::ReadMetadata,
                DamGrantOperation::ReadContent,
                DamGrantOperation::ProposeMetadata,
            ]),
            BTreeSet::from([asset_id]),
            3,
            4096,
            TimestampMs::new(clock.now_ms().as_i64() + 600_000),
            true,
        )
        .expect("valid grant"),
    );

    // Out-of-scope asset rejected locally with 0 HTTP call
    let hits_before = state.lock().unwrap().total_http_hits;
    let err_scope = connector
        .execute_mandated_grant(
            &mut ledger,
            &actor,
            &DamGrantExecuteInput {
                workspace_id: ws,
                grant_id,
                run_id: "run-m183-01".into(),
                asset_id: other_asset,
                version_id,
                operation: DamGrantOperation::ReadMetadata,
                fields: vec![],
                classification: "internal".into(),
                parameters_hash: "a".repeat(64),
                bytes: 0,
                proposal: None,
                idempotency_key: "idem-oob-1".into(),
            },
        )
        .await
        .expect_err("out-of-scope asset must fail closed");
    assert!(matches!(err_scope, ConnectorError::ScopeDenied { .. }));
    assert_eq!(state.lock().unwrap().total_http_hits, hits_before);

    // Valid read_metadata -> Executed
    let out1 = connector
        .execute_mandated_grant(
            &mut ledger,
            &actor,
            &DamGrantExecuteInput {
                workspace_id: ws,
                grant_id,
                run_id: "run-m183-01".into(),
                asset_id,
                version_id,
                operation: DamGrantOperation::ReadMetadata,
                fields: vec![],
                classification: "internal".into(),
                parameters_hash: "a".repeat(64),
                bytes: 512,
                proposal: None,
                idempotency_key: "idem-read-meta-1".into(),
            },
        )
        .await
        .expect("read_metadata PASS");
    assert!(matches!(out1, DamGrantExecutionOutcome::Executed { .. }));

    // Valid read_content -> Executed (storage_credentials == "forbidden")
    let out2 = connector
        .execute_mandated_grant(
            &mut ledger,
            &actor,
            &DamGrantExecuteInput {
                workspace_id: ws,
                grant_id,
                run_id: "run-m183-01".into(),
                asset_id,
                version_id,
                operation: DamGrantOperation::ReadContent,
                fields: vec![],
                classification: "internal".into(),
                parameters_hash: "b".repeat(64),
                bytes: 1024,
                proposal: None,
                idempotency_key: "idem-read-content-1".into(),
            },
        )
        .await
        .expect("read_content PASS");
    assert!(matches!(out2, DamGrantExecutionOutcome::Executed { .. }));

    // AI-Guard 409 GUARD_APPROVAL_REQUIRED -> suspended cleanly, 0 action budget consumed
    state.lock().unwrap().require_approval_remaining = 1;
    let out_guard = connector
        .execute_mandated_grant(
            &mut ledger,
            &actor,
            &DamGrantExecuteInput {
                workspace_id: ws,
                grant_id,
                run_id: "run-m183-01".into(),
                asset_id,
                version_id,
                operation: DamGrantOperation::ProposeMetadata,
                fields: vec![field_id.to_string()],
                classification: "internal".into(),
                parameters_hash: "c".repeat(64),
                bytes: 0,
                proposal: Some(DamGrantProposal {
                    field_id,
                    value: json!("Campagne 2026"),
                    provenance: "unleash:run-m183-01".into(),
                }),
                idempotency_key: "idem-prop-1".into(),
            },
        )
        .await
        .expect("409 GuardApprovalRequired returned as typed outcome");
    assert!(matches!(
        out_guard,
        DamGrantExecutionOutcome::GuardApprovalRequired {
            ref evaluation_id,
            ref audit_ref,
            ..
        } if evaluation_id == "eval-aig-183" && audit_ref == "audit-aig-183"
    ));

    // After approval -> propose_metadata succeeds (action 3/3)
    let out3 = connector
        .execute_mandated_grant(
            &mut ledger,
            &actor,
            &DamGrantExecuteInput {
                workspace_id: ws,
                grant_id,
                run_id: "run-m183-01".into(),
                asset_id,
                version_id,
                operation: DamGrantOperation::ProposeMetadata,
                fields: vec![field_id.to_string()],
                classification: "internal".into(),
                parameters_hash: "c".repeat(64),
                bytes: 0,
                proposal: Some(DamGrantProposal {
                    field_id,
                    value: json!("Campagne 2026"),
                    provenance: "unleash:run-m183-01".into(),
                }),
                idempotency_key: "idem-prop-2".into(),
            },
        )
        .await
        .expect("propose_metadata PASS");
    assert!(matches!(
        out3,
        DamGrantExecutionOutcome::Executed { status: 201, .. }
    ));

    // Action 4/3 exceeds budget -> refused locally with 0 HTTP call!
    let hits_before = state.lock().unwrap().total_http_hits;
    let err_budget = connector
        .execute_mandated_grant(
            &mut ledger,
            &actor,
            &DamGrantExecuteInput {
                workspace_id: ws,
                grant_id,
                run_id: "run-m183-01".into(),
                asset_id,
                version_id,
                operation: DamGrantOperation::ReadMetadata,
                fields: vec![],
                classification: "internal".into(),
                parameters_hash: "d".repeat(64),
                bytes: 0,
                proposal: None,
                idempotency_key: "idem-budget-over".into(),
            },
        )
        .await
        .expect_err("budget exceeded must fail closed");
    assert!(matches!(err_budget, ConnectorError::ScopeDenied { .. }));
    assert_eq!(state.lock().unwrap().total_http_hits, hits_before);

    // Server leaking S3 credentials MUST be rejected fail-closed!
    let grant_leak = Uuid::new_v4();
    ledger.register_grant(
        DamMandatedGrant::new(
            grant_leak,
            ws,
            "run-m183-leak",
            BTreeSet::from([DamGrantOperation::ReadContent]),
            BTreeSet::from([asset_id]),
            2,
            4096,
            TimestampMs::new(clock.now_ms().as_i64() + 600_000),
            false,
        )
        .expect("grant"),
    );
    state.lock().unwrap().behavior = ServerBehavior::LeakS3CredsOnReadContent;
    let err_leak = connector
        .execute_mandated_grant(
            &mut ledger,
            &actor,
            &DamGrantExecuteInput {
                workspace_id: ws,
                grant_id: grant_leak,
                run_id: "run-m183-leak".into(),
                asset_id,
                version_id,
                operation: DamGrantOperation::ReadContent,
                fields: vec![],
                classification: "internal".into(),
                parameters_hash: "e".repeat(64),
                bytes: 128,
                proposal: None,
                idempotency_key: "idem-leak-1".into(),
            },
        )
        .await
        .expect_err("S3 credential leak in response must fail closed");
    assert!(matches!(err_leak, ConnectorError::ContractViolation { .. }));

    handle.abort();
}

#[tokio::test]
async fn t_m183_int_t11_revocation_expiry_crash_restart_and_idempotent_reconcile() {
    let pki = generate_test_pki();
    let clock = AtomicClock::shared(1_798_000_000_000);
    let state = Arc::new(Mutex::new(MockDamState::new()));
    let (url, handle) =
        start_mock_dam_mtls_server(&pki, Arc::clone(&state), Arc::clone(&clock)).await;

    let cfg = build_config(&url, &pki, Arc::clone(&clock)).expect("valid config");
    let connector = OvptDamConnector::new(cfg).expect("connector");

    let tmp = tempfile::tempdir().expect("tempdir");
    let ledger_path = tmp.path().join("dam-grant-ledger.json");

    let tenant = Uuid::new_v4();
    let ws = Uuid::new_v4();
    let asset_id = Uuid::new_v4();
    let version_id = Uuid::new_v4();
    let field_id = Uuid::new_v4();
    let actor = sample_actor(tenant);

    // --- Case 1 (INT-T11): OutcomeUnknown -> crash/restart -> grant expired before retry => 0 commit, 0 HTTP call, audit complete ---
    let grant_exp = Uuid::new_v4();
    let mut ledger = DamGrantExecutionLedger::default();
    ledger.register_grant(
        DamMandatedGrant::new(
            grant_exp,
            ws,
            "run-t11-exp",
            BTreeSet::from([DamGrantOperation::ProposeMetadata]),
            BTreeSet::from([asset_id]),
            2,
            1024,
            TimestampMs::new(clock.now_ms().as_i64() + 5_000),
            false,
        )
        .expect("grant"),
    );

    {
        let mut s = state.lock().unwrap();
        s.behavior = ServerBehavior::DropAfterReceivingOnce {
            commit_before_drop: false,
        };
        s.drop_remaining = 1;
    }
    let err_unk = connector
        .execute_mandated_grant(
            &mut ledger,
            &actor,
            &DamGrantExecuteInput {
                workspace_id: ws,
                grant_id: grant_exp,
                run_id: "run-t11-exp".into(),
                asset_id,
                version_id,
                operation: DamGrantOperation::ProposeMetadata,
                fields: vec![field_id.to_string()],
                classification: "internal".into(),
                parameters_hash: "1".repeat(64),
                bytes: 0,
                proposal: Some(DamGrantProposal {
                    field_id,
                    value: json!("v1"),
                    provenance: "unleash:t11".into(),
                }),
                idempotency_key: "idem-t11-exp".into(),
            },
        )
        .await
        .expect_err("drop after dispatch must yield OutcomeUnknown");
    assert!(matches!(err_unk, ConnectorError::OutcomeUnknown { .. }));
    ledger.save_atomic(&ledger_path).expect("persist ledger");

    // Simulate process restart + time passing beyond grant expiry!
    clock.advance_ms(10_000);
    let mut restarted_ledger = DamGrantExecutionLedger::load(&ledger_path).expect("reload ledger");
    let hits_before = state.lock().unwrap().total_http_hits;
    let commits_before = state.lock().unwrap().commit_count;
    let err_retry_exp = connector
        .reconcile_mandated_grant(&mut restarted_ledger, &actor, "idem-t11-exp")
        .await
        .expect_err("INT-T11 expired grant on restart retry must refuse");
    assert!(matches!(err_retry_exp, ConnectorError::Unauthorized { .. }));
    assert_eq!(
        state.lock().unwrap().total_http_hits,
        hits_before,
        "0 HTTP call when expired locally"
    );
    assert_eq!(
        state.lock().unwrap().commit_count,
        commits_before,
        "0 commit on expired grant"
    );
    assert!(
        restarted_ledger
            .audit_log()
            .iter()
            .any(|e| e.kind == DamAuditEventKind::OutcomeUnknown)
    );
    assert!(
        restarted_ledger
            .audit_log()
            .iter()
            .any(|e| e.kind == DamAuditEventKind::PreDispatchRejected)
    );

    // --- Case 2 (INT-T11): Remote revocation during restart after OutcomeUnknown => DAM returns 403 GRANT_REVOKED, 0 commit, local grant marked revoked ---
    let grant_rev = Uuid::new_v4();
    restarted_ledger.register_grant(
        DamMandatedGrant::new(
            grant_rev,
            ws,
            "run-t11-rev",
            BTreeSet::from([DamGrantOperation::ProposeMetadata]),
            BTreeSet::from([asset_id]),
            2,
            1024,
            TimestampMs::new(clock.now_ms().as_i64() + 300_000),
            false,
        )
        .expect("grant"),
    );
    {
        let mut s = state.lock().unwrap();
        s.behavior = ServerBehavior::DropAfterReceivingOnce {
            commit_before_drop: false,
        };
        s.drop_remaining = 1;
    }
    let _ = connector
        .execute_mandated_grant(
            &mut restarted_ledger,
            &actor,
            &DamGrantExecuteInput {
                workspace_id: ws,
                grant_id: grant_rev,
                run_id: "run-t11-rev".into(),
                asset_id,
                version_id,
                operation: DamGrantOperation::ProposeMetadata,
                fields: vec![field_id.to_string()],
                classification: "internal".into(),
                parameters_hash: "2".repeat(64),
                bytes: 0,
                proposal: Some(DamGrantProposal {
                    field_id,
                    value: json!("v2"),
                    provenance: "unleash:t11".into(),
                }),
                idempotency_key: "idem-t11-rev".into(),
            },
        )
        .await
        .expect_err("OutcomeUnknown expected");
    restarted_ledger.save_atomic(&ledger_path).expect("save");

    // DAM revokes the grant while Unleash is restarting!
    state.lock().unwrap().revoked_grants.insert(grant_rev);
    let mut after_restart = DamGrantExecutionLedger::load(&ledger_path).expect("reload");
    let commits_before_rev = state.lock().unwrap().commit_count;
    let err_rev = connector
        .reconcile_mandated_grant(&mut after_restart, &actor, "idem-t11-rev")
        .await
        .expect_err("INT-T11 remote revocation must return AccessRevoked");
    assert!(matches!(err_rev, ConnectorError::AccessRevoked { .. }));
    assert_eq!(
        state.lock().unwrap().commit_count,
        commits_before_rev,
        "0 commit after remote revocation"
    );
    // Local ledger MUST now know the grant is revoked -> second attempt does 0 HTTP call!
    let hits_after_rev = state.lock().unwrap().total_http_hits;
    let err_rev2 = connector
        .reconcile_mandated_grant(&mut after_restart, &actor, "idem-t11-rev")
        .await
        .expect_err("already revoked locally");
    assert!(matches!(err_rev2, ConnectorError::AccessRevoked { .. }));
    assert_eq!(
        state.lock().unwrap().total_http_hits,
        hits_after_rev,
        "0 HTTP call after revocation recorded"
    );

    // --- Case 3 (INT-T11 + INV-035): Commit succeeded before drop -> crash/restart -> reconcile re-signs with NEW nonce & SAME Idempotency-Key => 0 double effect! ---
    let grant_ok = Uuid::new_v4();
    after_restart.register_grant(
        DamMandatedGrant::new(
            grant_ok,
            ws,
            "run-t11-idem",
            BTreeSet::from([DamGrantOperation::ProposeMetadata]),
            BTreeSet::from([asset_id]),
            2,
            1024,
            TimestampMs::new(clock.now_ms().as_i64() + 300_000),
            false,
        )
        .expect("grant"),
    );
    {
        let mut s = state.lock().unwrap();
        s.behavior = ServerBehavior::DropAfterReceivingOnce {
            commit_before_drop: true,
        };
        s.drop_remaining = 1;
    }
    let _ = connector
        .execute_mandated_grant(
            &mut after_restart,
            &actor,
            &DamGrantExecuteInput {
                workspace_id: ws,
                grant_id: grant_ok,
                run_id: "run-t11-idem".into(),
                asset_id,
                version_id,
                operation: DamGrantOperation::ProposeMetadata,
                fields: vec![field_id.to_string()],
                classification: "internal".into(),
                parameters_hash: "3".repeat(64),
                bytes: 0,
                proposal: Some(DamGrantProposal {
                    field_id,
                    value: json!("v3"),
                    provenance: "unleash:t11".into(),
                }),
                idempotency_key: "idem-t11-ok".into(),
            },
        )
        .await
        .expect_err("OutcomeUnknown after commit+drop");
    assert_eq!(state.lock().unwrap().commit_count, commits_before_rev + 1);
    let nonces_before = state.lock().unwrap().seen_nonces_ordered.len();
    after_restart.save_atomic(&ledger_path).expect("save");

    let mut after_restart_2 = DamGrantExecutionLedger::load(&ledger_path).expect("reload");
    let rec = connector
        .reconcile_mandated_grant(&mut after_restart_2, &actor, "idem-t11-ok")
        .await
        .expect("idempotent reconciliation must succeed");
    assert!(matches!(
        rec,
        DamGrantExecutionOutcome::Executed { status: 201, .. }
    ));
    // Server committed EXACTLY ONCE (0 double effect) and received a BRAND-NEW nonce!
    assert_eq!(
        state.lock().unwrap().commit_count,
        commits_before_rev + 1,
        "ZERO double commit"
    );
    assert_eq!(
        state.lock().unwrap().seen_nonces_ordered.len(),
        nonces_before + 1,
        "fresh RFC 9421 nonce on retry"
    );
    assert!(
        after_restart_2
            .audit_log()
            .iter()
            .any(|e| e.kind == DamAuditEventKind::Reconciled)
    );

    // Reusing the same Idempotency-Key with different parameters MUST fail closed locally!
    let err_conflict = connector
        .execute_mandated_grant(
            &mut after_restart_2,
            &actor,
            &DamGrantExecuteInput {
                workspace_id: ws,
                grant_id: grant_ok,
                run_id: "run-t11-idem".into(),
                asset_id,
                version_id,
                operation: DamGrantOperation::ProposeMetadata,
                fields: vec![field_id.to_string()],
                classification: "internal".into(),
                parameters_hash: "f".repeat(64), // DIFFERENT hash!
                bytes: 0,
                proposal: Some(DamGrantProposal {
                    field_id,
                    value: json!("different"),
                    provenance: "unleash:t11".into(),
                }),
                idempotency_key: "idem-t11-ok".into(),
            },
        )
        .await
        .expect_err("idempotency conflict with different payload must fail closed");
    assert!(matches!(
        err_conflict,
        ConnectorError::ContractViolation { .. }
    ));

    handle.abort();
}

#[test]
fn t_m183_int015_closed_protocol_dtos_section10_remain_closed() {
    // OPTIONAL-INTEGRATIONS.md §10: adding the DAM connector MUST NOT break closed DTOs!
    let bad_goal = r#"{"title":"x","completion_policy":"mechanical","definition_ref":"def","dam_grant_id":"123"}"#;
    assert!(
        serde_json::from_str::<unleash_protocol::dto::CreateGoalPayload>(bad_goal).is_err(),
        "CreateGoalPayload must remain deny_unknown_fields"
    );
    let bad_mission = r#"{"title":"x","dam_grant_id":"123"}"#;
    assert!(
        serde_json::from_str::<unleash_protocol::dto::ReviseMissionPayload>(bad_mission).is_err(),
        "ReviseMissionPayload must remain deny_unknown_fields"
    );
    let bad_conn = r#"{"provider":"google_drive","dam_url":"https://x"}"#;
    assert!(
        serde_json::from_str::<unleash_protocol::dto::ConnectAccountPayload>(bad_conn).is_err(),
        "ConnectAccountPayload must remain deny_unknown_fields"
    );
}

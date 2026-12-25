// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration `RED -> GREEN` pour M189 :
//! 1. Rechargement à chaud sécurisé de `unleash-dam-bridge` (`..data -> ..ts2`, dual-PEM
//!    `dam-response.pub`, rotation `signing.key` + identité mTLS) sans recréer `OvptDamConnector`.
//! 2. Comportement fail-closed sur fichier vide/corrompu/absent/surdimensionné ou échappement
//!    symlink + zéro fuite de secret dans `Debug`, `Display` et `ConnectorError`.
//! 3. Client optionnel `OpenBaoTransitClient` contre serveur HTTPS TLS loopback réel :
//!    opt-in `from_lookup`, authentification Kubernetes JWT rechargée à chaud, `encrypt`/`decrypt`/
//!    `rewrap`, rejets fail-closed et zéro fuite de jeton ou de plaintext.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::os::unix::fs::symlink;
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
    ConnectorError, HttpTimeouts, OVPT_DAM_AUDIENCE, OVPT_DAM_CONTRACT,
    OVPT_DAM_FORBIDDEN_AUDIENCE_AIFM, OVPT_DAM_INTEGRATION_ID, OpenBaoTransitClient,
    OpenBaoTransitConfig, OvptDamConfig, OvptDamConnector, OvptDamEndpointPolicy,
};
use unleash_domain::{ClockPort, TimestampMs};
use uuid::Uuid;
use zeroize::Zeroizing;

struct AtomicClock(AtomicI64);

impl AtomicClock {
    fn shared(initial_ms: i64) -> Arc<Self> {
        Arc::new(Self(AtomicI64::new(initial_ms)))
    }
}

impl ClockPort for AtomicClock {
    fn now_ms(&self) -> TimestampMs {
        TimestampMs::new(self.0.load(Ordering::SeqCst))
    }
}

fn run_openssl(dir: &Path, args: &[&str]) {
    let out = Command::new("openssl")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("openssl binary must exist for mTLS/TLS integration tests");
    assert!(
        out.status.success(),
        "openssl {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

struct RotationPki {
    ca_pem: Vec<u8>,
    other_ca_pem: Vec<u8>,
    server_cert_pem: Vec<u8>,
    server_key_pem: Vec<u8>,
    client1_cert_pem: Vec<u8>,
    client1_cert_der: Vec<u8>,
    client1_key_pem: Vec<u8>,
    client2_cert_pem: Vec<u8>,
    client2_cert_der: Vec<u8>,
    client2_key_pem: Vec<u8>,
    sign1_key_pem: Vec<u8>,
    sign1_pub_raw: [u8; 32],
    sign2_key_pem: Vec<u8>,
    sign2_pub_raw: [u8; 32],
    resp1_kp: Arc<Ed25519KeyPair>,
    resp1_pub_pem: Vec<u8>,
    resp2_kp: Arc<Ed25519KeyPair>,
    resp2_pub_pem: Vec<u8>,
}

fn generate_ed25519_pair(
    dir: &Path,
    prefix: &str,
) -> (Vec<u8>, Vec<u8>, [u8; 32], Arc<Ed25519KeyPair>) {
    let key_file = format!("{prefix}.key");
    let pub_pem_file = format!("{prefix}.pub");
    let pub_der_file = format!("{prefix}.pub.der");
    let key_der_file = format!("{prefix}.key.der");
    run_openssl(
        dir,
        &["genpkey", "-algorithm", "ED25519", "-out", &key_file],
    );
    run_openssl(
        dir,
        &["pkey", "-in", &key_file, "-pubout", "-out", &pub_pem_file],
    );
    run_openssl(
        dir,
        &[
            "pkey",
            "-in",
            &key_file,
            "-pubout",
            "-outform",
            "DER",
            "-out",
            &pub_der_file,
        ],
    );
    run_openssl(
        dir,
        &[
            "pkey",
            "-in",
            &key_file,
            "-outform",
            "DER",
            "-out",
            &key_der_file,
        ],
    );
    let key_pem = std::fs::read(dir.join(&key_file)).expect("read key pem");
    let pub_pem = std::fs::read(dir.join(&pub_pem_file)).expect("read pub pem");
    let pub_der = std::fs::read(dir.join(&pub_der_file)).expect("read pub der");
    let pub_raw: [u8; 32] = pub_der[pub_der.len() - 32..]
        .try_into()
        .expect("32B Ed25519 pubkey");
    let key_der = std::fs::read(dir.join(&key_der_file)).expect("read key der");
    let kp = Arc::new(Ed25519KeyPair::from_pkcs8_maybe_unchecked(&key_der).expect("Ed25519 kp"));
    (key_pem, pub_pem, pub_raw, kp)
}

fn generate_client_cert(dir: &Path, prefix: &str, cn: &str) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let key_file = format!("{prefix}.key");
    let csr_file = format!("{prefix}.csr");
    let crt_file = format!("{prefix}.crt");
    let ext_file = format!("{prefix}.ext");
    std::fs::write(
        dir.join(&ext_file),
        format!(
            "basicConstraints=CA:FALSE\nkeyUsage=digitalSignature\nextendedKeyUsage=clientAuth\nsubjectAltName=URI:spiffe://dev.k8s.home.arpa/unleash/{cn}\n"
        ),
    )
    .expect("write client ext");
    run_openssl(
        dir,
        &[
            "ecparam",
            "-name",
            "prime256v1",
            "-genkey",
            "-noout",
            "-out",
            &key_file,
        ],
    );
    run_openssl(
        dir,
        &[
            "req",
            "-new",
            "-key",
            &key_file,
            "-subj",
            &format!("/CN={cn}"),
            "-out",
            &csr_file,
        ],
    );
    run_openssl(
        dir,
        &[
            "x509",
            "-req",
            "-in",
            &csr_file,
            "-CA",
            "ca.crt",
            "-CAkey",
            "ca.key",
            "-CAcreateserial",
            "-out",
            &crt_file,
            "-days",
            "2",
            "-sha256",
            "-extfile",
            &ext_file,
        ],
    );
    let cert_pem = std::fs::read(dir.join(&crt_file)).expect("read client cert");
    let cert_der = CertificateDer::from_pem_slice(&cert_pem)
        .expect("parse client cert der")
        .as_ref()
        .to_vec();
    let key_pem = std::fs::read(dir.join(&key_file)).expect("read client key");
    (cert_pem, cert_der, key_pem)
}

fn generate_rotation_pki() -> RotationPki {
    let tmp = tempfile::tempdir().expect("tempdir");
    let d = tmp.path();

    // Primary CA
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
            "/CN=test-m189-ca",
            "-addext",
            "basicConstraints=critical,CA:TRUE",
            "-addext",
            "keyUsage=critical,keyCertSign,cRLSign",
            "-out",
            "ca.crt",
        ],
    );

    // Secondary unrelated CA (for negative TLS test)
    run_openssl(
        d,
        &[
            "ecparam",
            "-name",
            "prime256v1",
            "-genkey",
            "-noout",
            "-out",
            "other-ca.key",
        ],
    );
    run_openssl(
        d,
        &[
            "req",
            "-x509",
            "-new",
            "-key",
            "other-ca.key",
            "-sha256",
            "-days",
            "2",
            "-subj",
            "/CN=test-m189-other-ca",
            "-addext",
            "basicConstraints=critical,CA:TRUE",
            "-addext",
            "keyUsage=critical,keyCertSign,cRLSign",
            "-out",
            "other-ca.crt",
        ],
    );

    // Server cert for 127.0.0.1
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

    let (client1_cert_pem, client1_cert_der, client1_key_pem) =
        generate_client_cert(d, "cli1", "unleash-dam-v1");
    let (client2_cert_pem, client2_cert_der, client2_key_pem) =
        generate_client_cert(d, "cli2", "unleash-dam-v2");

    let (sign1_key_pem, _, sign1_pub_raw, _) = generate_ed25519_pair(d, "sign1");
    let (sign2_key_pem, _, sign2_pub_raw, _) = generate_ed25519_pair(d, "sign2");
    let (_, resp1_pub_pem, _, resp1_kp) = generate_ed25519_pair(d, "resp1");
    let (_, resp2_pub_pem, _, resp2_kp) = generate_ed25519_pair(d, "resp2");

    RotationPki {
        ca_pem: std::fs::read(d.join("ca.crt")).expect("ca.crt"),
        other_ca_pem: std::fs::read(d.join("other-ca.crt")).expect("other-ca.crt"),
        server_cert_pem: std::fs::read(d.join("srv.crt")).expect("srv.crt"),
        server_key_pem: std::fs::read(d.join("srv.key")).expect("srv.key"),
        client1_cert_pem,
        client1_cert_der,
        client1_key_pem,
        client2_cert_pem,
        client2_cert_der,
        client2_key_pem,
        sign1_key_pem,
        sign1_pub_raw,
        sign2_key_pem,
        sign2_pub_raw,
        resp1_kp,
        resp1_pub_pem,
        resp2_kp,
        resp2_pub_pem,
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
    seen_nonces: &mut HashSet<String>,
) -> Result<(), (u16, &'static str)> {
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
    let mut nonce_val = None;
    for part in rest.trim_start_matches(';').split(';') {
        if let Some((k, v)) = part.split_once('=')
            && k == "nonce"
        {
            nonce_val = Some(v.trim_matches('"').to_owned());
        }
    }
    let nonce = nonce_val.ok_or((401, "SIGNATURE_INVALID"))?;
    if !seen_nonces.insert(nonce) {
        return Err((401, "SIGNATURE_REPLAY"));
    }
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

fn build_signed_dam_response(
    status: u16,
    body_json: &Value,
    correlation_id: &str,
    now_unix: i64,
    response_kp: &Ed25519KeyPair,
) -> Vec<u8> {
    let body = serde_json::to_vec(body_json).expect("serialize response");
    let content_digest = format!("sha-256=:{}:", STANDARD.encode(Sha256::digest(&body)));
    let nonce = URL_SAFE_NO_PAD.encode([0x55u8; 32]);
    let created = now_unix;
    let expires = created + 30;
    let sig_params = format!(
        "(\"@status\" \"x-ovpt-contract\" \"x-ovpt-correlation-id\" \"content-digest\");created={created};expires={expires};keyid=\"dam-resp-dev\";alg=\"ed25519\";nonce=\"{nonce}\""
    );
    let base = format!(
        "\"@status\": {status}\n\"x-ovpt-contract\": {OVPT_DAM_CONTRACT}\n\"x-ovpt-correlation-id\": {correlation_id}\n\"content-digest\": {content_digest}\n\"@signature-params\": {sig_params}"
    );
    let sig_bytes = response_kp.sign(base.as_bytes()).as_ref().to_vec();
    let mut out = format!(
        "HTTP/1.1 {status} OK\r\n\
         content-type: application/json\r\n\
         content-length: {}\r\n\
         x-ovpt-contract: {OVPT_DAM_CONTRACT}\r\n\
         x-ovpt-correlation-id: {correlation_id}\r\n\
         content-digest: {content_digest}\r\n\
         signature-input: sig1={sig_params}\r\n\
         signature: sig1=:{}:\r\n\
         connection: close\r\n\r\n",
        body.len(),
        STANDARD.encode(&sig_bytes)
    )
    .into_bytes();
    out.extend_from_slice(&body);
    out
}

struct HotReloadDamState {
    expected_client_signing_pub: [u8; 32],
    active_response_kp: Arc<Ed25519KeyPair>,
    seen_nonces: HashSet<String>,
    observed_client_certs: Vec<Vec<u8>>,
    total_hits: usize,
}

async fn start_hot_reload_dam_server(
    pki: &RotationPki,
    state: Arc<Mutex<HotReloadDamState>>,
    clock: Arc<AtomicClock>,
) -> (String, tokio::task::JoinHandle<()>) {
    let provider = Arc::new(tokio_rustls::rustls::crypto::aws_lc_rs::default_provider());
    let server_certs: Vec<CertificateDer<'static>> =
        CertificateDer::pem_slice_iter(&pki.server_cert_pem)
            .collect::<Result<Vec<_>, _>>()
            .expect("server certs");
    let server_key = PrivateKeyDer::from_pem_slice(&pki.server_key_pem).expect("server key");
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

    let handle = tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let acc = acceptor.clone();
            let st = Arc::clone(&state);
            let clk = Arc::clone(&clock);
            tokio::spawn(async move {
                let Ok(mut tls) = acc.accept(tcp).await else {
                    return;
                };
                let peer_leaf_der = tls
                    .get_ref()
                    .1
                    .peer_certificates()
                    .and_then(|certs| certs.first())
                    .map(|c| c.as_ref().to_vec())
                    .unwrap_or_default();
                let Some(req) = read_http_request(&mut tls).await else {
                    return;
                };
                let now_unix = clk.now_ms().as_i64() / 1_000;
                let corr_in = req
                    .headers
                    .get("x-ovpt-correlation-id")
                    .cloned()
                    .unwrap_or_else(|| Uuid::new_v4().to_string());

                let (status, payload, resp_kp) = {
                    let mut guard = st.lock().expect("lock");
                    guard.total_hits += 1;
                    guard.observed_client_certs.push(peer_leaf_der);
                    let expected_pub = guard.expected_client_signing_pub;
                    let kp = Arc::clone(&guard.active_response_kp);
                    match verify_client_rfc9421(&req, &expected_pub, &mut guard.seen_nonces) {
                        Err((code, err_code)) => (
                            code,
                            json!({"code": err_code, "title": "bad signature", "status": code}),
                            kp,
                        ),
                        Ok(()) => (
                            200,
                            json!({
                                "contract": OVPT_DAM_CONTRACT,
                                "peer_id": "unleash-dam-dev",
                                "kind": "unleash",
                                "product_profile": "ovpt-suite",
                                "capabilities": ["grants.execute", "integrations.capabilities"],
                                "limits": {
                                    "max_authz_tuples": 100,
                                    "max_snapshot_page": 100,
                                    "max_changes_page": 100,
                                    "max_collection_assets": 50
                                }
                            }),
                            kp,
                        ),
                    }
                };
                let raw = build_signed_dam_response(status, &payload, &corr_in, now_unix, &resp_kp);
                let _ = tls.write_all(&raw).await;
                let _ = tls.shutdown().await;
            });
        }
    });

    (format!("https://127.0.0.1:{}", addr.port()), handle)
}

fn write_k8s_bundle_snapshot(
    snapshot_dir: &Path,
    ca_pem: &[u8],
    client_cert_pem: &[u8],
    client_key_pem: &[u8],
    signing_key_pem: &[u8],
    dam_response_pub_pem: &[u8],
) {
    std::fs::create_dir_all(snapshot_dir).expect("create snapshot dir");
    std::fs::write(snapshot_dir.join("dam-ca.crt"), ca_pem).expect("write dam-ca.crt");
    std::fs::write(snapshot_dir.join("client.crt"), client_cert_pem).expect("write client.crt");
    std::fs::write(snapshot_dir.join("client.key"), client_key_pem).expect("write client.key");
    std::fs::write(snapshot_dir.join("signing.key"), signing_key_pem).expect("write signing.key");
    std::fs::write(snapshot_dir.join("dam-response.pub"), dam_response_pub_pem)
        .expect("write dam-response.pub");
}

fn init_k8s_secret_symlinks(bridge_dir: &Path, initial_ts_name: &str) {
    symlink(initial_ts_name, bridge_dir.join("..data")).expect("symlink ..data");
    for name in [
        "dam-ca.crt",
        "client.crt",
        "client.key",
        "signing.key",
        "dam-response.pub",
    ] {
        symlink(Path::new("..data").join(name), bridge_dir.join(name)).expect("symlink file");
    }
}

fn atomic_swap_k8s_data_symlink(bridge_dir: &Path, next_ts_name: &str) {
    let tmp_link = bridge_dir.join("..data_tmp");
    let _ = std::fs::remove_file(&tmp_link);
    symlink(next_ts_name, &tmp_link).expect("create ..data_tmp");
    std::fs::rename(&tmp_link, bridge_dir.join("..data")).expect("atomic rename ..data");
}

#[tokio::test]
async fn t_m189_dam_hot_reload_k8s_atomic_symlink_dual_key_and_mtls_rotation() {
    let pki = generate_rotation_pki();
    let clock = AtomicClock::shared(1_798_100_000_000);
    let state = Arc::new(Mutex::new(HotReloadDamState {
        expected_client_signing_pub: pki.sign1_pub_raw,
        active_response_kp: Arc::clone(&pki.resp1_kp),
        seen_nonces: HashSet::new(),
        observed_client_certs: Vec::new(),
        total_hits: 0,
    }));
    let (url, handle) =
        start_hot_reload_dam_server(&pki, Arc::clone(&state), Arc::clone(&clock)).await;

    let tmp = tempfile::tempdir().expect("tempdir");
    let bridge_dir = tmp.path().join("unleash-dam-bridge");
    std::fs::create_dir_all(&bridge_dir).expect("bridge_dir");

    // Snapshot 1: cli1 + sign1 + resp1 (single PEM)
    let ts1 = "..2026_12_25_18_00_01.111111";
    write_k8s_bundle_snapshot(
        &bridge_dir.join(ts1),
        &pki.ca_pem,
        &pki.client1_cert_pem,
        &pki.client1_key_pem,
        &pki.sign1_key_pem,
        &pki.resp1_pub_pem,
    );
    init_k8s_secret_symlinks(&bridge_dir, ts1);

    // Also prove from_lookup_and_dir populates bridge_dir automatically in cluster mode
    let cluster_cfg = OvptDamConfig::from_lookup_and_dir(
        &bridge_dir,
        |key| match key {
            "OVPT_DAM_CONTRACT" => Some(OVPT_DAM_CONTRACT.to_owned()),
            "INTEGRATION_IDS" => Some(OVPT_DAM_INTEGRATION_ID.to_owned()),
            "DAM_URL" => Some("https://ovpt-dam.ovpt-dam.svc.cluster.local:3443".to_owned()),
            "DAM_AUDIENCE" => Some(OVPT_DAM_AUDIENCE.to_owned()),
            "DAM_KID" => Some("unleash-dam-dev".to_owned()),
            "DAM_RESPONSE_KID" => Some("dam-resp-dev".to_owned()),
            _ => None,
        },
        Arc::clone(&clock) as Arc<dyn ClockPort>,
    )
    .expect("from_lookup_and_dir with K8s ..data symlinks must succeed");
    assert_eq!(cluster_cfg.bridge_dir(), Some(bridge_dir.as_path()));

    // Build ONE OvptDamConnector pointed at loopback mTLS server + bridge_dir
    let cfg = OvptDamConfig::new(
        &url,
        OVPT_DAM_CONTRACT,
        OVPT_DAM_AUDIENCE,
        vec![OVPT_DAM_FORBIDDEN_AUDIENCE_AIFM.to_owned()],
        "unleash-dam-dev",
        Some("dam-resp-dev".to_owned()),
        Some("unleash-dam-v1".to_owned()),
        Some("spiffe://dev.k8s.home.arpa/unleash/unleash-dam-v1".to_owned()),
        pki.ca_pem.clone(),
        pki.client1_cert_pem.clone(),
        pki.client1_key_pem.clone(),
        pki.sign1_key_pem.clone(),
        pki.resp1_pub_pem.clone(),
        OvptDamEndpointPolicy::LoopbackMtlsHttpsForTest,
        HttpTimeouts::default(),
        Arc::clone(&clock) as Arc<dyn ClockPort>,
    )
    .expect("valid initial config")
    .with_bridge_dir(&bridge_dir);
    assert_eq!(cfg.bridge_dir(), Some(bridge_dir.as_path()));

    let connector = OvptDamConnector::new(cfg).expect("connector");

    // Fast path: unchanged files on disk -> Ok(false)
    assert!(
        !connector
            .reload_bridge_materials()
            .expect("fast path reload")
    );

    // Phase 1: Gen 1 request/response
    let caps1 = connector
        .get_capabilities()
        .await
        .expect("Gen 1 capabilities PASS");
    assert_eq!(caps1.contract, OVPT_DAM_CONTRACT);
    assert_eq!(
        state.lock().unwrap().observed_client_certs.last(),
        Some(&pki.client1_cert_der),
        "Phase 1 must present client1 mTLS cert"
    );

    // Phase 2: Atomic symlink swap `..data -> ..ts2` with cli2 + sign2 + DUAL-KEY dam-response.pub (resp1 + resp2)
    let ts2 = "..2026_12_25_18_05_02.222222";
    let mut dual_resp_pem = pki.resp1_pub_pem.clone();
    dual_resp_pem.push(b'\n');
    dual_resp_pem.extend_from_slice(&pki.resp2_pub_pem);
    write_k8s_bundle_snapshot(
        &bridge_dir.join(ts2),
        &pki.ca_pem,
        &pki.client2_cert_pem,
        &pki.client2_key_pem,
        &pki.sign2_key_pem,
        &dual_resp_pem,
    );
    atomic_swap_k8s_data_symlink(&bridge_dir, ts2);

    // Server now REQUIRES sign2 (rejects sign1!), while still signing response with resp1 (dual-key window)
    state.lock().unwrap().expected_client_signing_pub = pki.sign2_pub_raw;

    // WITHOUT recreating `connector` and WITHOUT manually calling reload_bridge_materials:
    let caps2_old_resp = connector
        .get_capabilities()
        .await
        .expect("Gen 2 auto hot-reload with dual-PEM accepting resp1 PASS");
    assert_eq!(caps2_old_resp.kind, "unleash");
    assert_eq!(
        state.lock().unwrap().observed_client_certs.last(),
        Some(&pki.client2_cert_der),
        "Phase 2 must negotiate mTLS with rotated client2 cert"
    );

    // Server switches response signing to resp2 inside same dual-key window -> STILL PASSES!
    state.lock().unwrap().active_response_kp = Arc::clone(&pki.resp2_kp);
    let caps2_new_resp = connector
        .get_capabilities()
        .await
        .expect("Gen 2 dual-PEM accepting resp2 PASS");
    assert_eq!(caps2_new_resp.kind, "unleash");

    // Unchanged since auto-reload -> fast path returns Ok(false)
    assert!(
        !connector
            .reload_bridge_materials()
            .expect("fast path after auto-reload")
    );

    // Phase 3: Atomic symlink swap `..data -> ..ts3` dropping resp1 (single resp2 only)
    let ts3 = "..2026_12_25_18_10_03.333333";
    write_k8s_bundle_snapshot(
        &bridge_dir.join(ts3),
        &pki.ca_pem,
        &pki.client2_cert_pem,
        &pki.client2_key_pem,
        &pki.sign2_key_pem,
        &pki.resp2_pub_pem,
    );
    atomic_swap_k8s_data_symlink(&bridge_dir, ts3);

    assert!(
        connector
            .reload_bridge_materials()
            .expect("explicit reload after ..ts3 swap")
    );

    // resp2 passes
    let caps3 = connector
        .get_capabilities()
        .await
        .expect("Gen 3 single resp2 PASS");
    assert_eq!(caps3.contract, OVPT_DAM_CONTRACT);

    // Reverting server response signature to retired resp1 MUST fail closed!
    state.lock().unwrap().active_response_kp = Arc::clone(&pki.resp1_kp);
    let err_retired = connector
        .get_capabilities()
        .await
        .expect_err("retired resp1 key must fail closed after ..ts3");
    assert!(matches!(
        err_retired,
        ConnectorError::ContractViolation { .. }
    ));

    handle.abort();
}

#[tokio::test]
async fn t_m189_dam_hot_reload_fail_closed_symlink_escape_and_zero_leak() {
    let pki = generate_rotation_pki();
    let clock = AtomicClock::shared(1_798_100_000_000);
    let state = Arc::new(Mutex::new(HotReloadDamState {
        expected_client_signing_pub: pki.sign1_pub_raw,
        active_response_kp: Arc::clone(&pki.resp1_kp),
        seen_nonces: HashSet::new(),
        observed_client_certs: Vec::new(),
        total_hits: 0,
    }));
    let (url, handle) =
        start_hot_reload_dam_server(&pki, Arc::clone(&state), Arc::clone(&clock)).await;

    let tmp = tempfile::tempdir().expect("tempdir");
    let bridge_dir = tmp.path().join("bridge");
    let outside_dir = tmp.path().join("outside");
    std::fs::create_dir_all(&bridge_dir).expect("bridge_dir");
    std::fs::create_dir_all(&outside_dir).expect("outside_dir");

    let ts1 = "..2026_12_25_18_00_01.000001";
    write_k8s_bundle_snapshot(
        &bridge_dir.join(ts1),
        &pki.ca_pem,
        &pki.client1_cert_pem,
        &pki.client1_key_pem,
        &pki.sign1_key_pem,
        &pki.resp1_pub_pem,
    );
    init_k8s_secret_symlinks(&bridge_dir, ts1);

    let cfg = OvptDamConfig::new(
        &url,
        OVPT_DAM_CONTRACT,
        OVPT_DAM_AUDIENCE,
        vec![OVPT_DAM_FORBIDDEN_AUDIENCE_AIFM.to_owned()],
        "unleash-dam-dev",
        Some("dam-resp-dev".to_owned()),
        None,
        None,
        pki.ca_pem.clone(),
        pki.client1_cert_pem.clone(),
        pki.client1_key_pem.clone(),
        pki.sign1_key_pem.clone(),
        pki.resp1_pub_pem.clone(),
        OvptDamEndpointPolicy::LoopbackMtlsHttpsForTest,
        HttpTimeouts::default(),
        Arc::clone(&clock) as Arc<dyn ClockPort>,
    )
    .expect("valid config")
    .with_bridge_dir(&bridge_dir);

    // Extract actual base64 key body snippets as leak canaries
    let sign_pem_str = String::from_utf8_lossy(&pki.sign1_key_pem);
    let sign_b64_canary = sign_pem_str
        .lines()
        .find(|l| !l.starts_with("-----") && l.len() >= 16)
        .expect("signing key base64 line")
        .to_owned();
    let client_key_str = String::from_utf8_lossy(&pki.client1_key_pem);
    let client_key_canary = client_key_str
        .lines()
        .find(|l| !l.starts_with("-----") && l.len() >= 16)
        .expect("client key base64 line")
        .to_owned();

    let cfg_dbg = format!("{cfg:?}");
    let cfg_disp = format!("{cfg}");
    for rendered in [&cfg_dbg, &cfg_disp] {
        assert!(!rendered.contains(&sign_b64_canary), "signing key leaked");
        assert!(!rendered.contains(&client_key_canary), "client key leaked");
        assert!(!rendered.contains("BEGIN PRIVATE KEY"), "PEM header leaked");
        assert!(
            !rendered.contains("BEGIN EC PRIVATE KEY"),
            "EC PEM header leaked"
        );
    }

    let connector = OvptDamConnector::new(cfg).expect("connector");
    let conn_dbg = format!("{connector:?}");
    let conn_disp = format!("{connector}");
    for rendered in [&conn_dbg, &conn_disp] {
        assert!(!rendered.contains(&sign_b64_canary), "signing key leaked");
        assert!(!rendered.contains(&client_key_canary), "client key leaked");
        assert!(!rendered.contains("BEGIN PRIVATE KEY"), "PEM header leaked");
    }

    // Helper asserting zero HTTP calls + InvalidConfiguration + zero canary leak
    let assert_fail_closed = |err: ConnectorError, extra_canary: &str| {
        assert!(
            matches!(err, ConnectorError::InvalidConfiguration { .. }),
            "expected InvalidConfiguration, got {err:?}"
        );
        let err_dbg = format!("{err:?}");
        let err_disp = format!("{err}");
        for rendered in [&err_dbg, &err_disp] {
            assert!(
                !rendered.contains(&sign_b64_canary),
                "signing key leaked in error"
            );
            assert!(
                !rendered.contains(&client_key_canary),
                "client key leaked in error"
            );
            assert!(
                !rendered.contains(extra_canary),
                "canary leaked in error: {rendered}"
            );
        }
    };

    // 1. Empty signing.key -> fail-closed, 0 HTTP calls
    let ts_empty = "..ts_empty";
    write_k8s_bundle_snapshot(
        &bridge_dir.join(ts_empty),
        &pki.ca_pem,
        &pki.client1_cert_pem,
        &pki.client1_key_pem,
        b"",
        &pki.resp1_pub_pem,
    );
    atomic_swap_k8s_data_symlink(&bridge_dir, ts_empty);
    let hits_before = state.lock().unwrap().total_hits;
    let err = connector
        .get_capabilities()
        .await
        .expect_err("empty signing.key must fail closed");
    assert_fail_closed(err, "EMPTY_CANARY_UNUSED");
    assert_eq!(state.lock().unwrap().total_hits, hits_before);

    // 2. Corrupted signing.key containing canary -> fail-closed, zero canary leak
    let corrupt_canary = "CANARY_CORRUPT_SIGNING_SECRET_M189_DO_NOT_LEAK";
    let ts_corrupt = "..ts_corrupt";
    write_k8s_bundle_snapshot(
        &bridge_dir.join(ts_corrupt),
        &pki.ca_pem,
        &pki.client1_cert_pem,
        &pki.client1_key_pem,
        format!(
            "{}{corrupt_canary}\n{}",
            concat!("-----BEGIN ", "PRIVATE KEY-----\n"),
            concat!("-----END ", "PRIVATE KEY-----\n")
        )
        .as_bytes(),
        &pki.resp1_pub_pem,
    );
    atomic_swap_k8s_data_symlink(&bridge_dir, ts_corrupt);
    let err = connector
        .reload_bridge_materials()
        .expect_err("corrupted signing.key must fail closed");
    assert_fail_closed(err, corrupt_canary);

    // 3. Corrupted second block in dual-PEM dam-response.pub -> fail-closed!
    let ts_bad_dual = "..ts_bad_dual";
    let mut bad_dual_pem = pki.resp1_pub_pem.clone();
    bad_dual_pem.extend_from_slice(
        b"\n-----BEGIN PUBLIC KEY-----\nCORRUPT_CANARY_PUB_M189\n-----END PUBLIC KEY-----\n",
    );
    write_k8s_bundle_snapshot(
        &bridge_dir.join(ts_bad_dual),
        &pki.ca_pem,
        &pki.client1_cert_pem,
        &pki.client1_key_pem,
        &pki.sign1_key_pem,
        &bad_dual_pem,
    );
    atomic_swap_k8s_data_symlink(&bridge_dir, ts_bad_dual);
    let err = connector
        .reload_bridge_materials()
        .expect_err("corrupted block in dam-response.pub must fail closed");
    assert_fail_closed(err, "CORRUPT_CANARY_PUB_M189");

    // 4. Oversized file (> 256 KiB) -> fail-closed!
    let ts_huge = "..ts_huge";
    let huge_pem = vec![b'A'; 256 * 1024 + 1];
    write_k8s_bundle_snapshot(
        &bridge_dir.join(ts_huge),
        &pki.ca_pem,
        &pki.client1_cert_pem,
        &pki.client1_key_pem,
        &huge_pem,
        &pki.resp1_pub_pem,
    );
    atomic_swap_k8s_data_symlink(&bridge_dir, ts_huge);
    let err = connector
        .reload_bridge_materials()
        .expect_err("file > 256 KiB must fail closed");
    assert_fail_closed(err, "HUGE_CANARY_UNUSED");

    // 5. Missing signing.key -> fail-closed!
    let ts_missing = "..ts_missing";
    write_k8s_bundle_snapshot(
        &bridge_dir.join(ts_missing),
        &pki.ca_pem,
        &pki.client1_cert_pem,
        &pki.client1_key_pem,
        &pki.sign1_key_pem,
        &pki.resp1_pub_pem,
    );
    std::fs::remove_file(bridge_dir.join(ts_missing).join("signing.key")).expect("rm signing.key");
    atomic_swap_k8s_data_symlink(&bridge_dir, ts_missing);
    let err = connector
        .reload_bridge_materials()
        .expect_err("missing signing.key must fail closed");
    assert_fail_closed(err, "MISSING_CANARY_UNUSED");

    // 6. Symlink escaping outside bridge_dir (both relative and absolute) -> fail-closed!
    let escaped_key_path = outside_dir.join("escaped-signing.key");
    std::fs::write(&escaped_key_path, &pki.sign2_key_pem).expect("write outside key");

    let ts_escape_abs = "..ts_escape_abs";
    write_k8s_bundle_snapshot(
        &bridge_dir.join(ts_escape_abs),
        &pki.ca_pem,
        &pki.client1_cert_pem,
        &pki.client1_key_pem,
        &pki.sign1_key_pem,
        &pki.resp1_pub_pem,
    );
    std::fs::remove_file(bridge_dir.join(ts_escape_abs).join("signing.key")).expect("rm");
    symlink(
        &escaped_key_path,
        bridge_dir.join(ts_escape_abs).join("signing.key"),
    )
    .expect("abs escape symlink");
    atomic_swap_k8s_data_symlink(&bridge_dir, ts_escape_abs);
    let err = connector
        .reload_bridge_materials()
        .expect_err("absolute symlink escape must fail closed");
    assert_fail_closed(err, "ABS_ESCAPE_CANARY");

    let ts_escape_rel = "..ts_escape_rel";
    write_k8s_bundle_snapshot(
        &bridge_dir.join(ts_escape_rel),
        &pki.ca_pem,
        &pki.client1_cert_pem,
        &pki.client1_key_pem,
        &pki.sign1_key_pem,
        &pki.resp1_pub_pem,
    );
    std::fs::remove_file(bridge_dir.join(ts_escape_rel).join("signing.key")).expect("rm");
    symlink(
        "../../outside/escaped-signing.key",
        bridge_dir.join(ts_escape_rel).join("signing.key"),
    )
    .expect("rel escape symlink");
    atomic_swap_k8s_data_symlink(&bridge_dir, ts_escape_rel);
    let err = connector
        .get_capabilities()
        .await
        .expect_err("relative symlink escape must fail closed");
    assert_fail_closed(err, "REL_ESCAPE_CANARY");
    assert_eq!(state.lock().unwrap().total_hits, hits_before);

    // 7. Traversal `..` in bridge_dir path itself -> fail-closed!
    let traversal_dir = bridge_dir.join("..").join("bridge");
    let cfg_trav = OvptDamConfig::new(
        &url,
        OVPT_DAM_CONTRACT,
        OVPT_DAM_AUDIENCE,
        vec![OVPT_DAM_FORBIDDEN_AUDIENCE_AIFM.to_owned()],
        "unleash-dam-dev",
        Some("dam-resp-dev".to_owned()),
        None,
        None,
        pki.ca_pem.clone(),
        pki.client1_cert_pem.clone(),
        pki.client1_key_pem.clone(),
        pki.sign1_key_pem.clone(),
        pki.resp1_pub_pem.clone(),
        OvptDamEndpointPolicy::LoopbackMtlsHttpsForTest,
        HttpTimeouts::default(),
        Arc::clone(&clock) as Arc<dyn ClockPort>,
    )
    .expect("config")
    .with_bridge_dir(traversal_dir);
    let conn_trav = OvptDamConnector::new(cfg_trav).expect("connector");
    let err_trav = conn_trav
        .reload_bridge_materials()
        .expect_err("bridge_dir containing .. must fail closed");
    assert!(matches!(
        err_trav,
        ConnectorError::InvalidConfiguration { .. }
    ));

    // 8. Restoring valid ..ts1 recovers cleanly!
    atomic_swap_k8s_data_symlink(&bridge_dir, ts1);
    assert!(connector.get_capabilities().await.is_ok());

    handle.abort();
}

// ============================================================================
// Part 3: OpenBao Transit KMS real loopback HTTPS TLS server tests
// ============================================================================

struct MockOpenBaoState {
    expected_role: String,
    accepted_jwt: String,
    active_token: String,
    token_counter: u32,
    login_count: usize,
    total_hits: usize,
    force_bad_ciphertext_prefix: bool,
    force_leaky_error_status: Option<u16>,
    revoke_next_transit_call: bool,
}

async fn start_mock_openbao_https_server(
    pki: &RotationPki,
    state: Arc<Mutex<MockOpenBaoState>>,
) -> (String, tokio::task::JoinHandle<()>) {
    let provider = Arc::new(tokio_rustls::rustls::crypto::aws_lc_rs::default_provider());
    let server_certs: Vec<CertificateDer<'static>> =
        CertificateDer::pem_slice_iter(&pki.server_cert_pem)
            .collect::<Result<Vec<_>, _>>()
            .expect("server certs");
    let server_key = PrivateKeyDer::from_pem_slice(&pki.server_key_pem).expect("server key");
    let mut tls_cfg = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13, &TLS12])
        .expect("tls versions")
        .with_no_client_auth()
        .with_single_cert(server_certs, server_key)
        .expect("single cert");
    tls_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    let acceptor = TlsAcceptor::from(Arc::new(tls_cfg));

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");

    let handle = tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let acc = acceptor.clone();
            let st = Arc::clone(&state);
            tokio::spawn(async move {
                let Ok(mut tls) = acc.accept(tcp).await else {
                    return;
                };
                let Some(req) = read_http_request(&mut tls).await else {
                    return;
                };

                let (status, resp_json) = {
                    let mut guard = st.lock().expect("lock");
                    guard.total_hits += 1;

                    let body_val: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);

                    if req.method == "POST" && req.path == "/v1/auth/kubernetes/login" {
                        let role = body_val["role"].as_str().unwrap_or("");
                        let jwt = body_val["jwt"].as_str().unwrap_or("");
                        if role == guard.expected_role && jwt == guard.accepted_jwt {
                            guard.login_count += 1;
                            guard.token_counter += 1;
                            let tok = format!("hvs.CANARY_VAULT_TOKEN_{}", guard.token_counter);
                            guard.active_token.clone_from(&tok);
                            (
                                200,
                                json!({
                                    "auth": {
                                        "client_token": tok,
                                        "lease_duration": 3600,
                                        "renewable": true
                                    }
                                }),
                            )
                        } else {
                            (
                                403,
                                json!({"errors": [format!("invalid k8s jwt {jwt} for role {role}")]}),
                            )
                        }
                    } else if let Some(err_status) = guard.force_leaky_error_status.take() {
                        let tok = req
                            .headers
                            .get("x-vault-token")
                            .cloned()
                            .unwrap_or_default();
                        let raw_body = String::from_utf8_lossy(&req.body).into_owned();
                        (
                            err_status,
                            json!({"errors": [format!("LEAKY_SERVER token={tok} body={raw_body}")]}),
                        )
                    } else {
                        let token = req.headers.get("x-vault-token").map(String::as_str);
                        if guard.revoke_next_transit_call {
                            guard.revoke_next_transit_call = false;
                            (403, json!({"errors": ["permission denied: token revoked"]}))
                        } else if token != Some(guard.active_token.as_str()) {
                            (403, json!({"errors": ["permission denied"]}))
                        } else if req.method == "POST"
                            && req.path.starts_with("/v1/transit/encrypt/")
                        {
                            let pt_b64 = body_val["plaintext"].as_str().unwrap_or("");
                            let ctx_b64 = body_val["context"].as_str().unwrap_or("");
                            let inner = STANDARD.encode(format!("{ctx_b64}|{pt_b64}"));
                            let ct = if guard.force_bad_ciphertext_prefix {
                                format!("broken-prefix:{inner}")
                            } else {
                                format!("vault:v1:{inner}")
                            };
                            (200, json!({"data": {"ciphertext": ct, "key_version": 1}}))
                        } else if req.method == "POST"
                            && req.path.starts_with("/v1/transit/decrypt/")
                        {
                            let ct = body_val["ciphertext"].as_str().unwrap_or("");
                            let req_ctx = body_val["context"].as_str().unwrap_or("");
                            let payload_b64 = ct
                                .strip_prefix("vault:v1:")
                                .or_else(|| ct.strip_prefix("vault:v2:"))
                                .unwrap_or("");
                            let decoded = STANDARD
                                .decode(payload_b64)
                                .ok()
                                .and_then(|b| String::from_utf8(b).ok());
                            if let Some(combined) = decoded
                                && let Some((saved_ctx, saved_pt_b64)) = combined.split_once('|')
                                && saved_ctx == req_ctx
                            {
                                (200, json!({"data": {"plaintext": saved_pt_b64}}))
                            } else {
                                (400, json!({"errors": ["decryption failed"]}))
                            }
                        } else if req.method == "POST"
                            && req.path.starts_with("/v1/transit/rewrap/")
                        {
                            let ct = body_val["ciphertext"].as_str().unwrap_or("");
                            let req_ctx = body_val["context"].as_str().unwrap_or("");
                            let payload_b64 = ct
                                .strip_prefix("vault:v1:")
                                .or_else(|| ct.strip_prefix("vault:v2:"))
                                .unwrap_or("");
                            let decoded = STANDARD
                                .decode(payload_b64)
                                .ok()
                                .and_then(|b| String::from_utf8(b).ok());
                            if let Some(combined) = decoded
                                && let Some((saved_ctx, _)) = combined.split_once('|')
                                && saved_ctx == req_ctx
                            {
                                let new_ct = if guard.force_bad_ciphertext_prefix {
                                    format!("not-vault:{payload_b64}")
                                } else {
                                    format!("vault:v2:{payload_b64}")
                                };
                                (
                                    200,
                                    json!({"data": {"ciphertext": new_ct, "key_version": 2}}),
                                )
                            } else {
                                (400, json!({"errors": ["rewrap failed"]}))
                            }
                        } else {
                            (404, json!({"errors": ["not found"]}))
                        }
                    }
                };

                let body_bytes = serde_json::to_vec(&resp_json).expect("serialize");
                let raw = format!(
                    "HTTP/1.1 {status} OK\r\n\
                     content-type: application/json\r\n\
                     content-length: {}\r\n\
                     connection: close\r\n\r\n",
                    body_bytes.len()
                );
                let _ = tls.write_all(raw.as_bytes()).await;
                let _ = tls.write_all(&body_bytes).await;
                let _ = tls.shutdown().await;
            });
        }
    });

    (format!("https://127.0.0.1:{}", addr.port()), handle)
}

#[tokio::test]
async fn t_m189_openbao_transit_opt_in_https_k8s_auth_crypto_and_zero_leak() {
    let pki = generate_rotation_pki();
    let tmp = tempfile::tempdir().expect("tempdir");

    let ca_file = tmp.path().join("openbao-ca.crt");
    std::fs::write(&ca_file, &pki.ca_pem).expect("write ca file");

    let jwt_v1 = "eyJhbGciOiJSUzI1NiJ9.CANARY_SA_JWT_V1_SECRET.sig1";
    let jwt_v2 = "eyJhbGciOiJSUzI1NiJ9.CANARY_SA_JWT_V2_SECRET.sig2";
    let sa_token_file = tmp.path().join("sa-token");
    std::fs::write(&sa_token_file, jwt_v1).expect("write sa jwt v1");

    // 1. Opt-in from_lookup returns Ok(None) when OPENBAO_TRANSIT_ADDR is unset or blank
    let disabled = OpenBaoTransitConfig::from_lookup(|_| None).expect("opt-in disabled");
    assert!(disabled.is_none());
    let blank = OpenBaoTransitConfig::from_lookup(|k| {
        if k == "OPENBAO_TRANSIT_ADDR" {
            Some("   ".to_owned())
        } else {
            None
        }
    })
    .expect("blank addr treated as disabled");
    assert!(blank.is_none());

    // Opt-in from_lookup succeeds with valid cluster env
    let cluster_cfg = OpenBaoTransitConfig::from_lookup(|k| match k {
        "OPENBAO_TRANSIT_ADDR" => Some("https://openbao.openbao.svc.cluster.local:8200".to_owned()),
        "OPENBAO_TRANSIT_KEY" => Some("dev-unleash-kek".to_owned()),
        "OPENBAO_TRANSIT_ROLE" => Some("transit-unleash-cloud".to_owned()),
        "OPENBAO_TRANSIT_SA_TOKEN_FILE" => Some(sa_token_file.to_string_lossy().into_owned()),
        "OPENBAO_TRANSIT_CA_FILE" => Some(ca_file.to_string_lossy().into_owned()),
        _ => None,
    })
    .expect("valid cluster opt-in")
    .expect("Some(config)");
    assert_eq!(cluster_cfg.key_name(), "dev-unleash-kek");
    assert_eq!(cluster_cfg.k8s_role(), Some("transit-unleash-cloud"));

    // Validation rejections: HTTP non-HTTPS, IMDS, localhost, invalid key_name
    for bad_addr in [
        "http://openbao.openbao.svc.cluster.local:8200",
        "http://127.0.0.1:8200",
        "https://169.254.169.254:8200",
        "https://localhost:8200",
        "https://user:pass@openbao.openbao.svc.cluster.local:8200",
    ] {
        let res = OpenBaoTransitConfig::with_kubernetes_auth(
            bad_addr,
            "dev-unleash-kek",
            "transit-unleash-cloud",
            &sa_token_file,
            pki.ca_pem.clone(),
            OvptDamEndpointPolicy::ClusterMtlsHttps,
            HttpTimeouts::default(),
        );
        assert!(res.is_err(), "must reject endpoint {bad_addr}");
    }
    // Even in loopback test policy, plain http:// MUST be rejected!
    assert!(
        OpenBaoTransitConfig::with_kubernetes_auth(
            "http://127.0.0.1:8200",
            "dev-unleash-kek",
            "transit-unleash-cloud",
            &sa_token_file,
            pki.ca_pem.clone(),
            OvptDamEndpointPolicy::LoopbackMtlsHttpsForTest,
            HttpTimeouts::default(),
        )
        .is_err()
    );
    for bad_key in [
        "",
        "-leading-dash",
        "UpperCase-kek",
        "bad_underscore",
        "bad/slash",
        "../escape",
        &"a".repeat(65),
    ] {
        let res = OpenBaoTransitConfig::with_kubernetes_auth(
            "https://127.0.0.1:8200",
            bad_key,
            "transit-unleash-airgap",
            &sa_token_file,
            pki.ca_pem.clone(),
            OvptDamEndpointPolicy::LoopbackMtlsHttpsForTest,
            HttpTimeouts::default(),
        );
        assert!(res.is_err(), "must reject key_name {bad_key:?}");
    }

    // 2. Start real HTTPS TLS loopback OpenBao mock server
    let state = Arc::new(Mutex::new(MockOpenBaoState {
        expected_role: "transit-unleash-airgap".to_owned(),
        accepted_jwt: jwt_v1.to_owned(),
        active_token: String::new(),
        token_counter: 0,
        login_count: 0,
        total_hits: 0,
        force_bad_ciphertext_prefix: false,
        force_leaky_error_status: None,
        revoke_next_transit_call: false,
    }));
    let (url, handle) = start_mock_openbao_https_server(&pki, Arc::clone(&state)).await;

    // Wrong CA MUST fail TLS verification fail-closed (tls_certs_only)!
    let wrong_ca_cfg = OpenBaoTransitConfig::with_kubernetes_auth(
        &url,
        "qa-unleash-kek",
        "transit-unleash-airgap",
        &sa_token_file,
        pki.other_ca_pem.clone(),
        OvptDamEndpointPolicy::LoopbackMtlsHttpsForTest,
        HttpTimeouts::default(),
    )
    .expect("syntactically valid other CA");
    let wrong_ca_client = OpenBaoTransitClient::new(wrong_ca_cfg).expect("client");
    assert!(wrong_ca_client.login_kubernetes().await.is_err());

    // Valid client with Kubernetes Auth
    let cfg = OpenBaoTransitConfig::with_kubernetes_auth(
        &url,
        "qa-unleash-kek",
        "transit-unleash-airgap",
        &sa_token_file,
        pki.ca_pem.clone(),
        OvptDamEndpointPolicy::LoopbackMtlsHttpsForTest,
        HttpTimeouts::default(),
    )
    .expect("valid loopback transit config");
    let client = OpenBaoTransitClient::new(cfg).expect("valid transit client");

    // 3. Encrypt + Decrypt + Rewrap with context AAD (auto K8s login with JWT v1)
    let plaintext_canary = b"CANARY_DEK_PLAINTEXT_TOP_SECRET_M189_32B";
    let context = b"tenant:ovpt-qa:purpose:sqlite-dek";

    let ct_v1 = client
        .encrypt(plaintext_canary, Some(context))
        .await
        .expect("encrypt PASS");
    assert!(ct_v1.starts_with("vault:v1:"));
    assert_eq!(state.lock().unwrap().login_count, 1);

    let decrypted_v1 = client
        .decrypt(&ct_v1, Some(context))
        .await
        .expect("decrypt PASS");
    assert_eq!(decrypted_v1.as_slice(), plaintext_canary);
    // Token was cached -> no redundant login
    assert_eq!(state.lock().unwrap().login_count, 1);

    let ct_v2 = client
        .rewrap(&ct_v1, Some(context))
        .await
        .expect("rewrap PASS");
    assert!(ct_v2.starts_with("vault:v2:"));

    let decrypted_v2 = client
        .decrypt(&ct_v2, Some(context))
        .await
        .expect("decrypt rewrapped PASS");
    assert_eq!(decrypted_v2.as_slice(), plaintext_canary);

    // 4. Hot-reload of K8s SA JWT on token revocation (403 -> reloads jwt_v2 from sa_token_file!)
    std::fs::write(&sa_token_file, jwt_v2).expect("rotate sa jwt to v2");
    {
        let mut g = state.lock().unwrap();
        g.accepted_jwt = jwt_v2.to_owned();
        g.revoke_next_transit_call = true;
    }
    let decrypted_after_rotate = client
        .decrypt(&ct_v2, Some(context))
        .await
        .expect("auto re-login with hot-reloaded JWT v2 PASS");
    assert_eq!(decrypted_after_rotate.as_slice(), plaintext_canary);
    assert_eq!(state.lock().unwrap().login_count, 2);

    // 5. Fail-closed invalid ciphertext locally (0 HTTP hits!)
    let hits_before = state.lock().unwrap().total_hits;
    for bad_ct in [
        "",
        "not-vault:abc",
        "vault:v0:abc",
        "vault:v1:",
        "vault:bad",
    ] {
        assert!(
            client.decrypt(bad_ct, None).await.is_err(),
            "decrypt must reject {bad_ct:?}"
        );
        assert!(
            client.rewrap(bad_ct, None).await.is_err(),
            "rewrap must reject {bad_ct:?}"
        );
    }
    assert_eq!(
        state.lock().unwrap().total_hits,
        hits_before,
        "invalid ciphertext must fail closed before network"
    );

    // Server returning ciphertext without vault:v prefix MUST fail closed!
    state.lock().unwrap().force_bad_ciphertext_prefix = true;
    let err_bad_ct = client
        .encrypt(plaintext_canary, None)
        .await
        .expect_err("non-vault:v ciphertext from server must fail closed");
    assert!(matches!(
        err_bad_ct,
        ConnectorError::ContractViolation { .. }
    ));
    state.lock().unwrap().force_bad_ciphertext_prefix = false;

    // 6. Zero leakage in Debug, Display and ConnectorError (including static token & leaky server errors!)
    let static_canary = "test-transit-token-CANARY_STATIC_M189";
    let static_cfg = OpenBaoTransitConfig::with_static_token(
        &url,
        "prod-unleash-kek",
        Zeroizing::new(static_canary.to_owned()),
        pki.ca_pem.clone(),
        OvptDamEndpointPolicy::LoopbackMtlsHttpsForTest,
        HttpTimeouts::default(),
    )
    .expect("valid static config");
    let static_client = OpenBaoTransitClient::new(static_cfg.clone()).expect("static client");

    let rendered_views = [
        format!("{static_cfg:?}"),
        format!("{static_cfg}"),
        format!("{static_client:?}"),
        format!("{static_client}"),
        format!("{client:?}"),
        format!("{client}"),
    ];
    for view in &rendered_views {
        assert!(view.contains("[REDACTED]"), "missing [REDACTED] in {view}");
        assert!(!view.contains(static_canary), "static token leaked");
        assert!(!view.contains("CANARY_VAULT_TOKEN"), "vault token leaked");
        assert!(!view.contains("CANARY_SA_JWT"), "SA JWT leaked");
        assert!(!view.contains("BEGIN CERTIFICATE"), "CA PEM leaked");
    }

    // Server echoing token + base64 plaintext in HTTP 400 error body MUST NOT leak into ConnectorError!
    state.lock().unwrap().force_leaky_error_status = Some(400);
    let err_leaky = static_client
        .encrypt(plaintext_canary, None)
        .await
        .expect_err("HTTP 400 error expected");
    let pt_b64 = STANDARD.encode(plaintext_canary);
    let err_dbg = format!("{err_leaky:?}");
    let err_disp = format!("{err_leaky}");
    for rendered in [&err_dbg, &err_disp] {
        assert!(
            !rendered.contains(static_canary),
            "static token leaked in error: {rendered}"
        );
        assert!(
            !rendered.contains(&pt_b64),
            "plaintext base64 leaked in error: {rendered}"
        );
        assert!(
            !rendered.contains("CANARY_DEK_PLAINTEXT"),
            "plaintext leaked in error: {rendered}"
        );
        assert!(
            !rendered.contains("LEAKY_SERVER"),
            "raw server body leaked in error: {rendered}"
        );
    }

    handle.abort();
}

// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration OIDC complet (Authorization Code + PKCE S256 + JWKS cryptographique réel,
//! `ADR-27`, `REQ-SEC-001`, `REQ-SEC-002`, `INV-052`).
//!
//! Déploie un vrai fournisseur OIDC HTTPS local (`tokio-rustls` + CA éphémère) servant :
//! - `/.well-known/openid-configuration`
//! - `/jwks.json` (clés réelles `EdDSA` Ed25519, `ES256` P-256 et `RS256` RSA-2048)
//! - `/token` (vérification réelle PKCE S256 + `client_secret`, signature réelle `id_token` + `access_token`)
//!
//! Valide le flux nominal complet (`/oidc/login` -> 302 -> `/oidc/callback` -> cookie
//! `__Host-unleash_session` -> API avec `X-Unleash-CSRF` -> `/auth/logout` avec `end_session_url`)
//! ainsi que tous les cas négatifs (signature invalide, `alg: none`, `nonce`/`state`/rejeu/`iss`/
//! `aud`/`exp`, `allowed_roles`, `allowed_subjects` et canaris secrets absents).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines,
    clippy::similar_names
)]

mod common;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt as _, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use ring::rand::SystemRandom;
use ring::rsa;
use ring::signature::{
    ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, Ed25519KeyPair, KeyPair as _, RSA_PKCS1_SHA256,
};
use rustls_pki_types::pem::PemObject as _;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;
use unleash_domain::StreamId;
use unleash_testkit::local_test_dir;
use unleash_web::{
    AuthMode, OidcAuthConfig, SECURE_OIDC_TX_COOKIE_NAME, SECURE_SESSION_COOKIE_NAME,
    WebAuthConfig, WebAuthStatus, WebConfig, WebLogoutResult, WebServerOptions, WebTlsConfig,
};
use url::Url;
use uuid::Uuid;

use common::{
    FixtureDaemon, RunningWebServer, TestPki, TracingCapture, extract_set_cookie_pair, recv_json,
    with_json,
};

#[derive(Clone, Copy)]
enum SigningAlg {
    EdDsa,
    Es256,
    Rs256,
    AlgNone,
    RogueEdDsa,
}

#[derive(Clone)]
enum ClaimOverride {
    Default,
    Omit,
    Set(Value),
}

#[derive(Clone)]
struct TokenBehavior {
    alg: SigningAlg,
    id_crit: Option<Vec<String>>,
    override_iss: Option<String>,
    override_aud: Option<Value>,
    override_azp: ClaimOverride,
    override_nonce: Option<String>,
    override_exp: Option<i64>,
    override_iat: ClaimOverride,
    sub: String,
    name: Option<String>,
    preferred_username: Option<String>,
    email: Option<String>,
    email_verified: Option<Value>,
    id_roles: Vec<String>,
    access_sub: Option<String>,
    access_nbf: Option<Value>,
    access_realm_roles: Vec<String>,
    access_client_roles: Vec<String>,
    extra_id_claims: serde_json::Map<String, Value>,
}

impl Default for TokenBehavior {
    fn default() -> Self {
        Self {
            alg: SigningAlg::EdDsa,
            id_crit: None,
            override_iss: None,
            override_aud: None,
            override_azp: ClaimOverride::Default,
            override_nonce: None,
            override_exp: None,
            override_iat: ClaimOverride::Default,
            sub: String::from("user-42"),
            name: None,
            preferred_username: None,
            email: Some(String::from("operator@example.com")),
            email_verified: Some(json!(true)),
            id_roles: Vec::new(),
            access_sub: None,
            access_nbf: None,
            access_realm_roles: vec![String::from("unleash-operator")],
            access_client_roles: Vec::new(),
            extra_id_claims: serde_json::Map::new(),
        }
    }
}

struct IssuedAuthCode {
    nonce: String,
    code_challenge: String,
    redirect_uri: String,
}

struct OidcIdpState {
    issuer: String,
    expected_client_id: String,
    expected_client_secret: Mutex<String>,
    rng: SystemRandom,
    ed_key: Ed25519KeyPair,
    rogue_ed_key: Ed25519KeyPair,
    ec_key: EcdsaKeyPair,
    rsa_key: rsa::KeyPair,
    jwks_json: Value,
    codes: Mutex<HashMap<String, IssuedAuthCode>>,
    behavior: Mutex<TokenBehavior>,
    last_id_token: Mutex<Option<String>>,
    last_access_token: Mutex<Option<String>>,
    token_exchange_calls: AtomicUsize,
    advertise_iss_param_supported: AtomicBool,
}

struct LocalHttpsIdp {
    addr: SocketAddr,
    issuer: String,
    state: Arc<OidcIdpState>,
    task: JoinHandle<()>,
}

impl Drop for LocalHttpsIdp {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl LocalHttpsIdp {
    async fn start(pki: &TestPki, client_id: &str, client_secret: &str) -> Self {
        let rng = SystemRandom::new();
        let ed_pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("ed25519 keygen");
        let ed_key = Ed25519KeyPair::from_pkcs8(ed_pkcs8.as_ref()).expect("ed25519 parse");
        let rogue_pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("rogue ed25519");
        let rogue_ed_key =
            Ed25519KeyPair::from_pkcs8(rogue_pkcs8.as_ref()).expect("rogue ed25519 parse");

        let ec_pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
            .expect("ec keygen");
        let ec_key =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, ec_pkcs8.as_ref(), &rng)
                .expect("ec parse");

        let rsa_key = generate_rsa_2048_keypair();

        // Construire le JWKS public exposant les 3 clés légitimes (jamais rogue_ed_key !)
        let ed_x = URL_SAFE_NO_PAD.encode(ed_key.public_key().as_ref());
        let ec_pub = ec_key.public_key().as_ref();
        assert_eq!(ec_pub.len(), 65);
        assert_eq!(ec_pub[0], 0x04);
        let ec_x = URL_SAFE_NO_PAD.encode(&ec_pub[1..33]);
        let ec_y = URL_SAFE_NO_PAD.encode(&ec_pub[33..65]);
        let rsa_pub = rsa::PublicKeyComponents::<Vec<u8>>::from(rsa_key.public());
        let rsa_n = URL_SAFE_NO_PAD.encode(&rsa_pub.n);
        let rsa_e = URL_SAFE_NO_PAD.encode(&rsa_pub.e);

        let jwks_json = json!({
            "keys": [
                {
                    "kty": "OKP",
                    "crv": "Ed25519",
                    "use": "sig",
                    "alg": "EdDSA",
                    "kid": "kid-ed25519",
                    "x": ed_x
                },
                {
                    "kty": "EC",
                    "crv": "P-256",
                    "use": "sig",
                    "alg": "ES256",
                    "kid": "kid-es256",
                    "x": ec_x,
                    "y": ec_y
                },
                {
                    "kty": "RSA",
                    "use": "sig",
                    "alg": "RS256",
                    "kid": "kid-rs256",
                    "n": rsa_n,
                    "e": rsa_e
                }
            ]
        });

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind idp");
        let addr = listener.local_addr().expect("idp addr");
        let issuer = format!("https://{addr}/realms/test");

        let certs: Vec<CertificateDer<'static>> =
            CertificateDer::pem_slice_iter(&pki.server_cert_pem)
                .collect::<Result<Vec<_>, _>>()
                .expect("idp cert");
        let key = PrivateKeyDer::from_pem_slice(&pki.server_key_pem).expect("idp key");
        let provider = Arc::new(tokio_rustls::rustls::crypto::aws_lc_rs::default_provider());
        let tls_cfg = tokio_rustls::rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("tls versions")
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .expect("tls cert");
        let acceptor = TlsAcceptor::from(Arc::new(tls_cfg));

        let state = Arc::new(OidcIdpState {
            issuer: issuer.clone(),
            expected_client_id: client_id.to_owned(),
            expected_client_secret: Mutex::new(client_secret.to_owned()),
            rng,
            ed_key,
            rogue_ed_key,
            ec_key,
            rsa_key,
            jwks_json,
            codes: Mutex::new(HashMap::new()),
            behavior: Mutex::new(TokenBehavior::default()),
            last_id_token: Mutex::new(None),
            last_access_token: Mutex::new(None),
            token_exchange_calls: AtomicUsize::new(0),
            advertise_iss_param_supported: AtomicBool::new(false),
        });

        let bg = Arc::clone(&state);
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let acc = acceptor.clone();
                let st = Arc::clone(&bg);
                tokio::spawn(async move {
                    let Ok(tls) = acc.accept(stream).await else {
                        return;
                    };
                    let io = TokioIo::new(tls);
                    let svc = service_fn(move |req: Request<Incoming>| {
                        let s = Arc::clone(&st);
                        async move { Ok::<_, std::convert::Infallible>(handle_idp(req, s).await) }
                    });
                    let _ = http1::Builder::new().serve_connection(io, svc).await;
                });
            }
        });

        Self {
            addr,
            issuer,
            state,
            task,
        }
    }

    fn set_behavior(&self, b: TokenBehavior) {
        *self.state.behavior.lock().expect("lock") = b;
    }

    fn set_expected_client_secret(&self, secret: &str) {
        secret.clone_into(
            &mut self
                .state
                .expected_client_secret
                .lock()
                .expect("secret lock"),
        );
    }

    fn mint_authorization_code(&self, authorize_url: &str) -> (String, String) {
        let parsed = Url::parse(authorize_url).expect("parse authorize url");
        let params: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
        assert_eq!(
            params.get("response_type").map(String::as_str),
            Some("code")
        );
        assert_eq!(
            params.get("code_challenge_method").map(String::as_str),
            Some("S256")
        );
        let state = params.get("state").expect("state").clone();
        let nonce = params.get("nonce").expect("nonce").clone();
        let code_challenge = params
            .get("code_challenge")
            .expect("code_challenge")
            .clone();
        let redirect_uri = params.get("redirect_uri").expect("redirect_uri").clone();

        let code = format!("auth-code-{}", uuid::Uuid::new_v4());
        self.state.codes.lock().expect("lock").insert(
            code.clone(),
            IssuedAuthCode {
                nonce,
                code_challenge,
                redirect_uri,
            },
        );
        (code, state)
    }
}

fn generate_rsa_2048_keypair() -> rsa::KeyPair {
    let dir = local_test_dir("oidc-rsa-key").expect("temp dir");
    let pem_path = dir.path().join("rsa2048.pem");
    let der_path = dir.path().join("rsa2048.pk8.der");
    let openssl = if Path::new("/usr/bin/openssl").is_file() {
        "/usr/bin/openssl"
    } else {
        "openssl"
    };
    let out1 = Command::new(openssl)
        .args([
            "genpkey",
            "-algorithm",
            "RSA",
            "-pkeyopt",
            "rsa_keygen_bits:2048",
            "-out",
            pem_path.to_str().expect("pem path"),
        ])
        .output()
        .expect("openssl genpkey rsa");
    assert!(
        out1.status.success(),
        "openssl genpkey rsa failed: {}",
        String::from_utf8_lossy(&out1.stderr)
    );
    let out2 = Command::new(openssl)
        .args([
            "pkcs8",
            "-topk8",
            "-nocrypt",
            "-in",
            pem_path.to_str().expect("pem path"),
            "-outform",
            "DER",
            "-out",
            der_path.to_str().expect("der path"),
        ])
        .output()
        .expect("openssl pkcs8 rsa");
    assert!(
        out2.status.success(),
        "openssl pkcs8 rsa failed: {}",
        String::from_utf8_lossy(&out2.stderr)
    );
    let der = std::fs::read(&der_path).expect("read rsa pkcs8 der");
    rsa::KeyPair::from_pkcs8(&der).expect("ring rsa keypair from pkcs8")
}

fn sign_jwt(
    state: &OidcIdpState,
    alg: SigningAlg,
    claims: &Value,
    crit: Option<&[String]>,
) -> String {
    let (alg_str, kid) = match alg {
        SigningAlg::EdDsa | SigningAlg::RogueEdDsa => ("EdDSA", Some("kid-ed25519")),
        SigningAlg::Es256 => ("ES256", Some("kid-es256")),
        SigningAlg::Rs256 => ("RS256", Some("kid-rs256")),
        SigningAlg::AlgNone => ("none", None),
    };
    let mut header = match kid {
        Some(k) => json!({ "typ": "JWT", "alg": alg_str, "kid": k }),
        None => json!({ "typ": "JWT", "alg": alg_str }),
    };
    if let Some(crit_list) = crit {
        header["crit"] = json!(crit_list);
    }
    let h_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header).expect("hdr"));
    let p_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims).expect("claims"));
    let signing_input = format!("{h_b64}.{p_b64}");

    let sig_bytes: Vec<u8> = match alg {
        SigningAlg::EdDsa => state
            .ed_key
            .sign(signing_input.as_bytes())
            .as_ref()
            .to_vec(),
        SigningAlg::RogueEdDsa => state
            .rogue_ed_key
            .sign(signing_input.as_bytes())
            .as_ref()
            .to_vec(),
        SigningAlg::Es256 => state
            .ec_key
            .sign(&state.rng, signing_input.as_bytes())
            .expect("es256 sign")
            .as_ref()
            .to_vec(),
        SigningAlg::Rs256 => {
            let mut sig = vec![0u8; state.rsa_key.public().modulus_len()];
            state
                .rsa_key
                .sign(
                    &RSA_PKCS1_SHA256,
                    &state.rng,
                    signing_input.as_bytes(),
                    &mut sig,
                )
                .expect("rs256 sign");
            sig
        }
        SigningAlg::AlgNone => b"unsigned".to_vec(),
    };
    let s_b64 = URL_SAFE_NO_PAD.encode(sig_bytes);
    format!("{signing_input}.{s_b64}")
}

fn idp_json(status: StatusCode, val: &Value) -> Response<Full<Bytes>> {
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(
            serde_json::to_vec(val).expect("json"),
        )))
        .expect("resp")
}

async fn handle_idp(req: Request<Incoming>, state: Arc<OidcIdpState>) -> Response<Full<Bytes>> {
    let method = req.method().clone();
    let path = req.uri().path().to_owned();

    match (method, path.as_str()) {
        (Method::GET, "/realms/test/.well-known/openid-configuration") => {
            let base = &state.issuer;
            let mut doc = json!({
                "issuer": base,
                "authorization_endpoint": format!("{base}/protocol/openid-connect/auth"),
                "token_endpoint": format!("{base}/protocol/openid-connect/token"),
                "jwks_uri": format!("{base}/protocol/openid-connect/certs"),
                "end_session_endpoint": format!("{base}/protocol/openid-connect/logout")
            });
            if state.advertise_iss_param_supported.load(Ordering::Relaxed) {
                doc["authorization_response_iss_parameter_supported"] = json!(true);
            }
            idp_json(StatusCode::OK, &doc)
        }
        (Method::GET, "/realms/test/protocol/openid-connect/certs") => {
            idp_json(StatusCode::OK, &state.jwks_json)
        }
        (Method::POST, "/realms/test/protocol/openid-connect/token") => {
            state.token_exchange_calls.fetch_add(1, Ordering::Relaxed);
            let bytes = req
                .into_body()
                .collect()
                .await
                .expect("read body")
                .to_bytes();
            let form: HashMap<String, String> =
                url::form_urlencoded::parse(&bytes).into_owned().collect();

            let expected_secret = state
                .expected_client_secret
                .lock()
                .expect("secret lock")
                .clone();
            if form.get("grant_type").map(String::as_str) != Some("authorization_code")
                || form.get("client_id").map(String::as_str)
                    != Some(state.expected_client_id.as_str())
                || form.get("client_secret").map(String::as_str) != Some(expected_secret.as_str())
            {
                return idp_json(
                    StatusCode::UNAUTHORIZED,
                    &json!({ "error": "invalid_client" }),
                );
            }

            let Some(code) = form.get("code") else {
                return idp_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "invalid_grant" }),
                );
            };
            let Some(issued) = state.codes.lock().expect("lock").remove(code) else {
                return idp_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "invalid_grant" }),
                );
            };

            // Vérification réelle PKCE S256
            let Some(verifier) = form.get("code_verifier") else {
                return idp_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "invalid_grant" }),
                );
            };
            let mut h = Sha256::new();
            h.update(verifier.as_bytes());
            let computed_challenge = URL_SAFE_NO_PAD.encode(h.finalize());
            if computed_challenge != issued.code_challenge
                || form.get("redirect_uri").map(String::as_str)
                    != Some(issued.redirect_uri.as_str())
            {
                return idp_json(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "invalid_pkce_verifier" }),
                );
            }

            let behavior = state.behavior.lock().expect("lock").clone();
            let now = i64::try_from(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .expect("time")
                    .as_secs(),
            )
            .expect("i64");
            let exp = behavior.override_exp.unwrap_or(now + 300);
            let iss = behavior
                .override_iss
                .unwrap_or_else(|| state.issuer.clone());
            let aud = behavior
                .override_aud
                .unwrap_or_else(|| json!(state.expected_client_id));
            let nonce = behavior.override_nonce.unwrap_or(issued.nonce);

            let mut id_claims = json!({
                "iss": iss,
                "sub": behavior.sub,
                "aud": aud,
                "exp": exp,
                "nonce": nonce,
                "roles": behavior.id_roles,
            });
            match &behavior.override_azp {
                ClaimOverride::Default => {
                    id_claims["azp"] = json!(state.expected_client_id);
                }
                ClaimOverride::Set(val) => {
                    id_claims["azp"] = val.clone();
                }
                ClaimOverride::Omit => {}
            }
            match &behavior.override_iat {
                ClaimOverride::Default => {
                    id_claims["iat"] = json!(now);
                }
                ClaimOverride::Set(val) => {
                    id_claims["iat"] = val.clone();
                }
                ClaimOverride::Omit => {}
            }
            if let Some(ref full_name) = behavior.name {
                id_claims["name"] = json!(full_name);
            }
            if let Some(ref pref) = behavior.preferred_username {
                id_claims["preferred_username"] = json!(pref);
            }
            if let Some(ref em) = behavior.email {
                id_claims["email"] = json!(em);
                if let Some(ref verified_val) = behavior.email_verified {
                    id_claims["email_verified"] = verified_val.clone();
                }
            }
            if let Some(obj) = id_claims.as_object_mut() {
                for (k, v) in &behavior.extra_id_claims {
                    obj.insert(k.clone(), v.clone());
                }
            }

            let access_sub = behavior
                .access_sub
                .clone()
                .unwrap_or_else(|| behavior.sub.clone());
            let mut access_claims = json!({
                "iss": state.issuer,
                "sub": access_sub,
                "aud": "account",
                "azp": state.expected_client_id,
                "exp": now + 300,
                "realm_access": { "roles": behavior.access_realm_roles },
                "resource_access": {
                    &state.expected_client_id: { "roles": behavior.access_client_roles }
                }
            });
            if let Some(ref nbf_val) = behavior.access_nbf {
                access_claims["nbf"] = nbf_val.clone();
            }

            let id_token = sign_jwt(
                &state,
                behavior.alg,
                &id_claims,
                behavior.id_crit.as_deref(),
            );
            let access_alg = match behavior.alg {
                SigningAlg::AlgNone | SigningAlg::RogueEdDsa => SigningAlg::EdDsa,
                other => other,
            };
            let access_token = sign_jwt(&state, access_alg, &access_claims, None);
            *state.last_id_token.lock().expect("lock") = Some(id_token.clone());
            *state.last_access_token.lock().expect("lock") = Some(access_token.clone());

            idp_json(
                StatusCode::OK,
                &json!({
                    "access_token": access_token,
                    "id_token": id_token,
                    "token_type": "Bearer",
                    "expires_in": 300
                }),
            )
        }
        _ => idp_json(StatusCode::NOT_FOUND, &json!({ "error": "not_found" })),
    }
}

async fn run_oidc_login_and_callback(
    client: &reqwest::Client,
    web_base: &str,
    idp: &LocalHttpsIdp,
) -> (reqwest::Response, String, String, String) {
    let login_resp = client
        .get(format!("{web_base}/api/v1/auth/oidc/login"))
        .send()
        .await
        .expect("GET oidc/login");
    assert_eq!(login_resp.status(), 302);
    let (tx_cookie_val, raw_tx_cookie) =
        extract_set_cookie_pair(&login_resp, SECURE_OIDC_TX_COOKIE_NAME)
            .expect("cookie liaison OIDC présent");
    assert!(raw_tx_cookie.contains("HttpOnly"));
    assert!(raw_tx_cookie.contains("Secure"));
    assert!(raw_tx_cookie.contains("SameSite=Lax"));
    assert!(raw_tx_cookie.contains("Path=/;"));
    assert!(!raw_tx_cookie.contains("Domain="));

    let location = login_resp
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .expect("Location redirect")
        .to_owned();
    let (code, state) = idp.mint_authorization_code(&location);

    let cb_resp = client
        .get(format!(
            "{web_base}/api/v1/auth/oidc/callback?code={code}&state={state}"
        ))
        .header(
            "cookie",
            format!("{SECURE_OIDC_TX_COOKIE_NAME}={tx_cookie_val}"),
        )
        .send()
        .await
        .expect("GET oidc/callback");

    (cb_resp, code, state, tx_cookie_val)
}

// T-ADR27-OIDC-001 : Flux complet Authorization Code + PKCE S256 + JWKS (EdDSA, ES256, RS256),
// rôles access_token Keycloak, logout end_session_url, tous les cas négatifs et canaris secrets
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_adr27_oidc_pkce_jwks_full_flow_three_algs_negative_cases_and_canary_isolation() {
    let capture = TracingCapture::global();

    let daemon = FixtureDaemon::start(StreamId::from_u128(0x2700_4001));
    let pki = TestPki::generate();
    let client_id = "unleash-web-test";
    let client_secret_canary = "CANARY_OIDC_CLIENT_SECRET_774411";

    let idp = LocalHttpsIdp::start(&pki, client_id, client_secret_canary).await;
    let secret_dir = local_test_dir("oidc-client-secret").expect("secret dir");
    let secret_path = secret_dir.path().join("client_secret");
    std::fs::write(&secret_path, format!("{client_secret_canary}\n")).expect("write secret");
    std::fs::set_permissions(&secret_path, std::fs::Permissions::from_mode(0o600)).expect("chmod");

    let cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        auth_mode: AuthMode::Oidc,
        tls: Some(WebTlsConfig {
            cert_file: pki.server_cert_path.clone(),
            key_file: pki.server_key_path.clone(),
        }),
        auth: WebAuthConfig {
            oidc: Some(OidcAuthConfig {
                issuer_url: idp.issuer.clone(),
                client_id: client_id.to_owned(),
                client_secret_file: Some(secret_path),
                ca_cert_file: Some(pki.ca_cert_path.clone()),
                scopes: vec![
                    String::from("openid"),
                    String::from("profile"),
                    String::from("email"),
                ],
                allowed_roles: vec![String::from("unleash-operator")],
                read_only_roles: Vec::new(),
                allowed_subjects: vec![
                    String::from("user-42"),
                    String::from("allowed@example.com"),
                ],
                ..OidcAuthConfig::default()
            }),
            ..WebAuthConfig::default()
        },
        ..WebConfig::default()
    };

    let server =
        RunningWebServer::start(cfg, daemon.client_config(), WebServerOptions::default()).await;
    let web_base = format!("https://{}", server.addr);
    let client = pki.https_client();

    // 1. Parcours nominal complet pour les 3 familles cryptographiques : EdDSA, ES256, RS256
    for (alg_name, alg, use_client_role) in [
        ("EdDSA", SigningAlg::EdDsa, false),
        ("ES256", SigningAlg::Es256, true),
        ("RS256", SigningAlg::Rs256, false),
    ] {
        idp.set_behavior(TokenBehavior {
            alg,
            access_realm_roles: if use_client_role {
                Vec::new()
            } else {
                vec![String::from("unleash-operator")]
            },
            access_client_roles: if use_client_role {
                vec![String::from("unleash-operator")]
            } else {
                Vec::new()
            },
            ..TokenBehavior::default()
        });

        let (cb_resp, code, state, tx_cookie) =
            run_oidc_login_and_callback(&client, &web_base, &idp).await;
        assert_eq!(
            cb_resp.status(),
            302,
            "callback OIDC {alg_name} doit réussir"
        );
        assert_eq!(
            cb_resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok()),
            Some("/")
        );
        let (session_tok, raw_session_cookie) =
            extract_set_cookie_pair(&cb_resp, SECURE_SESSION_COOKIE_NAME)
                .expect("cookie session OIDC émis");
        assert!(raw_session_cookie.contains("HttpOnly"));
        assert!(raw_session_cookie.contains("Secure"));
        assert!(raw_session_cookie.contains("SameSite=Strict"));
        assert!(raw_session_cookie.contains("Path=/"));

        let last_id_token = idp
            .state
            .last_id_token
            .lock()
            .expect("lock")
            .clone()
            .unwrap();
        let last_access_token = idp
            .state
            .last_access_token
            .lock()
            .expect("lock")
            .clone()
            .unwrap();
        assert!(!session_tok.contains(&last_id_token));
        assert!(!session_tok.contains(&last_access_token));

        // Rejeu immédiat du même state/code -> 401
        let replay = client
            .get(format!(
                "{web_base}/api/v1/auth/oidc/callback?code={code}&state={state}"
            ))
            .header(
                "cookie",
                format!("{SECURE_OIDC_TX_COOKIE_NAME}={tx_cookie}"),
            )
            .send()
            .await
            .expect("replay callback");
        assert_eq!(replay.status(), 401, "rejeu state OIDC doit échouer");

        // GET /api/v1/auth/status -> authenticated=true, actor_label="oidc:user-42", AUCUN jeton OIDC exposé
        let status_resp = client
            .get(format!("{web_base}/api/v1/auth/status"))
            .header(
                "cookie",
                format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
            )
            .send()
            .await
            .expect("status");
        assert_eq!(status_resp.status(), 200);
        let status_raw = status_resp.text().await.expect("status text");
        assert!(!status_raw.contains(&last_id_token));
        assert!(!status_raw.contains(&last_access_token));
        assert!(!status_raw.contains(client_secret_canary));
        let status: WebAuthStatus = serde_json::from_str(&status_raw).expect("status json");
        assert!(status.authenticated);
        assert_eq!(status.actor_label.as_deref(), Some("oidc:user-42"));
        let csrf = status.csrf_token.expect("csrf");

        // Appel API authentifié avec X-Unleash-CSRF
        let q_resp = with_json(
            client
                .post(format!("{web_base}/api/v1/query/GetDaemonStatus"))
                .header("origin", &web_base)
                .header(
                    "cookie",
                    format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
                )
                .header("x-unleash-csrf", &csrf),
            &json!({ "project_id": null, "payload": {} }),
        )
        .send()
        .await
        .expect("query");
        assert_eq!(q_resp.status(), 200);

        // Logout révoquant la session et retournant end_session_url + Clear-Site-Data
        let logout_resp = client
            .post(format!("{web_base}/api/v1/auth/logout"))
            .header("origin", &web_base)
            .header(
                "cookie",
                format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
            )
            .header("x-unleash-csrf", &csrf)
            .send()
            .await
            .expect("logout");
        assert_eq!(logout_resp.status(), 200);
        assert!(logout_resp.headers().get("clear-site-data").is_some());
        let logout_res: WebLogoutResult = recv_json(logout_resp).await;
        assert!(logout_res.logged_out);
        let end_url = logout_res.end_session_url.expect("end_session_url présent");
        assert!(end_url.starts_with(&format!("{}/protocol/openid-connect/logout", idp.issuer)));
        assert!(end_url.contains("client_id=unleash-web-test"));
        let parsed_end = url::Url::parse(&end_url).expect("parse end_session_url");
        let post_logout = parsed_end
            .query_pairs()
            .find(|(k, _)| k == "post_logout_redirect_uri")
            .map(|(_, v)| v.into_owned())
            .expect("post_logout_redirect_uri présent");
        assert_eq!(
            post_logout,
            format!("{web_base}/"),
            "post_logout_redirect_uri doit porter le slash racine canonique pour Keycloak 26.8+"
        );
        assert!(
            !end_url.contains("id_token_hint"),
            "end_session_url ne doit jamais contenir id_token_hint : {end_url}"
        );
        assert!(
            !end_url.contains(&last_id_token),
            "end_session_url ne doit jamais exposer la valeur du JWT id_token"
        );

        // Session révoquée -> 401
        let post_logout = client
            .get(format!("{web_base}/api/v1/operations"))
            .header(
                "cookie",
                format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
            )
            .send()
            .await
            .expect("post logout");
        assert_eq!(post_logout.status(), 401);
    }

    // 2. Cas négatifs OIDC (tous doivent échouer sans émettre de cookie de session !)
    let negative_cases: Vec<(&str, TokenBehavior, u16)> = vec![
        (
            "invalid_jwks_signature",
            TokenBehavior {
                alg: SigningAlg::RogueEdDsa,
                ..TokenBehavior::default()
            },
            401,
        ),
        (
            "alg_none_rejected",
            TokenBehavior {
                alg: SigningAlg::AlgNone,
                ..TokenBehavior::default()
            },
            401,
        ),
        (
            "wrong_nonce",
            TokenBehavior {
                override_nonce: Some(String::from("tampered-nonce")),
                ..TokenBehavior::default()
            },
            401,
        ),
        (
            "wrong_issuer",
            TokenBehavior {
                override_iss: Some(String::from("https://evil-idp.example/realms/fake")),
                ..TokenBehavior::default()
            },
            401,
        ),
        (
            "wrong_audience",
            TokenBehavior {
                override_aud: Some(json!("other-client")),
                ..TokenBehavior::default()
            },
            401,
        ),
        (
            "expired_token",
            TokenBehavior {
                override_exp: Some(1_000_000),
                ..TokenBehavior::default()
            },
            401,
        ),
        (
            "missing_allowed_roles",
            TokenBehavior {
                access_realm_roles: vec![String::from("viewer-only")],
                ..TokenBehavior::default()
            },
            403,
        ),
        (
            "missing_allowed_subjects",
            TokenBehavior {
                sub: String::from("intruder-99"),
                email: Some(String::from("intruder@example.com")),
                ..TokenBehavior::default()
            },
            403,
        ),
        (
            "non_empty_jwt_crit_rejected",
            TokenBehavior {
                id_crit: Some(vec![String::from("exp")]),
                ..TokenBehavior::default()
            },
            401,
        ),
        (
            "azp_mismatch_on_single_audience",
            TokenBehavior {
                override_azp: ClaimOverride::Set(json!("other-client")),
                ..TokenBehavior::default()
            },
            401,
        ),
        (
            "azp_missing_on_multi_audience",
            TokenBehavior {
                override_aud: Some(json!(["unleash-web-test", "second-audience"])),
                override_azp: ClaimOverride::Omit,
                ..TokenBehavior::default()
            },
            401,
        ),
        (
            "missing_iat_claim",
            TokenBehavior {
                override_iat: ClaimOverride::Omit,
                ..TokenBehavior::default()
            },
            401,
        ),
        (
            "future_iat_claim",
            TokenBehavior {
                override_iat: ClaimOverride::Set(json!(
                    i64::try_from(
                        SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .expect("time")
                            .as_secs()
                    )
                    .expect("i64")
                        + 3_600
                )),
                ..TokenBehavior::default()
            },
            401,
        ),
        (
            "access_token_sub_mismatch_blocks_role_merge",
            TokenBehavior {
                access_sub: Some(String::from("different-sub-999")),
                ..TokenBehavior::default()
            },
            403,
        ),
        (
            "access_token_non_integer_nbf_blocks_role_merge",
            TokenBehavior {
                access_nbf: Some(json!("not-an-integer")),
                ..TokenBehavior::default()
            },
            403,
        ),
    ];

    for (case_name, behavior, expected_status) in negative_cases {
        idp.set_behavior(behavior);
        let (cb_resp, _, _, _) = run_oidc_login_and_callback(&client, &web_base, &idp).await;
        assert_eq!(
            cb_resp.status().as_u16(),
            expected_status,
            "cas négatif OIDC `{case_name}` doit renvoyer {expected_status}"
        );
        assert!(
            extract_set_cookie_pair(&cb_resp, SECURE_SESSION_COOKIE_NAME).is_none(),
            "cas négatif OIDC `{case_name}` ne doit émettre aucun cookie de session"
        );
    }

    // Paramètres OIDC dupliqués dans le callback (RFC 6749 §3.1, m-5) -> 401
    for dup_query in [
        "code=c1&code=c2&state=s1",
        "code=c1&state=s1&state=s2",
        "error=denied&error=other",
    ] {
        let dup_resp = client
            .get(format!("{web_base}/api/v1/auth/oidc/callback?{dup_query}"))
            .header("cookie", format!("{SECURE_OIDC_TX_COOKIE_NAME}=fake"))
            .send()
            .await
            .expect("dup query");
        assert_eq!(
            dup_resp.status(),
            401,
            "query dupliquée `{dup_query}` -> 401"
        );
    }

    // State inconnu -> 401
    let bad_state = client
        .get(format!(
            "{web_base}/api/v1/auth/oidc/callback?code=fake&state=unknown-state"
        ))
        .header("cookie", format!("{SECURE_OIDC_TX_COOKIE_NAME}=fake"))
        .send()
        .await
        .expect("bad state");
    assert_eq!(bad_state.status(), 401);

    // 3. Audit acteur présent et canaris secrets OIDC absents de toutes les traces `tracing`
    let logs = capture.snapshot();
    assert!(
        logs.contains("oidc:user-42"),
        "l'acteur OIDC doit figurer dans l'audit tracing : {logs}"
    );
    let last_id = idp
        .state
        .last_id_token
        .lock()
        .expect("lock")
        .clone()
        .unwrap();
    let last_at = idp
        .state
        .last_access_token
        .lock()
        .expect("lock")
        .clone()
        .unwrap();
    for canary in [client_secret_canary, last_id.as_str(), last_at.as_str()] {
        assert!(
            !logs.contains(canary),
            "FUITE DE SECRET OIDC CANARI dans les logs tracing !"
        );
    }

    let _ = idp.addr;
    server.shutdown().await;
}

// T-ADR27-B1 : allowed_subjects par email strictement fail-closed sur email_verified == true
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_adr27_b1_oidc_allowed_subjects_email_verified_fail_closed() {
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x2700_4002));
    let pki = TestPki::generate();
    let client_id = "unleash-web-b1";
    let client_secret = "secret-b1-test";
    let idp = LocalHttpsIdp::start(&pki, client_id, client_secret).await;

    let secret_dir = local_test_dir("oidc-b1-secret").expect("secret dir");
    let secret_path = secret_dir.path().join("client_secret");
    std::fs::write(&secret_path, format!("{client_secret}\n")).expect("write secret");
    std::fs::set_permissions(&secret_path, std::fs::Permissions::from_mode(0o600)).expect("chmod");

    let cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        auth_mode: AuthMode::Oidc,
        tls: Some(WebTlsConfig {
            cert_file: pki.server_cert_path.clone(),
            key_file: pki.server_key_path.clone(),
        }),
        auth: WebAuthConfig {
            oidc: Some(OidcAuthConfig {
                issuer_url: idp.issuer.clone(),
                client_id: client_id.to_owned(),
                client_secret_file: Some(secret_path),
                ca_cert_file: Some(pki.ca_cert_path.clone()),
                scopes: vec![String::from("openid"), String::from("email")],
                allowed_roles: vec![String::from("unleash-operator")],
                read_only_roles: Vec::new(),
                allowed_subjects: vec![String::from("operator@example.com")],
                ..OidcAuthConfig::default()
            }),
            ..WebAuthConfig::default()
        },
        ..WebConfig::default()
    };

    let server =
        RunningWebServer::start(cfg, daemon.client_config(), WebServerOptions::default()).await;
    let web_base = format!("https://{}", server.addr);
    let client = pki.https_client();

    // sub hors allowlist + email = operator@example.com ; seul email_verified == true est accepté
    for (label, verified_val) in [
        ("email_verified_absent", None),
        ("email_verified_string_true", Some(json!("true"))),
        ("email_verified_false", Some(json!(false))),
    ] {
        idp.set_behavior(TokenBehavior {
            sub: String::from("unlisted-sub-777"),
            email: Some(String::from("operator@example.com")),
            email_verified: verified_val,
            ..TokenBehavior::default()
        });
        let (cb_resp, _, _, _) = run_oidc_login_and_callback(&client, &web_base, &idp).await;
        assert_eq!(
            cb_resp.status(),
            403,
            "cas `{label}` doit être refusé en 403 Forbidden"
        );
        assert!(extract_set_cookie_pair(&cb_resp, SECURE_SESSION_COOKIE_NAME).is_none());
    }

    // email_verified == true -> succès (302 + session active 200)
    idp.set_behavior(TokenBehavior {
        sub: String::from("unlisted-sub-777"),
        email: Some(String::from("operator@example.com")),
        email_verified: Some(json!(true)),
        ..TokenBehavior::default()
    });
    let (ok_cb, _, _, _) = run_oidc_login_and_callback(&client, &web_base, &idp).await;
    assert_eq!(ok_cb.status(), 302);
    let (session_tok, _) = extract_set_cookie_pair(&ok_cb, SECURE_SESSION_COOKIE_NAME)
        .expect("cookie session émis quand email_verified: true");

    let status_resp = client
        .get(format!("{web_base}/api/v1/auth/status"))
        .header(
            "cookie",
            format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
        )
        .send()
        .await
        .expect("status");
    assert_eq!(status_resp.status(), 200);
    let status: WebAuthStatus = recv_json(status_resp).await;
    assert!(status.authenticated);
    assert_eq!(status.actor_label.as_deref(), Some("oidc:unlisted-sub-777"));

    let _ = idp.addr;
    server.shutdown().await;
}

// T-ADR27-M3 : un flood `/api/v1/auth/oidc/login` d'une IP est limité (429) sans bloquer une 2e IP légitime
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_adr27_m3_oidc_login_flood_rate_limited_per_ip_without_blocking_other_ip() {
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x2700_4003));
    let pki = TestPki::generate();
    let client_id = "unleash-web-m3";
    let client_secret = "secret-m3-test";
    let idp = LocalHttpsIdp::start(&pki, client_id, client_secret).await;

    let secret_dir = local_test_dir("oidc-m3-secret").expect("secret dir");
    let secret_path = secret_dir.path().join("client_secret");
    std::fs::write(&secret_path, format!("{client_secret}\n")).expect("write secret");
    std::fs::set_permissions(&secret_path, std::fs::Permissions::from_mode(0o600)).expect("chmod");

    let cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        auth_mode: AuthMode::Oidc,
        trusted_proxies: vec!["127.0.0.1/32".parse().expect("cidr")],
        tls: Some(WebTlsConfig {
            cert_file: pki.server_cert_path.clone(),
            key_file: pki.server_key_path.clone(),
        }),
        auth: WebAuthConfig {
            oidc: Some(OidcAuthConfig {
                issuer_url: idp.issuer.clone(),
                client_id: client_id.to_owned(),
                client_secret_file: Some(secret_path),
                ca_cert_file: Some(pki.ca_cert_path.clone()),
                scopes: vec![String::from("openid")],
                allowed_roles: vec![String::from("unleash-operator")],
                read_only_roles: Vec::new(),
                allowed_subjects: Vec::new(),
                ..OidcAuthConfig::default()
            }),
            ..WebAuthConfig::default()
        },
        ..WebConfig::default()
    };

    let server = RunningWebServer::start(
        cfg,
        daemon.client_config(),
        WebServerOptions {
            oidc_login_max_per_min_per_ip: 5,
            ..WebServerOptions::default()
        },
    )
    .await;
    let web_base = format!("https://{}", server.addr);
    let client = pki.https_client();

    // L'IP attaquante 198.51.100.10 atteint son plafond (5) puis reçoit 429 Too Many Requests.
    for _ in 0..5 {
        let resp = client
            .get(format!("{web_base}/api/v1/auth/oidc/login"))
            .header("x-forwarded-for", "198.51.100.10")
            .send()
            .await
            .expect("flood login");
        assert_eq!(resp.status(), 302);
    }
    let throttled = client
        .get(format!("{web_base}/api/v1/auth/oidc/login"))
        .header("x-forwarded-for", "198.51.100.10")
        .send()
        .await
        .expect("throttled login");
    assert_eq!(throttled.status(), 429);
    assert!(throttled.headers().get("retry-after").is_some());

    // L'IP opérateur légitime 198.51.100.20 n'est PAS bloquée et termine le flux OIDC complet.
    let legit_login = client
        .get(format!("{web_base}/api/v1/auth/oidc/login"))
        .header("x-forwarded-for", "198.51.100.20")
        .send()
        .await
        .expect("legit login");
    assert_eq!(legit_login.status(), 302);
    let (tx_cookie_val, _) =
        extract_set_cookie_pair(&legit_login, SECURE_OIDC_TX_COOKIE_NAME).expect("tx cookie");
    let location = legit_login
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .expect("location")
        .to_owned();
    let (code, state) = idp.mint_authorization_code(&location);

    let legit_cb = client
        .get(format!(
            "{web_base}/api/v1/auth/oidc/callback?code={code}&state={state}"
        ))
        .header("x-forwarded-for", "198.51.100.20")
        .header(
            "cookie",
            format!("{SECURE_OIDC_TX_COOKIE_NAME}={tx_cookie_val}"),
        )
        .send()
        .await
        .expect("legit callback");
    assert_eq!(legit_cb.status(), 302);
    assert!(extract_set_cookie_pair(&legit_cb, SECURE_SESSION_COOKIE_NAME).is_some());

    let _ = idp.addr;
    server.shutdown().await;
}

// F-SEC-03 (RFC 9207 `iss` avant échange de jeton) & P0-UI-02 (page HTML OVPT sur 403/401 navigateur)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_adr27_sec03_and_ui02_oidc_rfc9207_iss_and_browser_html_error_page() {
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x2700_4004));
    let pki = TestPki::generate();
    let client_id = "unleash-web-sec03";
    let client_secret = "secret-sec03-test";
    let idp = LocalHttpsIdp::start(&pki, client_id, client_secret).await;
    idp.state
        .advertise_iss_param_supported
        .store(true, Ordering::Relaxed);

    let secret_dir = local_test_dir("oidc-sec03-secret").expect("secret dir");
    let secret_path = secret_dir.path().join("client_secret");
    std::fs::write(&secret_path, format!("{client_secret}\n")).expect("write secret");
    std::fs::set_permissions(&secret_path, std::fs::Permissions::from_mode(0o600)).expect("chmod");

    let cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        auth_mode: AuthMode::Oidc,
        tls: Some(WebTlsConfig {
            cert_file: pki.server_cert_path.clone(),
            key_file: pki.server_key_path.clone(),
        }),
        auth: WebAuthConfig {
            oidc: Some(OidcAuthConfig {
                issuer_url: idp.issuer.clone(),
                client_id: client_id.to_owned(),
                client_secret_file: Some(secret_path),
                ca_cert_file: Some(pki.ca_cert_path.clone()),
                scopes: vec![
                    String::from("openid"),
                    String::from("profile"),
                    String::from("email"),
                ],
                allowed_roles: vec![String::from("unleash-operator")],
                read_only_roles: Vec::new(),
                allowed_subjects: Vec::new(),
                ..OidcAuthConfig::default()
            }),
            ..WebAuthConfig::default()
        },
        ..WebConfig::default()
    };
    let server =
        RunningWebServer::start(cfg, daemon.client_config(), WebServerOptions::default()).await;
    let web_base = format!("https://{}", server.addr);
    let client = pki.https_client();

    // 1. Callback avec `iss` discordant -> 401 AVANT tout appel à token_endpoint (0 échange).
    let login1 = client
        .get(format!("{web_base}/api/v1/auth/oidc/login"))
        .send()
        .await
        .expect("login1");
    assert_eq!(login1.status(), 302);
    let (tx1, _) =
        extract_set_cookie_pair(&login1, SECURE_OIDC_TX_COOKIE_NAME).expect("tx1 cookie");
    let loc1 = login1
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .expect("loc1")
        .to_owned();
    let (code1, state1) = idp.mint_authorization_code(&loc1);
    let before_calls = idp.state.token_exchange_calls.load(Ordering::Relaxed);
    let bad_iss = client
        .get(format!(
            "{web_base}/api/v1/auth/oidc/callback?code={code1}&state={state1}&iss=https%3A%2F%2Fevil.example%2Frealms%2Faifm"
        ))
        .header("cookie", format!("{SECURE_OIDC_TX_COOKIE_NAME}={tx1}"))
        .send()
        .await
        .expect("bad iss callback");
    assert_eq!(bad_iss.status(), 401);
    assert_eq!(
        idp.state.token_exchange_calls.load(Ordering::Relaxed),
        before_calls,
        "RFC 9207: mismatched `iss` MUST fail before calling token_endpoint!"
    );

    // 2. Discovery annonce authorization_response_iss_parameter_supported=true -> callback SANS `iss` refusé 401 (0 échange).
    let login2 = client
        .get(format!("{web_base}/api/v1/auth/oidc/login"))
        .send()
        .await
        .expect("login2");
    let (tx2, _) =
        extract_set_cookie_pair(&login2, SECURE_OIDC_TX_COOKIE_NAME).expect("tx2 cookie");
    let loc2 = login2
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .expect("loc2")
        .to_owned();
    let (code2, state2) = idp.mint_authorization_code(&loc2);
    let missing_iss = client
        .get(format!(
            "{web_base}/api/v1/auth/oidc/callback?code={code2}&state={state2}"
        ))
        .header("cookie", format!("{SECURE_OIDC_TX_COOKIE_NAME}={tx2}"))
        .send()
        .await
        .expect("missing iss callback");
    assert_eq!(missing_iss.status(), 401);
    assert_eq!(
        idp.state.token_exchange_calls.load(Ordering::Relaxed),
        before_calls,
        "RFC 9207: missing `iss` when discovery advertises iss support MUST fail before token_endpoint!"
    );

    // 3. P0-UI-02: RBAC 403 avec Accept navigateur `text/html` -> HTML OVPT (status 403, CSP stricte, zéro <script>, lien /).
    idp.set_behavior(TokenBehavior {
        sub: String::from("viewer-no-role"),
        access_realm_roles: vec![String::from("viewer")],
        ..TokenBehavior::default()
    });
    let login3 = client
        .get(format!("{web_base}/api/v1/auth/oidc/login"))
        .send()
        .await
        .expect("login3");
    let (tx3, _) =
        extract_set_cookie_pair(&login3, SECURE_OIDC_TX_COOKIE_NAME).expect("tx3 cookie");
    let loc3 = login3
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .expect("loc3")
        .to_owned();
    let (code3, state3) = idp.mint_authorization_code(&loc3);
    let encoded_iss: String = url::form_urlencoded::byte_serialize(idp.issuer.as_bytes()).collect();
    let html_403 = client
        .get(format!(
            "{web_base}/api/v1/auth/oidc/callback?code={code3}&state={state3}&iss={encoded_iss}"
        ))
        .header("cookie", format!("{SECURE_OIDC_TX_COOKIE_NAME}={tx3}"))
        .header(
            "accept",
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
        )
        .send()
        .await
        .expect("html 403 callback");
    assert_eq!(html_403.status(), 403);
    let ct = html_403
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        ct.starts_with("text/html"),
        "browser Accept: text/html on callback 403 MUST return text/html, got {ct}"
    );
    let csp = html_403
        .headers()
        .get("content-security-policy")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        !csp.contains("unsafe-inline") && !csp.contains("unsafe-eval"),
        "HTML error page CSP MUST remain strict: {csp}"
    );
    let html_body = html_403.text().await.expect("html body");
    assert!(
        html_body.contains("href=\"/\"") && !html_body.contains("<script"),
        "HTML error page MUST provide link back to / and zero inline scripts: {html_body}"
    );

    // 4. Même 403 sans Accept: text/html (API / E2E) -> JSON conservé.
    let login4 = client
        .get(format!("{web_base}/api/v1/auth/oidc/login"))
        .send()
        .await
        .expect("login4");
    let (tx4, _) =
        extract_set_cookie_pair(&login4, SECURE_OIDC_TX_COOKIE_NAME).expect("tx4 cookie");
    let loc4 = login4
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .expect("loc4")
        .to_owned();
    let (code4, state4) = idp.mint_authorization_code(&loc4);
    let json_403 = client
        .get(format!(
            "{web_base}/api/v1/auth/oidc/callback?code={code4}&state={state4}&iss={encoded_iss}"
        ))
        .header("cookie", format!("{SECURE_OIDC_TX_COOKIE_NAME}={tx4}"))
        .header("accept", "*/*")
        .send()
        .await
        .expect("json 403 callback");
    assert_eq!(json_403.status(), 403);
    let json_ct = json_403
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        json_ct.starts_with("application/json"),
        "API client Accept: */* on callback 403 MUST preserve JSON, got {json_ct}"
    );

    // 5. P0-UI-01: OIDC `display_name` extraction priority (`name` -> `preferred_username` -> `email`)
    //    while preserving `actor_label = oidc:<sub>` untouched.
    for (name_claim, pref_claim, email_claim, expected_display) in [
        (
            Some("Louis Martin"),
            Some("lmartin"),
            Some("louis@ovpt.test"),
            Some("Louis Martin"),
        ),
        (
            None,
            Some("unleash-operator"),
            Some("operator@ovpt.test"),
            Some("unleash-operator"),
        ),
        (
            None,
            None,
            Some("operator@ovpt.test"),
            Some("operator@ovpt.test"),
        ),
    ] {
        idp.set_behavior(TokenBehavior {
            sub: String::from("21eacd29-6fbf-4a76-b5fd-2bc000000001"),
            name: name_claim.map(str::to_owned),
            preferred_username: pref_claim.map(str::to_owned),
            email: email_claim.map(str::to_owned),
            access_realm_roles: vec![String::from("unleash-operator")],
            ..TokenBehavior::default()
        });
        let login_dn = client
            .get(format!("{web_base}/api/v1/auth/oidc/login"))
            .send()
            .await
            .expect("login dn");
        let (tx_dn, _) =
            extract_set_cookie_pair(&login_dn, SECURE_OIDC_TX_COOKIE_NAME).expect("tx dn");
        let loc_dn = login_dn
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .expect("loc dn")
            .to_owned();
        let (code_dn, state_dn) = idp.mint_authorization_code(&loc_dn);
        let cb_dn = client
            .get(format!(
                "{web_base}/api/v1/auth/oidc/callback?code={code_dn}&state={state_dn}&iss={encoded_iss}"
            ))
            .header("cookie", format!("{SECURE_OIDC_TX_COOKIE_NAME}={tx_dn}"))
            .send()
            .await
            .expect("cb dn");
        assert_eq!(cb_dn.status(), 302);
        let (sess_dn, _) =
            extract_set_cookie_pair(&cb_dn, SECURE_SESSION_COOKIE_NAME).expect("sess dn");
        let status_dn = client
            .get(format!("{web_base}/api/v1/auth/status"))
            .header("cookie", format!("{SECURE_SESSION_COOKIE_NAME}={sess_dn}"))
            .send()
            .await
            .expect("status dn");
        assert_eq!(status_dn.status(), 200);
        let st: WebAuthStatus = recv_json(status_dn).await;
        assert!(st.authenticated);
        assert_eq!(
            st.actor_label.as_deref(),
            Some("oidc:21eacd29-6fbf-4a76-b5fd-2bc000000001")
        );
        assert_eq!(st.display_name.as_deref(), expected_display);
    }

    let _ = idp.addr;
    server.shutdown().await;
}

/// Wave 2 Red-Team: vérifie que la découverte OIDC `.well-known/openid-configuration` refuse
/// strictement une redirection HTTP `302 Found` (`redirect::Policy::none()`) et ne touche jamais
/// la cible sentinelle.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rt_sec_oidc_discovery_refuses_302_redirect_without_hitting_sentinel() {
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x2700_4099));
    let pki = TestPki::generate();

    // Sentinelle qui ne doit JAMAIS être atteinte.
    let sentinel_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind sentinel");
    let sentinel_addr = sentinel_listener.local_addr().expect("sentinel addr");
    let sentinel_hits = Arc::new(AtomicUsize::new(0));
    let sentinel_hits_bg = Arc::clone(&sentinel_hits);
    let sentinel_task = tokio::spawn(async move {
        while let Ok((_stream, _)) = sentinel_listener.accept().await {
            sentinel_hits_bg.fetch_add(1, Ordering::SeqCst);
        }
    });

    // Faux IdP HTTPS qui répond toujours 302 -> https://<sentinel>/hijack.
    let redir_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind redir");
    let redir_addr = redir_listener.local_addr().expect("redir addr");
    let redir_hits = Arc::new(AtomicUsize::new(0));
    let redir_hits_bg = Arc::clone(&redir_hits);
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(&pki.server_cert_pem)
        .collect::<Result<Vec<_>, _>>()
        .expect("redir cert");
    let key = PrivateKeyDer::from_pem_slice(&pki.server_key_pem).expect("redir key");
    let provider = Arc::new(tokio_rustls::rustls::crypto::aws_lc_rs::default_provider());
    let tls_cfg = tokio_rustls::rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("tls versions")
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .expect("tls cert");
    let acceptor = TlsAcceptor::from(Arc::new(tls_cfg));
    let location = format!("https://{sentinel_addr}/hijack");
    let redir_task = tokio::spawn(async move {
        while let Ok((stream, _)) = redir_listener.accept().await {
            let acc = acceptor.clone();
            let loc = location.clone();
            let hits = Arc::clone(&redir_hits_bg);
            tokio::spawn(async move {
                let Ok(tls) = acc.accept(stream).await else {
                    return;
                };
                let io = TokioIo::new(tls);
                let _ = http1::Builder::new()
                    .serve_connection(
                        io,
                        service_fn(move |_req: Request<Incoming>| {
                            let loc_inner = loc.clone();
                            hits.fetch_add(1, Ordering::SeqCst);
                            async move {
                                Ok::<_, hyper::Error>(
                                    Response::builder()
                                        .status(StatusCode::FOUND)
                                        .header("location", loc_inner)
                                        .body(Full::new(Bytes::from_static(b"redirect")))
                                        .expect("302 resp"),
                                )
                            }
                        }),
                    )
                    .await;
            });
        }
    });

    let cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        auth_mode: AuthMode::Oidc,
        tls: Some(WebTlsConfig {
            cert_file: pki.server_cert_path.clone(),
            key_file: pki.server_key_path.clone(),
        }),
        auth: WebAuthConfig {
            oidc: Some(OidcAuthConfig {
                issuer_url: format!("https://{redir_addr}/realms/test"),
                client_id: String::from("unleash-web-test"),
                client_secret_file: None,
                ca_cert_file: Some(pki.ca_cert_path.clone()),
                scopes: vec![String::from("openid")],
                allowed_roles: vec![String::from("unleash-operator")],
                read_only_roles: Vec::new(),
                allowed_subjects: vec![],
                ..OidcAuthConfig::default()
            }),
            ..WebAuthConfig::default()
        },
        ..WebConfig::default()
    };

    let server =
        RunningWebServer::start(cfg, daemon.client_config(), WebServerOptions::default()).await;
    let client = pki.https_client();
    let web_base = format!("https://{}", server.addr);

    let resp = client
        .get(format!("{web_base}/api/v1/auth/oidc/login"))
        .send()
        .await
        .expect("GET oidc/login");
    assert!(
        resp.status().is_server_error() || resp.status() == StatusCode::UNAUTHORIZED,
        "OIDC discovery sur 302 doit échouer en fail-closed, reçu {}",
        resp.status()
    );
    assert!(
        redir_hits.load(Ordering::SeqCst) >= 1,
        "le faux IdP 302 doit avoir reçu la requête discovery"
    );
    assert_eq!(
        sentinel_hits.load(Ordering::SeqCst),
        0,
        "CRITIQUE: OidcAuthenticator a suivi une redirection 302 !"
    );

    redir_task.abort();
    sentinel_task.abort();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn web_approval_records_oidc_operator_identity() {
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x2700_4099));
    let pki = TestPki::generate();
    let client_id = "unleash-web-test";
    let client_secret_canary = "CANARY_OIDC_OPERATOR_IDENTITY_022";
    let idp = LocalHttpsIdp::start(&pki, client_id, client_secret_canary).await;

    let secret_dir = local_test_dir("oidc-op-id-secret").expect("secret dir");
    let secret_path = secret_dir.path().join("client_secret");
    std::fs::write(&secret_path, format!("{client_secret_canary}\n")).expect("write secret");
    std::fs::set_permissions(&secret_path, std::fs::Permissions::from_mode(0o600)).expect("chmod");

    let cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        auth_mode: AuthMode::Oidc,
        tls: Some(WebTlsConfig {
            cert_file: pki.server_cert_path.clone(),
            key_file: pki.server_key_path.clone(),
        }),
        auth: WebAuthConfig {
            oidc: Some(OidcAuthConfig {
                issuer_url: idp.issuer.clone(),
                client_id: client_id.to_owned(),
                client_secret_file: Some(secret_path),
                ca_cert_file: Some(pki.ca_cert_path.clone()),
                scopes: vec![
                    String::from("openid"),
                    String::from("profile"),
                    String::from("email"),
                ],
                allowed_roles: vec![String::from("unleash-operator")],
                read_only_roles: Vec::new(),
                allowed_subjects: vec![String::from("alice"), String::from("bob")],
                ..OidcAuthConfig::default()
            }),
            ..WebAuthConfig::default()
        },
        ..WebConfig::default()
    };

    let server =
        RunningWebServer::start(cfg, daemon.client_config(), WebServerOptions::default()).await;
    let web_base = format!("https://{}", server.addr);
    let client = pki.https_client();

    for (idx, sub) in ["alice", "bob"].into_iter().enumerate() {
        idp.set_behavior(TokenBehavior {
            alg: SigningAlg::EdDsa,
            sub: sub.to_owned(),
            preferred_username: Some(sub.to_owned()),
            access_realm_roles: vec![String::from("unleash-operator")],
            ..TokenBehavior::default()
        });
        let (cb_resp, _, _, _) = run_oidc_login_and_callback(&client, &web_base, &idp).await;
        assert_eq!(cb_resp.status(), 302);
        let (session_tok, _) =
            extract_set_cookie_pair(&cb_resp, SECURE_SESSION_COOKIE_NAME).expect("session cookie");
        let cookie_hdr = format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}");

        let status_resp = client
            .get(format!("{web_base}/api/v1/auth/status"))
            .header("cookie", &cookie_hdr)
            .send()
            .await
            .expect("auth status");
        assert_eq!(status_resp.status(), 200);
        let status: WebAuthStatus = recv_json(status_resp).await;
        assert_eq!(
            status.actor_label.as_deref(),
            Some(format!("oidc:{sub}").as_str())
        );
        let csrf = status.csrf_token.expect("csrf token");

        // Browser payload attempting actor_ref forgery MUST be rejected before IPC
        let forged_resp = with_json(
            client
                .post(format!("{web_base}/api/v1/command/ResolveActionApproval"))
                .header("cookie", &cookie_hdr)
                .header("origin", &web_base)
                .header("sec-fetch-site", "same-origin")
                .header("x-unleash-csrf", &csrf),
            &json!({
                "project_id": null,
                "aggregate_id": uuid::Uuid::from_u128(0xAA00_0001 + idx as u128),
                "expected_revision": 0,
                "command_id": uuid::Uuid::from_u128(0xBB00_0001 + idx as u128),
                "payload": {
                    "action_id": uuid::Uuid::from_u128(0xAA00_0001 + idx as u128),
                    "actor_ref": "oidc:mallory",
                    "approval_scope": "00000000-0000-0000-0000-000000000001",
                    "payload_digest": format!("sha256:{}", "1".repeat(64)),
                    "decision": "approve",
                    "reason": "spoofed"
                }
            }),
        )
        .send()
        .await
        .expect("forged payload request");
        assert!(
            matches!(
                forged_resp.status(),
                StatusCode::BAD_REQUEST | StatusCode::FORBIDDEN
            ),
            "browser actor_ref forgery must fail closed, got {}",
            forged_resp.status()
        );

        let forged_delegated_resp = with_json(
            client
                .post(format!("{web_base}/api/v1/command/ResolveActionApproval"))
                .header("cookie", &cookie_hdr)
                .header("origin", &web_base)
                .header("sec-fetch-site", "same-origin")
                .header("x-unleash-csrf", &csrf),
            &json!({
                "project_id": null,
                "aggregate_id": uuid::Uuid::from_u128(0xAA00_0001 + idx as u128),
                "expected_revision": 0,
                "command_id": uuid::Uuid::from_u128(0xBB10_0001 + idx as u128),
                "payload": {
                    "action_id": uuid::Uuid::from_u128(0xAA00_0001 + idx as u128),
                    "delegated_actor": "oidc:mallory",
                    "approval_scope": "00000000-0000-0000-0000-000000000001",
                    "payload_digest": format!("sha256:{}", "1".repeat(64)),
                    "decision": "approve",
                    "reason": "spoofed_delegated"
                }
            }),
        )
        .send()
        .await
        .expect("forged delegated_actor payload request");
        assert!(
            matches!(
                forged_delegated_resp.status(),
                StatusCode::BAD_REQUEST | StatusCode::FORBIDDEN
            ),
            "browser delegated_actor forgery must fail closed, got {}",
            forged_delegated_resp.status()
        );

        // Legitimate command routes over authenticated per-operator daemon IPC handshake
        let ok_resp = with_json(
            client
                .post(format!("{web_base}/api/v1/command/ResolveActionApproval"))
                .header("cookie", &cookie_hdr)
                .header("origin", &web_base)
                .header("sec-fetch-site", "same-origin")
                .header("x-unleash-csrf", &csrf),
            &json!({
                "project_id": null,
                "aggregate_id": uuid::Uuid::from_u128(0xAA00_0001 + idx as u128),
                "expected_revision": 0,
                "command_id": uuid::Uuid::from_u128(0xCC00_0001 + idx as u128),
                "payload": {
                    "action_id": uuid::Uuid::from_u128(0xAA00_0001 + idx as u128),
                    "approval_scope": "00000000-0000-0000-0000-000000000001",
                    "payload_digest": format!("sha256:{}", "2".repeat(64)),
                    "decision": "approve",
                    "reason": format!("approved by {sub}")
                }
            }),
        )
        .send()
        .await
        .expect("legitimate ResolveActionApproval");
        assert_eq!(ok_resp.status(), 200);
    }

    {
        let st = daemon.state.lock().expect("lock");
        assert_eq!(st.received_commands.len(), 2);
        assert!(
            st.received_hellos.iter().any(|h| h
                .capabilities
                .iter()
                .any(|c| c == "unleash.operator:oidc:alice")),
            "AUD-UNL-022: unleash-web must attest oidc:alice in IPC Hello capabilities: {:?}",
            st.received_hellos
        );
        assert!(
            st.received_hellos.iter().any(|h| h
                .capabilities
                .iter()
                .any(|c| c == "unleash.operator:oidc:bob")),
            "AUD-UNL-022: unleash-web must attest oidc:bob in IPC Hello capabilities: {:?}",
            st.received_hellos
        );
    }

    server.shutdown().await;
}

/// CDX-UNL-008 + CDX-UNL-031 :
/// 1. Un utilisateur OIDC admis avec le seul rôle `unleash-viewer` obtient `read_only = true` :
///    les lectures (`GET /api/v1/operations`, `POST /api/v1/query/ListProjects`) réussissent (`200`),
///    tandis que toute mutation (`POST /api/v1/command/*`) et tout import secret
///    (`POST /api/v1/secrets/import-write-only`) sont refusés `403 Forbidden` sans toucher le daemon.
/// 2. Un opérateur (`unleash-operator`) exécute `BeginSecretImport` puis un second opérateur ne peut
///    pas consommer sa session d'import (`403 Forbidden`), alors que le propriétaire la consomme (`200`).
#[tokio::test]
async fn t_cdx_unl_008_and_031_oidc_viewer_readonly_and_secret_import_owner_binding() {
    let pki = TestPki::generate();
    let client_id = "unleash-web-viewer-test";
    let client_secret = "oidc-viewer-secret-0123456789abcdef";
    let idp = LocalHttpsIdp::start(&pki, client_id, client_secret).await;
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x0008_0031));

    let secret_dir = local_test_dir("oidc-viewer-secret").expect("secret dir");
    let secret_path = secret_dir.path().join("oidc_viewer_secret");
    std::fs::write(&secret_path, format!("{client_secret}\n")).expect("write secret");
    std::fs::set_permissions(&secret_path, std::fs::Permissions::from_mode(0o600)).expect("chmod");

    let cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        auth_mode: AuthMode::Oidc,
        allow_web_secret_write_only: true,
        tls: Some(WebTlsConfig {
            cert_file: pki.server_cert_path.clone(),
            key_file: pki.server_key_path.clone(),
        }),
        auth: WebAuthConfig {
            oidc: Some(OidcAuthConfig {
                issuer_url: idp.issuer.clone(),
                client_id: client_id.to_owned(),
                client_secret_file: Some(secret_path),
                ca_cert_file: Some(pki.ca_cert_path.clone()),
                scopes: vec![
                    String::from("openid"),
                    String::from("profile"),
                    String::from("email"),
                ],
                allowed_roles: vec![
                    String::from("unleash-operator"),
                    String::from("unleash-viewer"),
                ],
                read_only_roles: Vec::new(),
                allowed_subjects: Vec::new(),
                ..OidcAuthConfig::default()
            }),
            ..WebAuthConfig::default()
        },
        ..WebConfig::default()
    };

    let keyring = std::sync::Arc::new(unleash_platform::LocalSecureKeyring::new());
    let server = RunningWebServer::start(
        cfg,
        daemon.client_config(),
        WebServerOptions {
            keyring: Some(keyring as std::sync::Arc<dyn unleash_platform::KeyringPort>),
            ..WebServerOptions::default()
        },
    )
    .await;
    let web_base = format!("https://{}", server.addr);
    let client = pki.https_client();

    // --- 1. Viewer admis -> lecture OK, mutations et import secrets refusés 403 sans toucher le daemon ---
    idp.set_behavior(TokenBehavior {
        alg: SigningAlg::EdDsa,
        sub: String::from("viewer-user"),
        preferred_username: Some(String::from("viewer")),
        access_realm_roles: vec![String::from("unleash-viewer")],
        ..TokenBehavior::default()
    });
    let (cb_viewer, _, _, _) = run_oidc_login_and_callback(&client, &web_base, &idp).await;
    assert_eq!(cb_viewer.status(), 302);
    let (viewer_tok, _) =
        extract_set_cookie_pair(&cb_viewer, SECURE_SESSION_COOKIE_NAME).expect("viewer cookie");
    let viewer_cookie = format!("{SECURE_SESSION_COOKIE_NAME}={viewer_tok}");

    let status_resp = client
        .get(format!("{web_base}/api/v1/auth/status"))
        .header("cookie", &viewer_cookie)
        .send()
        .await
        .expect("viewer status");
    assert_eq!(status_resp.status(), 200);
    let viewer_status: WebAuthStatus = recv_json(status_resp).await;
    assert!(viewer_status.authenticated);
    assert!(
        viewer_status.read_only,
        "unleash-viewer doit être marqué read_only=true"
    );
    assert!(
        !viewer_status.capabilities.secret_write_only,
        "secret_write_only doit être false pour un viewer"
    );
    let viewer_csrf = viewer_status.csrf_token.expect("viewer csrf");

    let ops_resp = client
        .get(format!("{web_base}/api/v1/operations"))
        .header("cookie", &viewer_cookie)
        .send()
        .await
        .expect("viewer operations");
    assert_eq!(ops_resp.status(), 200);

    let query_resp = with_json(
        client
            .post(format!("{web_base}/api/v1/query/ListProjects"))
            .header("cookie", &viewer_cookie)
            .header("origin", &web_base)
            .header("sec-fetch-site", "same-origin")
            .header("x-unleash-csrf", &viewer_csrf),
        &json!({ "project_id": null, "payload": {} }),
    )
    .send()
    .await
    .expect("viewer query");
    assert_eq!(query_resp.status(), 200);

    let viewer_cmd_resp = with_json(
        client
            .post(format!("{web_base}/api/v1/command/CreateProject"))
            .header("cookie", &viewer_cookie)
            .header("origin", &web_base)
            .header("sec-fetch-site", "same-origin")
            .header("x-unleash-csrf", &viewer_csrf),
        &json!({
            "project_id": null,
            "aggregate_id": uuid::Uuid::from_u128(0x0008_0001),
            "expected_revision": 0,
            "command_id": uuid::Uuid::from_u128(0x0008_0002),
            "payload": { "name": "viewer-must-not-create" }
        }),
    )
    .send()
    .await
    .expect("viewer create project");
    assert_eq!(
        viewer_cmd_resp.status(),
        403,
        "CDX-UNL-008: un viewer ne doit jamais pouvoir exécuter une mutation"
    );

    let viewer_secret_resp = with_json(
        client
            .post(format!("{web_base}/api/v1/secrets/import-write-only"))
            .header("cookie", &viewer_cookie)
            .header("origin", &web_base)
            .header("sec-fetch-site", "same-origin")
            .header("x-unleash-csrf", &viewer_csrf),
        &json!({
            "import_session_id": "00000000-0000-0000-0000-000000000099",
            "secret_ref_id": "provider-openai",
            "purpose": "api_key",
            "secret_value": "viewer-secret-refused"
        }),
    )
    .send()
    .await
    .expect("viewer secret import");
    assert_eq!(
        viewer_secret_resp.status(),
        403,
        "CDX-UNL-008: un viewer ne doit jamais pouvoir importer un secret"
    );
    assert!(
        daemon
            .state
            .lock()
            .expect("lock")
            .received_commands
            .is_empty(),
        "aucune commande ne doit atteindre le daemon depuis un viewer"
    );

    // --- 2. Opérateur A crée une session BeginSecretImport ; Opérateur B est refusé 403 (CDX-UNL-031) ---
    let mut sessions = Vec::new();
    for sub in ["op-alice", "op-bob"] {
        idp.set_behavior(TokenBehavior {
            alg: SigningAlg::EdDsa,
            sub: sub.to_owned(),
            preferred_username: Some(sub.to_owned()),
            access_realm_roles: vec![String::from("unleash-operator")],
            ..TokenBehavior::default()
        });
        let (cb, _, _, _) = run_oidc_login_and_callback(&client, &web_base, &idp).await;
        assert_eq!(cb.status(), 302);
        let (tok, _) = extract_set_cookie_pair(&cb, SECURE_SESSION_COOKIE_NAME).expect("op cookie");
        let cookie = format!("{SECURE_SESSION_COOKIE_NAME}={tok}");
        let st: WebAuthStatus = recv_json(
            client
                .get(format!("{web_base}/api/v1/auth/status"))
                .header("cookie", &cookie)
                .send()
                .await
                .expect("op status"),
        )
        .await;
        assert!(!st.read_only);
        sessions.push((cookie, st.csrf_token.expect("op csrf")));
    }
    let (alice_cookie, alice_csrf) = &sessions[0];
    let (bob_cookie, bob_csrf) = &sessions[1];

    let import_agg_id = uuid::Uuid::from_u128(0x0031_0001);
    let begin_resp = with_json(
        client
            .post(format!("{web_base}/api/v1/command/BeginSecretImport"))
            .header("cookie", alice_cookie)
            .header("origin", &web_base)
            .header("sec-fetch-site", "same-origin")
            .header("x-unleash-csrf", alice_csrf),
        &json!({
            "project_id": null,
            "aggregate_id": import_agg_id,
            "expected_revision": 0,
            "command_id": uuid::Uuid::from_u128(0x0031_0002),
            "payload": {
                "target_id": "provider-openai-alice",
                "purpose": "api_key"
            }
        }),
    )
    .send()
    .await
    .expect("alice BeginSecretImport");
    assert_eq!(begin_resp.status(), 200);

    // Bob tente de consommer la session d'Alice -> 403 Forbidden.
    let bob_steal = with_json(
        client
            .post(format!("{web_base}/api/v1/secrets/import-write-only"))
            .header("cookie", bob_cookie)
            .header("origin", &web_base)
            .header("sec-fetch-site", "same-origin")
            .header("x-unleash-csrf", bob_csrf),
        &json!({
            "import_session_id": import_agg_id.to_string(),
            "secret_ref_id": "provider-openai-alice",
            "purpose": "api_key",
            "secret_value": "bob-injected-value"
        }),
    )
    .send()
    .await
    .expect("bob steal import");
    assert_eq!(
        bob_steal.status(),
        403,
        "CDX-UNL-031: un autre opérateur ne doit pas pouvoir consommer la session d'import d'Alice"
    );

    // Alice consomme légitimement sa session -> 200 Completed ; un rejeu est ensuite rejeté 400.
    let alice_import = with_json(
        client
            .post(format!("{web_base}/api/v1/secrets/import-write-only"))
            .header("cookie", alice_cookie)
            .header("origin", &web_base)
            .header("sec-fetch-site", "same-origin")
            .header("x-unleash-csrf", alice_csrf),
        &json!({
            "import_session_id": import_agg_id.to_string(),
            "secret_ref_id": "provider-openai-alice",
            "purpose": "api_key",
            "secret_value": "alice-legit-secret"
        }),
    )
    .send()
    .await
    .expect("alice import");
    assert_eq!(alice_import.status(), 200);

    let alice_replay = with_json(
        client
            .post(format!("{web_base}/api/v1/secrets/import-write-only"))
            .header("cookie", alice_cookie)
            .header("origin", &web_base)
            .header("sec-fetch-site", "same-origin")
            .header("x-unleash-csrf", alice_csrf),
        &json!({
            "import_session_id": import_agg_id.to_string(),
            "secret_ref_id": "provider-openai-alice",
            "purpose": "api_key",
            "secret_value": "alice-replay-secret"
        }),
    )
    .send()
    .await
    .expect("alice replay import");
    assert_eq!(alice_replay.status(), 400);

    server.shutdown().await;
}

/// M47 Extension Test (`unleash-web` HA + OIDC RBAC exhaustif) :
/// Authentifie un utilisateur OIDC `unleash-viewer` (`read_only = true`) sur le Pod A avec
/// `session_signing_key_file` partagé (`u1.*`), arrête le Pod A, bascule sur le Pod B, puis
/// parcourt les 200 opérations `exposed_gui_operations()` :
/// - 100 % des `Query` retournent `200 OK` sur le Pod B ;
/// - 100 % des `Command` retournent `403 Forbidden` sur le Pod B (`0` commande transmise au daemon) ;
/// - `POST /api/v1/markdown` retourne `200 OK` et `POST /api/v1/secrets/import-write-only` retourne `403` ;
/// - aucune élévation de privilèges lors du failover Pod A -> Pod B.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_m47_ext_oidc_viewer_all_200_ops_ha_failover_zero_privilege_escalation() {
    use unleash_gui_core::exposed_gui_operations;
    use unleash_protocol::OperationKind;

    let pki = TestPki::generate();
    let client_id = "unleash-web-ha-viewer-200";
    let client_secret = "oidc-ha-viewer-secret-0123456789abcdef";
    let idp = LocalHttpsIdp::start(&pki, client_id, client_secret).await;
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x0047_0200));

    let secret_dir = local_test_dir("oidc-ha-viewer-200").expect("secret dir");
    let secret_path = secret_dir.path().join("oidc_secret");
    std::fs::write(&secret_path, format!("{client_secret}\n")).expect("write secret");
    std::fs::set_permissions(&secret_path, std::fs::Permissions::from_mode(0o600)).expect("chmod");

    let signing_key_path = secret_dir.path().join("ha_session.key");
    std::fs::write(
        &signing_key_path,
        "4747474747474747474747474747474747474747474747474747474747474747",
    )
    .expect("write signing key");
    std::fs::set_permissions(&signing_key_path, std::fs::Permissions::from_mode(0o600))
        .expect("chmod signing key");

    let make_cfg = || WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        auth_mode: AuthMode::Oidc,
        allow_web_secret_write_only: true,
        session_signing_key_file: Some(signing_key_path.clone()),
        tls: Some(WebTlsConfig {
            cert_file: pki.server_cert_path.clone(),
            key_file: pki.server_key_path.clone(),
        }),
        auth: WebAuthConfig {
            oidc: Some(OidcAuthConfig {
                issuer_url: idp.issuer.clone(),
                client_id: client_id.to_owned(),
                client_secret_file: Some(secret_path.clone()),
                ca_cert_file: Some(pki.ca_cert_path.clone()),
                scopes: vec![
                    String::from("openid"),
                    String::from("profile"),
                    String::from("email"),
                ],
                allowed_roles: vec![
                    String::from("unleash-operator"),
                    String::from("unleash-viewer"),
                ],
                read_only_roles: vec![String::from("audit-reader")],
                allowed_subjects: Vec::new(),
                ..OidcAuthConfig::default()
            }),
            ..WebAuthConfig::default()
        },
        ..WebConfig::default()
    };

    let pod_a = RunningWebServer::start(
        make_cfg(),
        daemon.client_config(),
        WebServerOptions::default(),
    )
    .await;
    let pod_b = RunningWebServer::start(
        make_cfg(),
        daemon.client_config(),
        WebServerOptions::default(),
    )
    .await;
    let base_a = format!("https://{}", pod_a.addr);
    let base_b = format!("https://{}", pod_b.addr);
    let client = pki.https_client();

    idp.set_behavior(TokenBehavior {
        alg: SigningAlg::EdDsa,
        sub: String::from("viewer-ha-200"),
        preferred_username: Some(String::from("auditeur-ha")),
        access_realm_roles: vec![String::from("unleash-viewer")],
        ..TokenBehavior::default()
    });
    let (cb_viewer, _, _, _) = run_oidc_login_and_callback(&client, &base_a, &idp).await;
    assert_eq!(cb_viewer.status(), 302);
    let (viewer_tok, _) = extract_set_cookie_pair(&cb_viewer, SECURE_SESSION_COOKIE_NAME)
        .expect("signed viewer cookie");
    assert!(
        viewer_tok.starts_with("u1."),
        "le cookie HA OIDC doit être signé en v1 (`u1.*`)"
    );
    let viewer_cookie = format!("{SECURE_SESSION_COOKIE_NAME}={viewer_tok}");

    // Arrêt du Pod A émetteur -> bascule complète vers Pod B.
    pod_a.shutdown().await;

    let status_b_resp = client
        .get(format!("{base_b}/api/v1/auth/status"))
        .header("cookie", &viewer_cookie)
        .send()
        .await
        .expect("viewer status on pod B");
    assert_eq!(status_b_resp.status(), 200);
    let status_b: WebAuthStatus = recv_json(status_b_resp).await;
    assert!(status_b.authenticated);
    assert!(
        status_b.read_only,
        "read_only=true doit être strictement préservé après failover Pod A -> Pod B"
    );
    assert!(!status_b.capabilities.secret_write_only);
    let csrf_b = status_b.csrf_token.expect("csrf pod B");

    let ops = exposed_gui_operations();
    assert_eq!(ops.len(), 200);
    let mut query_ok = 0usize;
    let mut command_denied = 0usize;
    let mut stream_count = 0usize;

    for (idx, op) in ops.iter().enumerate() {
        match op.kind() {
            OperationKind::Query => {
                let resp = with_json(
                    client
                        .post(format!("{base_b}/api/v1/query/{}", op.as_str()))
                        .header("cookie", &viewer_cookie)
                        .header("origin", &base_b)
                        .header("sec-fetch-site", "same-origin")
                        .header("x-unleash-csrf", &csrf_b),
                    &json!({ "project_id": null, "payload": {} }),
                )
                .send()
                .await
                .expect("viewer query on pod B");
                assert_eq!(
                    resp.status(),
                    200,
                    "Query {} doit rester accessible (200) au viewer après failover HA",
                    op.as_str()
                );
                query_ok += 1;
            }
            OperationKind::Command => {
                let resp = with_json(
                    client
                        .post(format!("{base_b}/api/v1/command/{}", op.as_str()))
                        .header("cookie", &viewer_cookie)
                        .header("origin", &base_b)
                        .header("sec-fetch-site", "same-origin")
                        .header("x-unleash-csrf", &csrf_b),
                    &json!({
                        "project_id": null,
                        "aggregate_id": uuid::Uuid::from_u128(0x4700_0000 + idx as u128),
                        "expected_revision": 0,
                        "command_id": uuid::Uuid::from_u128(0x4800_0000 + idx as u128),
                        "payload": {}
                    }),
                )
                .send()
                .await
                .expect("viewer command on pod B");
                assert_eq!(
                    resp.status(),
                    403,
                    "Command {} doit être strictement refusée (403) au viewer après failover HA",
                    op.as_str()
                );
                command_denied += 1;
            }
            OperationKind::Stream => {
                stream_count += 1;
            }
            other => panic!("OperationKind inattendu : {other:?}"),
        }
    }
    assert_eq!(query_ok + command_denied + stream_count, 200);
    assert!(query_ok >= 60 && command_denied >= 100 && stream_count == 1);

    let md_resp = with_json(
        client
            .post(format!("{base_b}/api/v1/markdown"))
            .header("cookie", &viewer_cookie)
            .header("origin", &base_b)
            .header("sec-fetch-site", "same-origin")
            .header("x-unleash-csrf", &csrf_b),
        &json!({ "markdown": "# Rapport lecture seule\n\n- Conforme" }),
    )
    .send()
    .await
    .expect("viewer markdown on pod B");
    assert_eq!(md_resp.status(), 200);

    let secret_resp = with_json(
        client
            .post(format!("{base_b}/api/v1/secrets/import-write-only"))
            .header("cookie", &viewer_cookie)
            .header("origin", &base_b)
            .header("sec-fetch-site", "same-origin")
            .header("x-unleash-csrf", &csrf_b),
        &json!({
            "import_session_id": "00000000-0000-0000-0000-000000000047",
            "secret_ref_id": "provider-gemini",
            "purpose": "api_key",
            "secret_value": "viewer-ha-must-fail"
        }),
    )
    .send()
    .await
    .expect("viewer secret import on pod B");
    assert_eq!(secret_resp.status(), 403);

    assert!(
        daemon
            .state
            .lock()
            .expect("lock")
            .received_commands
            .is_empty(),
        "0 commande ne doit atteindre le daemon depuis un viewer après failover HA"
    );

    pod_b.shutdown().await;
}

/// OPUS-025 : `prod-ha` sert `unleash-web` sur 3 réplicas sans affinité. Le login amorcé sur le
/// Pod A doit aboutir quand l'`IdP` renvoie le navigateur vers le Pod B ; une clé différente, un
/// cookie altéré ou un autre `state` restent refusés `401` avant tout appel au `token_endpoint`,
/// et le rejeu du même callback sur le Pod C échoue (code à usage unique côté `IdP`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_opus_025_oidc_login_on_pod_a_callback_on_pod_b_with_shared_key() {
    let pki = TestPki::generate();
    let client_id = "unleash-web-opus-025";
    let client_secret = "oidc-opus-025-secret-0123456789abcdef";
    let idp = LocalHttpsIdp::start(&pki, client_id, client_secret).await;
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x0025_0025));
    let dir = local_test_dir("opus-025-oidc-ha").expect("dir");
    let write_0600 = |name: &str, contents: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, contents).expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        path
    };
    let secret_path = write_0600("oidc_secret", &format!("{client_secret}\n"));
    let shared_key = write_0600("shared.key", &"25".repeat(32));
    let foreign_key = write_0600("foreign.key", &"52".repeat(32));
    let cfg = |key: &Path| WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        auth_mode: AuthMode::Oidc,
        session_signing_key_file: Some(key.to_path_buf()),
        tls: Some(WebTlsConfig {
            cert_file: pki.server_cert_path.clone(),
            key_file: pki.server_key_path.clone(),
        }),
        auth: WebAuthConfig {
            oidc: Some(OidcAuthConfig {
                issuer_url: idp.issuer.clone(),
                client_id: client_id.to_owned(),
                client_secret_file: Some(secret_path.clone()),
                ca_cert_file: Some(pki.ca_cert_path.clone()),
                allowed_roles: vec![String::from("unleash-operator")],
                ..OidcAuthConfig::default()
            }),
            ..WebAuthConfig::default()
        },
        ..WebConfig::default()
    };
    let start = |key: &Path| {
        RunningWebServer::start(
            cfg(key),
            daemon.client_config(),
            WebServerOptions::default(),
        )
    };
    let pod_a = start(&shared_key).await;
    let pod_b = start(&shared_key).await;
    let pod_c = start(&shared_key).await;
    let pod_x = start(&foreign_key).await;
    let client = pki.https_client();

    let login = client
        .get(format!("https://{}/api/v1/auth/oidc/login", pod_a.addr))
        .send()
        .await
        .expect("login A");
    assert_eq!(login.status(), 302);
    let (tx_cookie, _) =
        extract_set_cookie_pair(&login, SECURE_OIDC_TX_COOKIE_NAME).expect("tx cookie");
    let location = login
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .expect("location")
        .to_owned();
    let (code, state) = idp.mint_authorization_code(&location);
    let callback = |pod: SocketAddr, state: &str, cookie: &str| {
        client
            .get(format!(
                "https://{pod}/api/v1/auth/oidc/callback?code={code}&state={state}"
            ))
            .header("cookie", format!("{SECURE_OIDC_TX_COOKIE_NAME}={cookie}"))
            .send()
    };

    let calls_before = idp.state.token_exchange_calls.load(Ordering::Relaxed);
    let mid = tx_cookie.len() / 2;
    let flipped = if &tx_cookie[mid..=mid] == "A" {
        "B"
    } else {
        "A"
    };
    let tampered = format!("{}{flipped}{}", &tx_cookie[..mid], &tx_cookie[mid + 1..]);
    for (pod, st, cookie, case) in [
        (
            pod_x.addr,
            state.as_str(),
            tx_cookie.as_str(),
            "clé étrangère",
        ),
        (
            pod_b.addr,
            state.as_str(),
            tampered.as_str(),
            "cookie altéré",
        ),
        (
            pod_b.addr,
            "autre-state",
            tx_cookie.as_str(),
            "state d'une autre transaction",
        ),
    ] {
        let resp = callback(pod, st, cookie).await.expect("callback négatif");
        assert_eq!(resp.status(), 401, "{case}");
        assert!(extract_set_cookie_pair(&resp, SECURE_SESSION_COOKIE_NAME).is_none());
    }
    assert_eq!(
        idp.state.token_exchange_calls.load(Ordering::Relaxed),
        calls_before,
        "aucun échange de code avant validation de la transaction"
    );

    let on_b = callback(pod_b.addr, &state, &tx_cookie)
        .await
        .expect("callback B");
    assert_eq!(
        on_b.status(),
        302,
        "OPUS-025 : le callback routé vers un autre réplica doit aboutir"
    );
    let (session, _) =
        extract_set_cookie_pair(&on_b, SECURE_SESSION_COOKIE_NAME).expect("session B");
    assert!(session.starts_with("u1."), "session signée multi-Pod");

    let replay = callback(pod_c.addr, &state, &tx_cookie)
        .await
        .expect("rejeu C");
    assert_eq!(replay.status(), 401, "rejeu refusé : code à usage unique");

    let status = client
        .get(format!("https://{}/api/v1/auth/status", pod_c.addr))
        .header("cookie", format!("{SECURE_SESSION_COOKIE_NAME}={session}"))
        .send()
        .await
        .expect("status C");
    assert_eq!(status.status(), 200);
    let status: WebAuthStatus = recv_json(status).await;
    assert!(status.authenticated);
    assert_eq!(status.actor_label.as_deref(), Some("oidc:user-42"));

    for pod in [pod_a, pod_b, pod_c, pod_x] {
        pod.shutdown().await;
    }
}

#[test]
fn m55_oidc_extracts_workspaces_from_affectation_when_groups_absent() {
    let cfg = OidcAuthConfig {
        issuer_url: String::from("https://sso.ovpt.test/realms/main"),
        client_id: String::from("unleash-web"),
        workspace_claim_paths: vec![String::from("groups"), String::from("affectation")],
        workspace_deny_patterns: vec![
            String::from("offline_access"),
            String::from("default-roles-*"),
        ],
        ..OidcAuthConfig::default()
    };

    // No `groups` claim at all — only `affectation` (with role suffix, Keycloak path & accents).
    let claims = json!({
        "sub": "user-w",
        "affectation": [
            "/workspaces/ws-rh:editor",
            "Direction Financière",
            "offline_access",
            "default-roles-ovpt"
        ]
    });
    let resolved = unleash_web::auth::oidc::extract_workspaces_from_claims(&claims, &cfg);
    assert_eq!(resolved, vec!["ws-rh", "direction-financiere"]);

    // Delimited string `affectation` without `groups`
    let delimited_cfg = OidcAuthConfig {
        workspace_value_delimiter: Some(String::from(";")),
        ..cfg
    };
    let delimited_claims = json!({
        "sub": "user-w",
        "affectation": "ws-rh;ws-juridique:viewer;public"
    });
    let resolved_delimited =
        unleash_web::auth::oidc::extract_workspaces_from_claims(&delimited_claims, &delimited_cfg);
    assert_eq!(resolved_delimited, vec!["ws-rh", "ws-juridique", "public"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m55_oidc_standalone_resolves_affectation_and_blocks_unauthorized_workspace_with_403() {
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x2700_5501));
    let pki = TestPki::generate();
    let client_id = "unleash-web-m55";
    let client_secret = "secret-m55-affectation";
    let idp = LocalHttpsIdp::start(&pki, client_id, client_secret).await;
    let secret_dir = local_test_dir("oidc-m55-affectation").expect("secret dir");
    let secret_path = secret_dir.path().join("client_secret");
    std::fs::write(&secret_path, format!("{client_secret}\n")).expect("write secret");
    std::fs::set_permissions(&secret_path, std::fs::Permissions::from_mode(0o600)).expect("chmod");

    let cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        auth_mode: AuthMode::Oidc,
        tls: Some(WebTlsConfig {
            cert_file: pki.server_cert_path.clone(),
            key_file: pki.server_key_path.clone(),
        }),
        auth: WebAuthConfig {
            oidc: Some(OidcAuthConfig {
                issuer_url: idp.issuer.clone(),
                client_id: client_id.to_owned(),
                client_secret_file: Some(secret_path.clone()),
                ca_cert_file: Some(pki.ca_cert_path.clone()),
                scopes: vec![
                    String::from("openid"),
                    String::from("profile"),
                    String::from("email"),
                ],
                allowed_roles: vec![String::from("unleash-operator")],
                read_only_roles: Vec::new(),
                allowed_subjects: Vec::new(),
                workspace_claim_paths: vec![String::from("groups"), String::from("affectation")],
                ..OidcAuthConfig::default()
            }),
            ..WebAuthConfig::default()
        },
        ..WebConfig::default()
    };

    let server =
        RunningWebServer::start(cfg, daemon.client_config(), WebServerOptions::default()).await;
    let web_base = format!("https://{}", server.addr);
    let client = pki.https_client();

    // Token carries ONLY `affectation` (NO `groups` claim at all!)
    let mut extra = serde_json::Map::new();
    extra.insert(String::from("affectation"), json!(["ws-rh", "ws-finance"]));
    idp.set_behavior(TokenBehavior {
        sub: String::from("user-w-oidc"),
        name: Some(String::from("Utilisateur W")),
        access_realm_roles: vec![String::from("unleash-operator")],
        extra_id_claims: extra.clone(),
        ..TokenBehavior::default()
    });

    let (cb_resp, _code, _state, _tx_cookie) =
        run_oidc_login_and_callback(&client, &web_base, &idp).await;
    assert_eq!(cb_resp.status(), 302);
    let (session_tok, _raw) =
        extract_set_cookie_pair(&cb_resp, SECURE_SESSION_COOKIE_NAME).expect("session cookie");

    // 1. Auth status exposes resolved workspaces from `affectation` (groups absent)
    let status_resp = client
        .get(format!("{web_base}/api/v1/auth/status"))
        .header(
            "cookie",
            format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
        )
        .send()
        .await
        .expect("status");
    assert_eq!(status_resp.status(), 200);
    let status_json: Value =
        serde_json::from_str(&status_resp.text().await.expect("text")).expect("status json");
    let csrf = status_json
        .get("csrf_token")
        .and_then(Value::as_str)
        .expect("csrf")
        .to_owned();
    let scope = status_json
        .get("data_workspace_scope")
        .expect("data_workspace_scope");
    assert_eq!(
        scope.get("authorized_workspaces"),
        Some(&json!(["ws-rh", "ws-finance"]))
    );
    assert_eq!(scope.get("slug").and_then(Value::as_str), Some("ws-rh"));
    assert_eq!(scope.get("label").and_then(Value::as_str), Some("RH"));

    // 2. Query targeting authorized workspace `ws-finance` -> 200 OK
    let ok_query = with_json(
        client
            .post(format!("{web_base}/api/v1/query/GetDaemonStatus"))
            .header("origin", &web_base)
            .header("sec-fetch-site", "same-origin")
            .header(
                "cookie",
                format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
            )
            .header("x-unleash-csrf", &csrf)
            .header("x-unleash-workspace", "ws-finance"),
        &json!({ "project_id": null, "payload": {} }),
    )
    .send()
    .await
    .expect("ok ws query");
    assert_eq!(ok_query.status(), 200);

    // 3. Query targeting unauthorized workspace `ws-rd` -> 403 Forbidden!
    let forbidden_query = with_json(
        client
            .post(format!("{web_base}/api/v1/query/GetDaemonStatus"))
            .header("origin", &web_base)
            .header("sec-fetch-site", "same-origin")
            .header(
                "cookie",
                format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
            )
            .header("x-unleash-csrf", &csrf)
            .header("x-unleash-workspace", "ws-rd"),
        &json!({ "project_id": null, "payload": {} }),
    )
    .send()
    .await
    .expect("forbidden ws query");
    assert_eq!(
        forbidden_query.status(),
        403,
        "unauthorized X-Unleash-Workspace MUST return HTTP 403 Forbidden"
    );

    // 4. AUD-P5-UNLEASH-002: Omitting X-Unleash-Workspace on a multi-workspace session MUST fail closed (403)!
    let missing_ws_query = with_json(
        client
            .post(format!("{web_base}/api/v1/query/GetDaemonStatus"))
            .header("origin", &web_base)
            .header("sec-fetch-site", "same-origin")
            .header(
                "cookie",
                format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
            )
            .header("x-unleash-csrf", &csrf),
        &json!({ "project_id": null, "payload": {} }),
    )
    .send()
    .await
    .expect("missing ws query");
    assert_eq!(
        missing_ws_query.status(),
        403,
        "AUD-P5-UNLEASH-002: omitting X-Unleash-Workspace on multi-workspace session MUST return HTTP 403"
    );

    // 5. AUD-P5-UNLEASH-002: Unauthorized workspace_slug inside JSON payload MUST also return HTTP 403!
    let body_ws_forbidden = with_json(
        client
            .post(format!("{web_base}/api/v1/query/GetDaemonStatus"))
            .header("origin", &web_base)
            .header("sec-fetch-site", "same-origin")
            .header(
                "cookie",
                format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
            )
            .header("x-unleash-csrf", &csrf)
            .header("x-unleash-workspace", "ws-finance"),
        &json!({ "project_id": null, "payload": { "workspace_slug": "ws-rd" } }),
    )
    .send()
    .await
    .expect("body ws forbidden");
    assert_eq!(
        body_ws_forbidden.status(),
        403,
        "AUD-P5-UNLEASH-002: unauthorized workspace_slug in JSON payload MUST return HTTP 403"
    );

    // 4. M56 adversarial checks: SSE stream targeting unauthorized workspace -> 403 before stream open,
    //    command mutation targeting unauthorized or traversal workspace -> 403 with 0 commands sent to daemon!
    let forbidden_sse = client
        .get(format!("{web_base}/api/v1/events"))
        .header(
            "cookie",
            format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
        )
        .header("x-unleash-workspace", "ws-rd")
        .send()
        .await
        .expect("forbidden ws sse");
    assert_eq!(
        forbidden_sse.status(),
        403,
        "SSE stream for unauthorized X-Unleash-Workspace MUST fail closed with 403"
    );

    for bad_ws in ["ws-rd", "../ws-rh", "ws-finance;ws-rd", ""] {
        let mut req = client
            .post(format!("{web_base}/api/v1/command/CreateProject"))
            .header("origin", &web_base)
            .header("sec-fetch-site", "same-origin")
            .header(
                "cookie",
                format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
            )
            .header("x-unleash-csrf", &csrf);
        if !bad_ws.is_empty() {
            req = req.header("x-unleash-workspace", bad_ws);
            let resp = with_json(
                req,
                &json!({ "project_id": null, "payload": { "name": "Forbid" } }),
            )
            .send()
            .await
            .expect("bad ws command");
            assert_eq!(
                resp.status(),
                403,
                "mutation with bad X-Unleash-Workspace={bad_ws:?} MUST return 403"
            );
        }
    }
    assert!(
        daemon
            .state
            .lock()
            .expect("lock")
            .received_commands
            .is_empty(),
        "0 command must reach daemon when X-Unleash-Workspace is unauthorized or malformed"
    );

    // 6. AUD-P5-UNLEASH-002 (Blocker #2): Full server-side cross-workspace project & SSE isolation!
    // Create P_rh in ws-rh and P_finance in ws-finance, then prove ListProjects, GetProject,
    // ReviseProject and SSE /api/v1/events strictly isolate the two workspaces on the server.
    let p_rh = Uuid::new_v4();
    let p_fin = Uuid::new_v4();
    for (ws, pid, name) in [
        ("ws-rh", p_rh, "Projet RH Confidentiel"),
        ("ws-finance", p_fin, "Projet Finance Confidentiel"),
    ] {
        let cr = with_json(
            client
                .post(format!("{web_base}/api/v1/command/CreateProject"))
                .header("origin", &web_base)
                .header("sec-fetch-site", "same-origin")
                .header(
                    "cookie",
                    format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
                )
                .header("x-unleash-csrf", &csrf)
                .header("x-unleash-workspace", ws),
            &json!({
                "command_id": Uuid::new_v4(),
                "aggregate_id": pid,
                "project_id": pid,
                "expected_revision": 0,
                "payload": { "name": name }
            }),
        )
        .send()
        .await
        .expect("create scoped project");
        assert_eq!(cr.status(), 200, "CreateProject in {ws} MUST succeed");
    }

    // ListProjects with X-Unleash-Workspace: ws-finance MUST return ONLY P_finance (0 RH leak).
    let list_fin = with_json(
        client
            .post(format!("{web_base}/api/v1/query/ListProjects"))
            .header("origin", &web_base)
            .header("sec-fetch-site", "same-origin")
            .header(
                "cookie",
                format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
            )
            .header("x-unleash-csrf", &csrf)
            .header("x-unleash-workspace", "ws-finance"),
        &json!({ "project_id": null, "payload": {} }),
    )
    .send()
    .await
    .expect("list finance");
    assert_eq!(list_fin.status(), 200);
    let list_fin_json: Value =
        serde_json::from_str(&list_fin.text().await.expect("text")).expect("json");
    let fin_rows = list_fin_json["result"]["items"]
        .as_array()
        .expect("result items array");
    let fin_projects = list_fin_json["result"]["projects"]
        .as_array()
        .expect("result projects array");
    assert_eq!(fin_projects.len(), 1);
    assert_eq!(fin_projects[0]["project_id"], p_fin.to_string());
    assert_eq!(
        fin_rows.len(),
        1,
        "ws-finance ListProjects MUST strip ws-rh projects server-side"
    );
    assert_eq!(fin_rows[0]["project_id"], p_fin.to_string());

    // GetProject(P_rh) & ReviseProject(P_rh) under ws-finance MUST fail closed with 403!
    let cross_get = with_json(
        client
            .post(format!("{web_base}/api/v1/query/GetProject"))
            .header("origin", &web_base)
            .header("sec-fetch-site", "same-origin")
            .header(
                "cookie",
                format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
            )
            .header("x-unleash-csrf", &csrf)
            .header("x-unleash-workspace", "ws-finance"),
        &json!({ "project_id": p_rh, "payload": {} }),
    )
    .send()
    .await
    .expect("cross get");
    assert_eq!(
        cross_get.status(),
        403,
        "AUD-P5-UNLEASH-002: cross-workspace GetProject(P_rh) under ws-finance MUST return 403"
    );

    let cmds_before_cross = daemon.state.lock().expect("lock").received_commands.len();
    let cross_revise = with_json(
        client
            .post(format!("{web_base}/api/v1/command/ReviseProject"))
            .header("origin", &web_base)
            .header("sec-fetch-site", "same-origin")
            .header(
                "cookie",
                format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
            )
            .header("x-unleash-csrf", &csrf)
            .header("x-unleash-workspace", "ws-finance"),
        &json!({
            "command_id": Uuid::new_v4(),
            "aggregate_id": p_rh,
            "project_id": p_rh,
            "expected_revision": 1,
            "payload": { "name": "Pirated" }
        }),
    )
    .send()
    .await
    .expect("cross revise");
    assert_eq!(
        cross_revise.status(),
        403,
        "AUD-P5-UNLEASH-002: cross-workspace ReviseProject(P_rh) under ws-finance MUST return 403"
    );
    assert_eq!(
        daemon.state.lock().expect("lock").received_commands.len(),
        cmds_before_cross,
        "0 cross-workspace mutation may reach unleashd"
    );

    // SSE targeting P_rh under ws-finance MUST be rejected 403 before stream open!
    let cross_sse = client
        .get(format!(
            "{web_base}/api/v1/events?workspace=ws-finance&project_id={p_rh}"
        ))
        .header(
            "cookie",
            format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
        )
        .header("x-unleash-csrf", &csrf)
        .send()
        .await
        .expect("cross sse");
    assert_eq!(
        cross_sse.status(),
        403,
        "AUD-P5-UNLEASH-002: SSE stream for project P_rh under ws-finance MUST fail closed with 403"
    );

    // 7. Single-workspace OIDC session (`authorized_workspaces = ["ws-alpha"]`, len == 1):
    // omitting X-Unleash-Workspace on ListProjects, CreateProject, and GET /api/v1/events MUST ALSO return 403!
    let mut single_extra = serde_json::Map::new();
    single_extra.insert(String::from("affectation"), json!(["ws-alpha"]));
    idp.set_behavior(TokenBehavior {
        sub: String::from("user-single-ws"),
        name: Some(String::from("Utilisateur Alpha")),
        access_realm_roles: vec![String::from("unleash-operator")],
        extra_id_claims: single_extra,
        ..TokenBehavior::default()
    });
    let (cb_single, _, _, _) = run_oidc_login_and_callback(&client, &web_base, &idp).await;
    assert_eq!(cb_single.status(), 302);
    let (single_tok, _) =
        extract_set_cookie_pair(&cb_single, SECURE_SESSION_COOKIE_NAME).expect("single cookie");
    let st_single = client
        .get(format!("{web_base}/api/v1/auth/status"))
        .header(
            "cookie",
            format!("{SECURE_SESSION_COOKIE_NAME}={single_tok}"),
        )
        .send()
        .await
        .expect("single status");
    assert_eq!(st_single.status(), 200);
    let st_single_json: Value =
        serde_json::from_str(&st_single.text().await.expect("text")).expect("json");
    let single_csrf = st_single_json["csrf_token"]
        .as_str()
        .expect("csrf")
        .to_owned();

    let single_no_hdr_query = with_json(
        client
            .post(format!("{web_base}/api/v1/query/ListProjects"))
            .header("origin", &web_base)
            .header("sec-fetch-site", "same-origin")
            .header(
                "cookie",
                format!("{SECURE_SESSION_COOKIE_NAME}={single_tok}"),
            )
            .header("x-unleash-csrf", &single_csrf),
        &json!({ "project_id": null, "payload": {} }),
    )
    .send()
    .await
    .expect("single no hdr query");
    assert_eq!(
        single_no_hdr_query.status(),
        403,
        "AUD-P5-UNLEASH-002: single-workspace session omitting X-Unleash-Workspace on ListProjects MUST return 403"
    );

    let single_no_hdr_sse = client
        .get(format!("{web_base}/api/v1/events"))
        .header(
            "cookie",
            format!("{SECURE_SESSION_COOKIE_NAME}={single_tok}"),
        )
        .header("x-unleash-csrf", &single_csrf)
        .send()
        .await
        .expect("single no hdr sse");
    assert_eq!(
        single_no_hdr_sse.status(),
        403,
        "AUD-P5-UNLEASH-002: single-workspace session omitting X-Unleash-Workspace/?workspace on SSE MUST return 403"
    );

    // With X-Unleash-Workspace: ws-alpha, ListProjects succeeds and sees 0 ws-rh/ws-finance projects!
    let single_ok_list = with_json(
        client
            .post(format!("{web_base}/api/v1/query/ListProjects"))
            .header("origin", &web_base)
            .header("sec-fetch-site", "same-origin")
            .header(
                "cookie",
                format!("{SECURE_SESSION_COOKIE_NAME}={single_tok}"),
            )
            .header("x-unleash-csrf", &single_csrf)
            .header("x-unleash-workspace", "ws-alpha"),
        &json!({ "project_id": null, "payload": {} }),
    )
    .send()
    .await
    .expect("single ok list");
    assert_eq!(single_ok_list.status(), 200);
    let single_list_json: Value =
        serde_json::from_str(&single_ok_list.text().await.expect("text")).expect("json");
    assert_eq!(
        single_list_json["result"]["items"]
            .as_array()
            .expect("items array")
            .len(),
        0,
        "ws-alpha session MUST see 0 projects from ws-rh or ws-finance"
    );

    // 8. RBH-002: Global ListMissions & GetRun without project_id MUST isolate cross-workspace!
    let missions_fin = with_json(
        client
            .post(format!("{web_base}/api/v1/query/ListMissions"))
            .header("origin", &web_base)
            .header("sec-fetch-site", "same-origin")
            .header(
                "cookie",
                format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
            )
            .header("x-unleash-csrf", &csrf)
            .header("x-unleash-workspace", "ws-finance"),
        &json!({ "project_id": null, "payload": {} }),
    )
    .send()
    .await
    .expect("list missions finance");
    assert_eq!(missions_fin.status(), 200);
    let missions_fin_json: Value =
        serde_json::from_str(&missions_fin.text().await.expect("text")).expect("json");
    let fin_missions = missions_fin_json["result"]["missions"]
        .as_array()
        .expect("missions array");
    assert_eq!(
        fin_missions.len(),
        1,
        "RBH-002: ListMissions under ws-finance MUST strip ws-rh missions"
    );
    assert_eq!(fin_missions[0]["project_id"], p_fin.to_string());

    // GetRun without project_id returning a run owned by p_rh MUST return 403!
    let cross_get_run = with_json(
        client
            .post(format!("{web_base}/api/v1/query/GetRun"))
            .header("origin", &web_base)
            .header("sec-fetch-site", "same-origin")
            .header(
                "cookie",
                format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
            )
            .header("x-unleash-csrf", &csrf)
            .header("x-unleash-workspace", "ws-finance"),
        &json!({ "project_id": null, "payload": { "target_project_id": p_rh } }),
    )
    .send()
    .await
    .expect("cross get run");
    assert_eq!(
        cross_get_run.status(),
        403,
        "RBH-002: GetRun without project_id resolving to foreign workspace MUST return 403"
    );

    // RBH-002 anti-regression: project-scoped ListWorkflows, ListReports & GetOverview for owned `p_fin`
    // MUST preserve items that do not repeat `project_id` per row (NOT wiped to `[]`!).
    for (op_name, array_key) in [
        ("ListWorkflows", "items"),
        ("ListReports", "items"),
        ("GetOverview", "tasks"),
    ] {
        let scoped_resp = with_json(
            client
                .post(format!("{web_base}/api/v1/query/{op_name}"))
                .header("origin", &web_base)
                .header("sec-fetch-site", "same-origin")
                .header(
                    "cookie",
                    format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
                )
                .header("x-unleash-csrf", &csrf)
                .header("x-unleash-workspace", "ws-finance"),
            &json!({ "project_id": p_fin, "payload": {} }),
        )
        .send()
        .await
        .expect("scoped query");
        assert_eq!(
            scoped_resp.status(),
            200,
            "RBH-002: {op_name} scoped to owned p_fin MUST return 200"
        );
        let body: Value =
            serde_json::from_str(&scoped_resp.text().await.expect("text")).expect("json");
        let arr = body["result"][array_key]
            .as_array()
            .expect("scoped result array");
        assert!(
            !arr.is_empty(),
            "RBH-002: {op_name}(project_id=p_fin).{array_key} MUST NOT be wiped to [] for owned workspace project"
        );
    }

    // RBH-002 residual leak closures: unscoped detail/evidence/receipt/diff/snapshot queries MUST return 403!
    for op_name in [
        "GetConversation",
        "GetWorkflowVersion",
        "ReadEvidence",
        "CompareReports",
        "GetCommandReceipt",
        "GetVersionDiff",
        "GetSnapshot",
    ] {
        let unscoped_resp = with_json(
            client
                .post(format!("{web_base}/api/v1/query/{op_name}"))
                .header("origin", &web_base)
                .header("sec-fetch-site", "same-origin")
                .header(
                    "cookie",
                    format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
                )
                .header("x-unleash-csrf", &csrf)
                .header("x-unleash-workspace", "ws-finance"),
            &json!({ "project_id": null, "payload": { "target_project_id": p_rh } }),
        )
        .send()
        .await
        .expect("unscoped detail query");
        assert_eq!(
            unscoped_resp.status(),
            403,
            "RBH-002: {op_name} with project_id=null MUST fail-closed with 403 under workspace scope"
        );
    }

    // RBH-002 BLOCKER-1: ListVersionUsages MUST filter foreign ws-rh usages!
    let usages_resp = with_json(
        client
            .post(format!("{web_base}/api/v1/query/ListVersionUsages"))
            .header("origin", &web_base)
            .header("sec-fetch-site", "same-origin")
            .header(
                "cookie",
                format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
            )
            .header("x-unleash-csrf", &csrf)
            .header("x-unleash-workspace", "ws-finance"),
        &json!({ "project_id": null, "payload": {} }),
    )
    .send()
    .await
    .expect("list usages");
    assert_eq!(usages_resp.status(), 200);
    let usages_json: Value =
        serde_json::from_str(&usages_resp.text().await.expect("text")).expect("json");
    let usage_items = usages_json["result"]["items"]
        .as_array()
        .expect("usage items");
    assert_eq!(usage_items.len(), 1);
    assert_eq!(usage_items[0]["project_id"], json!(p_fin.to_string()));

    // RBH-002 BLOCKER-1: Mixed-scope GetSecretReferenceStatus & SearchRoles preserve global/user + owned p_fin,
    // strip foreign p_rh + non-global repository entries, and reject foreign scope_id / foreign GetRoleDraft with 403!
    let sec_resp = with_json(
        client
            .post(format!("{web_base}/api/v1/query/GetSecretReferenceStatus"))
            .header("origin", &web_base)
            .header("sec-fetch-site", "same-origin")
            .header(
                "cookie",
                format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
            )
            .header("x-unleash-csrf", &csrf)
            .header("x-unleash-workspace", "ws-finance"),
        &json!({ "project_id": null, "payload": {} }),
    )
    .send()
    .await
    .expect("secret status");
    assert_eq!(sec_resp.status(), 200);
    let sec_json: Value =
        serde_json::from_str(&sec_resp.text().await.expect("text")).expect("json");
    let sec_ids: Vec<&str> = sec_json["result"]["items"]
        .as_array()
        .expect("sec items")
        .iter()
        .filter_map(|it| it["secret_ref_id"].as_str())
        .collect();
    assert!(sec_ids.contains(&"sec-user-global"));
    assert!(sec_ids.contains(&format!("sec-{p_fin}").as_str()));
    assert!(!sec_ids.contains(&format!("sec-{p_rh}").as_str()));

    let roles_resp = with_json(
        client
            .post(format!("{web_base}/api/v1/query/SearchRoles"))
            .header("origin", &web_base)
            .header("sec-fetch-site", "same-origin")
            .header(
                "cookie",
                format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
            )
            .header("x-unleash-csrf", &csrf)
            .header("x-unleash-workspace", "ws-finance"),
        &json!({ "project_id": null, "payload": {} }),
    )
    .send()
    .await
    .expect("search roles");
    assert_eq!(roles_resp.status(), 200);
    let roles_json: Value =
        serde_json::from_str(&roles_resp.text().await.expect("text")).expect("json");
    let role_ids: Vec<&str> = roles_json["result"]["items"]
        .as_array()
        .expect("role items")
        .iter()
        .filter_map(|it| it["id"].as_str())
        .collect();
    assert!(role_ids.contains(&"role.builtin.reader"));
    assert!(role_ids.contains(&format!("role.proj.{p_fin}").as_str()));
    assert!(!role_ids.contains(&format!("role.proj.{p_rh}").as_str()));
    assert!(!role_ids.contains(&"role.repo.foreign"));

    for (op_name, payload) in [
        (
            "GetSecretReferenceStatus",
            json!({ "scope_kind": "project", "scope_id": p_rh }),
        ),
        (
            "GetClientCapabilities",
            json!({ "scope_kind": "project", "scope_id": p_rh }),
        ),
        ("GetRoleDraft", json!({ "target_project_id": p_rh })),
    ] {
        let denied = with_json(
            client
                .post(format!("{web_base}/api/v1/query/{op_name}"))
                .header("origin", &web_base)
                .header("sec-fetch-site", "same-origin")
                .header(
                    "cookie",
                    format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
                )
                .header("x-unleash-csrf", &csrf)
                .header("x-unleash-workspace", "ws-finance"),
            &json!({ "project_id": null, "payload": payload }),
        )
        .send()
        .await
        .expect("mixed scope denied");
        assert_eq!(
            denied.status(),
            403,
            "RBH-002 BLOCKER-1: {op_name} targeting foreign project MUST return 403"
        );
    }

    // RBH-002 BLOCKER-1: Studio & GuidedSetup mutations without owned project_id MUST return 403!
    for cmd_op in [
        "CreateRoleDraft",
        "SaveRoleDraft",
        "PublishRoleVersion",
        "CreateSkillDraft",
        "CreateGuidedSetupDraft",
        "ApplyGuidedSetup",
    ] {
        let denied_cmd = with_json(
            client
                .post(format!("{web_base}/api/v1/command/{cmd_op}"))
                .header("origin", &web_base)
                .header("sec-fetch-site", "same-origin")
                .header(
                    "cookie",
                    format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
                )
                .header("x-unleash-csrf", &csrf)
                .header("x-unleash-workspace", "ws-finance"),
            &json!({
                "command_id": Uuid::new_v4(),
                "aggregate_id": Uuid::new_v4(),
                "project_id": null,
                "expected_revision": 0,
                "payload": { "scope_kind": "project", "scope_owner_key": p_rh }
            }),
        )
        .send()
        .await
        .expect("studio/guided cmd");
        assert_eq!(
            denied_cmd.status(),
            403,
            "RBH-002 BLOCKER-1: {cmd_op} with project_id=null MUST return 403 under workspace scope"
        );
    }

    // Active workspace strictness: even though session is authorized for BOTH ws-finance and ws-rh,
    // sending workspace_slug="ws-rh" in payload while active header is ws-finance MUST return 403!
    let cross_active_ws = with_json(
        client
            .post(format!("{web_base}/api/v1/query/GetDaemonStatus"))
            .header("origin", &web_base)
            .header("sec-fetch-site", "same-origin")
            .header(
                "cookie",
                format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
            )
            .header("x-unleash-csrf", &csrf)
            .header("x-unleash-workspace", "ws-finance"),
        &json!({ "project_id": null, "payload": { "workspace_slug": "ws-rh" } }),
    )
    .send()
    .await
    .expect("cross active ws");
    assert_eq!(
        cross_active_ws.status(),
        403,
        "RBH-002: payload workspace_slug differing from active X-Unleash-Workspace MUST return 403"
    );

    // Even if caller supplies owned `p_fin` in envelope, foreign `conversation.project_id` or
    // `publication_project_id` in response MUST be rejected with 403!
    for op_name in ["GetConversation", "GetWorkflowVersion"] {
        let spoofed_resp = with_json(
            client
                .post(format!("{web_base}/api/v1/query/{op_name}"))
                .header("origin", &web_base)
                .header("sec-fetch-site", "same-origin")
                .header(
                    "cookie",
                    format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
                )
                .header("x-unleash-csrf", &csrf)
                .header("x-unleash-workspace", "ws-finance"),
            &json!({ "project_id": p_fin, "payload": { "target_project_id": p_rh } }),
        )
        .send()
        .await
        .expect("spoofed detail query");
        assert_eq!(
            spoofed_resp.status(),
            403,
            "RBH-002: {op_name} returning foreign project ownership MUST fail-closed with 403"
        );
    }

    // Unscoped GetOverview & GetActivitySnapshot under ws-finance MUST strip foreign recent_events
    // and sanitize cross-workspace counters (projects_count == 1, global active counters == 0).
    let overview_unscoped = with_json(
        client
            .post(format!("{web_base}/api/v1/query/GetOverview"))
            .header("origin", &web_base)
            .header("sec-fetch-site", "same-origin")
            .header(
                "cookie",
                format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
            )
            .header("x-unleash-csrf", &csrf)
            .header("x-unleash-workspace", "ws-finance"),
        &json!({ "project_id": null, "payload": {} }),
    )
    .send()
    .await
    .expect("overview unscoped");
    assert_eq!(overview_unscoped.status(), 200);
    let ov_json: Value =
        serde_json::from_str(&overview_unscoped.text().await.expect("text")).expect("json");
    assert_eq!(ov_json["result"]["projects_count"], json!(1));
    assert_eq!(ov_json["result"]["active_runs_count"], json!(0));
    assert_eq!(
        ov_json["result"]["tasks"].as_array().expect("tasks").len(),
        0
    );

    let act_unscoped = with_json(
        client
            .post(format!("{web_base}/api/v1/query/GetActivitySnapshot"))
            .header("origin", &web_base)
            .header("sec-fetch-site", "same-origin")
            .header(
                "cookie",
                format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
            )
            .header("x-unleash-csrf", &csrf)
            .header("x-unleash-workspace", "ws-finance"),
        &json!({ "project_id": null, "payload": {} }),
    )
    .send()
    .await
    .expect("activity unscoped");
    assert_eq!(act_unscoped.status(), 200);
    let act_json: Value =
        serde_json::from_str(&act_unscoped.text().await.expect("text")).expect("json");
    let recent = act_json["result"]["recent_events"]
        .as_array()
        .expect("recent_events");
    assert_eq!(
        recent.len(),
        1,
        "RBH-002: GetActivitySnapshot recent_events MUST strip foreign ws-rh events"
    );
    assert_eq!(recent[0]["project_id"], json!(p_fin.to_string()));
    assert_eq!(act_json["result"]["active_runs"], json!(0));

    // Nested workspace_slug inside JSON payload MUST also be rejected with 403!
    let nested_ws_resp = with_json(
        client
            .post(format!("{web_base}/api/v1/query/GetDaemonStatus"))
            .header("origin", &web_base)
            .header("sec-fetch-site", "same-origin")
            .header(
                "cookie",
                format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
            )
            .header("x-unleash-csrf", &csrf)
            .header("x-unleash-workspace", "ws-finance"),
        &json!({ "project_id": null, "payload": { "filter": { "workspace_slug": "ws-rd" } } }),
    )
    .send()
    .await
    .expect("nested ws payload");
    assert_eq!(nested_ws_resp.status(), 403);

    // Command with project_id: null targeting p_rh via aggregate_id MUST return 403!
    let cross_null_pid_cmd = with_json(
        client
            .post(format!("{web_base}/api/v1/command/ReviseProject"))
            .header("origin", &web_base)
            .header("sec-fetch-site", "same-origin")
            .header(
                "cookie",
                format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}"),
            )
            .header("x-unleash-csrf", &csrf)
            .header("x-unleash-workspace", "ws-finance"),
        &json!({
            "command_id": Uuid::new_v4(),
            "aggregate_id": p_rh,
            "project_id": null,
            "expected_revision": 1,
            "payload": { "name": "BypassNullProjectId" }
        }),
    )
    .send()
    .await
    .expect("cross null pid cmd");
    assert_eq!(
        cross_null_pid_cmd.status(),
        403,
        "RBH-002: command with project_id: null targeting foreign aggregate_id MUST return 403"
    );

    // 9. RBH-001: Restart unleash-web against the SAME daemon (empty RAM workspace_projects):
    //    workspace ownership MUST survive restart via unleashd hydration (0 false 403, 0 leak)!
    server.shutdown().await;

    let cfg_after_restart = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        auth_mode: AuthMode::Oidc,
        tls: Some(WebTlsConfig {
            cert_file: pki.server_cert_path.clone(),
            key_file: pki.server_key_path.clone(),
        }),
        auth: WebAuthConfig {
            oidc: Some(OidcAuthConfig {
                issuer_url: idp.issuer.clone(),
                client_id: client_id.to_owned(),
                client_secret_file: Some(secret_path),
                ca_cert_file: Some(pki.ca_cert_path.clone()),
                scopes: vec![
                    String::from("openid"),
                    String::from("profile"),
                    String::from("email"),
                ],
                allowed_roles: vec![String::from("unleash-operator")],
                read_only_roles: Vec::new(),
                allowed_subjects: Vec::new(),
                workspace_claim_paths: vec![String::from("groups"), String::from("affectation")],
                ..OidcAuthConfig::default()
            }),
            ..WebAuthConfig::default()
        },
        ..WebConfig::default()
    };
    let server2 = RunningWebServer::start(
        cfg_after_restart,
        daemon.client_config(),
        WebServerOptions::default(),
    )
    .await;
    let web_base2 = format!("https://{}", server2.addr);
    idp.set_behavior(TokenBehavior {
        sub: String::from("user-w-oidc"),
        name: Some(String::from("Utilisateur W")),
        access_realm_roles: vec![String::from("unleash-operator")],
        extra_id_claims: extra.clone(),
        ..TokenBehavior::default()
    });
    let (cb2, _, _, _) = run_oidc_login_and_callback(&client, &web_base2, &idp).await;
    assert_eq!(cb2.status(), 302);
    let (tok2, _) =
        extract_set_cookie_pair(&cb2, SECURE_SESSION_COOKIE_NAME).expect("session2 cookie");
    let st2_json: Value = serde_json::from_str(
        &client
            .get(format!("{web_base2}/api/v1/auth/status"))
            .header("cookie", format!("{SECURE_SESSION_COOKIE_NAME}={tok2}"))
            .send()
            .await
            .expect("st2")
            .text()
            .await
            .expect("text"),
    )
    .expect("json");
    let csrf2 = st2_json["csrf_token"].as_str().expect("csrf2").to_owned();

    // Direct GetProject(p_fin) immediately after restart (cold RAM!) -> MUST succeed 200!
    let post_restart_get_fin = with_json(
        client
            .post(format!("{web_base2}/api/v1/query/GetProject"))
            .header("origin", &web_base2)
            .header("sec-fetch-site", "same-origin")
            .header("cookie", format!("{SECURE_SESSION_COOKIE_NAME}={tok2}"))
            .header("x-unleash-csrf", &csrf2)
            .header("x-unleash-workspace", "ws-finance"),
        &json!({ "project_id": p_fin, "payload": {} }),
    )
    .send()
    .await
    .expect("post restart get fin");
    assert_eq!(
        post_restart_get_fin.status(),
        200,
        "RBH-001: pre-existing ws-finance project MUST remain accessible after unleash-web restart"
    );

    // Direct GetProject(p_rh) under ws-finance after restart -> STILL 403!
    let post_restart_get_rh = with_json(
        client
            .post(format!("{web_base2}/api/v1/query/GetProject"))
            .header("origin", &web_base2)
            .header("sec-fetch-site", "same-origin")
            .header("cookie", format!("{SECURE_SESSION_COOKIE_NAME}={tok2}"))
            .header("x-unleash-csrf", &csrf2)
            .header("x-unleash-workspace", "ws-finance"),
        &json!({ "project_id": p_rh, "payload": {} }),
    )
    .send()
    .await
    .expect("post restart get rh");
    assert_eq!(
        post_restart_get_rh.status(),
        403,
        "RBH-001: foreign ws-rh project MUST remain forbidden after unleash-web restart"
    );

    server2.shutdown().await;
}

// M189 Phase 1 — Hot-reload OIDC client_secret_file via atomic Kubernetes `..data` symlink swap,
// fail-closed on empty/unreadable/symlink-escape/bad-perms, and zero canary leak in Debug/logs.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_m189_oidc_client_secret_file_hot_reload_via_k8s_dotdot_data_and_fail_closed() {
    use std::os::unix::fs::symlink;

    let capture = TracingCapture::global();
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x2700_1890));
    let pki = TestPki::generate();
    let client_id = "unleash-web-m189";
    let canary_v1 = "CANARY_M189_OIDC_SECRET_V1_908172";
    let canary_v2 = "CANARY_M189_OIDC_SECRET_V2_554433";

    let idp = LocalHttpsIdp::start(&pki, client_id, canary_v1).await;
    idp.set_behavior(TokenBehavior {
        alg: SigningAlg::EdDsa,
        access_realm_roles: vec![String::from("unleash-operator")],
        ..TokenBehavior::default()
    });

    // Simulate a real Kubernetes Secret mount layout with `..data` atomic symlink swap:
    //   <mount>/..2026_12_25_01/OIDC_CLIENT_SECRET (0440)
    //   <mount>/..data -> ..2026_12_25_01
    //   <mount>/OIDC_CLIENT_SECRET -> ..data/OIDC_CLIENT_SECRET
    let mount_dir = local_test_dir("oidc-k8s-mount").expect("mount dir");
    let ts1 = mount_dir.path().join("..2026_12_25_01");
    std::fs::create_dir(&ts1).expect("mkdir ts1");
    let ts1_secret = ts1.join("OIDC_CLIENT_SECRET");
    std::fs::write(&ts1_secret, format!("{canary_v1}\n")).expect("write v1");
    std::fs::set_permissions(&ts1_secret, std::fs::Permissions::from_mode(0o440)).expect("chmod");

    let dotdot_data = mount_dir.path().join("..data");
    symlink("..2026_12_25_01", &dotdot_data).expect("symlink ..data -> ts1");
    let secret_link = mount_dir.path().join("OIDC_CLIENT_SECRET");
    symlink("..data/OIDC_CLIENT_SECRET", &secret_link).expect("symlink OIDC_CLIENT_SECRET");

    let cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        auth_mode: AuthMode::Oidc,
        tls: Some(WebTlsConfig {
            cert_file: pki.server_cert_path.clone(),
            key_file: pki.server_key_path.clone(),
        }),
        auth: WebAuthConfig {
            oidc: Some(OidcAuthConfig {
                issuer_url: idp.issuer.clone(),
                client_id: client_id.to_owned(),
                client_secret_file: Some(secret_link.clone()),
                ca_cert_file: Some(pki.ca_cert_path.clone()),
                scopes: vec![
                    String::from("openid"),
                    String::from("profile"),
                    String::from("email"),
                ],
                allowed_roles: vec![String::from("unleash-operator")],
                read_only_roles: Vec::new(),
                allowed_subjects: Vec::new(),
                ..OidcAuthConfig::default()
            }),
            ..WebAuthConfig::default()
        },
        ..WebConfig::default()
    };

    // Debug representation of ValidatedConfig MUST NOT leak canary or secret path.
    let validated_for_debug = cfg.clone().validate().expect("validate v1");
    let dbg_str = format!("{validated_for_debug:?}");
    assert!(
        !dbg_str.contains(canary_v1),
        "ValidatedConfig Debug MUST NOT contain client secret canary"
    );
    assert!(
        dbg_str.contains("[REDACTED]"),
        "ValidatedConfig Debug must redact secret"
    );

    let server =
        RunningWebServer::start(cfg, daemon.client_config(), WebServerOptions::default()).await;
    let web_base = format!("https://{}", server.addr);
    let client = pki.https_client();

    // 1. Login before rotation succeeds with V1 secret.
    let (cb1, _, _, _) = run_oidc_login_and_callback(&client, &web_base, &idp).await;
    assert_eq!(cb1.status(), 302, "login V1 must succeed");
    assert!(
        extract_set_cookie_pair(&cb1, SECURE_SESSION_COOKIE_NAME).is_some(),
        "login V1 must issue session cookie"
    );

    // 2. Atomic Kubernetes `..data` symlink swap to V2 secret WITHOUT restarting server!
    let ts2 = mount_dir.path().join("..2026_12_25_02");
    std::fs::create_dir(&ts2).expect("mkdir ts2");
    let ts2_secret = ts2.join("OIDC_CLIENT_SECRET");
    std::fs::write(&ts2_secret, format!("{canary_v2}\n")).expect("write v2");
    std::fs::set_permissions(&ts2_secret, std::fs::Permissions::from_mode(0o440)).expect("chmod");
    let dotdot_tmp = mount_dir.path().join("..data_tmp");
    symlink("..2026_12_25_02", &dotdot_tmp).expect("symlink ..data_tmp -> ts2");
    std::fs::rename(&dotdot_tmp, &dotdot_data).expect("atomic rename ..data_tmp -> ..data");
    std::fs::remove_dir_all(&ts1).expect("cleanup ts1");

    idp.set_expected_client_secret(canary_v2);

    let (cb2, _, _, _) = run_oidc_login_and_callback(&client, &web_base, &idp).await;
    assert_eq!(
        cb2.status(),
        302,
        "login V2 after atomic `..data` swap MUST succeed without restarting unleash-web"
    );
    assert!(
        extract_set_cookie_pair(&cb2, SECURE_SESSION_COOKIE_NAME).is_some(),
        "login V2 must issue session cookie"
    );

    // 3. Fail-closed when rotated secret file becomes EMPTY (0 bytes) — zero token call sent!
    let ts3_empty = mount_dir.path().join("..2026_12_25_03_empty");
    std::fs::create_dir(&ts3_empty).expect("mkdir ts3");
    let ts3_secret = ts3_empty.join("OIDC_CLIENT_SECRET");
    std::fs::write(&ts3_secret, b"").expect("write empty");
    std::fs::set_permissions(&ts3_secret, std::fs::Permissions::from_mode(0o440)).expect("chmod");
    symlink("..2026_12_25_03_empty", &dotdot_tmp).expect("symlink empty");
    std::fs::rename(&dotdot_tmp, &dotdot_data).expect("swap empty");

    let calls_before_empty = idp.state.token_exchange_calls.load(Ordering::Relaxed);
    let (cb_empty, _, _, _) = run_oidc_login_and_callback(&client, &web_base, &idp).await;
    assert!(
        cb_empty.status().is_client_error() || cb_empty.status().is_server_error(),
        "empty OIDC_CLIENT_SECRET_FILE MUST fail closed, got {}",
        cb_empty.status()
    );
    assert!(
        extract_set_cookie_pair(&cb_empty, SECURE_SESSION_COOKIE_NAME).is_none(),
        "empty secret MUST NOT issue session cookie"
    );
    assert_eq!(
        idp.state.token_exchange_calls.load(Ordering::Relaxed),
        calls_before_empty,
        "fail-closed reload MUST abort BEFORE contacting token_endpoint"
    );
    let empty_body = cb_empty.text().await.expect("empty body");
    assert!(!empty_body.contains(canary_v1) && !empty_body.contains(canary_v2));

    // 4. Fail-closed when file permissions become world-readable (0o644).
    let ts4_perms = mount_dir.path().join("..2026_12_25_04_perms");
    std::fs::create_dir(&ts4_perms).expect("mkdir ts4");
    let ts4_secret = ts4_perms.join("OIDC_CLIENT_SECRET");
    std::fs::write(&ts4_secret, format!("{canary_v2}\n")).expect("write ts4");
    std::fs::set_permissions(&ts4_secret, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    symlink("..2026_12_25_04_perms", &dotdot_tmp).expect("symlink ts4");
    std::fs::rename(&dotdot_tmp, &dotdot_data).expect("swap ts4");

    let (cb_perms, _, _, _) = run_oidc_login_and_callback(&client, &web_base, &idp).await;
    assert!(
        cb_perms.status().is_client_error() || cb_perms.status().is_server_error(),
        "world-readable OIDC_CLIENT_SECRET_FILE MUST fail closed, got {}",
        cb_perms.status()
    );

    // 5. Fail-closed when `..data` escapes outside the secret mount directory.
    let outside_dir = local_test_dir("oidc-outside").expect("outside dir");
    let outside_secret = outside_dir.path().join("OIDC_CLIENT_SECRET");
    std::fs::write(&outside_secret, format!("{canary_v2}\n")).expect("write outside");
    std::fs::set_permissions(&outside_secret, std::fs::Permissions::from_mode(0o400))
        .expect("chmod");
    symlink(outside_dir.path(), &dotdot_tmp).expect("symlink escape");
    std::fs::rename(&dotdot_tmp, &dotdot_data).expect("swap escape");

    let (cb_escape, _, _, _) = run_oidc_login_and_callback(&client, &web_base, &idp).await;
    assert!(
        cb_escape.status().is_client_error() || cb_escape.status().is_server_error(),
        "symlink escaping mount dir MUST fail closed, got {}",
        cb_escape.status()
    );

    // 6. Self-heal once `..data` swaps back to valid V2 secret!
    symlink("..2026_12_25_02", &dotdot_tmp).expect("symlink recover");
    std::fs::rename(&dotdot_tmp, &dotdot_data).expect("swap recover");
    let (cb_recover, _, _, _) = run_oidc_login_and_callback(&client, &web_base, &idp).await;
    assert_eq!(
        cb_recover.status(),
        302,
        "valid V2 secret after recovery MUST succeed without restart"
    );

    // 7. Zero canary leak anywhere in captured tracing logs.
    let logs = capture.snapshot();
    for canary in [canary_v1, canary_v2] {
        assert!(
            !logs.contains(canary),
            "OIDC client secret canary MUST NEVER leak into tracing logs"
        );
    }

    server.shutdown().await;
}

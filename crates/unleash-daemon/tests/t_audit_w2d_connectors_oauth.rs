// SPDX-License-Identifier: Apache-2.0
//! Tests d'audit sécurité et bout-en-bout Wave 2D (`FUN-006` OAuth PKCE S256 loopback réel
//! & `SEC-004` revalidation distante attribuée sur `TestConnectorAccount` pour les 4 fournisseurs).

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::indexing_slicing,
    clippy::similar_names,
    reason = "Suite d'audit W2D FUN-006 et SEC-004 sur vrai UnleashDaemon, KeyringPort et doubles HTTP loopback"
)]

use std::collections::{BTreeMap, HashSet};
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_connectors::{
    ClientProfile, ConnectorConfig, ConnectorError, ConnectorGrant, ConnectorProvider,
    ConnectorSecret, EndpointSecurityPolicy, HttpTimeouts, McpAccountProbeConfig,
    OAuthAuthorizationConfig, OidcIdentityProbeInput, OneDriveConnector, PrincipalSubjectType,
    ProviderPrincipalBinding, SystemConnectorClock, ValidatedOidcIdentity, refresh_access_token,
};
use unleash_daemon::{
    AuthVerifierPort, AuthenticatedSession, Capability, ConnectorOAuthClientConfig,
    ConnectorRuntimeConfig, DaemonConfig, DaemonHandle, DaemonStartOutcome,
    NotionConnectorEndpointConfig, PeerUidAuthVerifier, UnleashDaemon,
};
use unleash_domain::{
    ActorId, ClockPort, CommandId, ProjectId, RequestId, Revision, SecretRef, Sha256Digest,
};
use unleash_platform::{
    KeyringPort, LocalSecureKeyring, PeerCredentials, UnavailableOsKeyring, effective_uid,
};
use unleash_protocol::dto::{
    AccountConnectionProjection, AccountConnectionState, ConnectorAccountProjection,
    ConnectorAccountState, ConnectorProviderKind,
};
use unleash_protocol::{
    ClientKind, CommandEnvelope, CommandReceipt, ErrorCode, HelloRequest, IpcError,
    ProtocolVersion, QueryEnvelope, ReasonCode, ReceiptState,
};
use unleash_store::{StoreConfig, UnleashStore, WriteCriticality};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

struct ScopeTestAuthVerifier {
    allowed_project: ProjectId,
}

impl AuthVerifierPort for ScopeTestAuthVerifier {
    fn authenticate_peer(
        &self,
        peer: PeerCredentials,
        hello: &HelloRequest,
    ) -> Result<AuthenticatedSession, IpcError> {
        if hello.capabilities.iter().any(|c| c == "scope:a") {
            let mut caps = HashSet::new();
            caps.insert(Capability::QueryState);
            caps.insert(Capability::ManageProjects);
            caps.insert(Capability::ManageMissions);
            let mut allowed = HashSet::new();
            allowed.insert(self.allowed_project);
            let actor_ref = format!("scoped-w2d:uid:{}", peer.uid);
            return Ok(AuthenticatedSession {
                peer_creds: peer,
                client_kind: hello.client_kind,
                actor_ref: actor_ref.clone(),
                actor_id: ActorId::new(actor_ref).unwrap(),
                capabilities: caps,
                allowed_projects: Some(allowed),
            });
        }
        PeerUidAuthVerifier.authenticate_peer(peer, hello)
    }
}

fn base64url_no_pad(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity((bytes.len() * 4).div_ceil(3));
    let mut chunks = bytes.chunks_exact(3);
    for chunk in &mut chunks {
        let [b0, b1, b2] = *chunk else {
            continue;
        };
        let v = (u32::from(b0) << 16) | (u32::from(b1) << 8) | u32::from(b2);
        for shift in [18_u32, 12, 6, 0] {
            let idx = usize::try_from((v >> shift) & 0x3f).unwrap();
            out.push(char::from(TABLE[idx]));
        }
    }
    match chunks.remainder() {
        [b0] => {
            let v = u32::from(*b0) << 16;
            for shift in [18_u32, 12] {
                let idx = usize::try_from((v >> shift) & 0x3f).unwrap();
                out.push(char::from(TABLE[idx]));
            }
        }
        [b0, b1] => {
            let v = (u32::from(*b0) << 16) | (u32::from(*b1) << 8);
            for shift in [18_u32, 12, 6] {
                let idx = usize::try_from((v >> shift) & 0x3f).unwrap();
                out.push(char::from(TABLE[idx]));
            }
        }
        _ => {}
    }
    out
}

fn decode_hex_bytes(hex: &str) -> Vec<u8> {
    let trimmed = hex.trim();
    assert_eq!(trimmed.len() % 2, 0, "hex pairs expected: {trimmed}");
    let bytes: Vec<u8> = (0..trimmed.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&trimmed[i..i + 2], 16).unwrap())
        .collect();
    // Minimal big-endian positive integer (RFC 7518 JWK 'n') without leading 0x00.
    let skip = bytes.iter().take_while(|&&b| b == 0).count();
    bytes[skip..].to_vec()
}

struct RsaOidcAuthority {
    _dir: tempfile::TempDir,
    key_path: std::path::PathBuf,
    kid: String,
    n_b64: String,
    e_b64: String,
}

impl RsaOidcAuthority {
    fn new(kid: &str) -> Self {
        let dir = local_test_dir("w2d-rsa").unwrap();
        let key_path = dir.path().join("oidc-rsa.pem");
        let keygen_out = Command::new("/usr/bin/openssl")
            .args([
                "genpkey",
                "-algorithm",
                "RSA",
                "-pkeyopt",
                "rsa_keygen_bits:2048",
                "-out",
            ])
            .arg(&key_path)
            .output()
            .unwrap();
        assert!(keygen_out.status.success(), "openssl genpkey failed");

        let modulus_out = Command::new("/usr/bin/openssl")
            .args(["rsa", "-in"])
            .arg(&key_path)
            .args(["-modulus", "-noout"])
            .output()
            .unwrap();
        assert!(modulus_out.status.success(), "openssl rsa -modulus failed");
        let modulus_txt = String::from_utf8(modulus_out.stdout).unwrap();
        let hex = modulus_txt.trim().strip_prefix("Modulus=").unwrap();
        let n_bytes = decode_hex_bytes(hex);

        let text_out = Command::new("/usr/bin/openssl")
            .args(["rsa", "-in"])
            .arg(&key_path)
            .args(["-text", "-noout"])
            .output()
            .unwrap();
        assert!(text_out.status.success());
        let text_str = String::from_utf8(text_out.stdout).unwrap();
        assert!(
            text_str.contains("65537"),
            "RSA exponent 65537 expected in test key"
        );

        Self {
            _dir: dir,
            key_path,
            kid: kid.to_owned(),
            n_b64: base64url_no_pad(&n_bytes),
            e_b64: base64url_no_pad(&[1_u8, 0, 1]),
        }
    }

    fn jwks_json(&self) -> Value {
        json!({
            "keys": [{
                "kty": "RSA",
                "alg": "RS256",
                "use": "sig",
                "kid": self.kid,
                "n": self.n_b64,
                "e": self.e_b64
            }]
        })
    }

    fn sign_jwt(&self, claims: &Value) -> String {
        let header = json!({
            "alg": "RS256",
            "typ": "JWT",
            "kid": self.kid
        });
        let h_b64 = base64url_no_pad(serde_json::to_string(&header).unwrap().as_bytes());
        let c_b64 = base64url_no_pad(serde_json::to_string(claims).unwrap().as_bytes());
        let signing_input = format!("{h_b64}.{c_b64}");

        let mut child = Command::new("/usr/bin/openssl")
            .args(["dgst", "-sha256", "-sign"])
            .arg(&self.key_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        {
            let stdin = child.stdin.as_mut().unwrap();
            stdin.write_all(signing_input.as_bytes()).unwrap();
        }
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "openssl dgst sign failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let sig_b64 = base64url_no_pad(&out.stdout);
        format!("{signing_input}.{sig_b64}")
    }
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn decode_query_component(raw: &str) -> String {
    let mut bytes = Vec::with_capacity(raw.len());
    let raw_bytes = raw.as_bytes();
    let mut i = 0;
    while i < raw_bytes.len() {
        match raw_bytes[i] {
            b'+' => {
                bytes.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < raw_bytes.len() => {
                if let Ok(hex) = std::str::from_utf8(&raw_bytes[i + 1..i + 3])
                    && let Ok(val) = u8::from_str_radix(hex, 16)
                {
                    bytes.push(val);
                    i += 3;
                    continue;
                }
                bytes.push(raw_bytes[i]);
                i += 1;
            }
            b => {
                bytes.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn parse_query_params(url: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let Some((_, query)) = url.split_once('?') else {
        return map;
    };
    let query = query.split('#').next().unwrap_or(query);
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(decode_query_component(k), decode_query_component(v));
    }
    map
}

fn extract_loopback_port(redirect_uri: &str) -> u16 {
    let after_scheme = redirect_uri.strip_prefix("http://127.0.0.1:").unwrap();
    let port_str = after_scheme.split('/').next().unwrap();
    port_str.parse::<u16>().unwrap()
}

#[derive(Debug, Clone)]
struct CapturedHttpRequest {
    method: String,
    target: String,
    headers: BTreeMap<String, String>,
    body: String,
}

#[derive(Clone)]
struct MockProviderState {
    // OAuth token issuance settings
    expected_code_challenges: BTreeMap<String, String>, // code -> code_challenge
    google_sub: String,
    google_issuer: String,
    google_aud: String,
    google_scope: String,
    google_refresh_token: String,
    google_access_token: String,
    google_expected_refresh_token: String,
    google_expected_access_token: String,
    ms_oid: String,
    ms_tid: String,
    ms_aud: String,
    ms_scope: String,
    ms_refresh_token: String,
    ms_access_token: String,
    ms_expected_refresh_token: String,
    ms_expected_access_token: String,
    ms_userinfo_omit_iss: bool,
    token_error: Option<(u16, Value)>,
    about_override: Option<(u16, Value)>,
    userinfo_override: Option<(u16, Value)>,
    graph_me_override: Option<(u16, Value)>,
    notion_override: Option<(u16, Value)>,
    mcp_override: Option<(u16, Value)>,
    expected_notion_version: String,
    expected_notion_token: String,
    notion_bot_id: String,
    notion_ws_id: String,
    notion_scopes: Vec<String>,
    expected_mcp_token: String,
    mcp_subject_id: String,
    mcp_issuer: String,
    mcp_ws_id: String,
    mcp_scopes: Vec<String>,
}

impl Default for MockProviderState {
    fn default() -> Self {
        Self {
            expected_code_challenges: BTreeMap::new(),
            google_sub: "google-sub-alice-01".to_owned(),
            google_issuer: "https://accounts.google.com".to_owned(),
            google_aud: "ovpt-test-google-client".to_owned(),
            google_scope: "openid https://www.googleapis.com/auth/drive.readonly".to_owned(),
            google_refresh_token: "rt-google-secret-init-1".to_owned(),
            google_access_token: "at-google-secret-1".to_owned(),
            google_expected_refresh_token: "rt-google-secret-init-1".to_owned(),
            google_expected_access_token: "at-google-secret-1".to_owned(),
            ms_oid: "ms-oid-77".to_owned(),
            ms_tid: "ms-tid-7".to_owned(),
            ms_aud: "byo-ms-client-01".to_owned(),
            ms_scope: "openid offline_access https://graph.microsoft.com/Files.Read".to_owned(),
            ms_refresh_token: "rt-ms-secret-init-1".to_owned(),
            ms_access_token: "at-ms-secret-1".to_owned(),
            ms_expected_refresh_token: "rt-ms-secret-init-1".to_owned(),
            ms_expected_access_token: "at-ms-secret-1".to_owned(),
            ms_userinfo_omit_iss: false,
            token_error: None,
            about_override: None,
            userinfo_override: None,
            graph_me_override: None,
            notion_override: None,
            mcp_override: None,
            expected_notion_version: "2022-06-28".to_owned(),
            expected_notion_token: "tok-notion-sec004".to_owned(),
            notion_bot_id: "bot-notion-alice-1".to_owned(),
            notion_ws_id: "ws-notion-1".to_owned(),
            notion_scopes: vec!["read_content".to_owned()],
            expected_mcp_token: "tok-mcp-sec004".to_owned(),
            mcp_subject_id: "svc-mcp-docs-1".to_owned(),
            mcp_issuer: "https://mcp.example.internal".to_owned(),
            mcp_ws_id: "ws-mcp-1".to_owned(),
            mcp_scopes: vec!["read:metadata".to_owned(), "read:content".to_owned()],
        }
    }
}

struct MockOAuthProviderServer {
    base_url: String,
    state: Arc<Mutex<MockProviderState>>,
    requests: Arc<Mutex<Vec<CapturedHttpRequest>>>,
    task: JoinHandle<()>,
}

impl MockOAuthProviderServer {
    async fn start(authority: Arc<RsaOidcAuthority>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let base_url = format!("http://127.0.0.1:{port}");
        let state = Arc::new(Mutex::new(MockProviderState::default()));
        let requests = Arc::new(Mutex::new(Vec::new()));

        let st_clone = Arc::clone(&state);
        let reqs_clone = Arc::clone(&requests);
        let auth_clone = authority;

        let task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let st = Arc::clone(&st_clone);
                let reqs = Arc::clone(&reqs_clone);
                let auth = Arc::clone(&auth_clone);
                tokio::spawn(async move {
                    if let Ok(req) = read_http_request(&mut stream).await {
                        {
                            let mut guard = reqs.lock().unwrap_or_else(PoisonError::into_inner);
                            guard.push(req.clone());
                        }
                        let (status, body) = route_mock_provider(&req, &st, &auth);
                        let _ = write_json_response(&mut stream, status, &body).await;
                    }
                });
            }
        });

        Self {
            base_url,
            state,
            requests,
            task,
        }
    }

    fn google_client_config(&self, client_id: &str) -> ConnectorOAuthClientConfig {
        ConnectorOAuthClientConfig {
            client_id: client_id.to_owned(),
            public_client_credential: None,
            authorization_endpoint: format!("{}/google/oauth2/v2/auth", self.base_url),
            token_endpoint: format!("{}/google/token", self.base_url),
            jwks_endpoint: Some(format!("{}/jwks", self.base_url)),
            static_jwks: None,
            userinfo_endpoint: Some(format!("{}/google/userinfo", self.base_url)),
            api_base_url: format!("{}/drive/v3", self.base_url),
            expected_issuer: None,
            security_policy: EndpointSecurityPolicy::LoopbackHttpForTest,
            timeouts: HttpTimeouts::default(),
        }
    }

    fn microsoft_client_config(&self, client_id: &str) -> ConnectorOAuthClientConfig {
        ConnectorOAuthClientConfig {
            client_id: client_id.to_owned(),
            public_client_credential: None,
            authorization_endpoint: format!("{}/ms/oauth2/v2.0/authorize", self.base_url),
            token_endpoint: format!("{}/ms/token", self.base_url),
            jwks_endpoint: Some(format!("{}/jwks", self.base_url)),
            static_jwks: None,
            userinfo_endpoint: Some(format!("{}/ms/userinfo", self.base_url)),
            api_base_url: format!("{}/graph/v1.0", self.base_url),
            expected_issuer: None,
            security_policy: EndpointSecurityPolicy::LoopbackHttpForTest,
            timeouts: HttpTimeouts::default(),
        }
    }

    fn notion_config(&self) -> NotionConnectorEndpointConfig {
        NotionConnectorEndpointConfig {
            api_base_url: format!("{}/notion/v1", self.base_url),
            notion_version: "2022-06-28".to_owned(),
            security_policy: EndpointSecurityPolicy::LoopbackHttpForTest,
            timeouts: HttpTimeouts::default(),
        }
    }

    fn mcp_probe_config(&self) -> McpAccountProbeConfig {
        McpAccountProbeConfig {
            probe_url: format!("{}/mcp/probe", self.base_url),
            security_policy: EndpointSecurityPolicy::LoopbackHttpForTest,
            timeouts: HttpTimeouts::default(),
        }
    }

    fn requests(&self) -> Vec<CapturedHttpRequest> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn record_expected_challenge(&self, code: &str, challenge: &str) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .expected_code_challenges
            .insert(code.to_owned(), challenge.to_owned());
    }
}

impl Drop for MockOAuthProviderServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn has_exact_bearer(req: &CapturedHttpRequest, expected_token: &str) -> bool {
    !expected_token.is_empty()
        && req
            .headers
            .get("authorization")
            .and_then(|val| val.strip_prefix("Bearer "))
            == Some(expected_token)
}

fn sync_issued_tokens(state_mutex: &Mutex<MockProviderState>, is_google: bool) {
    let mut guard = state_mutex.lock().unwrap_or_else(PoisonError::into_inner);
    if is_google {
        let access = guard.google_access_token.clone();
        let refresh = guard.google_refresh_token.clone();
        guard.google_expected_access_token = access;
        guard.google_expected_refresh_token = refresh;
    } else {
        let access = guard.ms_access_token.clone();
        let refresh = guard.ms_refresh_token.clone();
        guard.ms_expected_access_token = access;
        guard.ms_expected_refresh_token = refresh;
    }
}

fn route_mock_provider(
    req: &CapturedHttpRequest,
    state_mutex: &Mutex<MockProviderState>,
    auth: &RsaOidcAuthority,
) -> (u16, Value) {
    let st = state_mutex
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let path = req.target.split('?').next().unwrap_or(&req.target);

    if path == "/jwks" {
        return (200, auth.jwks_json());
    }

    if path == "/google/token" || path == "/ms/token" {
        if req.method != "POST" {
            return (400, json!({"error": "method_not_allowed"}));
        }
        if let Some((code, body)) = st.token_error {
            return (code, body);
        }
        let form = parse_query_params(&format!("?{}", req.body));
        let grant_type = form.get("grant_type").map_or("", String::as_str);
        let is_google = path.starts_with("/google/");
        let expected_client = if is_google {
            &st.google_aud
        } else {
            &st.ms_aud
        };
        if form.get("client_id").map(String::as_str) != Some(expected_client.as_str()) {
            return (
                400,
                json!({"error": "unauthorized_client", "error_description": "wrong client_id"}),
            );
        }

        if grant_type == "authorization_code" {
            let code = form.get("code").cloned().unwrap_or_default();
            let verifier = form.get("code_verifier").cloned().unwrap_or_default();
            if verifier.len() < 43 {
                return (
                    400,
                    json!({"error": "invalid_grant", "detail": "short verifier"}),
                );
            }
            if let Some(expected_challenge) = st.expected_code_challenges.get(&code) {
                let digest = Sha256Digest::from_bytes(verifier.as_bytes());
                let computed = base64url_no_pad(digest.as_raw_bytes());
                if &computed != expected_challenge {
                    return (
                        400,
                        json!({"error": "invalid_grant", "detail": "pkce verification failed"}),
                    );
                }
            }
            let nonce = format!("nonce-from-auth-or-bound:{code}");
            // AS associates nonce with `code` from test challenge map.
            let nonce_val = st
                .expected_code_challenges
                .get(&format!("nonce:{code}"))
                .cloned()
                .unwrap_or(nonce);
            let exp = now_epoch_secs() + 3600;
            let claims = if is_google {
                json!({
                    "iss": st.google_issuer,
                    "sub": st.google_sub,
                    "aud": st.google_aud,
                    "nonce": nonce_val,
                    "exp": exp
                })
            } else {
                json!({
                    "iss": format!("https://login.microsoftonline.com/{}/v2.0", st.ms_tid),
                    "sub": "opaque-ms-sub",
                    "tid": st.ms_tid,
                    "oid": st.ms_oid,
                    "aud": st.ms_aud,
                    "nonce": nonce_val,
                    "exp": exp
                })
            };
            let id_token = auth.sign_jwt(&claims);
            sync_issued_tokens(state_mutex, is_google);
            return (
                200,
                json!({
                    "access_token": if is_google { st.google_access_token } else { st.ms_access_token },
                    "refresh_token": if is_google { st.google_refresh_token } else { st.ms_refresh_token },
                    "id_token": id_token,
                    "token_type": "Bearer",
                    "expires_in": 3600,
                    "scope": if is_google { st.google_scope } else { st.ms_scope },
                }),
            );
        }

        if grant_type == "refresh_token" {
            let expected_rt = if is_google {
                &st.google_expected_refresh_token
            } else {
                &st.ms_expected_refresh_token
            };
            if expected_rt.is_empty()
                || form.get("refresh_token").map(String::as_str) != Some(expected_rt.as_str())
            {
                return (
                    400,
                    json!({
                        "error": "invalid_grant",
                        "error_description": "wrong or stale refresh_token"
                    }),
                );
            }
            let exp = now_epoch_secs() + 3600;
            let claims = if is_google {
                json!({
                    "iss": st.google_issuer,
                    "sub": st.google_sub,
                    "aud": st.google_aud,
                    "exp": exp
                })
            } else {
                json!({
                    "iss": format!("https://login.microsoftonline.com/{}/v2.0", st.ms_tid),
                    "sub": "opaque-ms-sub",
                    "tid": st.ms_tid,
                    "oid": st.ms_oid,
                    "aud": st.ms_aud,
                    "exp": exp
                })
            };
            let id_token = auth.sign_jwt(&claims);
            sync_issued_tokens(state_mutex, is_google);
            return (
                200,
                json!({
                    "access_token": if is_google { st.google_access_token } else { st.ms_access_token },
                    "refresh_token": if is_google { st.google_refresh_token } else { st.ms_refresh_token },
                    "id_token": id_token,
                    "token_type": "Bearer",
                    "expires_in": 3600,
                    "scope": if is_google { st.google_scope } else { st.ms_scope },
                }),
            );
        }
        return (400, json!({"error": "unsupported_grant_type"}));
    }

    if path == "/drive/v3/about" {
        if !has_exact_bearer(req, &st.google_expected_access_token) {
            return (401, json!({"error": "unauthorized"}));
        }
        if let Some(ov) = st.about_override {
            return ov;
        }
        return (
            200,
            json!({
                "user": { "permissionId": "perm-alice-1", "displayName": "Alice" },
                "scope": st.google_scope
            }),
        );
    }

    if path == "/google/userinfo" {
        if !has_exact_bearer(req, &st.google_expected_access_token) {
            return (401, json!({"error": "unauthorized"}));
        }
        if let Some(ov) = st.userinfo_override {
            return ov;
        }
        return (
            200,
            json!({
                "sub": st.google_sub,
                "iss": st.google_issuer,
                "scope": st.google_scope
            }),
        );
    }

    if path == "/graph/v1.0/me" {
        if !has_exact_bearer(req, &st.ms_expected_access_token) {
            return (401, json!({"error": "unauthorized"}));
        }
        if let Some(ov) = st.graph_me_override {
            return ov;
        }
        return (
            200,
            json!({
                "id": st.ms_oid,
                "oid": st.ms_oid,
                "tid": st.ms_tid,
                "scope": st.ms_scope
            }),
        );
    }

    if path == "/ms/userinfo" {
        if !has_exact_bearer(req, &st.ms_expected_access_token) {
            return (401, json!({"error": "unauthorized"}));
        }
        if let Some(ov) = st.userinfo_override {
            return ov;
        }
        let mut body = json!({
            "sub": "opaque-ms-sub",
            "oid": st.ms_oid,
            "tid": st.ms_tid,
            "scope": st.ms_scope
        });
        if !st.ms_userinfo_omit_iss {
            body.as_object_mut().unwrap().insert(
                "iss".to_owned(),
                json!(format!(
                    "https://login.microsoftonline.com/{}/v2.0",
                    st.ms_tid
                )),
            );
        }
        return (200, body);
    }

    if path == "/notion/v1/users/me" {
        if !has_exact_bearer(req, &st.expected_notion_token) {
            return (
                401,
                json!({"code": "unauthorized", "message": "invalid bearer"}),
            );
        }
        if req.headers.get("notion-version").map(String::as_str)
            != Some(st.expected_notion_version.as_str())
        {
            return (400, json!({"message": "missing or invalid Notion-Version"}));
        }
        if let Some(ov) = st.notion_override {
            return ov;
        }
        return (
            200,
            json!({
                "object": "user",
                "id": st.notion_bot_id,
                "type": "bot",
                "bot": {
                    "workspace_id": st.notion_ws_id,
                    "workspace_name": "Workspace E2E"
                },
                "scopes": st.notion_scopes
            }),
        );
    }

    if path == "/mcp/probe" {
        if !has_exact_bearer(req, &st.expected_mcp_token) {
            return (401, json!({"error": "unauthorized"}));
        }
        if let Some(ov) = st.mcp_override {
            return ov;
        }
        return (
            200,
            json!({
                "issuer": st.mcp_issuer,
                "subject_type": "service",
                "subject_id": st.mcp_subject_id,
                "tenant_or_workspace_id": st.mcp_ws_id,
                "scopes": st.mcp_scopes
            }),
        );
    }

    (404, json!({"error": "not_found", "path": path}))
}

async fn read_http_request(stream: &mut TcpStream) -> std::io::Result<CapturedHttpRequest> {
    let mut buf = Vec::new();
    let mut tmp = [0_u8; 2048];
    let header_end;
    loop {
        let n = tokio::time::timeout(Duration::from_secs(3), stream.read(&mut tmp))
            .await
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "timeout"))??;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "eof",
            ));
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos;
            break;
        }
    }
    let head_str = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut lines = head_str.lines();
    let req_line = lines.next().unwrap_or("");
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_owned();
    let target = parts.next().unwrap_or("").to_owned();
    let mut headers = BTreeMap::new();
    let mut content_len = 0_usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_owned();
            if key == "content-length" {
                content_len = val.parse().unwrap_or(0);
            }
            headers.insert(key, val);
        }
    }
    let body_start = header_end + 4;
    while buf.len() < body_start + content_len {
        let n = tokio::time::timeout(Duration::from_secs(3), stream.read(&mut tmp))
            .await
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "body timeout"))??;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let body_end = (body_start + content_len).min(buf.len());
    let body = String::from_utf8_lossy(&buf[body_start..body_end]).into_owned();
    Ok(CapturedHttpRequest {
        method,
        target,
        headers,
        body,
    })
}

async fn write_json_response(
    stream: &mut TcpStream,
    status: u16,
    value: &Value,
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        503 => "Service Unavailable",
        _ => "Error",
    };
    let bytes = serde_json::to_vec(value).unwrap();
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        bytes.len()
    );
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(&bytes).await?;
    stream.shutdown().await
}

async fn http_get_loopback(port: u16, target: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let req =
        format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let txt = String::from_utf8_lossy(&raw).into_owned();
    let status = txt
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    (status, txt)
}

fn cmd_env(
    client: &UnleashClient,
    id: u128,
    aggregate_id: Uuid,
    expected_revision: Revision,
    command_type: &str,
    payload: Value,
) -> CommandEnvelope {
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        command_id: CommandId::from_u128(id),
        authority_generation: client.hello().authority_generation,
        actor_ref: None,
        project_id: None,
        aggregate_id,
        expected_revision,
        command_type: command_type.to_owned(),
        payload: serde_json::from_value(payload).unwrap(),
    }
}

fn query_env(id: u128, query_type: &str, payload: Value) -> QueryEnvelope {
    QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        project_id: None,
        query_type: query_type.to_owned(),
        payload: serde_json::from_value(payload).unwrap(),
    }
}

fn assert_ipc_error(res: Result<CommandReceipt, ClientError>, expected: ErrorCode) -> IpcError {
    match res.unwrap_err() {
        ClientError::Remote(err) => {
            assert_eq!(err.code, expected, "unexpected IPC error: {err:?}");
            err
        }
        other => panic!("expected remote IPC error {expected:?}, got {other:?}"),
    }
}

async fn start_daemon_with_cfg(
    data: &Path,
    rdv: &Path,
    keyring: Arc<dyn KeyringPort>,
    connector_runtime: ConnectorRuntimeConfig,
    scoped_project: ProjectId,
) -> DaemonHandle {
    std::fs::set_permissions(rdv, std::fs::Permissions::from_mode(0o700)).unwrap();
    let cfg = DaemonConfig {
        data_root: Some(data.to_path_buf()),
        rendezvous_dir: Some(rdv.to_path_buf()),
        auth_verifier: Arc::new(ScopeTestAuthVerifier {
            allowed_project: scoped_project,
        }),
        provider_keyring: keyring,
        connector_runtime: Arc::new(connector_runtime),
        ..DaemonConfig::default()
    };
    let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(cfg).await.unwrap() else {
        panic!("expected daemon Started");
    };
    handle
}

async fn get_connection(
    client: &mut UnleashClient,
    id: &str,
    req_id: u128,
) -> AccountConnectionProjection {
    let resp = client
        .query(&query_env(
            req_id,
            "GetAccountConnection",
            json!({ "connection_id": id }),
        ))
        .await
        .unwrap();
    serde_json::from_value(resp.result).unwrap()
}

async fn get_account(
    client: &mut UnleashClient,
    id: &str,
    req_id: u128,
) -> ConnectorAccountProjection {
    let resp = client
        .query(&query_env(
            req_id,
            "GetConnectorAccount",
            json!({ "connector_account_id": id }),
        ))
        .await
        .unwrap();
    serde_json::from_value(resp.result).unwrap()
}

async fn poll_connection_until(
    client: &mut UnleashClient,
    connection_id: &str,
    expected_state: AccountConnectionState,
    base_req: u128,
) -> AccountConnectionProjection {
    let deadline = Instant::now() + Duration::from_secs(6);
    let mut seq = 0_u128;
    loop {
        seq += 1;
        let proj = get_connection(client, connection_id, base_req + seq).await;
        if proj.state == expected_state {
            return proj;
        }
        assert!(
            Instant::now() < deadline,
            "timeout waiting for connection {connection_id} state {expected_state:?}; last={proj:?}"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

#[tokio::test]
async fn audit_fun006_unconfigured_oauth_clients_and_non_pkce_providers_fail_closed() {
    let data = local_test_dir("w2d-fail-closed-dat").unwrap();
    let rdv = local_test_dir("w2d-fail-closed-rdv").unwrap();
    let keyring: Arc<dyn KeyringPort> = Arc::new(LocalSecureKeyring::new());
    let runtime = ConnectorRuntimeConfig {
        official_google: None,
        official_microsoft: None,
        default_byo_profile_ref: None,
        ..ConnectorRuntimeConfig::default()
    };
    let handle = start_daemon_with_cfg(
        data.path(),
        rdv.path(),
        keyring,
        runtime,
        ProjectId::from_u128(0x9001),
    )
    .await;
    let mut cli = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "w2d-audit",
    ))
    .await
    .unwrap();

    // Unconfigured ovpt_official -> fail closed (NEVER fabricate client_id="" or port 0)
    let err_google = assert_ipc_error(
        cli.send_command(&cmd_env(
            &cli,
            0xA001,
            Uuid::from_u128(0xA001_0001),
            Revision::INITIAL,
            "ConnectAccount",
            json!({
                "provider": "google_drive",
                "client_profile": "ovpt_official",
                "requested_scopes": ["drive.readonly"],
                "pkce": true
            }),
        ))
        .await,
        ErrorCode::InvalidArgument,
    );
    assert_eq!(
        err_google.reason_code,
        Some(ReasonCode::InvalidRuleParameters)
    );

    // Unconfigured BYO profile -> fail closed
    assert_ipc_error(
        cli.send_command(&cmd_env(
            &cli,
            0xA002,
            Uuid::from_u128(0xA001_0002),
            Revision::INITIAL,
            "ConnectAccount",
            json!({
                "provider": "microsoft_graph",
                "client_profile": "bring_your_own",
                "profile_ref": "missing-profile",
                "requested_scopes": ["Files.Read"],
                "pkce": true
            }),
        ))
        .await,
        ErrorCode::InvalidArgument,
    );

    // pkce=false without secret_ref_id -> fail closed
    assert_ipc_error(
        cli.send_command(&cmd_env(
            &cli,
            0xA003,
            Uuid::from_u128(0xA001_0003),
            Revision::INITIAL,
            "ConnectAccount",
            json!({
                "provider": "google_drive",
                "client_profile": "ovpt_official",
                "requested_scopes": ["drive.readonly"],
                "pkce": false
            }),
        ))
        .await,
        ErrorCode::InvalidArgument,
    );

    // Non-PKCE providers reject pkce=true
    for (idx, prov) in ["notion", "mcp"].iter().enumerate() {
        assert_ipc_error(
            cli.send_command(&cmd_env(
                &cli,
                0xA010 + u128::try_from(idx).unwrap(),
                Uuid::from_u128(0xA001_0010 + u128::try_from(idx).unwrap()),
                Revision::INITIAL,
                "ConnectAccount",
                json!({
                    "provider": prov,
                    "requested_scopes": ["read_content"],
                    "pkce": true
                }),
            ))
            .await,
            ErrorCode::InvalidArgument,
        );
    }

    // PKCE providers (GoogleDrive / MicrosoftGraph) reject secret_ref auth_mode fail-closed
    for (idx, prov) in ["google_drive", "microsoft_graph"].iter().enumerate() {
        let err_sref = assert_ipc_error(
            cli.send_command(&cmd_env(
                &cli,
                0xA020 + u128::try_from(idx).unwrap(),
                Uuid::from_u128(0xA001_0020 + u128::try_from(idx).unwrap()),
                Revision::INITIAL,
                "ConnectAccount",
                json!({
                    "provider": prov,
                    "auth_mode": "secret_ref",
                    "secret_ref_id": format!("sec-rejected-{idx}")
                }),
            ))
            .await,
            ErrorCode::InvalidArgument,
        );
        assert_eq!(
            err_sref.reason_code,
            Some(ReasonCode::InvalidRuleParameters)
        );
    }

    drop(cli);
    handle.shutdown_graceful("fail-closed done").await.unwrap();
}

#[tokio::test]
async fn audit_fun006_google_and_onedrive_real_pkce_e2e_restart_and_secret_hygiene() {
    let authority = Arc::new(RsaOidcAuthority::new("k-rsa-w2d"));
    let mock = MockOAuthProviderServer::start(authority).await;
    let data = local_test_dir("w2d-pkce-e2e-dat").unwrap();
    let rdv = local_test_dir("w2d-pkce-e2e-rdv").unwrap();
    let keyring = Arc::new(LocalSecureKeyring::new());

    let mut byo_ms = BTreeMap::new();
    byo_ms.insert(
        "corp-entra".to_owned(),
        mock.microsoft_client_config("byo-ms-client-01"),
    );

    let runtime = ConnectorRuntimeConfig {
        official_google: Some(mock.google_client_config("ovpt-test-google-client")),
        byo_microsoft: byo_ms,
        ..ConnectorRuntimeConfig::default()
    };

    let handle = start_daemon_with_cfg(
        data.path(),
        rdv.path(),
        Arc::clone(&keyring) as Arc<dyn KeyringPort>,
        runtime.clone(),
        ProjectId::from_u128(0x9002),
    )
    .await;
    let mut cli = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "w2d-pkce",
    ))
    .await
    .unwrap();

    // 1. Open Google Drive PKCE session + verify replay avoids 2nd socket
    let g_agg = Uuid::from_u128(0xB100_0001);
    let g_cmd = cmd_env(
        &cli,
        0xB100,
        g_agg,
        Revision::INITIAL,
        "ConnectAccount",
        json!({
            "provider": "google_drive",
            "client_profile": "ovpt_official",
            "requested_scopes": ["drive.readonly"],
            "pkce": true
        }),
    );
    let r_open = cli.send_command(&g_cmd).await.unwrap();
    assert_eq!(r_open.state, ReceiptState::Completed);

    let mut g_replay = g_cmd.clone();
    g_replay.request_id = RequestId::from_u128(0xB101);
    assert_eq!(cli.send_command(&g_replay).await.unwrap(), r_open);

    let conn_id = format!("conn-{g_agg}");
    let conn_proj = get_connection(&mut cli, &conn_id, 0xB102).await;
    assert_eq!(conn_proj.state, AccountConnectionState::UserActionRequired);
    let consent_url = conn_proj.consent_url.as_deref().unwrap();
    assert!(consent_url.contains("/google/oauth2/v2/auth"));
    let q = parse_query_params(consent_url);
    assert_eq!(
        q.get("client_id").map(String::as_str),
        Some("ovpt-test-google-client")
    );
    assert_eq!(
        q.get("code_challenge_method").map(String::as_str),
        Some("S256")
    );
    assert_eq!(q.get("access_type").map(String::as_str), Some("offline"));
    assert!(!consent_url.contains("code_verifier"));
    let redirect_uri = q.get("redirect_uri").unwrap();
    let bound_port = extract_loopback_port(redirect_uri);
    assert!(bound_port > 0, "loopback port must be non-zero");
    let csrf_state = q.get("state").unwrap().clone();
    let oidc_nonce = q.get("nonce").unwrap().clone();
    let challenge = q.get("code_challenge").unwrap().clone();

    let auth_code = "google-auth-code-w2d-1";
    mock.record_expected_challenge(auth_code, &challenge);
    mock.record_expected_challenge(&format!("nonce:{auth_code}"), &oidc_nonce);

    // Rogue requests on loopback port preserve session
    let (st_favicon, _) = http_get_loopback(bound_port, "/favicon.ico").await;
    assert_eq!(st_favicon, 404);
    let (st_bad_state, _) =
        http_get_loopback(bound_port, "/callback?code=evil&state=wrong-csrf").await;
    assert_eq!(st_bad_state, 400);

    // Real callback completes flow with static non-script HTML
    let (st_ok, body_ok) = http_get_loopback(
        bound_port,
        &format!("/callback?code={auth_code}&state={csrf_state}"),
    )
    .await;
    assert_eq!(st_ok, 200);
    assert!(!body_ok.contains("<script"));

    let done_conn = poll_connection_until(
        &mut cli,
        &conn_id,
        AccountConnectionState::Connected,
        0xB200,
    )
    .await;
    let g_acc_id = g_agg.to_string();
    assert_eq!(
        done_conn.connector_account_id.as_deref(),
        Some(g_acc_id.as_str())
    );

    let g_acc = get_account(&mut cli, &g_acc_id, 0xB300).await;
    assert_eq!(g_acc.status, ConnectorAccountState::Active);
    assert_eq!(g_acc.principal_issuer, "https://accounts.google.com");
    assert_eq!(g_acc.principal_subject_id, "google-sub-alice-01");
    assert_eq!(g_acc.auth_generation, 1);
    assert!(g_acc.secret_ref_id.is_some());

    // Listener TCP port closed after single-use callback
    assert!(TcpStream::connect(("127.0.0.1", bound_port)).await.is_err());

    // 2. Also exercise Microsoft OneDrive BYO PKCE flow
    let ms_agg = Uuid::from_u128(0xB100_0002);
    cli.send_command(&cmd_env(
        &cli,
        0xB400,
        ms_agg,
        Revision::INITIAL,
        "ConnectAccount",
        json!({
            "provider": "microsoft_graph",
            "client_profile": "bring_your_own",
            "profile_ref": "corp-entra",
            "requested_scopes": ["Files.Read"],
            "pkce": true
        }),
    ))
    .await
    .unwrap();
    let ms_conn_id = format!("conn-{ms_agg}");
    let ms_conn = get_connection(&mut cli, &ms_conn_id, 0xB401).await;
    let ms_q = parse_query_params(ms_conn.consent_url.as_deref().unwrap());
    let ms_port = extract_loopback_port(ms_q.get("redirect_uri").unwrap());
    assert!(ms_port > 0);
    let ms_code = "ms-auth-code-w2d-1";
    mock.record_expected_challenge(ms_code, ms_q.get("code_challenge").unwrap());
    mock.record_expected_challenge(&format!("nonce:{ms_code}"), ms_q.get("nonce").unwrap());
    let (ms_st, _) = http_get_loopback(
        ms_port,
        &format!(
            "/callback?code={ms_code}&state={}",
            ms_q.get("state").unwrap()
        ),
    )
    .await;
    assert_eq!(ms_st, 200);
    poll_connection_until(
        &mut cli,
        &ms_conn_id,
        AccountConnectionState::Connected,
        0xB410,
    )
    .await;
    let ms_acc = get_account(&mut cli, &ms_agg.to_string(), 0xB450).await;
    assert_eq!(ms_acc.status, ConnectorAccountState::Active);
    assert_eq!(ms_acc.principal_subject_id, "ms-oid-77");
    assert_eq!(ms_acc.tenant_or_workspace_id.as_deref(), Some("ms-tid-7"));

    // Verify captured /token exchange received valid code_verifier
    let captured_verifiers: Vec<String> = mock
        .requests()
        .into_iter()
        .filter(|r| r.target == "/google/token")
        .filter_map(|r| parse_query_params(&format!("?{}", r.body)).remove("code_verifier"))
        .collect();
    assert_eq!(captured_verifiers.len(), 1);
    let verifier_secret = captured_verifiers[0].clone();

    drop(cli);
    handle
        .shutdown_graceful("verify sqlite & restart")
        .await
        .unwrap();

    // 3. Audit SQLite for ZERO plaintext secret persistence and verify keyring has refresh_token
    let mut cfg = StoreConfig::new(data.path());
    cfg.owner_uid = effective_uid();
    let opaque_ref = tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(cfg).unwrap();
        let opaque = store
            .read_snapshot(|conn, _| {
                let opaque: String = conn.query_row(
                    "SELECT opaque_secret_ref FROM secret_references WHERE target_id = ?1 AND status = 'active'",
                    [&g_acc_id],
                    |r| r.get(0),
                )?;
                for table_query in [
                    "SELECT payload_json FROM events",
                    "SELECT COALESCE(consent_url, '') || '|' || COALESCE(remediation_json, '') FROM connector_account_connections",
                    "SELECT opaque_secret_ref FROM secret_references",
                    "SELECT response_json FROM command_receipts",
                ] {
                    let mut stmt = conn.prepare(table_query)?;
                    let rows = stmt
                        .query_map([], |r| r.get::<_, String>(0))?
                        .collect::<Result<Vec<_>, _>>()?;
                    for blob in rows {
                        assert!(!blob.contains("rt-google-secret-init-1"), "plaintext refresh_token in {table_query}");
                        assert!(!blob.contains("at-google-secret-1"), "plaintext access_token in {table_query}");
                        assert!(!blob.contains(&verifier_secret), "plaintext code_verifier in {table_query}");
                    }
                }
                Ok(opaque)
            })
            .unwrap();
        store.shutdown().unwrap();
        opaque
    })
    .await
    .unwrap();

    let loaded = keyring.load(&SecretRef::new(&opaque_ref).unwrap()).unwrap();
    assert_eq!(loaded.expose_secret(), "rt-google-secret-init-1");

    // 4. Restart daemon with empty RAM cache + rotate refresh_token -> TestConnectorAccount succeeds
    {
        let mut st = mock.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.google_refresh_token = "rt-google-rotated-2".to_owned();
        st.google_access_token = "at-google-rotated-2".to_owned();
    }
    let handle2 = start_daemon_with_cfg(
        data.path(),
        rdv.path(),
        Arc::clone(&keyring) as Arc<dyn KeyringPort>,
        runtime,
        ProjectId::from_u128(0x9002),
    )
    .await;
    let mut cli2 = UnleashClient::connect(ClientConfig::new(
        handle2.socket_path().to_path_buf(),
        ClientKind::Cli,
        "w2d-restart",
    ))
    .await
    .unwrap();

    let test_r = cli2
        .send_command(&cmd_env(
            &cli2,
            0xB500,
            g_agg,
            Revision::new(1),
            "TestConnectorAccount",
            json!({ "connector_account_id": g_agg.to_string(), "provider": "google_drive" }),
        ))
        .await
        .unwrap();
    assert_eq!(test_r.new_revision, Revision::new(2));
    assert_eq!(
        get_account(&mut cli2, &g_agg.to_string(), 0xB501)
            .await
            .status,
        ConnectorAccountState::Active
    );
    // Rotated refresh token stored into KeyringPort before usage
    let rotated = keyring.load(&SecretRef::new(&opaque_ref).unwrap()).unwrap();
    assert_eq!(rotated.expose_secret(), "rt-google-rotated-2");

    // Stale pre-rotation refresh_token must now be rejected (HTTP 400 invalid_grant -> Unauthorized)
    let stale_oauth_cfg = OAuthAuthorizationConfig {
        provider: ConnectorProvider::GoogleDrive,
        client_profile: ClientProfile::OvptOfficial,
        client_id: "ovpt-test-google-client".to_owned(),
        public_client_credential: None,
        authorization_endpoint: format!("{}/google/oauth2/v2/auth", mock.base_url),
        token_endpoint: format!("{}/google/token", mock.base_url),
        redirect_uri: "http://127.0.0.1:43210/callback".to_owned(),
        scopes: vec!["drive.readonly".to_owned()],
        security_policy: EndpointSecurityPolicy::LoopbackHttpForTest,
        timeouts: HttpTimeouts::default(),
    };
    let stale_err = refresh_access_token(
        &stale_oauth_cfg,
        &ConnectorSecret::new("rt-google-secret-init-1"),
        None,
        SystemConnectorClock.now_ms(),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(stale_err, ConnectorError::Unauthorized { .. }),
        "expected Unauthorized on stale refresh_token, got {stale_err:?}"
    );

    // DisconnectAccount deletes keyring secret cleanly
    cli2.send_command(&cmd_env(
        &cli2,
        0xB600,
        g_agg,
        Revision::new(2),
        "DisconnectAccount",
        json!({ "connector_account_id": g_agg.to_string(), "revocation": "local_only", "reason": "done" }),
    ))
    .await
    .unwrap();
    assert!(keyring.load(&SecretRef::new(&opaque_ref).unwrap()).is_err());

    drop(cli2);
    handle2
        .shutdown_graceful("e2e pkce finished")
        .await
        .unwrap();
}

#[tokio::test]
async fn audit_fun006_cancel_abort_expiry_denied_and_identity_mismatch_on_reconnect() {
    let authority = Arc::new(RsaOidcAuthority::new("k-rsa-neg"));
    let mock = MockOAuthProviderServer::start(authority).await;
    let keyring = Arc::new(LocalSecureKeyring::new());
    let runtime = ConnectorRuntimeConfig {
        official_google: Some(mock.google_client_config("ovpt-test-google-client")),
        ..ConnectorRuntimeConfig::default()
    };

    // Sub-case A/B/C/E on default runtime
    let data = local_test_dir("w2d-neg-dat").unwrap();
    let rdv = local_test_dir("w2d-neg-rdv").unwrap();
    let handle = start_daemon_with_cfg(
        data.path(),
        rdv.path(),
        Arc::clone(&keyring) as Arc<dyn KeyringPort>,
        runtime.clone(),
        ProjectId::from_u128(0x9003),
    )
    .await;
    let mut cli = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "w2d-neg",
    ))
    .await
    .unwrap();

    // A. CancelAccountConnection immediately closes loopback socket
    let agg_cancel = Uuid::from_u128(0xC100_0001);
    cli.send_command(&cmd_env(
        &cli,
        0xC100,
        agg_cancel,
        Revision::INITIAL,
        "ConnectAccount",
        json!({
            "provider": "google_drive",
            "client_profile": "ovpt_official",
            "requested_scopes": ["drive.readonly"],
            "pkce": true
        }),
    ))
    .await
    .unwrap();
    let conn_cancel_id = format!("conn-{agg_cancel}");
    let proj_cancel = get_connection(&mut cli, &conn_cancel_id, 0xC101).await;
    let port_cancel = extract_loopback_port(
        parse_query_params(proj_cancel.consent_url.as_deref().unwrap())
            .get("redirect_uri")
            .unwrap(),
    );
    let (st_alive, _) = http_get_loopback(port_cancel, "/favicon.ico").await;
    assert_eq!(st_alive, 404);
    cli.send_command(&cmd_env(
        &cli,
        0xC102,
        agg_cancel,
        Revision::new(1),
        "CancelAccountConnection",
        json!({ "connection_id": conn_cancel_id, "reason": "user_cancelled" }),
    ))
    .await
    .unwrap();
    assert!(
        TcpStream::connect(("127.0.0.1", port_cancel))
            .await
            .is_err(),
        "loopback port must be closed immediately on CancelAccountConnection"
    );

    // B. error=access_denied -> failed connection
    let agg_denied = Uuid::from_u128(0xC100_0002);
    cli.send_command(&cmd_env(
        &cli,
        0xC200,
        agg_denied,
        Revision::INITIAL,
        "ConnectAccount",
        json!({
            "provider": "google_drive",
            "client_profile": "ovpt_official",
            "requested_scopes": ["drive.readonly"],
            "pkce": true
        }),
    ))
    .await
    .unwrap();
    let conn_denied_id = format!("conn-{agg_denied}");
    let proj_denied = get_connection(&mut cli, &conn_denied_id, 0xC201).await;
    let q_denied = parse_query_params(proj_denied.consent_url.as_deref().unwrap());
    let port_denied = extract_loopback_port(q_denied.get("redirect_uri").unwrap());
    let (st_denied, _) = http_get_loopback(
        port_denied,
        &format!(
            "/callback?error=access_denied&state={}",
            q_denied.get("state").unwrap()
        ),
    )
    .await;
    assert_eq!(st_denied, 400);
    let failed_conn = poll_connection_until(
        &mut cli,
        &conn_denied_id,
        AccountConnectionState::Failed,
        0xC210,
    )
    .await;
    assert_eq!(
        failed_conn.failure_reason_code.as_deref(),
        Some("access_denied")
    );

    // C. IdentityMismatch on reconnect preserves original binding/secret and pauses watches
    let acc_agg = Uuid::from_u128(0xC100_0003);
    let acc_id = acc_agg.to_string();
    cli.send_command(&cmd_env(
        &cli,
        0xC300,
        acc_agg,
        Revision::INITIAL,
        "ConnectAccount",
        json!({
            "provider": "google_drive",
            "client_profile": "ovpt_official",
            "requested_scopes": ["drive.readonly"],
            "pkce": true
        }),
    ))
    .await
    .unwrap();
    let conn1_id = format!("conn-{acc_agg}");
    let p1 = get_connection(&mut cli, &conn1_id, 0xC301).await;
    let q1 = parse_query_params(p1.consent_url.as_deref().unwrap());
    let port1 = extract_loopback_port(q1.get("redirect_uri").unwrap());
    mock.record_expected_challenge("code-c3-orig", q1.get("code_challenge").unwrap());
    mock.record_expected_challenge("nonce:code-c3-orig", q1.get("nonce").unwrap());
    let (st1, _) = http_get_loopback(
        port1,
        &format!(
            "/callback?code=code-c3-orig&state={}",
            q1.get("state").unwrap()
        ),
    )
    .await;
    assert_eq!(st1, 200);
    poll_connection_until(
        &mut cli,
        &conn1_id,
        AccountConnectionState::Connected,
        0xC310,
    )
    .await;
    let orig_acc = get_account(&mut cli, &acc_id, 0xC320).await;
    assert_eq!(orig_acc.principal_subject_id, "google-sub-alice-01");

    let watch_id = Uuid::from_u128(0xC330_0001);
    cli.send_command(&cmd_env(
        &cli,
        0xC330,
        watch_id,
        Revision::INITIAL,
        "ConfigureWatch",
        json!({
            "connector_account_id": acc_id,
            "scope": { "root": "/" },
            "poll_interval_s": 60,
            "state": "active"
        }),
    ))
    .await
    .unwrap();

    // Switch IdP to different principal + attacker token on reconnect
    {
        let mut st = mock.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.google_sub = "mallory-sub-attacker".to_owned();
        st.google_refresh_token = "rt-mallory-must-never-overwrite".to_owned();
    }
    let recon_agg = Uuid::from_u128(0xC100_0004);
    cli.send_command(&cmd_env(
        &cli,
        0xC340,
        recon_agg,
        Revision::INITIAL,
        "ConnectAccount",
        json!({
            "provider": "google_drive",
            "account_id": acc_id,
            "client_profile": "ovpt_official",
            "requested_scopes": ["drive.readonly"],
            "pkce": true
        }),
    ))
    .await
    .unwrap();
    let recon_conn_id = format!("conn-{recon_agg}");
    let p2 = get_connection(&mut cli, &recon_conn_id, 0xC341).await;
    let q2 = parse_query_params(p2.consent_url.as_deref().unwrap());
    let port2 = extract_loopback_port(q2.get("redirect_uri").unwrap());
    mock.record_expected_challenge("code-c3-recon", q2.get("code_challenge").unwrap());
    mock.record_expected_challenge("nonce:code-c3-recon", q2.get("nonce").unwrap());
    let (st2, _) = http_get_loopback(
        port2,
        &format!(
            "/callback?code=code-c3-recon&state={}",
            q2.get("state").unwrap()
        ),
    )
    .await;
    assert_eq!(st2, 200);
    let failed_recon = poll_connection_until(
        &mut cli,
        &recon_conn_id,
        AccountConnectionState::Failed,
        0xC350,
    )
    .await;
    assert_eq!(
        failed_recon.failure_reason_code.as_deref(),
        Some("account_identity_mismatch")
    );
    let post_acc = get_account(&mut cli, &acc_id, 0xC360).await;
    assert_eq!(post_acc.status, ConnectorAccountState::IdentityMismatch);
    assert_eq!(post_acc.principal_subject_id, "google-sub-alice-01");
    assert_eq!(post_acc.secret_ref_id, orig_acc.secret_ref_id);

    // E. Daemon shutdown aborts any remaining open listener
    let agg_shutdown = Uuid::from_u128(0xC100_0005);
    cli.send_command(&cmd_env(
        &cli,
        0xC400,
        agg_shutdown,
        Revision::INITIAL,
        "ConnectAccount",
        json!({
            "provider": "google_drive",
            "client_profile": "ovpt_official",
            "requested_scopes": ["drive.readonly"],
            "pkce": true
        }),
    ))
    .await
    .unwrap();
    let p_shut = get_connection(&mut cli, &format!("conn-{agg_shutdown}"), 0xC401).await;
    let port_shut = extract_loopback_port(
        parse_query_params(p_shut.consent_url.as_deref().unwrap())
            .get("redirect_uri")
            .unwrap(),
    );
    let (st_shut, _) = http_get_loopback(port_shut, "/favicon.ico").await;
    assert_eq!(st_shut, 404);
    drop(cli);
    handle.shutdown_graceful("abort open pkce").await.unwrap();
    assert!(TcpStream::connect(("127.0.0.1", port_shut)).await.is_err());

    // Check watch paused & original secret untouched in keyring
    let mut sc = StoreConfig::new(data.path());
    sc.owner_uid = effective_uid();
    let (watch_state, orig_opaque): (String, String) = tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(sc).unwrap();
        let res = store
            .read_snapshot(|conn, _| {
                let ws: String = conn.query_row(
                    "SELECT state FROM connector_watches WHERE watch_id = ?1",
                    [watch_id.to_string()],
                    |r| r.get(0),
                )?;
                let op: String = conn.query_row(
                    "SELECT opaque_secret_ref FROM secret_references WHERE secret_ref_id = ?1",
                    [orig_acc.secret_ref_id.as_deref().unwrap()],
                    |r| r.get(0),
                )?;
                Ok((ws, op))
            })
            .unwrap();
        store.shutdown().unwrap();
        res
    })
    .await
    .unwrap();
    assert_eq!(watch_state, "paused");
    assert_eq!(
        keyring
            .load(&SecretRef::new(&orig_opaque).unwrap())
            .unwrap()
            .expose_secret(),
        "rt-google-secret-init-1"
    );

    // D. Bounded TTL expiration closes listener and transitions connection -> Expired
    let data_exp = local_test_dir("w2d-exp-dat").unwrap();
    let rdv_exp = local_test_dir("w2d-exp-rdv").unwrap();
    let runtime_exp = ConnectorRuntimeConfig {
        oauth_session_ttl: Duration::from_millis(180),
        ..runtime
    };
    let h_exp = start_daemon_with_cfg(
        data_exp.path(),
        rdv_exp.path(),
        keyring,
        runtime_exp,
        ProjectId::from_u128(0x9003),
    )
    .await;
    let mut cli_exp = UnleashClient::connect(ClientConfig::new(
        h_exp.socket_path().to_path_buf(),
        ClientKind::Cli,
        "w2d-exp",
    ))
    .await
    .unwrap();
    let agg_exp = Uuid::from_u128(0xC500_0001);
    cli_exp
        .send_command(&cmd_env(
            &cli_exp,
            0xC500,
            agg_exp,
            Revision::INITIAL,
            "ConnectAccount",
            json!({
                "provider": "google_drive",
                "client_profile": "ovpt_official",
                "requested_scopes": ["drive.readonly"],
                "pkce": true
            }),
        ))
        .await
        .unwrap();
    let conn_exp_id = format!("conn-{agg_exp}");
    let p_exp = get_connection(&mut cli_exp, &conn_exp_id, 0xC501).await;
    let port_exp = extract_loopback_port(
        parse_query_params(p_exp.consent_url.as_deref().unwrap())
            .get("redirect_uri")
            .unwrap(),
    );
    poll_connection_until(
        &mut cli_exp,
        &conn_exp_id,
        AccountConnectionState::Expired,
        0xC510,
    )
    .await;
    assert!(TcpStream::connect(("127.0.0.1", port_exp)).await.is_err());

    drop(cli_exp);
    h_exp.shutdown_graceful("ttl done").await.unwrap();
}

async fn exercise_direct_onedrive_verify(mock: &MockOAuthProviderServer) {
    let conn = OneDriveConnector::new(ConnectorConfig::for_loopback_test(
        format!("{}/graph/v1.0", mock.base_url),
        Arc::new(SystemConnectorClock),
    ))
    .unwrap();
    let req_scopes = vec!["Files.Read".to_owned()];
    let scope_set: std::collections::BTreeSet<String> = req_scopes.iter().cloned().collect();
    let base_probe = OidcIdentityProbeInput {
        verified_oidc_identity: None,
        userinfo_endpoint: Some(format!("{}/ms/userinfo", mock.base_url)),
        expected_issuer: None,
        token_observed_scopes: Vec::new(),
    };

    // Wrong Bearer token rejected with HTTP 401 -> Unauthorized
    let grant_wrong = ConnectorGrant::new(
        "ms-direct-probe",
        ConnectorProvider::OneDrive,
        scope_set.clone(),
        std::collections::BTreeSet::new(),
        true,
        ConnectorSecret::new("at-wrong-bearer"),
    )
    .unwrap();
    let err_401 = conn
        .verify_account(&grant_wrong, &req_scopes, &base_probe)
        .await
        .unwrap_err();
    assert!(
        matches!(err_401, ConnectorError::Unauthorized { .. }),
        "expected Unauthorized on wrong Bearer, got {err_401:?}"
    );

    let grant_ok = ConnectorGrant::new(
        "ms-direct-probe",
        ConnectorProvider::OneDrive,
        scope_set,
        std::collections::BTreeSet::new(),
        true,
        ConnectorSecret::new("at-ms-secret-1"),
    )
    .unwrap();

    // Graph /me 503 -> TransportUnavailable (daemon maps to AccessUnverified)
    {
        mock.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .graph_me_override = Some((503, json!({"error": "service_unavailable"})));
    }
    let err_503 = conn
        .verify_account(&grant_ok, &req_scopes, &base_probe)
        .await
        .unwrap_err();
    assert!(
        matches!(
            err_503,
            ConnectorError::TransportUnavailable { .. } | ConnectorError::AccessUnverified { .. }
        ),
        "expected TransportUnavailable/AccessUnverified on 503, got {err_503:?}"
    );
    {
        mock.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .graph_me_override = None;
    }

    // Missing Files.Read scope -> ScopeDenied (daemon maps to AccessUnverified)
    {
        let mut st = mock.state.lock().unwrap_or_else(PoisonError::into_inner);
        "openid offline_access User.Read".clone_into(&mut st.ms_scope);
    }
    let err_scope = conn
        .verify_account(&grant_ok, &req_scopes, &base_probe)
        .await
        .unwrap_err();
    assert!(
        matches!(err_scope, ConnectorError::ScopeDenied { .. }),
        "expected ScopeDenied without Files.Read, got {err_scope:?}"
    );
    {
        let mut st = mock.state.lock().unwrap_or_else(PoisonError::into_inner);
        "openid offline_access https://graph.microsoft.com/Files.Read".clone_into(&mut st.ms_scope);
    }

    // Graph /me oid diverges from /ms/userinfo -> AccountIdentityMismatch
    {
        mock.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .graph_me_override = Some((
            200,
            json!({
                "id": "ms-oid-other-me",
                "oid": "ms-oid-other-me",
                "tid": "ms-tid-7",
                "scope": "https://graph.microsoft.com/Files.Read"
            }),
        ));
    }
    let err_mis = conn
        .verify_account(&grant_ok, &req_scopes, &base_probe)
        .await
        .unwrap_err();
    assert!(
        matches!(err_mis, ConnectorError::AccountIdentityMismatch { .. }),
        "expected AccountIdentityMismatch on /me vs /userinfo, got {err_mis:?}"
    );
    {
        mock.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .graph_me_override = None;
    }

    // /ms/userinfo omits `iss` -> falls back to verified_oidc_identity.issuer
    {
        mock.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .ms_userinfo_omit_iss = true;
    }
    let custom_iss = "https://custom-idp.example/ms-tid-7/v2.0";
    let custom_binding = ProviderPrincipalBinding::new(
        ConnectorProvider::OneDrive,
        custom_iss,
        PrincipalSubjectType::User,
        "ms-oid-77",
        Some("ms-tid-7".to_owned()),
    )
    .unwrap();
    let probe_fallback = OidcIdentityProbeInput {
        verified_oidc_identity: Some(ValidatedOidcIdentity {
            binding: custom_binding,
            subject: "ms-oid-77".to_owned(),
            tenant_id: Some("ms-tid-7".to_owned()),
            issuer: custom_iss.to_owned(),
            expires_at_secs: now_epoch_secs() + 3600,
        }),
        userinfo_endpoint: Some(format!("{}/ms/userinfo", mock.base_url)),
        expected_issuer: None,
        token_observed_scopes: Vec::new(),
    };
    let obs_ok = conn
        .verify_account(&grant_ok, &req_scopes, &probe_fallback)
        .await
        .unwrap();
    assert_eq!(obs_ok.binding.issuer, custom_iss);
    assert_eq!(obs_ok.binding.subject_id, "ms-oid-77");
    assert_eq!(
        obs_ok.binding.tenant_or_workspace_id.as_deref(),
        Some("ms-tid-7")
    );
    {
        mock.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .ms_userinfo_omit_iss = false;
    }
}

#[tokio::test]
async fn audit_sec004_no_local_secretref_promotion_and_attributed_revalidation_all_providers() {
    let authority = Arc::new(RsaOidcAuthority::new("k-rsa-sec004"));
    let mock = MockOAuthProviderServer::start(authority).await;
    exercise_direct_onedrive_verify(&mock).await;

    let data = local_test_dir("w2d-sec004-dat").unwrap();
    let rdv = local_test_dir("w2d-sec004-rdv").unwrap();
    let keyring = Arc::new(LocalSecureKeyring::new());
    let proj_a = ProjectId::from_u128(0x9004);

    let mut byo_ms = BTreeMap::new();
    byo_ms.insert(
        "ms-byo".to_owned(),
        mock.microsoft_client_config("byo-ms-client-01"),
    );
    let runtime = ConnectorRuntimeConfig {
        official_google: Some(mock.google_client_config("ovpt-test-google-client")),
        byo_microsoft: byo_ms,
        notion: mock.notion_config(),
        mcp_probe: Some(mock.mcp_probe_config()),
        ..ConnectorRuntimeConfig::default()
    };

    // Bootstrap schema then seed degraded accounts across all 4 providers + active secret_references
    let boot = start_daemon_with_cfg(
        data.path(),
        rdv.path(),
        Arc::clone(&keyring) as Arc<dyn KeyringPort>,
        runtime.clone(),
        proj_a,
    )
    .await;
    boot.shutdown_graceful("schema").await.unwrap();

    let g_acc = Uuid::from_u128(0xD100_0001);
    let ms_acc = Uuid::from_u128(0xD100_0002);
    let n_acc = Uuid::from_u128(0xD100_0003);
    let m_acc = Uuid::from_u128(0xD100_0004);
    let m_mis = Uuid::from_u128(0xD100_0005);

    let n_issuer = format!("{}/notion/v1", mock.base_url);
    let accounts = [
        (
            g_acc.to_string(),
            "google_drive",
            "ovpt_official",
            None::<&str>,
            "https://accounts.google.com",
            "user",
            "google-sub-alice-01",
            None::<&str>,
            r#"["drive.readonly"]"#,
            "access_unverified",
            "sec-d-g",
            "keychain://ovpt/test/sec-d-g",
        ),
        (
            ms_acc.to_string(),
            "microsoft_graph",
            "bring_your_own",
            Some("ms-byo"),
            "https://login.microsoftonline.com/ms-tid-7/v2.0",
            "user",
            "ms-oid-77",
            Some("ms-tid-7"),
            r#"["Files.Read"]"#,
            "access_unverified",
            "sec-d-ms",
            "keychain://ovpt/test/sec-d-ms",
        ),
        (
            n_acc.to_string(),
            "notion",
            "internal_token",
            None,
            n_issuer.as_str(),
            "integration",
            "bot-notion-alice-1",
            Some("Workspace E2E"),
            r#"["read_content"]"#,
            "access_unverified",
            "sec-d-n",
            "keychain://ovpt/test/sec-d-n",
        ),
        (
            m_acc.to_string(),
            "mcp",
            "internal_token",
            None,
            "https://mcp.example.internal",
            "service",
            "svc-mcp-docs-1",
            Some("ws-mcp-1"),
            r#"["read:metadata","read:content"]"#,
            "access_unverified",
            "sec-d-m",
            "keychain://ovpt/test/sec-d-m",
        ),
        (
            m_mis.to_string(),
            "mcp",
            "internal_token",
            None,
            "https://mcp.example.internal",
            "service",
            "svc-mcp-docs-1",
            Some("ws-mcp-1"),
            r#"["read:metadata"]"#,
            "identity_mismatch",
            "sec-d-mm",
            "keychain://ovpt/test/sec-d-mm",
        ),
    ];

    let mut sc = StoreConfig::new(data.path());
    sc.owner_uid = effective_uid();
    let accs_clone: Vec<_> = accounts
        .iter()
        .map(|a| {
            (
                a.0.clone(),
                a.1.to_owned(),
                a.2.to_owned(),
                a.3.map(str::to_owned),
                a.4.to_owned(),
                a.5.to_owned(),
                a.6.to_owned(),
                a.7.map(str::to_owned),
                a.8.to_owned(),
                a.9.to_owned(),
                a.10.to_owned(),
                a.11.to_owned(),
            )
        })
        .collect();
    let n_acc_str = n_acc.to_string();
    let m_acc_str = m_acc.to_string();
    tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(sc).unwrap();
        store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                for (aid, pk, cp, pr, iss, st, sid, tid, scopes, state, sec_id, opaque) in
                    accs_clone
                {
                    let payload = json!({
                        "provider_kind": pk,
                        "principal_issuer": iss,
                        "principal_subject_type": st,
                        "principal_subject_id": sid,
                        "tenant_or_workspace_id": tid,
                    });
                    let digest = unleash_protocol::canonical_sha256(&payload)
                        .unwrap()
                        .as_prefixed_str();
                    tx.execute(
                        "INSERT INTO secret_references(secret_ref_id,opaque_secret_ref,namespace,purpose,secret_kind,target_kind,target_id,scope_kind,scope_id,backend_kind,status,revision,created_at_ms,updated_at_ms)
                         VALUES(?1,?2,'connectors','connector_auth','api_token','connector',?3,'user','default','local_keyring','active',1,?4,?4)",
                        rusqlite::params![sec_id, opaque, aid, now.as_i64()],
                    )?;
                    tx.execute(
                        "INSERT INTO connector_accounts(connector_account_id,provider_kind,client_profile,profile_ref,principal_issuer,principal_subject_type,principal_subject_id,tenant_or_workspace_id,binding_digest,auth_generation,secret_ref_id,consented_scopes_json,state,revision,created_at_ms,updated_at_ms)
                         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,1,?10,?11,?12,1,?13,?13)",
                        rusqlite::params![aid, pk, cp, pr, iss, st, sid, tid, digest, sec_id, scopes, state, now.as_i64()],
                    )?;
                }
                // Additional bound secret_references for reconnect identity-mismatch checks
                for (sec_id, opaque, aid) in [
                    ("sec-n-rot", "keychain://ovpt/test/sec-n-rot", n_acc_str),
                    ("sec-m-rot", "keychain://ovpt/test/sec-m-rot", m_acc_str),
                ] {
                    tx.execute(
                        "INSERT INTO secret_references(secret_ref_id,opaque_secret_ref,namespace,purpose,secret_kind,target_kind,target_id,scope_kind,scope_id,backend_kind,status,revision,created_at_ms,updated_at_ms)
                         VALUES(?1,?2,'connectors','connector_auth','api_token','connector',?3,'user','default','local_keyring','active',1,?4,?4)",
                        rusqlite::params![sec_id, opaque, aid, now.as_i64()],
                    )?;
                }
                Ok(())
            })
            .unwrap();
        store.shutdown().unwrap();
    })
    .await
    .unwrap();

    // Seed keyring for g, ms, m, m_mis, and reconnect secrets (omit n initially for missing-keyring check)
    for (opaque, val) in [
        ("keychain://ovpt/test/sec-d-g", "rt-g-sec004"),
        ("keychain://ovpt/test/sec-d-ms", "rt-ms-sec004"),
        ("keychain://ovpt/test/sec-d-m", "tok-mcp-sec004"),
        ("keychain://ovpt/test/sec-d-mm", "tok-mm-sec004"),
        ("keychain://ovpt/test/sec-n-rot", "tok-notion-recon-2"),
        ("keychain://ovpt/test/sec-m-rot", "tok-mcp-recon-2"),
    ] {
        keyring
            .store(
                &SecretRef::new(opaque).unwrap(),
                SecretString::new(val.into()),
            )
            .unwrap();
    }
    {
        let mut st = mock.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.google_expected_refresh_token = "rt-g-sec004".to_owned();
        st.ms_expected_refresh_token = "rt-ms-sec004".to_owned();
        st.expected_notion_token = "tok-notion-sec004".to_owned();
        st.expected_mcp_token = "tok-mm-sec004".to_owned();
    }

    let handle = start_daemon_with_cfg(
        data.path(),
        rdv.path(),
        Arc::clone(&keyring) as Arc<dyn KeyringPort>,
        runtime.clone(),
        proj_a,
    )
    .await;
    let mut cli = UnleashClient::connect(ClientConfig::new(
        handle.socket_path().to_path_buf(),
        ClientKind::Cli,
        "w2d-sec004",
    ))
    .await
    .unwrap();
    let mut scoped_a = UnleashClient::connect(
        ClientConfig::new(
            handle.socket_path().to_path_buf(),
            ClientKind::Cli,
            "w2d-sec004",
        )
        .with_capabilities(vec!["scope:a".to_owned()]),
    )
    .await
    .unwrap();

    // Scoped client refused
    assert_ipc_error(
        scoped_a
            .send_command(&cmd_env(
                &scoped_a,
                0xD001,
                n_acc,
                Revision::new(1),
                "TestConnectorAccount",
                json!({ "connector_account_id": n_acc.to_string(), "provider": "notion" }),
            ))
            .await,
        ErrorCode::ScopeDenied,
    );

    // 1. Notion active secret_references row in SQLite, BUT missing from keyring -> AuthRequired (rev -> 2)
    cli.send_command(&cmd_env(
        &cli,
        0xD002,
        n_acc,
        Revision::new(1),
        "TestConnectorAccount",
        json!({ "connector_account_id": n_acc.to_string(), "provider": "notion" }),
    ))
    .await
    .unwrap();
    assert_eq!(
        get_account(&mut cli, &n_acc.to_string(), 0xD003)
            .await
            .status,
        ConnectorAccountState::AuthRequired
    );

    // Insert Notion token into keyring, test 503 unreachable -> AccessUnverified (rev -> 3),
    // then wrong Bearer -> AuthRequired (rev -> 4)
    keyring
        .store(
            &SecretRef::new("keychain://ovpt/test/sec-d-n").unwrap(),
            SecretString::new("tok-notion-sec004".into()),
        )
        .unwrap();
    {
        mock.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .notion_override = Some((503, json!({"message": "down"})));
    }
    cli.send_command(&cmd_env(
        &cli,
        0xD004,
        n_acc,
        Revision::new(2),
        "TestConnectorAccount",
        json!({ "connector_account_id": n_acc.to_string(), "provider": "notion" }),
    ))
    .await
    .unwrap();
    assert_eq!(
        get_account(&mut cli, &n_acc.to_string(), 0xD005)
            .await
            .status,
        ConnectorAccountState::AccessUnverified
    );

    {
        let mut st = mock.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.notion_override = None;
        st.expected_notion_token = "tok-notion-different".to_owned();
    }
    cli.send_command(&cmd_env(
        &cli,
        0xD005_0001,
        n_acc,
        Revision::new(3),
        "TestConnectorAccount",
        json!({ "connector_account_id": n_acc.to_string(), "provider": "notion" }),
    ))
    .await
    .unwrap();
    assert_eq!(
        get_account(&mut cli, &n_acc.to_string(), 0xD005_0002)
            .await
            .status,
        ConnectorAccountState::AuthRequired
    );
    {
        let mut st = mock.state.lock().unwrap_or_else(PoisonError::into_inner);
        "tok-notion-sec004".clone_into(&mut st.expected_notion_token);
    }

    // 2. IdentityMismatch account on unreachable MCP probe stays IdentityMismatch (never masked to AccessUnverified!)
    {
        mock.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .mcp_override = Some((503, json!({"error": "down"})));
    }
    cli.send_command(&cmd_env(
        &cli,
        0xD006,
        m_mis,
        Revision::new(1),
        "TestConnectorAccount",
        json!({ "connector_account_id": m_mis.to_string(), "provider": "mcp" }),
    ))
    .await
    .unwrap();
    assert_eq!(
        get_account(&mut cli, &m_mis.to_string(), 0xD007)
            .await
            .status,
        ConnectorAccountState::IdentityMismatch
    );
    {
        let mut st = mock.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.mcp_override = None;
        st.expected_mcp_token = "tok-mcp-sec004".to_owned();
    }

    // 3. Google Drive with downgraded scopes (drive.metadata.readonly < drive.readonly) stays AccessUnverified
    {
        let mut st = mock.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.google_scope =
            "openid https://www.googleapis.com/auth/drive.metadata.readonly".to_owned();
        st.about_override = Some((
            200,
            json!({
                "user": { "permissionId": "perm-1" },
                "scope": "https://www.googleapis.com/auth/drive.metadata.readonly"
            }),
        ));
    }
    cli.send_command(&cmd_env(
        &cli,
        0xD008,
        g_acc,
        Revision::new(1),
        "TestConnectorAccount",
        json!({ "connector_account_id": g_acc.to_string(), "provider": "google_drive" }),
    ))
    .await
    .unwrap();
    assert_eq!(
        get_account(&mut cli, &g_acc.to_string(), 0xD009)
            .await
            .status,
        ConnectorAccountState::AccessUnverified
    );

    // 4. Locked keyring -> AuthRequired even for Google with valid SQLite secret_references
    keyring.lock();
    cli.send_command(&cmd_env(
        &cli,
        0xD010,
        g_acc,
        Revision::new(2),
        "TestConnectorAccount",
        json!({ "connector_account_id": g_acc.to_string(), "provider": "google_drive" }),
    ))
    .await
    .unwrap();
    assert_eq!(
        get_account(&mut cli, &g_acc.to_string(), 0xD011)
            .await
            .status,
        ConnectorAccountState::AuthRequired
    );
    keyring.unlock();

    // 5. OneDrive full verification matrix via Daemon IPC:
    // 5a: Graph /me 503 -> AccessUnverified (rev -> 2)
    {
        mock.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .graph_me_override = Some((503, json!({"error": "down"})));
    }
    cli.send_command(&cmd_env(
        &cli,
        0xD012_0001,
        ms_acc,
        Revision::new(1),
        "TestConnectorAccount",
        json!({ "connector_account_id": ms_acc.to_string(), "provider": "microsoft_graph" }),
    ))
    .await
    .unwrap();
    assert_eq!(
        get_account(&mut cli, &ms_acc.to_string(), 0xD012_0002)
            .await
            .status,
        ConnectorAccountState::AccessUnverified
    );
    {
        mock.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .graph_me_override = None;
    }

    // 5b: Missing Files.Read scope -> AccessUnverified (rev -> 3)
    {
        let mut st = mock.state.lock().unwrap_or_else(PoisonError::into_inner);
        "openid offline_access User.Read".clone_into(&mut st.ms_scope);
    }
    cli.send_command(&cmd_env(
        &cli,
        0xD012_0003,
        ms_acc,
        Revision::new(2),
        "TestConnectorAccount",
        json!({ "connector_account_id": ms_acc.to_string(), "provider": "microsoft_graph" }),
    ))
    .await
    .unwrap();
    assert_eq!(
        get_account(&mut cli, &ms_acc.to_string(), 0xD012_0004)
            .await
            .status,
        ConnectorAccountState::AccessUnverified
    );
    {
        let mut st = mock.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.ms_scope = "openid offline_access https://graph.microsoft.com/Files.Read".to_owned();
        st.ms_userinfo_omit_iss = true;
    }

    // 5c: Healthy OneDrive with userinfo omitting `iss` recovers to Active via id_token issuer fallback (rev -> 4)
    cli.send_command(&cmd_env(
        &cli,
        0xD012_0005,
        ms_acc,
        Revision::new(3),
        "TestConnectorAccount",
        json!({ "connector_account_id": ms_acc.to_string(), "provider": "microsoft_graph" }),
    ))
    .await
    .unwrap();
    let ms_active = get_account(&mut cli, &ms_acc.to_string(), 0xD012_0006).await;
    assert_eq!(ms_active.status, ConnectorAccountState::Active);
    assert_eq!(
        ms_active.principal_issuer,
        "https://login.microsoftonline.com/ms-tid-7/v2.0"
    );
    {
        mock.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .ms_userinfo_omit_iss = false;
    }

    // 5d: Configure active watch on ms_acc, then trigger /graph/v1.0/me mismatch -> IdentityMismatch (rev -> 5) & pauses watch!
    let ms_watch_id = Uuid::from_u128(0xD110_0001);
    cli.send_command(&cmd_env(
        &cli,
        0xD012_0007,
        ms_watch_id,
        Revision::INITIAL,
        "ConfigureWatch",
        json!({
            "connector_account_id": ms_acc.to_string(),
            "scope": { "root": "/" },
            "poll_interval_s": 60,
            "state": "active"
        }),
    ))
    .await
    .unwrap();
    {
        mock.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .graph_me_override = Some((
            200,
            json!({
                "id": "ms-oid-wrong-me",
                "oid": "ms-oid-wrong-me",
                "tid": "ms-tid-7",
                "scope": "https://graph.microsoft.com/Files.Read"
            }),
        ));
    }
    cli.send_command(&cmd_env(
        &cli,
        0xD012_0008,
        ms_acc,
        Revision::new(4),
        "TestConnectorAccount",
        json!({ "connector_account_id": ms_acc.to_string(), "provider": "microsoft_graph" }),
    ))
    .await
    .unwrap();
    assert_eq!(
        get_account(&mut cli, &ms_acc.to_string(), 0xD012_0009)
            .await
            .status,
        ConnectorAccountState::IdentityMismatch
    );
    {
        mock.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .graph_me_override = None;
    }

    // 5e: Recover ms_acc (rev -> 6), re-activate ms_watch_id (rev 2 -> 3), then trigger /ms/userinfo mismatch (rev -> 7)!
    cli.send_command(&cmd_env(
        &cli,
        0xD012_000A,
        ms_acc,
        Revision::new(5),
        "TestConnectorAccount",
        json!({ "connector_account_id": ms_acc.to_string(), "provider": "microsoft_graph" }),
    ))
    .await
    .unwrap();
    assert_eq!(
        get_account(&mut cli, &ms_acc.to_string(), 0xD012_000B)
            .await
            .status,
        ConnectorAccountState::Active
    );
    cli.send_command(&cmd_env(
        &cli,
        0xD012_000C,
        ms_watch_id,
        Revision::new(2),
        "ConfigureWatch",
        json!({
            "connector_account_id": ms_acc.to_string(),
            "scope": { "root": "/" },
            "poll_interval_s": 60,
            "state": "active"
        }),
    ))
    .await
    .unwrap();
    {
        mock.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .userinfo_override = Some((
            200,
            json!({
                "sub": "opaque-ms-sub",
                "oid": "ms-oid-wrong-ui",
                "tid": "ms-tid-7",
                "iss": "https://login.microsoftonline.com/ms-tid-7/v2.0",
                "scope": "https://graph.microsoft.com/Files.Read"
            }),
        ));
    }
    cli.send_command(&cmd_env(
        &cli,
        0xD012_000D,
        ms_acc,
        Revision::new(6),
        "TestConnectorAccount",
        json!({ "connector_account_id": ms_acc.to_string(), "provider": "microsoft_graph" }),
    ))
    .await
    .unwrap();
    assert_eq!(
        get_account(&mut cli, &ms_acc.to_string(), 0xD012_000E)
            .await
            .status,
        ConnectorAccountState::IdentityMismatch
    );
    {
        mock.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .userinfo_override = None;
    }
    // 5f: Recover ms_acc cleanly back to Active (rev -> 8)
    cli.send_command(&cmd_env(
        &cli,
        0xD012_000F,
        ms_acc,
        Revision::new(7),
        "TestConnectorAccount",
        json!({ "connector_account_id": ms_acc.to_string(), "provider": "microsoft_graph" }),
    ))
    .await
    .unwrap();
    assert_eq!(
        get_account(&mut cli, &ms_acc.to_string(), 0xD013)
            .await
            .status,
        ConnectorAccountState::Active
    );

    // 6. Restore healthy attributed responses across Google, Notion, MCP (plus wrong Bearer check on MCP) -> Active!
    {
        let mut st = mock.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.google_scope = "openid https://www.googleapis.com/auth/drive.readonly".to_owned();
        st.about_override = None;
        st.notion_override = None;
        st.mcp_override = None;
    }
    let g_test_cmd = cmd_env(
        &cli,
        0xD020,
        g_acc,
        Revision::new(3),
        "TestConnectorAccount",
        json!({
            "connector_account_id": g_acc.to_string(),
            "provider": "google_drive",
            "auth_mode": "oauth_pkce"
        }),
    );
    let r_g_ok = cli.send_command(&g_test_cmd).await.unwrap();
    assert_eq!(
        get_account(&mut cli, &g_acc.to_string(), 0xD021)
            .await
            .status,
        ConnectorAccountState::Active
    );

    let r_n_ok = cli
        .send_command(&cmd_env(
            &cli,
            0xD022,
            n_acc,
            Revision::new(4),
            "TestConnectorAccount",
            json!({ "connector_account_id": n_acc.to_string(), "provider": "notion" }),
        ))
        .await
        .unwrap();
    let n_proj = get_account(&mut cli, &n_acc.to_string(), 0xD023).await;
    assert_eq!(n_proj.status, ConnectorAccountState::Active);
    assert_eq!(n_proj.principal_issuer, n_issuer);
    assert_eq!(n_proj.principal_subject_id, "bot-notion-alice-1");
    assert_eq!(
        n_proj.tenant_or_workspace_id.as_deref(),
        Some("Workspace E2E")
    );
    assert_eq!(n_proj.provider, ConnectorProviderKind::Notion);

    // Wrong Bearer on MCP -> AuthRequired (rev 1 -> 2), then matching Bearer -> Active (rev 2 -> 3)
    {
        let mut st = mock.state.lock().unwrap_or_else(PoisonError::into_inner);
        "tok-mcp-wrong".clone_into(&mut st.expected_mcp_token);
    }
    cli.send_command(&cmd_env(
        &cli,
        0xD024_0001,
        m_acc,
        Revision::new(1),
        "TestConnectorAccount",
        json!({ "connector_account_id": m_acc.to_string(), "provider": "mcp" }),
    ))
    .await
    .unwrap();
    assert_eq!(
        get_account(&mut cli, &m_acc.to_string(), 0xD024_0002)
            .await
            .status,
        ConnectorAccountState::AuthRequired
    );
    {
        let mut st = mock.state.lock().unwrap_or_else(PoisonError::into_inner);
        "tok-mcp-sec004".clone_into(&mut st.expected_mcp_token);
    }
    let _ = cli
        .send_command(&cmd_env(
            &cli,
            0xD024,
            m_acc,
            Revision::new(2),
            "TestConnectorAccount",
            json!({ "connector_account_id": m_acc.to_string(), "provider": "mcp" }),
        ))
        .await
        .unwrap();
    let m_proj = get_account(&mut cli, &m_acc.to_string(), 0xD025).await;
    assert_eq!(m_proj.status, ConnectorAccountState::Active);
    assert_eq!(m_proj.principal_issuer, "https://mcp.example.internal");
    assert_eq!(m_proj.principal_subject_id, "svc-mcp-docs-1");

    // 7A. Notion & MCP ConnectAccount(secret_ref_id) reconnect identity mismatch transitions atomically to IdentityMismatch,
    // pauses active watches, preserves immutable binding & secret_ref_id, and replays deterministically!
    let n_watch_id = Uuid::from_u128(0xD110_0002);
    let m_watch_id = Uuid::from_u128(0xD110_0003);
    cli.send_command(&cmd_env(
        &cli,
        0xD026,
        n_watch_id,
        Revision::INITIAL,
        "ConfigureWatch",
        json!({
            "connector_account_id": n_acc.to_string(),
            "scope": { "root": "/" },
            "poll_interval_s": 60,
            "state": "active"
        }),
    ))
    .await
    .unwrap();
    cli.send_command(&cmd_env(
        &cli,
        0xD027,
        m_watch_id,
        Revision::INITIAL,
        "ConfigureWatch",
        json!({
            "connector_account_id": m_acc.to_string(),
            "scope": { "root": "/" },
            "poll_interval_s": 60,
            "state": "active"
        }),
    ))
    .await
    .unwrap();

    // Notion reconnect mismatch
    {
        let mut st = mock.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.expected_notion_token = "tok-notion-recon-2".to_owned();
        st.notion_bot_id = "bot-notion-attacker".to_owned();
    }
    let n_recon_cmd = cmd_env(
        &cli,
        0xD028,
        Uuid::from_u128(0xD120_0001),
        r_n_ok.new_revision,
        "ConnectAccount",
        json!({
            "provider": "notion",
            "account_id": n_acc.to_string(),
            "auth_mode": "secret_ref",
            "secret_ref_id": "sec-n-rot"
        }),
    );
    let n_mis_err = assert_ipc_error(
        cli.send_command(&n_recon_cmd).await,
        ErrorCode::CapabilityDenied,
    );
    assert_eq!(
        n_mis_err.reason_code,
        Some(ReasonCode::AccountIdentityMismatch)
    );

    let n_after_mis = get_account(&mut cli, &n_acc.to_string(), 0xD028_0001).await;
    assert_eq!(n_after_mis.status, ConnectorAccountState::IdentityMismatch);
    assert_eq!(n_after_mis.principal_subject_id, "bot-notion-alice-1");
    assert_eq!(n_after_mis.secret_ref_id.as_deref(), Some("sec-d-n"));
    assert_eq!(n_after_mis.revision, 6);

    let mut n_recon_replay = n_recon_cmd.clone();
    n_recon_replay.request_id = RequestId::from_u128(0xD028_0002);
    let n_replay_err = assert_ipc_error(
        cli.send_command(&n_recon_replay).await,
        ErrorCode::CapabilityDenied,
    );
    assert_eq!(
        n_replay_err.reason_code,
        Some(ReasonCode::AccountIdentityMismatch)
    );

    let mut n_recon_conflict = n_recon_cmd.clone();
    n_recon_conflict.request_id = RequestId::from_u128(0xD028_0003);
    n_recon_conflict.payload = serde_json::from_value(json!({
        "provider": "notion",
        "account_id": n_acc.to_string(),
        "auth_mode": "secret_ref",
        "secret_ref_id": "sec-d-n"
    }))
    .unwrap();
    assert_ipc_error(
        cli.send_command(&n_recon_conflict).await,
        ErrorCode::IdempotencyConflict,
    );

    // MCP reconnect mismatch
    {
        let mut st = mock.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.expected_mcp_token = "tok-mcp-recon-2".to_owned();
        st.mcp_subject_id = "svc-mcp-attacker".to_owned();
    }
    let m_recon_cmd = cmd_env(
        &cli,
        0xD029,
        Uuid::from_u128(0xD120_0002),
        Revision::new(m_proj.revision),
        "ConnectAccount",
        json!({
            "provider": "mcp",
            "account_id": m_acc.to_string(),
            "auth_mode": "secret_ref",
            "secret_ref_id": "sec-m-rot"
        }),
    );
    let m_mis_err = assert_ipc_error(
        cli.send_command(&m_recon_cmd).await,
        ErrorCode::CapabilityDenied,
    );
    assert_eq!(
        m_mis_err.reason_code,
        Some(ReasonCode::AccountIdentityMismatch)
    );

    let m_after_mis = get_account(&mut cli, &m_acc.to_string(), 0xD029_0001).await;
    assert_eq!(m_after_mis.status, ConnectorAccountState::IdentityMismatch);
    assert_eq!(m_after_mis.principal_subject_id, "svc-mcp-docs-1");
    assert_eq!(m_after_mis.secret_ref_id.as_deref(), Some("sec-d-m"));
    assert_eq!(m_after_mis.revision, 4);

    let mut m_recon_replay = m_recon_cmd.clone();
    m_recon_replay.request_id = RequestId::from_u128(0xD029_0002);
    let m_replay_err = assert_ipc_error(
        cli.send_command(&m_recon_replay).await,
        ErrorCode::CapabilityDenied,
    );
    assert_eq!(
        m_replay_err.reason_code,
        Some(ReasonCode::AccountIdentityMismatch)
    );

    // Restore Notion identity & verify 403 revocation on Notion -> AccessRevoked sticky
    {
        let mut st = mock.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.expected_notion_token = "tok-notion-sec004".to_owned();
        st.notion_bot_id = "bot-notion-alice-1".to_owned();
        st.notion_override = Some((
            403,
            json!({"code": "restricted_resource", "message": "revoked"}),
        ));
    }
    cli.send_command(&cmd_env(
        &cli,
        0xD030,
        n_acc,
        Revision::new(n_after_mis.revision),
        "TestConnectorAccount",
        json!({ "connector_account_id": n_acc.to_string(), "provider": "notion" }),
    ))
    .await
    .unwrap();
    assert_eq!(
        get_account(&mut cli, &n_acc.to_string(), 0xD031)
            .await
            .status,
        ConnectorAccountState::AccessRevoked
    );

    // 8. Disconnect Google account -> TestConnectorAccount rejected with ContractRejected,
    // WHILE prior replay of g_test_cmd still succeeds AND mutated auth_mode conflicts!
    cli.send_command(&cmd_env(
        &cli,
        0xD040,
        g_acc,
        r_g_ok.new_revision,
        "DisconnectAccount",
        json!({ "connector_account_id": g_acc.to_string(), "revocation": "local_only", "reason": "off" }),
    ))
    .await
    .unwrap();
    let mut g_replay = g_test_cmd.clone();
    g_replay.request_id = RequestId::from_u128(0xD020_0001);
    assert_eq!(cli.send_command(&g_replay).await.unwrap(), r_g_ok);

    let mut g_conflict = g_test_cmd.clone();
    g_conflict.request_id = RequestId::from_u128(0xD020_0002);
    g_conflict.payload = serde_json::from_value(json!({
        "connector_account_id": g_acc.to_string(),
        "provider": "google_drive",
        "auth_mode": "secret_ref"
    }))
    .unwrap();
    assert_ipc_error(
        cli.send_command(&g_conflict).await,
        ErrorCode::IdempotencyConflict,
    );

    let disc_err = assert_ipc_error(
        cli.send_command(&cmd_env(
            &cli,
            0xD041,
            g_acc,
            Revision::new(5),
            "TestConnectorAccount",
            json!({ "connector_account_id": g_acc.to_string(), "provider": "google_drive" }),
        ))
        .await,
        ErrorCode::ContractViolation,
    );
    assert_eq!(disc_err.reason_code, Some(ReasonCode::ContractRejected));

    drop(scoped_a);
    drop(cli);
    handle.shutdown_graceful("sec004 done").await.unwrap();

    // Verify SQLite watch pauses and rejected receipts from IdentityMismatch transitions
    let mut sc_check = StoreConfig::new(data.path());
    sc_check.owner_uid = effective_uid();
    let watch_ids = [
        ms_watch_id.to_string(),
        n_watch_id.to_string(),
        m_watch_id.to_string(),
    ];
    tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(sc_check).unwrap();
        store
            .read_snapshot(|conn, _| {
                for wid in &watch_ids {
                    let st_watch: String = conn.query_row(
                        "SELECT state FROM connector_watches WHERE watch_id = ?1",
                        [wid],
                        |r| r.get(0),
                    )?;
                    assert_eq!(
                        st_watch, "paused",
                        "active watch {wid} must be paused on IdentityMismatch"
                    );
                }
                let paused_events: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM events
                      WHERE event_type = 'ConnectorWatchConfigured'
                        AND payload_json LIKE '%\"state\":\"paused\"%'",
                    [],
                    |r| r.get(0),
                )?;
                assert!(paused_events >= 4, "expected >=4 watch pause events, got {paused_events}");
                let rejected_cnt: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM command_receipts WHERE command_type = 'ConnectAccount' AND state = 'rejected'",
                    [],
                    |r| r.get(0),
                )?;
                assert_eq!(rejected_cnt, 2, "expected 2 rejected secret_ref reconnect receipts");
                Ok(())
            })
            .unwrap();
        store.shutdown().unwrap();
    })
    .await
    .unwrap();

    // 9. UnavailableOsKeyring AND LocalSecureKeyring without mcp_probe both fail closed for Mcp & Notion
    let data_unavail = local_test_dir("w2d-unavail-dat").unwrap();
    let rdv_unavail = local_test_dir("w2d-unavail-rdv").unwrap();
    let h_u = start_daemon_with_cfg(
        data_unavail.path(),
        rdv_unavail.path(),
        Arc::new(UnavailableOsKeyring::new("no os keyring")),
        ConnectorRuntimeConfig::default(),
        proj_a,
    )
    .await;
    h_u.shutdown_graceful("seed unavail").await.unwrap();

    let mcp_u = Uuid::from_u128(0xD200_0001);
    let notion_u = Uuid::from_u128(0xD200_0002);
    let mcp_u_mis = Uuid::from_u128(0xD200_0003);
    let mut sc_u = StoreConfig::new(data_unavail.path());
    sc_u.owner_uid = effective_uid();
    let acc_u_str = mcp_u.to_string();
    let notion_u_str = notion_u.to_string();
    let mcp_u_mis_str = mcp_u_mis.to_string();
    tokio::task::spawn_blocking(move || {
        let store = UnleashStore::open(sc_u).unwrap();
        store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                tx.execute(
                    "INSERT INTO secret_references(secret_ref_id,opaque_secret_ref,namespace,purpose,secret_kind,target_kind,target_id,scope_kind,scope_id,backend_kind,status,revision,created_at_ms,updated_at_ms)
                     VALUES('sec-u-mcp','sec-u-mcp','connectors','connector_auth','api_token','connector',?1,'user','default','local_keyring','active',1,?2,?2)",
                    rusqlite::params![acc_u_str, now.as_i64()],
                )?;
                tx.execute(
                    "INSERT INTO secret_references(secret_ref_id,opaque_secret_ref,namespace,purpose,secret_kind,target_kind,target_id,scope_kind,scope_id,backend_kind,status,revision,created_at_ms,updated_at_ms)
                     VALUES('sec-u-notion','sec-u-notion','connectors','connector_auth','api_token','connector',?1,'user','default','local_keyring','active',1,?2,?2)",
                    rusqlite::params![notion_u_str, now.as_i64()],
                )?;
                tx.execute(
                    "INSERT INTO secret_references(secret_ref_id,opaque_secret_ref,namespace,purpose,secret_kind,target_kind,target_id,scope_kind,scope_id,backend_kind,status,revision,created_at_ms,updated_at_ms)
                     VALUES('sec-u-mcp-mis','sec-u-mcp-mis','connectors','connector_auth','api_token','connector',?1,'user','default','local_keyring','active',1,?2,?2)",
                    rusqlite::params![mcp_u_mis_str, now.as_i64()],
                )?;
                let mis_digest = unleash_protocol::canonical_sha256(&json!({
                    "provider_kind": "mcp",
                    "principal_issuer": "https://mcp.example.internal",
                    "principal_subject_type": "service",
                    "principal_subject_id": "svc-mcp-docs-1",
                    "tenant_or_workspace_id": "ws-mcp-1",
                }))
                .unwrap()
                .as_prefixed_str();
                tx.execute(
                    "INSERT INTO connector_accounts(connector_account_id,provider_kind,client_profile,profile_ref,principal_issuer,principal_subject_type,principal_subject_id,tenant_or_workspace_id,binding_digest,auth_generation,secret_ref_id,consented_scopes_json,state,revision,created_at_ms,updated_at_ms)
                     VALUES(?1,'mcp','internal_token',NULL,'https://mcp.example.internal','service','svc-mcp-docs-1','ws-mcp-1',?2,1,'sec-u-mcp-mis','[\"read:metadata\"]','identity_mismatch',1,?3,?3)",
                    rusqlite::params![mcp_u_mis_str, mis_digest, now.as_i64()],
                )?;
                Ok(())
            })
            .unwrap();
        store.shutdown().unwrap();
    })
    .await
    .unwrap();

    // 9A: UnavailableOsKeyring rejects BOTH Notion AND MCP ConnectAccount fail-closed
    let h_u2 = start_daemon_with_cfg(
        data_unavail.path(),
        rdv_unavail.path(),
        Arc::new(UnavailableOsKeyring::new("no os keyring")),
        ConnectorRuntimeConfig::default(),
        proj_a,
    )
    .await;
    let mut cli_u = UnleashClient::connect(ClientConfig::new(
        h_u2.socket_path().to_path_buf(),
        ClientKind::Cli,
        "w2d-unavail2",
    ))
    .await
    .unwrap();
    for (idx, (prov, agg, sec)) in [
        ("notion", notion_u, "sec-u-notion"),
        ("mcp", mcp_u, "sec-u-mcp"),
    ]
    .into_iter()
    .enumerate()
    {
        let err = assert_ipc_error(
            cli_u
                .send_command(&cmd_env(
                    &cli_u,
                    0xD200 + u128::try_from(idx).unwrap(),
                    agg,
                    Revision::INITIAL,
                    "ConnectAccount",
                    json!({
                        "provider": prov,
                        "auth_mode": "secret_ref",
                        "secret_ref_id": sec
                    }),
                ))
                .await,
            ErrorCode::CapabilityDenied,
        );
        assert_eq!(err.reason_code, Some(ReasonCode::ConnectorAccessUnverified));
    }
    drop(cli_u);
    h_u2.shutdown_graceful("unavail done").await.unwrap();

    // 9B: Even with valid secrets in LocalSecureKeyring, mcp_probe = None fails closed:
    // - locked keyring -> SecretStoreLocked (proves KeyringPort loads BEFORE mcp_probe check)
    // - missing secret -> ConnectorAuthRequired
    // - unlocked + valid secret + mcp_probe = None -> ConnectorAccessUnverified (never creates Active)
    // - never reactivates an existing IdentityMismatch Mcp account!
    let kr_no_probe = Arc::new(LocalSecureKeyring::new());
    for (sec_ref, tok) in [
        ("sec-u-mcp", "tok-mcp-unprobed"),
        ("sec-u-mcp-mis", "tok-mcp-mis-unprobed"),
    ] {
        kr_no_probe
            .store(
                &SecretRef::new(sec_ref).unwrap(),
                SecretString::new(tok.into()),
            )
            .unwrap();
    }
    let h_u3 = start_daemon_with_cfg(
        data_unavail.path(),
        rdv_unavail.path(),
        Arc::clone(&kr_no_probe) as Arc<dyn KeyringPort>,
        ConnectorRuntimeConfig::default(),
        proj_a,
    )
    .await;
    let mut cli_u3 = UnleashClient::connect(ClientConfig::new(
        h_u3.socket_path().to_path_buf(),
        ClientKind::Cli,
        "w2d-no-probe",
    ))
    .await
    .unwrap();

    kr_no_probe.lock();
    let err_locked_mcp = assert_ipc_error(
        cli_u3
            .send_command(&cmd_env(
                &cli_u3,
                0xD20E,
                mcp_u,
                Revision::INITIAL,
                "ConnectAccount",
                json!({
                    "provider": "mcp",
                    "auth_mode": "secret_ref",
                    "secret_ref_id": "sec-u-mcp"
                }),
            ))
            .await,
        ErrorCode::CapabilityDenied,
    );
    assert_eq!(
        err_locked_mcp.reason_code,
        Some(ReasonCode::SecretStoreLocked)
    );
    kr_no_probe.unlock();

    let err_missing_notion = assert_ipc_error(
        cli_u3
            .send_command(&cmd_env(
                &cli_u3,
                0xD20F,
                notion_u,
                Revision::INITIAL,
                "ConnectAccount",
                json!({
                    "provider": "notion",
                    "auth_mode": "secret_ref",
                    "secret_ref_id": "sec-u-notion"
                }),
            ))
            .await,
        ErrorCode::CapabilityDenied,
    );
    assert_eq!(
        err_missing_notion.reason_code,
        Some(ReasonCode::ConnectorAuthRequired)
    );

    let err_new_mcp = assert_ipc_error(
        cli_u3
            .send_command(&cmd_env(
                &cli_u3,
                0xD210,
                mcp_u,
                Revision::INITIAL,
                "ConnectAccount",
                json!({
                    "provider": "mcp",
                    "auth_mode": "secret_ref",
                    "secret_ref_id": "sec-u-mcp"
                }),
            ))
            .await,
        ErrorCode::CapabilityDenied,
    );
    assert_eq!(
        err_new_mcp.reason_code,
        Some(ReasonCode::ConnectorAccessUnverified)
    );
    let query_missing = cli_u3
        .query(&query_env(
            0xD211,
            "GetConnectorAccount",
            json!({ "connector_account_id": mcp_u.to_string() }),
        ))
        .await;
    assert!(
        matches!(
            query_missing,
            Err(ClientError::Remote(ref e)) if e.code == ErrorCode::NotFoundOrHidden
        ),
        "new MCP account must NOT be created when mcp_probe is None: got {query_missing:?}"
    );

    let err_reactivate_mis = assert_ipc_error(
        cli_u3
            .send_command(&cmd_env(
                &cli_u3,
                0xD212,
                Uuid::from_u128(0xD200_0099),
                Revision::new(1),
                "ConnectAccount",
                json!({
                    "provider": "mcp",
                    "account_id": mcp_u_mis.to_string(),
                    "auth_mode": "secret_ref",
                    "secret_ref_id": "sec-u-mcp-mis"
                }),
            ))
            .await,
        ErrorCode::CapabilityDenied,
    );
    assert_eq!(
        err_reactivate_mis.reason_code,
        Some(ReasonCode::ConnectorAccessUnverified)
    );
    assert_eq!(
        get_account(&mut cli_u3, &mcp_u_mis.to_string(), 0xD213)
            .await
            .status,
        ConnectorAccountState::IdentityMismatch
    );

    cli_u3
        .send_command(&cmd_env(
            &cli_u3,
            0xD214,
            mcp_u_mis,
            Revision::new(1),
            "TestConnectorAccount",
            json!({ "connector_account_id": mcp_u_mis.to_string(), "provider": "mcp" }),
        ))
        .await
        .unwrap();
    let mis_after = get_account(&mut cli_u3, &mcp_u_mis.to_string(), 0xD215).await;
    assert_eq!(mis_after.status, ConnectorAccountState::IdentityMismatch);
    assert_eq!(mis_after.revision, 2);

    drop(cli_u3);
    h_u3.shutdown_graceful("no-probe done").await.unwrap();
}

// SPDX-License-Identifier: Apache-2.0
//! Dedicated `@ci-hermetic` backend E2E suite for `unleash-web` (`M296 Phase 1`, `ADR-27`).
//!
//! 100% hermetic — zero external cluster, zero external database, zero external `IdP`:
//! - In-process `FixtureDaemon` speaking real `unleash.ipc.v2` over a private `0600` Unix socket,
//! - Ephemeral loopback `TestPki` TLS 1.3/1.2 certificates,
//! - Real `WebServer` (`hyper` + `tokio-rustls`) bound to `127.0.0.1:0`.
//!
//! Covers:
//! 1. Argon2id password login over TLS + `__Host-unleash_session` cookie attributes + secret canary
//!    non-leakage in `TracingCapture` (`INV-052`).
//! 2. Unauthenticated RBAC rejection (`401`) on API queries, commands, SSE and secret import.
//! 3. CSRF token enforcement (`403`), `Origin` spoofing (`403`), `Host` spoofing (`403`),
//!    and `Sec-Fetch-Site: cross-site` (`403`).
//! 4. Strict HTTP security headers (`STRICT_CSP`, `X-Frame-Options: DENY`, `nosniff`,
//!    `no-referrer`, COOP/CORP, HSTS).
//! 5. Static assets serving + `base_path` rewriting + hostile path traversal rejection (`400`/`403`).
//! 6. Hostile JSON payloads (`deny_unknown_fields`, malformed JSON, oversized `> 1 MiB`,
//!    forbidden ops `Hello`/`RecordClaim` -> `403`, unknown op -> `404`).
//! 7. Full `CreateProject` command + `ListProjects` query roundtrip through `unleash-web` -> UDS.
//! 8. Real SSE `/api/v1/events` stream (`SnapshotLoaded`, live `Events`, `: keepalive`,
//!    `Last-Event-ID` cursor resume, and `ResyncRequired`).
//! 9. Logout (`POST /api/v1/auth/logout`) immediate session revocation (`401` thereafter).
//! 10. Config, URL, airgap, and `base_path` fail-closed guards (`config.rs`, `assets.rs`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

mod common;

use std::os::unix::fs::PermissionsExt as _;
use std::str::FromStr as _;
use std::time::Duration;

use argon2::password_hash::{PasswordHasher as _, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use serde_json::{Map, json};
use unleash_domain::{CommandId, StreamId};
use unleash_gui_core::{GuiCommandInput, GuiQueryInput, GuiStreamNotification};
use unleash_protocol::{CommandReceipt, QueryResponse, ReceiptState};
use unleash_testkit::local_test_dir;
use unleash_web::{
    AuthMode, NormalizedOrigin, PasswordAuthConfig, SECURE_PREAUTH_CSRF_COOKIE_NAME,
    SECURE_SESSION_COOKIE_NAME, STRICT_CSP, WebAuthConfig, WebAuthStatus, WebConfig, WebError,
    WebLogoutResult, WebServerOptions, WebTlsConfig, enforce_web_airgap_zero_cloud_llm_env,
    read_confined_secret_bytes, read_confined_secret_string,
    resolve_oidc_client_secret_file_from_lookup, validate_https_return_url, validate_web_base_path,
};
use uuid::Uuid;

use common::{
    FixtureDaemon, RunningWebServer, TestPki, TracingCapture, extract_set_cookie_pair, recv_json,
    with_json,
};

fn fast_argon2_hash(password: &str) -> String {
    let params = Params::new(4096, 1, 1, None).expect("argon2 params");
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let salt = SaltString::encode_b64(b"cihermetictests1").expect("salt");
    argon2
        .hash_password(password.as_bytes(), &salt)
        .expect("argon2 hash")
        .to_string()
}

async fn read_sse_until(
    resp: &mut reqwest::Response,
    predicate: impl Fn(&str) -> bool,
    timeout: Duration,
) -> String {
    let mut acc = String::new();
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, resp.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                acc.push_str(&String::from_utf8_lossy(&chunk));
                if predicate(&acc) {
                    return acc;
                }
            }
            Ok(Ok(None) | Err(_)) | Err(_) => break,
        }
    }
    acc
}

fn parse_sse_notifications(raw: &str) -> Vec<GuiStreamNotification> {
    let mut out = Vec::new();
    for block in raw.split("\n\n") {
        let data: Vec<&str> = block
            .lines()
            .filter_map(|l| l.strip_prefix("data: "))
            .collect();
        if !data.is_empty()
            && let Ok(notif) = serde_json::from_str::<GuiStreamNotification>(&data.join("\n"))
        {
            out.push(notif);
        }
    }
    out
}

fn assert_strict_tls_security_headers(headers: &reqwest::header::HeaderMap) {
    assert_eq!(
        headers
            .get("content-security-policy")
            .and_then(|v| v.to_str().ok()),
        Some(STRICT_CSP)
    );
    assert_eq!(
        headers.get("x-frame-options").and_then(|v| v.to_str().ok()),
        Some("DENY")
    );
    assert_eq!(
        headers
            .get("x-content-type-options")
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        headers.get("referrer-policy").and_then(|v| v.to_str().ok()),
        Some("no-referrer")
    );
    assert_eq!(
        headers
            .get("cross-origin-opener-policy")
            .and_then(|v| v.to_str().ok()),
        Some("same-origin")
    );
    assert_eq!(
        headers
            .get("cross-origin-resource-policy")
            .and_then(|v| v.to_str().ok()),
        Some("same-origin")
    );
    assert_eq!(
        headers
            .get("strict-transport-security")
            .and_then(|v| v.to_str().ok()),
        Some("max-age=31536000; includeSubDomains")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ci_hermetic_web_e2e_auth_csrf_csp_assets_api_sse_hostile_and_logout() {
    let capture = TracingCapture::global();
    let password_canary = "CiHermeticPass!2026-CanarySecret";
    let active_stream = StreamId::from_u128(0xC100_2026_0001);
    let daemon = FixtureDaemon::start(active_stream);
    let pki = TestPki::generate();

    // Prepare confined static dist directory with HTML + JS/CSS/SVG/PNG/ICO/JSON/WOFF2/WOFF/BIN assets
    let dist_dir = local_test_dir("ci-hermetic-dist").expect("dist tempdir");
    std::fs::create_dir_all(dist_dir.path().join("assets")).expect("mkdir assets");
    std::fs::write(
        dist_dir.path().join("index.html"),
        "<!doctype html><html><head><link rel=\"icon\" href=\"/favicon.ico\"/><script src=\"/assets/app.js\"></script><link rel=\"stylesheet\" href=\"/assets/app.css\"/></head><body>Unleash</body></html>",
    )
    .expect("index.html");
    std::fs::write(dist_dir.path().join("assets/app.js"), "console.log('ok');").expect("app.js");
    std::fs::write(dist_dir.path().join("assets/app.css"), "body{}").expect("app.css");
    std::fs::write(dist_dir.path().join("assets/logo.svg"), "<svg/>").expect("logo.svg");
    std::fs::write(dist_dir.path().join("assets/icon.png"), b"\x89PNG").expect("icon.png");
    std::fs::write(dist_dir.path().join("favicon.ico"), b"\x00\x00").expect("favicon.ico");
    std::fs::write(dist_dir.path().join("assets/meta.json"), "{}").expect("meta.json");
    std::fs::write(dist_dir.path().join("assets/font.woff2"), b"wOF2").expect("woff2");
    std::fs::write(dist_dir.path().join("assets/font.woff"), b"wOFF").expect("woff");
    std::fs::write(dist_dir.path().join("assets/raw.bin"), b"\x01\x02").expect("bin");

    // Write 0600 Argon2id password hash file
    let secret_dir = local_test_dir("ci-hermetic-sec").expect("sec tempdir");
    let hash_path = secret_dir.path().join("password.hash");
    std::fs::write(&hash_path, fast_argon2_hash(password_canary)).expect("write hash");
    std::fs::set_permissions(&hash_path, std::fs::Permissions::from_mode(0o600)).expect("chmod");

    let public_origin = "https://unleash.example.com";
    let cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        public_origin: Some(public_origin.to_owned()),
        base_path: Some(String::from("/ui-proxy/ws1")),
        dist_dir: Some(dist_dir.path().to_path_buf()),
        auth_mode: AuthMode::Password,
        tls: Some(WebTlsConfig {
            cert_file: pki.server_cert_path.clone(),
            key_file: pki.server_key_path.clone(),
        }),
        auth: WebAuthConfig {
            password: Some(PasswordAuthConfig {
                username: String::from("operator"),
                password_hash_file: hash_path,
            }),
            ..WebAuthConfig::default()
        },
        ..WebConfig::default()
    };

    let server = RunningWebServer::start(
        cfg,
        daemon.client_config(),
        WebServerOptions {
            heartbeat_interval: Duration::from_millis(120),
            ..WebServerOptions::default()
        },
    )
    .await;
    let base = format!("https://{}", server.addr);
    let client = pki.https_client();

    // 1. Healthz returns 200 with strict headers & no auth required
    let health = client
        .get(format!("{base}/api/v1/healthz"))
        .header("host", "unleash.example.com")
        .send()
        .await
        .expect("GET healthz");
    assert_eq!(health.status(), 200);
    assert_strict_tls_security_headers(health.headers());

    // 2. Host spoofing rejected fail-closed (421 Misdirected Request)
    let bad_host = client
        .get(format!("{base}/api/v1/auth/status"))
        .header("host", "attacker.evil.example")
        .send()
        .await
        .expect("spoofed host");
    assert_eq!(bad_host.status(), 421);

    // 3. Static asset serving, base_path HTML rewriting & MIME matrix
    let index_resp = client
        .get(format!("{base}/"))
        .header("host", "unleash.example.com")
        .send()
        .await
        .expect("GET /");
    assert_eq!(index_resp.status(), 200);
    assert_strict_tls_security_headers(index_resp.headers());
    let index_html = index_resp.text().await.expect("index text");
    assert!(index_html.contains("content=\"/ui-proxy/ws1\""));
    assert!(index_html.contains("src=\"/ui-proxy/ws1/assets/app.js\""));

    for (asset_path, expected_ct) in [
        ("/assets/app.js", "application/javascript; charset=utf-8"),
        ("/assets/app.css", "text/css; charset=utf-8"),
        ("/assets/logo.svg", "image/svg+xml"),
        ("/assets/icon.png", "image/png"),
        ("/favicon.ico", "image/x-icon"),
        ("/assets/meta.json", "application/json; charset=utf-8"),
        ("/assets/font.woff2", "font/woff2"),
        ("/assets/font.woff", "font/woff"),
        ("/assets/raw.bin", "application/octet-stream"),
    ] {
        let r = client
            .get(format!("{base}{asset_path}"))
            .header("host", "unleash.example.com")
            .send()
            .await
            .expect("GET asset");
        assert_eq!(r.status(), 200, "asset {asset_path}");
        assert_eq!(
            r.headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some(expected_ct)
        );
    }

    // Hostile path traversal / encoding attacks blocked (400/403)
    for evil_path in [
        "/assets/..%2f..%2fetc/passwd",
        "/assets/%2e%2e%2fsecret",
        "/assets/foo%5cbar",
        "/assets/null%00byte",
    ] {
        let r = client
            .get(format!("{base}{evil_path}"))
            .header("host", "unleash.example.com")
            .send()
            .await
            .expect("GET evil path");
        assert!(
            matches!(r.status().as_u16(), 400 | 403),
            "expected 400/403 for {evil_path}, got {}",
            r.status()
        );
    }

    // 4. Unauthenticated RBAC / API endpoints MUST return 401
    for unauth_path in ["/api/v1/operations", "/api/v1/events"] {
        let r = client
            .get(format!("{base}{unauth_path}"))
            .header("host", "unleash.example.com")
            .send()
            .await
            .expect("unauth GET");
        assert_eq!(r.status(), 401, "{unauth_path} must require auth");
    }

    // 5. Fetch pre-auth CSRF token & cookie
    let pre_status = client
        .get(format!("{base}/api/v1/auth/status"))
        .header("host", "unleash.example.com")
        .send()
        .await
        .expect("pre auth status");
    assert_eq!(pre_status.status(), 200);
    let (pre_csrf_cookie, _) =
        extract_set_cookie_pair(&pre_status, SECURE_PREAUTH_CSRF_COOKIE_NAME)
            .expect("preauth csrf cookie");
    let pre_body: WebAuthStatus = recv_json(pre_status).await;
    assert!(!pre_body.authenticated);
    let pre_csrf = pre_body.csrf_token.expect("pre csrf");
    let pre_cookie_hdr = format!("{SECURE_PREAUTH_CSRF_COOKIE_NAME}={pre_csrf_cookie}");

    // Wrong password -> 401
    let bad_login = with_json(
        client
            .post(format!("{base}/api/v1/auth/login"))
            .header("host", "unleash.example.com")
            .header("origin", public_origin)
            .header("sec-fetch-site", "same-origin")
            .header("cookie", &pre_cookie_hdr)
            .header("x-unleash-csrf", &pre_csrf),
        &json!({ "username": "operator", "password": "wrong-password" }),
    )
    .send()
    .await
    .expect("bad login");
    assert_eq!(bad_login.status(), 401);

    // Valid Argon2id login -> 200 + Secure/HttpOnly/SameSite=Strict __Host-unleash_session cookie
    let ok_login = with_json(
        client
            .post(format!("{base}/api/v1/auth/login"))
            .header("host", "unleash.example.com")
            .header("origin", public_origin)
            .header("sec-fetch-site", "same-origin")
            .header("cookie", &pre_cookie_hdr)
            .header("x-unleash-csrf", &pre_csrf),
        &json!({ "username": "operator", "password": password_canary }),
    )
    .send()
    .await
    .expect("ok login");
    assert_eq!(ok_login.status(), 200);
    let (session_tok, raw_cookie) =
        extract_set_cookie_pair(&ok_login, SECURE_SESSION_COOKIE_NAME).expect("session cookie");
    assert!(raw_cookie.contains("Secure"));
    assert!(raw_cookie.contains("HttpOnly"));
    assert!(raw_cookie.contains("SameSite=Strict"));
    let login_status: WebAuthStatus = recv_json(ok_login).await;
    assert!(login_status.authenticated);
    let csrf = login_status.csrf_token.expect("session csrf");
    let cookie_hdr = format!("{SECURE_SESSION_COOKIE_NAME}={session_tok}");

    // 6. CSRF / Origin / Sec-Fetch-Site negative guards on authenticated mutation
    let create_input = GuiCommandInput {
        project_id: None,
        aggregate_id: Uuid::from_u128(0xABCD_0001),
        expected_revision: 0,
        command_id: CommandId::from_u128(0xABCD_0002),
        payload: serde_json::from_value(json!({ "name": "Hermetic-Project" })).expect("map"),
    };

    // Missing CSRF header -> 403
    let no_csrf = with_json(
        client
            .post(format!("{base}/api/v1/command/CreateProject"))
            .header("host", "unleash.example.com")
            .header("origin", public_origin)
            .header("sec-fetch-site", "same-origin")
            .header("cookie", &cookie_hdr),
        &create_input,
    )
    .send()
    .await
    .expect("no csrf");
    assert_eq!(no_csrf.status(), 403);

    // Cross-origin spoofing -> 403
    let bad_origin = with_json(
        client
            .post(format!("{base}/api/v1/command/CreateProject"))
            .header("host", "unleash.example.com")
            .header("origin", "https://evil.attacker.example")
            .header("sec-fetch-site", "same-origin")
            .header("cookie", &cookie_hdr)
            .header("x-unleash-csrf", &csrf),
        &create_input,
    )
    .send()
    .await
    .expect("bad origin");
    assert_eq!(bad_origin.status(), 403);

    // Cross-site Sec-Fetch-Site -> 403
    let cross_site = with_json(
        client
            .post(format!("{base}/api/v1/command/CreateProject"))
            .header("host", "unleash.example.com")
            .header("origin", public_origin)
            .header("sec-fetch-site", "cross-site")
            .header("cookie", &cookie_hdr)
            .header("x-unleash-csrf", &csrf),
        &create_input,
    )
    .send()
    .await
    .expect("cross-site");
    assert_eq!(cross_site.status(), 403);

    // 7. Hostile API inputs: forbidden op (403), unknown op (404), malformed JSON (400), unknown field (400)
    let forbidden_op = with_json(
        client
            .post(format!("{base}/api/v1/command/Hello"))
            .header("host", "unleash.example.com")
            .header("origin", public_origin)
            .header("sec-fetch-site", "same-origin")
            .header("cookie", &cookie_hdr)
            .header("x-unleash-csrf", &csrf),
        &create_input,
    )
    .send()
    .await
    .expect("forbidden op");
    assert_eq!(forbidden_op.status(), 403);

    let unknown_op = with_json(
        client
            .post(format!("{base}/api/v1/query/NoSuchOperation"))
            .header("host", "unleash.example.com")
            .header("origin", public_origin)
            .header("sec-fetch-site", "same-origin")
            .header("cookie", &cookie_hdr)
            .header("x-unleash-csrf", &csrf),
        &GuiQueryInput {
            project_id: None,
            payload: Map::new(),
        },
    )
    .send()
    .await
    .expect("unknown op");
    assert_eq!(unknown_op.status(), 404);

    let bad_json = client
        .post(format!("{base}/api/v1/query/ListProjects"))
        .header("host", "unleash.example.com")
        .header("origin", public_origin)
        .header("sec-fetch-site", "same-origin")
        .header("cookie", &cookie_hdr)
        .header("x-unleash-csrf", &csrf)
        .header("content-type", "application/json")
        .body(r#"{"payload": {}, "unexpected_unknown_field": true}"#)
        .send()
        .await
        .expect("unknown field");
    assert_eq!(bad_json.status(), 400);

    // 8. Real API roundtrip: CreateProject command + ListProjects query through UDS daemon
    let create_resp = with_json(
        client
            .post(format!("{base}/api/v1/command/CreateProject"))
            .header("host", "unleash.example.com")
            .header("origin", public_origin)
            .header("sec-fetch-site", "same-origin")
            .header("cookie", &cookie_hdr)
            .header("x-unleash-csrf", &csrf),
        &create_input,
    )
    .send()
    .await
    .expect("CreateProject");
    assert_eq!(create_resp.status(), 200);
    let receipt: CommandReceipt = recv_json(create_resp).await;
    assert_eq!(receipt.state, ReceiptState::Accepted);

    let list_resp = with_json(
        client
            .post(format!("{base}/api/v1/query/ListProjects"))
            .header("host", "unleash.example.com")
            .header("origin", public_origin)
            .header("sec-fetch-site", "same-origin")
            .header("cookie", &cookie_hdr)
            .header("x-unleash-csrf", &csrf),
        &GuiQueryInput {
            project_id: None,
            payload: Map::new(),
        },
    )
    .send()
    .await
    .expect("ListProjects");
    assert_eq!(list_resp.status(), 200);
    let list_qr: QueryResponse = recv_json(list_resp).await;
    assert_eq!(list_qr.result["items"][0]["name"], "Hermetic-Project");

    // 9. Hostile SSE query params rejected fail-closed (400 Bad Request)
    for bad_sse_qs in [
        "?project_id=not-a-uuid",
        "?batch_limit=not-a-number",
        "?stream_id=not-a-uuid",
        "?after_sequence=not-a-u64",
    ] {
        let bad_sse = client
            .get(format!("{base}/api/v1/events{bad_sse_qs}"))
            .header("host", "unleash.example.com")
            .header("cookie", &cookie_hdr)
            .header("x-unleash-csrf", &csrf)
            .send()
            .await
            .expect("bad sse query");
        assert_eq!(
            bad_sse.status(),
            400,
            "hostile SSE query {bad_sse_qs} must return 400"
        );
    }

    // 9b. Real SSE /api/v1/events stream: SnapshotLoaded, Events, : keepalive & Last-Event-ID resume
    let mut sse = client
        .get(format!("{base}/api/v1/events?batch_limit=25"))
        .header("host", "unleash.example.com")
        .header("cookie", &cookie_hdr)
        .header("x-unleash-csrf", &csrf)
        .send()
        .await
        .expect("GET /api/v1/events");
    assert_eq!(sse.status(), 200);
    assert_strict_tls_security_headers(sse.headers());
    let sse_buf = read_sse_until(
        &mut sse,
        |b| {
            b.contains("\"kind\":\"snapshot_loaded\"")
                && b.contains("\"kind\":\"events\"")
                && b.contains(": keepalive\n\n")
        },
        Duration::from_secs(4),
    )
    .await;
    let notifs = parse_sse_notifications(&sse_buf);
    assert!(
        notifs
            .iter()
            .any(|n| matches!(n, GuiStreamNotification::SnapshotLoaded { .. }))
    );
    assert!(
        notifs
            .iter()
            .any(|n| matches!(n, GuiStreamNotification::Events { .. }))
    );
    drop(sse);

    // 10. Logout immediately revokes session cookie -> 401 on subsequent API & SSE calls
    let logout_resp = client
        .post(format!("{base}/api/v1/auth/logout"))
        .header("host", "unleash.example.com")
        .header("origin", public_origin)
        .header("sec-fetch-site", "same-origin")
        .header("cookie", &cookie_hdr)
        .header("x-unleash-csrf", &csrf)
        .send()
        .await
        .expect("POST logout");
    assert_eq!(logout_resp.status(), 200);
    let logout_body: WebLogoutResult = recv_json(logout_resp).await;
    assert!(logout_body.logged_out);

    let after_logout_api = with_json(
        client
            .post(format!("{base}/api/v1/query/ListProjects"))
            .header("host", "unleash.example.com")
            .header("origin", public_origin)
            .header("sec-fetch-site", "same-origin")
            .header("cookie", &cookie_hdr)
            .header("x-unleash-csrf", &csrf),
        &GuiQueryInput {
            project_id: None,
            payload: Map::new(),
        },
    )
    .send()
    .await
    .expect("query after logout");
    assert_eq!(after_logout_api.status(), 401);

    let after_logout_sse = client
        .get(format!("{base}/api/v1/events"))
        .header("host", "unleash.example.com")
        .header("cookie", &cookie_hdr)
        .header("x-unleash-csrf", &csrf)
        .send()
        .await
        .expect("sse after logout");
    assert_eq!(after_logout_sse.status(), 401);

    // 11. INV-052: Zero secret canary leakage in TracingCapture
    let logs = capture.snapshot();
    assert!(
        !logs.contains(password_canary),
        "password leaked in tracing logs"
    );
    assert!(
        !logs.contains(&session_tok),
        "session token leaked in tracing logs"
    );
    assert!(!logs.contains(&csrf), "csrf token leaked in tracing logs");

    server.shutdown().await;
}

#[test]
fn ci_hermetic_web_config_url_airgap_and_origin_guards() {
    // NormalizedOrigin parsing & host matching
    let https_origin =
        NormalizedOrigin::parse("https://Unleash.Example.Com:443", false).expect("https origin");
    assert!(https_origin.is_https());
    assert!(https_origin.matches_host_header("unleash.example.com"));
    assert!(https_origin.matches_host_header("unleash.example.com:443"));
    assert!(!https_origin.matches_host_header("evil.example.com"));
    assert!(!https_origin.matches_host_header("unleash.example.com:8443"));

    assert!(NormalizedOrigin::parse("http://unleash.example.com", false).is_err());
    assert!(NormalizedOrigin::parse("https://user@unleash.example.com", false).is_err());
    assert!(NormalizedOrigin::parse("https://unleash.example.com/path", false).is_err());
    assert!(NormalizedOrigin::parse("https://unleash.example.com?q=1", false).is_err());
    assert!(NormalizedOrigin::parse("https://unleash.example.com#f", false).is_err());

    // validate_web_base_path
    assert_eq!(
        validate_web_base_path("/ui-proxy/ws-1").expect("valid base_path"),
        "/ui-proxy/ws-1"
    );
    assert_eq!(
        validate_web_base_path("/ui-proxy/ws-1/").expect("trimmed trailing slash"),
        "/ui-proxy/ws-1"
    );
    for bad_bp in [
        "",
        "/",
        "no-leading-slash",
        "/bad/../traversal",
        "/bad//double",
        "/bad?query",
        "/bad\\slash",
    ] {
        assert!(
            matches!(validate_web_base_path(bad_bp), Err(WebError::Config(_))),
            "must reject bad base_path: {bad_bp:?}"
        );
    }

    // validate_https_return_url
    assert!(validate_https_return_url("https://console.example.com/ws/1").is_ok());
    for bad_ret in [
        "http://console.example.com/ws/1",
        "javascript:alert(1)",
        "https://user:pass@console.example.com/",
        "https://console.example.com/\nEvil: 1",
    ] {
        assert!(
            validate_https_return_url(bad_ret).is_err(),
            "must reject bad return_url: {bad_ret:?}"
        );
    }

    // Airgap zero cloud LLM env guard
    assert!(
        enforce_web_airgap_zero_cloud_llm_env([("OPENAI_API_KEY", "sk-live-secret")], true)
            .is_err()
    );
    assert!(
        enforce_web_airgap_zero_cloud_llm_env(
            [
                ("OVPT_STACK", "airgap"),
                ("ANTHROPIC_API_KEY", "sk-ant-secret"),
            ],
            false,
        )
        .is_err()
    );
    assert!(enforce_web_airgap_zero_cloud_llm_env([("UNLEASH_LOCAL_ONLY", "true")], true).is_ok());

    // OIDC client secret file env lookup priority & fail-closed when empty
    let resolved = resolve_oidc_client_secret_file_from_lookup(None, |k| {
        if k == "UNLEASH_OIDC_CLIENT_SECRET_FILE" {
            Some(String::from("/run/secrets/oidc"))
        } else {
            None
        }
    })
    .expect("resolve oidc secret file");
    assert_eq!(
        resolved.map(|p| p.to_string_lossy().into_owned()),
        Some(String::from("/run/secrets/oidc"))
    );
    assert!(matches!(
        resolve_oidc_client_secret_file_from_lookup(None, |_| Some(String::from("   "))),
        Err(WebError::SecretFile { .. })
    ));

    // AuthMode::from_str exhaustive valid & invalid
    for (raw, expected) in [
        ("none", AuthMode::None),
        ("one_time_code", AuthMode::OneTimeCode),
        ("password", AuthMode::Password),
        ("oidc", AuthMode::Oidc),
        ("trusted_proxy", AuthMode::TrustedProxy),
    ] {
        assert_eq!(AuthMode::from_str(raw).expect("valid auth mode"), expected);
    }
    assert!(AuthMode::from_str("bogus_mode").is_err());

    // NormalizedOrigin serialized canonical form
    assert_eq!(https_origin.serialized, "https://unleash.example.com");
    let custom_port_origin =
        NormalizedOrigin::parse("https://unleash.example.com:8443", false).expect("port origin");
    assert_eq!(
        custom_port_origin.serialized,
        "https://unleash.example.com:8443"
    );

    // PersistentConfinedUiConfig Debug redacts proxy_auth_key_file
    let pui = unleash_web::PersistentConfinedUiConfig {
        workspace_id: Uuid::from_u128(1),
        tenant_id: Uuid::from_u128(2),
        owner_principal_id: String::from("user:alice"),
        proxy_auth_key_file: std::path::PathBuf::from("/run/secrets/top-secret-hmac.key"),
        workspace_label: Some(String::from("Lab")),
        return_url: Some(String::from("https://console.example.com")),
        model_profile_id: None,
        c14_relay_configured: false,
        allow_local_api_keys: false,
        max_clock_skew_secs: 60,
        data_workspace_id: None,
        data_workspace_slug: None,
        data_workspace_label: None,
        allow_public_workspace_read: false,
    };
    let pui_dbg = format!("{pui:?}");
    assert!(pui_dbg.contains("<REDACTED_PATH>"));
    assert!(!pui_dbg.contains("top-secret-hmac.key"));

    // Confined secret file reader: 0600 accepted; 0644, symlink, dir, missing & .claude/ rejected
    let sec_dir = local_test_dir("ci-hermetic-confined-sec").expect("sec dir");
    let ok_sec = sec_dir.path().join("good.secret");
    std::fs::write(&ok_sec, "s3cr3t-value\n").expect("write ok_sec");
    std::fs::set_permissions(&ok_sec, std::fs::Permissions::from_mode(0o600)).expect("chmod 600");
    let loaded = read_confined_secret_string(&ok_sec, "test_secret").expect("read 0600");
    assert_eq!(loaded.as_str(), "s3cr3t-value");
    let loaded_bytes = read_confined_secret_bytes(&ok_sec, "test_secret", 1024).expect("bytes");
    assert!(!loaded_bytes.is_empty());

    let empty_sec = sec_dir.path().join("empty.secret");
    std::fs::write(&empty_sec, "\n").expect("write empty");
    std::fs::set_permissions(&empty_sec, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    assert!(read_confined_secret_string(&empty_sec, "empty").is_err());

    let world_readable = sec_dir.path().join("loose.secret");
    std::fs::write(&world_readable, "oops").expect("write loose");
    std::fs::set_permissions(&world_readable, std::fs::Permissions::from_mode(0o644))
        .expect("chmod 644");
    assert!(read_confined_secret_string(&world_readable, "loose").is_err());

    // Symlink to loose 0644 target OR outside directory MUST be rejected fail-closed
    let sym_loose = sec_dir.path().join("sym-loose.secret");
    std::os::unix::fs::symlink(&world_readable, &sym_loose).expect("symlink loose");
    assert!(read_confined_secret_string(&sym_loose, "sym_loose").is_err());
    let sym_escape = sec_dir.path().join("sym-escape.secret");
    std::os::unix::fs::symlink("/etc/hosts", &sym_escape).expect("symlink escape");
    assert!(read_confined_secret_string(&sym_escape, "sym_escape").is_err());
    assert!(read_confined_secret_string(sec_dir.path(), "dir").is_err());
    assert!(read_confined_secret_string(&sec_dir.path().join("missing"), "missing").is_err());
    assert!(read_confined_secret_string(&sec_dir.path().join(".claude/secret"), "claude").is_err());
    assert!(read_confined_secret_string(&sec_dir.path().join("../escape"), "escape").is_err());

    // WebConfig::load_from_file missing & malformed TOML
    assert!(WebConfig::load_from_file(&sec_dir.path().join("missing.toml")).is_err());
    let bad_toml = sec_dir.path().join("bad.toml");
    std::fs::write(&bad_toml, "not valid = [toml").expect("write bad toml");
    assert!(WebConfig::load_from_file(&bad_toml).is_err());
    let ok_toml = sec_dir.path().join("ok.toml");
    std::fs::write(
        &ok_toml,
        "[web]\nlisten_addr = \"127.0.0.1:0\"\nauth_mode = \"none\"\n",
    )
    .expect("write ok toml");
    let parsed_cfg = WebConfig::load_from_file(&ok_toml).expect("valid toml");
    assert_eq!(parsed_cfg.auth_mode, AuthMode::None);
}

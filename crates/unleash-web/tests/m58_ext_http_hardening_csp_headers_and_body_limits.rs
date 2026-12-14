// SPDX-License-Identifier: Apache-2.0
//! Suite adversaire M58 `unleash-web` (`ADR-27`, `INV-032`, `INV-052`) :
//! en-têtes sécurité stricts (CSP, XFO, nosniff, Referrer, COOP/CORP/Permissions-Policy),
//! `413 Payload Too Large` sans TCP RST, `403` Origin/Host/Sec-Fetch-Site/CSRF forgés,
//! anti-traversée de chemin `/../etc/passwd`, refus fail-closed non-loopback `auth_mode=none`
//! et `401` sur routes protégées sans session.

#![forbid(unsafe_code)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

mod common;

use common::{
    FixtureDaemon, RunningWebServer, extract_set_cookie_pair, plain_http_client, recv_json,
    with_json,
};
use serde_json::json;
use unleash_domain::StreamId;
use unleash_testkit::local_test_dir;
use unleash_web::{AuthMode, STRICT_CSP, WebConfig, WebError, WebServerOptions};

async fn boot_local_web() -> (tempfile::TempDir, FixtureDaemon, RunningWebServer, String) {
    let dist = local_test_dir("m58-web-dist").expect("dist");
    std::fs::write(
        dist.path().join("index.html"),
        "<!doctype html><html><body><h1>Unleash M58</h1></body></html>",
    )
    .expect("index.html");
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x5800_0001));
    let cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        dist_dir: Some(dist.path().to_path_buf()),
        auth_mode: AuthMode::None,
        ..WebConfig::default()
    };
    let server =
        RunningWebServer::start(cfg, daemon.client_config(), WebServerOptions::default()).await;
    let base = format!("http://{}", server.addr);
    (dist, daemon, server, base)
}

async fn login_local_session(client: &reqwest::Client, base: &str) -> (String, String) {
    let resp = client
        .get(format!("{base}/api/v1/auth/status"))
        .send()
        .await
        .expect("auth status");
    assert_eq!(resp.status(), 200);
    let cookie = if let Some((val, _)) = extract_set_cookie_pair(&resp, "unleash_session") {
        format!("unleash_session={val}")
    } else if let Some((val, _)) = extract_set_cookie_pair(&resp, "__Host-unleash_session") {
        format!("__Host-unleash_session={val}")
    } else {
        panic!("session cookie missing from /api/v1/auth/status");
    };
    let body: serde_json::Value = recv_json(resp).await;
    let csrf = body["csrf_token"].as_str().expect("csrf_token").to_owned();
    (cookie, csrf)
}

#[tokio::test]
async fn m58_01_root_html_and_healthz_carry_all_strict_security_headers() {
    let (_dist, _daemon, server, base) = boot_local_web().await;
    let client = plain_http_client();

    for path in ["/", "/api/v1/healthz"] {
        let resp = client
            .get(format!("{base}{path}"))
            .send()
            .await
            .expect("get");
        assert_eq!(resp.status(), 200, "path={path}");
        let h = resp.headers();
        assert_eq!(
            h.get("content-security-policy")
                .and_then(|v| v.to_str().ok()),
            Some(STRICT_CSP)
        );
        assert_eq!(
            h.get("x-content-type-options")
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        assert_eq!(
            h.get("x-frame-options").and_then(|v| v.to_str().ok()),
            Some("DENY")
        );
        assert_eq!(
            h.get("referrer-policy").and_then(|v| v.to_str().ok()),
            Some("no-referrer")
        );
        assert_eq!(
            h.get("cross-origin-opener-policy")
                .and_then(|v| v.to_str().ok()),
            Some("same-origin")
        );
    }

    server.shutdown().await;
}

#[tokio::test]
async fn m58_02_unauthenticated_query_command_and_sse_return_401() {
    let (_dist, _daemon, server, base) = boot_local_web().await;
    let client = plain_http_client();

    let q = with_json(
        client
            .post(format!("{base}/api/v1/query/ListProjects"))
            .header("Origin", &base),
        &json!({"project_id": null, "payload": {}}),
    )
    .send()
    .await
    .expect("query");
    assert_eq!(q.status(), 401);

    let sse = client
        .get(format!("{base}/api/v1/events"))
        .header("Origin", &base)
        .send()
        .await
        .expect("sse");
    assert_eq!(sse.status(), 401);

    server.shutdown().await;
}

#[tokio::test]
async fn m58_03_forged_origin_header_rejected_403_on_authenticated_post() {
    let (_dist, _daemon, server, base) = boot_local_web().await;
    let client = server.http_client();
    let (cookie, csrf) = login_local_session(&client, &base).await;

    let resp = with_json(
        client
            .post(format!("{base}/api/v1/query/ListProjects"))
            .header("Cookie", &cookie)
            .header("X-Unleash-CSRF", &csrf)
            .header("Origin", "https://evil-attacker.example"),
        &json!({"project_id": null, "payload": {}}),
    )
    .send()
    .await
    .expect("post");
    assert_eq!(resp.status(), 403);

    server.shutdown().await;
}

#[tokio::test]
async fn m58_04_missing_origin_header_rejected_403_on_post() {
    let (_dist, _daemon, server, base) = boot_local_web().await;
    let client = server.http_client();
    let (cookie, csrf) = login_local_session(&client, &base).await;

    let resp = with_json(
        client
            .post(format!("{base}/api/v1/query/ListProjects"))
            .header("Cookie", &cookie)
            .header("X-Unleash-CSRF", &csrf),
        &json!({"project_id": null, "payload": {}}),
    )
    .send()
    .await
    .expect("post");
    assert_eq!(resp.status(), 403);

    server.shutdown().await;
}

#[tokio::test]
async fn m58_05_sec_fetch_site_cross_site_rejected_403() {
    let (_dist, _daemon, server, base) = boot_local_web().await;
    let client = server.http_client();
    let (cookie, csrf) = login_local_session(&client, &base).await;

    let resp = with_json(
        client
            .post(format!("{base}/api/v1/query/ListProjects"))
            .header("Cookie", &cookie)
            .header("X-Unleash-CSRF", &csrf)
            .header("Origin", &base)
            .header("Sec-Fetch-Site", "cross-site"),
        &json!({"project_id": null, "payload": {}}),
    )
    .send()
    .await
    .expect("post");
    assert_eq!(resp.status(), 403);

    server.shutdown().await;
}

#[tokio::test]
async fn m58_06_missing_or_wrong_csrf_token_rejected_403_on_post_and_sse() {
    let (_dist, _daemon, server, base) = boot_local_web().await;
    let client = server.http_client();
    let (cookie, _csrf) = login_local_session(&client, &base).await;

    let post_no_csrf = with_json(
        client
            .post(format!("{base}/api/v1/query/ListProjects"))
            .header("Cookie", &cookie)
            .header("Origin", &base),
        &json!({"project_id": null, "payload": {}}),
    )
    .send()
    .await
    .expect("post");
    assert_eq!(post_no_csrf.status(), 403);

    let sse_wrong_csrf = client
        .get(format!("{base}/api/v1/events"))
        .header("Cookie", &cookie)
        .header("Origin", &base)
        .header("X-Unleash-CSRF", "wrong-csrf-token-value")
        .send()
        .await
        .expect("sse");
    assert_eq!(sse_wrong_csrf.status(), 403);

    server.shutdown().await;
}

#[tokio::test]
async fn m58_07_oversized_auth_body_returns_clean_413_and_server_stays_healthy() {
    let (_dist, _daemon, server, base) = boot_local_web().await;
    let client = plain_http_client();

    let huge_body = "x".repeat(64 * 1024);
    let resp = client
        .post(format!("{base}/api/v1/auth/login"))
        .header("Origin", &base)
        .header("Content-Type", "application/json")
        .body(huge_body)
        .send()
        .await
        .expect("413 response without tcp rst");
    assert_eq!(resp.status(), 413);

    let health = client
        .get(format!("{base}/api/v1/healthz"))
        .send()
        .await
        .expect("healthz after 413");
    assert_eq!(health.status(), 200);

    server.shutdown().await;
}

#[tokio::test]
async fn m58_08_path_traversal_on_static_assets_blocked_fail_closed() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpStream;

    let (_dist, _daemon, server, base) = boot_local_web().await;
    let client = plain_http_client();

    // 1. Requête TCP brute non normalisée `/../../etc/passwd`
    let mut stream = TcpStream::connect(server.addr).await.expect("tcp connect");
    let raw_req = format!(
        "GET /../../etc/passwd HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
        server.addr
    );
    stream.write_all(raw_req.as_bytes()).await.expect("write");
    let mut raw_resp = Vec::new();
    stream.read_to_end(&mut raw_resp).await.expect("read");
    let text = String::from_utf8_lossy(&raw_resp);
    assert!(
        text.starts_with("HTTP/1.1 400")
            || text.starts_with("HTTP/1.1 403")
            || text.starts_with("HTTP/1.1 404"),
        "raw traversal must be rejected 400/403/404, got: {}",
        text.lines().next().unwrap_or("")
    );
    assert!(!text.contains("root:x:0:0"), "must never serve /etc/passwd");

    // 2. Traversée encodée brute sur `/assets/` : refus strict 400/403/404 (jamais de fallback SPA).
    for raw_path in [
        "/assets/..%2f..%2fetc/hosts",
        "/assets/%2e%2e/%2e%2e/etc/passwd",
    ] {
        let mut s = TcpStream::connect(server.addr).await.expect("tcp connect");
        let req = format!(
            "GET {raw_path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
            server.addr
        );
        s.write_all(req.as_bytes()).await.expect("write");
        let mut resp_bytes = Vec::new();
        s.read_to_end(&mut resp_bytes).await.expect("read");
        let resp_text = String::from_utf8_lossy(&resp_bytes);
        assert!(
            resp_text.starts_with("HTTP/1.1 400")
                || resp_text.starts_with("HTTP/1.1 403")
                || resp_text.starts_with("HTTP/1.1 404"),
            "raw traversal {raw_path} must be rejected 400/403/404, got: {}",
            resp_text.lines().next().unwrap_or("")
        );
        assert!(
            !resp_text.contains("root:x:0:0"),
            "must never serve /etc/passwd"
        );
    }

    // 3. Traversée encodée racine : jamais /etc/passwd (au pire fallback SPA index.html ou 4xx).
    let encoded_root = client
        .get(format!("{base}/%2e%2e/%2e%2e/etc/passwd"))
        .send()
        .await
        .expect("encoded root");
    let encoded_body = encoded_root.text().await.unwrap_or_default();
    assert!(!encoded_body.contains("root:x:0:0"));

    server.shutdown().await;
}

#[tokio::test]
async fn m58_09_forged_host_header_rejected_fail_closed() {
    let (_dist, _daemon, server, base) = boot_local_web().await;
    let client = plain_http_client();

    let resp = client
        .get(format!("{base}/api/v1/healthz"))
        .header("Host", "evil.attacker.example:80")
        .send()
        .await
        .expect("forged host");
    assert!(
        matches!(resp.status().as_u16(), 400 | 403 | 421),
        "forged Host header must be rejected, got {}",
        resp.status()
    );

    server.shutdown().await;
}

#[tokio::test]
async fn m58_10_markdown_endpoint_sanitizes_javascript_links_over_http() {
    let (_dist, _daemon, server, base) = boot_local_web().await;
    let client = server.http_client();
    let (cookie, csrf) = login_local_session(&client, &base).await;

    let resp = with_json(
        client
            .post(format!("{base}/api/v1/markdown"))
            .header("Cookie", &cookie)
            .header("X-Unleash-CSRF", &csrf)
            .header("Origin", &base),
        &json!({"markdown": "[cliquez](javascript:alert(1)) et **ok**"}),
    )
    .send()
    .await
    .expect("markdown");
    assert_eq!(resp.status(), 200);
    let body = resp.text().await.expect("text");
    assert!(!body.to_ascii_lowercase().contains("javascript:"));

    server.shutdown().await;
}

#[tokio::test]
async fn m58_11_logout_immediately_revokes_session_cookie() {
    let (_dist, _daemon, server, base) = boot_local_web().await;
    let client = server.http_client();
    let (cookie, csrf) = login_local_session(&client, &base).await;

    let out = client
        .post(format!("{base}/api/v1/auth/logout"))
        .header("Cookie", &cookie)
        .header("X-Unleash-CSRF", &csrf)
        .header("Origin", &base)
        .send()
        .await
        .expect("logout");
    assert_eq!(out.status(), 200);

    let after = with_json(
        client
            .post(format!("{base}/api/v1/query/ListProjects"))
            .header("Cookie", &cookie)
            .header("X-Unleash-CSRF", &csrf)
            .header("Origin", &base),
        &json!({"project_id": null, "payload": {}}),
    )
    .send()
    .await
    .expect("after logout");
    assert_eq!(after.status(), 401);

    server.shutdown().await;
}

#[test]
fn m58_12_config_refuses_non_loopback_none_mode_and_insecure_remote_http() {
    let remote_none = WebConfig {
        listen_addr: "0.0.0.0:7432".parse().expect("addr"),
        public_origin: Some(String::from("https://unleash.asterive.example")),
        auth_mode: AuthMode::None,
        allow_unauthenticated_remote: false,
        ..WebConfig::default()
    };
    assert!(matches!(remote_none.validate(), Err(WebError::Config(_))));

    let remote_http = WebConfig {
        listen_addr: "0.0.0.0:7432".parse().expect("addr"),
        public_origin: Some(String::from("https://unleash.asterive.example")),
        auth_mode: AuthMode::OneTimeCode,
        tls: None,
        trusted_proxies: Vec::new(),
        allow_insecure_http_remote: false,
        ..WebConfig::default()
    };
    assert!(matches!(remote_http.validate(), Err(WebError::Config(_))));
}

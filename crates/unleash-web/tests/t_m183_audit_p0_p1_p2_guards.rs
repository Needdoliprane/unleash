// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration `RED -> GREEN` pour les remédiations d'audit M183 Étage 1 :
//! - `AUD-P5-UNLEASH-001` : blocage Airgap fail-closed sur `SetProviderProfile` (`external_cloud`).
//! - `AUD-P5-UNLEASH-002` : obligation `X-Unleash-Workspace` en session multi-workspaces & validation corps.
//! - `AUD-P5-UNLEASH-005` : révocation automatique des flux SSE `/api/v1/events` à expiration TTL session.
//! - `AUD-P5-UNLEASH-024` : `HEAD /` retourne `200` avec en-têtes sécurité + `GET /api/v1/secrets/import-write-only` -> `405`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

mod common;

use std::time::Duration;

use serde_json::{Value, json};
use unleash_domain::StreamId;
use unleash_testkit::local_test_dir;
use unleash_web::{AuthMode, OneTimeCodeConfig, WebAuthConfig, WebConfig, WebServerOptions};
use uuid::Uuid;

use common::{
    FixtureDaemon, RunningWebServer, extract_set_cookie_pair, plain_http_client, with_json,
};

#[tokio::test]
async fn aud_p5_unleash_024_head_root_200_and_secret_import_get_405() {
    let daemon = FixtureDaemon::start(StreamId::from_uuid(Uuid::new_v4()));
    let dist = local_test_dir("web-aud-024-dist").expect("dist");
    std::fs::write(
        dist.path().join("index.html"),
        b"<!doctype html><title>Unleash</title>",
    )
    .expect("index.html");

    let cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        dist_dir: Some(dist.path().to_path_buf()),
        auth_mode: AuthMode::None,
        ..WebConfig::default()
    };
    let server =
        RunningWebServer::start(cfg, daemon.client_config(), WebServerOptions::default()).await;
    let base = format!("http://{}", server.addr);
    let client = plain_http_client();

    // AUD-P5-UNLEASH-024 (1): HEAD / returns 200 with security headers and empty body.
    let head_resp = client
        .head(format!("{base}/"))
        .send()
        .await
        .expect("HEAD /");
    assert_eq!(head_resp.status(), 200, "HEAD / MUST return 200 OK");
    assert!(head_resp.headers().contains_key("content-security-policy"));
    assert_eq!(
        head_resp
            .headers()
            .get("x-frame-options")
            .and_then(|v| v.to_str().ok()),
        Some("DENY")
    );
    let body = head_resp.bytes().await.expect("head bytes");
    assert!(body.is_empty(), "HEAD / response body MUST be empty");

    // AUD-P5-UNLEASH-024 (2): GET /api/v1/secrets/import-write-only returns 405 Method Not Allowed (not 404).
    let get_sec = client
        .get(format!("{base}/api/v1/secrets/import-write-only"))
        .send()
        .await
        .expect("GET secret import");
    assert_eq!(
        get_sec.status(),
        405,
        "GET /api/v1/secrets/import-write-only MUST return 405 Method Not Allowed"
    );

    server.shutdown().await;
}

#[tokio::test]
async fn aud_p5_unleash_001_airgap_origin_blocks_external_cloud_provider_profile() {
    let daemon = FixtureDaemon::start(StreamId::from_uuid(Uuid::new_v4()));
    let dist = local_test_dir("web-aud-001-dist").expect("dist");
    std::fs::write(dist.path().join("index.html"), b"<html></html>").expect("index");

    let pki = common::TestPki::generate();
    let cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        public_origin: Some(String::from("https://unleash-airgap.dev.k8s.home.arpa")),
        dist_dir: Some(dist.path().to_path_buf()),
        auth_mode: AuthMode::OneTimeCode,
        tls: Some(unleash_web::WebTlsConfig {
            cert_file: pki.server_cert_path.clone(),
            key_file: pki.server_key_path.clone(),
        }),
        auth: WebAuthConfig {
            one_time_code: Some(OneTimeCodeConfig {
                code_ttl_secs: 60,
                single_use: true,
                output_file: None,
            }),
            ..WebAuthConfig::default()
        },
        ..WebConfig::default()
    };
    let server =
        RunningWebServer::start(cfg, daemon.client_config(), WebServerOptions::default()).await;
    let base = format!("https://{}", server.addr);
    let origin = "https://unleash-airgap.dev.k8s.home.arpa";
    let client = pki.https_client();

    // 1. Pre-auth status reports local_only_enforced = true
    let pre = client
        .get(format!("{base}/api/v1/auth/status"))
        .header("host", "unleash-airgap.dev.k8s.home.arpa")
        .send()
        .await
        .expect("pre status");
    assert_eq!(pre.status(), 200);
    let pre_cookie = extract_set_cookie_pair(&pre, "__Host-unleash_preauth_csrf")
        .map(|(v, _)| v)
        .expect("preauth csrf cookie");
    let pre_json: Value = serde_json::from_str(&pre.text().await.expect("text")).expect("json");
    assert_eq!(
        pre_json["capabilities"]["local_only_enforced"],
        Value::Bool(true)
    );
    let pre_csrf = pre_json["csrf_token"].as_str().expect("csrf").to_owned();

    // 2. Login via OTP
    let otp = server.initial_otp.clone().expect("otp code");
    let login = with_json(
        client
            .post(format!("{base}/api/v1/auth/login"))
            .header("host", "unleash-airgap.dev.k8s.home.arpa")
            .header("origin", origin)
            .header("sec-fetch-site", "same-origin")
            .header(
                "cookie",
                format!("__Host-unleash_preauth_csrf={pre_cookie}"),
            )
            .header("x-unleash-csrf", &pre_csrf),
        &json!({ "code": otp }),
    )
    .send()
    .await
    .expect("login");
    assert_eq!(login.status(), 200);
    let (sess_tok, _) = extract_set_cookie_pair(&login, unleash_web::SECURE_SESSION_COOKIE_NAME)
        .expect("session cookie");
    let login_json: Value = serde_json::from_str(&login.text().await.expect("text")).expect("json");
    let csrf = login_json["csrf_token"].as_str().expect("csrf").to_owned();

    // 3. External cloud SetProviderProfile MUST be blocked fail-closed (403) with 0 daemon command sent!
    let blocked = with_json(
        client
            .post(format!("{base}/api/v1/command/SetProviderProfile"))
            .header("host", "unleash-airgap.dev.k8s.home.arpa")
            .header("origin", origin)
            .header("sec-fetch-site", "same-origin")
            .header(
                "cookie",
                format!("{}={sess_tok}", unleash_web::SECURE_SESSION_COOKIE_NAME),
            )
            .header("x-unleash-csrf", &csrf),
        &json!({
            "command_id": Uuid::new_v4(),
            "aggregate_id": Uuid::new_v4(),
            "project_id": null,
            "expected_revision": 0,
            "payload": {
                "provider_kind": "openai",
                "placement_class": "external_cloud",
                "locality": "approved_remote",
                "endpoint": "https://api.openai.com/v1",
                "model": "gpt-6-luna"
            }
        }),
    )
    .send()
    .await
    .expect("blocked cloud profile");
    assert_eq!(
        blocked.status(),
        403,
        "AUD-P5-UNLEASH-001: external_cloud SetProviderProfile MUST be rejected with 403 in Airgap"
    );
    assert!(
        daemon.state.lock().unwrap().received_commands.is_empty(),
        "Zero SetProviderProfile command may reach unleashd when blocked by Airgap guard"
    );

    server.shutdown().await;
}

#[tokio::test]
async fn aud_p5_unleash_005_sse_stream_closes_on_ha_peer_revocation() {
    let daemon = FixtureDaemon::start(StreamId::from_uuid(Uuid::new_v4()));
    let dist = local_test_dir("web-aud-005-dist").expect("dist");
    std::fs::write(dist.path().join("index.html"), b"<html></html>").expect("index");
    let ha_dir = local_test_dir("web-aud-005-ha").expect("ha_dir");
    let signing_key_file = ha_dir.path().join("session.key");
    let shared_registry_file = ha_dir.path().join("sessions-shared.json");
    std::fs::write(
        &signing_key_file,
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
    )
    .expect("signing key");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&signing_key_file, std::fs::Permissions::from_mode(0o600))
            .expect("chmod 0600");
    }

    let pki = common::TestPki::generate();
    let origin = "https://unleash-ha.dev.k8s.home.arpa";
    let make_cfg = || WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        public_origin: Some(origin.to_owned()),
        dist_dir: Some(dist.path().to_path_buf()),
        auth_mode: AuthMode::OneTimeCode,
        tls: Some(unleash_web::WebTlsConfig {
            cert_file: pki.server_cert_path.clone(),
            key_file: pki.server_key_path.clone(),
        }),
        auth: WebAuthConfig {
            one_time_code: Some(OneTimeCodeConfig {
                code_ttl_secs: 60,
                single_use: true,
                output_file: None,
            }),
            ..WebAuthConfig::default()
        },
        session_ttl_secs: 60,
        session_idle_timeout_secs: 60,
        session_signing_key_file: Some(signing_key_file.clone()),
        session_revocation_file: Some(shared_registry_file.clone()),
        ..WebConfig::default()
    };
    let opts = WebServerOptions {
        heartbeat_interval: Duration::from_millis(250),
        ..WebServerOptions::default()
    };
    let pod_a = RunningWebServer::start(make_cfg(), daemon.client_config(), opts.clone()).await;
    let pod_b = RunningWebServer::start(make_cfg(), daemon.client_config(), opts).await;
    let base_a = format!("https://{}", pod_a.addr);
    let base_b = format!("https://{}", pod_b.addr);
    let client = pki.https_client();

    // 1. Authenticate on Pod A via OTP
    let pre = client
        .get(format!("{base_a}/api/v1/auth/status"))
        .header("host", "unleash-ha.dev.k8s.home.arpa")
        .send()
        .await
        .expect("pre status");
    assert_eq!(pre.status(), 200);
    let pre_cookie = extract_set_cookie_pair(&pre, "__Host-unleash_preauth_csrf")
        .map(|(v, _)| v)
        .expect("preauth csrf cookie");
    let pre_json: Value = serde_json::from_str(&pre.text().await.expect("text")).expect("json");
    let pre_csrf = pre_json["csrf_token"].as_str().expect("csrf").to_owned();
    let otp = pod_a.initial_otp.clone().expect("otp");

    let login = with_json(
        client
            .post(format!("{base_a}/api/v1/auth/login"))
            .header("host", "unleash-ha.dev.k8s.home.arpa")
            .header("origin", origin)
            .header("sec-fetch-site", "same-origin")
            .header(
                "cookie",
                format!("__Host-unleash_preauth_csrf={pre_cookie}"),
            )
            .header("x-unleash-csrf", &pre_csrf),
        &json!({ "code": otp }),
    )
    .send()
    .await
    .expect("login");
    assert_eq!(login.status(), 200);
    let (sess_tok, _) = extract_set_cookie_pair(&login, unleash_web::SECURE_SESSION_COOKIE_NAME)
        .expect("session cookie");
    let login_json: Value = serde_json::from_str(&login.text().await.expect("text")).expect("json");
    let csrf = login_json["csrf_token"].as_str().expect("csrf").to_owned();
    let sess_cookie = format!("{}={sess_tok}", unleash_web::SECURE_SESSION_COOKIE_NAME);

    // 2. Open live SSE stream on Pod A
    let mut sse = client
        .get(format!("{base_a}/api/v1/events"))
        .header("host", "unleash-ha.dev.k8s.home.arpa")
        .header("origin", origin)
        .header("sec-fetch-site", "same-origin")
        .header("cookie", &sess_cookie)
        .header("x-unleash-csrf", &csrf)
        .send()
        .await
        .expect("sse");
    assert_eq!(sse.status(), 200);

    // 3. Revoke the exact same signed session on peer Pod B (simulating HA inter-replica logout)
    let logout_b = client
        .post(format!("{base_b}/api/v1/auth/logout"))
        .header("host", "unleash-ha.dev.k8s.home.arpa")
        .header("origin", origin)
        .header("sec-fetch-site", "same-origin")
        .header("cookie", &sess_cookie)
        .header("x-unleash-csrf", &csrf)
        .send()
        .await
        .expect("logout on pod B");
    assert_eq!(logout_b.status(), 200);

    // 4. Pod A's 1s maintenance sweep MUST close the active SSE stream automatically (EOF <= 5s).
    let closed = tokio::time::timeout(Duration::from_secs(5), async {
        while let Ok(Some(_chunk)) = sse.chunk().await {}
    })
    .await;
    assert!(
        closed.is_ok(),
        "AUD-P5-UNLEASH-005: Pod A SSE stream MUST close automatically after peer Pod B revocation"
    );

    pod_a.shutdown().await;
    pod_b.shutdown().await;
}

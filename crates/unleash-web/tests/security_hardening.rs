// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration de durcissement sécurité négatif d'`unleash-web` (`ADR-27`, `REQ-SEC-001`,
//! `REQ-SEC-002`, `REQ-SEC-003`, `INV-046`, `INV-052`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines,
    clippy::similar_names
)]

mod common;

use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use argon2::password_hash::{PasswordHasher as _, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use ipnet::IpNet;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use unleash_domain::{CommandId, SecretRef, StreamId};
use unleash_platform::{KeyringPort as _, LocalSecureKeyring};
use unleash_testkit::local_test_dir;
use unleash_web::{
    AuthMode, LOCAL_SESSION_COOKIE_NAME, OidcAuthConfig, OneTimeCodeConfig, PasswordAuthConfig,
    SECURE_SESSION_COOKIE_NAME, STRICT_CSP, TrustedProxyConfig, WebAuthConfig, WebAuthStatus,
    WebConfig, WebError, WebLogoutResult, WebSecretImportOutcome, WebSecretImportState,
    WebServerOptions, WebTlsConfig, read_confined_secret_string,
};
use uuid::Uuid;

use common::{
    FixtureDaemon, RunningWebServer, TestPki, TracingCapture, extract_set_cookie_pair,
    plain_http_client, recv_json, with_json,
};

fn make_fast_argon2_hash(password: &str) -> String {
    let params = Params::new(4096, 1, 1, None).expect("argon2 params");
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let salt = SaltString::encode_b64(b"unleashwebtests1").expect("salt");
    argon2
        .hash_password(password.as_bytes(), &salt)
        .expect("argon2 hash")
        .to_string()
}

fn assert_standard_security_headers(headers: &reqwest::header::HeaderMap, expect_hsts: bool) {
    assert_eq!(
        headers
            .get("content-security-policy")
            .and_then(|v| v.to_str().ok()),
        Some(STRICT_CSP)
    );
    assert_eq!(
        headers
            .get("x-content-type-options")
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        headers.get("x-frame-options").and_then(|v| v.to_str().ok()),
        Some("DENY")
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
            .get("permissions-policy")
            .and_then(|v| v.to_str().ok()),
        Some("camera=(), geolocation=(), microphone=()")
    );
    assert_eq!(
        headers.get("vary").and_then(|v| v.to_str().ok()),
        Some("Sec-Fetch-Dest, Sec-Fetch-Mode, Sec-Fetch-Site")
    );
    if expect_hsts {
        assert_eq!(
            headers
                .get("strict-transport-security")
                .and_then(|v| v.to_str().ok()),
            Some("max-age=31536000; includeSubDomains")
        );
    } else {
        assert!(headers.get("strict-transport-security").is_none());
    }
}

// T-ADR27-SEC-001 / REQ-SEC-001 / INV-046 : refus fail-closed au démarrage et confinement secrets
#[test]
fn t_adr27_fail_closed_startup_rejections_and_secret_file_confinement() {
    let dir = local_test_dir("web-sec-config").expect("temp dir");
    let hash_str = make_fast_argon2_hash("pw-test-123");

    // 1. auth_mode=none hors loopback sans allow_unauthenticated_remote=true -> REFUS
    let cfg_remote_none = WebConfig {
        listen_addr: "0.0.0.0:7432".parse().expect("addr"),
        public_origin: Some(String::from("https://unleash.example.com")),
        auth_mode: AuthMode::None,
        allow_unauthenticated_remote: false,
        ..WebConfig::default()
    };
    assert!(matches!(
        cfg_remote_none.validate(),
        Err(WebError::Config(_))
    ));

    // 2. Exposition hors loopback sans public_origin -> REFUS
    let cfg_no_origin = WebConfig {
        listen_addr: "0.0.0.0:7432".parse().expect("addr"),
        public_origin: None,
        auth_mode: AuthMode::OneTimeCode,
        ..WebConfig::default()
    };
    assert!(matches!(cfg_no_origin.validate(), Err(WebError::Config(_))));

    // 3. Exposition hors loopback sans TLS ni trusted_proxies (sans opt-in HTTP) -> REFUS
    let cfg_no_https = WebConfig {
        listen_addr: "0.0.0.0:7432".parse().expect("addr"),
        public_origin: Some(String::from("https://unleash.example.com")),
        auth_mode: AuthMode::OneTimeCode,
        trusted_proxies: Vec::new(),
        tls: None,
        allow_insecure_http_remote: false,
        ..WebConfig::default()
    };
    assert!(matches!(cfg_no_https.validate(), Err(WebError::Config(_))));

    // 4. allow_web_secret_write_only=true sans HTTPS ou hors oidc/password -> REFUS
    let hash_path = dir.path().join("pw.hash");
    std::fs::write(&hash_path, &hash_str).expect("write hash");
    std::fs::set_permissions(&hash_path, std::fs::Permissions::from_mode(0o600)).expect("chmod");

    let cfg_wo_no_https = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        auth_mode: AuthMode::Password,
        allow_web_secret_write_only: true,
        tls: None,
        public_origin: None,
        auth: WebAuthConfig {
            password: Some(PasswordAuthConfig {
                username: String::from("admin"),
                password_hash_file: hash_path,
            }),
            ..WebAuthConfig::default()
        },
        ..WebConfig::default()
    };
    assert!(matches!(
        cfg_wo_no_https.validate(),
        Err(WebError::Config(_))
    ));

    let cfg_wo_otp = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        public_origin: Some(String::from("https://unleash.example.com")),
        auth_mode: AuthMode::OneTimeCode,
        allow_web_secret_write_only: true,
        ..WebConfig::default()
    };
    assert!(matches!(cfg_wo_otp.validate(), Err(WebError::Config(_))));

    // 5. Chemin sous .claude/ -> REFUS (INV-046)
    let cfg_claude_dist = WebConfig {
        dist_dir: Some(PathBuf::from(".claude/dist")),
        ..WebConfig::default()
    };
    assert!(matches!(
        cfg_claude_dist.validate(),
        Err(WebError::Platform(_))
    ));

    let cfg_claude_secret = WebConfig {
        auth_mode: AuthMode::Password,
        auth: WebAuthConfig {
            password: Some(PasswordAuthConfig {
                username: String::from("admin"),
                password_hash_file: dir.path().join(".claude/secret.hash"),
            }),
            ..WebAuthConfig::default()
        },
        ..WebConfig::default()
    };
    assert!(matches!(
        cfg_claude_secret.validate(),
        Err(WebError::Platform(_))
    ));

    // 6. Fichier secret en mode 0644 -> REFUS
    let bad_mode_path = dir.path().join("bad_mode.hash");
    std::fs::write(&bad_mode_path, &hash_str).expect("write");
    std::fs::set_permissions(&bad_mode_path, std::fs::Permissions::from_mode(0o644))
        .expect("chmod 0644");
    assert!(matches!(
        read_confined_secret_string(&bad_mode_path, "password_hash_file"),
        Err(WebError::SecretFile { .. })
    ));

    // 7. Montage Kubernetes `..data/` confiné en mode 0440 -> ACCEPTÉ ; lien hors montage -> REFUSÉ
    let k8s_mount = dir.path().join("k8s-secrets");
    std::fs::create_dir_all(k8s_mount.join("..2026_12_07")).expect("mkdir");
    let target = k8s_mount.join("..2026_12_07/argon2.hash");
    std::fs::write(&target, format!("{hash_str}\n")).expect("write k8s secret");
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o440)).expect("chmod 0440");
    std::os::unix::fs::symlink("..2026_12_07", k8s_mount.join("..data")).expect("symlink ..data");
    let projected = k8s_mount.join("argon2.hash");
    std::os::unix::fs::symlink("..data/argon2.hash", &projected).expect("symlink projected");

    let loaded = read_confined_secret_string(&projected, "password_hash_file")
        .expect("montage Kubernetes ..data/ en mode 0440 doit réussir");
    assert_eq!(loaded.as_str(), hash_str);

    let outside = dir.path().join("outside.hash");
    std::fs::write(&outside, &hash_str).expect("write outside");
    std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o600)).expect("chmod 0600");
    let escape = k8s_mount.join("escape.hash");
    std::os::unix::fs::symlink("../outside.hash", &escape).expect("symlink escape");
    assert!(matches!(
        read_confined_secret_string(&escape, "password_hash_file"),
        Err(WebError::SecretFile { .. })
    ));
}

// OPUS-102 : `auth_mode = "oidc"` sans `allowed_roles` admettrait tout compte du realm en écriture -> REFUS
#[test]
fn opus_102_oidc_without_allowed_roles_is_rejected_at_startup() {
    let oidc_cfg = |allowed_roles: Vec<String>, allowed_subjects: Vec<String>| WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        auth_mode: AuthMode::Oidc,
        auth: WebAuthConfig {
            oidc: Some(OidcAuthConfig {
                issuer_url: String::from("https://sso.example.com/realms/unleash"),
                client_id: String::from("unleash-web"),
                client_secret_file: None,
                ca_cert_file: None,
                scopes: vec![String::from("openid")],
                allowed_roles,
                read_only_roles: Vec::new(),
                allowed_subjects,
                ..OidcAuthConfig::default()
            }),
            ..WebAuthConfig::default()
        },
        ..WebConfig::default()
    };
    let operator = || vec![String::from("unleash-operator")];
    let subject = || vec![String::from("operator@example.com")];

    for (label, cfg) in [
        ("listes vides", oidc_cfg(Vec::new(), Vec::new())),
        ("allowed_subjects seul", oidc_cfg(Vec::new(), subject())),
    ] {
        let result = cfg.validate();
        assert!(
            matches!(&result, Err(WebError::Config(msg)) if msg.contains("allowed_roles")),
            "OPUS-102 ({label}) : allowed_roles vide doit être refusé au démarrage"
        );
    }
    assert!(oidc_cfg(operator(), Vec::new()).validate().is_ok());
    assert!(oidc_cfg(operator(), subject()).validate().is_ok());
}

// T-ADR27-SEC-002 : CSRF, Origin, Sec-Fetch-Site, Host DNS-rebinding, headers sécurité et assets statiques
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_adr27_csrf_origin_fetch_site_host_rebinding_headers_and_static_traversal() {
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x2700_2001));
    let dist = local_test_dir("web-dist").expect("dist dir");
    std::fs::write(
        dist.path().join("index.html"),
        "<!doctype html><html><body>OK</body></html>",
    )
    .expect("write index");
    std::fs::create_dir_all(dist.path().join("assets")).expect("mkdir assets");
    std::fs::write(
        dist.path().join("assets/main.js"),
        "console.log('unleash');",
    )
    .expect("write js");

    let cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        dist_dir: Some(dist.path().to_path_buf()),
        auth_mode: AuthMode::None,
        ..WebConfig::default()
    };
    let server =
        RunningWebServer::start(cfg, daemon.client_config(), WebServerOptions::default()).await;
    let base = format!("http://{}", server.addr);
    let client = server.http_client();

    let status_resp = client
        .get(format!("{base}/api/v1/auth/status"))
        .send()
        .await
        .expect("status");
    assert_eq!(status_resp.status(), 200);
    assert_standard_security_headers(status_resp.headers(), false);
    let (tok, _) =
        extract_set_cookie_pair(&status_resp, LOCAL_SESSION_COOKIE_NAME).expect("cookie");
    let status: WebAuthStatus = recv_json(status_resp).await;
    let csrf = status.csrf_token.expect("csrf");
    let cookie = format!("{LOCAL_SESSION_COOKIE_NAME}={tok}");

    // 1. CSRF absent ou invalide sur POST -> 403
    let no_csrf = with_json(
        client
            .post(format!("{base}/api/v1/query/GetDaemonStatus"))
            .header("cookie", &cookie)
            .header("origin", &base),
        &json!({ "project_id": null, "payload": {} }),
    )
    .send()
    .await
    .expect("no csrf");
    assert_eq!(no_csrf.status(), 403);
    assert_standard_security_headers(no_csrf.headers(), false);

    let bad_csrf = with_json(
        client
            .post(format!("{base}/api/v1/query/GetDaemonStatus"))
            .header("cookie", &cookie)
            .header("origin", &base)
            .header("x-unleash-csrf", "wrong-csrf-token"),
        &json!({ "project_id": null, "payload": {} }),
    )
    .send()
    .await
    .expect("bad csrf");
    assert_eq!(bad_csrf.status(), 403);

    // 2. CSRF absent sur GET /api/v1/events -> 403
    let sse_no_csrf = client
        .get(format!("{base}/api/v1/events"))
        .header("cookie", &cookie)
        .send()
        .await
        .expect("sse no csrf");
    assert_eq!(sse_no_csrf.status(), 403);

    // 3. Origin tiers ou absent sur POST -> 403
    let evil_origin = with_json(
        client
            .post(format!("{base}/api/v1/query/GetDaemonStatus"))
            .header("cookie", &cookie)
            .header("origin", "https://evil.example")
            .header("x-unleash-csrf", &csrf),
        &json!({ "project_id": null, "payload": {} }),
    )
    .send()
    .await
    .expect("evil origin");
    assert_eq!(evil_origin.status(), 403);

    let missing_origin = with_json(
        client
            .post(format!("{base}/api/v1/query/GetDaemonStatus"))
            .header("cookie", &cookie)
            .header("x-unleash-csrf", &csrf),
        &json!({ "project_id": null, "payload": {} }),
    )
    .send()
    .await
    .expect("missing origin");
    assert_eq!(missing_origin.status(), 403);

    // 4. Sec-Fetch-Site: cross-site et same-site -> 403 (sur POST et SSE)
    for bad_site in ["cross-site", "same-site"] {
        let resp = with_json(
            client
                .post(format!("{base}/api/v1/query/GetDaemonStatus"))
                .header("cookie", &cookie)
                .header("origin", &base)
                .header("sec-fetch-site", bad_site)
                .header("x-unleash-csrf", &csrf),
            &json!({ "project_id": null, "payload": {} }),
        )
        .send()
        .await
        .expect("bad sec-fetch-site");
        assert_eq!(resp.status(), 403, "Sec-Fetch-Site={bad_site} refusé");

        let sse_resp = client
            .get(format!("{base}/api/v1/events"))
            .header("cookie", &cookie)
            .header("sec-fetch-site", bad_site)
            .header("x-unleash-csrf", &csrf)
            .send()
            .await
            .expect("sse bad sec-fetch-site");
        assert_eq!(
            sse_resp.status(),
            403,
            "SSE Sec-Fetch-Site={bad_site} refusé"
        );
    }

    // 5. DNS-rebinding Host: evil.rebind.test -> 421 Misdirected Request (via TCP brut)
    let mut raw_stream = TcpStream::connect(server.addr).await.expect("tcp connect");
    raw_stream
        .write_all(
            b"GET /api/v1/auth/status HTTP/1.1\r\nHost: evil.rebind.test\r\nConnection: close\r\n\r\n",
        )
        .await
        .expect("write raw req");
    let mut raw_buf = String::new();
    raw_stream
        .read_to_string(&mut raw_buf)
        .await
        .expect("read raw resp");
    assert!(
        raw_buf.starts_with("HTTP/1.1 421"),
        "Host falsifié doit renvoyer 421, reçu : {raw_buf}"
    );
    assert!(
        raw_buf
            .to_ascii_lowercase()
            .contains("content-security-policy:")
    );

    // 6. Assets statiques valides + rejet path-traversal (via TCP brut)
    let idx_resp = client.get(format!("{base}/")).send().await.expect("GET /");
    assert_eq!(idx_resp.status(), 200);
    assert_standard_security_headers(idx_resp.headers(), false);
    assert_eq!(
        idx_resp
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-cache")
    );

    let js_resp = client
        .get(format!("{base}/assets/main.js"))
        .send()
        .await
        .expect("GET /assets/main.js");
    assert_eq!(js_resp.status(), 200);
    assert_eq!(
        js_resp
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("public, max-age=31536000, immutable")
    );

    for evil_path in ["/../../etc/passwd", "/assets/%2e%2e/%2e%2e/etc/passwd"] {
        let mut s = TcpStream::connect(server.addr).await.expect("tcp");
        let req = format!(
            "GET {evil_path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
            server.addr
        );
        s.write_all(req.as_bytes()).await.expect("write");
        let mut resp_str = String::new();
        s.read_to_string(&mut resp_str).await.expect("read");
        assert!(
            resp_str.starts_with("HTTP/1.1 403")
                || resp_str.starts_with("HTTP/1.1 400")
                || resp_str.starts_with("HTTP/1.1 404"),
            "traversée {evil_path} doit être refusée, reçu : {resp_str}"
        );
    }

    // 7. Endpoint write-only secrets absent par défaut -> 404
    let wo_disabled = with_json(
        client
            .post(format!("{base}/api/v1/secrets/import-write-only"))
            .header("cookie", &cookie)
            .header("origin", &base)
            .header("x-unleash-csrf", &csrf),
        &json!({}),
    )
    .send()
    .await
    .expect("wo disabled");
    assert_eq!(wo_disabled.status(), 404);

    server.shutdown().await;
}

// T-ADR27-SEC-003 : trusted_proxy anti-spoofing, required_group et exception sonde HTTP /auth/status
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_adr27_trusted_proxy_anti_spoofing_and_https_health_probe() {
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x2700_2002));
    let client = plain_http_client();

    // Cas A : 127.0.0.1 n'est PAS dans trusted_proxies -> X-Forwarded-* totalement ignorés !
    let untrusted_cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        public_origin: Some(String::from("https://unleash.example.com")),
        auth_mode: AuthMode::TrustedProxy,
        trusted_proxies: vec!["10.244.0.0/16".parse::<IpNet>().expect("cidr")],
        auth: WebAuthConfig {
            trusted_proxy: Some(TrustedProxyConfig {
                user_header: String::from("X-Forwarded-User"),
                groups_header: Some(String::from("X-Forwarded-Groups")),
                required_group: Some(String::from("unleash-operator")),
            }),
            ..WebAuthConfig::default()
        },
        ..WebConfig::default()
    };
    let untrusted_srv = RunningWebServer::start(
        untrusted_cfg,
        daemon.client_config(),
        WebServerOptions::default(),
    )
    .await;

    let probe_resp = client
        .get(format!("http://{}/api/v1/auth/status", untrusted_srv.addr))
        .header("host", "unleash.example.com")
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-user", "attacker")
        .header("x-forwarded-groups", "unleash-operator")
        .send()
        .await
        .expect("probe untrusted");
    assert_eq!(probe_resp.status(), 200);
    assert!(probe_resp.headers().get("set-cookie").is_none());
    let probe_status: WebAuthStatus = recv_json(probe_resp).await;
    assert!(!probe_status.authenticated);
    assert!(probe_status.actor_label.is_none());
    assert!(probe_status.csrf_token.is_none());

    let spoofed_api = client
        .get(format!("http://{}/api/v1/operations", untrusted_srv.addr))
        .header("host", "unleash.example.com")
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-user", "attacker")
        .send()
        .await
        .expect("spoofed api");
    assert_eq!(spoofed_api.status(), 426);
    untrusted_srv.shutdown().await;

    // Cas B : 127.0.0.1 EST dans trusted_proxies -> accepté avec HTTPS + required_group vérifié
    let trusted_cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        public_origin: Some(String::from("https://unleash.example.com")),
        auth_mode: AuthMode::TrustedProxy,
        trusted_proxies: vec!["127.0.0.1/32".parse::<IpNet>().expect("cidr")],
        auth: WebAuthConfig {
            trusted_proxy: Some(TrustedProxyConfig {
                user_header: String::from("X-Forwarded-User"),
                groups_header: Some(String::from("X-Forwarded-Groups")),
                required_group: Some(String::from("unleash-operator")),
            }),
            ..WebAuthConfig::default()
        },
        ..WebConfig::default()
    };
    let trusted_srv = RunningWebServer::start(
        trusted_cfg,
        daemon.client_config(),
        WebServerOptions::default(),
    )
    .await;

    let plain_probe = client
        .get(format!("http://{}/api/v1/auth/status", trusted_srv.addr))
        .header("host", "unleash.example.com")
        .send()
        .await
        .expect("plain probe");
    assert_eq!(plain_probe.status(), 200);
    assert!(plain_probe.headers().get("set-cookie").is_none());
    let plain_json: WebAuthStatus = recv_json(plain_probe).await;
    assert!(!plain_json.authenticated);

    let bad_group = client
        .get(format!("http://{}/api/v1/auth/status", trusted_srv.addr))
        .header("host", "unleash.example.com")
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-user", "bob")
        .header("x-forwarded-groups", "viewer")
        .send()
        .await
        .expect("bad group");
    assert_eq!(bad_group.status(), 200);
    assert!(bad_group.headers().get("set-cookie").is_none());
    let bad_group_json: WebAuthStatus = recv_json(bad_group).await;
    assert!(!bad_group_json.authenticated);

    let ok_proxy = client
        .get(format!("http://{}/api/v1/auth/status", trusted_srv.addr))
        .header("host", "unleash.example.com")
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-user", "alice")
        .header("x-forwarded-groups", "ops, unleash-operator")
        .send()
        .await
        .expect("ok proxy");
    assert_eq!(ok_proxy.status(), 200);
    assert_standard_security_headers(ok_proxy.headers(), true);
    let (_, raw_cookie) =
        extract_set_cookie_pair(&ok_proxy, SECURE_SESSION_COOKIE_NAME).expect("__Host- cookie");
    assert!(raw_cookie.contains("HttpOnly"));
    assert!(raw_cookie.contains("Secure"));
    assert!(raw_cookie.contains("SameSite=Strict"));
    assert!(raw_cookie.contains("Path=/"));
    let ok_json: WebAuthStatus = recv_json(ok_proxy).await;
    assert!(ok_json.authenticated);
    assert_eq!(ok_json.actor_label.as_deref(), Some("proxy:alice"));
    assert_eq!(ok_json.display_name.as_deref(), Some("alice"));

    trusted_srv.shutdown().await;

    // Cas C : auth_mode = none distant opt-in (`allow_unauthenticated_remote = true`) sur 0.0.0.0
    let remote_none_cfg = WebConfig {
        listen_addr: "0.0.0.0:0".parse().expect("addr"),
        public_origin: Some(String::from("https://unleash.example.com")),
        auth_mode: AuthMode::None,
        allow_unauthenticated_remote: true,
        trusted_proxies: vec!["127.0.0.1/32".parse::<IpNet>().expect("cidr")],
        ..WebConfig::default()
    };
    let remote_none_srv = RunningWebServer::start(
        remote_none_cfg,
        daemon.client_config(),
        WebServerOptions::default(),
    )
    .await;
    let rn_resp = client
        .get(format!(
            "http://127.0.0.1:{}/api/v1/auth/status",
            remote_none_srv.addr.port()
        ))
        .header("host", "unleash.example.com")
        .header("x-forwarded-proto", "https")
        .send()
        .await
        .expect("remote none status");
    assert_eq!(rn_resp.status(), 200);
    assert!(extract_set_cookie_pair(&rn_resp, SECURE_SESSION_COOKIE_NAME).is_some());
    let rn_status: WebAuthStatus = recv_json(rn_resp).await;
    assert!(rn_status.authenticated);
    assert!(rn_status.unauthenticated_remote_warning);
    assert!(rn_status.remote_mode);
    assert_eq!(rn_status.actor_label.as_deref(), Some("remote:none"));
    remote_none_srv.shutdown().await;
}

// T-ADR27-SEC-004 / REQ-SEC-002 / REQ-SEC-003 / INV-052 :
// Password Argon2id + brute-force 429 + OTP single-use/TTL/revoke/429 + write-only secret HTTPS + canaris tracing
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_adr27_password_otp_bruteforce_write_only_secrets_and_zero_canary_leaks() {
    let capture = TracingCapture::global();

    let daemon = FixtureDaemon::start(StreamId::from_u128(0x2700_2003));
    let pki = TestPki::generate();
    let dir = local_test_dir("web-sec-auth").expect("temp dir");

    let password_canary = "CANARY_ARGON2_PASS_99887766";
    let write_only_secret_canary = "sk-live-CANARY_WRITE_ONLY_SECRET_445566";
    let hash_path = dir.path().join("admin.hash");
    std::fs::write(&hash_path, make_fast_argon2_hash(password_canary)).expect("write hash");
    std::fs::set_permissions(&hash_path, std::fs::Permissions::from_mode(0o600)).expect("chmod");

    let keyring = Arc::new(LocalSecureKeyring::new());
    let pw_cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        auth_mode: AuthMode::Password,
        allow_web_secret_write_only: true,
        tls: Some(WebTlsConfig {
            cert_file: pki.server_cert_path.clone(),
            key_file: pki.server_key_path.clone(),
        }),
        auth: WebAuthConfig {
            password: Some(PasswordAuthConfig {
                username: String::from("admin"),
                password_hash_file: hash_path,
            }),
            ..WebAuthConfig::default()
        },
        ..WebConfig::default()
    };
    let pw_opts = WebServerOptions {
        rate_limit_max_failures: 3,
        rate_limit_base_lockout_secs: 2,
        keyring: Some(Arc::clone(&keyring) as Arc<dyn unleash_platform::KeyringPort>),
        ..WebServerOptions::default()
    };
    let pw_srv = RunningWebServer::start(pw_cfg, daemon.client_config(), pw_opts).await;
    let https_base = format!("https://{}", pw_srv.addr);
    let https_client = pki.https_client();

    let pre_resp = https_client
        .get(format!("{https_base}/api/v1/auth/status"))
        .send()
        .await
        .expect("pre status");
    assert_eq!(pre_resp.status(), 200);
    assert_standard_security_headers(pre_resp.headers(), true);
    let (pre_csrf_cookie, _) =
        extract_set_cookie_pair(&pre_resp, "__Host-unleash_preauth_csrf").expect("preauth cookie");
    let pre_status: WebAuthStatus = recv_json(pre_resp).await;
    assert!(!pre_status.authenticated);
    assert!(pre_status.capabilities.secret_write_only);
    let pre_csrf = pre_status.csrf_token.expect("pre csrf");

    for attempt in 1..=3 {
        let resp = with_json(
            https_client
                .post(format!("{https_base}/api/v1/auth/login"))
                .header("origin", &https_base)
                .header(
                    "cookie",
                    format!("__Host-unleash_preauth_csrf={pre_csrf_cookie}"),
                )
                .header("x-unleash-csrf", &pre_csrf),
            &json!({ "username": "brute", "password": "bad-password" }),
        )
        .send()
        .await
        .expect("brute login");
        if attempt < 3 {
            assert_eq!(resp.status(), 401);
        } else {
            assert_eq!(resp.status(), 429);
            assert!(resp.headers().get("retry-after").is_some());
        }
    }

    tokio::time::sleep(Duration::from_millis(2_100)).await;

    let login_resp = with_json(
        https_client
            .post(format!("{https_base}/api/v1/auth/login"))
            .header("origin", &https_base)
            .header(
                "cookie",
                format!("__Host-unleash_preauth_csrf={pre_csrf_cookie}"),
            )
            .header("x-unleash-csrf", &pre_csrf),
        &json!({ "username": "admin", "password": password_canary }),
    )
    .send()
    .await
    .expect("valid login");
    assert_eq!(login_resp.status(), 200);
    let (session_cookie_canary, raw_cookie) =
        extract_set_cookie_pair(&login_resp, SECURE_SESSION_COOKIE_NAME).expect("session cookie");
    assert!(raw_cookie.contains("HttpOnly"));
    assert!(raw_cookie.contains("Secure"));
    assert!(raw_cookie.contains("SameSite=Strict"));
    let login_status: WebAuthStatus = recv_json(login_resp).await;
    assert!(login_status.authenticated);
    assert_eq!(login_status.actor_label.as_deref(), Some("password:admin"));
    let session_csrf = login_status.csrf_token.expect("rotated csrf");
    assert_ne!(session_csrf, pre_csrf);

    let session_agg_id = Uuid::from_u128(0x5EC0_0001);
    let bsi_resp = with_json(
        https_client
            .post(format!("{https_base}/api/v1/command/BeginSecretImport"))
            .header("origin", &https_base)
            .header(
                "cookie",
                format!("{SECURE_SESSION_COOKIE_NAME}={session_cookie_canary}"),
            )
            .header("x-unleash-csrf", &session_csrf),
        &json!({
            "project_id": null,
            "aggregate_id": session_agg_id,
            "expected_revision": 0,
            "command_id": CommandId::from_u128(0x5EC0_C001),
            "payload": { "target_id": "provider-openai-key", "purpose": "api_key" }
        }),
    )
    .send()
    .await
    .expect("BeginSecretImport");
    assert_eq!(bsi_resp.status(), 200);

    let wo_resp = with_json(
        https_client
            .post(format!("{https_base}/api/v1/secrets/import-write-only"))
            .header("origin", &https_base)
            .header(
                "cookie",
                format!("{SECURE_SESSION_COOKIE_NAME}={session_cookie_canary}"),
            )
            .header("x-unleash-csrf", &session_csrf),
        &json!({
            "import_session_id": session_agg_id.to_string(),
            "secret_ref_id": "provider-openai-key",
            "purpose": "api_key",
            "secret_value": write_only_secret_canary
        }),
    )
    .send()
    .await
    .expect("write-only import");
    assert_eq!(wo_resp.status(), 200);
    let wo_body_text = wo_resp.text().await.expect("wo text");
    assert!(
        !wo_body_text.contains(write_only_secret_canary),
        "la réponse write-only ne doit jamais renvoyer d'octet secret"
    );
    let outcome: WebSecretImportOutcome = serde_json::from_str(&wo_body_text).expect("outcome");
    assert_eq!(outcome.state, WebSecretImportState::Completed);
    assert_eq!(outcome.byte_length_accepted, write_only_secret_canary.len());
    let stored = keyring
        .load(&SecretRef::new("provider-openai-key").expect("ref"))
        .expect("secret persisté dans KeyringPort");
    assert_eq!(
        unleash_platform::keyring::ExposeSecret::expose_secret(&stored),
        write_only_secret_canary
    );

    let replay_wo = with_json(
        https_client
            .post(format!("{https_base}/api/v1/secrets/import-write-only"))
            .header("origin", &https_base)
            .header(
                "cookie",
                format!("{SECURE_SESSION_COOKIE_NAME}={session_cookie_canary}"),
            )
            .header("x-unleash-csrf", &session_csrf),
        &json!({
            "import_session_id": session_agg_id.to_string(),
            "secret_ref_id": "provider-openai-key",
            "purpose": "api_key",
            "secret_value": "another"
        }),
    )
    .send()
    .await
    .expect("replay wo");
    assert_eq!(replay_wo.status(), 400);

    let logout_resp = https_client
        .post(format!("{https_base}/api/v1/auth/logout"))
        .header("origin", &https_base)
        .header(
            "cookie",
            format!("{SECURE_SESSION_COOKIE_NAME}={session_cookie_canary}"),
        )
        .header("x-unleash-csrf", &session_csrf)
        .send()
        .await
        .expect("logout");
    assert_eq!(logout_resp.status(), 200);
    assert_eq!(
        logout_resp
            .headers()
            .get("clear-site-data")
            .and_then(|v| v.to_str().ok()),
        Some("\"cookies\", \"storage\", \"cache\"")
    );
    let logout_res: WebLogoutResult = recv_json(logout_resp).await;
    assert!(logout_res.logged_out);
    assert!(logout_res.end_session_url.is_none());

    let after_logout = https_client
        .get(format!("{https_base}/api/v1/operations"))
        .header(
            "cookie",
            format!("{SECURE_SESSION_COOKIE_NAME}={session_cookie_canary}"),
        )
        .send()
        .await
        .expect("after logout");
    assert_eq!(after_logout.status(), 401);
    pw_srv.shutdown().await;

    // 6. Mode one_time_code : fichier 0600, usage unique, expiration TTL, révocation, lockout 429
    let otp_file = dir.path().join("otp.txt");
    let otp_cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        auth_mode: AuthMode::OneTimeCode,
        auth: WebAuthConfig {
            one_time_code: Some(OneTimeCodeConfig {
                code_ttl_secs: 60,
                single_use: true,
                output_file: Some(otp_file.clone()),
            }),
            ..WebAuthConfig::default()
        },
        ..WebConfig::default()
    };
    let otp_srv = RunningWebServer::start(
        otp_cfg,
        daemon.client_config(),
        WebServerOptions {
            rate_limit_max_failures: 2,
            rate_limit_base_lockout_secs: 2,
            ..WebServerOptions::default()
        },
    )
    .await;
    let otp_canary = otp_srv.initial_otp.clone().expect("otp initial");
    let file_meta = std::fs::metadata(&otp_file).expect("otp file meta");
    assert_eq!(file_meta.permissions().mode() & 0o777, 0o600);
    assert_eq!(
        std::fs::read_to_string(&otp_file).expect("read otp").trim(),
        otp_canary
    );

    let plain_client = plain_http_client();
    let otp_base = format!("http://{}", otp_srv.addr);
    let otp_ok = with_json(
        plain_client
            .post(format!("{otp_base}/api/v1/auth/login"))
            .header("origin", &otp_base),
        &json!({ "code": otp_canary }),
    )
    .send()
    .await
    .expect("otp login");
    assert_eq!(otp_ok.status(), 200);
    let otp_status: WebAuthStatus = recv_json(otp_ok).await;
    assert!(otp_status.authenticated);
    assert!(
        otp_status
            .actor_label
            .as_deref()
            .is_some_and(|a| a.starts_with("otp:"))
    );

    let otp_replay = with_json(
        plain_client
            .post(format!("{otp_base}/api/v1/auth/login"))
            .header("origin", &otp_base),
        &json!({ "code": otp_canary }),
    )
    .send()
    .await
    .expect("otp replay");
    assert_eq!(otp_replay.status(), 401);

    let otp_locked = with_json(
        plain_client
            .post(format!("{otp_base}/api/v1/auth/login"))
            .header("origin", &otp_base),
        &json!({ "code": "BAD-CODE" }),
    )
    .send()
    .await
    .expect("otp lockout");
    assert_eq!(otp_locked.status(), 429);
    assert!(otp_locked.headers().get("retry-after").is_some());
    otp_srv.shutdown().await;

    // 7. Expiration TTL OTP (`code_ttl_secs = 1`) + révocation explicite
    let otp_ttl_cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        auth_mode: AuthMode::OneTimeCode,
        auth: WebAuthConfig {
            one_time_code: Some(OneTimeCodeConfig {
                code_ttl_secs: 1,
                single_use: false,
                output_file: None,
            }),
            ..WebAuthConfig::default()
        },
        ..WebConfig::default()
    };
    let otp_ttl_srv = RunningWebServer::start(
        otp_ttl_cfg,
        daemon.client_config(),
        WebServerOptions::default(),
    )
    .await;
    let ttl_code = otp_ttl_srv.initial_otp.clone().expect("ttl otp");
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    let expired_resp = with_json(
        plain_client
            .post(format!("http://{}/api/v1/auth/login", otp_ttl_srv.addr))
            .header("origin", format!("http://{}", otp_ttl_srv.addr)),
        &json!({ "code": ttl_code }),
    )
    .send()
    .await
    .expect("expired otp");
    assert_eq!(expired_resp.status(), 401);
    otp_ttl_srv.shutdown().await;

    let otp_rev_cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        auth_mode: AuthMode::OneTimeCode,
        ..WebConfig::default()
    };
    let otp_rev_srv = RunningWebServer::start(
        otp_rev_cfg,
        daemon.client_config(),
        WebServerOptions::default(),
    )
    .await;
    let rev_code = otp_rev_srv.initial_otp.clone().expect("rev otp");
    otp_rev_srv.control.revoke_one_time_code();
    let revoked_resp = with_json(
        plain_client
            .post(format!("http://{}/api/v1/auth/login", otp_rev_srv.addr))
            .header("origin", format!("http://{}", otp_rev_srv.addr)),
        &json!({ "code": rev_code }),
    )
    .send()
    .await
    .expect("revoked otp");
    assert_eq!(revoked_resp.status(), 401);
    otp_rev_srv.shutdown().await;

    // 8. Événements d'audit présents et canaris secrets ABSENTS de toutes les captures `tracing` (INV-052)
    let logs = capture.snapshot();
    assert!(
        logs.contains("password:admin"),
        "l'acteur authentifié doit figurer dans l'audit tracing : {logs}"
    );
    assert!(
        logs.contains("provider-openai-key"),
        "la référence non secrète doit figurer dans l'audit tracing : {logs}"
    );
    for canary in [
        password_canary,
        write_only_secret_canary,
        session_cookie_canary.as_str(),
        otp_canary.as_str(),
        ttl_code.as_str(),
        rev_code.as_str(),
    ] {
        assert!(
            !logs.contains(canary),
            "FUITE DE SECRET CANARI dans les logs tracing !"
        );
    }
}

// T-ADR27-B2 : topologie loopback derrière reverse proxy (`127.0.0.1` + `public_origin` distant)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_adr27_b2_loopback_behind_reverse_proxy_remote_mode_guards() {
    // 1. 127.0.0.1 + public_origin https://unleash.example.com + auth_mode=none sans opt-in -> REFUS
    let cfg_no_optin = WebConfig {
        listen_addr: "127.0.0.1:7432".parse().expect("addr"),
        public_origin: Some(String::from("https://unleash.example.com")),
        auth_mode: AuthMode::None,
        allow_unauthenticated_remote: false,
        ..WebConfig::default()
    };
    assert!(
        matches!(cfg_no_optin.validate(), Err(WebError::Config(_))),
        "127.0.0.1 + public_origin distant + none sans opt-in doit être refusé"
    );

    // 2. 127.0.0.1 + public_origin http://unleash.example.com sans allow_insecure_http_remote -> REFUS
    let cfg_http_origin = WebConfig {
        listen_addr: "127.0.0.1:7432".parse().expect("addr"),
        public_origin: Some(String::from("http://unleash.example.com")),
        auth_mode: AuthMode::OneTimeCode,
        allow_insecure_http_remote: false,
        ..WebConfig::default()
    };
    assert!(
        matches!(cfg_http_origin.validate(), Err(WebError::Config(_))),
        "127.0.0.1 + public_origin http:// distant sans allow_insecure_http_remote doit être refusé"
    );

    // 3. 127.0.0.1 + public_origin https://unleash.example.com sans TLS ni trusted_proxies -> REFUS
    let cfg_no_transport = WebConfig {
        listen_addr: "127.0.0.1:7432".parse().expect("addr"),
        public_origin: Some(String::from("https://unleash.example.com")),
        auth_mode: AuthMode::OneTimeCode,
        trusted_proxies: Vec::new(),
        tls: None,
        allow_insecure_http_remote: false,
        ..WebConfig::default()
    };
    assert!(
        matches!(cfg_no_transport.validate(), Err(WebError::Config(_))),
        "127.0.0.1 + public_origin distant sans TLS ni trusted_proxies doit être refusé"
    );

    // 4. 127.0.0.1 + public_origin https://unleash.example.com + none + allow_unauthenticated_remote=true
    //    -> unauthenticated_remote_warning == true, remote_mode == true, actor_label == "remote:none"
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x2700_2010));
    let cfg_optin = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        public_origin: Some(String::from("https://unleash.example.com")),
        auth_mode: AuthMode::None,
        allow_unauthenticated_remote: true,
        trusted_proxies: vec!["127.0.0.1/32".parse::<IpNet>().expect("cidr")],
        ..WebConfig::default()
    };
    let srv = RunningWebServer::start(
        cfg_optin,
        daemon.client_config(),
        WebServerOptions::default(),
    )
    .await;
    let client = plain_http_client();
    let resp = client
        .get(format!("http://{}/api/v1/auth/status", srv.addr))
        .header("host", "unleash.example.com")
        .header("x-forwarded-proto", "https")
        .send()
        .await
        .expect("GET auth/status");
    assert_eq!(resp.status(), 200);
    assert!(extract_set_cookie_pair(&resp, SECURE_SESSION_COOKIE_NAME).is_some());
    let status: WebAuthStatus = recv_json(resp).await;
    assert!(status.authenticated);
    assert!(status.unauthenticated_remote_warning);
    assert!(status.remote_mode);
    assert_eq!(status.actor_label.as_deref(), Some("remote:none"));
    srv.shutdown().await;
}

// T-ADR27-B3 : Slow POST -> 408 Request Timeout + plafond de connexions TCP simultanées
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_adr27_b3_slow_post_timeout_and_concurrent_connection_cap() {
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x2700_2011));
    let cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        auth_mode: AuthMode::None,
        ..WebConfig::default()
    };
    let srv = RunningWebServer::start(
        cfg,
        daemon.client_config(),
        WebServerOptions {
            body_read_timeout: Duration::from_millis(250),
            max_concurrent_connections: 2,
            ..WebServerOptions::default()
        },
    )
    .await;
    let base = format!("http://{}", srv.addr);
    let client = srv.http_client();

    let status_resp = client
        .get(format!("{base}/api/v1/auth/status"))
        .send()
        .await
        .expect("status");
    let (tok, _) =
        extract_set_cookie_pair(&status_resp, LOCAL_SESSION_COOKIE_NAME).expect("cookie");
    let status: WebAuthStatus = recv_json(status_resp).await;
    let csrf = status.csrf_token.expect("csrf");
    // Dropper le client reqwest afin qu'aucune connexion keep-alive du pool ne consomme un slot.
    drop(client);

    // 1. Slow POST : corps incomplet par rapport à Content-Length -> 408 Request Timeout
    {
        let mut slow = TcpStream::connect(srv.addr).await.expect("tcp slow");
        let req = format!(
            "POST /api/v1/query/GetDaemonStatus HTTP/1.1\r\n\
             Host: {}\r\n\
             Origin: {base}\r\n\
             Cookie: {LOCAL_SESSION_COOKIE_NAME}={tok}\r\n\
             X-Unleash-CSRF: {csrf}\r\n\
             Content-Type: application/json\r\n\
             Content-Length: 1024\r\n\r\n\
             {{\"project_id\":null,",
            srv.addr
        );
        slow.write_all(req.as_bytes()).await.expect("write partial");
        let mut resp_buf = String::new();
        let read_res =
            tokio::time::timeout(Duration::from_secs(3), slow.read_to_string(&mut resp_buf)).await;
        assert!(read_res.is_ok(), "la réponse 408 doit arriver rapidement");
        assert!(
            resp_buf.starts_with("HTTP/1.1 408"),
            "Slow POST doit renvoyer 408 Request Timeout, reçu : {resp_buf}"
        );
    }

    // 2. Plafond de connexions TCP simultanées (= 2) : la 3e connexion est fermée immédiatement.
    let mut c1 = TcpStream::connect(srv.addr).await.expect("c1");
    let mut c2 = TcpStream::connect(srv.addr).await.expect("c2");
    // Envoyer un octet d'en-tête pour forcer l'acceptation côté boucle serveur.
    c1.write_all(b"G").await.expect("c1 write");
    c2.write_all(b"G").await.expect("c2 write");
    tokio::time::sleep(Duration::from_millis(80)).await;

    let mut c3 = TcpStream::connect(srv.addr).await.expect("c3");
    let _ = c3
        .write_all(
            format!(
                "GET /api/v1/auth/status HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
                srv.addr
            )
            .as_bytes(),
        )
        .await;
    let mut c3_buf = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(2), c3.read_to_end(&mut c3_buf)).await;
    assert!(
        c3_buf.is_empty(),
        "la 3e connexion au-delà de max_concurrent_connections=2 doit être fermée sans réponse HTTP, reçu : {}",
        String::from_utf8_lossy(&c3_buf)
    );

    // Libérer les 2 connexions -> une nouvelle requête aboutit immédiatement en 200 OK.
    drop(c1);
    drop(c2);
    tokio::time::sleep(Duration::from_millis(80)).await;

    let fresh_client = srv.http_client();
    let ok_resp = fresh_client
        .get(format!("{base}/api/v1/auth/status"))
        .send()
        .await
        .expect("post-release status");
    assert_eq!(ok_resp.status(), 200);

    srv.shutdown().await;
}

// T-ADR27-M8-m5 : éviction session annule SSE + anti-churn auto-sessions + validation preauth_csrf
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_adr27_m8_session_eviction_cancels_sse_auto_session_rate_limit_and_preauth_csrf_bound() {
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x2700_2012));

    // Partie A : éviction LRU annule le flux SSE de la session évincée + anti-churn 429 en mode none
    let cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        auth_mode: AuthMode::None,
        ..WebConfig::default()
    };
    let srv = RunningWebServer::start(
        cfg,
        daemon.client_config(),
        WebServerOptions {
            max_active_sessions: 2,
            auto_session_max_per_min_per_ip: 4,
            ..WebServerOptions::default()
        },
    )
    .await;
    let base = format!("http://{}", srv.addr);
    let client = srv.http_client();

    // Créer session 1 et ouvrir un flux SSE rattaché à session 1
    let s1_resp = client
        .get(format!("{base}/api/v1/auth/status"))
        .send()
        .await
        .expect("s1");
    let (tok1, _) = extract_set_cookie_pair(&s1_resp, LOCAL_SESSION_COOKIE_NAME).expect("tok1");
    let s1_status: WebAuthStatus = recv_json(s1_resp).await;
    let csrf1 = s1_status.csrf_token.expect("csrf1");

    let mut sse1 = client
        .get(format!("{base}/api/v1/events"))
        .header("cookie", format!("{LOCAL_SESSION_COOKIE_NAME}={tok1}"))
        .header("x-unleash-csrf", &csrf1)
        .send()
        .await
        .expect("sse1");
    assert_eq!(sse1.status(), 200);
    let _ = tokio::time::timeout(Duration::from_secs(2), sse1.chunk()).await;
    assert_eq!(srv.control.presentation_core().active_stream_counts().0, 1);

    // Créer session 2 (capacité 2 atteinte), toucher session 2, puis créer session 3 -> évince session 1 !
    let s2_resp = client
        .get(format!("{base}/api/v1/auth/status"))
        .send()
        .await
        .expect("s2");
    assert_eq!(s2_resp.status(), 200);
    let (tok2, _) = extract_set_cookie_pair(&s2_resp, LOCAL_SESSION_COOKIE_NAME).expect("tok2");
    tokio::time::sleep(Duration::from_millis(20)).await;
    let s2_touch = client
        .get(format!("{base}/api/v1/auth/status"))
        .header("cookie", format!("{LOCAL_SESSION_COOKIE_NAME}={tok2}"))
        .send()
        .await
        .expect("s2 touch");
    assert_eq!(s2_touch.status(), 200);

    let s3_resp = client
        .get(format!("{base}/api/v1/auth/status"))
        .send()
        .await
        .expect("s3");
    assert_eq!(s3_resp.status(), 200);

    // Le flux SSE de la session 1 évincée doit être immédiatement annulé.
    let mut cancelled = false;
    for _ in 0..20 {
        if srv.control.presentation_core().active_stream_counts().0 == 0 {
            cancelled = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(
        cancelled,
        "l'éviction LRU de la session 1 doit immédiatement annuler son flux SSE"
    );
    drop(sse1);

    // 4e création sans cookie -> 200, 5e création sans cookie -> 429 anti-churn !
    let s4_resp = client
        .get(format!("{base}/api/v1/auth/status"))
        .send()
        .await
        .expect("s4");
    assert_eq!(s4_resp.status(), 200);
    let (tok4, _) = extract_set_cookie_pair(&s4_resp, LOCAL_SESSION_COOKIE_NAME).expect("tok4");

    let s5_limited = client
        .get(format!("{base}/api/v1/auth/status"))
        .send()
        .await
        .expect("s5 limited");
    assert_eq!(s5_limited.status(), 429);
    assert!(s5_limited.headers().get("retry-after").is_some());

    // Une session existante avec son cookie continue de fonctionner en 200 OK malgré la limite sans cookie.
    let existing_ok = client
        .get(format!("{base}/api/v1/auth/status"))
        .header("cookie", format!("{LOCAL_SESSION_COOKIE_NAME}={tok4}"))
        .send()
        .await
        .expect("existing session ok");
    assert_eq!(existing_ok.status(), 200);
    srv.shutdown().await;

    // Partie B (m-5) : cookie `preauth_csrf` malformé ou hors bornes jamais reflété dans /auth/status
    let otp_cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        auth_mode: AuthMode::OneTimeCode,
        ..WebConfig::default()
    };
    let otp_srv =
        RunningWebServer::start(otp_cfg, daemon.client_config(), WebServerOptions::default()).await;
    let otp_base = format!("http://{}", otp_srv.addr);

    for bad_cookie in [
        "short",
        "bad<script>value_0123456789012345678901234",
        &"a".repeat(200),
    ] {
        let resp = client
            .get(format!("{otp_base}/api/v1/auth/status"))
            .header("cookie", format!("unleash_preauth_csrf={bad_cookie}"))
            .send()
            .await
            .expect("preauth bad cookie");
        assert_eq!(resp.status(), 200);
        let (regen_tok, _) = extract_set_cookie_pair(&resp, "unleash_preauth_csrf")
            .expect("un cookie preauth_csrf invalide doit déclencher une régénération Set-Cookie");
        let st: WebAuthStatus = recv_json(resp).await;
        assert_eq!(st.csrf_token.as_deref(), Some(regen_tok.as_str()));
        assert_ne!(st.csrf_token.as_deref(), Some(bad_cookie));
        assert!((32..=128).contains(&regen_tok.len()));
    }
    otp_srv.shutdown().await;
}

// F-SEC-02 : auth_mode=none local (allow_unauthenticated_remote=false) DOIT refuser fail-closed
// toute requête portant un IP client hors loopback ou des en-têtes proxy de transfert distant.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_adr27_sec02_local_none_rejects_off_loopback_proxy_headers_fail_closed() {
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x2700_2020));
    let cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        auth_mode: AuthMode::None,
        allow_unauthenticated_remote: false,
        ..WebConfig::default()
    };
    let srv =
        RunningWebServer::start(cfg, daemon.client_config(), WebServerOptions::default()).await;
    let base = format!("http://{}", srv.addr);
    let client = srv.http_client();

    // 1. Requête loopback directe légitime porteuse du jeton de lancement -> 200 + session local:none.
    let direct = client
        .get(format!("{base}/api/v1/auth/status"))
        .send()
        .await
        .expect("direct local status");
    assert_eq!(direct.status(), 200);
    let (local_tok, _) =
        extract_set_cookie_pair(&direct, LOCAL_SESSION_COOKIE_NAME).expect("local cookie");

    // 2. Requête avec X-Forwarded-For / Forwarded / X-Real-IP distant -> 403 fail-closed, zéro cookie.
    for (hdr, val) in [
        ("x-forwarded-for", "203.0.113.55"),
        ("forwarded", "for=203.0.113.55;proto=https"),
        ("x-real-ip", "203.0.113.55"),
        ("x-forwarded-host", "evil-tunnel.example.com"),
    ] {
        let resp = client
            .get(format!("{base}/api/v1/auth/status"))
            .header(hdr, val)
            .send()
            .await
            .expect("proxied status");
        assert_eq!(
            resp.status(),
            403,
            "local auth_mode=none MUST reject `{hdr}: {val}` with 403 Forbidden"
        );
        assert!(
            extract_set_cookie_pair(&resp, LOCAL_SESSION_COOKIE_NAME).is_none()
                && extract_set_cookie_pair(&resp, SECURE_SESSION_COOKIE_NAME).is_none(),
            "local auth_mode=none MUST NOT mint session cookie when `{hdr}: {val}` is present"
        );

        // Même avec un cookie local existant, une requête relayée hors loopback est refusée fail-closed.
        let with_cookie = client
            .get(format!("{base}/api/v1/auth/status"))
            .header("cookie", format!("{LOCAL_SESSION_COOKIE_NAME}={local_tok}"))
            .header(hdr, val)
            .send()
            .await
            .expect("proxied status with existing cookie");
        assert_eq!(
            with_cookie.status(),
            403,
            "local auth_mode=none MUST refuse existing cookie when `{hdr}: {val}` is present"
        );
    }

    srv.shutdown().await;
}

// F-SEC-05 : 413 Payload Too Large DOIT renvoyer Connection: close sur client keep-alive HTTP/1.1.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_adr27_sec05_413_payload_too_large_sets_connection_close() {
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x2700_2021));
    let cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        auth_mode: AuthMode::None,
        ..WebConfig::default()
    };
    let srv =
        RunningWebServer::start(cfg, daemon.client_config(), WebServerOptions::default()).await;
    let base = format!("http://{}", srv.addr);
    let client = srv.http_client();

    let status_resp = client
        .get(format!("{base}/api/v1/auth/status"))
        .send()
        .await
        .expect("status");
    let (tok, _) =
        extract_set_cookie_pair(&status_resp, LOCAL_SESSION_COOKIE_NAME).expect("cookie");
    let status: WebAuthStatus = recv_json(status_resp).await;
    let csrf = status.csrf_token.expect("csrf");
    let declared_len = unleash_gui_core::MAX_GUI_PAYLOAD_BYTES + 4096;

    // Client HTTP/1.1 keep-alive (SANS Connection: close côté client) -> serveur DOIT clore avec Connection: close.
    let mut raw = TcpStream::connect(srv.addr).await.expect("tcp connect");
    let req = format!(
        "POST /api/v1/query/GetDaemonStatus HTTP/1.1\r\n\
         Host: {}\r\n\
         Origin: {base}\r\n\
         Cookie: {LOCAL_SESSION_COOKIE_NAME}={tok}\r\n\
         X-Unleash-CSRF: {csrf}\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {declared_len}\r\n\r\n",
        srv.addr
    );
    raw.write_all(req.as_bytes()).await.expect("write req");
    let mut resp_text = String::new();
    let read_res =
        tokio::time::timeout(Duration::from_secs(3), raw.read_to_string(&mut resp_text)).await;
    assert!(
        read_res.is_ok(),
        "413 MUST close connection cleanly without waiting on unread keep-alive body"
    );
    assert!(
        resp_text.starts_with("HTTP/1.1 413"),
        "expected HTTP/1.1 413, got: {resp_text}"
    );
    assert!(
        resp_text.to_ascii_lowercase().contains("connection: close"),
        "413 response MUST include Connection: close header, got: {resp_text}"
    );

    srv.shutdown().await;
}

// OPUS-103 : trusted_proxy -> création d'auto-sessions sans cookie plafonnée par IP client,
// sans éviction LRU de la session d'un autre opérateur.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opus_103_trusted_proxy_auto_session_rate_limit_preserves_other_operator_session() {
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x2700_2103));
    let cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        public_origin: Some(String::from("https://unleash.example.com")),
        auth_mode: AuthMode::TrustedProxy,
        trusted_proxies: vec!["127.0.0.1/32".parse::<IpNet>().expect("cidr")],
        auth: WebAuthConfig {
            trusted_proxy: Some(TrustedProxyConfig::default()),
            ..WebAuthConfig::default()
        },
        ..WebConfig::default()
    };
    let srv = RunningWebServer::start(
        cfg,
        daemon.client_config(),
        WebServerOptions {
            max_active_sessions: 3,
            auto_session_max_per_min_per_ip: 2,
            ..WebServerOptions::default()
        },
    )
    .await;
    let client = plain_http_client();
    let status_url = format!("http://{}/api/v1/auth/status", srv.addr);
    let proxied = |user: &str, client_ip: &str| {
        client
            .get(&status_url)
            .header("host", "unleash.example.com")
            .header("x-forwarded-proto", "https")
            .header("x-forwarded-for", client_ip)
            .header("x-forwarded-user", user)
    };

    // Session légitime d'alice (1/3).
    let alice = proxied("alice", "203.0.113.10")
        .send()
        .await
        .expect("alice");
    assert_eq!(alice.status(), 200);
    let (alice_tok, _) =
        extract_set_cookie_pair(&alice, SECURE_SESSION_COOKIE_NAME).expect("alice cookie");
    let alice_csrf = recv_json::<WebAuthStatus>(alice)
        .await
        .csrf_token
        .expect("alice csrf");

    // Mallory boucle sur /auth/status sans cookie : 2 créations admises (3/3), la 3e est plafonnée.
    for attempt in 1..=2 {
        let resp = proxied("mallory", "198.51.100.66")
            .send()
            .await
            .expect("mallory");
        assert_eq!(resp.status(), 200, "auto-session {attempt} sous le plafond");
    }
    let limited = proxied("mallory", "198.51.100.66")
        .send()
        .await
        .expect("mallory limited");
    assert_eq!(
        limited.status(),
        429,
        "trusted_proxy : la 3e auto-session sans cookie depuis la même IP client doit être refusée"
    );
    assert!(limited.headers().get("retry-after").is_some());
    assert!(limited.headers().get("set-cookie").is_none());

    // La session d'alice n'a pas été évincée : cookie réutilisé, même CSRF, aucun nouveau cookie.
    let alice_again = proxied("alice", "203.0.113.10")
        .header(
            "cookie",
            format!("{SECURE_SESSION_COOKIE_NAME}={alice_tok}"),
        )
        .send()
        .await
        .expect("alice again");
    assert_eq!(alice_again.status(), 200);
    assert!(
        alice_again.headers().get("set-cookie").is_none(),
        "la session d'alice doit être conservée, pas recréée après éviction"
    );
    let alice_status: WebAuthStatus = recv_json(alice_again).await;
    assert_eq!(
        alice_status.csrf_token.as_deref(),
        Some(alice_csrf.as_str())
    );

    srv.shutdown().await;
}

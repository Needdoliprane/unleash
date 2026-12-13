// SPDX-License-Identifier: Apache-2.0
//! Tests d'extension `unleash-web` (`M47`) :
//! 1. Profil `one_time_code` en haute disponibilité multi-Pod (`session_signing_key_file`) :
//!    usage unique strict (rejeu refusé `401`), bascule transparente Pod A -> Pod B (`0x 5xx/401`)
//!    et révocation immédiate par `POST /api/v1/auth/logout`.
//! 2. Matrice fail-closed de validation `OVPT_SCRIBE_PUBLIC_URL` (`sanitize_scribe_public_url`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

mod common;

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use unleash_domain::StreamId;
use unleash_web::auth::sanitize_scribe_public_url;
use unleash_web::{
    AuthMode, LOCAL_SESSION_COOKIE_NAME, OneTimeCodeConfig, WebAuthConfig, WebAuthStatus,
    WebConfig, WebServerOptions,
};

use common::{
    FixtureDaemon, RunningWebServer, extract_set_cookie_pair, plain_http_client, recv_json,
    with_json,
};

fn write_secret_file(dir: &Path, name: &str, contents: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, contents).expect("write secret file");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod 0600");
    path
}

#[tokio::test]
async fn t_m47_ext_web_one_time_code_single_use_replay_and_ha_failover() {
    let dir = tempfile::tempdir().expect("tempdir");
    let shared_key = "89abcdef0123456789abcdef0123456789abcdef0123456789abcdef01234567";
    let key_file = write_secret_file(dir.path(), "otp-ha-session.key", shared_key);
    let otp_file_a = dir.path().join("otp-a.code");
    let otp_file_b = dir.path().join("otp-b.code");

    let daemon = FixtureDaemon::start(StreamId::from_u128(0x0047_0101));
    let pod_a = RunningWebServer::start(
        WebConfig {
            listen_addr: std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
            auth_mode: AuthMode::OneTimeCode,
            session_signing_key_file: Some(key_file.clone()),
            auth: WebAuthConfig {
                one_time_code: Some(OneTimeCodeConfig {
                    code_ttl_secs: 300,
                    single_use: true,
                    output_file: Some(otp_file_a.clone()),
                }),
                ..WebAuthConfig::default()
            },
            ..WebConfig::default()
        },
        daemon.client_config(),
        WebServerOptions::default(),
    )
    .await;
    let pod_b = RunningWebServer::start(
        WebConfig {
            listen_addr: std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
            auth_mode: AuthMode::OneTimeCode,
            session_signing_key_file: Some(key_file),
            auth: WebAuthConfig {
                one_time_code: Some(OneTimeCodeConfig {
                    code_ttl_secs: 300,
                    single_use: true,
                    output_file: Some(otp_file_b),
                }),
                ..WebAuthConfig::default()
            },
            ..WebConfig::default()
        },
        daemon.client_config(),
        WebServerOptions::default(),
    )
    .await;

    let otp_code_a = std::fs::read_to_string(&otp_file_a)
        .expect("read otp file")
        .trim()
        .to_owned();
    assert!(
        otp_code_a.len() >= 16,
        "le code OTP généré doit offrir une haute entropie"
    );

    let client = plain_http_client();
    let base_a = format!("http://{}", pod_a.addr);
    let base_b = format!("http://{}", pod_b.addr);

    // 1. Récupère le jeton CSRF pré-authentification sur Pod A.
    let pre = client
        .get(format!("{base_a}/api/v1/auth/status"))
        .send()
        .await
        .expect("pre-auth status");
    assert_eq!(pre.status(), 200);
    let (pre_csrf_val, _) =
        extract_set_cookie_pair(&pre, "unleash_preauth_csrf").expect("preauth csrf cookie");
    let pre_cookie_hdr = format!("unleash_preauth_csrf={pre_csrf_val}");
    let pre_status: WebAuthStatus = recv_json(pre).await;
    assert_eq!(pre_status.auth_mode, AuthMode::OneTimeCode);
    assert!(!pre_status.authenticated);
    let pre_csrf = pre_status.csrf_token.expect("pre-auth csrf");

    // 2. Mauvais code OTP -> 401.
    let bad_login = with_json(
        client
            .post(format!("{base_a}/api/v1/auth/login"))
            .header("Cookie", &pre_cookie_hdr)
            .header("X-Unleash-CSRF", &pre_csrf)
            .header("Origin", &base_a),
        &serde_json::json!({ "code": "invalid-otp-code-0000" }),
    )
    .send()
    .await
    .expect("bad otp login");
    assert_eq!(bad_login.status(), 401);

    // 3. Premier usage légitime du code OTP -> 200 + cookie signé HA `u1.*`.
    let login = with_json(
        client
            .post(format!("{base_a}/api/v1/auth/login"))
            .header("Cookie", &pre_cookie_hdr)
            .header("X-Unleash-CSRF", &pre_csrf)
            .header("Origin", &base_a),
        &serde_json::json!({ "code": otp_code_a }),
    )
    .send()
    .await
    .expect("valid otp login");
    assert_eq!(login.status(), 200);
    let (session_val, _) =
        extract_set_cookie_pair(&login, LOCAL_SESSION_COOKIE_NAME).expect("signed otp cookie");
    assert!(session_val.starts_with("u1."));
    let session_cookie = format!("{LOCAL_SESSION_COOKIE_NAME}={session_val}");
    let login_status: WebAuthStatus = recv_json(login).await;
    assert!(login_status.authenticated);
    assert!(
        login_status
            .actor_label
            .as_deref()
            .is_some_and(|a| a.starts_with("otp:")),
        "actor_label OTP attendu : {:?}",
        login_status.actor_label
    );
    let csrf = login_status.csrf_token.expect("session csrf");

    // 4. Rejeu immédiat du même code OTP -> strictement rejeté `401` (`single_use = true`).
    let replay_probe = client
        .get(format!("{base_a}/api/v1/auth/status"))
        .send()
        .await
        .expect("pre-auth status 2");
    let (replay_csrf_cookie, _) = extract_set_cookie_pair(&replay_probe, "unleash_preauth_csrf")
        .expect("preauth csrf cookie 2");
    let replay_status: WebAuthStatus = recv_json(replay_probe).await;
    let replay_csrf = replay_status.csrf_token.expect("replay csrf");
    let replay_login = with_json(
        client
            .post(format!("{base_a}/api/v1/auth/login"))
            .header(
                "Cookie",
                format!("unleash_preauth_csrf={replay_csrf_cookie}"),
            )
            .header("X-Unleash-CSRF", &replay_csrf)
            .header("Origin", &base_a),
        &serde_json::json!({ "code": otp_code_a }),
    )
    .send()
    .await
    .expect("replay otp login");
    assert_eq!(
        replay_login.status(),
        401,
        "un code OTP single_use ne doit jamais être réutilisable"
    );

    // 5. Arrêt du Pod A -> la session OTP signée fonctionne immédiatement sur Pod B (`200 OK`).
    pod_a.shutdown().await;
    let query_b = with_json(
        client
            .post(format!("{base_b}/api/v1/query/ListProjects"))
            .header("Cookie", &session_cookie)
            .header("X-Unleash-CSRF", &csrf)
            .header("Origin", &base_b)
            .header("Sec-Fetch-Site", "same-origin"),
        &serde_json::json!({ "project_id": null, "payload": {} }),
    )
    .send()
    .await
    .expect("query on pod B after pod A shutdown");
    assert_eq!(query_b.status(), 200);

    // 6. Logout sur Pod B -> révocation immédiate (`401`).
    let logout = client
        .post(format!("{base_b}/api/v1/auth/logout"))
        .header("Cookie", &session_cookie)
        .header("X-Unleash-CSRF", &csrf)
        .header("Origin", &base_b)
        .header("Sec-Fetch-Site", "same-origin")
        .send()
        .await
        .expect("logout on pod B");
    assert_eq!(logout.status(), 200);

    let after_logout = with_json(
        client
            .post(format!("{base_b}/api/v1/query/ListProjects"))
            .header("Cookie", &session_cookie)
            .header("X-Unleash-CSRF", &csrf)
            .header("Origin", &base_b)
            .header("Sec-Fetch-Site", "same-origin"),
        &serde_json::json!({ "project_id": null, "payload": {} }),
    )
    .send()
    .await
    .expect("query after logout");
    assert_eq!(after_logout.status(), 401);

    pod_b.shutdown().await;
}

#[test]
fn t_m47_ext_web_scribe_public_url_fail_closed_matrix() {
    let valid_cases = [
        ("https://scribe.ovpt.test", "https://scribe.ovpt.test"),
        ("https://scribe.ovpt.test/", "https://scribe.ovpt.test"),
        (
            "https://scribe.qa.k8s.home.arpa/workspace/",
            "https://scribe.qa.k8s.home.arpa/workspace",
        ),
        ("http://127.0.0.1:18448/", "http://127.0.0.1:18448"),
        ("http://localhost:18448/app/", "http://localhost:18448/app"),
        ("http://[::1]:18448/", "http://[::1]:18448"),
    ];
    for (raw, expected) in valid_cases {
        assert_eq!(
            sanitize_scribe_public_url(raw).as_deref(),
            Some(expected),
            "URL Scribe valide attendue pour `{raw}`"
        );
    }

    let rejected_cases = [
        "",
        "   ",
        "http://scribe.ovpt.test",
        "http://10.0.0.5:18448",
        "javascript:alert(1)",
        "data:text/html,<script>alert(1)</script>",
        "file:///etc/passwd",
        "https://user:secret@scribe.ovpt.test",
        "https://scribe.ovpt.test/#frag",
        "https://scribe.ovpt.test/?token=leak",
        "ftp://scribe.ovpt.test",
    ];
    for raw in rejected_cases {
        assert_eq!(
            sanitize_scribe_public_url(raw),
            None,
            "URL Scribe dangereuse ou mal formée doit être rejetée fail-closed : `{raw}`"
        );
    }
}

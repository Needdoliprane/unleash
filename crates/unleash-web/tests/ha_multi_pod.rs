// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration multi-façades (`2` instances `unleash-web` sur un daemon de test partagé ;
//! ne modélise pas un daemon par Pod `prod-ha`).
//!
//! Prouve que deux réplicas `unleash-web` partageant `session_signing_key_file` (`0400`/`0600`,
//! HMAC-SHA256) servent indifféremment les requêtes authentifiées d'un même utilisateur :
//! - session créée sur le Pod A immédiatement acceptée sur le Pod B (y compris CSRF et `/api/v1/query/*`),
//! - arrêt brutal du Pod A en pleine rafale → **0 erreur 5xx**, **0 erreur 401** sur le Pod B,
//! - cookie altéré ou signé par une autre clé strictement rejeté `401`,
//! - révocation `POST /api/v1/auth/logout` effective sur le Pod cible.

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
use unleash_web::{
    AuthMode, LOCAL_SESSION_COOKIE_NAME, PasswordAuthConfig, WebAuthConfig, WebAuthStatus,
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

fn make_argon2_hash(password: &str) -> String {
    use argon2::password_hash::{PasswordHasher as _, SaltString};
    let mut salt_bytes = [0u8; 16];
    getrandom::fill(&mut salt_bytes).expect("getrandom salt");
    let salt = SaltString::encode_b64(&salt_bytes).expect("salt b64");
    argon2::Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .expect("argon2 hash")
        .to_string()
}

fn pod_config(pw_file: &Path, key_file: &Path) -> WebConfig {
    WebConfig {
        listen_addr: std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
        auth_mode: AuthMode::Password,
        session_signing_key_file: Some(key_file.to_path_buf()),
        auth: WebAuthConfig {
            password: Some(PasswordAuthConfig {
                username: String::from("operator"),
                password_hash_file: pw_file.to_path_buf(),
            }),
            ..WebAuthConfig::default()
        },
        ..WebConfig::default()
    }
}

#[tokio::test]
async fn t_m23_ha_active_two_web_replicas_zero_5xx_on_pod_a_shutdown_and_fail_closed_tamper() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pw_file = write_secret_file(dir.path(), "pw.hash", &make_argon2_hash("ha-pass-2026!"));
    let shared_key = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let wrong_key = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
    let key_file = write_secret_file(dir.path(), "session.key", shared_key);
    let wrong_key_file = write_secret_file(dir.path(), "wrong.key", wrong_key);

    let daemon = FixtureDaemon::start(StreamId::from_u128(0x2300_0001));
    let pod_a = RunningWebServer::start(
        pod_config(&pw_file, &key_file),
        daemon.client_config(),
        WebServerOptions::default(),
    )
    .await;
    let pod_b = RunningWebServer::start(
        pod_config(&pw_file, &key_file),
        daemon.client_config(),
        WebServerOptions::default(),
    )
    .await;
    let rogue_pod = RunningWebServer::start(
        pod_config(&pw_file, &wrong_key_file),
        daemon.client_config(),
        WebServerOptions::default(),
    )
    .await;

    let client = plain_http_client();
    let base_a = format!("http://{}", pod_a.addr);
    let base_b = format!("http://{}", pod_b.addr);
    let base_rogue = format!("http://{}", rogue_pod.addr);

    // 1. Authentification sur le Pod A (CSRF pré-auth + login password).
    let pre = client
        .get(format!("{base_a}/api/v1/auth/status"))
        .send()
        .await
        .expect("pre-auth status on pod A");
    assert_eq!(pre.status(), 200);
    let (pre_csrf_val, _) =
        extract_set_cookie_pair(&pre, "unleash_preauth_csrf").expect("preauth csrf cookie");
    let pre_cookie_hdr = format!("unleash_preauth_csrf={pre_csrf_val}");
    let pre_status: WebAuthStatus = recv_json(pre).await;
    let pre_csrf = pre_status.csrf_token.expect("pre-auth csrf");

    let login = with_json(
        client
            .post(format!("{base_a}/api/v1/auth/login"))
            .header("Cookie", &pre_cookie_hdr)
            .header("X-Unleash-CSRF", &pre_csrf)
            .header("Origin", &base_a),
        &serde_json::json!({
            "username": "operator",
            "password": "ha-pass-2026!"
        }),
    )
    .send()
    .await
    .expect("login on pod A");
    assert_eq!(login.status(), 200);
    let (session_val, _) =
        extract_set_cookie_pair(&login, LOCAL_SESSION_COOKIE_NAME).expect("signed session cookie");
    assert!(
        session_val.starts_with("u1."),
        "multi-Pod mode must emit signed v1 cookie: {session_val}"
    );
    let session_cookie_hdr = format!("{LOCAL_SESSION_COOKIE_NAME}={session_val}");
    let login_status: WebAuthStatus = recv_json(login).await;
    assert!(login_status.authenticated);
    assert_eq!(
        login_status.actor_label.as_deref(),
        Some("password:operator")
    );
    let csrf = login_status.csrf_token.expect("session csrf");

    // 2. La session créée sur Pod A est immédiatement reconnue sur Pod B (0 erreur 401/5xx).
    let status_b = client
        .get(format!("{base_b}/api/v1/auth/status"))
        .header("Cookie", &session_cookie_hdr)
        .send()
        .await
        .expect("status on pod B");
    assert_eq!(status_b.status(), 200);
    let body_b: WebAuthStatus = recv_json(status_b).await;
    assert!(body_b.authenticated);
    assert_eq!(body_b.actor_label.as_deref(), Some("password:operator"));
    assert_eq!(body_b.csrf_token.as_deref(), Some(csrf.as_str()));

    // 3. Rafale alternée Pod A / Pod B avant arrêt du Pod A, puis 100 % sur Pod B après arrêt : 0x 5xx, 0x 401.
    let mut err_5xx = 0usize;
    let mut err_4xx = 0usize;
    let mut ok_count = 0usize;

    let query_body = serde_json::json!({ "project_id": null, "payload": {} });

    for i in 0..10 {
        let target = if i % 2 == 0 { &base_a } else { &base_b };
        let resp = with_json(
            client
                .post(format!("{target}/api/v1/query/ListProjects"))
                .header("Cookie", &session_cookie_hdr)
                .header("X-Unleash-CSRF", &csrf)
                .header("Origin", target)
                .header("Sec-Fetch-Site", "same-origin"),
            &query_body,
        )
        .send()
        .await
        .expect("query before pod A kill");
        let code = resp.status().as_u16();
        if (200..300).contains(&code) {
            ok_count += 1;
        } else if (400..500).contains(&code) {
            err_4xx += 1;
        } else if code >= 500 {
            err_5xx += 1;
        }
    }

    // Arrêt du Pod A en pleine rafale : le trafic bascule sur le Pod B sans perte de session.
    pod_a.shutdown().await;

    for _ in 0..20 {
        let resp = with_json(
            client
                .post(format!("{base_b}/api/v1/query/ListProjects"))
                .header("Cookie", &session_cookie_hdr)
                .header("X-Unleash-CSRF", &csrf)
                .header("Origin", &base_b)
                .header("Sec-Fetch-Site", "same-origin"),
            &query_body,
        )
        .send()
        .await
        .expect("query on surviving pod B");
        let code = resp.status().as_u16();
        if (200..300).contains(&code) {
            ok_count += 1;
        } else if (400..500).contains(&code) {
            err_4xx += 1;
        } else if code >= 500 {
            err_5xx += 1;
        }
    }
    assert_eq!(err_5xx, 0, "0 erreur 5xx exigée sur perte du Pod A");
    assert_eq!(err_4xx, 0, "0 erreur 401/4xx exigée sur bascule vers Pod B");
    assert_eq!(ok_count, 30);

    // 4. Un cookie signé par une autre clé (rogue_pod) ou altéré est strictement rejeté (401).
    let rogue_resp = with_json(
        client
            .post(format!("{base_rogue}/api/v1/query/ListProjects"))
            .header("Cookie", &session_cookie_hdr)
            .header("X-Unleash-CSRF", &csrf)
            .header("Origin", &base_rogue)
            .header("Sec-Fetch-Site", "same-origin"),
        &query_body,
    )
    .send()
    .await
    .expect("query on wrong-key pod");
    assert_eq!(rogue_resp.status(), 401);

    let tampered_cookie = format!("{session_cookie_hdr}X");
    let tamper_resp = with_json(
        client
            .post(format!("{base_b}/api/v1/query/ListProjects"))
            .header("Cookie", &tampered_cookie)
            .header("X-Unleash-CSRF", &csrf)
            .header("Origin", &base_b)
            .header("Sec-Fetch-Site", "same-origin"),
        &query_body,
    )
    .send()
    .await
    .expect("tampered cookie query");
    assert_eq!(tamper_resp.status(), 401);

    // 5. Logout sur Pod B révoque immédiatement le cookie signé (même s'il avait été émis par Pod A).
    let logout = client
        .post(format!("{base_b}/api/v1/auth/logout"))
        .header("Cookie", &session_cookie_hdr)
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
            .header("Cookie", &session_cookie_hdr)
            .header("X-Unleash-CSRF", &csrf)
            .header("Origin", &base_b)
            .header("Sec-Fetch-Site", "same-origin"),
        &query_body,
    )
    .send()
    .await
    .expect("post-logout query");
    assert_eq!(after_logout.status(), 401);

    pod_b.shutdown().await;
    rogue_pod.shutdown().await;
}

#[tokio::test]
async fn t_m46_hyp_unl_037_cross_replica_logout_revokes_cached_session_on_peer_pod() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pw_file = write_secret_file(dir.path(), "pw.hash", &make_argon2_hash("ha-pass-2026!"));
    let shared_key = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let key_file = write_secret_file(dir.path(), "session.key", shared_key);
    let revocation_file = dir.path().join("revoked-sessions.json");

    let mut cfg_a = pod_config(&pw_file, &key_file);
    cfg_a.session_revocation_file = Some(revocation_file.clone());
    let mut cfg_b = pod_config(&pw_file, &key_file);
    cfg_b.session_revocation_file = Some(revocation_file.clone());

    let daemon = FixtureDaemon::start(StreamId::from_u128(0x2300_0002));
    let pod_a =
        RunningWebServer::start(cfg_a, daemon.client_config(), WebServerOptions::default()).await;
    let pod_b =
        RunningWebServer::start(cfg_b, daemon.client_config(), WebServerOptions::default()).await;

    let client = plain_http_client();
    let base_a = format!("http://{}", pod_a.addr);
    let base_b = format!("http://{}", pod_b.addr);

    let pre = client
        .get(format!("{base_a}/api/v1/auth/status"))
        .send()
        .await
        .expect("pre-auth");
    let (pre_csrf_val, _) =
        extract_set_cookie_pair(&pre, "unleash_preauth_csrf").expect("preauth cookie");
    let pre_status: WebAuthStatus = recv_json(pre).await;
    let pre_csrf = pre_status.csrf_token.expect("pre csrf");

    let login = with_json(
        client
            .post(format!("{base_a}/api/v1/auth/login"))
            .header("Cookie", format!("unleash_preauth_csrf={pre_csrf_val}"))
            .header("X-Unleash-CSRF", &pre_csrf)
            .header("Origin", &base_a),
        &serde_json::json!({ "username": "operator", "password": "ha-pass-2026!" }),
    )
    .send()
    .await
    .expect("login");
    assert_eq!(login.status(), 200);
    let (session_val, _) =
        extract_set_cookie_pair(&login, LOCAL_SESSION_COOKIE_NAME).expect("signed cookie");
    let cookie_hdr = format!("{LOCAL_SESSION_COOKIE_NAME}={session_val}");
    let login_status: WebAuthStatus = recv_json(login).await;
    let csrf = login_status.csrf_token.expect("csrf");

    // Warm the session cache on Pod B so Pod B holds it in local RAM too.
    let query_body = serde_json::json!({ "project_id": null, "payload": {} });
    let warm_b = with_json(
        client
            .post(format!("{base_b}/api/v1/query/ListProjects"))
            .header("Cookie", &cookie_hdr)
            .header("X-Unleash-CSRF", &csrf)
            .header("Origin", &base_b)
            .header("Sec-Fetch-Site", "same-origin"),
        &query_body,
    )
    .send()
    .await
    .expect("warm pod B");
    assert_eq!(warm_b.status(), 200);

    // Logout on Pod A must immediately invalidate the cached session on Pod B.
    let logout_a = client
        .post(format!("{base_a}/api/v1/auth/logout"))
        .header("Cookie", &cookie_hdr)
        .header("X-Unleash-CSRF", &csrf)
        .header("Origin", &base_a)
        .header("Sec-Fetch-Site", "same-origin")
        .send()
        .await
        .expect("logout pod A");
    assert_eq!(logout_a.status(), 200);

    let after_b = with_json(
        client
            .post(format!("{base_b}/api/v1/query/ListProjects"))
            .header("Cookie", &cookie_hdr)
            .header("X-Unleash-CSRF", &csrf)
            .header("Origin", &base_b)
            .header("Sec-Fetch-Site", "same-origin"),
        &query_body,
    )
    .send()
    .await
    .expect("query pod B after logout on pod A");
    assert_eq!(
        after_b.status(),
        401,
        "Pod B must immediately reject a session revoked on Pod A via shared revocation store"
    );

    pod_a.shutdown().await;
    pod_b.shutdown().await;
}

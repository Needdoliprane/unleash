// SPDX-License-Identifier: Apache-2.0
//! Tests d'extension `unleash-web` (`M48`) :
//! 1. Trois façades `unleash-web` (`Pod A`, `Pod B`, `Pod C` — façades multiples sur un daemon
//!    de test partagé ; ne modélise pas un daemon par Pod)
//!    partageant `session_signing_key_file` + `session_revocation_file` (`0600`, `HYP-UNL-037`) :
//!    - sessions signées `u1.*` préchauffées en RAM sur les 3 Pods (`200 OK`),
//!    - arrêt brutal Pod A → continuité `0x 5xx` / `0x 401` sur Pod B & Pod C,
//!    - déconnexion Opérateur 1 sur Pod B → révocation immédiate `401` sur Pod C (même sur session en cache),
//!    - Opérateur 2 indépendant reste `200 OK` sur Pod B & Pod C (zéro dommage collatéral).
//! 2. Plafond SSE par session (`max_concurrent_sse_per_session = 2`) :
//!    - 2 flux SSE simultanés `200 text/event-stream`, 3e flux strictement refusé `429 Too Many Requests`,
//!    - fermeture d'un flux SSE → libération propre et immédiate du slot (`200 OK` sur nouveau flux).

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
use std::time::Duration;

use unleash_domain::StreamId;
use unleash_web::{
    AuthMode, LOCAL_SESSION_COOKIE_NAME, PasswordAuthConfig, RevocationPropagation, WebAuthConfig,
    WebAuthStatus, WebConfig, WebLogoutResult, WebServerOptions,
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

fn ha_pod_config(pw_file: &Path, key_file: &Path, rev_file: &Path) -> WebConfig {
    WebConfig {
        listen_addr: std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
        auth_mode: AuthMode::Password,
        session_signing_key_file: Some(key_file.to_path_buf()),
        session_revocation_file: Some(rev_file.to_path_buf()),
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

async fn login_password(client: &reqwest::Client, base: &str, password: &str) -> (String, String) {
    let pre = client
        .get(format!("{base}/api/v1/auth/status"))
        .send()
        .await
        .expect("pre-auth");
    assert_eq!(pre.status(), 200);
    let (pre_cookie, _) =
        extract_set_cookie_pair(&pre, "unleash_preauth_csrf").expect("preauth csrf cookie");
    let pre_status: WebAuthStatus = recv_json(pre).await;
    let pre_csrf = pre_status.csrf_token.expect("pre csrf");

    let resp = with_json(
        client
            .post(format!("{base}/api/v1/auth/login"))
            .header("Cookie", format!("unleash_preauth_csrf={pre_cookie}"))
            .header("X-Unleash-CSRF", &pre_csrf)
            .header("Origin", base),
        &serde_json::json!({ "username": "operator", "password": password }),
    )
    .send()
    .await
    .expect("login");
    assert_eq!(resp.status(), 200);
    let (tok, _) =
        extract_set_cookie_pair(&resp, LOCAL_SESSION_COOKIE_NAME).expect("signed session cookie");
    assert!(tok.starts_with("u1."));
    let status: WebAuthStatus = recv_json(resp).await;
    let csrf = status.csrf_token.expect("session csrf");
    (format!("{LOCAL_SESSION_COOKIE_NAME}={tok}"), csrf)
}

async fn query_projects(client: &reqwest::Client, base: &str, cookie: &str, csrf: &str) -> u16 {
    with_json(
        client
            .post(format!("{base}/api/v1/query/ListProjects"))
            .header("Cookie", cookie)
            .header("X-Unleash-CSRF", csrf)
            .header("Origin", base)
            .header("Sec-Fetch-Site", "same-origin"),
        &serde_json::json!({ "project_id": null, "payload": {} }),
    )
    .send()
    .await
    .expect("ListProjects")
    .status()
    .as_u16()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_m48_ext_ha_3_pods_cross_replica_revocation_and_independent_session_continuity() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pass = "m48-ha-3pods-pass!";
    let pw_file = write_secret_file(dir.path(), "pw.hash", &make_argon2_hash(pass));
    let key_file = write_secret_file(
        dir.path(),
        "session.key",
        "4848484848484848484848484848484848484848484848484848484848484848",
    );
    let rev_file = dir.path().join("revoked-3pods.json");

    let daemon = FixtureDaemon::start(StreamId::from_u128(0x0048_0003));
    let pod_a = RunningWebServer::start(
        ha_pod_config(&pw_file, &key_file, &rev_file),
        daemon.client_config(),
        WebServerOptions::default(),
    )
    .await;
    let pod_b = RunningWebServer::start(
        ha_pod_config(&pw_file, &key_file, &rev_file),
        daemon.client_config(),
        WebServerOptions::default(),
    )
    .await;
    let pod_c = RunningWebServer::start(
        ha_pod_config(&pw_file, &key_file, &rev_file),
        daemon.client_config(),
        WebServerOptions::default(),
    )
    .await;

    let client = plain_http_client();
    let base_a = format!("http://{}", pod_a.addr);
    let base_b = format!("http://{}", pod_b.addr);
    let base_c = format!("http://{}", pod_c.addr);

    let (cookie_1, csrf_1) = login_password(&client, &base_a, pass).await;
    let (cookie_2, csrf_2) = login_password(&client, &base_b, pass).await;

    // Préchauffe les deux sessions sur les 3 Pods (A, B, C) -> 100 % 200 OK.
    for base in [&base_a, &base_b, &base_c] {
        assert_eq!(query_projects(&client, base, &cookie_1, &csrf_1).await, 200);
        assert_eq!(query_projects(&client, base, &cookie_2, &csrf_2).await, 200);
    }

    // Arrêt brutal du Pod A -> continuité totale sur Pod B et Pod C pour les deux sessions.
    pod_a.shutdown().await;
    for base in [&base_b, &base_c] {
        assert_eq!(query_projects(&client, base, &cookie_1, &csrf_1).await, 200);
        assert_eq!(query_projects(&client, base, &cookie_2, &csrf_2).await, 200);
    }

    // Logout Session 1 sur Pod B -> révocation immédiate sur Pod C (même déjà en cache RAM).
    let logout_1 = client
        .post(format!("{base_b}/api/v1/auth/logout"))
        .header("Cookie", &cookie_1)
        .header("X-Unleash-CSRF", &csrf_1)
        .header("Origin", &base_b)
        .header("Sec-Fetch-Site", "same-origin")
        .send()
        .await
        .expect("logout session 1 on pod B");
    assert_eq!(logout_1.status(), 200);
    let logout_body: WebLogoutResult = recv_json(logout_1).await;
    assert!(logout_body.logged_out);
    assert_eq!(
        logout_body.revocation_propagation,
        RevocationPropagation::Confirmed,
        "ASTRA-144 : la déconnexion multi-réplicas réussie doit confirmer explicitement la propagation"
    );

    assert_eq!(
        query_projects(&client, &base_b, &cookie_1, &csrf_1).await,
        401,
        "Session 1 doit être immédiatement 401 sur Pod B"
    );
    assert_eq!(
        query_projects(&client, &base_c, &cookie_1, &csrf_1).await,
        401,
        "Session 1 doit être immédiatement 401 sur Pod C via session_revocation_file"
    );

    // Session 2 indépendante reste 100 % active sur Pod B & Pod C (zéro dommage collatéral).
    assert_eq!(
        query_projects(&client, &base_b, &cookie_2, &csrf_2).await,
        200
    );
    assert_eq!(
        query_projects(&client, &base_c, &cookie_2, &csrf_2).await,
        200
    );

    pod_b.shutdown().await;
    pod_c.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_m48_ext_sse_per_session_cap_429_and_clean_release_on_disconnect() {
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x0048_0055));
    let cfg = WebConfig {
        listen_addr: std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
        auth_mode: AuthMode::None,
        max_concurrent_sse_per_session: 2,
        max_concurrent_sse_global: 8,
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
        .expect("auth status");
    assert_eq!(status_resp.status(), 200);
    let (tok, _) = extract_set_cookie_pair(&status_resp, LOCAL_SESSION_COOKIE_NAME)
        .expect("local session cookie");
    let cookie = format!("{LOCAL_SESSION_COOKIE_NAME}={tok}");
    let status_body: WebAuthStatus = recv_json(status_resp).await;
    let csrf = status_body.csrf_token.expect("session csrf");

    // Ouvre 2 flux SSE simultanés (plafond exact = 2) -> tous deux 200 text/event-stream.
    let sse_1 = client
        .get(format!("{base}/api/v1/events"))
        .header("Cookie", &cookie)
        .header("X-Unleash-CSRF", &csrf)
        .header("Origin", &base)
        .send()
        .await
        .expect("sse 1");
    assert_eq!(sse_1.status(), 200);

    let sse_2 = client
        .get(format!("{base}/api/v1/events"))
        .header("Cookie", &cookie)
        .header("X-Unleash-CSRF", &csrf)
        .header("Origin", &base)
        .send()
        .await
        .expect("sse 2");
    assert_eq!(sse_2.status(), 200);

    // 3e flux SSE simultané sur la même session -> strictement rejeté 429 Too Many Requests.
    let sse_3_rejected = client
        .get(format!("{base}/api/v1/events"))
        .header("Cookie", &cookie)
        .header("X-Unleash-CSRF", &csrf)
        .header("Origin", &base)
        .send()
        .await
        .expect("sse 3");
    assert_eq!(
        sse_3_rejected.status(),
        429,
        "le 3e flux SSE doit être refusé 429 au-delà de max_concurrent_sse_per_session=2"
    );

    // Fermeture propre du flux 1 -> libération du slot SSE, un nouveau flux passe en 200.
    drop(sse_1);
    let mut recovered = false;
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(75)).await;
        let probe = client
            .get(format!("{base}/api/v1/events"))
            .header("Cookie", &cookie)
            .header("X-Unleash-CSRF", &csrf)
            .header("Origin", &base)
            .send()
            .await
            .expect("sse after drop");
        if probe.status() == 200 {
            recovered = true;
            drop(probe);
            break;
        }
    }
    assert!(
        recovered,
        "le slot SSE libéré après déconnexion client doit permettre une nouvelle connexion 200"
    );

    drop(sse_2);
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_m75_astra_143_144_http_503_fail_closed_and_degraded_logout_pending_flush() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pass = "m75-degraded-logout-pass!";
    let pw_file = write_secret_file(dir.path(), "pw.hash", &make_argon2_hash(pass));
    let key_file = write_secret_file(
        dir.path(),
        "session.key",
        "7575757575757575757575757575757575757575757575757575757575757575",
    );
    // Pré-crée un fichier registre vide (0 octet, cas réel Demo 19 / `touch` K8s) pour prouver
    // que `parse_shared_registry_json` initialise un état vide au lieu d'échouer en `503`.
    let rev_file = write_secret_file(dir.path(), "revoked-degraded.json", "");
    let lock_file = dir.path().join("revoked-degraded.json.lock");
    let pending_file = dir.path().join("revoked-degraded.json.pending.json");

    let daemon = FixtureDaemon::start(StreamId::from_u128(0x0075_0144));
    let pod_a = RunningWebServer::start(
        ha_pod_config(&pw_file, &key_file, &rev_file),
        daemon.client_config(),
        WebServerOptions::default(),
    )
    .await;
    let pod_b = RunningWebServer::start(
        ha_pod_config(&pw_file, &key_file, &rev_file),
        daemon.client_config(),
        WebServerOptions::default(),
    )
    .await;

    let client = plain_http_client();
    let base_a = format!("http://{}", pod_a.addr);
    let base_b = format!("http://{}", pod_b.addr);

    let (cookie_1, csrf_1) = login_password(&client, &base_a, pass).await;
    assert_eq!(
        query_projects(&client, &base_a, &cookie_1, &csrf_1).await,
        200
    );
    assert_eq!(
        query_projects(&client, &base_b, &cookie_1, &csrf_1).await,
        200
    );
    assert!(
        lock_file.exists(),
        "le verrou du registre partagé doit exister après login"
    );

    // Simule une indisponibilité du registre partagé en remplaçant le verrou par un répertoire
    // (provoque `EISDIR` sur `O_RDWR`, fiable même sous `uid=0` dans les conteneurs CI).
    std::fs::remove_file(&lock_file).expect("remove lock file");
    std::fs::create_dir(&lock_file).expect("replace lock file with dir");

    // 1. ASTRA-143 : toutes les requêtes applicatives échouent fail-closed en 503.
    assert_eq!(
        query_projects(&client, &base_a, &cookie_1, &csrf_1).await,
        503,
        "ASTRA-143 : Pod A doit refuser fail-closed (503) lorsque le registre partagé est indisponible"
    );
    let ops_b = client
        .get(format!("{base_b}/api/v1/operations"))
        .header("Cookie", &cookie_1)
        .send()
        .await
        .expect("ops pod B");
    assert_eq!(
        ops_b.status().as_u16(),
        503,
        "ASTRA-143 : GET /api/v1/operations sur Pod B doit aussi refuser en 503"
    );

    // 2. Même en mode dégradé, un logout sans CSRF valide reste strictement rejeté en 403.
    let bad_logout = client
        .post(format!("{base_a}/api/v1/auth/logout"))
        .header("Cookie", &cookie_1)
        .header("Origin", &base_a)
        .header("Sec-Fetch-Site", "same-origin")
        .send()
        .await
        .expect("logout without csrf");
    assert_eq!(
        bad_logout.status().as_u16(),
        403,
        "la garde CSRF doit rester active sur logout en mode dégradé"
    );

    // 3. ASTRA-144 : le logout légitime aboutit en 200 OK avec `pending_propagation` et journal 0600.
    let logout_resp = client
        .post(format!("{base_a}/api/v1/auth/logout"))
        .header("Cookie", &cookie_1)
        .header("X-Unleash-CSRF", &csrf_1)
        .header("Origin", &base_a)
        .header("Sec-Fetch-Site", "same-origin")
        .send()
        .await
        .expect("degraded logout");
    assert_eq!(logout_resp.status().as_u16(), 200);
    let logout_body: WebLogoutResult = recv_json(logout_resp).await;
    assert!(logout_body.logged_out);
    assert_eq!(
        logout_body.revocation_propagation,
        RevocationPropagation::PendingPropagation,
        "ASTRA-144 : la déconnexion avec registre indisponible doit retourner pending_propagation"
    );
    assert!(
        pending_file.exists(),
        "le journal durable .pending.json doit être écrit"
    );
    let pending_mode = std::fs::metadata(&pending_file)
        .expect("pending metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(pending_mode, 0o600, ".pending.json doit être en mode 0600");

    // 4. Rétablissement du registre : la boucle périodique de Pod A purge .pending.json et propage la révocation vers Pod B.
    std::fs::remove_dir(&lock_file).expect("restore lock path");

    let mut propagated = false;
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_millis(150)).await;
        if query_projects(&client, &base_b, &cookie_1, &csrf_1).await == 401 {
            propagated = true;
            break;
        }
    }
    assert!(
        propagated,
        "ASTRA-144 : la révocation en attente doit être propagée automatiquement à Pod B (401)"
    );

    pod_a.shutdown().await;
    pod_b.shutdown().await;
}

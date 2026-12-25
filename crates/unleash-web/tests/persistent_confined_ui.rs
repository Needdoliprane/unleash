// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration `Mandat 42` (`g0036-persistent-confined-ui`) :
//! - Mode `persistent_confined_ui` avec signature HMAC-SHA256 `ai-guard` (`x-aiguard-*`) ;
//! - Refus fail-closed : sans signature (`401`), signature invalide/expirée (`401`),
//!   autre `owner_principal_id` (`403`), autre `workspace_id` (`403`), autre `tenant_id` (`403`) ;
//! - Préfixe inverse-proxy `UNLEASH_WEB_BASE_PATH=/ui-proxy/workspaces/<uuid>` :
//!   réécriture CSP-safe de `index.html` (`<meta name="unleash-base-path">`, zéro `<base>`),
//!   assets, API `/api/v1/*`, SSE `/api/v1/events` (chemins préfixés ET strippés façon `ai-guard`) ;
//! - Imputation d'acteur `aiguard:<owner_principal_id>` vers `unleashd` (`AUD-UNL-022`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::too_many_arguments
)]

mod common;

use std::os::unix::fs::PermissionsExt as _;

use common::{FixtureDaemon, RunningWebServer, plain_http_client, recv_json};
use serde_json::{Value, json};
use unleash_client::ClientConfig;
use unleash_domain::StreamId;
use unleash_protocol::ClientKind;
use unleash_testkit::local_test_dir;
use unleash_web::auth::aiguard_proxy::{
    HEADER_AIGUARD_AUTH_SIG, HEADER_AIGUARD_AUTH_TS, HEADER_AIGUARD_GENERATION,
    HEADER_AIGUARD_OWNER_DISPLAY_NAME, HEADER_AIGUARD_OWNER_PRINCIPAL, HEADER_AIGUARD_TENANT_ID,
    HEADER_AIGUARD_WORKSPACE_ID, compute_aiguard_identity_hmac,
};
use unleash_web::{
    AuthMode, PersistentConfinedUiConfig, WebAuthConfig, WebConfig, WebServerOptions,
};
use uuid::Uuid;

fn write_confined_hmac_key(dir: &std::path::Path, key: &[u8]) -> std::path::PathBuf {
    let key_path = dir.join("ui-proxy-hmac.key");
    std::fs::write(&key_path, hex::encode(key)).expect("write hmac key");
    std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o400)).expect("chmod 400");
    key_path
}

fn make_dist_dir() -> tempfile::TempDir {
    let dir = local_test_dir("web-persistent-dist").expect("dist dir");
    std::fs::create_dir_all(dir.path().join("assets")).expect("mkdir assets");
    std::fs::write(
        dir.path().join("index.html"),
        "<!doctype html><html><head><link rel=\"icon\" href=\"./favicon.svg\" /><script type=\"module\" src=\"./assets/app.js\"></script></head><body><div id=\"root\"></div></body></html>",
    )
    .expect("index");
    std::fs::write(dir.path().join("assets/app.js"), "console.log('ok');").expect("app.js");
    std::fs::write(dir.path().join("favicon.svg"), "<svg></svg>").expect("favicon.svg");
    dir
}

fn apply_aiguard_headers(
    req: reqwest::RequestBuilder,
    key: &[u8],
    tenant_id: Uuid,
    owner: &str,
    display_name: &str,
    workspace_id: Uuid,
    generation: u64,
    ts_unix: i64,
) -> reqwest::RequestBuilder {
    let sig = hex::encode(
        compute_aiguard_identity_hmac(
            key,
            tenant_id,
            owner,
            display_name,
            workspace_id,
            generation,
            ts_unix,
        )
        .as_ref(),
    );
    req.header(HEADER_AIGUARD_TENANT_ID, tenant_id.to_string())
        .header(HEADER_AIGUARD_OWNER_PRINCIPAL, owner)
        .header(HEADER_AIGUARD_OWNER_DISPLAY_NAME, display_name)
        .header(HEADER_AIGUARD_WORKSPACE_ID, workspace_id.to_string())
        .header(HEADER_AIGUARD_GENERATION, generation.to_string())
        .header(HEADER_AIGUARD_AUTH_TS, ts_unix.to_string())
        .header(HEADER_AIGUARD_AUTH_SIG, sig)
}

#[tokio::test]
async fn t_m42_persistent_confined_ui_base_path_assets_api_sse_and_fail_closed_auth() {
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x0042_0001));
    let dist = make_dist_dir();
    let secret_dir = local_test_dir("web-persistent-secret").expect("secret dir");
    let hmac_key = [0x5Au8; 32];
    let key_path = write_confined_hmac_key(secret_dir.path(), &hmac_key);

    let tenant_id = Uuid::from_u128(0x1111_2222_3333_4444_5555_6666_7777_8888);
    let workspace_id = Uuid::from_u128(0xaaaa_bbbb_cccc_dddd_eeee_ffff_0000_0042);
    let base_path = format!("/ui-proxy/workspaces/{workspace_id}");

    let cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("listen"),
        public_origin: Some(String::from("https://ai-guard.qa.k8s.home.arpa")),
        base_path: Some(base_path.clone()),
        dist_dir: Some(dist.path().to_path_buf()),
        auth_mode: AuthMode::PersistentConfinedUi,
        auth: WebAuthConfig {
            persistent_confined_ui: Some(PersistentConfinedUiConfig {
                workspace_id,
                tenant_id,
                owner_principal_id: String::from("alice-ent-a"),
                proxy_auth_key_file: key_path,
                workspace_label: Some(String::from("Atelier Confidentiel Alpha")),
                return_url: Some(String::from("https://hector.qa.k8s.home.arpa/workspaces")),
                model_profile_id: Some(String::from("c14-sovereign-default")),
                c14_relay_configured: true,
                allow_local_api_keys: false,
                max_clock_skew_secs: 300,
                data_workspace_id: None,
                data_workspace_slug: None,
                data_workspace_label: None,
                allow_public_workspace_read: false,
            }),
            ..WebAuthConfig::default()
        },
        ..WebConfig::default()
    };
    let client_cfg = ClientConfig::new(daemon.socket_path.clone(), ClientKind::Gui, "1.0.0");
    let srv = RunningWebServer::start(cfg, client_cfg, WebServerOptions::default()).await;
    let http = plain_http_client();
    let now_ts = chrono::Utc::now().timestamp();

    // 1. `/api/v1/healthz` reste accessible sans signature pour kubelet/probe.
    let healthz = http
        .get(format!("http://{}/api/v1/healthz", srv.addr))
        .send()
        .await
        .expect("healthz");
    assert_eq!(healthz.status().as_u16(), 200);

    // 2. Sans signature -> 401 Unauthorized (même sur `/` et `/api/v1/auth/status`).
    let unsigned_root = http
        .get(format!("http://{}{base_path}/", srv.addr))
        .send()
        .await
        .expect("unsigned root");
    assert_eq!(unsigned_root.status().as_u16(), 401);

    let unsigned_status = http
        .get(format!("http://{}{base_path}/api/v1/auth/status", srv.addr))
        .send()
        .await
        .expect("unsigned status");
    assert_eq!(unsigned_status.status().as_u16(), 401);

    // 3. Mauvaise signature -> 401 Unauthorized.
    let bad_key = [0xFFu8; 32];
    let bad_sig = apply_aiguard_headers(
        http.get(format!("http://{}{base_path}/api/v1/auth/status", srv.addr)),
        &bad_key,
        tenant_id,
        "alice-ent-a",
        "Alice Martin",
        workspace_id,
        1,
        now_ts,
    )
    .send()
    .await
    .expect("bad sig");
    assert_eq!(bad_sig.status().as_u16(), 401);

    // 4. Autre propriétaire (signature valide mais owner divergent) -> 403 Forbidden.
    let wrong_owner = apply_aiguard_headers(
        http.get(format!("http://{}{base_path}/api/v1/auth/status", srv.addr)),
        &hmac_key,
        tenant_id,
        "bob-ent-a",
        "Bob Martin",
        workspace_id,
        1,
        now_ts,
    )
    .send()
    .await
    .expect("wrong owner");
    assert_eq!(wrong_owner.status().as_u16(), 403);

    // 5. Autre workspace_id (signature valide) -> 403 Forbidden.
    let wrong_ws = apply_aiguard_headers(
        http.get(format!("http://{}{base_path}/api/v1/auth/status", srv.addr)),
        &hmac_key,
        tenant_id,
        "alice-ent-a",
        "Alice Martin",
        Uuid::from_u128(0xdead_beef_0000_0000_0000_0000_0000_0001),
        1,
        now_ts,
    )
    .send()
    .await
    .expect("wrong ws");
    assert_eq!(wrong_ws.status().as_u16(), 403);

    // 6. Autre tenant_id (signature valide) -> 403 Forbidden.
    let wrong_tenant = apply_aiguard_headers(
        http.get(format!("http://{}{base_path}/api/v1/auth/status", srv.addr)),
        &hmac_key,
        Uuid::from_u128(0x9999_8888_7777_6666_5555_4444_3333_2222),
        "alice-ent-a",
        "Alice Martin",
        workspace_id,
        1,
        now_ts,
    )
    .send()
    .await
    .expect("wrong tenant");
    assert_eq!(wrong_tenant.status().as_u16(), 403);

    // 7. Requête nominale signée sur préfixe `UNLEASH_WEB_BASE_PATH` :
    //    `index.html` réécrit sans `<base>`, avec `<meta name="unleash-base-path">` et assets préfixés.
    let html_resp = apply_aiguard_headers(
        http.get(format!("http://{}{base_path}", srv.addr)),
        &hmac_key,
        tenant_id,
        "alice-ent-a",
        "Alice Martin",
        workspace_id,
        3,
        now_ts,
    )
    .send()
    .await
    .expect("signed html");
    assert_eq!(html_resp.status().as_u16(), 200);
    let html = html_resp.text().await.expect("html text");
    assert!(
        html.contains(&format!(
            "<meta name=\"unleash-base-path\" content=\"{base_path}\" />"
        )),
        "meta unleash-base-path manquant dans index.html : {html}"
    );
    assert!(
        !html.contains("<base "),
        "aucune balise <base> ne doit être injectée (incompatibilité base-uri 'none') : {html}"
    );
    assert!(
        html.contains(&format!("src=\"{base_path}/assets/app.js\"")),
        "asset JS non réécrit sous base_path : {html}"
    );
    assert!(
        html.contains(&format!("href=\"{base_path}/favicon.svg\"")),
        "favicon non réécrite sous base_path : {html}"
    );

    // Asset JS accessible sous préfixe ET sous chemin strippé (façon ai-guard ui_proxy.rs).
    for asset_url in [
        format!("http://{}{base_path}/assets/app.js", srv.addr),
        format!("http://{}/assets/app.js", srv.addr),
    ] {
        let js_resp = apply_aiguard_headers(
            http.get(&asset_url),
            &hmac_key,
            tenant_id,
            "alice-ent-a",
            "Alice Martin",
            workspace_id,
            3,
            now_ts,
        )
        .send()
        .await
        .expect("asset js");
        assert_eq!(
            js_resp.status().as_u16(),
            200,
            "asset URL failed: {asset_url}"
        );
    }

    // 8. `/api/v1/auth/status` retourne `persistent_workspace` + `csrf_token` sans `Set-Cookie`.
    let status_resp = apply_aiguard_headers(
        http.get(format!("http://{}/api/v1/auth/status", srv.addr)),
        &hmac_key,
        tenant_id,
        "alice-ent-a",
        "Alice Martin",
        workspace_id,
        3,
        now_ts,
    )
    .send()
    .await
    .expect("auth status");
    assert_eq!(status_resp.status().as_u16(), 200);
    assert!(
        status_resp
            .headers()
            .get(reqwest::header::SET_COOKIE)
            .is_none(),
        "persistent_confined_ui ne doit pas émettre Set-Cookie"
    );
    let status_json: Value = recv_json(status_resp).await;
    assert_eq!(
        status_json.get("auth_mode").and_then(Value::as_str),
        Some("persistent_confined_ui")
    );
    assert_eq!(
        status_json.get("authenticated").and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        status_json.get("actor_label").and_then(Value::as_str),
        Some("aiguard:alice-ent-a")
    );
    assert_eq!(
        status_json.get("display_name").and_then(Value::as_str),
        Some("Alice Martin")
    );
    let csrf = status_json
        .get("csrf_token")
        .and_then(Value::as_str)
        .expect("csrf_token")
        .to_owned();
    let pw = status_json
        .get("persistent_workspace")
        .expect("persistent_workspace metadata");
    assert_eq!(
        pw.get("label").and_then(Value::as_str),
        Some("Atelier Confidentiel Alpha")
    );
    assert_eq!(
        pw.get("return_url").and_then(Value::as_str),
        Some("https://hector.qa.k8s.home.arpa/workspaces")
    );
    assert_eq!(
        pw.get("guardport_mode").and_then(Value::as_str),
        Some("required_fail_closed")
    );
    assert_eq!(
        pw.get("c14_relay_configured").and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        pw.get("allow_local_api_keys").and_then(Value::as_bool),
        Some(false)
    );

    // 9. POST `/api/v1/command/CreateProject` exige `X-Unleash-CSRF` + `Origin` valide,
    //    et propage `unleash.operator:aiguard:alice-ent-a` dans le Hello IPC vers `unleashd`.
    let cmd_body = json!({
        "command_id": Uuid::new_v4().to_string(),
        "aggregate_id": Uuid::new_v4().to_string(),
        "project_id": null,
        "expected_revision": 0,
        "payload": { "name": "Tâche X" }
    });
    let no_csrf = apply_aiguard_headers(
        http.post(format!(
            "http://{}{base_path}/api/v1/command/CreateProject",
            srv.addr
        ))
        .header("Origin", "https://ai-guard.qa.k8s.home.arpa")
        .header("Sec-Fetch-Site", "same-origin")
        .header("Content-Type", "application/json")
        .body(cmd_body.to_string()),
        &hmac_key,
        tenant_id,
        "alice-ent-a",
        "Alice Martin",
        workspace_id,
        3,
        now_ts,
    )
    .send()
    .await
    .expect("no csrf");
    assert_eq!(no_csrf.status().as_u16(), 403);

    let ok_cmd = apply_aiguard_headers(
        http.post(format!(
            "http://{}{base_path}/api/v1/command/CreateProject",
            srv.addr
        ))
        .header("Origin", "https://ai-guard.qa.k8s.home.arpa")
        .header("Sec-Fetch-Site", "same-origin")
        .header("X-Unleash-CSRF", &csrf)
        .header("Content-Type", "application/json")
        .body(cmd_body.to_string()),
        &hmac_key,
        tenant_id,
        "alice-ent-a",
        "Alice Martin",
        workspace_id,
        3,
        now_ts,
    )
    .send()
    .await
    .expect("ok cmd");
    assert_eq!(ok_cmd.status().as_u16(), 200);

    // AUD-P5-UNLEASH-008 : une origine étrangère HTTPS doit être refusée fail-closed (`403`).
    let evil_origin_cmd = apply_aiguard_headers(
        http.post(format!(
            "http://{}{base_path}/api/v1/command/CreateProject",
            srv.addr
        ))
        .header("Origin", "https://evil.example")
        .header("Sec-Fetch-Site", "same-origin")
        .header("X-Unleash-CSRF", &csrf)
        .header("Content-Type", "application/json")
        .body(cmd_body.to_string()),
        &hmac_key,
        tenant_id,
        "alice-ent-a",
        "Alice Martin",
        workspace_id,
        3,
        now_ts,
    )
    .send()
    .await
    .expect("evil origin cmd");
    assert_eq!(evil_origin_cmd.status().as_u16(), 403);

    // Vérifie que le daemon a bien reçu `CreateProject` sous l'identité attestée `aiguard:alice-ent-a`.
    let hellos = daemon.state.lock().expect("lock").received_hellos.clone();
    assert!(
        hellos.iter().any(|hello| hello
            .capabilities
            .iter()
            .any(|c| c == "unleash.operator:aiguard:alice-ent-a")),
        "expected attested operator capability unleash.operator:aiguard:alice-ent-a, got {hellos:?}"
    );

    // 10. Flux SSE `/api/v1/events` sous préfixe `UNLEASH_WEB_BASE_PATH` retourne 200 text/event-stream.
    let sse_resp = apply_aiguard_headers(
        http.get(format!("http://{}{base_path}/api/v1/events", srv.addr))
            .header("Accept", "text/event-stream")
            .header("X-Unleash-CSRF", &csrf)
            .header("Sec-Fetch-Site", "same-origin"),
        &hmac_key,
        tenant_id,
        "alice-ent-a",
        "Alice Martin",
        workspace_id,
        3,
        now_ts,
    )
    .send()
    .await
    .expect("sse");
    assert_eq!(sse_resp.status().as_u16(), 200);
    let ct = sse_resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        ct.starts_with("text/event-stream"),
        "expected text/event-stream, got {ct}"
    );
    drop(sse_resp);

    srv.shutdown().await;
}

#[tokio::test]
async fn m55_persistent_confined_ui_rejects_mismatched_or_missing_data_workspace_header_with_403() {
    let dist = make_dist_dir();
    let secret_dir = local_test_dir("pui-m55-secret").expect("secret dir");
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x0055_0001));
    let hmac_key = [0x6Bu8; 32];
    let key_path = write_confined_hmac_key(secret_dir.path(), &hmac_key);

    let tenant_id = Uuid::from_u128(0x1111_2222_3333_4444_5555_6666_7777_8888);
    let atelier_workspace_id = Uuid::from_u128(0xaaaa_bbbb_cccc_dddd_eeee_ffff_0000_0055);
    let data_ws_b = Uuid::from_u128(0xbbbb_bbbb_bbbb_4bbb_8bbb_bbbb_bbbb_bbbb);
    let data_ws_d = Uuid::from_u128(0xdddd_dddd_dddd_4ddd_8ddd_dddd_dddd_dddd);
    let base_path = format!("/ui-proxy/workspaces/{atelier_workspace_id}");

    let cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("listen"),
        public_origin: Some(String::from("https://ai-guard.qa.k8s.home.arpa")),
        base_path: Some(base_path.clone()),
        dist_dir: Some(dist.path().to_path_buf()),
        auth_mode: AuthMode::PersistentConfinedUi,
        auth: WebAuthConfig {
            persistent_confined_ui: Some(PersistentConfinedUiConfig {
                workspace_id: atelier_workspace_id,
                tenant_id,
                owner_principal_id: String::from("user-w"),
                proxy_auth_key_file: key_path,
                workspace_label: Some(String::from("Atelier Persistant W")),
                return_url: Some(String::from("https://hector.qa.k8s.home.arpa/workspaces")),
                model_profile_id: Some(String::from("c14-sovereign-default")),
                c14_relay_configured: true,
                allow_local_api_keys: false,
                max_clock_skew_secs: 300,
                data_workspace_id: Some(data_ws_b),
                data_workspace_slug: Some(String::from("ws-rh")),
                data_workspace_label: Some(String::from("Ressources Humaines")),
                allow_public_workspace_read: true,
            }),
            ..WebAuthConfig::default()
        },
        ..WebConfig::default()
    };
    let client_cfg = ClientConfig::new(daemon.socket_path.clone(), ClientKind::Gui, "1.0.0");
    let srv = RunningWebServer::start(cfg, client_cfg, WebServerOptions::default()).await;
    let http = plain_http_client();
    let now_ts = chrono::Utc::now().timestamp();

    let apply_v2 = |req: reqwest::RequestBuilder, data_ws: Uuid| -> reqwest::RequestBuilder {
        let sig = hex::encode(
            unleash_web::auth::aiguard_proxy::compute_aiguard_identity_hmac_v2(
                &hmac_key,
                tenant_id,
                "user-w",
                "Utilisateur W",
                atelier_workspace_id,
                4,
                now_ts,
                data_ws,
            )
            .as_ref(),
        );
        req.header("x-aiguard-tenant-id", tenant_id.to_string())
            .header("x-aiguard-owner-principal", "user-w")
            .header("x-aiguard-owner-display-name", "Utilisateur W")
            .header("x-aiguard-workspace-id", atelier_workspace_id.to_string())
            .header("x-aiguard-data-workspace-id", data_ws.to_string())
            .header("x-aiguard-generation", "4")
            .header("x-aiguard-auth-ts", now_ts.to_string())
            .header("x-aiguard-auth-sig", sig)
    };

    // 1. Valid signed X-AIGuard-Data-Workspace-Id == AIGUARD_DATA_WORKSPACE_ID (B) -> 200 OK
    let ok_status = apply_v2(
        http.get(format!("http://{}{base_path}/api/v1/auth/status", srv.addr)),
        data_ws_b,
    )
    .send()
    .await
    .expect("ok status");
    assert_eq!(ok_status.status().as_u16(), 200);
    let body: Value = recv_json(ok_status).await;
    let scope = body
        .get("data_workspace_scope")
        .expect("data_workspace_scope");
    assert_eq!(scope.get("slug").and_then(Value::as_str), Some("ws-rh"));
    assert_eq!(
        scope.get("label").and_then(Value::as_str),
        Some("Ressources Humaines")
    );
    assert_eq!(
        scope
            .get("allow_public_workspace_read")
            .and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(scope.get("confined").and_then(Value::as_bool), Some(true));

    // 2. X-AIGuard-Data-Workspace-Id == D != AIGUARD_DATA_WORKSPACE_ID (B) -> HTTP 403 Forbidden!
    let mismatch_status = apply_v2(
        http.get(format!("http://{}{base_path}/api/v1/auth/status", srv.addr)),
        data_ws_d,
    )
    .send()
    .await
    .expect("mismatch status");
    assert_eq!(
        mismatch_status.status().as_u16(),
        403,
        "divergent X-AIGuard-Data-Workspace-Id MUST return HTTP 403 Forbidden"
    );

    // 3. Missing X-AIGuard-Data-Workspace-Id (v1-signed without header) -> HTTP 403 Forbidden!
    let missing_hdr = apply_aiguard_headers(
        http.get(format!("http://{}{base_path}/api/v1/auth/status", srv.addr)),
        &hmac_key,
        tenant_id,
        "user-w",
        "Utilisateur W",
        atelier_workspace_id,
        4,
        now_ts,
    )
    .send()
    .await
    .expect("missing data ws header");
    assert_eq!(
        missing_hdr.status().as_u16(),
        403,
        "missing X-AIGuard-Data-Workspace-Id MUST fail closed with HTTP 403 Forbidden"
    );

    srv.shutdown().await;
}

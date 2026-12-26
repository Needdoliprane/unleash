// SPDX-License-Identifier: Apache-2.0
//! Extension M56 — Confinement proxy AI-Guard v2 (`aiguard.ui_proxy.identity.v2`),
//! rejet fail-closed des mutations/SSE cross-workspace et tolérance anti-rejeu temporel.

#![forbid(unsafe_code)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

mod common;

use std::os::unix::fs::PermissionsExt as _;

use serde_json::{Value, json};
use unleash_client::ClientConfig;
use unleash_domain::StreamId;
use unleash_protocol::ClientKind;
use unleash_testkit::local_test_dir;
use unleash_web::auth::aiguard_proxy::compute_aiguard_identity_hmac_v2;
use unleash_web::{
    AuthMode, PersistentConfinedUiConfig, WebAuthConfig, WebConfig, WebServerOptions,
};
use uuid::Uuid;

use common::{FixtureDaemon, RunningWebServer, plain_http_client, recv_json, with_json};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m56_ext_confined_proxy_v2_blocks_cross_workspace_mutations_sse_tamper_and_clock_skew() {
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x5600_0001));
    let dir = local_test_dir("m56-ext-proxy-v2").expect("temp dir");
    let key_path = dir.path().join("proxy-hmac.key");
    let hmac_key = [0x6b_u8; 32];
    std::fs::write(&key_path, hex::encode(hmac_key)).expect("write hmac key");
    std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600)).expect("chmod");

    let tenant_id = Uuid::from_u128(0xaaaa_1111_2222_4333_8444_5555_6666_7777);
    let atelier_id = Uuid::from_u128(0xbbbb_1111_2222_4333_8444_5555_6666_7777);
    let ws_finance = Uuid::from_u128(0xcccc_1111_2222_4333_8444_5555_6666_7777);
    let ws_rh_other = Uuid::from_u128(0xdddd_1111_2222_4333_8444_5555_6666_7777);
    let base_path = format!("/ui-proxy/workspaces/{atelier_id}");

    let cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        base_path: Some(base_path.clone()),
        auth_mode: AuthMode::PersistentConfinedUi,
        auth: WebAuthConfig {
            persistent_confined_ui: Some(PersistentConfinedUiConfig {
                tenant_id,
                owner_principal_id: String::from("elodie.martin"),
                workspace_id: atelier_id,
                proxy_auth_key_file: key_path,
                workspace_label: Some(String::from("Atelier Finance Astérive")),
                return_url: Some(String::from("https://hector.qa.k8s.home.arpa/workspaces")),
                model_profile_id: Some(String::from("c14-sovereign-default")),
                c14_relay_configured: true,
                allow_local_api_keys: false,
                max_clock_skew_secs: 60,
                data_workspace_id: Some(ws_finance),
                data_workspace_slug: Some(String::from("ws-finance")),
                data_workspace_label: Some(String::from("Direction Financière")),
                allow_public_workspace_read: false,
            }),
            ..WebAuthConfig::default()
        },
        ..WebConfig::default()
    };

    let client_cfg = ClientConfig::new(daemon.socket_path.clone(), ClientKind::Gui, "1.0.0");
    let srv = RunningWebServer::start(cfg, client_cfg, WebServerOptions::default()).await;
    let http = plain_http_client();
    let origin = format!("http://{}", srv.addr);
    let now_ts = chrono::Utc::now().timestamp();

    let sign_v2 = |data_ws: Uuid, ts: i64, owner: &str| -> String {
        hex::encode(
            compute_aiguard_identity_hmac_v2(
                &hmac_key,
                tenant_id,
                owner,
                "Élodie Martin",
                atelier_id,
                9,
                ts,
                data_ws,
            )
            .as_ref(),
        )
    };

    let apply_headers = |req: reqwest::RequestBuilder,
                         data_ws: Uuid,
                         ts: i64,
                         sig: String|
     -> reqwest::RequestBuilder {
        req.header("x-aiguard-tenant-id", tenant_id.to_string())
            .header("x-aiguard-owner-principal", "elodie.martin")
            .header("x-aiguard-owner-display-name", "Élodie Martin")
            .header("x-aiguard-workspace-id", atelier_id.to_string())
            .header("x-aiguard-data-workspace-id", data_ws.to_string())
            .header("x-aiguard-generation", "9")
            .header("x-aiguard-auth-ts", ts.to_string())
            .header("x-aiguard-auth-sig", sig)
    };

    // 1. Valid v2 identity -> 200 OK, strict confined scope (allow_public_workspace_read=false)
    let ok_sig = sign_v2(ws_finance, now_ts, "elodie.martin");
    let status_resp = apply_headers(
        http.get(format!("{origin}{base_path}/api/v1/auth/status")),
        ws_finance,
        now_ts,
        ok_sig.clone(),
    )
    .send()
    .await
    .expect("status");
    assert_eq!(status_resp.status().as_u16(), 200);
    let status_json: Value = recv_json(status_resp).await;
    let csrf = status_json["csrf_token"].as_str().expect("csrf").to_owned();
    assert_eq!(status_json["data_workspace_scope"]["confined"], json!(true));
    assert_eq!(
        status_json["data_workspace_scope"]["allow_public_workspace_read"],
        json!(false)
    );
    assert_eq!(
        status_json["data_workspace_scope"]["label"],
        json!("Direction Financière")
    );

    // 2. Cross-workspace command signed for ws_rh_other -> HTTP 403 & 0 command forwarded!
    let other_sig = sign_v2(ws_rh_other, now_ts, "elodie.martin");
    let cross_cmd = with_json(
        apply_headers(
            http.post(format!("{origin}{base_path}/api/v1/command/CreateProject"))
                .header("origin", &origin)
                .header("sec-fetch-site", "same-origin")
                .header("x-unleash-csrf", &csrf),
            ws_rh_other,
            now_ts,
            other_sig.clone(),
        ),
        &json!({ "project_id": null, "payload": { "name": "Cross-WS Forbidden" } }),
    )
    .send()
    .await
    .expect("cross cmd");
    assert_eq!(cross_cmd.status().as_u16(), 403);

    // 3. Valid signature for ws_finance replayed with tampered X-AIGuard-Data-Workspace-Id header -> 401 Unauthorized (HMAC mismatch)!
    let tampered_hdr = apply_headers(
        http.get(format!("{origin}{base_path}/api/v1/auth/status")),
        ws_rh_other,
        now_ts,
        ok_sig.clone(),
    )
    .send()
    .await
    .expect("tampered hdr");
    assert_eq!(
        tampered_hdr.status().as_u16(),
        401,
        "tampered X-AIGuard-Data-Workspace-Id breaking HMAC v2 MUST return 401 Unauthorized"
    );

    // 4. Cross-workspace SSE stream -> HTTP 403 before stream opens!
    let cross_sse = apply_headers(
        http.get(format!("{origin}{base_path}/api/v1/events")),
        ws_rh_other,
        now_ts,
        other_sig,
    )
    .send()
    .await
    .expect("cross sse");
    assert_eq!(cross_sse.status().as_u16(), 403);

    // 5. Expired timestamp (beyond max_clock_skew_secs = 60s) -> HTTP 403!
    let stale_ts = now_ts - 600;
    let stale_sig = sign_v2(ws_finance, stale_ts, "elodie.martin");
    let stale_resp = apply_headers(
        http.get(format!("{origin}{base_path}/api/v1/auth/status")),
        ws_finance,
        stale_ts,
        stale_sig,
    )
    .send()
    .await
    .expect("stale ts");
    assert!(
        matches!(stale_resp.status().as_u16(), 401 | 403),
        "stale timestamp must be rejected, got {}",
        stale_resp.status()
    );

    // 6. RBH-003: PersistentConfinedUi MUST enforce workspace_slug payload & project isolation!
    let forged_payload_ws = with_json(
        apply_headers(
            http.post(format!("{origin}{base_path}/api/v1/query/GetDaemonStatus"))
                .header("origin", &origin)
                .header("sec-fetch-site", "same-origin")
                .header("x-unleash-csrf", &csrf),
            ws_finance,
            now_ts,
            ok_sig.clone(),
        ),
        &json!({ "project_id": null, "payload": { "workspace_slug": "ws-rh" } }),
    )
    .send()
    .await
    .expect("forged payload ws");
    assert_eq!(
        forged_payload_ws.status().as_u16(),
        403,
        "RBH-003: PersistentConfinedUi MUST reject forged workspace_slug in JSON payload with 403"
    );

    // 7. Zero commands must have reached daemon after all rejected adversarial calls!
    assert!(
        daemon
            .state
            .lock()
            .expect("lock")
            .received_commands
            .is_empty(),
        "0 command must reach daemon on rejected confined-proxy requests"
    );

    // 8. RBH-003: Create a project inside confined ws-finance (no X-Unleash-Workspace header needed)
    //    and verify foreign unknown project_id returns 403 while owned project succeeds 200!
    let owned_pid = Uuid::new_v4();
    let foreign_pid = Uuid::new_v4();
    let create_ok = with_json(
        apply_headers(
            http.post(format!("{origin}{base_path}/api/v1/command/CreateProject"))
                .header("origin", &origin)
                .header("sec-fetch-site", "same-origin")
                .header("x-unleash-csrf", &csrf),
            ws_finance,
            now_ts,
            ok_sig.clone(),
        ),
        &json!({
            "command_id": Uuid::new_v4(),
            "aggregate_id": owned_pid,
            "project_id": owned_pid,
            "expected_revision": 0,
            "payload": { "name": "Projet Confiné Finance" }
        }),
    )
    .send()
    .await
    .expect("create confined project");
    assert_eq!(create_ok.status().as_u16(), 200);

    let get_owned = with_json(
        apply_headers(
            http.post(format!("{origin}{base_path}/api/v1/query/GetProject"))
                .header("origin", &origin)
                .header("sec-fetch-site", "same-origin")
                .header("x-unleash-csrf", &csrf),
            ws_finance,
            now_ts,
            ok_sig.clone(),
        ),
        &json!({ "project_id": owned_pid, "payload": {} }),
    )
    .send()
    .await
    .expect("get owned");
    assert_eq!(get_owned.status().as_u16(), 200);

    let get_foreign = with_json(
        apply_headers(
            http.post(format!("{origin}{base_path}/api/v1/query/GetProject"))
                .header("origin", &origin)
                .header("sec-fetch-site", "same-origin")
                .header("x-unleash-csrf", &csrf),
            ws_finance,
            now_ts,
            ok_sig,
        ),
        &json!({ "project_id": foreign_pid, "payload": {} }),
    )
    .send()
    .await
    .expect("get foreign");
    assert_eq!(
        get_foreign.status().as_u16(),
        403,
        "RBH-003: PersistentConfinedUi MUST deny access to projects outside confined workspace"
    );

    srv.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m56_ext_confined_proxy_without_slug_still_enforces_workspace_guards() {
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x5600_0002));
    let dir = local_test_dir("m56-ext-proxy-id-only").expect("temp dir");
    let key_path = dir.path().join("proxy-hmac.key");
    let hmac_key = [0x7c_u8; 32];
    std::fs::write(&key_path, hex::encode(hmac_key)).expect("write hmac key");
    std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600)).expect("chmod");

    let tenant_id = Uuid::from_u128(0xaaaa_2222_3333_4444_8555_6666_7777_8888);
    let atelier_id = Uuid::from_u128(0xbbbb_2222_3333_4444_8555_6666_7777_8888);
    let ws_finance = Uuid::from_u128(0xcccc_2222_3333_4444_8555_6666_7777_8888);
    let base_path = format!("/ui-proxy/workspaces/{atelier_id}");

    // IMPORTANT-1: data_workspace_id set WITHOUT data_workspace_slug MUST still activate RBH-002/003 guards!
    let cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        base_path: Some(base_path.clone()),
        auth_mode: AuthMode::PersistentConfinedUi,
        auth: WebAuthConfig {
            persistent_confined_ui: Some(PersistentConfinedUiConfig {
                tenant_id,
                owner_principal_id: String::from("elodie.martin"),
                workspace_id: atelier_id,
                proxy_auth_key_file: key_path,
                workspace_label: Some(String::from("Atelier Confiné UUID")),
                return_url: Some(String::from("https://hector.qa.k8s.home.arpa/workspaces")),
                model_profile_id: Some(String::from("c14-sovereign-default")),
                c14_relay_configured: true,
                allow_local_api_keys: false,
                max_clock_skew_secs: 60,
                data_workspace_id: Some(ws_finance),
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
    let origin = format!("http://{}", srv.addr);
    let now_ts = chrono::Utc::now().timestamp();
    let sig = hex::encode(
        compute_aiguard_identity_hmac_v2(
            &hmac_key,
            tenant_id,
            "elodie.martin",
            "Élodie Martin",
            atelier_id,
            1,
            now_ts,
            ws_finance,
        )
        .as_ref(),
    );
    let apply_headers = |req: reqwest::RequestBuilder| -> reqwest::RequestBuilder {
        req.header("x-aiguard-tenant-id", tenant_id.to_string())
            .header("x-aiguard-owner-principal", "elodie.martin")
            .header("x-aiguard-owner-display-name", "Élodie Martin")
            .header("x-aiguard-workspace-id", atelier_id.to_string())
            .header("x-aiguard-data-workspace-id", ws_finance.to_string())
            .header("x-aiguard-generation", "1")
            .header("x-aiguard-auth-ts", now_ts.to_string())
            .header("x-aiguard-auth-sig", sig.clone())
    };

    let status_json: Value = recv_json(
        apply_headers(http.get(format!("{origin}{base_path}/api/v1/auth/status")))
            .send()
            .await
            .expect("status"),
    )
    .await;
    let csrf = status_json["csrf_token"].as_str().expect("csrf").to_owned();
    assert_eq!(status_json["data_workspace_scope"]["confined"], json!(true));
    assert_eq!(
        status_json["data_workspace_scope"]["slug"],
        json!(ws_finance.to_string())
    );

    // Foreign project MUST be rejected 403 even without data_workspace_slug!
    let foreign_pid = Uuid::new_v4();
    let denied = with_json(
        apply_headers(
            http.post(format!("{origin}{base_path}/api/v1/query/GetProject"))
                .header("origin", &origin)
                .header("sec-fetch-site", "same-origin")
                .header("x-unleash-csrf", &csrf),
        ),
        &json!({ "project_id": foreign_pid, "payload": {} }),
    )
    .send()
    .await
    .expect("foreign get project");
    assert_eq!(denied.status().as_u16(), 403);

    // Forged workspace_slug in payload MUST also be rejected 403!
    let forged = with_json(
        apply_headers(
            http.post(format!("{origin}{base_path}/api/v1/query/GetDaemonStatus"))
                .header("origin", &origin)
                .header("sec-fetch-site", "same-origin")
                .header("x-unleash-csrf", &csrf),
        ),
        &json!({ "project_id": null, "payload": { "workspace_slug": "ws-rh" } }),
    )
    .send()
    .await
    .expect("forged ws");
    assert_eq!(forged.status().as_u16(), 403);

    srv.shutdown().await;
}

// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration de parité des 200 opérations `PAR-*`, 4 opérations interdites (`403`),
//! opérations inconnues (`404`), discordance Query/Command (`400`), rejet `actor_ref`, plafond
//! `1 MiB` (`413`), neutralisation Markdown AST et compatibilité TOML (`ADR-27`, `REQ-UI-012`, `REQ-UI-014`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

mod common;

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use unleash_domain::{CommandId, StreamId};
use unleash_gui_core::{
    GuiCommandInput, GuiMarkdownInput, GuiQueryInput, MAX_GUI_PAYLOAD_BYTES, MarkdownDocumentAst,
    exposed_gui_operations, exposed_gui_parity_groups,
};
use unleash_protocol::{CommandReceipt, OperationKind, OperationName, QueryResponse, ReceiptState};
use unleash_web::{
    AuthMode, LOCAL_SESSION_COOKIE_NAME, WebAuthStatus, WebConfig, WebServerOptions,
};
use uuid::Uuid;

use common::{
    FixtureDaemon, RunningWebServer, extract_set_cookie_pair, plain_http_client, recv_json,
    with_json,
};

// T-ADR27-PARITY-001 / REQ-UI-012 / REQ-UI-014
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_adr27_200_operations_58_parity_groups_forbidden_unknown_limits_and_markdown() {
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x2700_1001));
    let cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        auth_mode: AuthMode::None,
        ..WebConfig::default()
    };
    let server =
        RunningWebServer::start(cfg, daemon.client_config(), WebServerOptions::default()).await;
    let base = format!("http://{}", server.addr);
    let client = plain_http_client();

    // 1. Authentification locale automatique en mode `none` loopback
    let status_resp = client
        .get(format!("{base}/api/v1/auth/status"))
        .send()
        .await
        .expect("GET auth/status");
    assert_eq!(status_resp.status(), 200);
    let (session_tok, raw_cookie) =
        extract_set_cookie_pair(&status_resp, LOCAL_SESSION_COOKIE_NAME)
            .expect("cookie session local émis");
    assert!(raw_cookie.contains("HttpOnly"));
    assert!(raw_cookie.contains("SameSite=Strict"));
    assert!(raw_cookie.contains("Path=/"));

    let status: WebAuthStatus = recv_json(status_resp).await;
    assert_eq!(status.auth_mode, AuthMode::None);
    assert!(status.authenticated);
    assert_eq!(status.actor_label.as_deref(), Some("local:none"));
    assert!(!status.unauthenticated_remote_warning);
    assert!(!status.remote_mode);
    assert!(status.secure_context_required_for_clipboard);
    assert!(!status.capabilities.secret_write_only);
    assert!(!status.capabilities.remote_oauth);
    let csrf = status.csrf_token.expect("csrf_token présent");
    let cookie_header = format!("{LOCAL_SESSION_COOKIE_NAME}={session_tok}");

    // 2. GET /api/v1/operations retourne exactement les 200 opérations et couvre les 58 groupes PAR-*
    let ops_resp = client
        .get(format!("{base}/api/v1/operations"))
        .header("cookie", &cookie_header)
        .send()
        .await
        .expect("GET operations");
    assert_eq!(ops_resp.status(), 200);
    let returned_ops: Vec<String> = recv_json(ops_resp).await;
    assert_eq!(returned_ops.len(), 200);

    let expected_ops = exposed_gui_operations();
    assert_eq!(expected_ops.len(), 200);
    assert_eq!(exposed_gui_parity_groups().len(), 58);

    let returned_set: BTreeSet<String> = returned_ops.iter().cloned().collect();
    let expected_set: BTreeSet<String> =
        expected_ops.iter().map(|o| o.as_str().to_owned()).collect();
    assert_eq!(returned_set, expected_set);

    // 3. Exécution réelle des 200 opérations exposées (Query et Command) via unleash-web -> UDS daemon
    let mut query_count = 0usize;
    let mut command_count = 0usize;
    let mut stream_count = 0usize;

    for (idx, op) in expected_ops.iter().enumerate() {
        match op.kind() {
            OperationKind::Query => {
                let input = GuiQueryInput {
                    project_id: None,
                    payload: Map::new(),
                };
                let resp = with_json(
                    client
                        .post(format!("{base}/api/v1/query/{}", op.as_str()))
                        .header("cookie", &cookie_header)
                        .header("origin", &base)
                        .header("sec-fetch-site", "same-origin")
                        .header("x-unleash-csrf", &csrf),
                    &input,
                )
                .send()
                .await
                .expect("POST query");
                assert_eq!(
                    resp.status(),
                    200,
                    "Query {} doit réussir via unleash-web",
                    op.as_str()
                );
                let qr: QueryResponse = recv_json(resp).await;
                assert_eq!(qr.result["query_type"], op.as_str());
                query_count += 1;
            }
            OperationKind::Command => {
                let input = GuiCommandInput {
                    project_id: None,
                    aggregate_id: Uuid::from_u128(0xAA00_0000 + idx as u128),
                    expected_revision: 0,
                    command_id: CommandId::from_u128(0xCC00_0000 + idx as u128),
                    payload: Map::new(),
                };
                let resp = with_json(
                    client
                        .post(format!("{base}/api/v1/command/{}", op.as_str()))
                        .header("cookie", &cookie_header)
                        .header("origin", &base)
                        .header("sec-fetch-site", "same-origin")
                        .header("x-unleash-csrf", &csrf),
                    &input,
                )
                .send()
                .await
                .expect("POST command");
                assert_eq!(
                    resp.status(),
                    200,
                    "Command {} doit réussir via unleash-web",
                    op.as_str()
                );
                let receipt: CommandReceipt = recv_json(resp).await;
                assert_eq!(receipt.state, ReceiptState::Accepted);
                command_count += 1;
            }
            OperationKind::Stream => {
                stream_count += 1;
            }
            other => panic!("OperationKind inattendu : {other:?}"),
        }
    }
    assert_eq!(query_count + command_count + stream_count, 200);
    assert!(query_count > 0 && command_count > 0 && stream_count == 1);
    {
        let st = daemon.state.lock().expect("lock daemon");
        assert_eq!(st.received_queries.len(), query_count);
        assert_eq!(st.received_commands.len(), command_count);
        assert!(
            st.received_commands.iter().all(|c| c.actor_ref.is_none()),
            "actor_ref ne doit jamais être transmis par unleash-web"
        );
    }

    // 4. Les 4 opérations interdites sont refusées en 403
    for forbidden in [
        OperationName::Hello,
        OperationName::RecordClaim,
        OperationName::RecordObservation,
        OperationName::RecordJudgment,
    ] {
        let q_resp = with_json(
            client
                .post(format!("{base}/api/v1/query/{}", forbidden.as_str()))
                .header("cookie", &cookie_header)
                .header("origin", &base)
                .header("x-unleash-csrf", &csrf),
            &json!({ "project_id": null, "payload": {} }),
        )
        .send()
        .await
        .expect("POST forbidden query");
        assert_eq!(
            q_resp.status(),
            403,
            "{} doit retourner 403",
            forbidden.as_str()
        );

        let c_resp = with_json(
            client
                .post(format!("{base}/api/v1/command/{}", forbidden.as_str()))
                .header("cookie", &cookie_header)
                .header("origin", &base)
                .header("x-unleash-csrf", &csrf),
            &json!({
                "project_id": null,
                "aggregate_id": Uuid::from_u128(1),
                "expected_revision": 0,
                "command_id": CommandId::from_u128(1),
                "payload": {}
            }),
        )
        .send()
        .await
        .expect("POST forbidden command");
        assert_eq!(
            c_resp.status(),
            403,
            "{} doit retourner 403",
            forbidden.as_str()
        );
    }

    // 5. Opérations ou routes inconnues -> 404
    for unknown_url in [
        format!("{base}/api/v1/query/GenericAdminProxy"),
        format!("{base}/api/v1/command/DropDatabase"),
        format!("{base}/api/v1/unknown-route"),
    ] {
        let resp = with_json(
            client
                .post(&unknown_url)
                .header("cookie", &cookie_header)
                .header("origin", &base)
                .header("x-unleash-csrf", &csrf),
            &json!({}),
        )
        .send()
        .await
        .expect("POST unknown");
        assert_eq!(resp.status(), 404, "{unknown_url} doit retourner 404");
    }

    // 6. Discordance Query/Command -> 400
    let mismatch_q = with_json(
        client
            .post(format!("{base}/api/v1/query/CreateProject"))
            .header("cookie", &cookie_header)
            .header("origin", &base)
            .header("x-unleash-csrf", &csrf),
        &json!({ "project_id": null, "payload": {} }),
    )
    .send()
    .await
    .expect("mismatch query");
    assert_eq!(mismatch_q.status(), 400);

    let mismatch_c = with_json(
        client
            .post(format!("{base}/api/v1/command/GetDaemonStatus"))
            .header("cookie", &cookie_header)
            .header("origin", &base)
            .header("x-unleash-csrf", &csrf),
        &json!({
            "project_id": null,
            "aggregate_id": Uuid::from_u128(2),
            "expected_revision": 0,
            "command_id": CommandId::from_u128(2),
            "payload": {}
        }),
    )
    .send()
    .await
    .expect("mismatch command");
    assert_eq!(mismatch_c.status(), 400);

    // 7. Rejet actor_ref -> 400
    let forged_actor = with_json(
        client
            .post(format!("{base}/api/v1/query/GetDaemonStatus"))
            .header("cookie", &cookie_header)
            .header("origin", &base)
            .header("x-unleash-csrf", &csrf),
        &json!({ "project_id": null, "payload": { "actor_ref": "root:spoof" } }),
    )
    .send()
    .await
    .expect("forged actor_ref");
    assert_eq!(forged_actor.status(), 400);

    // 8. Rejet corps > 1 MiB avec Content-Length -> 413 dès la réception des en-têtes
    // (sans envoyer 1 MiB dans une socket déjà fermée, ce qui déclencherait un TCP RST).
    {
        let declared_len = MAX_GUI_PAYLOAD_BYTES + 256;
        let mut raw = TcpStream::connect(server.addr).await.expect("tcp connect");
        let headers = format!(
            "POST /api/v1/query/GetDaemonStatus HTTP/1.1\r\n\
             Host: {}\r\n\
             Origin: {base}\r\n\
             Cookie: {cookie_header}\r\n\
             X-Unleash-CSRF: {csrf}\r\n\
             Content-Type: application/json\r\n\
             Content-Length: {declared_len}\r\n\
             Connection: close\r\n\r\n",
            server.addr,
        );
        raw.write_all(headers.as_bytes()).await.expect("write hdrs");
        let mut resp_text = String::new();
        raw.read_to_string(&mut resp_text)
            .await
            .expect("read 413 response");
        assert!(
            resp_text.starts_with("HTTP/1.1 413"),
            "corps > 1 MiB avec Content-Length doit renvoyer 413, reçu : {resp_text}"
        );
    }

    // 8b. Rejet corps > 1 MiB en Transfer-Encoding: chunked SANS Content-Length -> 413 (m-5)
    {
        let raw = TcpStream::connect(server.addr).await.expect("tcp connect");
        let (mut rd, mut wr) = raw.into_split();
        let headers = format!(
            "POST /api/v1/query/GetDaemonStatus HTTP/1.1\r\n\
             Host: {}\r\n\
             Origin: {base}\r\n\
             Cookie: {cookie_header}\r\n\
             X-Unleash-CSRF: {csrf}\r\n\
             Content-Type: application/json\r\n\
             Transfer-Encoding: chunked\r\n\
             Connection: close\r\n\r\n",
            server.addr
        );
        let write_task = async move {
            if wr.write_all(headers.as_bytes()).await.is_err() {
                return;
            }
            let chunk_size = 64 * 1024;
            let chunk_payload = vec![b'a'; chunk_size];
            let chunk_hdr = format!("{chunk_size:x}\r\n");
            // Envoyer exactement 17 chunks (1088 KiB > 1 MiB) ; le serveur répond 413 dès le 17e.
            for _ in 0..17 {
                if wr.write_all(chunk_hdr.as_bytes()).await.is_err()
                    || wr.write_all(&chunk_payload).await.is_err()
                    || wr.write_all(b"\r\n").await.is_err()
                {
                    break;
                }
            }
        };
        let read_task = async move {
            let mut resp_text = String::new();
            let _ = rd.read_to_string(&mut resp_text).await;
            resp_text
        };
        let ((), resp_text) = tokio::join!(write_task, read_task);
        assert!(
            resp_text.starts_with("HTTP/1.1 413"),
            "corps chunked > 1 MiB sans Content-Length doit renvoyer 413, reçu : {resp_text}"
        );
    }

    // 9. POST /api/v1/markdown neutralise XSS / HTML / SVG / javascript:
    let md_resp = with_json(
        client
            .post(format!("{base}/api/v1/markdown"))
            .header("cookie", &cookie_header)
            .header("origin", &base)
            .header("x-unleash-csrf", &csrf),
        &GuiMarkdownInput {
            markdown: String::from(
                "# Titre\n\n<script>alert(1)</script>\n\n<svg onload=\"x()\"></svg>\n\n[X](javascript:alert(2)) [Ok](https://example.org)\n",
            ),
        },
    )
    .send()
    .await
    .expect("POST markdown");
    assert_eq!(md_resp.status(), 200);
    let ast: MarkdownDocumentAst = recv_json(md_resp).await;
    assert!(ast.blocked_raw_html_count >= 2);
    assert_eq!(ast.blocked_url_count, 1);
    let serialized = serde_json::to_string(&ast).expect("serialize ast");
    assert!(!serialized.contains("<script>"));
    assert!(!serialized.contains("javascript:"));

    server.shutdown().await;
}

// T-ADR27-TOML-001 : compatibilité exacte avec deploy/web/unleash-web.example.toml
#[test]
fn t_adr27_example_toml_parses_strictly_with_deny_unknown_fields() {
    let example_src =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/web/unleash-web.example.toml");
    let raw_toml = std::fs::read_to_string(&example_src).expect("read example toml");
    // Copier hors `.claude/worktrees/` pour respecter INV-046 lors du chargement produit.
    let dir = unleash_testkit::local_test_dir("web-example-toml").expect("local temp dir");
    let example_path = dir.path().join("unleash-web.example.toml");
    std::fs::write(&example_path, &raw_toml).expect("copy example toml");

    let cfg = WebConfig::load_from_file(&example_path)
        .expect("deploy/web/unleash-web.example.toml doit se charger strictement");
    assert_eq!(cfg.auth_mode, AuthMode::Oidc);
    assert_eq!(
        cfg.public_origin.as_deref(),
        Some("https://unleash.example.com")
    );
    assert!(!cfg.allow_unauthenticated_remote);
    assert!(!cfg.allow_insecure_http_remote);
    assert!(!cfg.allow_web_secret_write_only);
    assert_eq!(cfg.session_ttl_secs, 28_800);
    assert_eq!(cfg.session_idle_timeout_secs, 3_600);
    assert_eq!(cfg.max_concurrent_sse_per_session, 8);
    assert_eq!(cfg.max_concurrent_sse_global, 64);

    // Un champ inconnu dans `[web]` est strictement rejeté (`deny_unknown_fields`).
    let bad_toml = "[web]\nunknown_option = true\n";
    let bad_path = dir.path().join("bad.toml");
    std::fs::write(&bad_path, bad_toml).expect("write bad toml");
    assert!(WebConfig::load_from_file(&bad_path).is_err());

    let _: Value = json!({});
}

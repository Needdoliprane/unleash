// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration SSE `/api/v1/events`, reprise sur curseur (`stream_id`+`after_sequence` et
//! `Last-Event-ID`), `ResyncRequired`, plafonds multi-onglets `429`, libération sur fermeture/logout
//! et survie d'`unleashd` (`ADR-27`, `INV-032`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

mod common;

use std::time::Duration;

use serde_json::Map;
use unleash_client::UnleashClient;
use unleash_domain::{RequestId, StreamId};
use unleash_gui_core::GuiStreamNotification;
use unleash_protocol::{ProtocolVersion, QueryEnvelope};
use unleash_web::{
    AuthMode, LOCAL_SESSION_COOKIE_NAME, STRICT_CSP, WebAuthStatus, WebConfig, WebServerOptions,
};

use common::{
    FixtureDaemon, RunningWebServer, extract_set_cookie_pair, plain_http_client, recv_json,
};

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

fn parse_sse_notifications(raw: &str) -> Vec<(Option<String>, GuiStreamNotification)> {
    let mut out = Vec::new();
    for block in raw.split("\n\n") {
        let mut id = None;
        let mut data_lines = Vec::new();
        for line in block.lines() {
            if let Some(rest) = line.strip_prefix("id: ") {
                id = Some(rest.trim().to_owned());
            } else if let Some(rest) = line.strip_prefix("data: ") {
                data_lines.push(rest);
            }
        }
        if !data_lines.is_empty() {
            let joined = data_lines.join("\n");
            if let Ok(notif) = serde_json::from_str::<GuiStreamNotification>(&joined) {
                out.push((id, notif));
            }
        }
    }
    out
}

async fn open_local_session(client: &reqwest::Client, base: &str) -> (String, String) {
    let resp = client
        .get(format!("{base}/api/v1/auth/status"))
        .send()
        .await
        .expect("auth/status");
    assert_eq!(resp.status(), 200);
    let (tok, _) = extract_set_cookie_pair(&resp, LOCAL_SESSION_COOKIE_NAME).expect("cookie");
    let status: WebAuthStatus = recv_json(resp).await;
    (
        format!("{LOCAL_SESSION_COOKIE_NAME}={tok}"),
        status.csrf_token.expect("csrf"),
    )
}

// T-ADR27-SSE-001 : en-têtes SSE, SnapshotLoaded, Events, : keepalive, reprise curseur, Last-Event-ID et ResyncRequired
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_adr27_sse_headers_events_keepalive_resume_last_event_id_and_resync() {
    let active_stream = StreamId::from_u128(0x2700_3001);
    let daemon = FixtureDaemon::start(active_stream);
    let cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        auth_mode: AuthMode::None,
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
    let base = format!("http://{}", server.addr);
    let client = plain_http_client();
    let (cookie, csrf) = open_local_session(&client, &base).await;

    // 1. Abonnement initial : SnapshotLoaded + Events + : keepalive
    let mut sse = client
        .get(format!("{base}/api/v1/events?batch_limit=50"))
        .header("cookie", &cookie)
        .header("x-unleash-csrf", &csrf)
        .send()
        .await
        .expect("GET /api/v1/events");
    assert_eq!(sse.status(), 200);
    assert_eq!(
        sse.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("text/event-stream; charset=utf-8")
    );
    assert_eq!(
        sse.headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-cache, no-transform")
    );
    assert_eq!(
        sse.headers()
            .get("x-accel-buffering")
            .and_then(|v| v.to_str().ok()),
        Some("no")
    );
    assert_eq!(
        sse.headers()
            .get("content-security-policy")
            .and_then(|v| v.to_str().ok()),
        Some(STRICT_CSP)
    );

    let initial_buf = read_sse_until(
        &mut sse,
        |buf| {
            buf.contains("\"kind\":\"snapshot_loaded\"")
                && buf.contains("\"kind\":\"events\"")
                && buf.contains(": keepalive\n\n")
        },
        Duration::from_secs(4),
    )
    .await;
    assert!(
        initial_buf.contains(": keepalive\n\n"),
        "heartbeat manquant : {initial_buf}"
    );
    let frames = parse_sse_notifications(&initial_buf);
    assert!(
        matches!(
            frames.first(),
            Some((Some(id), GuiStreamNotification::SnapshotLoaded { resync_reason: None, .. }))
            if id.starts_with(&active_stream.to_string())
        ),
        "SnapshotLoaded initial attendu en premier, reçu : {frames:?}"
    );
    assert!(
        frames
            .iter()
            .any(|(_, n)| matches!(n, GuiStreamNotification::Events { .. })),
        "au moins un lot Events attendu"
    );
    drop(sse);

    // 2. Reprise par query params `stream_id` + `after_sequence` (sans snapshot redondant)
    let snapshots_before_resume = daemon.state.lock().expect("lock").snapshot_calls;
    let mut resume_q = client
        .get(format!(
            "{base}/api/v1/events?stream_id={active_stream}&after_sequence=10"
        ))
        .header("cookie", &cookie)
        .header("x-unleash-csrf", &csrf)
        .send()
        .await
        .expect("resume query");
    assert_eq!(resume_q.status(), 200);
    let resume_q_buf = read_sse_until(
        &mut resume_q,
        |buf| buf.contains("\"kind\":\"events\""),
        Duration::from_secs(3),
    )
    .await;
    let resume_q_frames = parse_sse_notifications(&resume_q_buf);
    assert!(
        resume_q_frames.iter().any(|(id, n)| matches!(
            n,
            GuiStreamNotification::Events { cursor, .. }
            if cursor.sequence.as_u64() >= 11 && id.as_deref() == Some(&format!("{active_stream}:{}", cursor.sequence.as_u64()))
        )),
        "événements repris après seq 10 attendus : {resume_q_frames:?}"
    );
    assert_eq!(
        daemon.state.lock().expect("lock").snapshot_calls,
        snapshots_before_resume,
        "reprise sur curseur valide ne doit pas refaire de GetStateSnapshot"
    );
    drop(resume_q);

    // 3. Reprise par en-tête `Last-Event-ID: <stream_id>:<sequence>`
    let mut resume_hdr = client
        .get(format!("{base}/api/v1/events"))
        .header("cookie", &cookie)
        .header("x-unleash-csrf", &csrf)
        .header("last-event-id", format!("{active_stream}:20"))
        .send()
        .await
        .expect("resume Last-Event-ID");
    assert_eq!(resume_hdr.status(), 200);
    let resume_hdr_buf = read_sse_until(
        &mut resume_hdr,
        |buf| buf.contains("\"kind\":\"events\""),
        Duration::from_secs(3),
    )
    .await;
    let resume_hdr_frames = parse_sse_notifications(&resume_hdr_buf);
    assert!(
        resume_hdr_frames.iter().any(|(_, n)| matches!(
            n,
            GuiStreamNotification::Events { cursor, .. } if cursor.sequence.as_u64() >= 21
        )),
        "événements repris après Last-Event-ID seq 20 attendus : {resume_hdr_frames:?}"
    );
    drop(resume_hdr);

    // 4. Curseur obsolète (`stale_stream`) -> daemon émet ResyncRequired -> SSE réémet SnapshotLoaded avec resync_reason
    let stale_stream = StreamId::from_u128(0xDEAD_BEEF);
    let mut resync_sse = client
        .get(format!(
            "{base}/api/v1/events?stream_id={stale_stream}&after_sequence=5"
        ))
        .header("cookie", &cookie)
        .header("x-unleash-csrf", &csrf)
        .send()
        .await
        .expect("resync sse");
    assert_eq!(resync_sse.status(), 200);
    let resync_buf = read_sse_until(
        &mut resync_sse,
        |buf| buf.contains("\"resync_reason\":\"stale_stream_id\""),
        Duration::from_secs(3),
    )
    .await;
    let resync_frames = parse_sse_notifications(&resync_buf);
    assert!(
        resync_frames.iter().any(|(_, n)| matches!(
            n,
            GuiStreamNotification::SnapshotLoaded {
                resync_reason: Some(reason),
                watermark,
                ..
            } if reason == "stale_stream_id" && watermark.stream_id == active_stream
        )),
        "SnapshotLoaded avec resync_reason='stale_stream_id' attendu : {resync_frames:?}"
    );
    drop(resync_sse);

    server.shutdown().await;
}

// T-ADR27-SSE-002 / INV-032 : multi-onglets, plafonds 429, libération sur fermeture/logout et survie daemon
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_adr27_sse_multi_tab_quotas_logout_cleanup_and_daemon_survival() {
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x2700_3002));
    let cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        auth_mode: AuthMode::None,
        max_concurrent_sse_per_session: 2,
        max_concurrent_sse_global: 3,
        ..WebConfig::default()
    };
    let server = RunningWebServer::start(
        cfg,
        daemon.client_config(),
        WebServerOptions {
            heartbeat_interval: Duration::from_millis(100),
            ..WebServerOptions::default()
        },
    )
    .await;
    let base = format!("http://{}", server.addr);
    let client = plain_http_client();

    let (cookie_a, csrf_a) = open_local_session(&client, &base).await;
    let (cookie_b, csrf_b) = open_local_session(&client, &base).await;

    // Session A : 2 onglets autorisés, 3e -> 429
    let mut a1 = client
        .get(format!("{base}/api/v1/events"))
        .header("cookie", &cookie_a)
        .header("x-unleash-csrf", &csrf_a)
        .send()
        .await
        .expect("a1");
    assert_eq!(a1.status(), 200);
    let _ = read_sse_until(
        &mut a1,
        |b| b.contains("snapshot_loaded"),
        Duration::from_secs(2),
    )
    .await;

    let mut a2 = client
        .get(format!("{base}/api/v1/events"))
        .header("cookie", &cookie_a)
        .header("x-unleash-csrf", &csrf_a)
        .send()
        .await
        .expect("a2");
    assert_eq!(a2.status(), 200);
    let _ = read_sse_until(
        &mut a2,
        |b| b.contains("snapshot_loaded"),
        Duration::from_secs(2),
    )
    .await;

    let a3 = client
        .get(format!("{base}/api/v1/events"))
        .header("cookie", &cookie_a)
        .header("x-unleash-csrf", &csrf_a)
        .send()
        .await
        .expect("a3");
    assert_eq!(
        a3.status(),
        429,
        "plafond par session = 2 doit retourner 429"
    );

    // Session B : 1er onglet autorisé (global = 3), 2e -> 429 (plafond global = 3)
    let mut b1 = client
        .get(format!("{base}/api/v1/events"))
        .header("cookie", &cookie_b)
        .header("x-unleash-csrf", &csrf_b)
        .send()
        .await
        .expect("b1");
    assert_eq!(b1.status(), 200);
    let _ = read_sse_until(
        &mut b1,
        |b| b.contains("snapshot_loaded"),
        Duration::from_secs(2),
    )
    .await;

    let b2_blocked = client
        .get(format!("{base}/api/v1/events"))
        .header("cookie", &cookie_b)
        .header("x-unleash-csrf", &csrf_b)
        .send()
        .await
        .expect("b2 blocked");
    assert_eq!(
        b2_blocked.status(),
        429,
        "plafond global = 3 doit retourner 429"
    );

    // Logout sur Session A annule immédiatement ses 2 flux SSE et libère le quota global
    let logout_a = client
        .post(format!("{base}/api/v1/auth/logout"))
        .header("origin", &base)
        .header("cookie", &cookie_a)
        .header("x-unleash-csrf", &csrf_a)
        .send()
        .await
        .expect("logout A");
    assert_eq!(logout_a.status(), 200);

    // Attendre la purge immédiate des 2 flux de Session A
    let mut released = false;
    for _ in 0..20 {
        let (total, _) = server.control.presentation_core().active_stream_counts();
        if total == 1 {
            released = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        released,
        "les flux SSE de Session A doivent être libérés dès le logout"
    );
    drop(a1);
    drop(a2);

    // Session B peut immédiatement ouvrir son 2e onglet
    let mut b2_ok = client
        .get(format!("{base}/api/v1/events"))
        .header("cookie", &cookie_b)
        .header("x-unleash-csrf", &csrf_b)
        .send()
        .await
        .expect("b2 ok");
    assert_eq!(b2_ok.status(), 200);
    let _ = read_sse_until(
        &mut b2_ok,
        |b| b.contains("snapshot_loaded"),
        Duration::from_secs(2),
    )
    .await;

    // Fermeture des flux B puis arrêt complet de unleash-web
    drop(b1);
    drop(b2_ok);
    server.shutdown().await;

    // INV-032 : le daemon UDS survit à la déconnexion de tous les clients et à l'arrêt de unleash-web
    let mut direct_client = UnleashClient::connect(daemon.client_config())
        .await
        .expect("daemon UDS doit rester joignable après arrêt de unleash-web");
    let status = direct_client
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0x9999),
            query_type: String::from("GetDaemonStatus"),
            project_id: None,
            payload: Map::new(),
        })
        .await
        .expect("GetDaemonStatus direct après arrêt unleash-web");
    assert_eq!(status.result["mode"], "ready");
}

// Régression : un SSE interrompu pendant l'initialisation par un logout concurrent doit renvoyer 401 (jamais 500).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_adr27_sse_cancelled_during_init_by_logout_returns_401_not_500() {
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x2700_3003));
    daemon.state.lock().expect("lock").snapshot_delay = Some(Duration::from_millis(160));
    let cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        auth_mode: AuthMode::None,
        ..WebConfig::default()
    };
    let server =
        RunningWebServer::start(cfg, daemon.client_config(), WebServerOptions::default()).await;
    let base = format!("http://{}", server.addr);
    let client = plain_http_client();
    let (cookie, csrf) = open_local_session(&client, &base).await;

    let sse_client = client.clone();
    let sse_base = base.clone();
    let sse_cookie = cookie.clone();
    let sse_csrf = csrf.clone();
    let sse_task = tokio::spawn(async move {
        sse_client
            .get(format!("{sse_base}/api/v1/events?batch_limit=20"))
            .header("cookie", sse_cookie)
            .header("x-unleash-csrf", sse_csrf)
            .send()
            .await
            .expect("GET /api/v1/events pendant logout")
    });

    tokio::time::sleep(Duration::from_millis(40)).await;
    let logout_resp = client
        .post(format!("{base}/api/v1/auth/logout"))
        .header("origin", &base)
        .header("cookie", &cookie)
        .header("x-unleash-csrf", &csrf)
        .send()
        .await
        .expect("logout concurrent");
    assert_eq!(logout_resp.status(), 200);

    let sse_resp = sse_task.await.expect("join sse task");
    assert_eq!(
        sse_resp.status(),
        401,
        "annulation SSE pendant init suite à logout doit renvoyer 401 et jamais 500"
    );

    server.shutdown().await;
}

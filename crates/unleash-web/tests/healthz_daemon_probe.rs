// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration `AUD-UNL-020` : sonde réelle `GET /api/v1/healthz` détectant un daemon figé ou injoignable.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

mod common;

use std::time::{Duration, Instant};

use common::{FixtureDaemon, RunningWebServer, plain_http_client, recv_json};
use serde_json::Value;
use tokio::net::UnixListener;
use unleash_client::ClientConfig;
use unleash_domain::StreamId;
use unleash_platform::bind_private_unix_listener;
use unleash_protocol::ClientKind;
use unleash_testkit::local_test_dir;
use unleash_web::{AuthMode, WebConfig, WebServerOptions};

fn make_dist_dir() -> tempfile::TempDir {
    let dir = local_test_dir("web-healthz-dist").expect("dist dir");
    std::fs::write(
        dir.path().join("index.html"),
        "<!doctype html><html></html>",
    )
    .expect("index");
    dir
}

#[tokio::test]
async fn t_aud_unl_020_healthz_returns_200_when_daemon_responds() {
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x0020_0001));
    let dist = make_dist_dir();
    let cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("listen"),
        auth_mode: AuthMode::None,
        dist_dir: Some(dist.path().to_path_buf()),
        ..WebConfig::default()
    };
    let client_cfg = ClientConfig::new(daemon.socket_path.clone(), ClientKind::Gui, "0.1.0");
    let srv = RunningWebServer::start(cfg, client_cfg, WebServerOptions::default()).await;

    let http = plain_http_client();
    let resp = http
        .get(format!("http://{}/api/v1/healthz", srv.addr))
        .send()
        .await
        .expect("GET /api/v1/healthz");
    assert_eq!(resp.status().as_u16(), 200);
    assert!(
        resp.headers().get(reqwest::header::SET_COOKIE).is_none(),
        "/api/v1/healthz ne doit jamais émettre Set-Cookie"
    );
    let body: Value = recv_json(resp).await;
    assert_eq!(body.get("status").and_then(Value::as_str), Some("ok"));
    assert_eq!(
        body.get("daemon").and_then(Value::as_str),
        Some("reachable")
    );

    // Vérifie qu'un vrai aller-retour `GetDaemonStatus` a bien atteint le daemon.
    let queries = daemon.state.lock().expect("lock").received_queries.clone();
    assert!(
        queries.iter().any(|q| q == "GetDaemonStatus"),
        "expected GetDaemonStatus probe query, got {queries:?}"
    );

    srv.shutdown().await;
}

#[tokio::test]
async fn t_aud_unl_020_healthz_returns_503_when_daemon_socket_is_wedged() {
    let sandbox = local_test_dir("web-wedged-daemon").expect("sandbox");
    let rdv = sandbox.path().join("rdv");
    unleash_platform::ensure_private_rendezvous_dir(&rdv).expect("rdv");
    let sock_path = rdv.join("daemon.sock");
    let std_listener = bind_private_unix_listener(&sock_path).expect("bind wedged socket");
    std_listener.set_nonblocking(true).expect("nonblocking");
    let listener = UnixListener::from_std(std_listener).expect("tokio listener");

    // Accepte la connexion UDS mais ne répond jamais (simule un daemon figé / interbloqué).
    let wedged_task = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    });

    let dist = make_dist_dir();
    let cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("listen"),
        auth_mode: AuthMode::None,
        dist_dir: Some(dist.path().to_path_buf()),
        ..WebConfig::default()
    };
    let client_cfg = ClientConfig::new(sock_path, ClientKind::Gui, "0.1.0");
    let srv = RunningWebServer::start(cfg, client_cfg, WebServerOptions::default()).await;

    let http = plain_http_client();
    let started = Instant::now();
    let resp = http
        .get(format!("http://{}/api/v1/healthz", srv.addr))
        .send()
        .await
        .expect("GET /api/v1/healthz on wedged daemon");
    let elapsed = started.elapsed();

    assert_eq!(
        resp.status().as_u16(),
        503,
        "un daemon figé doit faire échouer /api/v1/healthz en 503"
    );
    assert!(
        elapsed < Duration::from_secs(4),
        "la sonde /api/v1/healthz doit rester bornée (observé {elapsed:?})"
    );
    let body: Value = recv_json(resp).await;
    assert_eq!(body.get("status").and_then(Value::as_str), Some("degraded"));
    assert_eq!(
        body.get("daemon").and_then(Value::as_str),
        Some("unavailable")
    );

    wedged_task.abort();
    srv.shutdown().await;
}

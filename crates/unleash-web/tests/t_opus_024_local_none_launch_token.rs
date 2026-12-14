// SPDX-License-Identifier: Apache-2.0
//! OPUS-024 : en `auth_mode = "none"` loopback, l'auto-session (administrateur côté daemon via
//! l'`AdminProof` du processus web) ne doit être émise qu'au porteur du jeton de lancement.
//! La frontière du daemon est « même UID » (socket `0600`, `PeerUidAuthVerifier`), pas « même hôte ».

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

mod common;

use unleash_domain::StreamId;
use unleash_web::{
    AuthMode, LOCAL_SESSION_COOKIE_NAME, WebAuthStatus, WebConfig, WebServerOptions,
};

use common::{
    FixtureDaemon, RunningWebServer, extract_set_cookie_pair, plain_http_client, recv_json,
};

fn local_none_config() -> WebConfig {
    WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        auth_mode: AuthMode::None,
        allow_unauthenticated_remote: false,
        ..WebConfig::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_opus_024_local_none_refuses_auto_session_without_launch_token() {
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x0024_0001));
    let srv = RunningWebServer::start(
        local_none_config(),
        daemon.client_config(),
        WebServerOptions::default(),
    )
    .await;
    let url = format!("http://{}/api/v1/auth/status", srv.addr);
    let client = plain_http_client();

    // 1. Pair loopback sans jeton (autre UID local, conteneur en réseau hôte) : aucune session.
    let anon = client.get(&url).send().await.expect("status sans jeton");
    assert_eq!(anon.status(), 200, "la sonde de santé reste en 200");
    assert!(
        extract_set_cookie_pair(&anon, LOCAL_SESSION_COOKIE_NAME).is_none(),
        "aucun cookie de session ne doit être émis sans jeton de lancement"
    );
    let body: WebAuthStatus = recv_json(anon).await;
    assert!(
        !body.authenticated && body.csrf_token.is_none() && body.actor_label.is_none(),
        "auth/status sans jeton doit rester non authentifié (authenticated={}, actor={:?})",
        body.authenticated,
        body.actor_label
    );

    // 2. Jeton forgé de bonne forme (43 caractères base64url) : même refus.
    let forged = client
        .get(&url)
        .bearer_auth("A".repeat(43))
        .send()
        .await
        .expect("status jeton forgé");
    assert!(
        extract_set_cookie_pair(&forged, LOCAL_SESSION_COOKIE_NAME).is_none(),
        "un jeton forgé ne doit pas ouvrir de session"
    );

    srv.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_opus_024_local_none_launch_token_opens_session_and_cookie_suffices_after() {
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x0024_0002));
    let srv = RunningWebServer::start(
        local_none_config(),
        daemon.client_config(),
        WebServerOptions::default(),
    )
    .await;
    let token = srv
        .launch_token
        .clone()
        .expect("jeton de lancement généré en none loopback");
    assert_eq!(token.len(), 43, "256 bits base64url sans padding");
    assert!(
        srv.initial_otp.is_none(),
        "le jeton n'est pas exposé comme code OTP"
    );
    let url = format!("http://{}/api/v1/auth/status", srv.addr);
    let client = plain_http_client();

    // 1. Porteur du jeton : session `local:none` + CSRF.
    let ok = client
        .get(&url)
        .bearer_auth(&token)
        .send()
        .await
        .expect("status avec jeton");
    let (cookie, _) =
        extract_set_cookie_pair(&ok, LOCAL_SESSION_COOKIE_NAME).expect("cookie local:none");
    let body: WebAuthStatus = recv_json(ok).await;
    assert!(body.authenticated && body.csrf_token.is_some());
    assert_eq!(body.actor_label.as_deref(), Some("local:none"));

    // 2. Rechargement de page : le cookie suffit, sans jeton.
    let again = client
        .get(&url)
        .header("cookie", format!("{LOCAL_SESSION_COOKIE_NAME}={cookie}"))
        .send()
        .await
        .expect("status avec cookie");
    let again_body: WebAuthStatus = recv_json(again).await;
    assert!(
        again_body.authenticated,
        "la session existante reste valide"
    );

    srv.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t_opus_024_remote_none_opt_in_keeps_tokenless_behaviour() {
    let daemon = FixtureDaemon::start(StreamId::from_u128(0x0024_0003));
    let cfg = WebConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        public_origin: Some(String::from("https://unleash.example.invalid")),
        auth_mode: AuthMode::None,
        allow_unauthenticated_remote: true,
        ..WebConfig::default()
    };
    let srv =
        RunningWebServer::start(cfg, daemon.client_config(), WebServerOptions::default()).await;
    assert!(
        srv.launch_token.is_none(),
        "le mode none distant opt-in (VPN/tunnel) n'a pas de jeton de lancement"
    );
    srv.shutdown().await;
}

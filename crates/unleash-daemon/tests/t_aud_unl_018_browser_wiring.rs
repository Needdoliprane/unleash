// SPDX-License-Identifier: Apache-2.0
//! Tests d'intégration `AUD-UNL-018` : raccordement de `DaemonBrowserRuntime` (`FantocciniBrowserAdapter` + `EgressProxy`).

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use unleash_browser::{EgressPolicy, LocalInventorySearchPaths};
use unleash_daemon::browser_runtime::DaemonBrowserRuntime;
use unleash_domain::{LeaseId, ModelPolicy, RunId};

#[tokio::test]
async fn t_aud_unl_018_daemon_browser_runtime_wires_port_and_enforces_egress_proxy() {
    let runtime = DaemonBrowserRuntime::new(LocalInventorySearchPaths::default());
    // Vérifie que `BrowserPort` est bien exposé et que l'inventaire local ne panique jamais.
    let _port = runtime.browser_port();
    let _inv = runtime.inventory_runtimes();

    // Démarre une cible HTTP locale autorisée pour prouver la traversée autorisée vs refusée.
    let target_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind target");
    let target_addr = target_listener.local_addr().expect("target addr");
    let target_task = tokio::spawn(async move {
        if let Ok((mut sock, _)) = target_listener.accept().await {
            let mut buf = [0_u8; 1024];
            let _ = sock.read(&mut buf).await;
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK")
                .await;
        }
    });

    let allowed_origin = format!("http://127.0.0.1:{}", target_addr.port());
    let policy = EgressPolicy::from_urls(&[allowed_origin.as_str()]).expect("egress policy");
    let proxy = runtime
        .start_mandate_egress_proxy(
            RunId::from_u128(0x0018_0001),
            LeaseId::from_u128(0x0018_0002),
            ModelPolicy::Forbidden,
            policy,
        )
        .await
        .expect("start mandate egress proxy");

    let proxy_addr = proxy.addr();

    // 1. Requête vers une origine NON autorisée (SSRF / exfiltration) -> 403 Forbidden par EgressProxy!
    let mut denied_stream = tokio::net::TcpStream::connect(proxy_addr)
        .await
        .expect("connect proxy");
    denied_stream
        .write_all(
            b"GET http://169.254.169.254/latest/meta-data/ HTTP/1.1\r\nHost: 169.254.169.254\r\nConnection: close\r\n\r\n",
        )
        .await
        .expect("send denied req");
    let mut denied_resp = String::new();
    denied_stream
        .read_to_string(&mut denied_resp)
        .await
        .expect("read denied resp");
    assert!(
        denied_resp.starts_with("HTTP/1.1 403"),
        "EgressProxy must block disallowed origin with 403, got: {denied_resp}"
    );
    assert!(
        proxy.blocked_count() >= 1,
        "EgressProxy must count blocked egress attempts"
    );

    // 2. Requête vers l'origine explicitement autorisée -> 200 OK!
    let mut ok_stream = tokio::net::TcpStream::connect(proxy_addr)
        .await
        .expect("connect proxy 2");
    let ok_req = format!(
        "GET http://127.0.0.1:{}/hello HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
        target_addr.port(),
        target_addr.port()
    );
    ok_stream
        .write_all(ok_req.as_bytes())
        .await
        .expect("send ok");
    let mut ok_resp = String::new();
    ok_stream
        .read_to_string(&mut ok_resp)
        .await
        .expect("read ok");
    assert!(
        ok_resp.starts_with("HTTP/1.1 200"),
        "EgressProxy must allow declared origin, got: {ok_resp}"
    );

    let _port_arc: Arc<_> = runtime.browser_port();
    proxy.shutdown().await;
    target_task.abort();
}

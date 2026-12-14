// SPDX-License-Identifier: Apache-2.0
//! Suite adversaire M58 `unleash-model-router` (`ADR-11`, `ADR-17`, `ADR-28`, `INV-052`) :
//! URL Google Gemini sans `?key=`, matrice SSRF IP littérales par classe de placement,
//! anti-repli `local_only` / `self_hosted_private` -> cloud, blocage pré-réseau `LocalProClient`
//! et rejet `302 Found` sans saut externe.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use unleash_domain::ModelPolicy;
use unleash_model_router::gemini_transport::validate_gemini_url;
use unleash_model_router::local_pro::{
    LocalProBackendKind, LocalProChatMessage, LocalProClient, LocalProError,
    LocalProInferencePolicy, LocalProInferenceRequest,
};
use unleash_model_router::tls::{
    SovereigntyError, validate_endpoint_url_for_placement, validate_fallback_sovereignty,
};
use unleash_protocol::PlacementClass;

async fn spawn_redirect_and_sentinel() -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let sentinel = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind sentinel");
    let sentinel_addr = sentinel.local_addr().expect("sentinel addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);
    let sentinel_task = tokio::spawn(async move {
        while let Ok((mut sock, _)) = sentinel.accept().await {
            hits_clone.fetch_add(1, Ordering::SeqCst);
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                .await;
        }
    });

    let redirector = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind redirect");
    let redir_addr = redirector.local_addr().expect("redir addr");
    tokio::spawn(async move {
        let mut buf = [0u8; 2048];
        if let Ok((mut sock, _)) = redirector.accept().await {
            let _ = sock.read(&mut buf).await;
            let resp = format!(
                "HTTP/1.1 302 Found\r\nLocation: http://{sentinel_addr}/v1/chat/completions\r\nContent-Length: 0\r\n\r\n"
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });

    (format!("http://{redir_addr}"), hits, sentinel_task)
}

#[test]
fn m58_01_gemini_url_rejects_query_key_leak_in_every_casing() {
    for bad in [
        "https://generativelanguage.googleapis.com/v1beta/models?key=AIzaSySecret123",
        "https://generativelanguage.googleapis.com/v1beta/models?KEY=AIzaSySecret123",
        "https://generativelanguage.googleapis.com/v1beta/models?alt=sse&key=AIzaSySecret123",
        "https://generativelanguage.googleapis.com/v1beta/models?api_key=AIzaSySecret123",
    ] {
        assert!(
            validate_gemini_url(bad, false).is_err(),
            "INV-052: Gemini URL with secret query key must be refused: {bad}"
        );
    }
}

#[test]
fn m58_02_gemini_url_accepts_clean_https_and_rejects_plain_http() {
    assert!(
        validate_gemini_url(
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:generateContent",
            false
        )
        .is_ok()
    );
    assert!(
        validate_gemini_url(
            "http://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:generateContent",
            false
        )
        .is_err()
    );
}

#[test]
fn m58_03_gemini_url_rejects_userinfo_and_non_http_schemes() {
    for bad in [
        "https://user:pass@generativelanguage.googleapis.com/v1beta/models",
        "file:///etc/passwd",
        "ftp://generativelanguage.googleapis.com/v1beta/models",
    ] {
        assert!(validate_gemini_url(bad, false).is_err(), "rejected: {bad}");
    }
}

#[test]
fn m58_04_placement_local_loopback_rejects_public_and_metadata_ips() {
    for bad in [
        "http://169.254.169.254/latest/meta-data",
        "http://8.8.8.8:11434/v1",
        "https://api.openai.com/v1",
        "http://0.0.0.0:11434/v1",
        "http://10.0.0.42:11434/v1",
    ] {
        assert!(
            validate_endpoint_url_for_placement(bad, PlacementClass::LocalLoopback).is_err(),
            "LocalLoopback must reject non-loopback endpoint: {bad}"
        );
    }
}

#[test]
fn m58_05_placement_local_loopback_allows_loopback_ipv4_and_ipv6() {
    assert!(
        validate_endpoint_url_for_placement(
            "http://127.0.0.1:11434/v1",
            PlacementClass::LocalLoopback
        )
        .is_ok()
    );
    assert!(
        validate_endpoint_url_for_placement("http://[::1]:11434/v1", PlacementClass::LocalLoopback)
            .is_ok()
    );
}

#[test]
fn m58_06_placement_external_cloud_blocks_imds_loopback_and_multicast() {
    for bad in [
        "https://169.254.169.254/v1",
        "https://127.0.0.1:8443/v1",
        "https://[::1]:8443/v1",
        "https://0.0.0.0:443/v1",
        "https://224.0.0.1:443/v1",
        "https://api.openai.com:0/v1",
    ] {
        assert!(
            validate_endpoint_url_for_placement(bad, PlacementClass::ExternalCloud).is_err(),
            "ExternalCloud must reject SSRF/loopback/invalid endpoint: {bad}"
        );
    }
}

#[test]
fn m58_07_placement_self_hosted_private_requires_https_and_blocks_imds() {
    assert!(
        validate_endpoint_url_for_placement(
            "https://vllm.internal.asterive.local:8443/v1",
            PlacementClass::SelfHostedPrivate
        )
        .is_ok()
    );
    assert!(
        validate_endpoint_url_for_placement(
            "http://vllm.internal.asterive.local:8000/v1",
            PlacementClass::SelfHostedPrivate
        )
        .is_err()
    );
    assert!(
        validate_endpoint_url_for_placement(
            "https://169.254.169.254/v1",
            PlacementClass::SelfHostedPrivate
        )
        .is_err()
    );
}

#[test]
fn m58_08_sovereignty_blocks_local_only_fallback_to_cloud_or_self_hosted() {
    assert!(matches!(
        validate_fallback_sovereignty(
            PlacementClass::LocalLoopback,
            PlacementClass::ExternalCloud,
            ModelPolicy::AllowedBounded,
        ),
        Err(SovereigntyError::ForbiddenPlacementFallback { .. })
    ));
    assert!(matches!(
        validate_fallback_sovereignty(
            PlacementClass::LocalLoopback,
            PlacementClass::SelfHostedPrivate,
            ModelPolicy::AllowedBounded,
        ),
        Err(SovereigntyError::ForbiddenPlacementFallback { .. })
    ));
}

#[test]
fn m58_09_sovereignty_blocks_self_hosted_private_fallback_to_external_cloud() {
    assert!(matches!(
        validate_fallback_sovereignty(
            PlacementClass::SelfHostedPrivate,
            PlacementClass::ExternalCloud,
            ModelPolicy::AllowedBounded,
        ),
        Err(SovereigntyError::ForbiddenPlacementFallback { .. })
    ));
    assert!(matches!(
        validate_fallback_sovereignty(
            PlacementClass::LocalLoopback,
            PlacementClass::LocalLoopback,
            ModelPolicy::Forbidden,
        ),
        Err(SovereigntyError::ModelPolicyForbidden)
    ));
}

#[test]
fn m58_10_sovereignty_allows_same_tier_local_fallback_when_bounded() {
    assert!(
        validate_fallback_sovereignty(
            PlacementClass::LocalLoopback,
            PlacementClass::LocalLoopback,
            ModelPolicy::AllowedBounded,
        )
        .is_ok()
    );
}

#[tokio::test]
async fn m58_11_local_pro_client_blocks_model_policy_forbidden_with_zero_tcp_hits() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_c = Arc::clone(&hits);
    let task = tokio::spawn(async move {
        if listener.accept().await.is_ok() {
            hits_c.fetch_add(1, Ordering::SeqCst);
        }
    });

    let policy = LocalProInferencePolicy {
        model_policy: ModelPolicy::Forbidden,
        ..LocalProInferencePolicy::strict_local_pro()
    };
    let client = LocalProClient::new(policy).expect("client");
    let req = LocalProInferenceRequest {
        backend: LocalProBackendKind::Ollama,
        endpoint: format!("http://{addr}"),
        model: String::from("qwen2.5:7b"),
        messages: vec![LocalProChatMessage {
            role: String::from("user"),
            content: String::from("hello"),
        }],
        max_output_tokens: 32,
    };
    assert!(matches!(
        client.infer(&req).await,
        Err(LocalProError::PolicyForbidden)
    ));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "ModelPolicy::Forbidden must emit 0 TCP connections"
    );
    task.abort();
}

#[tokio::test]
async fn m58_12_local_pro_client_blocks_http_302_redirect_without_hitting_sentinel() {
    let (redir_url, sentinel_hits, sentinel_task) = spawn_redirect_and_sentinel().await;
    let client = LocalProClient::new(LocalProInferencePolicy::strict_local_pro()).expect("client");
    let req = LocalProInferenceRequest {
        backend: LocalProBackendKind::LmStudio,
        endpoint: redir_url,
        model: String::from("qwen2.5-coder-7b"),
        messages: vec![LocalProChatMessage {
            role: String::from("user"),
            content: String::from("ping"),
        }],
        max_output_tokens: 16,
    };
    assert!(
        client.infer(&req).await.is_err(),
        "HTTP 302 redirect from loopback must be refused fail-closed"
    );
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        sentinel_hits.load(Ordering::SeqCst),
        0,
        "redirect target sentinel must receive 0 connections"
    );
    sentinel_task.abort();
}

// SPDX-License-Identifier: Apache-2.0
//! CVE Shield backend tests for `unleash-protocol::provider_profile` (`M296 Phase 1`).
//!
//! Covers all 20 `ProviderKind` strings, Gemini/OpenAI/local endpoint derivation & path/query
//! injection blocking (`INV-052`), forbidden extra headers & CRLF rejection, TLS/mTLS config
//! validation, and IPv4/IPv6 SSRF/IMDS/NAT64/6to4/SIIT address classifiers.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use std::net::IpAddr;

use serde_json::json;
use unleash_protocol::{
    ProviderKind, SetProviderProfilePayload, is_forbidden_extra_header_name,
    is_forbidden_remote_ip, is_loopback_ip, is_private_network_ip,
};

fn base_profile_json() -> serde_json::Value {
    json!({
        "provider_kind": "google_gemini",
        "dialect": { "kind": "google_gemini_native", "version": 1 },
        "endpoint": "https://generativelanguage.googleapis.com",
        "model": "gemini-2.5-flash",
        "locality": "approved_remote",
        "server_management": "user_managed",
        "auth": {
            "kind": "custom_header",
            "header_name": "x-goog-api-key",
            "secret_ref": "provider/google/api-key"
        },
        "limits": {
            "max_inflight": 2,
            "connect_timeout_ms": 2000,
            "queue_timeout_ms": 2000,
            "load_timeout_ms": 2000,
            "first_token_timeout_ms": 5000,
            "generation_timeout_ms": 30000
        },
        "declared_capabilities": ["text_generation"],
        "pricing": {
            "kind": "catalog",
            "catalog_id": "ovpt-2026",
            "catalog_version": "1.0",
            "catalog_digest": "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            "entry_digest": "sha256:fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210",
            "stale_policy": "block"
        }
    })
}

#[test]
fn cve_shield_provider_kind_and_endpoint_derivation_injection_guards() {
    let expected = [
        (ProviderKind::Openai, "openai", true),
        (ProviderKind::Anthropic, "anthropic", true),
        (ProviderKind::GoogleGemini, "google_gemini", true),
        (ProviderKind::GoogleVertex, "google_vertex", true),
        (ProviderKind::Lmstudio, "lmstudio", false),
        (ProviderKind::Ollama, "ollama", false),
        (ProviderKind::LlamaCpp, "llama_cpp", false),
        (ProviderKind::Mlx, "mlx", false),
        (ProviderKind::Vllm, "vllm", false),
        (ProviderKind::Sglang, "sglang", false),
        (ProviderKind::Tgi, "tgi", false),
        (ProviderKind::Litellm, "litellm", false),
        (ProviderKind::Openrouter, "openrouter", true),
        (ProviderKind::Mistral, "mistral", true),
        (ProviderKind::Ramalama, "ramalama", false),
        (ProviderKind::Localai, "localai", false),
        (ProviderKind::Jan, "jan", false),
        (ProviderKind::OpenaiCompatible, "openai_compatible", false),
        (
            ProviderKind::AnthropicCompatible,
            "anthropic_compatible",
            false,
        ),
        (ProviderKind::AifmRelay, "aifm_relay", false),
    ];
    for (kind, name, is_cloud) in expected {
        assert_eq!(kind.as_str(), name);
        assert_eq!(kind.is_external_cloud_provider(), is_cloud);
    }

    // Gemini generate & inventory endpoint derivation + path/query injection blocking
    let gemini: SetProviderProfilePayload =
        serde_json::from_value(base_profile_json()).expect("valid gemini profile");
    let dest = gemini.endpoint_destination().expect("dest");
    assert!(format!("{dest:?}").contains("ProviderEndpointDestination"));
    assert_eq!(
        dest.gemini_generate_endpoint("models/gemini-2.5-flash", true)
            .as_deref(),
        Some(
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse"
        )
    );
    assert_eq!(
        dest.gemini_generate_endpoint("gemini-2.5-flash", false)
            .as_deref(),
        Some(
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:generateContent"
        )
    );
    assert_eq!(
        dest.gemini_models_inventory_endpoint().as_deref(),
        Some("https://generativelanguage.googleapis.com/v1beta/models")
    );
    assert_eq!(
        dest.openai_models_inventory_endpoint().as_deref(),
        Some("https://generativelanguage.googleapis.com/v1/models")
    );
    assert!(dest.local_chat_completions_endpoint().is_none());

    // Hostile model strings MUST fail closed (no path traversal, no ?key= injection, no CRLF)
    for evil_model in [
        "",
        "   ",
        "../admin",
        "gemini?key=stolen",
        "gemini#frag",
        "gemini&alt=json",
        "gemini/other",
        "gemini\\other",
        "gemini%2fadmin",
        "gemini\nX-Evil: 1",
    ] {
        assert_eq!(
            dest.gemini_generate_endpoint(evil_model, false),
            None,
            "must reject hostile model name: {evil_model:?}"
        );
    }

    // Prefix variations: /v1/models and custom prefix
    let mut with_models_prefix = base_profile_json();
    with_models_prefix["endpoint"] =
        json!("https://generativelanguage.googleapis.com/v1beta/models");
    let p_models: SetProviderProfilePayload =
        serde_json::from_value(with_models_prefix).expect("models prefix");
    let d_models = p_models.endpoint_destination().expect("dest");
    assert_eq!(
        d_models
            .gemini_generate_endpoint("gemini-2.5-flash", false)
            .as_deref(),
        Some(
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:generateContent"
        )
    );
    assert_eq!(
        d_models.gemini_models_inventory_endpoint().as_deref(),
        Some("https://generativelanguage.googleapis.com/v1beta/models")
    );
    assert_eq!(
        d_models.openai_models_inventory_endpoint().as_deref(),
        Some("https://generativelanguage.googleapis.com/v1beta/models")
    );

    let mut with_custom = base_profile_json();
    with_custom["endpoint"] = json!("https://gateway.example.com/proxy/v1");
    let p_custom: SetProviderProfilePayload =
        serde_json::from_value(with_custom).expect("custom prefix");
    let d_custom = p_custom.endpoint_destination().expect("dest");
    assert_eq!(
        d_custom
            .gemini_generate_endpoint("gemini-2.5-flash", false)
            .as_deref(),
        Some("https://gateway.example.com/proxy/v1/models/gemini-2.5-flash:generateContent")
    );
    assert_eq!(
        d_custom.gemini_models_inventory_endpoint().as_deref(),
        Some("https://gateway.example.com/proxy/v1/models")
    );
    assert_eq!(
        d_custom.openai_models_inventory_endpoint().as_deref(),
        Some("https://gateway.example.com/proxy/v1/models")
    );

    // Loopback local chat completions endpoint
    let local_profile: SetProviderProfilePayload = serde_json::from_value(json!({
        "provider_kind": "llama_cpp",
        "dialect": { "kind": "openai_chat_completions", "version": 1 },
        "endpoint": "http://127.0.0.1:8080",
        "model": "qwen3-8b",
        "locality": "local_only",
        "server_management": "user_managed",
        "auth": { "kind": "none" },
        "limits": {
            "max_inflight": 1,
            "connect_timeout_ms": 1000,
            "queue_timeout_ms": 1000,
            "load_timeout_ms": 1000,
            "first_token_timeout_ms": 2000,
            "generation_timeout_ms": 10000
        },
        "declared_capabilities": ["text_generation"],
        "pricing": { "kind": "none_local" }
    }))
    .expect("valid local profile");
    let ldest = local_profile.endpoint_destination().expect("local dest");
    assert_eq!(
        ldest.local_chat_completions_endpoint().as_deref(),
        Some("http://127.0.0.1:8080/v1/chat/completions")
    );
    assert_eq!(
        ldest.openai_models_inventory_endpoint().as_deref(),
        Some("http://127.0.0.1:8080/v1/models")
    );
}

#[test]
fn cve_shield_provider_profile_headers_tls_and_ssrf_ip_classifiers() {
    // Forbidden extra header names
    for forbidden in [
        "authorization",
        "Authorization",
        "x-api-key",
        "x-forwarded-for",
        "x-custom-secret-header",
        "x-auth-token",
        "x-user-password",
    ] {
        assert!(
            is_forbidden_extra_header_name(forbidden),
            "must forbid header {forbidden}"
        );
    }
    assert!(!is_forbidden_extra_header_name("x-ovpt-trace"));

    // Extra header CRLF / control value rejected
    let mut bad_hdr = base_profile_json();
    bad_hdr["extra_headers"] = json!({ "x-ovpt-trace": "ok\r\nX-Injected: evil" });
    assert!(serde_json::from_value::<SetProviderProfilePayload>(bad_hdr).is_err());

    // Valid TLS config (CA + paired mTLS cert/key) accepted; unpaired mTLS or bad path rejected
    let mut ok_tls = base_profile_json();
    ok_tls["tls"] = json!({
        "ca_cert_file": "/etc/ssl/ovpt-ca.crt",
        "client_cert_file": "/run/secrets/client.crt",
        "client_key_file": "/run/secrets/client.key"
    });
    assert!(serde_json::from_value::<SetProviderProfilePayload>(ok_tls).is_ok());

    let mut unpaired_tls = base_profile_json();
    unpaired_tls["tls"] = json!({ "client_cert_file": "/run/secrets/client.crt" });
    assert!(serde_json::from_value::<SetProviderProfilePayload>(unpaired_tls).is_err());

    let mut bad_ca_tls = base_profile_json();
    bad_ca_tls["tls"] = json!({ "ca_cert_file": "   " });
    assert!(serde_json::from_value::<SetProviderProfilePayload>(bad_ca_tls).is_err());

    let mut bad_mtls_path = base_profile_json();
    bad_mtls_path["tls"] = json!({
        "client_cert_file": "/run/secrets/client\0.crt",
        "client_key_file": "/run/secrets/client.key"
    });
    assert!(serde_json::from_value::<SetProviderProfilePayload>(bad_mtls_path).is_err());

    // SSRF IPv4/IPv6 IMDS / NAT64 / 6to4 / SIIT / mapped classifiers
    for forbidden_ip in [
        "169.254.169.254",
        "100.100.100.200",
        "0.0.0.0",
        "255.255.255.255",
        "224.0.0.1",
        "240.0.0.1",
        "fe80::1",
        "fec0::1",
        "fd00:ec2::254",
        "fd20:ce::254",
        "64:ff9b:1::1",
        "64:ff9b::169.254.169.254",
        "2002:a9fe:a9fe::1",
        "::ffff:0:169.254.169.254",
        "::ffff:169.254.169.254",
        "::",
        "ff02::1",
    ] {
        let ip: IpAddr = forbidden_ip.parse().expect("ip");
        assert!(
            is_forbidden_remote_ip(ip),
            "IP must be forbidden remote: {forbidden_ip}"
        );
    }
    assert!(is_loopback_ip("127.0.0.1".parse().expect("ip")));
    assert!(is_loopback_ip("::1".parse().expect("ip")));
    assert!(is_loopback_ip("::ffff:127.0.0.1".parse().expect("ip")));
    assert!(is_loopback_ip("64:ff9b::127.0.0.1".parse().expect("ip")));
    assert!(is_private_network_ip("10.10.0.1".parse().expect("ip")));
    assert!(is_private_network_ip("192.168.1.30".parse().expect("ip")));
    assert!(is_private_network_ip("fd12::1".parse().expect("ip")));
    assert!(!is_private_network_ip("8.8.8.8".parse().expect("ip")));
}

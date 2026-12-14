// SPDX-License-Identifier: Apache-2.0
//! Extension M56 — Matrice Zero-Secret `INV-052`, propagation `TraceContext.workspace_id`
//! (Mandat 55) et conformité NDJSON OVPT stricte.

#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use serde_json::Value as JsonValue;
use unleash_platform::logging::{
    EnvLogFilter, LogLevel, StderrTracingSubscriber, TraceContext, strip_query_string,
    validate_workspace_id,
};

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Matrice complète d'extension couvrant 6 canaris secrets, propagation TraceContext.workspace_id et anti-forging"
)]
fn m56_ext_zero_secret_ndjson_redacts_all_provider_keys_and_preserves_workspace_id() {
    let canaries = [
        "sk-proj-M56OpenAiSecretCanary987654321",
        "sk-ant-api03-M56AnthropicCanary987654",
        "AIzaSyM56GeminiSecretCanary0123456789",
        "eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiJ1c2VyLTQyIn0.m56sig999",
        "m56-session-cookie-secret-val",
        "m56-client-secret-canary",
    ];

    let buffer = Arc::new(Mutex::new(Vec::new()));
    let filter = EnvLogFilter::parse(LogLevel::Info, None);
    let subscriber =
        StderrTracingSubscriber::with_json_buffer("unleash-web", filter, Arc::clone(&buffer));

    let base_ctx = TraceContext::from_incoming(
        Some("req-m56-ws-audit-001"),
        Some("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"),
        Some("tenant-asterive"),
    )
    .with_workspace_id(Some("ws-finance-asterive"));
    assert_eq!(
        base_ctx.workspace_id.as_deref(),
        Some("ws-finance-asterive")
    );

    // Propagation child hop preserves request_id, trace_id, tenant_id, workspace_id with a fresh span_id.
    let child_ctx = base_ctx.for_child_hop();
    assert_eq!(child_ctx.request_id, base_ctx.request_id);
    assert_eq!(child_ctx.trace_id, base_ctx.trace_id);
    assert_eq!(child_ctx.tenant_id, base_ctx.tenant_id);
    assert_eq!(child_ctx.workspace_id, base_ctx.workspace_id);
    assert_eq!(
        child_ctx.parent_span_id.as_deref(),
        Some(base_ctx.span_id.as_str())
    );
    assert_ne!(child_ctx.span_id, base_ctx.span_id);

    // Anti log-forging on workspace_id: reject CRLF, spaces, traversal, empty.
    assert_eq!(
        validate_workspace_id("ws-finance-asterive").as_deref(),
        Some("ws-finance-asterive")
    );
    for forged in [
        "",
        "ws\nforged",
        "ws\r\nforged",
        "ws with space",
        "../ws-other",
    ] {
        assert!(
            validate_workspace_id(forged).is_none(),
            "forged workspace_id {forged:?} must be rejected"
        );
    }

    // Query string stripping protects against `?key=AIza...` leaks in HTTP paths.
    assert_eq!(
        strip_query_string("/v1beta/models?key=AIzaSyM56GeminiSecretCanary0123456789"),
        "/v1beta/models"
    );

    tracing::subscriber::with_default(subscriber, || {
        let span = tracing::info_span!(
            "http.request",
            request_id = %child_ctx.request_id,
            trace_id = %child_ctx.trace_id,
            span_id = %child_ctx.span_id,
            tenant_id = "tenant-asterive",
            workspace_id = "ws-finance-asterive",
        );
        let _entered = span.enter();
        tracing::info!(
            http_method = "POST",
            http_path = "/v1beta/models?key=AIzaSyM56GeminiSecretCanary0123456789",
            api_key = canaries[0],
            anthropic_token = canaries[1],
            x_goog_api_key = canaries[2],
            authorization = format!("Bearer {}", canaries[3]),
            cookie = format!("__Host-unleash_session={}", canaries[4]),
            client_secret = canaries[5],
            note = "ok\nforged-line\x1b[31m",
            "m56.zero_secret.audit"
        );
    });

    let raw = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
    let lines: Vec<&str> = raw.lines().collect();
    assert_eq!(
        lines.len(),
        1,
        "strictly 1 NDJSON line expected, got: {raw}"
    );
    let first_line = lines.first().expect("at least one NDJSON line");
    let parsed: JsonValue = serde_json::from_str(first_line).expect("valid NDJSON");
    assert_eq!(
        parsed.get("service").and_then(JsonValue::as_str),
        Some("unleash-web")
    );
    assert_eq!(
        parsed.get("workspace_id").and_then(JsonValue::as_str),
        Some("ws-finance-asterive")
    );
    assert_eq!(
        parsed.get("http_path").and_then(JsonValue::as_str),
        Some("/v1beta/models")
    );
    assert_eq!(
        parsed.get("api_key").and_then(JsonValue::as_str),
        Some("[REDACTED]")
    );
    assert_eq!(
        parsed.get("authorization").and_then(JsonValue::as_str),
        Some("[REDACTED]")
    );
    assert_eq!(
        parsed.get("cookie").and_then(JsonValue::as_str),
        Some("[REDACTED]")
    );
    assert_eq!(
        parsed.get("client_secret").and_then(JsonValue::as_str),
        Some("[REDACTED]")
    );

    for canary in canaries {
        assert!(
            !raw.contains(canary),
            "INV-052 VIOLATION: canary `{canary}` leaked in NDJSON: {raw}"
        );
    }
    assert!(!raw.contains("\x1b[31m"), "ANSI escape must be neutralized");
}

// SPDX-License-Identifier: Apache-2.0
//! Extension M57 — Désinfection Markdown AST anti-XSS, garde-fous URL externes,
//! bornes `DoS` (`MAX_MARKDOWN_INPUT_BYTES`, `MAX_GUI_PAYLOAD_BYTES`) et parité 58 groupes `PAR-*`.

#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use serde_json::{Map, Value, json};
use unleash_gui_core::{
    FORBIDDEN_GUI_OPERATIONS, MAX_GUI_PAYLOAD_BYTES, MAX_MARKDOWN_INPUT_BYTES,
    exposed_gui_operations, exposed_gui_parity_groups, parse_markdown_ast, sanitize_external_url,
    validate_exposed_operation, validate_webview_payload,
};

#[test]
fn m57_ext_markdown_ast_sanitizes_xss_and_rejects_oversized_payloads() {
    // External URL sanitization matrix.
    for safe in ["https://ovpt.example/docs", "http://127.0.0.1:7432/"] {
        assert!(
            sanitize_external_url(safe).is_some(),
            "safe URL `{safe}` must be accepted"
        );
    }
    for dangerous in [
        "javascript:alert(1)",
        "JAVASCRIPT:alert(1)",
        "data:text/html,<script>alert(1)</script>",
        "vbscript:msgbox(1)",
        "file:///etc/passwd",
        "ftp://files.example/a",
        "https://ok.example/\r\nX-Injected: 1",
    ] {
        assert!(
            sanitize_external_url(dangerous).is_none(),
            "dangerous URL `{dangerous}` MUST be stripped/rejected"
        );
    }

    // Markdown AST with embedded raw HTML / script / javascript links must never execute or emit javascript: href.
    let xss_md = "# Rapport\n\n\
                  <script>window.__xss=1</script>\n\n\
                  <img src=x onerror=\"alert(1)\">\n\n\
                  [Lien piège](javascript:alert(1)) et [Lien sûr](https://ovpt.example/ok)\n";
    let ast = parse_markdown_ast(xss_md).expect("parse markdown ast");
    let serialized = serde_json::to_string(&ast).expect("serialize ast");
    assert!(
        !serialized.contains("javascript:alert"),
        "AST must never retain executable javascript: URI: {serialized}"
    );
    assert!(
        serialized.contains("https://ovpt.example/ok"),
        "Safe HTTPS link must be preserved"
    );

    // Oversized markdown input (> MAX_MARKDOWN_INPUT_BYTES) is rejected cleanly.
    let huge = "a".repeat(MAX_MARKDOWN_INPUT_BYTES + 16);
    assert!(
        parse_markdown_ast(&huge).is_err(),
        "oversized markdown input MUST fail closed"
    );

    // Oversized webview payload (> MAX_GUI_PAYLOAD_BYTES) is rejected cleanly.
    let mut huge_payload = Map::new();
    huge_payload.insert(
        String::from("blob"),
        Value::String("x".repeat(MAX_GUI_PAYLOAD_BYTES + 64)),
    );
    assert!(
        validate_webview_payload(&huge_payload).is_err(),
        "oversized webview payload MUST fail closed"
    );
    let _ = json!({});
}

#[test]
fn m57_ext_parity_registry_exposes_58_groups_200_ops_and_blocks_forbidden_ops() {
    let groups = exposed_gui_parity_groups();
    assert_eq!(
        groups.len(),
        58,
        "ADR-15: exactly 58 PAR-* parity groups must remain exposed"
    );
    let ops = exposed_gui_operations();
    assert!(
        ops.len() >= 200,
        "at least 200 GUI/Web operations expected, got {}",
        ops.len()
    );
    for forbidden in FORBIDDEN_GUI_OPERATIONS {
        assert!(
            validate_exposed_operation(forbidden.as_str()).is_err(),
            "forbidden operation `{}` MUST be refused by validate_exposed_operation",
            forbidden.as_str()
        );
    }
    assert!(
        validate_exposed_operation("NonExistentRogueOperation").is_err(),
        "unknown operation MUST fail closed"
    );
}

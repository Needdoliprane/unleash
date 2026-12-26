// SPDX-License-Identifier: Apache-2.0
//! CVE Shield backend tests for `unleash-gui-core` (`M296 Phase 1`).
//!
//! Exercises `pulldown-cmark` Markdown XSS / HTML / SVG / URL scheme neutralization,
//! depth & node exhaustion bounds, `PresentationCore` forbidden operation blocking,
//! oversized payload rejection, `actor_ref` spoofing prevention, and operator client cache.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use serde_json::{Map, json};
use unleash_client::CommandCorrelationQueue;
use unleash_domain::CommandId;
use unleash_gui_core::{
    GuiCommandInput, GuiQueryInput, MAX_AST_NODES, MAX_MARKDOWN_INPUT_BYTES, MarkdownBlockNode,
    MarkdownInlineNode, PresentationCore, PresentationError, StreamLimits, parse_markdown_ast,
    sanitize_external_url, validate_exposed_operation,
};
use unleash_protocol::OperationName;
use uuid::Uuid;

#[test]
fn cve_shield_markdown_xss_sanitization_and_all_ast_constructs() {
    // URL sanitizer strict whitelist (http/https only, zero userinfo/backslash/control/javascript/data/file)
    assert_eq!(
        sanitize_external_url(" https://example.com/path?a=1#h "),
        Some(String::from("https://example.com/path?a=1#h"))
    );
    assert_eq!(
        sanitize_external_url("http://example.org/docs"),
        Some(String::from("http://example.org/docs"))
    );
    for evil in [
        "",
        "   ",
        "javascript:alert(1)",
        "JAVASCRIPT:alert(1)",
        "data:text/html,<script>alert(1)</script>",
        "vbscript:msgbox(1)",
        "file:///etc/passwd",
        "https://user:pass@example.com/",
        "https://evil@example.com/",
        "https://example.com\\@evil.com/",
        "https://example.com/\x00evil",
        "https://example.com/\nX-Header: bad",
        "ftp://example.com/a",
        "/relative/path",
    ] {
        assert_eq!(
            sanitize_external_url(evil),
            None,
            "hostile URL must be neutralized: {evil:?}"
        );
    }

    // Rich Markdown containing every AST node kind + hostile HTML/SVG/XSS links
    let doc = r#"# Heading 1
## Heading 2
### Heading 3
#### Heading 4
##### Heading 5
###### Heading 6

Paragraph with **strong**, *emphasis*, ~~strike~~, `inline_code`,
soft break and hard break  
next line.

[Safe link](https://example.com "Safe Title")
[Evil JS](javascript:alert(1))
[Evil Data](data:text/html,boom)
![Alt text](https://example.com/pic.png)

<script>alert('block-xss')</script>

Inline <svg onload="alert(1)">svg</svg> text.

> Quoted paragraph
>
> > Nested quote

---

- Unordered item
  - Nested unordered
- Second item

3. Ordered start at 3
4. Ordered item 4

```rust
fn main() {
    println!("safe");
}
```

    indented code block

| Col A | Col B |
| ----- | ----- |
| val 1 | val 2 |
| val 3 | val 4 |
"#;

    let ast = parse_markdown_ast(doc).expect("parse rich markdown");
    assert!(!ast.truncated);
    assert!(
        ast.blocked_raw_html_count >= 2,
        "raw HTML/SVG must be blocked"
    );
    assert_eq!(
        ast.blocked_url_count, 2,
        "javascript: and data: links must be blocked"
    );

    // Verify all 6 heading levels parsed
    let heading_levels: Vec<u8> = ast
        .blocks
        .iter()
        .filter_map(|b| match b {
            MarkdownBlockNode::Heading { level, .. } => Some(*level),
            _ => None,
        })
        .collect();
    assert_eq!(heading_levels, vec![1, 2, 3, 4, 5, 6]);

    // Verify table, lists, blockquote, code blocks, thematic break present
    assert!(
        ast.blocks
            .iter()
            .any(|b| matches!(b, MarkdownBlockNode::Table { headers, rows } if headers.len() == 2 && rows.len() == 2))
    );
    assert!(ast.blocks.iter().any(|b| matches!(
        b,
        MarkdownBlockNode::List {
            ordered: true,
            start: 3,
            ..
        }
    )));
    assert!(
        ast.blocks
            .iter()
            .any(|b| matches!(b, MarkdownBlockNode::List { ordered: false, .. }))
    );
    assert!(
        ast.blocks
            .iter()
            .any(|b| matches!(b, MarkdownBlockNode::Blockquote { .. }))
    );
    assert!(ast.blocks.iter().any(
        |b| matches!(b, MarkdownBlockNode::CodeBlock { language: Some(l), .. } if l == "rust")
    ));
    assert!(
        ast.blocks
            .iter()
            .any(|b| matches!(b, MarkdownBlockNode::CodeBlock { language: None, .. }))
    );
    assert!(
        ast.blocks
            .iter()
            .any(|b| matches!(b, MarkdownBlockNode::ThematicBreak))
    );

    // Ensure zero raw `<script>` or `javascript:` leaked into serialized AST
    let serialized = serde_json::to_string(&ast).expect("serialize ast");
    assert!(!serialized.contains("<script>"));
    assert!(!serialized.contains("javascript:"));
    assert!(serialized.contains("[contenu HTML/SVG neutralisé]"));

    // Confirm safe link survived with title
    let has_safe_link = ast.blocks.iter().any(|b| match b {
        MarkdownBlockNode::Paragraph { children } => children.iter().any(|c| {
            matches!(
                c,
                MarkdownInlineNode::Link { href, title: Some(t), .. }
                if href == "https://example.com" && t == "Safe Title"
            )
        }),
        _ => false,
    });
    assert!(has_safe_link, "valid https link should be preserved");

    // Input size limit (> 256 KiB) rejected fail-closed
    let oversized = "a".repeat(MAX_MARKDOWN_INPUT_BYTES + 1);
    assert!(matches!(
        parse_markdown_ast(&oversized),
        Err(PresentationError::InvalidInput { .. })
    ));

    // Depth exhaustion truncated cleanly without panic
    let deep_quotes = "> ".repeat(30) + "deep text";
    let deep_ast = parse_markdown_ast(&deep_quotes).expect("deep quotes");
    assert!(deep_ast.truncated);

    // Node exhaustion (> MAX_AST_NODES) truncated cleanly
    let many_nodes = "a `b` ".repeat(MAX_AST_NODES);
    let node_ast = parse_markdown_ast(&many_nodes).expect("many nodes");
    assert!(node_ast.truncated);
    assert!(node_ast.total_nodes <= MAX_AST_NODES + 2);
}

#[tokio::test]
async fn cve_shield_presentation_core_guards_and_error_paths() {
    // Closed whitelist blocks internal/forbidden ops & unknown ops
    for forbidden in [
        "Hello",
        "RecordClaim",
        "RecordObservation",
        "RecordJudgment",
    ] {
        assert!(matches!(
            validate_exposed_operation(forbidden),
            Err(PresentationError::ForbiddenOperation { .. })
        ));
    }
    assert!(matches!(
        validate_exposed_operation("ArbitraryNonExistentOp"),
        Err(PresentationError::ForbiddenOperation { .. })
    ));

    let core = PresentationCore::new(
        None,
        CommandCorrelationQueue::in_memory(),
        StreamLimits::default(),
    );
    assert!(format!("{core:?}").contains("PresentationCore"));
    assert_eq!(core.active_stream_counts().0, 0);
    assert_eq!(core.cancel_session_streams("none"), 0);
    assert!(
        core.probe_daemon_health(std::time::Duration::from_millis(50))
            .await
            .is_err()
    );

    // Calling query without client_config -> ClientNotConnected
    let err = core
        .execute_query(
            OperationName::ListProjects,
            GuiQueryInput {
                project_id: None,
                payload: Map::new(),
            },
        )
        .await
        .expect_err("no client configured");
    assert!(matches!(err, PresentationError::ClientNotConnected));

    // Command with actor_ref injection rejected before touching transport
    let mut spoof_payload = Map::new();
    spoof_payload.insert("actor_ref".into(), json!("root:forged"));
    let spoof_err = core
        .submit_command(
            OperationName::CreateProject,
            GuiCommandInput {
                project_id: None,
                aggregate_id: Uuid::from_u128(1),
                expected_revision: 0,
                command_id: CommandId::from_u128(1),
                payload: spoof_payload,
            },
        )
        .await
        .expect_err("actor_ref injection must fail closed");
    assert!(matches!(spoof_err, PresentationError::InvalidInput { .. }));

    // Command called via query endpoint (kind mismatch) -> InvalidInput
    let mismatch_err = core
        .execute_query(
            OperationName::CreateProject,
            GuiQueryInput {
                project_id: None,
                payload: Map::new(),
            },
        )
        .await
        .expect_err("kind mismatch");
    assert!(matches!(
        mismatch_err,
        PresentationError::InvalidInput { .. }
    ));

    // Operator actor spoofing with control characters / unknown prefix falls back cleanly without panic
    let err_op = core
        .execute_query_as_operator(
            OperationName::ListProjects,
            GuiQueryInput {
                project_id: None,
                payload: Map::new(),
            },
            Some("oidc:alice@example.com"),
        )
        .await
        .expect_err("not connected");
    assert!(matches!(err_op, PresentationError::ClientNotConnected));

    let err_bad_op = core
        .execute_query_as_operator(
            OperationName::ListProjects,
            GuiQueryInput {
                project_id: None,
                payload: Map::new(),
            },
            Some("evil:injected\nactor"),
        )
        .await
        .expect_err("not connected");
    assert!(matches!(err_bad_op, PresentationError::ClientNotConnected));
}

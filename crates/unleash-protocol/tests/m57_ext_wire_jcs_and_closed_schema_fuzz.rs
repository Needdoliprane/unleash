// SPDX-License-Identifier: Apache-2.0
//! Extension M57 — Conformité RFC 8785 (JCS) avancée (paires de substitution UTF-16, `-0.0`,
//! invariance de permutation), `deny_unknown_fields` strict et bornes `MAX_FRAME_BYTES`.

#![forbid(unsafe_code)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use serde_json::{Map, Value, json};
use unleash_protocol::{
    CommandEnvelope, HelloRequest, MAX_FRAME_BYTES, QueryEnvelope, SubscribeEventsRequest,
    canonical_sha256, canonicalize_to_string, from_json_str_strict,
};

#[test]
fn m57_ext_jcs_utf16_surrogate_order_negative_zero_and_permutation_invariance() {
    // RFC 8785 §3.2.3: U+1F680 (UTF-16 surrogate 0xD83D 0xDE80) sorts BEFORE U+E000 (0xE000)!
    let obj = json!({
        "\u{e000}": "pua",
        "\u{1f680}": "rocket",
        "z": "ascii-z",
        "A": "ascii-A",
        "neg_zero": -0.0_f64,
    });
    let canonical = canonicalize_to_string(&obj).expect("JCS canonical");
    let pos_a = canonical.find("\"A\"").expect("A");
    let pos_z = canonical.find("\"z\"").expect("z");
    let pos_rocket = canonical.find("\"\u{1f680}\"").expect("rocket");
    let pos_pua = canonical.find("\"\u{e000}\"").expect("pua");
    assert!(
        pos_a < pos_z && pos_z < pos_rocket && pos_rocket < pos_pua,
        "UTF-16 code unit ordering violated: {canonical}"
    );
    assert!(
        canonical.contains("\"neg_zero\":0"),
        "-0.0 must canonicalize to 0: {canonical}"
    );

    // Key insertion permutation invariance across multiple key orders.
    let keys = ["zeta", "alpha", "Élodie", "00_num", "🚀", "Mid"];
    let mut reference = None;
    for shift in 0..keys.len() {
        let mut map = Map::new();
        for idx in 0..keys.len() {
            let k = keys[(idx + shift) % keys.len()];
            map.insert(
                k.to_owned(),
                json!({ "nested_b": true, "nested_a": [1, 2, 3] }),
            );
        }
        let digest = canonical_sha256(&Value::Object(map)).expect("digest");
        if let Some(ref expected) = reference {
            assert_eq!(
                &digest, expected,
                "JCS digest must be permutation-invariant"
            );
        } else {
            reference = Some(digest);
        }
    }
}

#[test]
fn m57_ext_strict_json_rejects_unknown_fields_trailing_garbage_and_enforces_frame_limit() {
    // HelloRequest with injected unknown field -> rejected fail-closed.
    let bad_hello = r#"{"protocol_version":"unleash.ipc.v2","client_kind":"gui","client_version":"1.0.0","rogue_field":true}"#;
    assert!(
        from_json_str_strict::<HelloRequest>(bad_hello).is_err(),
        "unknown field on HelloRequest must be rejected"
    );

    // Trailing garbage after valid JSON -> rejected fail-closed.
    let trailing = r#"{"protocol_version":"unleash.ipc.v2","client_kind":"gui","client_version":"1.0.0"} trailing"#;
    assert!(
        from_json_str_strict::<HelloRequest>(trailing).is_err(),
        "trailing garbage must be rejected"
    );

    // Unknown fields on CommandEnvelope, QueryEnvelope, SubscribeEventsRequest -> rejected.
    let bad_cmd = r#"{"protocol_version":"unleash.ipc.v2","request_id":"00000000-0000-4000-8000-000000000001","command_id":"00000000-0000-4000-8000-000000000002","authority_generation":"00000000-0000-4000-8000-000000000003","aggregate_id":"00000000-0000-4000-8000-000000000004","expected_revision":0,"command_type":"CreateProject","payload":{},"injected":1}"#;
    assert!(from_json_str_strict::<CommandEnvelope>(bad_cmd).is_err());

    let bad_query = r#"{"protocol_version":"unleash.ipc.v2","request_id":"00000000-0000-4000-8000-000000000001","query_type":"GetDaemonStatus","payload":{},"extra":1}"#;
    assert!(from_json_str_strict::<QueryEnvelope>(bad_query).is_err());

    let bad_sub = r#"{"protocol_version":"unleash.ipc.v2","request_id":"00000000-0000-4000-8000-000000000001","extra":1}"#;
    assert!(from_json_str_strict::<SubscribeEventsRequest>(bad_sub).is_err());

    // Frame limit sanity bound (must stay bounded & non-zero).
    const {
        assert!(MAX_FRAME_BYTES >= 65_536 && MAX_FRAME_BYTES <= 64 * 1024 * 1024);
    }
}

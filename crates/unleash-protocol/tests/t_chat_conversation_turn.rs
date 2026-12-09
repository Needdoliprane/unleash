// SPDX-License-Identifier: Apache-2.0
//! Conversation answer wire regressions (REQ-UI-010, REQ-MODEL-006, REQ-MODEL-018).
use serde_json::json;
use unleash_protocol::dto::SendHumanMessagePayload;

#[test]
fn t_chat_assistant_payload_accepts_closed_bounded_request() {
    let payload = json!({
        "body":"Une question locale",
        "assistant_request": {
            "profile_id":"00000000-0000-4000-8000-000000000001",
            "profile_version":1,
            "model_policy":"allowed_bounded",
            "max_output_tokens":512,
            "timeout_ms":60000
        }
    });
    let decoded = serde_json::from_value::<SendHumanMessagePayload>(payload.clone());
    assert!(
        decoded.is_ok(),
        "a bounded assistant request must be accepted: {decoded:?}"
    );
    assert_eq!(
        serde_json::to_value(decoded.expect("decoded payload")).expect("serialized payload"),
        payload
    );
}

#[test]
fn t_chat_assistant_payload_rejects_unknown_authority_fields() {
    let payload = json!({"body":"Question", "assistant_request": {
        "profile_id":"00000000-0000-4000-8000-000000000001", "profile_version":1,
        "model_policy":"allowed_bounded", "admission_override":true
    }});
    assert!(serde_json::from_value::<SendHumanMessagePayload>(payload).is_err());
}

#[test]
fn t_chat_compatible_origin_routes_without_extending_probe_qualification()
-> Result<(), Box<dyn std::error::Error>> {
    for (endpoint, expected) in [
        (
            "https://fixture.invalid/",
            "https://fixture.invalid/v1/chat/completions",
        ),
        (
            "https://fixture.invalid/v1",
            "https://fixture.invalid/v1/chat/completions",
        ),
        (
            "https://fixture.invalid/v1/chat/completions",
            "https://fixture.invalid/v1/chat/completions",
        ),
    ] {
        let payload: unleash_protocol::SetProviderProfilePayload = serde_json::from_value(
            serde_json::json!({
                "provider_kind":"openai_compatible","dialect":{"kind":"openai_chat_completions","version":1},
                "endpoint":endpoint,"model":"fixture","locality":"approved_remote","server_management":"user_managed",
                "auth":{"kind":"none"},"limits":{"max_inflight":1,"connect_timeout_ms":1000,"queue_timeout_ms":1000,
                    "load_timeout_ms":1000,"first_token_timeout_ms":1000,"generation_timeout_ms":1000},
                "declared_capabilities":["text"],"pricing":{"kind":"user_declared","entry":{"currency":"USD",
                    "input_micros_per_million":1,"output_micros_per_million":1,"cached_input_micros_per_million":null,
                    "cache_write_micros_per_million":null,"observed_at_ms":0,"valid_until_ms":99_999_999_999_u64,"source_url":null},
                    "stale_policy":"block"}
            }),
        )?;
        assert_eq!(
            payload
                .endpoint_destination()?
                .remote_chat_completions_endpoint()
                .as_deref(),
            Some(expected)
        );
        assert_eq!(
            unleash_protocol::provider_probe::RemoteProbeDialect::qualified(payload.dialect()),
            Some(unleash_protocol::provider_probe::RemoteProbeDialect::OpenaiChatCompletions),
            "ADR-28 qualifies openai_chat_completions v1 explicitly"
        );
        assert!(
            unleash_protocol::provider_probe::RemoteProbeDialect::qualified(
                &unleash_protocol::ProviderDialect {
                    kind: unleash_protocol::ProviderDialectKind::OpenaiChatCompletions,
                    version: 2,
                }
            )
            .is_none(),
            "unqualified dialect version must never be invented"
        );
    }
    Ok(())
}

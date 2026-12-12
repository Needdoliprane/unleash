// SPDX-License-Identifier: Apache-2.0
//! Tests de régression `AUD-UNL-010` & `AUD-X-010` :
//! - Le preset `ProviderKind::AifmRelay` produit une route et une requête conversation gelée valide ;
//! - `canonical_utf8_json_bytes_for` dans `aifm_relay` suit `serde_json`/ryu pour les flottants `< 1e-4`.

use unleash_domain::{DataLocality, Sha256Digest};
use unleash_model_router::aifm_relay::{
    HEADER_REQUEST_DIGEST_MODE, REQUEST_DIGEST_MODE_RAW_BYTES_V1, canonical_utf8_json_bytes_for,
};
use unleash_model_router::catalog::preset_for;
use unleash_model_router::conversation_transport::{
    ConversationDialect, ConversationHistory, ConversationLimits, ConversationMessage,
    ConversationRole, FrozenRemoteConversationRequest,
};
use unleash_model_router::transport::ProfileRef;
use unleash_protocol::provider_profile::{PlacementClass, ProviderKind, SetProviderProfilePayload};

#[test]
fn t_aud_unl_010_aifm_relay_preset_builds_valid_frozen_conversation_request() {
    let spec = preset_for(ProviderKind::AifmRelay).expect("AifmRelay preset must exist");
    assert_eq!(spec.default_placement, PlacementClass::SelfHostedPrivate);
    assert!(
        !spec
            .default_endpoint
            .ends_with("/internal/v1/worker-missions/llm-relay"),
        "preset endpoint must target OpenAI /v1 gateway, not worker-missions.v2 mTLS path"
    );

    let default_model = *spec
        .suggested_models
        .first()
        .expect("AifmRelay preset must expose at least one suggested model");
    let payload: SetProviderProfilePayload = serde_json::from_value(serde_json::json!({
        "provider_kind": "aifm_relay",
        "dialect": { "kind": "openai_chat_completions", "version": 1 },
        "placement_class": "self_hosted_private",
        "endpoint": spec.default_endpoint,
        "model": default_model,
        "locality": "approved_remote",
        "server_management": "user_managed",
        "auth": { "kind": "none" },
        "limits": {
            "max_inflight": spec.default_max_inflight,
            "connect_timeout_ms": 2000,
            "queue_timeout_ms": 1000,
            "load_timeout_ms": 5000,
            "first_token_timeout_ms": 10000,
            "generation_timeout_ms": 30000
        },
        "declared_capabilities": ["text"],
        "pricing": { "kind": "none_local" }
    }))
    .expect("preset SetProviderProfilePayload must validate");
    let chat_endpoint = payload
        .endpoint_destination()
        .expect("endpoint_destination")
        .remote_chat_completions_endpoint()
        .expect("remote_chat_completions_endpoint must succeed");
    assert!(
        chat_endpoint.ends_with("/v1/chat/completions"),
        "expected /v1/chat/completions route, got {chat_endpoint}"
    );

    let history = ConversationHistory::new(vec![ConversationMessage {
        role: ConversationRole::User,
        content: "ping".to_owned(),
    }])
    .expect("history");
    let profile = ProfileRef::new(
        "aifm-relay-test-profile",
        1,
        Sha256Digest::from_bytes(b"aifm-relay-test-profile"),
    )
    .expect("profile");
    let limits = ConversationLimits {
        connect_ms: 2_000,
        total_ms: 10_000,
        output_tokens: 128,
        load_ms: 5_000,
        first_token_ms: 2_000,
        generation_ms: 5_000,
    };
    let frozen = FrozenRemoteConversationRequest::new(
        &chat_endpoint,
        "aifm_relay",
        ConversationDialect::OpenaiChatCompletions,
        default_model,
        profile,
        None,
        DataLocality::ApprovedRemote,
        &history,
        limits,
    );
    assert!(
        frozen.is_ok(),
        "AifmRelay preset must freeze cleanly into FrozenRemoteConversationRequest: {frozen:?}"
    );
}

#[test]
fn t_aud_x_010_aifm_relay_canonical_matches_ryu_for_small_floats() {
    assert_eq!(HEADER_REQUEST_DIGEST_MODE, "X-Request-Digest-Mode");
    assert_eq!(REQUEST_DIGEST_MODE_RAW_BYTES_V1, "raw-bytes-v1");

    let payload = serde_json::json!({
        "temperature": 1e-5_f64,
        "epsilon": 1e-7_f64,
        "integral": 2.0_f64,
    });
    let bytes = canonical_utf8_json_bytes_for(&payload).expect("canonical bytes");
    let s = String::from_utf8(bytes).expect("utf8");
    // Aligné sur serde_json/ryu d'AIFM C12 Rust (`0.00001` et non `1e-05` CPython).
    assert_eq!(
        s,
        r#"{"epsilon":1e-7,"integral":2.0,"temperature":0.00001}"#
    );
}

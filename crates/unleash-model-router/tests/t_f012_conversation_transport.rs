// SPDX-License-Identifier: Apache-2.0
//! Explicit conversation history, bounds and native request contract.
use unleash_domain::{DataLocality, Sha256Digest};
use unleash_model_router::conversation_transport::{
    ConversationDialect, ConversationHistory, ConversationLimits, ConversationMessage,
    ConversationRole, FrozenRemoteConversationRequest,
};
use unleash_model_router::transport::ProfileRef;
type TestResult = Result<(), Box<dyn std::error::Error>>;
fn history() -> Result<ConversationHistory, unleash_model_router::transport::TransportError> {
    ConversationHistory::new(vec![
        ConversationMessage {
            role: ConversationRole::User,
            content: "Bonjour".into(),
        },
        ConversationMessage {
            role: ConversationRole::Assistant,
            content: "Bonjour Louis".into(),
        },
        ConversationMessage {
            role: ConversationRole::User,
            content: "Résume".into(),
        },
    ])
}
fn limits() -> ConversationLimits {
    ConversationLimits {
        connect_ms: 2000,
        total_ms: 60000,
        output_tokens: 4096,
        load_ms: 60_000,
        first_token_ms: 60_000,
        generation_ms: 60_000,
    }
}
fn profile() -> Result<ProfileRef, unleash_model_router::transport::TransportError> {
    ProfileRef::new(
        "fixture-profile",
        1,
        Sha256Digest::from_bytes(b"fixture-profile"),
    )
}
#[test]
fn history_is_bounded_and_roles_stay_separate() -> TestResult {
    assert!(ConversationHistory::new(vec![]).is_err());
    assert!(
        ConversationHistory::new(vec![ConversationMessage {
            role: ConversationRole::Assistant,
            content: "x".into()
        }])
        .is_err()
    );
    assert!(
        ConversationHistory::new(vec![ConversationMessage {
            role: ConversationRole::User,
            content: "x".repeat(65537)
        }])
        .is_err()
    );
    assert!(
        ConversationHistory::new(vec![ConversationMessage {
            role: ConversationRole::User,
            content: "  ".into()
        }])
        .is_err()
    );
    assert_eq!(history()?.messages().len(), 3);
    Ok(())
}
#[test]
fn native_bodies_keep_history_and_do_not_delegate_tools() -> TestResult {
    for (dialect, path, key) in [
        (
            ConversationDialect::OpenaiResponses,
            "/v1/responses",
            "input",
        ),
        (
            ConversationDialect::AnthropicMessages,
            "/v1/messages",
            "messages",
        ),
        (
            ConversationDialect::OpenaiChatCompletions,
            "/v1/chat/completions",
            "messages",
        ),
    ] {
        let request = FrozenRemoteConversationRequest::new(
            &format!("https://fixture.invalid{path}"),
            "fixture-provider",
            dialect,
            "fixture-model",
            profile()?,
            None,
            DataLocality::ApprovedRemote,
            &history()?,
            limits(),
        )?;
        let body = request.request_body();
        assert_eq!(
            body.pointer(&format!("/{key}/0/role"))
                .and_then(serde_json::Value::as_str),
            Some("user")
        );
        assert_eq!(
            body.pointer(&format!("/{key}/1/role"))
                .and_then(serde_json::Value::as_str),
            Some("assistant")
        );
        assert_eq!(
            body.pointer(&format!("/{key}/2/content"))
                .and_then(serde_json::Value::as_str),
            Some("Résume")
        );
        assert_eq!(
            body.get("model").and_then(serde_json::Value::as_str),
            Some("fixture-model")
        );
        assert_eq!(
            body.get("stream").and_then(serde_json::Value::as_bool),
            Some(true)
        );
        assert!(body.get("tools").is_none());
        assert!(body.get("previous_response_id").is_none());
        assert_eq!(request.resources().len(), 2);
        assert!(request.secret_refs().is_empty());
        assert!(request.payload_digest().is_ok());
    }
    let body = history()?.ollama_body("fixture-model", limits())?;
    assert_eq!(
        body.pointer("/options/num_predict")
            .and_then(serde_json::Value::as_u64),
        Some(4096)
    );
    assert_eq!(
        body.pointer("/messages/1/role")
            .and_then(serde_json::Value::as_str),
        Some("assistant")
    );
    assert!(body.get("tools").is_none());
    Ok(())
}
#[test]
fn remote_routes_and_limits_fail_closed() -> TestResult {
    for endpoint in [
        "http://fixture.invalid/v1/responses",
        "https://u:p@fixture.invalid/v1/responses",
        "https://fixture.invalid/v1/responses?q=x",
        "https://fixture.invalid/v1/responses#x",
        "https://fixture.invalid/wrong",
    ] {
        assert!(
            FrozenRemoteConversationRequest::new(
                endpoint,
                "fixture-provider",
                ConversationDialect::OpenaiResponses,
                "fixture-model",
                profile()?,
                None,
                DataLocality::ApprovedRemote,
                &history()?,
                limits()
            )
            .is_err()
        );
    }
    for bounds in [
        ConversationLimits {
            output_tokens: 0,
            ..limits()
        },
        ConversationLimits {
            output_tokens: 4097,
            ..limits()
        },
        ConversationLimits {
            total_ms: 60001,
            ..limits()
        },
    ] {
        assert!(history()?.ollama_body("fixture-model", bounds).is_err());
    }
    assert!(
        FrozenRemoteConversationRequest::new(
            "https://fixture.invalid/v1/responses",
            "fixture-provider",
            ConversationDialect::OpenaiResponses,
            "fixture-model",
            profile()?,
            None,
            DataLocality::LocalOnly,
            &history()?,
            limits()
        )
        .is_err()
    );
    Ok(())
}

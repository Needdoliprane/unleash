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

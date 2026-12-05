// SPDX-License-Identifier: Apache-2.0
//! T-F006-003 / REQ-COMP-003 — qualified action coordinates for an empty visual draft.

use serde_json::{Value, json};
use unleash_protocol::dto::workflows_auto::ListWorkflowsResponse;

fn response(entry: &Value) -> Value {
    json!({"items": [], "action_catalogue": [entry]})
}

fn entry() -> Value {
    json!({
        "operation_id": "demo.data.observe", "operation_version": 1,
        "execution_support": "qualified_local_replay"
    })
}

#[test]
fn t_f006_003_action_catalogue_is_independent_of_draft_items() {
    let source = response(&entry());
    let parsed = serde_json::from_value::<ListWorkflowsResponse>(source.clone())
        .expect("qualified catalogue with no draft items");
    assert_eq!(
        serde_json::to_value(parsed).expect("serializable catalogue"),
        source
    );
    assert!(serde_json::from_value::<ListWorkflowsResponse>(json!({"items": []})).is_ok());
}

#[test]
fn t_f006_003_action_catalogue_preserves_support_and_unavailability() {
    for source in [
        response(&json!({
            "operation_id": "workflow.input.acquire", "operation_version": 1,
            "execution_support": "publication_only"
        })),
        response(&json!({
            "operation_id": "demo.data.render", "operation_version": 1,
            "execution_support": "unavailable", "unavailable_reason": "No local producer"
        })),
    ] {
        let parsed = serde_json::from_value::<ListWorkflowsResponse>(source.clone())
            .expect("qualified support status");
        assert_eq!(
            serde_json::to_value(parsed).expect("serializable catalogue"),
            source
        );
    }
}

#[test]
fn t_f006_003_action_catalogue_rejects_unqualified_wire_claims() {
    for (field, value) in [
        ("extra", json!(true)),
        ("operation_id", json!(" ")),
        ("operation_version", json!(0)),
        ("operation_version", json!(9_007_199_254_740_992_u64)),
        ("execution_support", json!("executable")),
        ("unavailable_reason", json!("fabricated restriction")),
        ("unavailable_reason", json!(null)),
    ] {
        let mut candidate = entry();
        candidate
            .as_object_mut()
            .expect("catalogue entry fixture is an object")
            .insert(field.to_owned(), value);
        assert!(
            serde_json::from_value::<ListWorkflowsResponse>(response(&candidate)).is_err(),
            "{field}"
        );
    }
    let mut missing_reason = entry();
    missing_reason
        .as_object_mut()
        .expect("catalogue entry fixture is an object")
        .insert("execution_support".to_owned(), json!("unavailable"));
    assert!(serde_json::from_value::<ListWorkflowsResponse>(response(&missing_reason)).is_err());
}

// SPDX-License-Identifier: Apache-2.0
//! T-F005-008 — strict wire coordinates for observed workflow activations.

use serde_json::{Value, json};
use unleash_protocol::workflow_step::WorkflowStepProjection;

fn step() -> Value {
    json!({
        "step_id":"00000000-0000-0000-0000-000000000001",
        "definition_node_id":"inspect",
        "iteration_vector":[0,3],"step_attempt":2,"state":"waiting_evidence","revision":7
    })
}

#[test]
fn t_f005_008_step_wire_accepts_exact_coordinates() {
    let source = step();
    let parsed = serde_json::from_value::<WorkflowStepProjection>(source.clone())
        .expect("valid observation");
    assert_eq!(
        serde_json::to_value(parsed).expect("serializable observation"),
        source
    );
}

#[test]
fn t_f005_008_step_wire_accepts_retained_facts() {
    let mut source = step();
    let fields = source.as_object_mut().expect("workflow step object");
    fields.insert("state".into(), json!("failed"));
    fields.insert("duration_ms".into(), json!(0));
    fields.insert("failure_code".into(), json!("CONTRACT_VIOLATION"));
    let parsed = serde_json::from_value::<WorkflowStepProjection>(source.clone())
        .expect("exact same-attempt duration and observed failure");
    assert_eq!(
        serde_json::to_value(parsed).expect("serializable observation"),
        source
    );

    let mut pending = step();
    pending
        .as_object_mut()
        .expect("workflow step object")
        .insert("approval_required".into(), json!(true));
    let parsed = serde_json::from_value::<WorkflowStepProjection>(pending.clone())
        .expect("observed broker approval requirement");
    assert_eq!(
        serde_json::to_value(parsed).expect("serializable observation"),
        pending
    );
}

#[test]
fn t_f005_008_step_wire_rejects_unknown_fields_and_invalid_coordinates() {
    for (field, value) in [
        ("extra", json!(true)),
        ("step_attempt", json!(0)),
        ("iteration_vector", json!([-1])),
        ("state", json!("estimated_running")),
        ("revision", json!(9_007_199_254_740_992_u64)),
        ("step_id", json!("00000000-0000-0000-0000-000000000000")),
        ("definition_node_id", json!(" ")),
        ("duration_ms", json!(-1)),
        ("duration_ms", json!(null)),
        ("duration_ms", json!(9_007_199_254_740_992_u64)),
        ("approval_required", json!(false)),
        ("approval_required", json!(null)),
        ("failure_code", json!(" ")),
        ("failure_code", json!(null)),
    ] {
        let mut source = step();
        source
            .as_object_mut()
            .expect("object")
            .insert(field.to_owned(), value);
        assert!(
            serde_json::from_value::<WorkflowStepProjection>(source).is_err(),
            "{field}"
        );
    }
}

#[test]
fn t_f005_008_step_wire_rejects_false_coverage_and_nonterminal_observation() {
    use unleash_protocol::workflow_step::{WorkflowStepsCoverage, WorkflowTerminalObservation};
    assert!(
        serde_json::from_value::<WorkflowStepsCoverage>(json!({"status":"complete","limit":1000}))
            .is_ok()
    );
    for value in [
        json!({"status":"complete","limit":0}),
        json!({"status":"complete","limit":1001}),
        json!({"status":"estimated","limit":1000}),
        json!({"status":"complete","limit":1000,"total":3}),
    ] {
        assert!(serde_json::from_value::<WorkflowStepsCoverage>(value).is_err());
    }
    let source = json!({
        "event_id":"00000000-0000-0000-0000-000000000001",
        "event_type":"RunTerminated","definition_node_id":"stop","state":"failed",
        "observed_at_ms":42,"revision":3,"code":"STOP","message":"Arrêt local"
    });
    let parsed = serde_json::from_value::<WorkflowTerminalObservation>(source.clone())
        .expect("retained terminal observation");
    assert_eq!(
        serde_json::to_value(parsed).expect("serializable observation"),
        source
    );
    for (field, value) in [
        ("state", json!("running")),
        ("revision", json!(9_007_199_254_740_992_u64)),
        ("event_type", json!("WorkerClaimedSuccess")),
        ("extra", json!(true)),
    ] {
        let mut candidate = source.clone();
        candidate
            .as_object_mut()
            .expect("object")
            .insert(field.to_owned(), value);
        assert!(
            serde_json::from_value::<WorkflowTerminalObservation>(candidate).is_err(),
            "{field}"
        );
    }
}

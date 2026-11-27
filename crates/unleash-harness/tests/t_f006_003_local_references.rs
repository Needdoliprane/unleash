//! T-F006-003 / AC-F006-003 / REQ-COMP-003 — références internes au workflow.

#![allow(clippy::expect_used)]

use serde_json::{Value, json};
use unleash_harness::ast::{Definition, decode};
use unleash_harness::compiler::{
    LocalReferenceDiagnostic, LocalReferenceProblem, validate_local_references,
};

fn workflow(body: Value) -> Value {
    json!({
        "schema_version": "unleash.workflow.v1",
        "workflow_id": "fixture.references",
        "version": 1,
        "name": "Références locales",
        "description": "Définition synthétique",
        "bindings": {"worker": {"mode": "fixed", "role": {"id": "role.worker", "version": 1}}},
        "budget": {
            "max_duration_seconds": 1,
            "max_step_activations": 16,
            "max_llm_calls": 1,
            "max_output_tokens": 1,
            "max_cost_microusd": 1,
            "max_agent_executions": 1
        },
        "body": body,
        "completion": {"success_when": {"op": "exists", "path": "/facts/done"}}
    })
}

fn definition(document: &Value) -> Definition {
    let bytes = serde_json::to_vec(document).expect("fixture JSON");
    decode(&bytes).expect("fixture conforme au schéma")
}

fn fail(id: &str) -> Value {
    json!({"id": id, "kind": "fail", "code": "NO", "message": "Échec"})
}

#[test]
fn points_to_the_second_node_with_the_same_id() {
    let document = workflow(json!({
        "id": "delivery",
        "kind": "sequence",
        "steps": [fail("step"), fail("step")]
    }));

    assert_eq!(
        validate_local_references(&definition(&document)),
        [LocalReferenceDiagnostic {
            pointer: "/body/steps/1/id".to_owned(),
            problem: LocalReferenceProblem::DuplicateNode("step".parse().expect("ID")),
        }]
    );
}

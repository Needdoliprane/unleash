// SPDX-License-Identifier: Apache-2.0
//! T-F006-003 / AC-F006-003 / REQ-COMP-003 — références internes au workflow.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "Les tests construisent les objets et les chemins indexés."
)]

use serde_json::{Value, json};
use unleash_harness::ast::{Definition, decode};
use unleash_harness::compiler::{
    LocalReferenceDiagnostic, LocalReferenceProblem, validate_local_references,
};
use unleash_harness::values::Root;

fn workflow(body: &Value) -> Value {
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

fn task(id: &str, binding: &str, inputs: &Value) -> Value {
    json!({
        "id": id,
        "kind": "task",
        "task_type": "execute_skill",
        "binding": binding,
        "scope_key": "fixture",
        "inputs": inputs,
        "timeout_seconds": 1,
        "max_attempts": 1
    })
}

fn action(id: &str, inputs: &Value) -> Value {
    json!({
        "id": id,
        "kind": "action",
        "operation": {"id": "fixture.observe", "version": 1},
        "contract_profile": {"id": "fixture.contract", "version": 1},
        "scope_key": "fixture",
        "inputs": inputs,
        "timeout_seconds": 1,
        "max_attempts": 1,
        "retry_policy": "never"
    })
}

fn automation(profile: &str, body: &Value) -> Value {
    let mut document = workflow(body);
    document["schema_version"] = json!(profile);
    document["model_policy"] = json!("forbidden");
    document["bindings"] = json!({});
    document["budget"] = json!({
        "max_duration_seconds": 1,
        "max_step_activations": 16,
        "max_llm_calls": 0,
        "max_output_tokens": 0,
        "max_cost_microusd": 0,
        "max_agent_executions": 0,
        "max_concurrent_action_executions": 1
    });
    document
}

fn unknown_node(pointer: &str, node_id: &str, root: Root) -> LocalReferenceDiagnostic {
    LocalReferenceDiagnostic {
        pointer: pointer.to_owned(),
        problem: LocalReferenceProblem::UnknownNode {
            node_id: node_id.to_owned(),
            root,
        },
    }
}

#[test]
fn points_to_the_second_node_with_the_same_id() {
    let document = workflow(&json!({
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

#[test]
fn points_to_the_missing_task_binding() {
    let document = workflow(&task("prepare", "missing", &json!({})));

    assert_eq!(
        validate_local_references(&definition(&document)),
        [LocalReferenceDiagnostic {
            pointer: "/body/binding".to_owned(),
            problem: LocalReferenceProblem::UnknownBinding("missing".parse().expect("slot")),
        }]
    );
}

#[test]
fn accepts_declared_bindings_and_forward_node_references() {
    let inputs = json!({
        "literal_path": "/results/ghost/outputs/done",
        "literal_object": {"source": "path", "path": "/results/ghost/outputs/done"}
    });
    let mut document = workflow(&json!({
        "id": "choose",
        "kind": "choice",
        "cases": [{
            "when": {"op": "exists", "path": "/results/first/outputs/done"},
            "then": task("first", "late-worker", &inputs)
        }],
        "otherwise": task("fallback", "worker", &json!({}))
    }));
    document["bindings"]["late-worker"] = json!({
        "mode": "late",
        "level": "N",
        "capability_ceiling": ["fixture.inspect"],
        "contract_profile": {"id": "fixture.contract", "version": 1}
    });

    let diagnostics = validate_local_references(&definition(&document));
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
}

#[test]
fn reports_missing_nodes_in_nested_guards_in_workflow_order() {
    let mut document = workflow(&json!({
        "id": "delivery",
        "kind": "sequence",
        "steps": [{
            "id": "choose",
            "kind": "choice",
            "cases": [{
                "when": {"op": "all", "terms": [
                    {"op": "exists", "path": "/results"},
                    {"op": "not", "term": {"op": "exists", "path": "/results/missing-choice"}}
                ]},
                "then": fail("selected")
            }],
            "otherwise": fail("fallback")
        }, {
            "id": "parallel",
            "kind": "parallel",
            "join": "all",
            "branches": [fail("first"), {
                "id": "repeat",
                "kind": "repeat",
                "body": fail("loop-leaf"),
                "until": {"op": "eq", "path": "/results/missing-repeat/outputs/done", "value": true},
                "max_iterations": 2
            }]
        }]
    }));
    document["completion"]["success_when"] = json!({
        "op": "any",
        "terms": [
            {"op": "exists", "path": "/results/missing-completion/outputs"},
            {"op": "exists", "path": "/input/done"}
        ]
    });

    assert_eq!(
        validate_local_references(&definition(&document)),
        [
            unknown_node(
                "/body/steps/0/cases/0/when/terms/1/term/path",
                "missing-choice",
                Root::Results,
            ),
            unknown_node(
                "/body/steps/1/branches/1/until/path",
                "missing-repeat",
                Root::Results,
            ),
            unknown_node(
                "/completion/success_when/terms/0/path",
                "missing-completion",
                Root::Results,
            ),
        ]
    );
}

#[test]
fn reports_v1_1_action_paths_and_ignores_the_same_literal() {
    let inputs = json!({
        "z": {"source": "path", "path": "/results/missing-z"},
        "literal": {"source": "literal", "value": "/results/missing-z"},
        "a/~": {"source": "path", "path": "/results/missing~1a/outputs/value"}
    });
    let document = automation("unleash.workflow.v1.1", &action("observe", &inputs));

    assert_eq!(
        validate_local_references(&definition(&document)),
        [
            unknown_node("/body/inputs/a~1~0/path", "missing/a", Root::Results),
            unknown_node("/body/inputs/z/path", "missing-z", Root::Results),
        ]
    );
}

#[test]
fn visits_v1_2_iteration_source_body_and_after_batch() {
    let document = automation(
        "unleash.workflow.v1.2",
        &json!({
            "id": "rows",
            "kind": "for_each",
            "items": {"source": "path", "path": "/items/missing-source/value"},
            "body": action("row", &json!({
                "value": {"source": "path", "path": "/items/rows/value"},
                "result": {"source": "path", "path": "/results/missing-row/outputs"}
            })),
            "after_batch": action("batch", &json!({
                "batch": {"source": "path", "path": "/items/missing-batch/batch"}
            })),
            "max_items": 2,
            "batch_size": 1
        }),
    );

    assert_eq!(
        validate_local_references(&definition(&document)),
        [
            unknown_node("/body/items/path", "missing-source", Root::Items),
            unknown_node(
                "/body/body/inputs/result/path",
                "missing-row",
                Root::Results,
            ),
            unknown_node(
                "/body/after_batch/inputs/batch/path",
                "missing-batch",
                Root::Items,
            ),
        ]
    );
}

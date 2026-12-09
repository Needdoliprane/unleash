// SPDX-License-Identifier: Apache-2.0
//! T-F006-004 / AC-F006-004 / REQ-COMP-004 — domination et portées des résultats.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "Les tests construisent des définitions synthétiques."
)]

use serde_json::{Value, json};
use unleash_harness::ast::{Definition, decode};
use unleash_harness::compiler::{
    ResultVisibilityDiagnostic, ResultVisibilityProblem, validate_local_references,
    validate_result_visibility,
};

fn workflow(body: &Value) -> Value {
    json!({
        "schema_version": "unleash.workflow.v1",
        "workflow_id": "fixture.visibility",
        "version": 1,
        "name": "Visibilité des résultats",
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
        "completion": {"success_when": exists("/facts/done")}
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

fn definition(document: &Value) -> Definition {
    let bytes = serde_json::to_vec(document).expect("fixture JSON");
    let definition = decode(&bytes).expect("fixture conforme au profil");
    let local = validate_local_references(&definition);
    assert!(local.is_empty(), "références locales invalides : {local:?}");
    definition
}

fn exists(path: &str) -> Value {
    json!({"op": "exists", "path": path})
}

fn task(id: &str) -> Value {
    json!({
        "id": id,
        "kind": "task",
        "task_type": "execute_skill",
        "binding": "worker",
        "scope_key": "fixture",
        "inputs": {},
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

#[test]
fn v1_choice_guard_requires_the_producer_to_finish_first() {
    let read = exists("/results/first/outputs/done");
    let early = workflow(&json!({
        "id": "choose",
        "kind": "choice",
        "cases": [{"when": read, "then": task("first")}],
        "otherwise": task("fallback")
    }));
    let after = workflow(&json!({
        "id": "sequence",
        "kind": "sequence",
        "steps": [task("first"), {
            "id": "choose",
            "kind": "choice",
            "cases": [{"when": read, "then": task("second")}],
            "otherwise": task("fallback")
        }]
    }));

    assert!(validate_result_visibility(&definition(&after)).is_empty());
    assert_eq!(
        validate_result_visibility(&definition(&early)),
        [ResultVisibilityDiagnostic {
            pointer: "/body/cases/0/when/path".to_owned(),
            problem: ResultVisibilityProblem::NotDominated("first".parse().expect("ID")),
        }],
    );
}

#[test]
fn v1_1_parallel_results_are_read_through_the_joined_block() {
    let producer = action("producer", &json!({}));
    let cross_branch = automation(
        "unleash.workflow.v1.1",
        &json!({
            "id": "fork",
            "kind": "parallel",
            "join": "all",
            "branches": [producer, action("consumer", &json!({
                "observation": {"source": "path", "path": "/results/producer/outputs/done"}
            }))]
        }),
    );
    let after_join = automation(
        "unleash.workflow.v1.1",
        &json!({
            "id": "sequence",
            "kind": "sequence",
            "steps": [{
                "id": "fork",
                "kind": "parallel",
                "join": "all",
                "branches": [producer, action("independent", &json!({}))]
            }, action("consumer", &json!({
                "observation": {
                    "source": "path",
                    "path": "/results/fork/outputs/branches/producer/outputs/done"
                }
            }))]
        }),
    );

    assert!(validate_result_visibility(&definition(&after_join)).is_empty());
    assert_eq!(
        validate_result_visibility(&definition(&cross_branch)),
        [ResultVisibilityDiagnostic {
            pointer: "/body/branches/1/inputs/observation/path".to_owned(),
            problem: ResultVisibilityProblem::CrossBranchRead("producer".parse().expect("ID")),
        }],
    );
}

#[test]
fn v1_2_completion_reads_the_aggregate_of_for_each() {
    let mut item_local = automation(
        "unleash.workflow.v1.2",
        &json!({
            "id": "rows",
            "kind": "for_each",
            "items": {"source": "path", "path": "/input/rows"},
            "max_items": 2,
            "batch_size": 1,
            "body": action("row", &json!({}))
        }),
    );
    item_local["completion"]["success_when"] = exists("/results/row/outputs/done");
    let mut aggregate = item_local.clone();
    aggregate["completion"]["success_when"] = exists("/results/rows/outputs/all_items_completed");

    assert!(validate_result_visibility(&definition(&aggregate)).is_empty());
    assert_eq!(
        validate_result_visibility(&definition(&item_local)),
        [ResultVisibilityDiagnostic {
            pointer: "/completion/success_when/path".to_owned(),
            problem: ResultVisibilityProblem::IterationLocalRead("row".parse().expect("ID")),
        }],
    );
}

#[test]
fn v1_2_for_each_body_reads_the_item_and_after_batch_reads_only_the_batch() {
    let mut document = automation(
        "unleash.workflow.v1.2",
        &json!({
            "id": "rows",
            "kind": "for_each",
            "items": {"source": "path", "path": "/input/rows"},
            "max_items": 2,
            "batch_size": 1,
            "body": action("read-row", &json!({
                "row": {"source": "path", "path": "/items/rows/value"},
                "index": {"source": "path", "path": "/items/rows/index"},
                "digest": {"source": "path", "path": "/items/rows/item_digest"},
                "revision": {"source": "path", "path": "/items/rows/data_revision_ref"}
            })),
            "after_batch": action("read-batch", &json!({
                "batch": {"source": "path", "path": "/items/rows/batch"}
            }))
        }),
    );
    assert!(validate_result_visibility(&definition(&document)).is_empty());

    document["body"]["after_batch"]["inputs"]["batch"]["path"] = json!("/items/rows/value");
    assert_eq!(
        validate_result_visibility(&definition(&document)),
        [ResultVisibilityDiagnostic {
            pointer: "/body/after_batch/inputs/batch/path".to_owned(),
            problem: ResultVisibilityProblem::IterationLocalRead("rows".parse().expect("ID")),
        }],
    );
}

#[test]
fn v1_2_nested_for_each_reads_enclosing_items_and_rejects_out_of_scope_paths() {
    let mut document = automation(
        "unleash.workflow.v1.2",
        &json!({
            "id": "sequence",
            "kind": "sequence",
            "steps": [{
                "id": "rows",
                "kind": "for_each",
                "items": {"source": "path", "path": "/input/rows"},
                "max_items": 2,
                "batch_size": 1,
                "body": {
                    "id": "children",
                    "kind": "for_each",
                    "items": {"source": "path", "path": "/items/rows/value/children"},
                    "max_items": 2,
                    "batch_size": 1,
                    "body": action("read-child", &json!({
                        "row": {"source": "path", "path": "/items/rows/value"},
                        "child": {"source": "path", "path": "/items/children/value"}
                    })),
                    "after_batch": action("read-child-batch", &json!({
                        "row": {"source": "path", "path": "/items/rows/index"},
                        "count": {"source": "path", "path": "/items/children/batch/completed_count"}
                    }))
                }
            }, action("outside", &json!({
                "row": {"source": "path", "path": "/input/rows"}
            }))]
        }),
    );
    assert!(validate_result_visibility(&definition(&document)).is_empty());

    document["body"]["steps"][0]["body"]["items"]["path"] = json!("/items/children/value");
    document["body"]["steps"][1]["inputs"]["row"]["path"] = json!("/items/rows/value");
    document["completion"]["success_when"] = exists("/items/children/value");
    assert_eq!(
        validate_result_visibility(&definition(&document)),
        [
            ResultVisibilityDiagnostic {
                pointer: "/body/steps/0/body/items/path".to_owned(),
                problem: ResultVisibilityProblem::IterationLocalRead(
                    "children".parse().expect("ID"),
                ),
            },
            ResultVisibilityDiagnostic {
                pointer: "/body/steps/1/inputs/row/path".to_owned(),
                problem: ResultVisibilityProblem::IterationLocalRead("rows".parse().expect("ID")),
            },
            ResultVisibilityDiagnostic {
                pointer: "/completion/success_when/path".to_owned(),
                problem: ResultVisibilityProblem::IterationLocalRead(
                    "children".parse().expect("ID"),
                ),
            },
        ],
    );
}

#[test]
fn v1_2_for_each_body_reads_the_whole_item_object() {
    let mut document = automation(
        "unleash.workflow.v1.2",
        &json!({
            "id": "rows",
            "kind": "for_each",
            "items": {"source": "path", "path": "/input/rows"},
            "max_items": 2,
            "batch_size": 1,
            "body": action("read-row", &json!({
                "row": {"source": "path", "path": "/items/rows"}
            })),
            "after_batch": action("read-batch", &json!({
                "batch": {"source": "path", "path": "/items/rows/batch"}
            }))
        }),
    );
    let diagnostics = validate_result_visibility(&definition(&document));
    assert!(
        diagnostics.is_empty(),
        "lecture de la ligne entière : {diagnostics:?}"
    );

    document["body"]["after_batch"]["inputs"]["batch"]["path"] = json!("/items/rows");
    assert_eq!(
        validate_result_visibility(&definition(&document)),
        [ResultVisibilityDiagnostic {
            pointer: "/body/after_batch/inputs/batch/path".to_owned(),
            problem: ResultVisibilityProblem::IterationLocalRead("rows".parse().expect("ID")),
        }],
    );
}

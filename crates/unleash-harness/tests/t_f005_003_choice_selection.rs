// SPDX-License-Identifier: Apache-2.0
//! T-F005-003 / AC-F005-003 / REQ-WF-003 — sélection ordonnée du nœud choice.

use std::cell::RefCell;

use serde_json::{Value, json};
use unleash_harness::{
    ast::{ChoiceNode, Definition, GuardOp, NodeKind, decode},
    engine::{
        guard::{GuardTypeError, ProjectionRead},
        workflow::{ChoiceSelection, select_choice},
    },
    values::ProjectionPath,
};

fn leaf(id: &str) -> Value {
    json!({"id": id, "kind": "fail", "code": "FIXTURE", "message": "Feuille de fixture"})
}

fn choice_fixture(names: &[&str]) -> Result<Definition, Box<dyn std::error::Error>> {
    let cases: Vec<_> = names
        .iter()
        .map(|id| {
            json!({
                "when": {"op": "gte", "path": format!("/facts/{id}"), "value": 1},
                "then": leaf(id),
            })
        })
        .collect();
    let document = json!({
        "schema_version": "unleash.workflow.v1.1",
        "workflow_id": "workflow.choice-fixture",
        "version": 1,
        "name": "Choix ordonné",
        "description": "Sélection d'une branche sur des faits de fixture",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 60,
            "max_step_activations": 5,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 1,
        },
        "body": {
            "id": "choose",
            "kind": "choice",
            "cases": cases,
            "otherwise": leaf("fallback"),
        },
        "completion": {"success_when": {"op": "exists", "path": "/facts/done"}},
    });
    let bytes = serde_json::to_vec(&document)?;
    Ok(decode(&bytes)?)
}

fn assert_selection<'a>(
    choice: &'a ChoiceNode,
    projection: &Value,
    expected: &Result<ChoiceSelection<'a>, GuardTypeError>,
    expected_reads: &[&str],
) {
    let reads = RefCell::new(Vec::new());
    let selection = select_choice(choice, &|path: &ProjectionPath| {
        reads.borrow_mut().push(path.as_str().to_owned());
        projection
            .pointer(path.as_str())
            .map_or(ProjectionRead::Unknown, ProjectionRead::Present)
    });

    assert_eq!(&selection, expected, "sélection sur {projection}");
    assert_eq!(
        reads.into_inner(),
        expected_reads,
        "lectures sur {projection}"
    );
}

#[test]
fn t_f005_003_choice_selection() -> Result<(), Box<dyn std::error::Error>> {
    use ChoiceSelection::{Selected, Suspended};

    let short = choice_fixture(&["first", "second"])?;
    let long = choice_fixture(&["first", "second", "third"])?;
    let (NodeKind::Choice(two), NodeKind::Choice(three)) =
        (short.body().kind(), long.body().kind())
    else {
        return Err("nœuds choice attendus dans les deux fixtures".into());
    };
    let mut cases = two.cases();
    let first = cases.next().ok_or("premier cas absent")?.then();
    let second = cases.next().ok_or("deuxième cas absent")?.then();
    let second_of_three = three.cases().nth(1).ok_or("deuxième cas absent")?.then();
    let first_read = ["/facts/first"];
    let two_reads = ["/facts/first", "/facts/second"];

    assert_selection(
        three,
        &json!({"facts": {"first": 0, "second": 1, "third": 1}}),
        &Ok(Selected(second_of_three)),
        &two_reads,
    );
    assert_selection(
        two,
        &json!({"facts": {"second": 1}}),
        &Ok(Suspended),
        &first_read,
    );
    assert_selection(
        two,
        &json!({"facts": {"first": 0, "second": 1}}),
        &Ok(Selected(second)),
        &two_reads,
    );
    assert_selection(
        two,
        &json!({"facts": {"first": 1}}),
        &Ok(Selected(first)),
        &first_read,
    );
    assert_selection(
        two,
        &json!({"facts": {"first": 0, "second": 0}}),
        &Ok(Selected(two.otherwise())),
        &two_reads,
    );
    assert_selection(
        two,
        &json!({"facts": {"first": 0}}),
        &Ok(Suspended),
        &two_reads,
    );
    assert_selection(
        three,
        &json!({"facts": {"first": 0, "second": "1", "third": 1}}),
        &Err(GuardTypeError {
            path: "/facts/second".parse()?,
            operator: GuardOp::Gte,
        }),
        &two_reads,
    );
    Ok(())
}

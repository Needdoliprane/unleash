// SPDX-License-Identifier: Apache-2.0
//! Témoins de régression M250 (`185-R7`) pour `unleash-harness` :
//! - `FIAB-1390` : la réussite d'une branche de secours après arrêt d'une boucle `for_each` ne
//!   déclare `all_items_completed = true` que lorsque tous les éléments comptés ont réussi.
//! - `FIAB-1391` (garde-fous stateless R9 `choix9` / `bornes.rs` / `conservation.rs`) :
//!   gardes composites mixtes, projection d'échec d'une branche antérieure et conservation des
//!   branches concurrentes ayant consommé un reçu.

#![expect(
    clippy::unwrap_used,
    reason = "Témoins de régression isolés M250 pour unleash-harness"
)]

use serde_json::{Value, json};
use unleash_harness::{
    ast,
    engine::automation::{
        AutomationError, ModelDispatchGate, NullModelPort, builtin_replay_capabilities,
        replay::{
            ActionInvocationOutcome, BatchSummary, EffectBarrierRegistry, EffectStatus,
            ForEachExecutionResult, ReplayActionPort, ReplayExecutionBudget,
            ReplayExecutionContext, TargetObservation, execute_mechanical_replay_with_context,
            execute_mechanical_replay_with_inputs,
        },
    },
};

#[derive(Default)]
struct RecordingPort {
    calls: Vec<String>,
    completed: Vec<(String, bool)>,
}

impl ReplayActionPort for RecordingPort {
    fn execute_item(
        &mut self,
        step_id: &str,
        _index: usize,
        _item: &Value,
        _scope_key: &str,
    ) -> Result<ActionInvocationOutcome, AutomationError> {
        self.calls.push(step_id.to_owned());
        Ok(ActionInvocationOutcome {
            target: TargetObservation::UniqueMatch {
                target_id: step_id.to_owned(),
                business_identity: String::from("lot"),
            },
            effect: EffectStatus::Succeeded,
            mutation_count: 0,
        })
    }

    fn execute_batch_hook(
        &mut self,
        _step_id: &str,
        _batch: &BatchSummary,
    ) -> Result<(), AutomationError> {
        Ok(())
    }

    fn on_node_completed(&mut self, node_id: &str, succeeded: bool) {
        self.completed.push((node_id.to_owned(), succeeded));
    }
}

fn action(id: &str) -> Value {
    json!({
        "id": id,
        "kind": "action",
        "operation": {"id": "demo.data.observe", "version": 1},
        "contract_profile": {"id": "demo.contract.observe", "version": 1},
        "scope_key": "implementation",
        "inputs": {},
        "timeout_seconds": 30,
        "max_attempts": 1,
        "retry_policy": "never"
    })
}

fn stop(id: &str) -> Value {
    json!({
        "id": id,
        "kind": "fail",
        "code": "STOP",
        "message": "arrêt explicite"
    })
}

fn branch(name: &str, path: &str) -> Value {
    json!({
        "id": name,
        "kind": "choice",
        "cases": [{
            "when": {"op": "eq", "path": path, "value": true},
            "then": action(&format!("observe-{name}"))
        }],
        "otherwise": stop(&format!("stop-{name}"))
    })
}

fn par(branches: &[Value], k: usize) -> Value {
    if k == 1 {
        json!({"id": "racine", "kind": "parallel", "join": "any_success", "branches": branches})
    } else {
        json!({
            "id": "racine",
            "kind": "parallel",
            "join": "quorum",
            "required_successes": k,
            "branches": branches
        })
    }
}

fn wrap_workflow(body: &Value, success_when: &Value) -> ast::Definition {
    let wf = json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "wf.m250.r7",
        "version": 1,
        "name": "Témoin M250 R7",
        "description": "Validation FIAB-1390 et garde-fous FIAB-1391.",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 120,
            "max_step_activations": 100,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 1
        },
        "body": body,
        "completion": { "success_when": success_when }
    });
    ast::decode(&serde_json::to_vec(&wf).unwrap()).unwrap()
}

fn run_local_replay(
    body: &Value,
    guard: &Value,
    inputs: &Value,
    succeeded_keys: &[&str],
) -> (
    Result<ForEachExecutionResult, AutomationError>,
    RecordingPort,
) {
    let def = wrap_workflow(body, guard);
    let mut barrier = EffectBarrierRegistry::default();
    for suffix in succeeded_keys {
        barrier.mark_succeeded(format!("wf.m250.r7:{suffix}"));
    }
    let mut port = RecordingPort::default();
    let mut null = NullModelPort;
    let mut gate = ModelDispatchGate::forbidden(&mut null);
    let ctx = ReplayExecutionContext {
        pinned_inputs: inputs.as_object(),
        admitted_facts: None,
        ..Default::default()
    };
    let res = execute_mechanical_replay_with_context(
        &def,
        &[],
        &ctx,
        &ReplayExecutionBudget::default(),
        &mut port,
        &mut gate,
        &mut barrier,
        &builtin_replay_capabilities(),
    );
    (res, port)
}

fn route_node() -> Value {
    json!({
        "id": "etapes",
        "kind": "sequence",
        "steps": [
            action("init"),
            {
                "id": "route",
                "kind": "choice",
                "cases": [{
                    "when": {"op": "eq", "path": "/input/mode", "value": 1},
                    "then": action("premier")
                }],
                "otherwise": action("defaut")
            }
        ]
    })
}

#[test]
fn fiab_1390_partial_recovery_sets_all_items_completed_false() {
    for k in [1_usize, 2] {
        for bad in [None, Some(0_usize), Some(1), Some(2)] {
            let items = json!({
                "id": "lignes",
                "kind": "for_each",
                "items": {"source": "path", "path": "/input/donnees"},
                "max_items": 3,
                "batch_size": 1,
                "body": {
                    "id": "choix",
                    "kind": "choice",
                    "cases": [{
                        "when": {"op": "eq", "path": "/items/lignes/value/ok", "value": true},
                        "then": action("traite")
                    }],
                    "otherwise": stop("refus")
                }
            });
            let mut branches = vec![items, action("secours")];
            if k == 2 {
                branches.push(action("suite"));
            }
            let def = wrap_workflow(
                &par(&branches, k),
                &json!({"op": "exists", "path": "/results/racine/status"}),
            );
            let input = json!({
                "donnees": (0..3_usize).map(|i| json!({"ok": Some(i) != bad})).collect::<Vec<_>>()
            });
            let mut port = RecordingPort::default();
            let mut null = NullModelPort;
            let mut gate = ModelDispatchGate::forbidden(&mut null);
            let mut barrier = EffectBarrierRegistry::default();
            let result = execute_mechanical_replay_with_inputs(
                &def,
                &[],
                input.as_object(),
                &ReplayExecutionBudget::default(),
                &mut port,
                &mut gate,
                &mut barrier,
                &builtin_replay_capabilities(),
            )
            .unwrap();
            let expected_completed = bad.unwrap_or(3);
            assert_eq!(result.item_count, 3);
            assert_eq!(result.completed_count, expected_completed);
            assert_eq!(
                result.all_items_completed,
                bad.is_none(),
                "FIAB-1390: seuil={k} bad={bad:?} attendu all_items_completed={}",
                bad.is_none()
            );
            assert_eq!(result.stopped_loops.len(), usize::from(bad.is_some()));
        }
    }
}

#[test]
fn fiab_1391_stateless_replay_guards_and_prior_failure_preservation() {
    let root_ok = json!({"op": "exists", "path": "/results/racine/status"});

    // 1. Garde composite mixte (/input + /facts) n'est pas assimilée à une entrée pure.
    let mut mixed = branch("mixte", "/input/continuer");
    *mixed.pointer_mut("/cases/0/when").unwrap() = json!({
        "op": "any",
        "terms": [
            {"op": "eq", "path": "/input/continuer", "value": true},
            {"op": "eq", "path": "/facts/livraison", "value": true}
        ]
    });
    let (res, rec) = run_local_replay(
        &par(
            &[
                json!({"id": "etapes", "kind": "sequence", "steps": [action("debut"), mixed]}),
                stop("indisponible"),
            ],
            1,
        ),
        &root_ok,
        &json!({"continuer": true}),
        &["debut:root"],
    );
    assert!(res.is_ok());
    assert_eq!(rec.calls, vec!["observe-mixte"]);

    // 2. Projection d'une branche en échec antérieur dans /results/racine/outputs/branches.
    let (res, rec) = run_local_replay(
        &par(&[branch("refusee", "/input/refus"), route_node()], 1),
        &json!({"op": "eq", "path": "/results/racine/outputs/branches/refusee/status", "value": "failed"}),
        &json!({"mode": 1, "refus": false}),
        &["init:root", "premier:root"],
    );
    assert!(res.is_ok(), "FIAB-1391: échec initial projeté : {res:?}");
    assert!(rec.calls.is_empty());

    // 3. Conservation d'une branche ayant déjà consommé un reçu puis échoué.
    let mut previous = branch("refusee", "/input/refus");
    let _ = previous.as_object_mut().unwrap().insert(
        String::from("otherwise"),
        json!({
            "id": "sequenceechec",
            "kind": "sequence",
            "steps": [action("dejaeffectuee"), stop("decline")]
        }),
    );
    let (res, rec) = run_local_replay(
        &par(&[previous, route_node()], 1),
        &root_ok,
        &json!({"mode": 1, "refus": false}),
        &["dejaeffectuee:root", "init:root", "premier:root"],
    );
    assert!(res.is_ok());
    assert!(rec.calls.is_empty());
    assert!(
        rec.completed.contains(&(String::from("refusee"), false)),
        "FIAB-1391: la branche déjà terminée en échec reste tracée"
    );

    // 4. Conservation d'une branche concurrente partielle qui a consommé un reçu.
    let mut competitor = branch("rival", "/facts/livraison");
    *competitor.pointer_mut("/cases/0/then").unwrap() = json!({
        "id": "visitee",
        "kind": "sequence",
        "steps": [action("prelude"), stop("refuse")]
    });
    let (res, rec) = run_local_replay(
        &par(&[competitor, route_node()], 1),
        &root_ok,
        &json!({"mode": 1}),
        &["prelude:root", "init:root", "premier:root"],
    );
    assert!(res.is_ok());
    assert!(rec.calls.is_empty());
    assert!(
        rec.completed.contains(&(String::from("rival"), false)),
        "FIAB-1391: préserver l'historique d'une branche concurrente ayant consommé un reçu"
    );
}

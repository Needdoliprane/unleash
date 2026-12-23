// SPDX-License-Identifier: Apache-2.0
//! Témoin de régression M241 (`185-R6`) pour `unleash-harness` :
//! - `FIAB-1265` : un choix court, une répétition terminée dès le premier tour et une jointure
//!   parallèle `any_success` déjà satisfaite sans `for_each` tiennent dans leur budget effectif
//!   de 2 activations (refusé à 1, réussi à 2 et 30).

use serde_json::{Value, json};
use unleash_harness::{
    ast,
    engine::automation::{
        AutomationError, ModelDispatchGate, NullModelPort, builtin_replay_capabilities,
        replay::{
            ActionInvocationOutcome, BatchSummary, EffectBarrierRegistry, EffectStatus,
            ReplayActionPort, ReplayExecutionBudget, TargetObservation,
            execute_mechanical_replay_with_inputs,
        },
    },
};

#[derive(Default)]
struct RecordingPort(Vec<String>);

impl ReplayActionPort for RecordingPort {
    fn execute_item(
        &mut self,
        step_id: &str,
        _index: usize,
        _item: &Value,
        _scope_key: &str,
    ) -> Result<ActionInvocationOutcome, AutomationError> {
        self.0.push(step_id.to_owned());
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
}

fn action_node(id: &str) -> Value {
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

#[test]
fn fiab_1265_short_choice_repeat_and_parallel_fit_within_actual_budget() {
    let variants = [
        (
            "choice",
            json!({
                "id": "racine",
                "kind": "choice",
                "cases": [{
                    "when": {"op": "eq", "path": "/input/ok", "value": true},
                    "then": action_node("a")
                }],
                "otherwise": {
                    "id": "longue",
                    "kind": "sequence",
                    "steps": [action_node("b"), action_node("c")]
                }
            }),
        ),
        (
            "repeat",
            json!({
                "id": "racine",
                "kind": "repeat",
                "max_iterations": 4,
                "body": action_node("a"),
                "until": {"op": "eq", "path": "/results/a/status", "value": "succeeded"}
            }),
        ),
        (
            "parallel",
            json!({
                "id": "racine",
                "kind": "parallel",
                "join": "any_success",
                "branches": [action_node("a"), action_node("b"), action_node("c")]
            }),
        ),
    ];

    for (label, body) in variants {
        let workflow = json!({
            "schema_version": "unleash.workflow.v1.2",
            "workflow_id": "demo.rapide",
            "version": 1,
            "name": "Mesure FIAB-1265",
            "description": "Deux activations utiles",
            "model_policy": "forbidden",
            "bindings": {},
            "budget": {
                "max_duration_seconds": 120,
                "max_step_activations": 30,
                "max_llm_calls": 0,
                "max_output_tokens": 0,
                "max_cost_microusd": 0,
                "max_agent_executions": 0,
                "max_concurrent_action_executions": 1
            },
            "body": body,
            "completion": {
                "success_when": {"op": "exists", "path": "/results/racine/status"}
            }
        });
        let definition = ast::decode(&serde_json::to_vec(&workflow).unwrap()).unwrap();
        let input = json!({"ok": true});

        for cap in [30_u64, 1, 2] {
            let mut port = RecordingPort::default();
            let mut null = NullModelPort;
            let mut gate = ModelDispatchGate::forbidden(&mut null);
            let limit = ReplayExecutionBudget {
                max_steps: cap,
                ..Default::default()
            };
            let res = execute_mechanical_replay_with_inputs(
                &definition,
                &[],
                input.as_object(),
                &limit,
                &mut port,
                &mut gate,
                &mut EffectBarrierRegistry::default(),
                &builtin_replay_capabilities(),
            );
            match cap {
                30 | 2 => {
                    assert!(
                        res.is_ok(),
                        "FIAB-1265: chemin `{label}` avec plafond {cap} doit réussir, obtenu {res:?}"
                    );
                    assert_eq!(port.0, vec!["a"]);
                }
                1 => {
                    assert!(
                        res.is_err(),
                        "FIAB-1265: chemin `{label}` avec plafond 1 doit être refusé"
                    );
                    assert!(port.0.is_empty());
                }
                _ => unreachable!(),
            }
        }
    }
}

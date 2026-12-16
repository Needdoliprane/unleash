// SPDX-License-Identifier: Apache-2.0
//! Tests de non-régression Mandat Actif 11 — Lot 2.1 (moteur AST `sequence`/`repeat`/`choice`)
//! et Lot 2.3 (`BatchSummary.item_results_digest` sur résultats réellement observés).

#![expect(
    clippy::expect_used,
    clippy::needless_pass_by_value,
    reason = "Tests d'intégration déterministes Mandat Actif 11 Lot 2"
)]

use serde_json::{Value, json};
use unleash_harness::ast;
use unleash_harness::engine::automation::replay::{
    ActionInvocationOutcome, BatchSummary, EffectBarrierRegistry, EffectStatus, ReplayActionPort,
    ReplayExecutionBudget, TargetObservation, execute_mechanical_replay_with_capabilities,
};
use unleash_harness::engine::automation::{
    AutomationError, ModelDispatchGate, NullModelPort, builtin_replay_capabilities,
};

struct OutputRecordingPort {
    marker: String,
    counter: usize,
}

impl ReplayActionPort for OutputRecordingPort {
    fn execute_item(
        &mut self,
        step_id: &str,
        index: usize,
        _item: &Value,
        _scope_key: &str,
    ) -> Result<ActionInvocationOutcome, AutomationError> {
        self.counter += 1;
        Ok(ActionInvocationOutcome {
            target: TargetObservation::UniqueMatch {
                target_id: format!("{step_id}:{index}:{}", self.counter),
                business_identity: format!("{}-{}", self.marker, self.counter),
            },
            effect: EffectStatus::Succeeded,
            mutation_count: 1,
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

fn replay_budget() -> ReplayExecutionBudget {
    ReplayExecutionBudget {
        max_items: 100,
        max_bytes: 1_000_000,
        max_steps: 50,
        max_concurrent_workers: 1,
    }
}

fn action_node(id: &str) -> Value {
    json!({
        "id": id,
        "kind": "action",
        "operation": { "id": "demo.data.observe", "version": 1 },
        "contract_profile": { "id": "demo.contract.observe", "version": 1 },
        "scope_key": "selected.exports",
        "inputs": {},
        "timeout_seconds": 30,
        "max_attempts": 1,
        "retry_policy": "never"
    })
}

fn base_workflow(wf_id: &str, body: Value, success_when: Value) -> ast::Definition {
    let raw = serde_json::to_vec(&json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": wf_id,
        "version": 1,
        "name": wf_id,
        "description": "M11 Lot 2 replay engine test",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 60,
            "max_step_activations": 50,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 1
        },
        "body": body,
        "completion": { "success_when": success_when }
    }))
    .expect("serialize workflow");
    ast::decode(&raw).expect("decode AST")
}

#[test]
fn t_m11_2_1_sequence_and_repeat_outputs_not_double_wrapped() {
    let caps = builtin_replay_capabilities();

    // 1. Sequence: /results/seq_root/outputs/mutation_count must resolve directly (NOT outputs/outputs/mutation_count).
    let seq_def = base_workflow(
        "wf.m11.seq.direct",
        json!({
            "id": "seq_root",
            "kind": "sequence",
            "steps": [action_node("step_a"), action_node("step_b")]
        }),
        json!({
            "op": "eq",
            "path": "/results/seq_root/outputs/mutation_count",
            "value": 1
        }),
    );
    let mut port = OutputRecordingPort {
        marker: "seq".to_owned(),
        counter: 0,
    };
    let mut null = NullModelPort;
    let mut gate = ModelDispatchGate::forbidden(&mut null);
    let mut barrier = EffectBarrierRegistry::default();
    execute_mechanical_replay_with_capabilities(
        &seq_def,
        &[],
        &replay_budget(),
        &mut port,
        &mut gate,
        &mut barrier,
        &caps,
    )
    .expect(
        "sequence /results/seq_root/outputs/mutation_count must resolve without double outputs/",
    );

    // 2. Repeat: /results/rep_root/outputs/last_outputs/mutation_count must resolve directly.
    let rep_def = base_workflow(
        "wf.m11.rep.direct",
        json!({
            "id": "rep_root",
            "kind": "repeat",
            "max_iterations": 3,
            "body": action_node("rep_step"),
            "until": { "op": "eq", "path": "/results/rep_step/status", "value": "succeeded" }
        }),
        json!({
            "op": "eq",
            "path": "/results/rep_root/outputs/last_outputs/mutation_count",
            "value": 1
        }),
    );
    let mut port2 = OutputRecordingPort {
        marker: "rep".to_owned(),
        counter: 0,
    };
    let mut null2 = NullModelPort;
    let mut gate2 = ModelDispatchGate::forbidden(&mut null2);
    let mut barrier2 = EffectBarrierRegistry::default();
    execute_mechanical_replay_with_capabilities(
        &rep_def,
        &[],
        &replay_budget(),
        &mut port2,
        &mut gate2,
        &mut barrier2,
        &caps,
    )
    .expect("repeat /results/rep_root/outputs/last_outputs/mutation_count must resolve directly");
}

fn run_replay_err(
    def: &unleash_harness::ast::Definition,
    marker: &str,
) -> unleash_harness::engine::automation::AutomationError {
    let caps = builtin_replay_capabilities();
    let mut port = OutputRecordingPort {
        marker: marker.to_owned(),
        counter: 0,
    };
    let mut null = NullModelPort;
    let mut gate = ModelDispatchGate::forbidden(&mut null);
    let mut barrier = EffectBarrierRegistry::default();
    execute_mechanical_replay_with_capabilities(
        def,
        &[],
        &replay_budget(),
        &mut port,
        &mut gate,
        &mut barrier,
        &caps,
    )
    .expect_err("expected replay error")
}

#[test]
fn t_m11_2_1_unknown_guards_return_guard_unknown_and_exhausted_repeat_returns_loop_exhausted() {
    // 1. Choice with unknown guard -> NEED_EVIDENCE (ASTRA-034)
    let choice_def = base_workflow(
        "wf.m11.choice.unknown",
        json!({
            "id": "ch_unknown",
            "kind": "choice",
            "cases": [{
                "when": { "op": "eq", "path": "/facts/missing_fact", "value": "go" },
                "then": action_node("act_a")
            }],
            "otherwise": action_node("act_b")
        }),
        json!({ "op": "eq", "path": "/results/ch_unknown/status", "value": "succeeded" }),
    );
    let err = run_replay_err(&choice_def, "ch");
    assert_eq!(err.reason_code(), "NEED_EVIDENCE", "got: {err}");
    assert!(matches!(
        err,
        unleash_harness::engine::automation::AutomationError::IntermediateGuardUnknown {
            ref node_id,
            node_kind: "choice",
            ..
        } if node_id == "ch_unknown"
    ));

    // 2. Repeat with unknown until guard -> NEED_EVIDENCE (ASTRA-034)
    let rep_unknown = base_workflow(
        "wf.m11.rep.unknown",
        json!({
            "id": "rep_unknown",
            "kind": "repeat",
            "max_iterations": 2,
            "body": action_node("step_u"),
            "until": { "op": "eq", "path": "/facts/never_provided", "value": true }
        }),
        json!({ "op": "eq", "path": "/results/rep_unknown/status", "value": "succeeded" }),
    );
    let err2 = run_replay_err(&rep_unknown, "ru");
    assert_eq!(err2.reason_code(), "NEED_EVIDENCE", "got: {err2}");
    assert!(matches!(
        err2,
        unleash_harness::engine::automation::AutomationError::IntermediateGuardUnknown {
            ref node_id,
            node_kind: "repeat",
            ..
        } if node_id == "rep_unknown"
    ));

    // 3. Repeat exhausting max_iterations -> LOOP_EXHAUSTED
    let rep_exhaust = base_workflow(
        "wf.m11.rep.exhaust",
        json!({
            "id": "rep_ex",
            "kind": "repeat",
            "max_iterations": 2,
            "body": action_node("step_ex"),
            "until": { "op": "eq", "path": "/results/step_ex/status", "value": "never_matches" }
        }),
        json!({ "op": "eq", "path": "/results/rep_ex/status", "value": "succeeded" }),
    );
    let err3 = run_replay_err(&rep_exhaust, "rx");
    assert_eq!(err3.reason_code(), "LOOP_EXHAUSTED", "got: {err3}");
}

#[test]
fn t_m11_2_1_terminal_unknown_completion_guard_returns_guard_unknown() {
    let done_unknown = base_workflow(
        "wf.m11.done.unknown",
        action_node("step_done"),
        json!({ "op": "eq", "path": "/facts/final_verdict", "value": true }),
    );
    let err = run_replay_err(&done_unknown, "du");
    assert_eq!(err.reason_code(), "GUARD_UNKNOWN", "got: {err}");
}

#[test]
fn t_m11_2_3_item_results_digest_commits_to_observed_action_outputs() {
    let caps = builtin_replay_capabilities();
    let fe_def = base_workflow(
        "wf.m11.digest.real",
        json!({
            "id": "fe_items",
            "kind": "for_each",
            "items": { "source": "path", "path": "/input/rows" },
            "max_items": 5,
            "batch_size": 2,
            "body": action_node("item_act")
        }),
        json!({ "op": "eq", "path": "/results/fe_items/status", "value": "succeeded" }),
    );
    let items = vec![json!({ "row_id": "INV-42", "amount": 100 })];

    let mut port_a = OutputRecordingPort {
        marker: "result-alpha".to_owned(),
        counter: 0,
    };
    let mut null_a = NullModelPort;
    let mut gate_a = ModelDispatchGate::forbidden(&mut null_a);
    let mut barrier_a = EffectBarrierRegistry::default();
    let res_a = execute_mechanical_replay_with_capabilities(
        &fe_def,
        &items,
        &replay_budget(),
        &mut port_a,
        &mut gate_a,
        &mut barrier_a,
        &caps,
    )
    .expect("run A");

    let mut port_b = OutputRecordingPort {
        marker: "result-beta".to_owned(),
        counter: 0,
    };
    let mut null_b = NullModelPort;
    let mut gate_b = ModelDispatchGate::forbidden(&mut null_b);
    let mut barrier_b = EffectBarrierRegistry::default();
    let res_b = execute_mechanical_replay_with_capabilities(
        &fe_def,
        &items,
        &replay_budget(),
        &mut port_b,
        &mut gate_b,
        &mut barrier_b,
        &caps,
    )
    .expect("run B");

    assert_eq!(res_a.batches.len(), 1);
    assert_eq!(res_b.batches.len(), 1);
    assert_ne!(
        res_a.batches.first().expect("batch a").item_results_digest,
        res_b.batches.first().expect("batch b").item_results_digest,
        "item_results_digest MUST change when observed action outputs differ for the same input"
    );
}

#[test]
fn t_f005_parallel_pending_guard_depends_on_reachable_threshold() {
    let stop = |id| json!({"id":id,"kind":"fail","code":"STOP","message":"no result"});
    let pending = json!({"id":"wait","kind":"choice","cases":[{
        "when":{"op":"eq","path":"/facts/go","value":true},"then":action_node("go")
    }],"otherwise":stop("declined")});
    for (join, code) in [
        ("any_success", "NEED_EVIDENCE"),
        ("quorum", "NEED_EVIDENCE"),
        ("all", "CONTRACT_REJECTED"),
    ] {
        for pending_first in [false, true] {
            let mut branches = vec![stop("failed"), pending.clone()];
            if pending_first {
                branches.reverse();
            }
            let body = if join == "quorum" {
                branches.push(action_node("backup"));
                json!({"id":"join","kind":"parallel","join":join,
                    "required_successes":2,"branches":branches})
            } else {
                json!({"id":"join","kind":"parallel","join":join,"branches":branches})
            };
            let def = base_workflow(
                "wf.join.pending",
                body,
                json!({"op":"exists","path":"/results/join/status"}),
            );
            let err = run_replay_err(&def, "pending");
            assert_eq!(
                err.reason_code(),
                code,
                "{join} pending_first={pending_first}"
            );
        }
    }
}

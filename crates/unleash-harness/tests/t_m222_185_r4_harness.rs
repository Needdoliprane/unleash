// SPDX-License-Identifier: Apache-2.0
//! Tests de régression TDD Mandat M222 (Astra `185-R4`, `FIAB-1011`..`FIAB-1017`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "Tests d'intégration déterministes M222"
)]

use serde_json::{Value, json};
use unleash_domain::{ActionState, ModelPolicy, ReconcileOutcome, Sha256Digest};
use unleash_harness::ast::decode;
use unleash_harness::contract::VerdictStatus;
use unleash_harness::engine::automation::evaluator::{
    AutomationEvaluationRequest, EvaluationSampleData, evaluate_automation_for_publication,
};
use unleash_harness::engine::automation::replay::{
    ActionInvocationOutcome, BatchSummary, EffectBarrierRegistry, EffectStatus, ReplayActionPort,
    ReplayExecutionBudget, ReplayExecutionContext, TargetObservation,
    execute_mechanical_replay_with_context,
};
use unleash_harness::engine::automation::supervision::{
    ApprovalGatePolicy, BlockSpec, CheckpointPolicy, EffectState, ObservationOutcome,
    ObservationReport, SupervisionBudget, SupervisionSession, SupervisionState, SupervisorDecision,
};
use unleash_harness::engine::automation::{
    AutomationError, ExecutionMode, ModelDispatchGate, NullModelPort, builtin_replay_capabilities,
};
use unleash_harness::templates::GuidedTemplateId;

fn digest(ch: char) -> Sha256Digest {
    let hex: String = std::iter::repeat_n(ch, 64).collect();
    format!("sha256:{hex}").parse().unwrap()
}

fn mechanical_block(id: &str, actions: u32) -> BlockSpec {
    BlockSpec {
        block_id: id.to_owned(),
        action_count: actions,
        checkpoint_policy: CheckpointPolicy::MechanicalOnly,
        approval_gate: ApprovalGatePolicy::None,
        declared_corrective_branches: vec![],
        declared_exception_routes: vec![],
    }
}

fn leader_block(id: &str, actions: u32, corrective: &[&str]) -> BlockSpec {
    BlockSpec {
        block_id: id.to_owned(),
        action_count: actions,
        checkpoint_policy: CheckpointPolicy::LeaderReview,
        approval_gate: ApprovalGatePolicy::None,
        declared_corrective_branches: corrective.iter().map(|s| (*s).to_owned()).collect(),
        declared_exception_routes: vec![],
    }
}

fn ok_obs(step_activation_id: &str, rev: u64, action_ref: &str) -> ObservationReport {
    ObservationReport {
        schema_version: "unleash.automation-observation.v1".to_owned(),
        run_id: "run-r4".to_owned(),
        step_activation_id: step_activation_id.to_owned(),
        observed_revision: rev,
        outcome: ObservationOutcome::Observed,
        safe_to_continue: true,
        effect_state: EffectState::Known,
        reason: format!("ok rev {rev}"),
        action_refs: vec![action_ref.to_owned()],
        assertion_refs: vec!["assert-ok".to_owned()],
        log_refs: vec!["log-1".to_owned()],
        capture_limits: vec![],
        mandatory_assertions_passed: true,
    }
}

fn unknown_obs(step_activation_id: &str, rev: u64, action_ref: &str) -> ObservationReport {
    ObservationReport {
        schema_version: "unleash.automation-observation.v1".to_owned(),
        run_id: "run-r4".to_owned(),
        step_activation_id: step_activation_id.to_owned(),
        observed_revision: rev,
        outcome: ObservationOutcome::Unknown,
        safe_to_continue: false,
        effect_state: EffectState::Unknown,
        reason: "issue inconnue".to_owned(),
        action_refs: vec![action_ref.to_owned()],
        assertion_refs: vec![],
        log_refs: vec!["log-u".to_owned()],
        capture_limits: vec![],
        mandatory_assertions_passed: false,
    }
}

fn budget() -> SupervisionBudget {
    SupervisionBudget {
        max_iterations: 20,
        max_supervisor_calls: 5,
        max_escalations: 2,
        max_cost_microusd: 100_000,
    }
}

// FIAB-1011 (P1): Duplicate observation already committed to a completed block must not close the next block after resume.
#[test]
fn fiab_1011_duplicate_observation_does_not_close_next_block_after_resume() {
    let wf = digest('a');
    let data = digest('b');
    for block_count in [2usize, 3, 5] {
        let blocks: Vec<BlockSpec> = (0..block_count)
            .map(|i| {
                let actions = if i + 1 == block_count { 7 } else { 2 };
                mechanical_block(&format!("blk-{i}"), actions)
            })
            .collect();
        let mut session = SupervisionSession::new(
            ExecutionMode::SupervisedBlocks,
            ModelPolicy::AllowedBounded,
            "wf.r4".to_owned(),
            1,
            wf,
            data,
            blocks.clone(),
            budget(),
        )
        .unwrap();

        let first_obs = ok_obs("act-0", 1, "ref-0");
        session
            .step_block(session.fence(), first_obs.clone())
            .unwrap();
        for i in 1..(block_count - 1) {
            let obs = ok_obs(
                &format!("act-{i}"),
                u64::try_from(i + 1).unwrap(),
                &format!("ref-{i}"),
            );
            session.step_block(session.fence(), obs).unwrap();
        }

        let raw_cp = serde_json::to_vec(&session.to_checkpoint().unwrap()).unwrap();
        let reopened_cp = serde_json::from_slice(&raw_cp).unwrap();
        let mut resumed = SupervisionSession::resume_from_checkpoint(
            reopened_cp,
            blocks.clone(),
            budget(),
            wf,
            data,
        )
        .unwrap();

        let dup_err = resumed
            .step_block(resumed.fence(), first_obs.clone())
            .expect_err("FIAB-1011: duplicate observation must be rejected");
        assert!(matches!(dup_err, AutomationError::ContractViolation { .. }));
        assert_eq!(resumed.completed_blocks().len(), block_count - 1);
        assert_eq!(resumed.next_block_index(), block_count - 1);
        assert!(matches!(resumed.state(), SupervisionState::Ready));
        let cp_after_dup = resumed.to_checkpoint().unwrap();
        assert_eq!(
            cp_after_dup.total_actions_executed,
            u64::try_from((block_count - 1) * 2).unwrap()
        );
        assert_eq!(
            cp_after_dup.iterations_used,
            u32::try_from(block_count - 1).unwrap()
        );

        let final_obs = ok_obs(
            &format!("act-{}", block_count - 1),
            u64::try_from(block_count).unwrap(),
            &format!("ref-{}", block_count - 1),
        );
        resumed.step_block(resumed.fence(), final_obs).unwrap();
        assert!(matches!(
            resumed.state(),
            SupervisionState::Completed { .. }
        ));
        assert_eq!(resumed.completed_blocks().len(), block_count);
    }
}

// FIAB-1012: Final MechanicalOnly block must persist its observation in last_observation of the checkpoint.
#[test]
fn fiab_1012_mechanical_only_final_block_updates_last_observation_in_checkpoint() {
    let wf = digest('c');
    let data = digest('d');
    let blocks = vec![leader_block("b1", 1, &[]), mechanical_block("b2", 1)];
    let mut session = SupervisionSession::new(
        ExecutionMode::SupervisedBlocks,
        ModelPolicy::AllowedBounded,
        "wf.mech".to_owned(),
        1,
        wf,
        data,
        blocks.clone(),
        budget(),
    )
    .unwrap();

    let fence = session.fence();
    session
        .step_block(fence, ok_obs("act-1", 2, "ref-1"))
        .unwrap();
    session
        .apply_supervisor_decision(
            fence,
            SupervisorDecision::Continue {
                reason: "ok".to_owned(),
                evidence_bundle_id: "b1:2".to_owned(),
                observed_revision: 2,
            },
        )
        .unwrap();

    let final_obs = ok_obs("act-2", 3, "ref-2");
    session.step_block(fence, final_obs.clone()).unwrap();

    let raw_cp = serde_json::to_vec(&session.to_checkpoint().unwrap()).unwrap();
    let cp = serde_json::from_slice(&raw_cp).unwrap();
    let resumed =
        SupervisionSession::resume_from_checkpoint(cp, blocks, budget(), wf, data).unwrap();
    assert_eq!(resumed.completed_blocks().len(), 2);
    assert_eq!(resumed.last_observation(), Some(&final_obs));
}

// FIAB-1013: Older revision for the same step activation must not satisfy pending reobservation.
#[test]
fn fiab_1013_stale_reobservation_revision_is_rejected_without_closing_wait() {
    let wf = digest('e');
    let data = digest('f');
    let blocks = vec![mechanical_block("b1", 1)];
    let mut session = SupervisionSession::new(
        ExecutionMode::SupervisedBlocks,
        ModelPolicy::AllowedBounded,
        "wf.reobs".to_owned(),
        1,
        wf,
        data,
        blocks.clone(),
        budget(),
    )
    .unwrap();

    let fence = session.fence();
    let _ = session
        .step_block(fence, unknown_obs("act-1", 8, "ref-u"))
        .expect_err("unknown effect suspends");
    session
        .reconcile_unknown_effect("ref-u", ReconcileOutcome::ConfirmedSuccess)
        .unwrap();

    let err = session
        .reobserve_reconciled_block(fence, ok_obs("act-1", 7, "ref-u"))
        .expect_err("FIAB-1013: stale rev 7 must be rejected after rev 8");
    assert!(matches!(err, AutomationError::StaleEvidence { .. }));
    assert!(matches!(
        session.state(),
        SupervisionState::SuspendedFailure { code, .. } if code == "REOBSERVATION_REQUIRED"
    ));

    let fresh = ok_obs("act-1", 9, "ref-u");
    session
        .reobserve_reconciled_block(fence, fresh.clone())
        .unwrap();
    assert!(matches!(
        session.state(),
        SupervisionState::Completed { .. }
    ));
    assert_eq!(session.last_observation(), Some(&fresh));
}

fn seq_workflow(second_is_fail: bool) -> Value {
    let first = json!({
        "id": "relever",
        "kind": "action",
        "operation": { "id": "fixture.observe-row", "version": 1 },
        "contract_profile": { "id": "fixture.observation", "version": 1 },
        "scope_key": "sample",
        "inputs": {},
        "timeout_seconds": 30,
        "max_attempts": 1,
        "retry_policy": "never"
    });
    let second = if second_is_fail {
        json!({ "id": "arreter", "kind": "fail", "code": "STOP", "message": "arret metier" })
    } else {
        json!({
            "id": "comparer",
            "kind": "action",
            "operation": { "id": "fixture.observe-row", "version": 1 },
            "contract_profile": { "id": "fixture.observation", "version": 1 },
            "scope_key": "sample",
            "inputs": {},
            "timeout_seconds": 30,
            "max_attempts": 1,
            "retry_policy": "never"
        })
    };
    json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "fixture.seq",
        "version": 1,
        "name": "Sequence R4",
        "description": "Tests M222",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 300,
            "max_step_activations": 20,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 1
        },
        "body": {
            "id": "cloture",
            "kind": "sequence",
            "steps": [first, second]
        },
        "completion": {
            "success_when": {
                "op": "exists",
                "path": "/results/cloture/status"
            }
        }
    })
}

struct PauseBetweenActionsPort {
    pause_after_first: bool,
    calls: Vec<String>,
    polls: usize,
    completed_trace: Vec<(String, bool)>,
}

impl ReplayActionPort for PauseBetweenActionsPort {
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
                target_id: format!("t-{step_id}"),
                business_identity: format!("id-{step_id}"),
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

    fn checkpoint_poll(&mut self) -> Result<(), AutomationError> {
        self.polls += 1;
        if self.pause_after_first && !self.calls.is_empty() {
            return Err(AutomationError::HumanStepRequired {
                reason: "pause demandée".to_owned(),
            });
        }
        Ok(())
    }

    fn on_node_completed(&mut self, node_id: &str, succeeded: bool) {
        self.completed_trace.push((node_id.to_owned(), succeeded));
    }
}

// FIAB-1014: Sequence engine must poll checkpoint_poll between two actions; resume runs only the second.
#[test]
fn fiab_1014_sequence_engine_polls_checkpoint_pause_between_actions() {
    let bytes = serde_json::to_vec(&seq_workflow(false)).unwrap();
    let def = decode(&bytes).unwrap();
    let mut port = PauseBetweenActionsPort {
        pause_after_first: true,
        calls: vec![],
        polls: 0,
        completed_trace: vec![],
    };
    let mut registry = EffectBarrierRegistry::default();
    let mut model = NullModelPort;

    let interrupted = execute_mechanical_replay_with_context(
        &def,
        &[],
        &ReplayExecutionContext::default(),
        &ReplayExecutionBudget::default(),
        &mut port,
        &mut ModelDispatchGate::forbidden(&mut model),
        &mut registry,
        &builtin_replay_capabilities(),
    )
    .expect_err("FIAB-1014: pause requested after first action must interrupt before second");
    assert!(matches!(
        interrupted,
        AutomationError::HumanStepRequired { .. }
    ));
    assert_eq!(port.calls, vec!["relever"]);
    assert!(port.polls >= 2);

    let saved = serde_json::to_vec(&registry).unwrap();
    let mut reopened: EffectBarrierRegistry = serde_json::from_slice(&saved).unwrap();
    port.pause_after_first = false;
    port.calls.clear();
    port.polls = 0;

    execute_mechanical_replay_with_context(
        &def,
        &[],
        &ReplayExecutionContext::default(),
        &ReplayExecutionBudget::default(),
        &mut port,
        &mut ModelDispatchGate::forbidden(&mut model),
        &mut reopened,
        &builtin_replay_capabilities(),
    )
    .unwrap();
    assert_eq!(port.calls, vec!["comparer"]);
    assert_eq!(
        port.polls, 1,
        "FIAB-1014: already observed action must not trigger a duplicate checkpoint_poll on resume"
    );
}

// FIAB-1015: Failing child inside a sequence must still invoke on_node_completed(parent, false).
#[test]
fn fiab_1015_sequence_step_failure_still_emits_parent_node_completed_trace() {
    let bytes = serde_json::to_vec(&seq_workflow(true)).unwrap();
    let def = decode(&bytes).unwrap();
    let mut port = PauseBetweenActionsPort {
        pause_after_first: false,
        calls: vec![],
        polls: 0,
        completed_trace: vec![],
    };
    let mut registry = EffectBarrierRegistry::default();
    let mut model = NullModelPort;

    let err = execute_mechanical_replay_with_context(
        &def,
        &[],
        &ReplayExecutionContext::default(),
        &ReplayExecutionBudget::default(),
        &mut port,
        &mut ModelDispatchGate::forbidden(&mut model),
        &mut registry,
        &builtin_replay_capabilities(),
    )
    .expect_err("fail node must return STOP");
    assert!(err.to_string().contains("STOP"));
    assert_eq!(
        port.completed_trace,
        vec![
            ("relever".to_owned(), true),
            ("arreter".to_owned(), false),
            ("cloture".to_owned(), false),
        ]
    );
}

// FIAB-1016: Successful retry after reconciled ObservedFailure must also mark linked logical alias ObservedSuccess.
#[test]
fn fiab_1016_successful_retry_updates_linked_logical_alias_from_failure() {
    let mut registry = EffectBarrierRegistry::default();
    registry.mark_unknown_with_alias("step:item-0", "lot-comptable");
    registry
        .reconcile("step:item-0", ReconcileOutcome::ConfirmedFailureNoEffect)
        .unwrap();
    assert_eq!(
        registry.state("step:item-0"),
        Some(ActionState::ObservedFailure)
    );
    assert_eq!(
        registry.state("lot-comptable"),
        Some(ActionState::ObservedFailure)
    );

    // Unrelated failed key must stay untouched.
    registry.mark_unknown("other-key");
    registry
        .reconcile("other-key", ReconcileOutcome::ConfirmedFailureNoEffect)
        .unwrap();

    registry.mark_succeeded("step:item-0");
    let raw = serde_json::to_vec(&registry).unwrap();
    let reopened: EffectBarrierRegistry = serde_json::from_slice(&raw).unwrap();
    assert_eq!(
        reopened.state("step:item-0"),
        Some(ActionState::ObservedSuccess)
    );
    assert_eq!(
        reopened.state("lot-comptable"),
        Some(ActionState::ObservedSuccess),
        "FIAB-1016: linked logical alias must also reflect ObservedSuccess"
    );
    assert_eq!(
        reopened.state("other-key"),
        Some(ActionState::ObservedFailure)
    );
}

// FIAB-1017: SupervisedReport dry-run must fail publication when supervisor chooses Correct (hold).
#[test]
fn fiab_1017_supervised_report_correct_decision_fails_dry_run_publication() {
    let params = json!({
        "data_source": "exports/ledger.csv",
        "report_title": "Rapprochement trimestriel",
        "checkpoint_batch_size": 50,
        "max_llm_calls": 1,
        "max_cost_microusd": 1_000_000
    });
    let blocks = vec![leader_block("b1", 1, &["hold"])];
    let observations = vec![ObservationReport {
        schema_version: "unleash.automation-observation.v1".to_owned(),
        run_id: "run-r4".to_owned(),
        step_activation_id: "act-1".to_owned(),
        observed_revision: 1,
        outcome: ObservationOutcome::Observed,
        safe_to_continue: true,
        effect_state: EffectState::None,
        reason: "ok rev 1".to_owned(),
        action_refs: vec![],
        assertion_refs: vec!["assert-ok".to_owned()],
        log_refs: vec![],
        capture_limits: vec![],
        mandatory_assertions_passed: true,
    }];

    let eval_budget = SupervisionBudget {
        max_iterations: 4,
        max_supervisor_calls: 1,
        max_escalations: 1,
        max_cost_microusd: 1_000_000,
    };

    let continue_report = evaluate_automation_for_publication(&AutomationEvaluationRequest {
        draft_id: "draft-cont".to_owned(),
        draft_revision: 1,
        template_id: GuidedTemplateId::SupervisedReport,
        parameters: params.clone(),
        requested_mode: ExecutionMode::SupervisedBlocks,
        requested_model_policy: ModelPolicy::AllowedBounded,
        expected_compiled_digest: None,
        sample_data: EvaluationSampleData::SupervisedSample {
            blocks: blocks.clone(),
            observations: observations.clone(),
            decisions: vec![SupervisorDecision::Continue {
                reason: "ok".to_owned(),
                evidence_bundle_id: "b1:1".to_owned(),
                observed_revision: 1,
            }],
            budget: eval_budget.clone(),
        },
        claim_check: None,
    })
    .unwrap();
    assert_eq!(continue_report.overall_verdict, VerdictStatus::Pass);
    assert!(continue_report.publish_eligible);

    let correct_report = evaluate_automation_for_publication(&AutomationEvaluationRequest {
        draft_id: "draft-corr".to_owned(),
        draft_revision: 1,
        template_id: GuidedTemplateId::SupervisedReport,
        parameters: params,
        requested_mode: ExecutionMode::SupervisedBlocks,
        requested_model_policy: ModelPolicy::AllowedBounded,
        expected_compiled_digest: None,
        sample_data: EvaluationSampleData::SupervisedSample {
            blocks,
            observations,
            decisions: vec![SupervisorDecision::Correct {
                reason: "tenir avant rendu".to_owned(),
                evidence_bundle_id: "b1:1".to_owned(),
                observed_revision: 1,
                corrective_branch_id: "hold".to_owned(),
            }],
            budget: eval_budget,
        },
        claim_check: None,
    })
    .unwrap();
    assert_eq!(correct_report.overall_verdict, VerdictStatus::Fail);
    assert!(!correct_report.publish_eligible);
    assert!(
        correct_report
            .checks
            .iter()
            .any(|c| c.reason_code.as_deref() == Some("SUPERVISION_REQUIRES_FOLLOWUP"))
    );
}

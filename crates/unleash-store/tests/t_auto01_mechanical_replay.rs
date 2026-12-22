// SPDX-License-Identifier: Apache-2.0
//! Tests Store de replay mécanique sans modèle (`AUTO-01`) sur `SQLite` WAL réel.

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines,
    reason = "Tests d'intégration Store de replay mécanique AUTO-01"
)]

#[allow(dead_code, reason = "Fixture de run partagée")]
#[path = "support/workflow_run.rs"]
mod workflow_run;

use serde_json::json;
use std::collections::BTreeMap;
use unleash_domain::{
    ActorId, AgentLevel, CommandId, DaemonInstanceId, PoolId, ReplayWorkerId, RequestId, Revision,
    RunId, RunState, Sha256Digest, WaitReason,
};
use unleash_store::{
    AdmissionCommit, AdmissionDecision, AdmissionOutcome, AdmissionUnit,
    BeginMechanicalActionOutcome, BeginMechanicalActionRequest, ExecutionPoolParams,
    FinishMechanicalAfterBatchRequest, FinishMechanicalItemActionRequest, ItemCursorAdvance,
    StoreConfig, StoreError, UnleashStore, WriteCriticality,
    budgets::BudgetReservationRequest,
    workflow_simulations::{CancelRunRequest, PauseRunRequest, ResumeRunRequest},
};
use unleash_testkit::local_test_dir;

fn admit_replay(store: &UnleashStore, pool: PoolId, worker_id: ReplayWorkerId) -> AdmissionCommit {
    assert!(
        store
            .observe_replay_worker_eligibility(worker_id)
            .unwrap()
            .is_some(),
        "eligibility observation recorded"
    );
    let snap = store.execution_admission_snapshot(pool).unwrap();
    let unit = AdmissionUnit::Replay(worker_id);
    let cand = snap.queued.iter().find(|c| c.unit == unit).unwrap();
    let mut deltas = BTreeMap::new();
    for other in snap
        .queued
        .iter()
        .filter(|c| c.class == cand.class && c.eligibility_evidence.is_some())
    {
        let key = other.project_id;
        deltas.insert(key, i64::from(snap.fairness.get(&key).map_or(1, |v| v.0)));
    }
    let sum: i64 = deltas.values().sum();
    *deltas.entry(cand.project_id).or_default() -= sum;
    let (outcome, ()) = store
        .commit_execution_admission_with_report(pool, snap.token, move |_| {
            Ok((
                AdmissionDecision::Admit {
                    unit,
                    deficit_deltas: deltas,
                    consecutive_controls: 0,
                    budgets: Vec::<BudgetReservationRequest>::new(),
                },
                (),
            ))
        })
        .unwrap();
    let AdmissionOutcome::Admitted(commit) = outcome else {
        panic!("expected Admitted for replay worker");
    };
    *commit
}

#[test]
fn t_auto01_store_zero_agent_for_each_start_interrupt_and_resume_renewed_fence_no_duplicate() {
    let dir = local_test_dir("auto01-store-replay-cycle").unwrap();
    let (f, mut create, caller) = workflow_run::prepare(
        StoreConfig::new(dir.path()),
        ActorId::new("user:workflow-fixture").unwrap(),
        AgentLevel::N,
        |w, s, p| {
            s["scopes"]["implementation"] = json!({"scope_id": p, "scope_revision": 1});
            w["schema_version"] = json!("unleash.workflow.v1.2");
            w["model_policy"] = json!("forbidden");
            w["bindings"] = json!({});
            w["budget"] = json!({
                "max_duration_seconds": 86400,
                "max_step_activations": 20,
                "max_llm_calls": 0,
                "max_output_tokens": 0,
                "max_cost_microusd": 0,
                "max_agent_executions": 0,
                "max_concurrent_action_executions": 1
            });
            w["body"] = json!({
                "id": "rows",
                "kind": "for_each",
                "items": {"source": "path", "path": "/input/rows"},
                "max_items": 10,
                "batch_size": 1,
                "body": {
                    "id": "observe-row",
                    "kind": "action",
                    "operation": {"id": "fixture.observe-row", "version": 1},
                    "contract_profile": {"id": "fixture.observation", "version": 1},
                    "scope_key": "implementation",
                    "inputs": {},
                    "timeout_seconds": 30,
                    "max_attempts": 1,
                    "retry_policy": "never"
                },
                "after_batch": {
                    "id": "record-batch",
                    "kind": "action",
                    "operation": {"id": "fixture.record-batch", "version": 1},
                    "contract_profile": {"id": "fixture.observation", "version": 1},
                    "scope_key": "implementation",
                    "inputs": {},
                    "timeout_seconds": 30,
                    "max_attempts": 1,
                    "retry_policy": "never"
                }
            });
            w["completion"] =
                json!({"success_when": {"op": "exists", "path": "/results/rows/outputs"}});
        },
    );
    create.payload.insert("inputs".into(), json!({"rows": []}));
    let pool = PoolId::from_u128(0xF019_0001);
    f.store
        .configure_execution_pool(ExecutionPoolParams {
            pool_id: pool,
            ..ExecutionPoolParams::default()
        })
        .unwrap();
    let project = create.project_id.unwrap();
    let run_id = workflow_run::RUN;
    f.store
        .create_prepared_workflow_run(create, caller.clone())
        .unwrap();
    let start_rcpt = f
        .store
        .start_prepared_workflow_run(
            f.envelope(23, run_id.as_uuid(), Revision::new(1), "StartRun"),
            caller,
        )
        .unwrap();
    assert_eq!(start_rcpt.receipt().new_revision, Revision::new(2));

    let state = f.store.inspect_mechanical_replay_state(run_id).unwrap();
    assert_eq!(state.run_state, "running");
    assert!(state.cursor.is_some());
    let worker_id = state.worker.replay_worker_id;
    let step_id = state.step_id;

    f.store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            tx.execute(
                "UPDATE for_each_cursors SET item_count = 2 WHERE step_id = ?1",
                [step_id.to_string()],
            )?;
            Ok(())
        })
        .unwrap();

    let commit_1 = admit_replay(&f.store, pool, worker_id);
    let fence_1 = commit_1.lease.fence;
    f.store
        .start_mechanical_replay_worker(
            worker_id,
            commit_1.reservation_id,
            commit_1.lease.lease_id,
            fence_1,
        )
        .unwrap();

    let first_request = BeginMechanicalActionRequest {
        definition_node_id: Some("observe-row".to_owned()),
        run_id,
        step_id,
        replay_worker_id: worker_id,
        lease_id: commit_1.lease.lease_id,
        fence: fence_1,
        action_type: "fixture.observe-row".to_owned(),
        scope_key: "implementation".to_owned(),
        provider_idempotency_key: "wf:observe-row:row-0".to_owned(),
        payload_hash: Sha256Digest::from_bytes(b"row0"),
    };
    let mut invalid_request = first_request.clone();
    invalid_request.definition_node_id = Some(" ".to_owned());
    assert!(matches!(
        f.store.begin_mechanical_replay_action(invalid_request),
        Err(StoreError::InvalidArgument { .. })
    ));
    assert!(
        f.store
            .get_run_snapshot(run_id, project, None)
            .unwrap()
            .value
            .replay_actions
            .is_empty()
    );
    let BeginMechanicalActionOutcome::Dispatched { action_id: a0, .. } = f
        .store
        .begin_mechanical_replay_action(first_request)
        .unwrap()
    else {
        panic!("expected Dispatched for row 0");
    };
    let dispatch = f.store.get_run_snapshot(run_id, project, None).unwrap();
    assert_eq!(
        dispatch.value.replay_actions[0]
            .definition_node_id
            .as_deref(),
        Some("observe-row")
    );
    assert_eq!(dispatch.value.replay_actions[0].state, "dispatching");
    f.store
        .finish_mechanical_item_action(FinishMechanicalItemActionRequest {
            action_id: a0,
            replay_worker_id: worker_id,
            lease_id: commit_1.lease.lease_id,
            fence: fence_1,
            outcome_state: "observed_success".to_owned(),
            advance_item: Some(ItemCursorAdvance {
                item_index: 0,
                batch_size: 1,
                has_after_batch: true,
                item_results_ref: None,
            }),
        })
        .unwrap();

    let BeginMechanicalActionOutcome::Dispatched { action_id: ab0, .. } = f
        .store
        .begin_mechanical_replay_action(BeginMechanicalActionRequest {
            definition_node_id: None,
            run_id,
            step_id,
            replay_worker_id: worker_id,
            lease_id: commit_1.lease.lease_id,
            fence: fence_1,
            action_type: "fixture.record-batch".to_owned(),
            scope_key: "implementation".to_owned(),
            provider_idempotency_key: "wf:record-batch:batch-0".to_owned(),
            payload_hash: Sha256Digest::from_bytes(b"batch0"),
        })
        .unwrap()
    else {
        panic!("expected Dispatched for batch 0");
    };
    f.store
        .finish_mechanical_after_batch_action(FinishMechanicalAfterBatchRequest {
            action_id: ab0,
            step_id,
            replay_worker_id: worker_id,
            lease_id: commit_1.lease.lease_id,
            fence: fence_1,
            outcome_state: "observed_success".to_owned(),
            end_exclusive: 1,
        })
        .unwrap();
    let during_after = f.store.inspect_mechanical_replay_state(run_id).unwrap();
    assert_eq!(during_after.cursor.unwrap().phase, "after_batch");
    assert!(
        f.store
            .close_confirmed_after_batch_cursor(
                run_id,
                step_id,
                worker_id,
                commit_1.lease.lease_id,
                fence_1,
                1,
            )
            .unwrap()
            .is_some()
    );

    f.store
        .checkpoint_mechanical_replay_worker(
            worker_id,
            commit_1.reservation_id,
            commit_1.lease.lease_id,
            fence_1,
            WaitReason::Timer,
            false,
        )
        .unwrap();
    let resumed_id = f
        .store
        .recover_or_requeue_mechanical_worker(run_id)
        .unwrap();
    assert_eq!(resumed_id, Some(worker_id));

    let commit_2 = admit_replay(&f.store, pool, worker_id);
    let fence_2 = commit_2.lease.fence;
    assert!(
        fence_2 > fence_1,
        "renewed fence ({fence_2}) must strictly exceed prior fence ({fence_1})"
    );
    f.store
        .start_mechanical_replay_worker(
            worker_id,
            commit_2.reservation_id,
            commit_2.lease.lease_id,
            fence_2,
        )
        .unwrap();

    assert!(matches!(
        f.store
            .begin_mechanical_replay_action(BeginMechanicalActionRequest {
                definition_node_id: None,
                run_id,
                step_id,
                replay_worker_id: worker_id,
                lease_id: commit_1.lease.lease_id,
                fence: fence_1,
                action_type: "fixture.observe-row".to_owned(),
                scope_key: "implementation".to_owned(),
                provider_idempotency_key: "wf:observe-row:row-1".to_owned(),
                payload_hash: Sha256Digest::from_bytes(b"row1"),
            }),
        Err(StoreError::StaleFence { .. })
    ));

    assert!(matches!(
        f.store
            .begin_mechanical_replay_action(BeginMechanicalActionRequest {
                definition_node_id: None,
                run_id,
                step_id,
                replay_worker_id: worker_id,
                lease_id: commit_2.lease.lease_id,
                fence: fence_2,
                action_type: "fixture.observe-row".to_owned(),
                scope_key: "implementation".to_owned(),
                provider_idempotency_key: "wf:observe-row:row-0".to_owned(),
                payload_hash: Sha256Digest::from_bytes(b"row0"),
            }),
        Ok(BeginMechanicalActionOutcome::AlreadyConfirmed { .. })
    ));

    let BeginMechanicalActionOutcome::Dispatched { action_id: a1, .. } = f
        .store
        .begin_mechanical_replay_action(BeginMechanicalActionRequest {
            definition_node_id: None,
            run_id,
            step_id,
            replay_worker_id: worker_id,
            lease_id: commit_2.lease.lease_id,
            fence: fence_2,
            action_type: "fixture.observe-row".to_owned(),
            scope_key: "implementation".to_owned(),
            provider_idempotency_key: "wf:observe-row:row-1".to_owned(),
            payload_hash: Sha256Digest::from_bytes(b"row1"),
        })
        .unwrap()
    else {
        panic!("expected Dispatched for row 1");
    };
    f.store
        .finish_mechanical_item_action(FinishMechanicalItemActionRequest {
            action_id: a1,
            replay_worker_id: worker_id,
            lease_id: commit_2.lease.lease_id,
            fence: fence_2,
            outcome_state: "observed_success".to_owned(),
            advance_item: Some(ItemCursorAdvance {
                item_index: 1,
                batch_size: 1,
                has_after_batch: true,
                item_results_ref: None,
            }),
        })
        .unwrap();
    let BeginMechanicalActionOutcome::Dispatched { action_id: ab1, .. } = f
        .store
        .begin_mechanical_replay_action(BeginMechanicalActionRequest {
            definition_node_id: None,
            run_id,
            step_id,
            replay_worker_id: worker_id,
            lease_id: commit_2.lease.lease_id,
            fence: fence_2,
            action_type: "fixture.record-batch".to_owned(),
            scope_key: "implementation".to_owned(),
            provider_idempotency_key: "wf:record-batch:batch-1".to_owned(),
            payload_hash: Sha256Digest::from_bytes(b"batch1"),
        })
        .unwrap()
    else {
        panic!("expected Dispatched for batch 1");
    };
    f.store
        .finish_mechanical_after_batch_action(FinishMechanicalAfterBatchRequest {
            action_id: ab1,
            step_id,
            replay_worker_id: worker_id,
            lease_id: commit_2.lease.lease_id,
            fence: fence_2,
            outcome_state: "observed_success".to_owned(),
            end_exclusive: 2,
        })
        .unwrap();
    assert!(
        f.store
            .close_confirmed_after_batch_cursor(
                run_id,
                step_id,
                worker_id,
                commit_2.lease.lease_id,
                fence_2,
                2,
            )
            .unwrap()
            .is_some()
    );
    f.store
        .complete_mechanical_replay_run(
            run_id,
            worker_id,
            commit_2.reservation_id,
            commit_2.lease.lease_id,
            fence_2,
        )
        .unwrap();

    let final_proj = f.store.get_run_snapshot(run_id, project, None).unwrap();
    assert_eq!(final_proj.value.state, "succeeded");
    assert_eq!(final_proj.value.for_each_cursors.len(), 1);
    assert_eq!(final_proj.value.for_each_cursors[0].next_index, 2);
    assert_eq!(final_proj.value.for_each_cursors[0].batch_start, 2);
    assert_eq!(final_proj.value.replay_workers.len(), 1);
    assert_eq!(final_proj.value.replay_workers[0].attempt_ordinal, 2);
    assert_eq!(
        final_proj.value.replay_workers[0].fence,
        i64::try_from(fence_2.as_u64()).unwrap()
    );
    assert_eq!(final_proj.value.replay_actions.len(), 4);
    assert_eq!(
        final_proj.value.replay_actions[0]
            .definition_node_id
            .as_deref(),
        Some("observe-row")
    );
    assert_eq!(final_proj.value.replay_actions[0].state, "observed_success");
    assert!(
        final_proj.value.replay_actions[1]
            .definition_node_id
            .is_none()
    );

    let inv_count: i64 = f
        .store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT COUNT(*) FROM invocations WHERE run_id = ?1",
                [run_id.to_string()],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(
        inv_count, 0,
        "mechanical replay must emit zero agent invocations"
    );
}

#[test]
fn t_auto01_stale_fence_guards_abandon_effect_and_non_first_action_scope_freeze() {
    let dir = local_test_dir("auto01-fences-and-scopes").unwrap();
    let (f, create, caller) = workflow_run::prepare(
        StoreConfig::new(dir.path()),
        ActorId::new("user:workflow-fixture").unwrap(),
        AgentLevel::N,
        |w, s, p| {
            s["scopes"]["implementation"] = json!({"scope_id": p, "scope_revision": 1});
            w["schema_version"] = json!("unleash.workflow.v1.2");
            w["model_policy"] = json!("forbidden");
            w["bindings"] = json!({});
            w["budget"] = json!({
                "max_duration_seconds": 86400,
                "max_step_activations": 20,
                "max_llm_calls": 0,
                "max_output_tokens": 0,
                "max_cost_microusd": 0,
                "max_agent_executions": 0,
                "max_concurrent_action_executions": 1
            });
            w["body"] = json!({
                "id": "seq-root",
                "kind": "sequence",
                "steps": [
                    {
                        "id": "first-act",
                        "kind": "action",
                        "operation": {"id": "fixture.observe-row", "version": 1},
                        "contract_profile": {"id": "fixture.observation", "version": 1},
                        "scope_key": "implementation",
                        "inputs": {},
                        "timeout_seconds": 30,
                        "max_attempts": 1,
                        "retry_policy": "never"
                    },
                    {
                        "id": "rows",
                        "kind": "for_each",
                        "items": {"source": "path", "path": "/input/rows"},
                        "max_items": 10,
                        "batch_size": 1,
                        "body": {
                            "id": "second-act",
                            "kind": "action",
                            "operation": {"id": "fixture.observe-row", "version": 1},
                            "contract_profile": {"id": "fixture.observation", "version": 1},
                            "scope_key": "scope.secondary.freeze",
                            "inputs": {},
                            "timeout_seconds": 30,
                            "max_attempts": 1,
                            "retry_policy": "never"
                        },
                        "after_batch": {
                            "id": "batch-act",
                            "kind": "action",
                            "operation": {"id": "fixture.record-batch", "version": 1},
                            "contract_profile": {"id": "fixture.observation", "version": 1},
                            "scope_key": "implementation",
                            "inputs": {},
                            "timeout_seconds": 30,
                            "max_attempts": 1,
                            "retry_policy": "never"
                        }
                    }
                ]
            });
            w["completion"] =
                json!({"success_when": {"op": "exists", "path": "/results/seq-root/outputs"}});
        },
    );
    let pool = PoolId::from_u128(0xF019_0099);
    f.store
        .configure_execution_pool(ExecutionPoolParams {
            pool_id: pool,
            ..ExecutionPoolParams::default()
        })
        .unwrap();
    let project = create.project_id.unwrap();
    let run_id = workflow_run::RUN;
    let mut create = create;
    create.payload.insert("inputs".into(), json!({"rows": []}));
    f.store
        .create_prepared_workflow_run(create, caller.clone())
        .unwrap();

    // Freeze ONLY the second action's scope (`scope.secondary.freeze`) -> StartRun MUST fail with RecoveryInProgress.
    f.store
        .execute_in_writer_tx(WriteCriticality::Normal, |tx, now| {
            let cap_hash: String = tx.query_row(
                "SELECT object_hash FROM object_records WHERE state = 'live' LIMIT 1",
                [],
                |r| r.get(0),
            )?;
            tx.execute(
                "INSERT INTO restore_imports(
                    restore_id, command_receipt_id, backup_id,
                    source_authority_generation, target_authority_generation,
                    capsule_object_hash, coverage, state, frozen_scopes_json, revision
                 ) VALUES ('rst-imp-scope', 'rcpt-scope', 'bak-scope', 'gen-old', 'gen-new', ?1, 'partial', 'activated', '[\"scope.secondary.freeze\"]', 1)",
                [cap_hash],
            )?;
            tx.execute(
                "INSERT INTO recovery_scope_freezes(scope_id, restore_id, reason, global_freeze, state, created_at_ms)
                 VALUES ('scope.secondary.freeze', 'rst-imp-scope', 'secondary freeze', 0, 'frozen', ?1)",
                [now.as_i64()],
            )?;
            Ok(())
        })
        .unwrap();
    let blocked_start = f.store.start_prepared_workflow_run(
        f.envelope(23, run_id.as_uuid(), Revision::new(1), "StartRun"),
        caller.clone(),
    );
    assert!(matches!(
        blocked_start,
        Err(StoreError::RecoveryInProgress(_))
    ));

    // Unfreeze, start run, re-freeze `'scope.secondary.freeze'` -> eligibility snapshot refuses it (Ok(None)).
    f.store
        .execute_in_writer_tx(WriteCriticality::Normal, |tx, now| {
            tx.execute(
                "UPDATE recovery_scope_freezes SET state = 'disposed', disposed_at_ms = ?1 WHERE scope_id = 'scope.secondary.freeze'",
                [now.as_i64()],
            )?;
            Ok(())
        })
        .unwrap();
    f.store
        .start_prepared_workflow_run(
            f.envelope(24, run_id.as_uuid(), Revision::new(1), "StartRun"),
            caller.clone(),
        )
        .unwrap();
    let state = f.store.inspect_mechanical_replay_state(run_id).unwrap();
    let worker_id = state.worker.replay_worker_id;
    let step_id = state.step_id;
    f.store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            tx.execute(
                "UPDATE for_each_cursors SET item_count = 2 WHERE step_id = ?1",
                [step_id.to_string()],
            )?;
            tx.execute(
                "UPDATE recovery_scope_freezes SET state = 'frozen', disposed_at_ms = NULL WHERE scope_id = 'scope.secondary.freeze'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    assert!(
        f.store
            .observe_replay_worker_eligibility(worker_id)
            .unwrap()
            .is_none(),
        "non-first action scope freeze must prevent replay worker eligibility"
    );

    // Unfreeze -> PauseRun -> re-freeze non-first scope -> ResumeRun MUST be blocked by RecoveryInProgress.
    f.store
        .execute_in_writer_tx(WriteCriticality::Normal, |tx, now| {
            tx.execute(
                "UPDATE recovery_scope_freezes SET state = 'disposed', disposed_at_ms = ?1 WHERE scope_id = 'scope.secondary.freeze'",
                [now.as_i64()],
            )?;
            Ok(())
        })
        .unwrap();
    let paused = f
        .store
        .pause_run(PauseRunRequest {
            command_id: unleash_domain::CommandId::from_u128(0xD001),
            request_id: unleash_domain::RequestId::from_u128(0xD001),
            actor_id: caller.actor_id.clone(),
            authority_generation: f.store.active_authority_generation().unwrap(),
            run_id,
            expected_revision: Revision::new(2),
            activities_reconciled: true,
            reason: "pause before refreeze".to_owned(),
        })
        .unwrap();
    assert_eq!(paused.state, unleash_domain::RunState::Paused);
    f.store
        .execute_in_writer_tx(WriteCriticality::Normal, |tx, _| {
            tx.execute(
                "UPDATE recovery_scope_freezes SET state = 'frozen', disposed_at_ms = NULL WHERE scope_id = 'scope.secondary.freeze'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    let blocked_resume = f.store.resume_run(ResumeRunRequest {
        command_id: unleash_domain::CommandId::from_u128(0xD002),
        request_id: unleash_domain::RequestId::from_u128(0xD002),
        actor_id: caller.actor_id.clone(),
        authority_generation: f.store.active_authority_generation().unwrap(),
        run_id,
        expected_revision: paused.revision,
        reason: "must block on secondary freeze".to_owned(),
    });
    assert!(matches!(
        blocked_resume,
        Err(StoreError::RecoveryInProgress(_))
    ));
    f.store
        .execute_in_writer_tx(WriteCriticality::Normal, |tx, now| {
            tx.execute(
                "UPDATE recovery_scope_freezes SET state = 'disposed', disposed_at_ms = ?1 WHERE scope_id = 'scope.secondary.freeze'",
                [now.as_i64()],
            )?;
            Ok(())
        })
        .unwrap();
    f.store
        .resume_run(ResumeRunRequest {
            command_id: unleash_domain::CommandId::from_u128(0xD003),
            request_id: unleash_domain::RequestId::from_u128(0xD003),
            actor_id: caller.actor_id,
            authority_generation: f.store.active_authority_generation().unwrap(),
            run_id,
            expected_revision: paused.revision,
            reason: "resume after unfreeze".to_owned(),
        })
        .unwrap();

    // Acquire fence_1, checkpoint & advance to fence_2, then confirm stale fence_1 is rejected everywhere.
    let commit_1 = admit_replay(&f.store, pool, worker_id);
    let fence_1 = commit_1.lease.fence;
    f.store
        .start_mechanical_replay_worker(
            worker_id,
            commit_1.reservation_id,
            commit_1.lease.lease_id,
            fence_1,
        )
        .unwrap();
    f.store
        .checkpoint_mechanical_replay_worker(
            worker_id,
            commit_1.reservation_id,
            commit_1.lease.lease_id,
            fence_1,
            WaitReason::Timer,
            false,
        )
        .unwrap();
    f.store
        .recover_or_requeue_mechanical_worker(run_id)
        .unwrap();
    let commit_2 = admit_replay(&f.store, pool, worker_id);
    let fence_2 = commit_2.lease.fence;
    assert!(fence_2 > fence_1);
    f.store
        .start_mechanical_replay_worker(
            worker_id,
            commit_2.reservation_id,
            commit_2.lease.lease_id,
            fence_2,
        )
        .unwrap();

    // 1) advance_confirmed_for_each_cursor rejects stale fence_1
    let stale_adv = f.store.advance_confirmed_for_each_cursor(
        run_id,
        step_id,
        worker_id,
        commit_1.lease.lease_id,
        fence_1,
        ItemCursorAdvance {
            item_index: 0,
            batch_size: 1,
            has_after_batch: true,
            item_results_ref: None,
        },
    );
    assert!(matches!(stale_adv, Err(StoreError::StaleFence { .. })));

    // 2) Valid fence_2 advances row 0 -> phase = 'after_batch', then stale fence_1 cannot close after_batch
    assert!(
        f.store
            .advance_confirmed_for_each_cursor(
                run_id,
                step_id,
                worker_id,
                commit_2.lease.lease_id,
                fence_2,
                ItemCursorAdvance {
                    item_index: 0,
                    batch_size: 1,
                    has_after_batch: true,
                    item_results_ref: None,
                },
            )
            .unwrap()
            .is_some()
    );
    let stale_close = f.store.close_confirmed_after_batch_cursor(
        run_id,
        step_id,
        worker_id,
        commit_1.lease.lease_id,
        fence_1,
        1,
    );
    assert!(matches!(stale_close, Err(StoreError::StaleFence { .. })));
    assert_eq!(
        f.store
            .inspect_mechanical_replay_state(run_id)
            .unwrap()
            .cursor
            .unwrap()
            .phase,
        "after_batch"
    );

    // 3) fail_or_block_mechanical_replay_run rejects stale fence_1 in BOTH modes and leaves run running!
    for block_on_unknown in [true, false] {
        let res = f.store.fail_or_block_mechanical_replay_run(
            run_id,
            worker_id,
            Some((commit_1.reservation_id, commit_1.lease.lease_id, fence_1)),
            "STALE",
            "must reject stale fence",
            block_on_unknown,
        );
        assert!(matches!(res, Err(StoreError::StaleFence { .. })));
    }
    let after_stale = f.store.get_run_snapshot(run_id, project, None).unwrap();
    assert_eq!(after_stale.value.state, "running");

    // 4) tx_begin_replay_action refuses re-dispatch after disposition='abandon_effect'
    let BeginMechanicalActionOutcome::Dispatched {
        action_id: ab_act, ..
    } = f
        .store
        .begin_mechanical_replay_action(BeginMechanicalActionRequest {
            definition_node_id: None,
            run_id,
            step_id,
            replay_worker_id: worker_id,
            lease_id: commit_2.lease.lease_id,
            fence: fence_2,
            action_type: "fixture.observe-row".to_owned(),
            scope_key: "scope.secondary.freeze".to_owned(),
            provider_idempotency_key: "wf:abandoned:key-0".to_owned(),
            payload_hash: Sha256Digest::from_bytes(b"abandoned"),
        })
        .unwrap()
    else {
        panic!("expected Dispatched");
    };
    f.store
        .finish_mechanical_item_action(FinishMechanicalItemActionRequest {
            action_id: ab_act,
            replay_worker_id: worker_id,
            lease_id: commit_2.lease.lease_id,
            fence: fence_2,
            outcome_state: "outcome_unknown".to_owned(),
            advance_item: None,
        })
        .unwrap();
    f.store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            tx.execute(
                "UPDATE actions SET disposition = 'abandon_effect' WHERE action_id = ?1",
                [ab_act.to_string()],
            )?;
            Ok(())
        })
        .unwrap();
    let redispatch_abandoned =
        f.store
            .begin_mechanical_replay_action(BeginMechanicalActionRequest {
                definition_node_id: None,
                run_id,
                step_id,
                replay_worker_id: worker_id,
                lease_id: commit_2.lease.lease_id,
                fence: fence_2,
                action_type: "fixture.observe-row".to_owned(),
                scope_key: "scope.secondary.freeze".to_owned(),
                provider_idempotency_key: "wf:abandoned:key-0".to_owned(),
                payload_hash: Sha256Digest::from_bytes(b"abandoned"),
            });
    assert!(matches!(
        redispatch_abandoned,
        Err(StoreError::ContractViolation {
            reason: Some(unleash_protocol::ReasonCode::ContractRejected),
            ..
        })
    ));
}

#[test]
fn t_b8_auto_pause_active_control_revision_does_not_race_item_progress() {
    let dir = local_test_dir("b8-auto-pause-rev").unwrap();
    let (f, create, caller) = workflow_run::prepare(
        StoreConfig::new(dir.path()),
        ActorId::new("user:pause-rev").unwrap(),
        AgentLevel::N,
        |w, s, p| {
            s["scopes"]["implementation"] = json!({"scope_id": p, "scope_revision": 1});
            w["schema_version"] = json!("unleash.workflow.v1.2");
            w["model_policy"] = json!("forbidden");
            w["bindings"] = json!({});
            w["budget"] = json!({
                "max_duration_seconds": 86400,
                "max_step_activations": 20,
                "max_llm_calls": 0,
                "max_output_tokens": 0,
                "max_cost_microusd": 0,
                "max_agent_executions": 0,
                "max_concurrent_action_executions": 1
            });
            w["body"] = json!({
                "id": "rows",
                "kind": "for_each",
                "items": {"source": "path", "path": "/input/rows"},
                "max_items": 10,
                "batch_size": 1,
                "body": {
                    "id": "observe-row",
                    "kind": "action",
                    "operation": {"id": "fixture.observe-row", "version": 1},
                    "contract_profile": {"id": "fixture.observation", "version": 1},
                    "scope_key": "implementation",
                    "inputs": {},
                    "timeout_seconds": 30,
                    "max_attempts": 1,
                    "retry_policy": "never"
                },
                "after_batch": {
                    "id": "record-batch",
                    "kind": "action",
                    "operation": {"id": "fixture.record-batch", "version": 1},
                    "contract_profile": {"id": "fixture.observation", "version": 1},
                    "scope_key": "implementation",
                    "inputs": {},
                    "timeout_seconds": 30,
                    "max_attempts": 1,
                    "retry_policy": "never"
                }
            });
            w["completion"] =
                json!({"success_when": {"op": "exists", "path": "/results/rows/outputs"}});
        },
    );
    let pool = PoolId::from_u128(0xF019_B801);
    f.store
        .configure_execution_pool(ExecutionPoolParams {
            pool_id: pool,
            ..ExecutionPoolParams::default()
        })
        .unwrap();
    let run_id = workflow_run::RUN;
    let mut create = create;
    create.payload.insert("inputs".into(), json!({"rows": []}));
    f.store
        .create_prepared_workflow_run(create, caller.clone())
        .unwrap();
    let started = f
        .store
        .start_prepared_workflow_run(
            f.envelope(300, run_id.as_uuid(), Revision::new(1), "StartRun"),
            caller.clone(),
        )
        .unwrap();
    let control_rev = started.receipt().new_revision;
    let state = f.store.inspect_mechanical_replay_state(run_id).unwrap();
    let worker_id = state.worker.replay_worker_id;
    let step_id = state.step_id;

    f.store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            tx.execute(
                "UPDATE for_each_cursors SET item_count = 3 WHERE step_id = ?1",
                [step_id.to_string()],
            )?;
            Ok(())
        })
        .unwrap();

    let commit = admit_replay(&f.store, pool, worker_id);
    f.store
        .start_mechanical_replay_worker(
            worker_id,
            commit.reservation_id,
            commit.lease.lease_id,
            commit.lease.fence,
        )
        .unwrap();

    // Advance multiple item actions & batch hooks: control revision MUST stay unchanged!
    let BeginMechanicalActionOutcome::Dispatched { action_id: a0, .. } = f
        .store
        .begin_mechanical_replay_action(BeginMechanicalActionRequest {
            definition_node_id: None,
            run_id,
            step_id,
            replay_worker_id: worker_id,
            lease_id: commit.lease.lease_id,
            fence: commit.lease.fence,
            action_type: "fixture.observe-row".to_owned(),
            scope_key: "implementation".to_owned(),
            provider_idempotency_key: "wf:observe-row:row-0".to_owned(),
            payload_hash: Sha256Digest::from_bytes(b"row0"),
        })
        .unwrap()
    else {
        panic!("expected Dispatched");
    };
    f.store
        .finish_mechanical_item_action(FinishMechanicalItemActionRequest {
            action_id: a0,
            replay_worker_id: worker_id,
            lease_id: commit.lease.lease_id,
            fence: commit.lease.fence,
            outcome_state: "observed_success".to_owned(),
            advance_item: Some(ItemCursorAdvance {
                item_index: 0,
                batch_size: 1,
                has_after_batch: true,
                item_results_ref: None,
            }),
        })
        .unwrap();
    let BeginMechanicalActionOutcome::Dispatched { action_id: b0, .. } = f
        .store
        .begin_mechanical_replay_action(BeginMechanicalActionRequest {
            definition_node_id: None,
            run_id,
            step_id,
            replay_worker_id: worker_id,
            lease_id: commit.lease.lease_id,
            fence: commit.lease.fence,
            action_type: "fixture.record-batch".to_owned(),
            scope_key: "implementation".to_owned(),
            provider_idempotency_key: "wf:record-batch:batch-0".to_owned(),
            payload_hash: Sha256Digest::from_bytes(b"batch0"),
        })
        .unwrap()
    else {
        panic!("expected Dispatched");
    };
    f.store
        .finish_mechanical_after_batch_action(FinishMechanicalAfterBatchRequest {
            action_id: b0,
            step_id,
            replay_worker_id: worker_id,
            lease_id: commit.lease.lease_id,
            fence: commit.lease.fence,
            outcome_state: "observed_success".to_owned(),
            end_exclusive: 1,
        })
        .unwrap();
    f.store
        .close_confirmed_after_batch_cursor(
            run_id,
            step_id,
            worker_id,
            commit.lease.lease_id,
            commit.lease.fence,
            1,
        )
        .unwrap();

    let after_progress = f.store.inspect_mechanical_replay_state(run_id).unwrap();
    assert_eq!(
        after_progress.run_revision, control_rev,
        "item/batch progress must not bump control revision of workflow_runs"
    );

    // PauseRun with the initial control_rev MUST succeed cleanly on first attempt!
    let paused = f
        .store
        .pause_run(PauseRunRequest {
            command_id: CommandId::from_u128(0xB801),
            request_id: RequestId::from_u128(0xB801),
            actor_id: caller.actor_id,
            authority_generation: f.store.active_authority_generation().unwrap(),
            run_id,
            expected_revision: control_rev,
            activities_reconciled: true,
            reason: "pause active run without revision race".to_owned(),
        })
        .expect("PauseRun must succeed with initial control_rev");
    assert_eq!(paused.state, RunState::Blocked);
}

#[test]
fn t_a01_102_cross_run_effect_barrier_blocks_unresolved_key_across_runs_in_same_project() {
    let dir = local_test_dir("a01-102-cross-run-barrier").unwrap();
    let (f, create_a, caller) = workflow_run::prepare(
        StoreConfig::new(dir.path()),
        ActorId::new("user:cross-run").unwrap(),
        AgentLevel::N,
        |w, s, p| {
            s["scopes"]["implementation"] = json!({"scope_id": p, "scope_revision": 1});
            w["schema_version"] = json!("unleash.workflow.v1.2");
            w["model_policy"] = json!("forbidden");
            w["bindings"] = json!({});
            w["budget"] = json!({
                "max_duration_seconds": 86400,
                "max_step_activations": 20,
                "max_llm_calls": 0,
                "max_output_tokens": 0,
                "max_cost_microusd": 0,
                "max_agent_executions": 0,
                "max_concurrent_action_executions": 1
            });
            w["body"] = json!({
                "id": "rows",
                "kind": "for_each",
                "items": {"source": "path", "path": "/input/rows"},
                "max_items": 10,
                "batch_size": 1,
                "body": {
                    "id": "observe-row",
                    "kind": "action",
                    "operation": {"id": "fixture.observe-row", "version": 1},
                    "contract_profile": {"id": "fixture.observation", "version": 1},
                    "scope_key": "implementation",
                    "inputs": {},
                    "timeout_seconds": 30,
                    "max_attempts": 1,
                    "retry_policy": "never"
                }
            });
            w["completion"] =
                json!({"success_when": {"op": "exists", "path": "/results/rows/outputs"}});
        },
    );
    let pool = PoolId::from_u128(0xF019_A102);
    f.store
        .configure_execution_pool(ExecutionPoolParams {
            pool_id: pool,
            ..ExecutionPoolParams::default()
        })
        .unwrap();
    let project = create_a.project_id.unwrap();
    let run_a = workflow_run::RUN;
    let mut create_a = create_a;
    create_a
        .payload
        .insert("inputs".into(), json!({"rows": []}));
    f.store
        .create_prepared_workflow_run(create_a.clone(), caller.clone())
        .unwrap();
    f.store
        .start_prepared_workflow_run(
            f.envelope(400, run_a.as_uuid(), Revision::new(1), "StartRun"),
            caller.clone(),
        )
        .unwrap();
    let state_a = f.store.inspect_mechanical_replay_state(run_a).unwrap();
    let commit_a = admit_replay(&f.store, pool, state_a.worker.replay_worker_id);
    f.store
        .start_mechanical_replay_worker(
            state_a.worker.replay_worker_id,
            commit_a.reservation_id,
            commit_a.lease.lease_id,
            commit_a.lease.fence,
        )
        .unwrap();

    // Run A leaves key K in outcome_unknown without disposition.
    let shared_key = "fixture.cross:record-batch:batch:sha256:aaaa";
    let BeginMechanicalActionOutcome::Dispatched {
        action_id: act_a, ..
    } = f
        .store
        .begin_mechanical_replay_action(BeginMechanicalActionRequest {
            definition_node_id: None,
            run_id: run_a,
            step_id: state_a.step_id,
            replay_worker_id: state_a.worker.replay_worker_id,
            lease_id: commit_a.lease.lease_id,
            fence: commit_a.lease.fence,
            action_type: "fixture.observe-row".to_owned(),
            scope_key: "implementation".to_owned(),
            provider_idempotency_key: shared_key.to_owned(),
            payload_hash: Sha256Digest::from_bytes(b"shared"),
        })
        .unwrap()
    else {
        panic!("expected Dispatched in run A");
    };
    f.store
        .finish_mechanical_item_action(FinishMechanicalItemActionRequest {
            action_id: act_a,
            replay_worker_id: state_a.worker.replay_worker_id,
            lease_id: commit_a.lease.lease_id,
            fence: commit_a.lease.fence,
            outcome_state: "outcome_unknown".to_owned(),
            advance_item: None,
        })
        .unwrap();

    // Create and start Run B in a new mission within the SAME project.
    let mission_b = unleash_domain::MissionId::from_u128(0x0005_902B);
    let run_b = RunId::from_u128(0x5902_A102);
    f.store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            let wf_ver: String = tx.query_row(
                "SELECT workflow_version_id FROM workflow_runs WHERE run_id = ?1",
                [run_a.to_string()],
                |r| r.get(0),
            )?;
            let bundle_hash: String = tx.query_row(
                "SELECT effective_bundle_hash FROM workflow_runs WHERE run_id = ?1",
                [run_a.to_string()],
                |r| r.get(0),
            )?;
            tx.execute(
                "INSERT INTO missions(mission_id, project_id, owner_kind, owner_user_id, completion_policy, state, revision)
                 VALUES (?1, ?2, 'user', 'user:cross-run', 'mechanical', 'active', 1)",
                rusqlite::params![mission_b.to_string(), project.to_string()],
            )?;
            let new_step = unleash_domain::StepId::from_uuid(uuid::Uuid::from_u128(0x5902_57E0)).to_string();
            let new_worker = ReplayWorkerId::from_uuid(uuid::Uuid::from_u128(0x5902_7001)).to_string();
            let daemon_auth: String = tx.query_row("SELECT authority_generation FROM daemon_state WHERE singleton = 1", [], |r| r.get(0))?;
            let daemon_epoch: i64 = tx.query_row("SELECT daemon_epoch FROM daemon_state WHERE singleton = 1", [], |r| r.get(0))?;
            tx.execute(
                "INSERT INTO workflow_runs(run_id, mission_id, workflow_version_id, purpose, selection_reason, effective_bundle_hash, state, revision, started_at_ms, max_step_activations, step_activations_used)
                 VALUES (?1, ?2, ?3, 'operational', 'cross-run test', ?4, 'running', 2, 1000, 20, 1)",
                rusqlite::params![run_b.to_string(), mission_b.to_string(), wf_ver, bundle_hash],
            )?;
            tx.execute(
                "INSERT INTO step_instances(step_id, run_id, iteration_id, definition_node_id, iteration_vector, step_attempt, state, revision)
                 VALUES (?1, ?2, NULL, 'rows', '[]', 1, 'ready', 1)",
                rusqlite::params![new_step, run_b.to_string()],
            )?;
            tx.execute(
                "INSERT INTO replay_workers(replay_worker_id, run_id, step_id, attempt_ordinal, authority_generation, daemon_epoch, fence, state, admission_class, revision, queued_at_ms)
                 VALUES (?1, ?2, ?3, 1, ?4, ?5, 0, 'queued', 'work', 1, 1000)",
                rusqlite::params![new_worker, run_b.to_string(), new_step, daemon_auth, daemon_epoch],
            )?;
            Ok(())
        })
        .unwrap();

    let state_b = f.store.inspect_mechanical_replay_state(run_b).unwrap();
    let commit_b = admit_replay(&f.store, pool, state_b.worker.replay_worker_id);
    f.store
        .start_mechanical_replay_worker(
            state_b.worker.replay_worker_id,
            commit_b.reservation_id,
            commit_b.lease.lease_id,
            commit_b.lease.fence,
        )
        .unwrap();

    // Run B MUST NOT dispatch shared_key while act_a in Run A is unresolved!
    let err_b = f
        .store
        .begin_mechanical_replay_action(BeginMechanicalActionRequest {
            definition_node_id: None,
            run_id: run_b,
            step_id: state_b.step_id,
            replay_worker_id: state_b.worker.replay_worker_id,
            lease_id: commit_b.lease.lease_id,
            fence: commit_b.lease.fence,
            action_type: "fixture.observe-row".to_owned(),
            scope_key: "implementation".to_owned(),
            provider_idempotency_key: shared_key.to_owned(),
            payload_hash: Sha256Digest::from_bytes(b"shared"),
        })
        .expect_err("second run must be blocked before dispatching unresolved key of run A");
    match err_b {
        StoreError::ActionOutcomeUnknown { action_id, .. } => {
            assert_eq!(
                action_id, act_a,
                "blocker error must name the originating unresolved action of Run A"
            );
        }
        other => panic!("expected ActionOutcomeUnknown naming Run A's action, got {other:?}"),
    }

    // Confirm zero action row inserted for Run B.
    let run_b_actions = f
        .store
        .inspect_mechanical_replay_state(run_b)
        .unwrap()
        .actions;
    assert!(
        run_b_actions.is_empty(),
        "Run B must not insert an action row when blocked by cross-run effect barrier"
    );
}

#[test]
fn t_a01_103_pause_acked_then_epoch_crash_recovers_to_paused_and_frees_slot_plus_cancel() {
    let dir = local_test_dir("a01-103-pause-kill").unwrap();
    let (f, create, caller) = workflow_run::prepare(
        StoreConfig::new(dir.path()),
        ActorId::new("user:pause-kill").unwrap(),
        AgentLevel::N,
        |w, s, p| {
            s["scopes"]["implementation"] = json!({"scope_id": p, "scope_revision": 1});
            w["schema_version"] = json!("unleash.workflow.v1.2");
            w["model_policy"] = json!("forbidden");
            w["bindings"] = json!({});
            w["budget"] = json!({
                "max_duration_seconds": 86400,
                "max_step_activations": 20,
                "max_llm_calls": 0,
                "max_output_tokens": 0,
                "max_cost_microusd": 0,
                "max_agent_executions": 0,
                "max_concurrent_action_executions": 1
            });
            w["body"] = json!({
                "id": "rows",
                "kind": "for_each",
                "items": {"source": "path", "path": "/input/rows"},
                "max_items": 10,
                "batch_size": 1,
                "body": {
                    "id": "observe-row",
                    "kind": "action",
                    "operation": {"id": "fixture.observe-row", "version": 1},
                    "contract_profile": {"id": "fixture.observation", "version": 1},
                    "scope_key": "implementation",
                    "inputs": {},
                    "timeout_seconds": 30,
                    "max_attempts": 1,
                    "retry_policy": "never"
                }
            });
            w["completion"] =
                json!({"success_when": {"op": "exists", "path": "/results/rows/outputs"}});
        },
    );
    let pool = PoolId::from_u128(0xF019_A103);
    f.store
        .configure_execution_pool(ExecutionPoolParams {
            pool_id: pool,
            ..ExecutionPoolParams::default()
        })
        .unwrap();
    // Initial daemon boot sequence so DaemonRecoveryStarted exists at epoch 1 (real daemon crash increments epoch to 2).
    let (_, prev_1, ev_1) = f
        .store
        .enter_daemon_recovery("boot-epoch-1", DaemonInstanceId::from_u128(0x1))
        .unwrap();
    f.store
        .finish_daemon_recovery(prev_1, ev_1.event_id, Vec::new())
        .unwrap();
    let run_id = workflow_run::RUN;
    let mut create = create;
    create.payload.insert("inputs".into(), json!({"rows": []}));
    f.store
        .create_prepared_workflow_run(create, caller.clone())
        .unwrap();
    let started = f
        .store
        .start_prepared_workflow_run(
            f.envelope(500, run_id.as_uuid(), Revision::new(1), "StartRun"),
            caller.clone(),
        )
        .unwrap();
    let state = f.store.inspect_mechanical_replay_state(run_id).unwrap();
    let worker_id = state.worker.replay_worker_id;
    let commit = admit_replay(&f.store, pool, worker_id);
    f.store
        .start_mechanical_replay_worker(
            worker_id,
            commit.reservation_id,
            commit.lease.lease_id,
            commit.lease.fence,
        )
        .unwrap();

    // PauseRun acked while worker is actively running -> run is 'blocked' (pause intention).
    let paused = f
        .store
        .pause_run(PauseRunRequest {
            command_id: CommandId::from_u128(0x00A1_0301),
            request_id: RequestId::from_u128(0x00A1_0301),
            actor_id: caller.actor_id.clone(),
            authority_generation: f.store.active_authority_generation().unwrap(),
            run_id,
            expected_revision: started.receipt().new_revision,
            activities_reconciled: true,
            reason: "pause before crash".to_owned(),
        })
        .unwrap();
    assert_eq!(paused.state, RunState::Blocked);

    // Simulate daemon SIGKILL BEFORE handle_non_running_checkpoint ran, followed by restart recovery!
    let (_d_row, prev_mode, started_ev) = f
        .store
        .enter_daemon_recovery("boot-epoch-2", DaemonInstanceId::from_u128(0x2))
        .unwrap();
    f.store
        .finish_daemon_recovery(prev_mode, started_ev.event_id, Vec::new())
        .unwrap();

    let after_restart = f.store.inspect_mechanical_replay_state(run_id).unwrap();
    assert_eq!(
        after_restart.run_state, "paused",
        "pause-intended blocked replay run must recover cleanly to paused on restart"
    );
    assert!(
        after_restart.active_reservation.is_none(),
        "stale slot reservation from dead epoch must be released on recovery"
    );

    // CancelRun from paused must reach Cancelled cleanly OR ResumeRun must requeue cleanly.
    let resumed = f
        .store
        .resume_run(ResumeRunRequest {
            command_id: CommandId::from_u128(0x00A1_0302),
            request_id: RequestId::from_u128(0x00A1_0302),
            actor_id: caller.actor_id.clone(),
            authority_generation: f.store.active_authority_generation().unwrap(),
            run_id,
            expected_revision: after_restart.run_revision,
            reason: "resume after pause-kill recovery".to_owned(),
        })
        .expect("ResumeRun after pause-kill recovery must succeed");
    assert_eq!(resumed.state, RunState::Running);

    let active = f.store.list_active_mechanical_replay_runs().unwrap();
    assert!(active.contains(&run_id));
    let requeued = f
        .store
        .recover_or_requeue_mechanical_worker(run_id)
        .unwrap();
    assert_eq!(requeued, Some(worker_id));

    // Also test: CancelRun leaving run 'cancelling' across epoch crash -> recovers to 'cancelled'.
    let commit_2 = admit_replay(&f.store, pool, worker_id);
    f.store
        .start_mechanical_replay_worker(
            worker_id,
            commit_2.reservation_id,
            commit_2.lease.lease_id,
            commit_2.lease.fence,
        )
        .unwrap();
    let cancelling = f
        .store
        .cancel_run(CancelRunRequest {
            command_id: CommandId::from_u128(0x00A1_0303),
            request_id: RequestId::from_u128(0x00A1_0303),
            actor_id: caller.actor_id,
            authority_generation: f.store.active_authority_generation().unwrap(),
            run_id,
            expected_revision: resumed.revision,
            reconcile_immediately: true,
            reason: "cancel before epoch crash".to_owned(),
        })
        .unwrap();
    assert_eq!(cancelling.state, RunState::Cancelling);

    let (_d_row3, prev_mode3, started_ev3) = f
        .store
        .enter_daemon_recovery("boot-epoch-3", DaemonInstanceId::from_u128(0x3))
        .unwrap();
    f.store
        .finish_daemon_recovery(prev_mode3, started_ev3.event_id, Vec::new())
        .unwrap();

    let after_cancel_restart = f.store.inspect_mechanical_replay_state(run_id).unwrap();
    assert_eq!(after_cancel_restart.run_state, "cancelled");
    assert!(after_cancel_restart.active_reservation.is_none());
}

#[test]
fn t_func_auto_done_02_store_guard_false_and_unknown_transitions() {
    for (label, done, expected_state, expected_deadline_state) in [
        (
            "false -> failed DONE_NOT_MET",
            unleash_domain::GuardTruth::False,
            "failed",
            "cancelled",
        ),
        (
            "unknown -> blocked GUARD_UNKNOWN",
            unleash_domain::GuardTruth::Unknown,
            "blocked",
            "armed",
        ),
    ] {
        let dir = local_test_dir("done02-store").unwrap();
        let (f, create, caller) = workflow_run::prepare(
            StoreConfig::new(dir.path()),
            ActorId::new("user:done02-store").unwrap(),
            AgentLevel::N,
            |w, s, p| {
                s["scopes"]["implementation"] = json!({"scope_id": p, "scope_revision": 1});
                w["schema_version"] = json!("unleash.workflow.v1.2");
                w["model_policy"] = json!("forbidden");
                w["bindings"] = json!({});
                w["budget"] = json!({
                    "max_duration_seconds": 86400,
                    "max_step_activations": 20,
                    "max_llm_calls": 0,
                    "max_output_tokens": 0,
                    "max_cost_microusd": 0,
                    "max_agent_executions": 0,
                    "max_concurrent_action_executions": 1
                });
                w["body"] = json!({
                    "id": "seq",
                    "kind": "sequence",
                    "steps": [{
                        "id": "a1",
                        "kind": "action",
                        "operation": {"id": "fixture.observe-row", "version": 1},
                        "contract_profile": {"id": "fixture.observation", "version": 1},
                        "scope_key": "implementation",
                        "inputs": {},
                        "timeout_seconds": 30,
                        "max_attempts": 1,
                        "retry_policy": "never"
                    }]
                });
                w["completion"] =
                    json!({"success_when": {"op": "exists", "path": "/results/seq/outputs"}});
            },
        );
        let pool = PoolId::from_u128(0xF019_D002);
        f.store
            .configure_execution_pool(ExecutionPoolParams {
                pool_id: pool,
                ..ExecutionPoolParams::default()
            })
            .unwrap();
        let run_id = workflow_run::RUN;
        f.store
            .create_prepared_workflow_run(create, caller.clone())
            .unwrap();
        f.store
            .start_prepared_workflow_run(
                f.envelope(600, run_id.as_uuid(), Revision::new(1), "StartRun"),
                caller,
            )
            .unwrap();
        let state = f.store.inspect_mechanical_replay_state(run_id).unwrap();
        let commit = admit_replay(&f.store, pool, state.worker.replay_worker_id);
        f.store
            .start_mechanical_replay_worker(
                state.worker.replay_worker_id,
                commit.reservation_id,
                commit.lease.lease_id,
                commit.lease.fence,
            )
            .unwrap();

        f.store
            .complete_mechanical_replay_run_with_guard(
                run_id,
                state.worker.replay_worker_id,
                commit.reservation_id,
                commit.lease.lease_id,
                commit.lease.fence,
                done,
                Some("guard evaluation verdict"),
            )
            .unwrap();

        let after = f.store.inspect_mechanical_replay_state(run_id).unwrap();
        assert_eq!(after.run_state, expected_state, "{label}");
        assert!(
            after.active_reservation.is_none(),
            "{label} frees reservation"
        );
        assert_eq!(after.worker.state, "ended", "{label} ends worker");

        let deadline_state: String = f
            .store
            .read_snapshot(|conn, _| {
                Ok(conn.query_row(
                    "SELECT state FROM workflow_timers WHERE run_id = ?1 AND timer_kind = 'run_deadline' AND step_id IS NULL",
                    [run_id.to_string()],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(
            deadline_state, expected_deadline_state,
            "{label} deadline state"
        );
    }
}

#[test]
fn t_a01_306_repeated_replay_eligibility_and_checkpoint_never_leak_preparation_pins() {
    let dir = local_test_dir("a01-306-pins").unwrap();
    let (f, create, caller) = workflow_run::prepare(
        StoreConfig::new(dir.path()),
        ActorId::new("user:a01-306").unwrap(),
        AgentLevel::N,
        |w, s, p| {
            s["scopes"]["implementation"] = json!({"scope_id": p, "scope_revision": 1});
            w["schema_version"] = json!("unleash.workflow.v1.2");
            w["model_policy"] = json!("forbidden");
            w["bindings"] = json!({});
            w["budget"] = json!({
                "max_duration_seconds": 86400,
                "max_step_activations": 20,
                "max_llm_calls": 0,
                "max_output_tokens": 0,
                "max_cost_microusd": 0,
                "max_agent_executions": 0,
                "max_concurrent_action_executions": 1
            });
            w["body"] = json!({
                "id": "seq",
                "kind": "sequence",
                "steps": [{
                    "id": "a1",
                    "kind": "action",
                    "operation": {"id": "fixture.observe-row", "version": 1},
                    "contract_profile": {"id": "fixture.observation", "version": 1},
                    "scope_key": "implementation",
                    "inputs": {},
                    "timeout_seconds": 30,
                    "max_attempts": 1,
                    "retry_policy": "never"
                }]
            });
            w["completion"] =
                json!({"success_when": {"op": "exists", "path": "/results/seq/outputs"}});
        },
    );
    let pool = PoolId::from_u128(0xF019_A306);
    f.store
        .configure_execution_pool(ExecutionPoolParams {
            pool_id: pool,
            ..ExecutionPoolParams::default()
        })
        .unwrap();
    let run_id = workflow_run::RUN;
    f.store
        .create_prepared_workflow_run(create, caller.clone())
        .unwrap();
    f.store
        .start_prepared_workflow_run(
            f.envelope(700, run_id.as_uuid(), Revision::new(1), "StartRun"),
            caller,
        )
        .unwrap();
    let state = f.store.inspect_mechanical_replay_state(run_id).unwrap();
    let worker_id = state.worker.replay_worker_id;

    for _ in 0..4 {
        f.store
            .execute_in_writer_tx(unleash_store::WriteCriticality::Normal, |tx, _| {
                tx.execute(
                    "UPDATE admission_source_clock SET revision = revision + 1 WHERE singleton = 1",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
        let ev = f
            .store
            .observe_replay_worker_eligibility(worker_id)
            .unwrap()
            .expect("eligibility observed");
        let ref_count: i64 = f
            .store
            .read_snapshot(|conn, _| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM object_references
                     WHERE owner_kind = 'evidence' AND owner_id = ?1 AND state = 'live'",
                    [ev.to_string()],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(
            ref_count, 1,
            "chaque évidence d'éligibilité créée doit publier sa référence vivante"
        );
    }

    let held_pins: i64 = f
        .store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM object_pins
                 WHERE pin_kind = 'preparation' AND state IN ('held', 'reconciling')",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(
        held_pins, 0,
        "A01-306: aucune épingle preparation ne doit rester bloquée en held après observation already_live"
    );

    let commit = admit_replay(&f.store, pool, worker_id);
    f.store
        .start_mechanical_replay_worker(
            worker_id,
            commit.reservation_id,
            commit.lease.lease_id,
            commit.lease.fence,
        )
        .unwrap();

    // Pré-insérer l'objet CAS du payload de checkpoint pour exercer already_live == true côté checkpoint aussi.
    let ck_payload = json!({
        "schema_version": 1,
        "kind": "mechanical_replay_checkpoint",
        "replay_worker_id": worker_id,
        "run_id": run_id,
        "fence": commit.lease.fence,
    });
    let ck_bytes = unleash_protocol::canonicalize_to_vec(&ck_payload).unwrap();
    let ck_hash = unleash_domain::Sha256Digest::from_bytes(&ck_bytes);
    let ck_prep = f
        .store
        .prepare_object(unleash_store::PrepareObjectRequest {
            object_hash: ck_hash,
            byte_length: u64::try_from(ck_bytes.len()).unwrap(),
            media_type: "application/json".to_owned(),
            owner_kind: "evidence".to_owned(),
            owner_id: "preseeded-checkpoint".to_owned(),
        })
        .unwrap();
    f.store
        .write_prepared_object_bytes(&ck_prep, &ck_bytes)
        .unwrap();
    f.store
        .publish_object_reference(unleash_store::PublishObjectReferenceRequest {
            object_hash: ck_hash,
            pin_id: ck_prep.pin_id,
            object_generation: ck_prep.object_generation,
            owner_kind: "evidence".to_owned(),
            owner_id: "preseeded-checkpoint".to_owned(),
            source_field: "object_hash".to_owned(),
        })
        .unwrap();

    f.store
        .checkpoint_mechanical_replay_worker(
            worker_id,
            commit.reservation_id,
            commit.lease.lease_id,
            commit.lease.fence,
            unleash_domain::WaitReason::WaitingOwner,
            true,
        )
        .unwrap();

    let held_after_ck: i64 = f
        .store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM object_pins
                 WHERE pin_kind = 'preparation' AND state IN ('held', 'reconciling')",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(
        held_after_ck, 0,
        "A01-306: checkpoint_mechanical_replay_worker ne doit jamais fuir une épingle preparation"
    );
}

#[test]
fn t_q15_fail_replay_run_forbids_failed_and_reservation_release_while_action_open() {
    let dir = local_test_dir("q15-fail-forbid-open").unwrap();
    let (f, create, caller) = workflow_run::prepare(
        StoreConfig::new(dir.path()),
        ActorId::new("user:q15-open").unwrap(),
        AgentLevel::N,
        |w, s, p| {
            s["scopes"]["implementation"] = json!({"scope_id": p, "scope_revision": 1});
            w["schema_version"] = json!("unleash.workflow.v1.2");
            w["model_policy"] = json!("forbidden");
            w["bindings"] = json!({});
            w["budget"] = json!({
                "max_duration_seconds": 86400,
                "max_step_activations": 20,
                "max_llm_calls": 0,
                "max_output_tokens": 0,
                "max_cost_microusd": 0,
                "max_agent_executions": 0,
                "max_concurrent_action_executions": 1
            });
            w["body"] = json!({
                "id": "seq",
                "kind": "sequence",
                "steps": [{
                    "id": "a1",
                    "kind": "action",
                    "operation": {"id": "fixture.observe-row", "version": 1},
                    "contract_profile": {"id": "fixture.observation", "version": 1},
                    "scope_key": "implementation",
                    "inputs": {},
                    "timeout_seconds": 30,
                    "max_attempts": 1,
                    "retry_policy": "never"
                }]
            });
            w["completion"] =
                json!({"success_when": {"op": "exists", "path": "/results/seq/outputs"}});
        },
    );
    let pool = PoolId::from_u128(0x0015_0001);
    f.store
        .configure_execution_pool(ExecutionPoolParams {
            pool_id: pool,
            ..ExecutionPoolParams::default()
        })
        .unwrap();
    let run_id = workflow_run::RUN;
    f.store
        .create_prepared_workflow_run(create, caller.clone())
        .unwrap();
    f.store
        .start_prepared_workflow_run(
            f.envelope(710, run_id.as_uuid(), Revision::new(1), "StartRun"),
            caller,
        )
        .unwrap();
    let st = f.store.inspect_mechanical_replay_state(run_id).unwrap();
    let worker_id = st.worker.replay_worker_id;
    let commit = admit_replay(&f.store, pool, worker_id);
    f.store
        .start_mechanical_replay_worker(
            worker_id,
            commit.reservation_id,
            commit.lease.lease_id,
            commit.lease.fence,
        )
        .unwrap();
    let BeginMechanicalActionOutcome::Dispatched { action_id, .. } = f
        .store
        .begin_mechanical_replay_action(BeginMechanicalActionRequest {
            definition_node_id: None,
            run_id,
            step_id: st.step_id,
            replay_worker_id: worker_id,
            lease_id: commit.lease.lease_id,
            fence: commit.lease.fence,
            action_type: "fixture.observe-row".to_owned(),
            scope_key: "implementation".to_owned(),
            provider_idempotency_key: "wf:q15:item:0".to_owned(),
            payload_hash: Sha256Digest::from_bytes(b"q15-open"),
        })
        .unwrap()
    else {
        panic!("Dispatched expected");
    };

    // Appel délibéré avec block_on_unknown = false alors que l'action est encore 'dispatching' :
    // le store doit REFUSER de passer en failed / libérer la place, et forcer blocked + outcome_unknown.
    f.store
        .fail_or_block_mechanical_replay_run(
            run_id,
            worker_id,
            Some((
                commit.reservation_id,
                commit.lease.lease_id,
                commit.lease.fence,
            )),
            "CONTRACT_REJECTED",
            "erreur simulée après begin_mechanical_replay_action",
            false,
        )
        .unwrap();

    let after = f.store.inspect_mechanical_replay_state(run_id).unwrap();
    assert_eq!(after.run_state, "blocked");
    assert_eq!(after.worker.state, "reconciling");
    assert!(
        after.active_reservation.is_some(),
        "capacity reservation must stay held/reconciling when an action is open"
    );
    let act_row = after
        .actions
        .iter()
        .find(|a| a.action_id == action_id)
        .expect("open action present");
    assert_eq!(act_row.state, "outcome_unknown");
    assert!(act_row.disposition.is_none());

    let (res_state, lease_state): (String, String) = f
        .store
        .read_snapshot(|conn, _| {
            let res: String = conn.query_row(
                "SELECT state FROM capacity_reservations WHERE reservation_id = ?1",
                [commit.reservation_id.to_string()],
                |r| r.get(0),
            )?;
            let lease: String = conn.query_row(
                "SELECT state FROM resource_leases WHERE lease_id = ?1",
                [commit.lease.lease_id.to_string()],
                |r| r.get(0),
            )?;
            Ok((res, lease))
        })
        .unwrap();
    assert_eq!(res_state, "reconciling");
    assert_eq!(lease_state, "reconciling");
}

#[test]
fn t_q15_queued_replay_admission_skips_eligibility_writes_when_pool_full() {
    let dir = local_test_dir("q15-full-pool-no-obs-spam").unwrap();
    let (f, create1, caller) = workflow_run::prepare(
        StoreConfig::new(dir.path()),
        ActorId::new("user:q15-pool").unwrap(),
        AgentLevel::N,
        |w, s, p| {
            s["scopes"]["implementation"] = json!({"scope_id": p, "scope_revision": 1});
            w["schema_version"] = json!("unleash.workflow.v1.2");
            w["model_policy"] = json!("forbidden");
            w["bindings"] = json!({});
            w["budget"] = json!({
                "max_duration_seconds": 86400,
                "max_step_activations": 20,
                "max_llm_calls": 0,
                "max_output_tokens": 0,
                "max_cost_microusd": 0,
                "max_agent_executions": 0,
                "max_concurrent_action_executions": 1
            });
            w["body"] = json!({
                "id": "seq",
                "kind": "sequence",
                "steps": [{
                    "id": "a1",
                    "kind": "action",
                    "operation": {"id": "fixture.observe-row", "version": 1},
                    "contract_profile": {"id": "fixture.observation", "version": 1},
                    "scope_key": "implementation",
                    "inputs": {},
                    "timeout_seconds": 30,
                    "max_attempts": 1,
                    "retry_policy": "never"
                }]
            });
            w["completion"] =
                json!({"success_when": {"op": "exists", "path": "/results/seq/outputs"}});
        },
    );
    let pool = PoolId::from_u128(0x0015_0002);
    f.store
        .configure_execution_pool(ExecutionPoolParams {
            pool_id: pool,
            requested_limit: 1,
            ..ExecutionPoolParams::default()
        })
        .unwrap();

    let run1 = workflow_run::RUN;
    let run2 = RunId::from_u128(0x0015_1002);
    f.store
        .create_prepared_workflow_run(create1.clone(), caller.clone())
        .unwrap();
    f.store
        .start_prepared_workflow_run(
            f.envelope(801, run1.as_uuid(), Revision::new(1), "StartRun"),
            caller.clone(),
        )
        .unwrap();

    let mut create2 = f.envelope(802, run2.as_uuid(), Revision::INITIAL, "CreateRun");
    create2.payload = create1.payload;
    f.store
        .create_prepared_workflow_run(create2, caller.clone())
        .unwrap();
    f.store
        .start_prepared_workflow_run(
            f.envelope(803, run2.as_uuid(), Revision::new(1), "StartRun"),
            caller,
        )
        .unwrap();

    let st1 = f.store.inspect_mechanical_replay_state(run1).unwrap();
    let st2 = f.store.inspect_mechanical_replay_state(run2).unwrap();
    let w1 = st1.worker.replay_worker_id;
    let w2 = st2.worker.replay_worker_id;

    let c1 = admit_replay(&f.store, pool, w1);
    f.store
        .start_mechanical_replay_worker(w1, c1.reservation_id, c1.lease.lease_id, c1.lease.fence)
        .unwrap();
    let _ = f.store.observe_replay_worker_eligibility(w2).unwrap();

    let count_w2_obs = || -> i64 {
        f.store
            .read_snapshot(|conn, _| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM evidence WHERE snapshot_ref LIKE ?1",
                    [format!("execution-eligibility:v1:replay_worker:{w2}:%")],
                    |r| r.get(0),
                )?)
            })
            .unwrap()
    };
    let initial_obs = count_w2_obs();

    for i in 0..8_u32 {
        f.store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
                tx.execute(
                    "UPDATE admission_source_clock SET revision = revision + 1 WHERE singleton = 1",
                    [],
                )?;
                let _ = i;
                Ok(())
            })
            .unwrap();
        let (outcome, ()) = f
            .store
            .commit_replay_worker_admission(pool, w2, |_snap| Ok((AdmissionDecision::Wait, ())))
            .unwrap();
        assert!(matches!(outcome, AdmissionOutcome::Unchanged));
    }

    assert_eq!(
        count_w2_obs(),
        initial_obs,
        "Q15: commit_replay_worker_admission must not insert new eligibility evidence rows while the pool is full"
    );

    // Une fois la place libérée, w2 est bien rafraîchi et admis sans aucune perte.
    f.store
        .complete_mechanical_replay_run(
            run1,
            w1,
            c1.reservation_id,
            c1.lease.lease_id,
            c1.lease.fence,
        )
        .unwrap();
    let (outcome, ()) = f
        .store
        .commit_replay_worker_admission(pool, w2, move |snap| {
            let mut deltas = BTreeMap::new();
            let cand = snap
                .queued
                .iter()
                .find(|c| c.unit == AdmissionUnit::Replay(w2))
                .expect("w2 eligible once slot is free");
            assert!(cand.eligibility_evidence.is_some());
            deltas.insert(cand.project_id, 0);
            Ok((
                AdmissionDecision::Admit {
                    unit: AdmissionUnit::Replay(w2),
                    deficit_deltas: deltas,
                    consecutive_controls: 0,
                    budgets: Vec::new(),
                },
                (),
            ))
        })
        .unwrap();
    assert!(matches!(outcome, AdmissionOutcome::Admitted(_)));
}

#[test]
fn t_f005_cancel_checkpoint_closes_activation_after_pause_resume_and_preserves_unknown() {
    // The unknown branch runs first: cancellation may not invent quiescence.
    for unresolved in [true, false] {
        let dir = local_test_dir("f005-cancel-checkpoint").unwrap();
        let (f, create, caller) = workflow_run::prepare(
            StoreConfig::new(dir.path()),
            ActorId::new("user:workflow-fixture").unwrap(),
            AgentLevel::N,
            |w, scopes, project| {
                scopes["scopes"]["implementation"] =
                    json!({"scope_id": project, "scope_revision": 1});
                w["schema_version"] = json!("unleash.workflow.v1.2");
                w["model_policy"] = json!("forbidden");
                w["bindings"] = json!({});
                w["budget"] = json!({
                    "max_duration_seconds":60,"max_step_activations":10,
                    "max_llm_calls":0,"max_output_tokens":0,"max_cost_microusd":0,
                    "max_agent_executions":0,"max_concurrent_action_executions":1
                });
                w["body"] = json!({
                    "id":"controls","kind":"sequence","steps":[
                        {"id":"observe_0","kind":"action",
                         "operation":{"id":"demo.data.observe","version":1},
                         "contract_profile":{"id":"demo.contract.observe","version":1},
                         "scope_key":"implementation","inputs":{},"timeout_seconds":5,
                         "max_attempts":1,"retry_policy":"never"},
                        {"id":"observe_1","kind":"action",
                         "operation":{"id":"demo.data.observe","version":1},
                         "contract_profile":{"id":"demo.contract.observe","version":1},
                         "scope_key":"implementation","inputs":{},"timeout_seconds":5,
                         "max_attempts":1,"retry_policy":"never"}
                    ]
                });
                w["completion"] = json!({"success_when":
                    {"op":"eq","path":"/results/controls/status","value":"succeeded"}});
            },
        );
        let project = create.project_id.unwrap();
        let run = workflow_run::RUN;
        let pool = PoolId::from_u128(0xF005_C005);
        f.store
            .configure_execution_pool(ExecutionPoolParams {
                pool_id: pool,
                ..ExecutionPoolParams::default()
            })
            .unwrap();
        f.store
            .create_prepared_workflow_run(create, caller.clone())
            .unwrap();
        f.store
            .start_prepared_workflow_run(
                f.envelope(23, run.as_uuid(), Revision::new(1), "StartRun"),
                caller.clone(),
            )
            .unwrap();
        let initial = f.store.inspect_mechanical_replay_state(run).unwrap();
        let worker = initial.worker.replay_worker_id;
        let first = admit_replay(&f.store, pool, worker);
        f.store
            .start_mechanical_replay_worker(
                worker,
                first.reservation_id,
                first.lease.lease_id,
                first.lease.fence,
            )
            .unwrap();
        let BeginMechanicalActionOutcome::Dispatched { action_id, .. } = f
            .store
            .begin_mechanical_replay_action(BeginMechanicalActionRequest {
                definition_node_id: Some("observe_0".to_owned()),
                run_id: run,
                step_id: initial.step_id,
                replay_worker_id: worker,
                lease_id: first.lease.lease_id,
                fence: first.lease.fence,
                action_type: "demo.data.observe".to_owned(),
                scope_key: "implementation".to_owned(),
                provider_idempotency_key: "cancel-checkpoint:observe_0:root".to_owned(),
                payload_hash: Sha256Digest::from_bytes(b"observation0"),
            })
            .unwrap()
        else {
            panic!("fresh local observation");
        };
        f.store
            .finish_mechanical_item_action_with_outputs(
                FinishMechanicalItemActionRequest {
                    action_id,
                    replay_worker_id: worker,
                    lease_id: first.lease.lease_id,
                    fence: first.lease.fence,
                    outcome_state: "observed_success".to_owned(),
                    advance_item: None,
                },
                json!({"mutation_count":0}),
            )
            .unwrap();
        let before_pause = f.store.inspect_mechanical_replay_state(run).unwrap();
        let action_revision = before_pause.actions[0].revision;
        let authority = f.store.active_authority_generation().unwrap();
        let pause = f
            .store
            .pause_run(PauseRunRequest {
                command_id: CommandId::from_u128(0xF005_C001),
                request_id: RequestId::from_u128(0xF005_C001),
                actor_id: caller.actor_id.clone(),
                authority_generation: authority,
                run_id: run,
                expected_revision: before_pause.run_revision,
                activities_reconciled: false,
                reason: "pause after actual observation".to_owned(),
            })
            .unwrap();
        assert_eq!(pause.state, RunState::Blocked);
        f.store
            .checkpoint_mechanical_replay_worker(
                worker,
                first.reservation_id,
                first.lease.lease_id,
                first.lease.fence,
                WaitReason::WaitingOwner,
                true,
            )
            .unwrap();
        let paused = f.store.inspect_mechanical_replay_state(run).unwrap();
        assert_eq!(paused.run_state, "paused");
        f.store
            .resume_run(ResumeRunRequest {
                command_id: CommandId::from_u128(0xF005_C002),
                request_id: RequestId::from_u128(0xF005_C002),
                actor_id: caller.actor_id.clone(),
                authority_generation: authority,
                run_id: run,
                expected_revision: paused.run_revision,
                reason: "resume before cancellation".to_owned(),
            })
            .unwrap();
        f.store.recover_or_requeue_mechanical_worker(run).unwrap();
        let second = admit_replay(&f.store, pool, worker);
        assert!(second.lease.fence > first.lease.fence);
        f.store
            .start_mechanical_replay_worker(
                worker,
                second.reservation_id,
                second.lease.lease_id,
                second.lease.fence,
            )
            .unwrap();
        if unresolved {
            let BeginMechanicalActionOutcome::Dispatched {
                action_id: unknown, ..
            } = f
                .store
                .begin_mechanical_replay_action(BeginMechanicalActionRequest {
                    definition_node_id: Some("observe_1".to_owned()),
                    run_id: run,
                    step_id: initial.step_id,
                    replay_worker_id: worker,
                    lease_id: second.lease.lease_id,
                    fence: second.lease.fence,
                    action_type: "demo.data.observe".to_owned(),
                    scope_key: "implementation".to_owned(),
                    provider_idempotency_key: "cancel-checkpoint:observe_1:root".to_owned(),
                    payload_hash: Sha256Digest::from_bytes(b"unknown-observation"),
                })
                .unwrap()
            else {
                panic!("fresh unresolved effect");
            };
            f.store
                .finish_mechanical_item_action(FinishMechanicalItemActionRequest {
                    action_id: unknown,
                    replay_worker_id: worker,
                    lease_id: second.lease.lease_id,
                    fence: second.lease.fence,
                    outcome_state: "outcome_unknown".to_owned(),
                    advance_item: None,
                })
                .unwrap();
        }
        let before_cancel = f.store.inspect_mechanical_replay_state(run).unwrap();
        let cancelled = f
            .store
            .cancel_run(CancelRunRequest {
                command_id: CommandId::from_u128(0xF005_C003),
                request_id: RequestId::from_u128(0xF005_C003),
                actor_id: caller.actor_id.clone(),
                authority_generation: authority,
                run_id: run,
                expected_revision: before_cancel.run_revision,
                reconcile_immediately: true,
                reason: "cancel active resumed replay".to_owned(),
            })
            .unwrap();
        assert_eq!(cancelled.state, RunState::Cancelling);
        let checkpoint = f.store.checkpoint_mechanical_replay_worker(
            worker,
            second.reservation_id,
            second.lease.lease_id,
            second.lease.fence,
            WaitReason::WaitingOwner,
            false,
        );
        let after = f.store.inspect_mechanical_replay_state(run).unwrap();
        assert_eq!(after.actions[0].action_id, action_id);
        assert_eq!(after.actions[0].state, "observed_success");
        assert_eq!(after.actions[0].revision, action_revision);
        assert_eq!(after.actions[0].outputs, Some(json!({"mutation_count":0})));
        let (reservation,lease,proofs,terminal_events):(String,String,i64,i64) =
            f.store.read_snapshot(|conn,_| {
                let reservation=conn.query_row(
                    "SELECT state FROM capacity_reservations WHERE reservation_id=?1",
                    [second.reservation_id.to_string()],|r|r.get(0))?;
                let lease=conn.query_row("SELECT state FROM resource_leases WHERE lease_id=?1",
                    [second.lease.lease_id.to_string()],|r|r.get(0))?;
                let proofs=conn.query_row(
                    "SELECT COUNT(*) FROM evidence WHERE snapshot_ref LIKE ?1",
                    [format!("execution-checkpoint:v1:%:{}:%",second.reservation_id)],|r|r.get(0))?;
                let terminal_events=conn.query_row(
                    "SELECT COUNT(*) FROM events WHERE aggregate_id=?1 AND event_type='RunTerminated'",
                    [run.to_string()],|r|r.get(0))?;
                Ok((reservation,lease,proofs,terminal_events))
            }).unwrap();
        if unresolved {
            assert!(matches!(checkpoint, Err(StoreError::CapacityBlocked(_))));
            assert_eq!(after.run_state, "cancelling");
            assert_eq!(after.step_state, "running");
            assert_eq!(after.worker.state, "running");
            assert!(after.active_reservation.is_some());
            assert_eq!(after.actions[1].state, "outcome_unknown");
            assert_eq!(
                (
                    reservation.as_str(),
                    lease.as_str(),
                    proofs,
                    terminal_events
                ),
                ("held", "held", 0, 0)
            );
            continue;
        }
        checkpoint.unwrap();
        assert_eq!(after.run_state, "cancelled");
        assert_eq!(
            after.step_state, "cancelled",
            "a reconciled cancellation must close the actual running activation"
        );
        assert_eq!(after.worker.state, "ended");
        assert!(after.worker.wait_reason.is_none());
        assert!(after.active_reservation.is_none());
        assert_eq!(
            (
                reservation.as_str(),
                lease.as_str(),
                proofs,
                terminal_events
            ),
            ("released", "released", 4, 1)
        );
        assert_eq!(after.actions.len(), 1);
        let projection = f.store.get_run_snapshot(run, project, None).unwrap();
        assert_eq!(
            projection.value.steps[0].state,
            unleash_domain::StepState::Cancelled
        );
        assert!(
            f.store
                .checkpoint_mechanical_replay_worker(
                    worker,
                    second.reservation_id,
                    second.lease.lease_id,
                    second.lease.fence,
                    WaitReason::WaitingOwner,
                    false
                )
                .is_err()
        );
        let count: i64 = f
            .store
            .read_snapshot(|conn, _| {
                Ok(conn.query_row(
            "SELECT COUNT(*) FROM events WHERE aggregate_id=?1 AND event_type='RunTerminated'",
            [run.to_string()],|r|r.get(0))?)
            })
            .unwrap();
        assert_eq!(
            count, 1,
            "a stale repeat must not emit a second termination"
        );
    }
}

fn run_with_items(count: usize) -> (tempfile::TempDir, UnleashStore, AdmissionCommit) {
    let dir = tempfile::tempdir().unwrap();
    let (f, mut create, caller) = workflow_run::prepare(
        StoreConfig::new(dir.path()),
        ActorId::new("user:workflow-fixture").unwrap(),
        AgentLevel::N,
        |w, s, p| {
            s["scopes"]["implementation"] = json!({"scope_id":p,"scope_revision":1});
            w["schema_version"] = json!("unleash.workflow.v1.2");
            w["model_policy"] = json!("forbidden");
            w["bindings"] = json!({});
            w["budget"] = json!({
                "max_duration_seconds":86400,"max_step_activations":20,
                "max_llm_calls":0,"max_output_tokens":0,"max_cost_microusd":0,
                "max_agent_executions":0,"max_concurrent_action_executions":1
            });
            w["body"] = json!({
                "id":"rows","kind":"for_each","items":{"source":"path","path":"/input/rows"},
                "max_items":10,"batch_size":2,
                "body":{"id":"observe","kind":"action",
                  "operation":{"id":"demo.data.observe","version":1},
                  "contract_profile":{"id":"demo.contract.observe","version":1},
                  "scope_key":"implementation","inputs":{},"timeout_seconds":30,
                  "max_attempts":1,"retry_policy":"never"}
            });
            w["completion"] =
                json!({"success_when":{"op":"exists","path":"/results/rows/outputs"}});
        },
    );
    let rows: Vec<_> = (0..count).map(|i| json!({"id":i})).collect();
    create.payload.insert("inputs".into(), json!({"rows":rows}));
    let pool = PoolId::from_u128(0xF019_0501);
    let run = workflow_run::RUN;
    f.store
        .configure_execution_pool(ExecutionPoolParams {
            pool_id: pool,
            ..ExecutionPoolParams::default()
        })
        .unwrap();
    f.store
        .create_prepared_workflow_run(create, caller.clone())
        .unwrap();
    f.store
        .start_prepared_workflow_run(
            f.envelope(23, run.as_uuid(), Revision::new(1), "StartRun"),
            caller,
        )
        .unwrap();
    let worker = f
        .store
        .inspect_mechanical_replay_state(run)
        .unwrap()
        .worker
        .replay_worker_id;
    let commit = admit_replay(&f.store, pool, worker);
    f.store
        .start_mechanical_replay_worker(
            worker,
            commit.reservation_id,
            commit.lease.lease_id,
            commit.lease.fence,
        )
        .unwrap();
    (dir, f.store, commit)
}

// REQ-WF-009 / T-F019-012. A delayed fragment must not replace the complete loop result.
#[test]
fn final_results_survive_duplicate_and_late_partial_publication() {
    for count in [2, 0] {
        let (dir, store, admission) = run_with_items(count);
        let run = workflow_run::RUN;
        let s = store.inspect_mechanical_replay_state(run).unwrap();
        let lease = &admission.lease;
        let worker = s.worker.replay_worker_id;
        let cursor = s.cursor.unwrap();
        let data = cursor.data_revision_ref.as_deref().unwrap();
        assert_eq!(cursor.item_count, i64::try_from(count).unwrap());
        let mut rows = Vec::new();
        for i in 0..count {
            rows.push(json!({"item_index":i,"data_revision_ref":data,"outputs":{"id":i}}));
            let (_, event) = store
                .publish_for_each_item_results_and_advance(
                    run,
                    s.step_id,
                    "rows",
                    data,
                    worker,
                    lease.lease_id,
                    lease.fence,
                    ItemCursorAdvance {
                        item_index: i as u64,
                        batch_size: 2,
                        has_after_batch: false,
                        item_results_ref: None,
                    },
                    0,
                    &rows,
                )
                .unwrap();
            assert!(event.is_some());
        }
        let publish = |items: &[serde_json::Value]| {
            store.publish_for_each_final_item_results(
                run,
                s.step_id,
                "rows",
                data,
                worker,
                lease.lease_id,
                lease.fence,
                items,
            )
        };
        let first = publish(&rows).unwrap();
        let revision = store
            .inspect_mechanical_replay_state(run)
            .unwrap()
            .cursor
            .unwrap()
            .revision;
        assert_eq!(first, publish(&rows).unwrap());
        let changed = count > 0 && {
            let mut other = rows.clone();
            other[0]["outputs"]["id"] = json!(999);
            publish(&other).is_ok()
        };
        let lost = count > 0 && publish(&rows[..count - 1]).is_ok();
        store
            .complete_mechanical_replay_run(
                run,
                worker,
                admission.reservation_id,
                lease.lease_id,
                lease.fence,
            )
            .unwrap();
        store.shutdown().unwrap();
        let reopened = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
        let view = reopened
            .get_run_snapshot(run, s.project_id, None)
            .unwrap()
            .value;
        assert_eq!(view.state, "succeeded");
        let retained = &view.for_each_cursors[0];
        let reference = retained.item_results_ref.as_deref().unwrap();
        let page = reopened
            .read_for_each_item_results_page(run, reference, 0, 10)
            .unwrap();
        assert_eq!(page.items, rows);
        assert_eq!(reference, first);
        assert_eq!(retained.revision, revision);
        assert!(!lost && !changed);
        reopened.shutdown().unwrap();
    }
}

// T-F019-012 / REQ-WF-009. Arriving early is not a replay of a committed item.
#[test]
fn out_of_order_publication_must_not_advertise_uncommitted_items() {
    let (_dir, store, admission) = run_with_items(2);
    let run = workflow_run::RUN;
    let s = store.inspect_mechanical_replay_state(run).unwrap();
    let worker = s.worker.replay_worker_id;
    let lease = &admission.lease;
    let initial = s.cursor.unwrap();
    let data = initial.data_revision_ref.as_deref().unwrap();
    let entries = [
        json!({"item_index":0,"data_revision_ref":data,"outputs":{"id":10}}),
        json!({"item_index":1,"data_revision_ref":data,"outputs":{"id":20}}),
    ];
    let publish = |i: usize, items: &[serde_json::Value]| {
        store.publish_for_each_item_results_and_advance(
            run,
            s.step_id,
            "rows",
            data,
            worker,
            lease.lease_id,
            lease.fence,
            ItemCursorAdvance {
                item_index: i as u64,
                batch_size: 2,
                has_after_batch: false,
                item_results_ref: None,
            },
            0,
            items,
        )
    };
    let early = publish(1, &entries);
    let view = store
        .get_run_snapshot(run, s.project_id, None)
        .unwrap()
        .value;
    let cursor = &view.for_each_cursors[0];
    let shown = cursor.item_results_ref.as_deref().map_or(0, |reference| {
        store
            .read_for_each_item_results_page(run, reference, 0, 10)
            .unwrap()
            .total_items
    });
    assert_eq!(cursor.next_index, 0);
    assert_eq!(shown, 0);
    assert!(matches!(early, Err(StoreError::InvalidArgument { .. })));
    assert_eq!(cursor, &initial);

    let (first, event) = publish(0, &entries[..1]).unwrap();
    assert!(event.is_some());
    let (same, duplicate) = publish(0, &entries[..1]).unwrap();
    assert!(duplicate.is_none());
    assert_eq!(same, first);
    let (both, last) = publish(1, &entries).unwrap();
    assert!(last.is_some());
    let page = store
        .read_for_each_item_results_page(run, &both, 0, 10)
        .unwrap();
    assert_eq!(page.items, entries);
    assert_eq!(
        store
            .inspect_mechanical_replay_state(run)
            .unwrap()
            .cursor
            .unwrap()
            .next_index,
        2
    );
    store.shutdown().unwrap();
}

// FIAB-832 (REQ-WF-009): Next index must still include intact prior rows of the batch from the pinned revision.
#[test]
fn fiab_832_next_index_does_not_authorize_incomplete_batch_result() {
    let mut accepted = Vec::new();
    for variant in [
        "full",
        "last_only",
        "shifted",
        "reversed",
        "other_revision",
        "empty",
        "altered_prefix",
    ] {
        let (dir, store, admission) = run_with_items(2);
        let run = workflow_run::RUN;
        let s = store.inspect_mechanical_replay_state(run).unwrap();
        let lease = &admission.lease;
        let c = s.cursor.unwrap();
        let source = c.data_revision_ref.as_deref().unwrap();
        let first = json!({"item_index": 0, "data_revision_ref": source, "outputs": {"id": 100}});
        let second = json!({"item_index": 1, "data_revision_ref": source, "outputs": {"id": 101}});
        let publish = |i, start, rows: &[serde_json::Value], data: &str| {
            store.publish_for_each_item_results_and_advance(
                run,
                s.step_id,
                "rows",
                data,
                s.worker.replay_worker_id,
                lease.lease_id,
                lease.fence,
                ItemCursorAdvance {
                    item_index: i,
                    batch_size: 2,
                    has_after_batch: false,
                    item_results_ref: None,
                },
                start,
                rows,
            )
        };
        let (first_ref, first_event) = publish(0, 0, std::slice::from_ref(&first), source).unwrap();
        assert!(first_event.is_some());
        let next = match variant {
            "last_only" => publish(1, 0, std::slice::from_ref(&second), source),
            "shifted" => publish(1, 1, std::slice::from_ref(&second), source),
            "reversed" => publish(1, 0, &[second.clone(), first.clone()], source),
            "other_revision" => {
                publish(1, 0, &[first.clone(), second.clone()], "different-revision")
            }
            "empty" => publish(1, 0, &[], source),
            "altered_prefix" => {
                let mut other = first.clone();
                other["outputs"]["id"] = json!(999);
                publish(1, 0, &[other, second.clone()], source)
            }
            _ => publish(1, 0, &[first.clone(), second.clone()], source),
        };
        store.shutdown().unwrap();
        let reopened = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
        let snapshot = reopened
            .get_run_snapshot(run, s.project_id, None)
            .unwrap()
            .value;
        let cursor = &snapshot.for_each_cursors[0];
        let reference = cursor.item_results_ref.as_deref().unwrap();
        let page = reopened
            .read_for_each_item_results_page(run, reference, 0, 10)
            .unwrap();
        if variant == "full" {
            assert!(next.unwrap().1.is_some());
            assert_eq!(cursor.next_index, 2);
            assert_eq!(page.items, [first, second]);
        } else if next.is_ok()
            || cursor.next_index != 1
            || reference != first_ref
            || page.items != [first]
            || page.data_revision_ref != source
        {
            accepted.push(variant);
        }
        reopened.shutdown().unwrap();
    }
    assert!(
        accepted.is_empty(),
        "FIAB-832: incorrectly committed {accepted:?}"
    );
}

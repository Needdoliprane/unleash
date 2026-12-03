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
    ActorId, AgentLevel, PoolId, ReplayWorkerId, Revision, Sha256Digest, WaitReason,
};
use unleash_store::{
    AdmissionCommit, AdmissionDecision, AdmissionOutcome, AdmissionUnit,
    BeginMechanicalActionOutcome, BeginMechanicalActionRequest, ExecutionPoolParams,
    FinishMechanicalAfterBatchRequest, FinishMechanicalItemActionRequest, ItemCursorAdvance,
    StoreConfig, StoreError, UnleashStore, WriteCriticality,
    budgets::BudgetReservationRequest,
    workflow_simulations::{PauseRunRequest, ResumeRunRequest},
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

    let BeginMechanicalActionOutcome::Dispatched { action_id: a0, .. } = f
        .store
        .begin_mechanical_replay_action(BeginMechanicalActionRequest {
            run_id,
            step_id,
            replay_worker_id: worker_id,
            lease_id: commit_1.lease.lease_id,
            fence: fence_1,
            action_type: "fixture.observe-row".to_owned(),
            scope_key: "implementation".to_owned(),
            provider_idempotency_key: "wf:observe-row:row-0".to_owned(),
            payload_hash: Sha256Digest::from_bytes(b"row0"),
        })
        .unwrap()
    else {
        panic!("expected Dispatched for row 0");
    };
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

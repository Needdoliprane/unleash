// SPDX-License-Identifier: Apache-2.0
//! Témoins déterministes Store pour `JOURNEY-001` (`REQ-WF-001`, `REQ-CORE-006`) :
//! neutralisation vérifiée avant démarrage (même époque) d'un worker de replay `admitted`
//! face à `CancelRun` (`cancelling`) ou `PauseRun` (`blocked`).

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::too_many_lines,
    clippy::similar_names,
    reason = "Tests d'intégration déterministes Store JOURNEY-001"
)]

#[allow(dead_code, reason = "Fixture de run partagée")]
#[path = "support/workflow_run.rs"]
mod workflow_run;

use std::collections::BTreeMap;
use std::sync::{Arc, Barrier};

use serde_json::{Value, json};
use unleash_domain::{
    ActionId, ActorId, AgentId, AgentLevel, CommandId, DaemonInstanceId, Fence, InvocationId,
    LeaseId, PoolId, ReplayWorkerId, RequestId, ReservationId, Revision, RunId, RunState, Sequence,
    SessionId, Sha256Digest, WaitReason,
};
use unleash_store::{
    AdmissionCommit, AdmissionDecision, AdmissionOutcome, AdmissionUnit,
    BeginMechanicalActionOutcome, BeginMechanicalActionRequest, CallerAuthority,
    ExecutionPoolParams, FinishMechanicalItemActionRequest,
    NeutralizeAdmittedReplayBeforeStartRequest, PauseAdmittedReplayBeforeStartRequest,
    ReadEventsOutcome, StoreConfig, StoreError, UnleashStore, WriteCriticality,
    budgets::BudgetReservationRequest,
    ensure_global_execution_pool_tx,
    workflow_simulations::{CancelRunRequest, PauseRunRequest, ResumeRunRequest},
};
use unleash_testkit::local_test_dir;

struct MechanicalBench {
    _dir: tempfile::TempDir,
    f: workflow_run::workflow_task::Fixture,
    caller: CallerAuthority,
    pool: PoolId,
    scope_hash: Sha256Digest,
    next_seq: u128,
}

impl MechanicalBench {
    fn new(prefix: &str, pool_limit: i64) -> Self {
        let dir = local_test_dir(prefix).unwrap();
        let (f, create, caller) = workflow_run::prepare(
            StoreConfig::new(dir.path()),
            ActorId::new("user:journey001-fixture").unwrap(),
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
        // Aligner `daemon_epoch` initial avec une vraie entrée de récupération afin qu'une seconde
        // coupure simulée incrémente `daemon_epoch`.
        let (_, prev, ev) = f
            .store
            .enter_daemon_recovery("boot-epoch-1", DaemonInstanceId::from_u128(0x0010_0001))
            .unwrap();
        f.store
            .finish_daemon_recovery(prev, ev.event_id, Vec::new())
            .unwrap();

        let ids = Arc::clone(&f.store.config().id_generator);
        f.store
            .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
                ensure_global_execution_pool_tx(tx, ids.as_ref())
            })
            .unwrap();
        let pool = f.store.global_execution_pool_id().unwrap();
        f.store
            .configure_execution_pool(ExecutionPoolParams {
                pool_id: pool,
                requested_limit: pool_limit,
                ..ExecutionPoolParams::default()
            })
            .unwrap();

        let scope_hash: Sha256Digest = create
            .payload
            .get("scope_manifest_hash")
            .and_then(Value::as_str)
            .unwrap()
            .parse()
            .unwrap();

        Self {
            _dir: dir,
            f,
            caller,
            pool,
            scope_hash,
            next_seq: 100,
        }
    }

    fn alloc_seq(&mut self) -> u128 {
        self.next_seq += 1;
        self.next_seq
    }

    fn create_and_start_run(&mut self, run_id: RunId) -> Revision {
        let create_seq = self.alloc_seq();
        let mut create_env =
            self.f
                .envelope(create_seq, run_id.as_uuid(), Revision::INITIAL, "CreateRun");
        create_env.payload = serde_json::from_value(json!({
            "mission_id": self.f.mission,
            "mission_revision": 1,
            "workflow_version_id": workflow_run::PUBLISHED,
            "scope_manifest_hash": self.scope_hash,
            "predecessor_run_id": null,
            "selection_reason": "journey-001 test run",
            "inputs": { "rows": [] },
        }))
        .unwrap();
        self.f
            .store
            .create_prepared_workflow_run(create_env, self.caller.clone())
            .unwrap();

        let start_seq = self.alloc_seq();
        let start_env = self
            .f
            .envelope(start_seq, run_id.as_uuid(), Revision::new(1), "StartRun");
        let rcpt = self
            .f
            .store
            .start_prepared_workflow_run(start_env, self.caller.clone())
            .unwrap();
        rcpt.receipt().new_revision
    }

    fn cancel_run(&mut self, run_id: RunId, expected_revision: Revision) -> (RunState, Revision) {
        let seq = self.alloc_seq();
        let commit = self
            .f
            .store
            .cancel_run(CancelRunRequest {
                command_id: CommandId::from_u128(seq),
                request_id: RequestId::from_u128(seq),
                actor_id: self.caller.actor_id.clone(),
                authority_generation: self.f.store.active_authority_generation().unwrap(),
                run_id,
                expected_revision,
                reconcile_immediately: true,
                reason: "journey-001 cancel".to_owned(),
            })
            .unwrap();
        (commit.state, commit.revision)
    }

    fn pause_run(&mut self, run_id: RunId, expected_revision: Revision) -> (RunState, Revision) {
        let seq = self.alloc_seq();
        let commit = self
            .f
            .store
            .pause_run(PauseRunRequest {
                command_id: CommandId::from_u128(seq),
                request_id: RequestId::from_u128(seq),
                actor_id: self.caller.actor_id.clone(),
                authority_generation: self.f.store.active_authority_generation().unwrap(),
                run_id,
                expected_revision,
                activities_reconciled: true,
                reason: "journey-001 pause".to_owned(),
            })
            .unwrap();
        (commit.state, commit.revision)
    }

    fn resume_run(&mut self, run_id: RunId, expected_revision: Revision) -> (RunState, Revision) {
        let seq = self.alloc_seq();
        let commit = self
            .f
            .store
            .resume_run(ResumeRunRequest {
                command_id: CommandId::from_u128(seq),
                request_id: RequestId::from_u128(seq),
                actor_id: self.caller.actor_id.clone(),
                authority_generation: self.f.store.active_authority_generation().unwrap(),
                run_id,
                expected_revision,
                reason: "journey-001 resume".to_owned(),
            })
            .unwrap();
        (commit.state, commit.revision)
    }

    fn admit_worker(&self, worker_id: ReplayWorkerId) -> AdmissionCommit {
        assert!(
            self.f
                .store
                .observe_replay_worker_eligibility(worker_id)
                .unwrap()
                .is_some(),
            "eligibility observation required"
        );
        try_admit_worker(&self.f.store, self.pool, worker_id)
            .expect("expected Admitted for replay worker")
    }
}

fn try_admit_worker(
    store: &UnleashStore,
    pool: PoolId,
    worker_id: ReplayWorkerId,
) -> Option<AdmissionCommit> {
    let snap = store.execution_admission_snapshot(pool).unwrap();
    let active_occ = i64::try_from(snap.active.len()).unwrap();
    if active_occ >= snap.pool.effective_limit {
        return None;
    }
    let unit = AdmissionUnit::Replay(worker_id);
    let cand = snap.queued.iter().find(|c| c.unit == unit)?;
    cand.eligibility_evidence?;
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
    match outcome {
        AdmissionOutcome::Admitted(commit) => Some(*commit),
        AdmissionOutcome::Unchanged => None,
    }
}

fn run_terminated_events(store: &UnleashStore, run_id: RunId) -> Vec<(u64, Value)> {
    store
        .read_snapshot(|conn, _| {
            let mut stmt = conn.prepare(
                "SELECT sequence, payload_json
                 FROM events
                 WHERE aggregate_type = 'workflow_run'
                   AND aggregate_id = ?1
                   AND event_type = 'RunTerminated'
                 ORDER BY sequence ASC",
            )?;
            let rows = stmt
                .query_map([run_id.to_string()], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows
                .into_iter()
                .map(|(s, j)| (u64::try_from(s).unwrap(), serde_json::from_str(&j).unwrap()))
                .collect())
        })
        .unwrap()
}

fn reservation_state(store: &UnleashStore, res_id: ReservationId) -> String {
    store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT state FROM capacity_reservations WHERE reservation_id = ?1",
                [res_id.to_string()],
                |r| r.get(0),
            )?)
        })
        .unwrap()
}

fn lease_state(store: &UnleashStore, lease_id: LeaseId) -> String {
    store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT state FROM resource_leases WHERE lease_id = ?1",
                [lease_id.to_string()],
                |r| r.get(0),
            )?)
        })
        .unwrap()
}

// Test 1 : Barrière déterministe admission -> CancelRun -> tentative de start.
#[test]
fn t_journey_001_01_deterministic_barrier_admission_cancel_start_attempt() {
    let mut bench = MechanicalBench::new("j001-t1-barrier", 1);
    let run_id = RunId::from_u128(0x7001_0001);
    let start_rev = bench.create_and_start_run(run_id);

    let before_admit = bench
        .f
        .store
        .inspect_mechanical_replay_state(run_id)
        .unwrap();
    let worker_id = before_admit.worker.replay_worker_id;
    let commit = bench.admit_worker(worker_id);
    let after_admit = bench
        .f
        .store
        .inspect_mechanical_replay_state(run_id)
        .unwrap();
    assert_eq!(after_admit.worker.state, "admitted");
    assert_eq!(
        reservation_state(&bench.f.store, commit.reservation_id),
        "held"
    );
    assert_eq!(lease_state(&bench.f.store, commit.lease.lease_id), "held");

    // CancelRun entre admission et start -> reste en `cancelling` tant que worker `admitted`.
    let (cancel_state, cancel_rev) = bench.cancel_run(run_id, start_rev);
    assert_eq!(cancel_state, RunState::Cancelling);

    // Tentative de démarrage du worker admis -> strictement refusée.
    let start_attempt = bench.f.store.start_mechanical_replay_worker(
        worker_id,
        commit.reservation_id,
        commit.lease.lease_id,
        commit.lease.fence,
    );
    assert!(
        start_attempt.is_err(),
        "start after CancelRun must be refused"
    );

    let after_refused_start = bench
        .f
        .store
        .inspect_mechanical_replay_state(run_id)
        .unwrap();
    assert_eq!(after_refused_start.run_state, "cancelling");
    assert_eq!(after_refused_start.worker.state, "admitted");
    assert!(
        after_refused_start.actions.is_empty(),
        "zero action dispatched"
    );

    // Neutralisation vérifiée (même époque, non-démarrage).
    let cursor = bench
        .f
        .store
        .neutralize_admitted_replay_before_start(NeutralizeAdmittedReplayBeforeStartRequest {
            run_id,
            replay_worker_id: worker_id,
            reservation_id: commit.reservation_id,
            lease_id: commit.lease.lease_id,
            expected_fence: commit.lease.fence,
            expected_run_revision: cancel_rev,
            expected_worker_revision: after_admit.worker.revision,
        })
        .expect("verified non-start neutralization must succeed");

    let final_state = bench
        .f
        .store
        .inspect_mechanical_replay_state(run_id)
        .unwrap();
    assert_eq!(final_state.run_state, "cancelled");
    assert_eq!(final_state.run_revision, cancel_rev.next());
    assert_eq!(final_state.worker.state, "ended");
    assert_eq!(final_state.worker.wait_reason, None);
    assert_eq!(final_state.worker.fence, Fence::new(0));
    assert_eq!(
        final_state.worker.revision,
        after_admit.worker.revision.next()
    );
    assert!(final_state.active_reservation.is_none());
    assert!(final_state.actions.is_empty());
    assert_eq!(
        reservation_state(&bench.f.store, commit.reservation_id),
        "released"
    );
    assert_eq!(
        lease_state(&bench.f.store, commit.lease.lease_id),
        "revoked"
    );

    let (ended_at, adm_cls, non_term_steps, armed_timers): (Option<i64>, Option<String>, i64, i64) =
        bench
            .f
            .store
            .read_snapshot(|conn, _| {
                let ended_at: Option<i64> = conn.query_row(
                    "SELECT ended_at_ms FROM workflow_runs WHERE run_id = ?1",
                    [run_id.to_string()],
                    |r| r.get(0),
                )?;
                let adm_cls: Option<String> = conn.query_row(
                    "SELECT admission_class FROM replay_workers WHERE replay_worker_id = ?1",
                    [worker_id.to_string()],
                    |r| r.get(0),
                )?;
                let non_term_steps: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM step_instances WHERE run_id = ?1 AND state NOT IN ('succeeded', 'failed', 'cancelled')",
                    [run_id.to_string()],
                    |r| r.get(0),
                )?;
                let armed_timers: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM workflow_timers WHERE run_id = ?1 AND state = 'armed'",
                    [run_id.to_string()],
                    |r| r.get(0),
                )?;
                Ok((ended_at, adm_cls, non_term_steps, armed_timers))
            })
            .unwrap();
    assert!(ended_at.is_some(), "ended_at_ms must be set");
    assert!(adm_cls.is_none(), "admission_class must be cleared");
    assert_eq!(non_term_steps, 0, "all step_instances cancelled");
    assert_eq!(armed_timers, 0, "all armed timers cancelled");

    let terminated = run_terminated_events(&bench.f.store, run_id);
    assert_eq!(terminated.len(), 1, "strictly one RunTerminated event");
    assert_eq!(terminated[0].0, cursor.sequence.as_u64());
    assert_eq!(terminated[0].1.get("state"), Some(&json!("cancelled")));
    assert_eq!(
        terminated[0].1.get("neutralized_before_start"),
        Some(&json!(true))
    );
    assert_eq!(terminated[0].1.get("worker_id"), Some(&json!(worker_id)));
    assert!(
        terminated[0].1.get("recovered_across_epoch").is_none(),
        "same-epoch non-start must NOT claim recovered_across_epoch"
    );

    let snap = bench
        .f
        .store
        .execution_admission_snapshot(bench.pool)
        .unwrap();
    assert!(snap.active.is_empty(), "pool slot must be released");
}

// Test 2 : Ordre inverse start -> CancelRun : capacité maintenue tant que worker running /
// checkpoint non pris ou effet non réconcilié.
#[test]
fn t_journey_001_02_reverse_order_start_then_cancel_keeps_capacity_until_checkpoint() {
    let mut bench = MechanicalBench::new("j001-t2-reverse", 1);
    let run_id = RunId::from_u128(0x7001_0002);
    let start_rev = bench.create_and_start_run(run_id);

    let state0 = bench
        .f
        .store
        .inspect_mechanical_replay_state(run_id)
        .unwrap();
    let worker_id = state0.worker.replay_worker_id;
    let commit = bench.admit_worker(worker_id);
    let admitted_worker_rev = bench
        .f
        .store
        .inspect_mechanical_replay_state(run_id)
        .unwrap()
        .worker
        .revision;

    // Ordre inverse : start réussit avant CancelRun.
    bench
        .f
        .store
        .start_mechanical_replay_worker(
            worker_id,
            commit.reservation_id,
            commit.lease.lease_id,
            commit.lease.fence,
        )
        .unwrap();
    let running_worker_rev = bench
        .f
        .store
        .inspect_mechanical_replay_state(run_id)
        .unwrap()
        .worker
        .revision;

    // Un effet est ouvert pendant que le worker et le run sont `running`, avant CancelRun.
    let BeginMechanicalActionOutcome::Dispatched { action_id, .. } = bench
        .f
        .store
        .begin_mechanical_replay_action(BeginMechanicalActionRequest {
            definition_node_id: None,
            run_id,
            step_id: state0.step_id,
            replay_worker_id: worker_id,
            lease_id: commit.lease.lease_id,
            fence: commit.lease.fence,
            action_type: "fixture.observe-row".to_owned(),
            scope_key: "implementation".to_owned(),
            provider_idempotency_key: "wf:reverse:row-0".to_owned(),
            payload_hash: Sha256Digest::from_bytes(b"row0"),
        })
        .unwrap()
    else {
        panic!("expected Dispatched");
    };

    let (cancel_state, cancel_rev) = bench.cancel_run(run_id, start_rev);
    assert_eq!(cancel_state, RunState::Cancelling);

    // La primitive de non-démarrage refuse strictement (avec ancienne ou nouvelle révision worker).
    for rev in [admitted_worker_rev, running_worker_rev] {
        let err = bench
            .f
            .store
            .neutralize_admitted_replay_before_start(NeutralizeAdmittedReplayBeforeStartRequest {
                run_id,
                replay_worker_id: worker_id,
                reservation_id: commit.reservation_id,
                lease_id: commit.lease.lease_id,
                expected_fence: commit.lease.fence,
                expected_run_revision: cancel_rev,
                expected_worker_revision: rev,
            })
            .expect_err("running worker must be rejected by non-start primitive");
        assert!(!matches!(err, StoreError::NotFound(_)) || rev == admitted_worker_rev);
    }
    assert_eq!(
        reservation_state(&bench.f.store, commit.reservation_id),
        "held"
    );
    assert_eq!(lease_state(&bench.f.store, commit.lease.lease_id), "held");
    assert!(run_terminated_events(&bench.f.store, run_id).is_empty());

    // Checkpoint refusé tant que l'effet reste en vol (`dispatching`).
    assert!(matches!(
        bench.f.store.checkpoint_mechanical_replay_worker(
            worker_id,
            commit.reservation_id,
            commit.lease.lease_id,
            commit.lease.fence,
            WaitReason::WaitingOwner,
            false,
        ),
        Err(StoreError::CapacityBlocked(_))
    ));
    assert_eq!(
        reservation_state(&bench.f.store, commit.reservation_id),
        "held"
    );

    // Une fois l'effet réconcilié (`observed_success`), le checkpoint coopératif libère la place
    // et termine le run en `cancelled`.
    bench
        .f
        .store
        .finish_mechanical_item_action(FinishMechanicalItemActionRequest {
            action_id,
            replay_worker_id: worker_id,
            lease_id: commit.lease.lease_id,
            fence: commit.lease.fence,
            outcome_state: "observed_success".to_owned(),
            advance_item: None,
        })
        .unwrap();
    bench
        .f
        .store
        .checkpoint_mechanical_replay_worker(
            worker_id,
            commit.reservation_id,
            commit.lease.lease_id,
            commit.lease.fence,
            WaitReason::WaitingOwner,
            false,
        )
        .unwrap();

    let end = bench
        .f
        .store
        .inspect_mechanical_replay_state(run_id)
        .unwrap();
    assert_eq!(end.run_state, "cancelled");
    assert_eq!(
        reservation_state(&bench.f.store, commit.reservation_id),
        "released"
    );
}

// Test 3 : Refus strict de finalisation en présence d'un effet pending/dispatching/in_flight/
// outcome_unknown OU d'une autre activité active (invocation ou second replay_worker) sur le run.
#[test]
fn t_journey_001_03_refuses_finalization_with_pending_or_unknown_effect_or_other_active_activity() {
    let mut bench = MechanicalBench::new("j001-t3-blockers", 2);
    let run_id = RunId::from_u128(0x7001_0003);
    let start_rev = bench.create_and_start_run(run_id);

    let init = bench
        .f
        .store
        .inspect_mechanical_replay_state(run_id)
        .unwrap();
    let worker_id = init.worker.replay_worker_id;
    let step_id = init.step_id;
    let commit = bench.admit_worker(worker_id);
    let admitted_rev = bench
        .f
        .store
        .inspect_mechanical_replay_state(run_id)
        .unwrap()
        .worker
        .revision;

    let (cancel_state, cancel_rev) = bench.cancel_run(run_id, start_rev);
    assert_eq!(cancel_state, RunState::Cancelling);

    let auth_gen = bench.f.store.active_authority_generation().unwrap();
    let epoch = bench.f.store.daemon_state().unwrap().daemon_epoch;

    // 1) Chaque état non terminal/non résolu d'action sur le run doit bloquer.
    for (idx, act_state) in [
        "prepared",
        "authorizing",
        "approval_required",
        "authorized",
        "dispatching",
        "in_flight",
        "cancel_requested",
        "outcome_unknown",
    ]
    .iter()
    .enumerate()
    {
        let act_id = ActionId::from_u128(0xA000 + idx as u128);
        let state_s = (*act_state).to_owned();
        let auth_s = auth_gen.to_string();
        let epoch_i64 = i64::try_from(epoch.as_u64()).unwrap();
        bench
            .f
            .store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                tx.execute(
                    "INSERT INTO actions (
                        action_id, origin_kind, control_principal_id, run_id, step_id,
                        invocation_id, attempt_id, replay_worker_id, action_type, payload_hash,
                        authorization_ref, policy_revision, resource_lease_id, authority_generation,
                        daemon_epoch, fence, state, reconcile_strategy, provider_idempotency_key,
                        revision, created_at_ms, updated_at_ms
                     ) VALUES (
                        ?1, 'replay', NULL, ?2, ?3,
                        NULL, NULL, ?4, 'fixture.op', 'sha256:00',
                        NULL, 1, NULL, ?5,
                        ?6, 0, ?7, 'provider_idempotency', ?8,
                        1, ?9, ?9
                     )",
                    rusqlite::params![
                        act_id.to_string(),
                        run_id.to_string(),
                        step_id.to_string(),
                        worker_id.to_string(),
                        auth_s,
                        epoch_i64,
                        state_s,
                        format!("k:{idx}"),
                        now.as_i64(),
                    ],
                )?;
                Ok(())
            })
            .unwrap();

        let res = bench.f.store.neutralize_admitted_replay_before_start(
            NeutralizeAdmittedReplayBeforeStartRequest {
                run_id,
                replay_worker_id: worker_id,
                reservation_id: commit.reservation_id,
                lease_id: commit.lease.lease_id,
                expected_fence: commit.lease.fence,
                expected_run_revision: cancel_rev,
                expected_worker_revision: admitted_rev,
            },
        );
        assert!(
            res.is_err(),
            "action in state '{act_state}' MUST strictly block non-start finalization"
        );
        assert_eq!(
            reservation_state(&bench.f.store, commit.reservation_id),
            "held"
        );
        assert_eq!(lease_state(&bench.f.store, commit.lease.lease_id), "held");
        assert!(run_terminated_events(&bench.f.store, run_id).is_empty());

        // Passer l'action en état terminal `cancelled` pour tester le cas suivant.
        bench
            .f
            .store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
                tx.execute(
                    "UPDATE actions SET state = 'cancelled' WHERE action_id = ?1",
                    [act_id.to_string()],
                )?;
                Ok(())
            })
            .unwrap();
    }

    // 2) Une autre activité active (second replay_worker sur le même run) bloque.
    let extra_worker = ReplayWorkerId::from_u128(0xE001_0001);
    let auth_s = auth_gen.to_string();
    let epoch_i64 = i64::try_from(epoch.as_u64()).unwrap();
    bench
        .f
        .store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            tx.execute(
                "INSERT INTO replay_workers(
                    replay_worker_id, run_id, step_id, attempt_ordinal, authority_generation,
                    daemon_epoch, fence, state, admission_class, revision, queued_at_ms
                 ) VALUES (?1, ?2, ?3, 2, ?4, ?5, 9, 'running', 'work', 1, ?6)",
                rusqlite::params![
                    extra_worker.to_string(),
                    run_id.to_string(),
                    step_id.to_string(),
                    auth_s,
                    epoch_i64,
                    now.as_i64(),
                ],
            )?;
            Ok(())
        })
        .unwrap();
    assert!(
        bench
            .f
            .store
            .neutralize_admitted_replay_before_start(NeutralizeAdmittedReplayBeforeStartRequest {
                run_id,
                replay_worker_id: worker_id,
                reservation_id: commit.reservation_id,
                lease_id: commit.lease.lease_id,
                expected_fence: commit.lease.fence,
                expected_run_revision: cancel_rev,
                expected_worker_revision: admitted_rev,
            })
            .is_err(),
        "second active replay_worker on same run must block finalization"
    );
    bench
        .f
        .store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            tx.execute(
                "UPDATE replay_workers SET state = 'ended', admission_class = NULL WHERE replay_worker_id = ?1",
                [extra_worker.to_string()],
            )?;
            Ok(())
        })
        .unwrap();

    // 3) Une invocation active sur le même run bloque.
    let agent_id = AgentId::from_u128(0xA9E1_0001);
    let session_id = SessionId::from_u128(0x5E55_0001);
    let inv_id = InvocationId::from_u128(0x14F0_0001);
    bench
        .f
        .store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let (obj_hash, trig_ev): (String, String) = tx.query_row(
                "SELECT (SELECT object_hash FROM object_records WHERE state = 'live' LIMIT 1),
                        (SELECT event_id FROM events LIMIT 1)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let manifest_id = "manifest-j001-t3".to_owned();
            let bundle_hash = "sha256:bundle-j001-t3".to_owned();
            tx.execute(
                "INSERT INTO agents(agent_id, level, state, revision) VALUES (?1, 'N', 'active', 1)",
                [agent_id.to_string()],
            )?;
            tx.execute(
                "INSERT INTO sessions(session_id, agent_id, revision, state, created_at_ms)
                 VALUES (?1, ?2, 1, 'open', ?3)",
                rusqlite::params![session_id.to_string(), agent_id.to_string(), now.as_i64()],
            )?;
            tx.execute(
                "INSERT INTO context_manifests(
                    manifest_id, session_id, base_session_revision, content_hash, schema_version, created_at_ms
                 ) VALUES (?1, ?2, 1, ?3, 1, ?4)",
                rusqlite::params![manifest_id, session_id.to_string(), obj_hash, now.as_i64()],
            )?;
            tx.execute(
                "INSERT INTO effective_bundles(
                    bundle_hash, schema_version, role_version_id, workflow_version_id,
                    requested_model_profile_version_id, allowed_model_policy_hash,
                    initial_context_manifest_id, scope_id, scope_revision, content_object_hash
                 ) VALUES (?1, 1, 'role-v1', ?2, 'prof-v1', 'sha256:pol', ?3, 'implementation', 1, ?4)",
                rusqlite::params![bundle_hash, workflow_run::PUBLISHED, manifest_id, obj_hash],
            )?;
            tx.execute(
                "INSERT INTO invocations(
                    invocation_id, agent_id, session_id, trigger_event_id, run_id, step_id,
                    effective_bundle_hash, context_manifest_id, state, admission_class,
                    revision, created_at_ms, queued_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'running', 'work', 1, ?9, ?9)",
                rusqlite::params![
                    inv_id.to_string(),
                    agent_id.to_string(),
                    session_id.to_string(),
                    trig_ev,
                    run_id.to_string(),
                    step_id.to_string(),
                    bundle_hash,
                    manifest_id,
                    now.as_i64(),
                ],
            )?;
            Ok(())
        })
        .unwrap();
    assert!(
        bench
            .f
            .store
            .neutralize_admitted_replay_before_start(NeutralizeAdmittedReplayBeforeStartRequest {
                run_id,
                replay_worker_id: worker_id,
                reservation_id: commit.reservation_id,
                lease_id: commit.lease.lease_id,
                expected_fence: commit.lease.fence,
                expected_run_revision: cancel_rev,
                expected_worker_revision: admitted_rev,
            })
            .is_err(),
        "active invocation on same run must block finalization"
    );
    assert_eq!(
        reservation_state(&bench.f.store, commit.reservation_id),
        "held"
    );
    assert!(run_terminated_events(&bench.f.store, run_id).is_empty());
}

// Test 4 : Refus strict sur mauvais propriétaire, mauvais bail, mauvais fence, mauvaise révision
// ou époque différente ; deux tentatives concurrentes de neutralisation n'effectuent qu'une
// seule libération et ne touchent rien d'autre.
#[test]
fn t_journey_001_04_refuses_mismatches_and_concurrent_neutralization_releases_once() {
    let mut bench = MechanicalBench::new("j001-t4-guards", 2);
    let run_1 = RunId::from_u128(0x7001_0004);
    let run_2 = RunId::from_u128(0x7001_0005);
    let rev_1 = bench.create_and_start_run(run_1);
    let _rev_2 = bench.create_and_start_run(run_2);

    let s1 = bench
        .f
        .store
        .inspect_mechanical_replay_state(run_1)
        .unwrap();
    let s2 = bench
        .f
        .store
        .inspect_mechanical_replay_state(run_2)
        .unwrap();
    let w1 = s1.worker.replay_worker_id;
    let w2 = s2.worker.replay_worker_id;

    let c1 = bench.admit_worker(w1);
    let c2 = bench.admit_worker(w2);
    let w1_rev = bench
        .f
        .store
        .inspect_mechanical_replay_state(run_1)
        .unwrap()
        .worker
        .revision;
    let (_st1, cancel_rev_1) = bench.cancel_run(run_1, rev_1);

    let valid_req = NeutralizeAdmittedReplayBeforeStartRequest {
        run_id: run_1,
        replay_worker_id: w1,
        reservation_id: c1.reservation_id,
        lease_id: c1.lease.lease_id,
        expected_fence: c1.lease.fence,
        expected_run_revision: cancel_rev_1,
        expected_worker_revision: w1_rev,
    };

    // 1) Mauvais propriétaire, mauvaise réservation, mauvais bail, mauvais fence, mauvaise révision.
    let bad_cases = [
        NeutralizeAdmittedReplayBeforeStartRequest {
            replay_worker_id: w2,
            ..valid_req
        },
        NeutralizeAdmittedReplayBeforeStartRequest {
            reservation_id: c2.reservation_id,
            ..valid_req
        },
        NeutralizeAdmittedReplayBeforeStartRequest {
            lease_id: c2.lease.lease_id,
            ..valid_req
        },
        NeutralizeAdmittedReplayBeforeStartRequest {
            expected_fence: Fence::new(0),
            ..valid_req
        },
        NeutralizeAdmittedReplayBeforeStartRequest {
            expected_fence: Fence::new(c1.lease.fence.as_u64() + 1),
            ..valid_req
        },
        NeutralizeAdmittedReplayBeforeStartRequest {
            expected_run_revision: cancel_rev_1.next(),
            ..valid_req
        },
        NeutralizeAdmittedReplayBeforeStartRequest {
            expected_worker_revision: w1_rev.next(),
            ..valid_req
        },
    ];
    for bad in bad_cases {
        assert!(
            bench
                .f
                .store
                .neutralize_admitted_replay_before_start(bad)
                .is_err()
        );
        assert_eq!(reservation_state(&bench.f.store, c1.reservation_id), "held");
        assert_eq!(reservation_state(&bench.f.store, c2.reservation_id), "held");
        assert_eq!(lease_state(&bench.f.store, c1.lease.lease_id), "held");
        assert_eq!(lease_state(&bench.f.store, c2.lease.lease_id), "held");
        assert!(run_terminated_events(&bench.f.store, run_1).is_empty());
    }

    // 2) Époque différente -> refusé (doit passer par la récupération inter-époque, pas même époque).
    bench
        .f
        .store
        .execute_in_writer_tx(WriteCriticality::Critical, |tx, _| {
            tx.execute(
                "UPDATE daemon_state SET daemon_epoch = daemon_epoch + 1 WHERE singleton = 1",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    assert!(
        bench
            .f
            .store
            .neutralize_admitted_replay_before_start(valid_req)
            .is_err(),
        "different daemon_epoch must be rejected by same-epoch non-start primitive"
    );
    // Rétablir l'époque exacte avant la course concurrente.
    bench
        .f
        .store
        .execute_in_writer_tx(WriteCriticality::Critical, |tx, _| {
            tx.execute(
                "UPDATE daemon_state SET daemon_epoch = daemon_epoch - 1 WHERE singleton = 1",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    // 3) Deux tentatives concurrentes sur run_1 : une seule libération et run_2 intact.
    let store_arc = Arc::new(bench.f.store);
    let barrier = Arc::new(Barrier::new(2));
    let mut handles = Vec::new();
    for _ in 0..2 {
        let s = Arc::clone(&store_arc);
        let b = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            b.wait();
            s.neutralize_admitted_replay_before_start(valid_req)
        }));
    }
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    let ok_cursors: Vec<_> = results.iter().filter_map(|r| r.as_ref().ok()).collect();
    assert!(
        !ok_cursors.is_empty(),
        "at least one concurrent call succeeds"
    );
    if ok_cursors.len() == 2 {
        assert_eq!(
            ok_cursors[0], ok_cursors[1],
            "idempotent concurrent calls must return the exact same event cursor"
        );
    }

    assert_eq!(reservation_state(&store_arc, c1.reservation_id), "released");
    assert_eq!(lease_state(&store_arc, c1.lease.lease_id), "revoked");
    assert_eq!(
        run_terminated_events(&store_arc, run_1).len(),
        1,
        "strictly one RunTerminated event despite concurrent attempts"
    );
    // Run 2 et sa place restent intacts !
    assert_eq!(reservation_state(&store_arc, c2.reservation_id), "held");
    assert_eq!(lease_state(&store_arc, c2.lease.lease_id), "held");
    let snap = store_arc.execution_admission_snapshot(bench.pool).unwrap();
    assert_eq!(snap.active.len(), 1);
    assert_eq!(snap.active[0].reservation_id, c2.reservation_id);
}

// Test 5 : Idempotence, restitution effective de la place au travail suivant en file (pool 1 et 5),
// notifications/curseur, récupération d'époque et PauseRun/ResumeRun conservés.
#[test]
fn t_journey_001_05_idempotence_slot_reclaim_notifications_epoch_recovery_and_pause_resume() {
    // --- A) Pool plein à 1 place : idempotence, outbox/curseur, restitution au travail suivant ---
    let mut bench1 = MechanicalBench::new("j001-t5-pool1", 1);
    let run_a = RunId::from_u128(0x7001_0010);
    let run_b = RunId::from_u128(0x7001_0011);
    let rev_a = bench1.create_and_start_run(run_a);
    let _rev_b = bench1.create_and_start_run(run_b);

    let sa = bench1
        .f
        .store
        .inspect_mechanical_replay_state(run_a)
        .unwrap();
    let sb = bench1
        .f
        .store
        .inspect_mechanical_replay_state(run_b)
        .unwrap();
    let wa = sa.worker.replay_worker_id;
    let wb = sb.worker.replay_worker_id;

    let commit_a = bench1.admit_worker(wa);
    let wa_admitted_rev = bench1
        .f
        .store
        .inspect_mechanical_replay_state(run_a)
        .unwrap()
        .worker
        .revision;

    // Run B éligible mais pool 1/1 plein -> ne peut pas être admis.
    assert!(
        bench1
            .f
            .store
            .observe_replay_worker_eligibility(wb)
            .unwrap()
            .is_some()
    );
    assert!(try_admit_worker(&bench1.f.store, bench1.pool, wb).is_none());

    let (_st_a, cancel_rev_a) = bench1.cancel_run(run_a, rev_a);
    let req_a = NeutralizeAdmittedReplayBeforeStartRequest {
        run_id: run_a,
        replay_worker_id: wa,
        reservation_id: commit_a.reservation_id,
        lease_id: commit_a.lease.lease_id,
        expected_fence: commit_a.lease.fence,
        expected_run_revision: cancel_rev_a,
        expected_worker_revision: wa_admitted_rev,
    };
    let cursor_1 = bench1
        .f
        .store
        .neutralize_admitted_replay_before_start(req_a)
        .unwrap();
    // Idempotence stricte : second appel identique rend exactement le même curseur sans doubler.
    let cursor_2 = bench1
        .f
        .store
        .neutralize_admitted_replay_before_start(req_a)
        .unwrap();
    assert_eq!(cursor_1, cursor_2);
    assert_eq!(run_terminated_events(&bench1.f.store, run_a).len(), 1);
    assert!(
        bench1
            .f
            .store
            .recover_or_requeue_mechanical_worker(run_a)
            .unwrap()
            .is_none()
    );
    assert!(
        !bench1
            .f
            .store
            .list_active_mechanical_replay_runs()
            .unwrap()
            .contains(&run_a)
    );

    // Vérifier visibilité curseur/événements/outbox pour notification clients & harness.
    let ReadEventsOutcome::Events { events, .. } = bench1
        .f
        .store
        .read_events(
            cursor_1.stream_id,
            Sequence::new(cursor_1.sequence.as_u64().saturating_sub(1)),
            16,
            None,
        )
        .unwrap()
    else {
        panic!("expected events at neutralization cursor");
    };
    assert!(
        events
            .iter()
            .any(|e| e.sequence == cursor_1.sequence && e.event_type == "RunTerminated")
    );
    let outbox_count: i64 = bench1
        .f
        .store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM outbox o
                 JOIN events e ON e.event_id = o.event_id
                 WHERE e.sequence = ?1",
                [i64::try_from(cursor_1.sequence.as_u64()).unwrap()],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(outbox_count, 2, "clients & harness outbox entries required");

    // Place effectivement restituée : Run B entre immédiatement dans le pool 1/1 !
    let commit_b = bench1.admit_worker(wb);
    bench1
        .f
        .store
        .start_mechanical_replay_worker(
            wb,
            commit_b.reservation_id,
            commit_b.lease.lease_id,
            commit_b.lease.fence,
        )
        .unwrap();
    bench1
        .f
        .store
        .complete_mechanical_replay_run(
            run_b,
            wb,
            commit_b.reservation_id,
            commit_b.lease.lease_id,
            commit_b.lease.fence,
        )
        .unwrap();
    assert_eq!(
        bench1
            .f
            .store
            .inspect_mechanical_replay_state(run_b)
            .unwrap()
            .run_state,
        "succeeded"
    );

    // --- B) PauseRun -> pause_admitted_replay_before_start -> ResumeRun -> exécution avec nouveau fence ---
    let run_p = RunId::from_u128(0x7001_0020);
    let rev_p = bench1.create_and_start_run(run_p);
    let sp = bench1
        .f
        .store
        .inspect_mechanical_replay_state(run_p)
        .unwrap();
    let wp = sp.worker.replay_worker_id;
    let commit_p1 = bench1.admit_worker(wp);
    let wp_admitted_rev = bench1
        .f
        .store
        .inspect_mechanical_replay_state(run_p)
        .unwrap()
        .worker
        .revision;

    let (pause_state, pause_rev) = bench1.pause_run(run_p, rev_p);
    assert_eq!(pause_state, RunState::Blocked);
    assert!(
        bench1
            .f
            .store
            .start_mechanical_replay_worker(
                wp,
                commit_p1.reservation_id,
                commit_p1.lease.lease_id,
                commit_p1.lease.fence,
            )
            .is_err()
    );

    let pause_req = PauseAdmittedReplayBeforeStartRequest {
        run_id: run_p,
        replay_worker_id: wp,
        reservation_id: commit_p1.reservation_id,
        lease_id: commit_p1.lease.lease_id,
        expected_fence: commit_p1.lease.fence,
        expected_run_revision: pause_rev,
        expected_worker_revision: wp_admitted_rev,
    };
    let pause_cursor_1 = bench1
        .f
        .store
        .pause_admitted_replay_before_start(pause_req)
        .unwrap();
    let pause_cursor_2 = bench1
        .f
        .store
        .pause_admitted_replay_before_start(pause_req)
        .unwrap();
    assert_eq!(pause_cursor_1, pause_cursor_2);

    let paused_state = bench1
        .f
        .store
        .inspect_mechanical_replay_state(run_p)
        .unwrap();
    assert_eq!(paused_state.run_state, "paused");
    assert_eq!(paused_state.worker.state, "waiting_durable");
    assert_eq!(
        paused_state.worker.wait_reason.as_deref(),
        Some("waiting_owner")
    );
    assert_eq!(paused_state.worker.fence, Fence::new(0));
    assert!(paused_state.active_reservation.is_none());
    assert_eq!(
        reservation_state(&bench1.f.store, commit_p1.reservation_id),
        "released"
    );
    assert_eq!(
        lease_state(&bench1.f.store, commit_p1.lease.lease_id),
        "revoked"
    );
    assert!(
        bench1
            .f
            .store
            .execution_admission_snapshot(bench1.pool)
            .unwrap()
            .active
            .is_empty(),
        "paused before start must free pool slot"
    );

    let (resumed_state, _resumed_rev) = bench1.resume_run(run_p, paused_state.run_revision);
    assert_eq!(resumed_state, RunState::Running);
    let after_resume = bench1
        .f
        .store
        .inspect_mechanical_replay_state(run_p)
        .unwrap();
    assert_eq!(after_resume.worker.state, "queued");
    assert_eq!(after_resume.worker.attempt_ordinal, 2);

    let commit_p2 = bench1.admit_worker(wp);
    assert!(
        commit_p2.lease.fence > commit_p1.lease.fence,
        "resumed admission must obtain a strictly greater fence"
    );
    bench1
        .f
        .store
        .start_mechanical_replay_worker(
            wp,
            commit_p2.reservation_id,
            commit_p2.lease.lease_id,
            commit_p2.lease.fence,
        )
        .unwrap();
    bench1
        .f
        .store
        .complete_mechanical_replay_run(
            run_p,
            wp,
            commit_p2.reservation_id,
            commit_p2.lease.lease_id,
            commit_p2.lease.fence,
        )
        .unwrap();
    assert_eq!(
        bench1
            .f
            .store
            .inspect_mechanical_replay_state(run_p)
            .unwrap()
            .run_state,
        "succeeded"
    );

    // --- C) Récupération d'époque conservée pour admitted + cancelling ---
    let run_e = RunId::from_u128(0x7001_0030);
    let rev_e = bench1.create_and_start_run(run_e);
    let we = bench1
        .f
        .store
        .inspect_mechanical_replay_state(run_e)
        .unwrap()
        .worker
        .replay_worker_id;
    let commit_e = bench1.admit_worker(we);
    let (_st_e, _) = bench1.cancel_run(run_e, rev_e);

    let (_d_row, prev_mode, started_ev) = bench1
        .f
        .store
        .enter_daemon_recovery("boot-epoch-2", DaemonInstanceId::from_u128(0x0010_0002))
        .unwrap();
    bench1
        .f
        .store
        .finish_daemon_recovery(prev_mode, started_ev.event_id, Vec::new())
        .unwrap();

    let after_epoch = bench1
        .f
        .store
        .inspect_mechanical_replay_state(run_e)
        .unwrap();
    assert_eq!(after_epoch.run_state, "cancelled");
    assert_eq!(after_epoch.worker.state, "ended");
    assert_eq!(
        reservation_state(&bench1.f.store, commit_e.reservation_id),
        "released"
    );
    let ev_e = run_terminated_events(&bench1.f.store, run_e);
    assert_eq!(ev_e.len(), 1);
    assert_eq!(
        ev_e[0].1.get("recovered_across_epoch"),
        Some(&json!(true)),
        "across-epoch recovery must preserve recovered_across_epoch: true"
    );

    // --- D) Pool plein à 5 places : restitution de la 5e place à un 6e run ---
    let mut bench5 = MechanicalBench::new("j001-t5-pool5", 5);
    let mut runs = Vec::new();
    let mut workers = Vec::new();
    let mut revs = Vec::new();
    let mut commits = Vec::new();
    for i in 0..6u128 {
        let rid = RunId::from_u128(0x7005_0000 + i);
        let rrev = bench5.create_and_start_run(rid);
        let wid = bench5
            .f
            .store
            .inspect_mechanical_replay_state(rid)
            .unwrap()
            .worker
            .replay_worker_id;
        runs.push(rid);
        revs.push(rrev);
        workers.push(wid);
        if i < 5 {
            commits.push(bench5.admit_worker(wid));
        }
    }
    assert!(
        bench5
            .f
            .store
            .observe_replay_worker_eligibility(workers[5])
            .unwrap()
            .is_some()
    );
    assert!(
        try_admit_worker(&bench5.f.store, bench5.pool, workers[5]).is_none(),
        "6th worker must wait while 5/5 pool seats are held"
    );

    let w4_admitted_rev = bench5
        .f
        .store
        .inspect_mechanical_replay_state(runs[4])
        .unwrap()
        .worker
        .revision;
    let (_st4, cancel_rev4) = bench5.cancel_run(runs[4], revs[4]);
    bench5
        .f
        .store
        .neutralize_admitted_replay_before_start(NeutralizeAdmittedReplayBeforeStartRequest {
            run_id: runs[4],
            replay_worker_id: workers[4],
            reservation_id: commits[4].reservation_id,
            lease_id: commits[4].lease.lease_id,
            expected_fence: commits[4].lease.fence,
            expected_run_revision: cancel_rev4,
            expected_worker_revision: w4_admitted_rev,
        })
        .unwrap();

    let commit_6 = bench5.admit_worker(workers[5]);
    assert_eq!(
        bench5
            .f
            .store
            .execution_admission_snapshot(bench5.pool)
            .unwrap()
            .active
            .len(),
        5
    );
    assert_eq!(
        reservation_state(&bench5.f.store, commit_6.reservation_id),
        "held"
    );

    // --- E) Refus strict de pause_admitted_replay_before_start sur un RunBlocked hors pause ---
    let run_blk = RunId::from_u128(0x7001_0040);
    let _rev_blk = bench1.create_and_start_run(run_blk);
    let w_blk = bench1
        .f
        .store
        .inspect_mechanical_replay_state(run_blk)
        .unwrap()
        .worker
        .replay_worker_id;
    let commit_blk = bench1.admit_worker(w_blk);
    let w_blk_rev = bench1
        .f
        .store
        .inspect_mechanical_replay_state(run_blk)
        .unwrap()
        .worker
        .revision;
    let stream_id = bench1.f.store.daemon_state().unwrap().stream_id;
    let ev_id = bench1.f.store.config().id_generator.new_uuid().to_string();
    bench1
        .f
        .store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            tx.execute(
                "UPDATE workflow_runs SET state = 'blocked', revision = revision + 1 WHERE run_id = ?1",
                [run_blk.to_string()],
            )?;
            let payload = json!({
                "run_id": run_blk,
                "state": "blocked",
                "code": "ACTION_OUTCOME_UNKNOWN:act-1",
                "message": "unresolved effect",
            })
            .to_string();
            tx.execute(
                "INSERT INTO events(
                    event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision,
                    event_ordinal, event_type, schema_version, actor_ref, actor_id,
                    occurred_at_ms, recorded_at_ms, payload_json, payload_state, payload_hash,
                    sensitivity, causation_kind, causation_id, correlation_id
                 ) VALUES (?1, ?2, 'workflow_run', ?3, 3, 0, 'RunBlocked', 1, 'system:scheduler',
                           'system:scheduler', ?4, ?4, ?5, 'full', 'sha256:00', 'project',
                           'external', ?3, ?1)",
                rusqlite::params![
                    ev_id,
                    stream_id.to_string(),
                    run_blk.to_string(),
                    now.as_i64(),
                    payload,
                ],
            )?;
            Ok(())
        })
        .unwrap();
    let non_pause_err =
        bench1
            .f
            .store
            .pause_admitted_replay_before_start(PauseAdmittedReplayBeforeStartRequest {
                run_id: run_blk,
                replay_worker_id: w_blk,
                reservation_id: commit_blk.reservation_id,
                lease_id: commit_blk.lease.lease_id,
                expected_fence: commit_blk.lease.fence,
                expected_run_revision: Revision::new(3),
                expected_worker_revision: w_blk_rev,
            });
    assert!(
        non_pause_err.is_err(),
        "non-pause RunBlocked must strictly reject pause_admitted_replay_before_start"
    );
    assert_eq!(
        reservation_state(&bench1.f.store, commit_blk.reservation_id),
        "held"
    );
}

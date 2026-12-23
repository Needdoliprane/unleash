// SPDX-License-Identifier: Apache-2.0
//! Témoins de régression M250 (`185-R7`) pour `unleash-store` :
//! - `FIAB-1393` : `GetRun` omet un curseur vierge de boucle `for_each` ignorée même lorsque son
//!   tableau d'entrée est vide, tout en conservant le bilan d'une boucle vide effectivement visitée.
//! - `FIAB-1394` (`PLAN_SANS_DIFF`, P1) : une garde finale `GUARD_UNKNOWN` après `BodyClosed` est
//!   résolue via `ResolveBlock { resolved_guard: Some(...) }` sans rejouer le corps ni remettre le
//!   worker en file (cas concluant positif/négatif, non concluant puis concluant, preuve répétée
//!   après clôture, course avec l'échéance, garde composite sur `body_results`, témoin
//!   intermédiaire `waiting_evidence`).
//! - `FIAB-1395` : `GetRun` trie les coordonnées `iteration_vector` numériquement avant la limite
//!   de 1 000 étapes (ordre `[0, 1]` avant `[0, 10]`, conservation de `[9, 9]` et exclusion de
//!   `[10, 0]` à 1 001 étapes avec statut `Truncated`).

#![expect(
    clippy::unwrap_used,
    clippy::too_many_lines,
    reason = "Fixture partagée workflow_run et scénarios complets de régression Store M250"
)]

#[allow(
    dead_code,
    reason = "La fixture partagée expose des aides utilisées par plusieurs suites"
)]
#[path = "support/workflow_run.rs"]
mod workflow_run;

use std::collections::BTreeMap;
use std::sync::{
    Arc,
    atomic::{AtomicI64, Ordering},
};

use rusqlite::params;
use serde_json::{Value, json};
use tempfile::TempDir;
use unleash_domain::{
    ActorId, AgentLevel, ClockPort, GuardTruth, IterationId, PoolId, Revision, Sha256Digest,
    StepId, TimestampMs,
};
use unleash_protocol::workflow_step::WorkflowStepsCoverageStatus;
use unleash_store::{
    AdmissionCommit, AdmissionDecision, AdmissionOutcome, AdmissionUnit,
    BeginMechanicalActionOutcome, BeginMechanicalActionRequest, CompleteMechanicalReplayOptions,
    ExecutionPoolParams, FinishMechanicalItemActionRequest, ItemCursorAdvance, StoreConfig,
    SuspendReplayForEvidenceRequest, UnleashStore, WriteCriticality,
    budgets::BudgetReservationRequest,
};
use workflow_run::RUN;

const POOL: PoolId = PoolId::from_u128(0x7101);

#[derive(Debug)]
struct ManualClock(AtomicI64);

impl ClockPort for ManualClock {
    fn now_ms(&self) -> TimestampMs {
        TimestampMs::new(self.0.load(Ordering::SeqCst))
    }
}

struct ReplayBench {
    _dir: TempDir,
    clock: Arc<ManualClock>,
    cfg: StoreConfig,
    store: Option<UnleashStore>,
}

fn actor() -> ActorId {
    ActorId::new("user:m250-r7-fixture").unwrap()
}

fn action_json(id: &str) -> Value {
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

impl ReplayBench {
    fn bespoke(body: Value, inputs: Value, success_when: &Value, max_acts: u64) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = StoreConfig::new(dir.path());
        let clock = Arc::new(ManualClock(AtomicI64::new(1_810_000_000_000)));
        cfg.clock = clock.clone();
        let (f, mut create, caller) =
            workflow_run::prepare(cfg.clone(), actor(), AgentLevel::N, |w, s, p| {
                s.as_object_mut()
                    .unwrap()
                    .entry("scopes")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .unwrap()
                    .insert(
                        String::from("implementation"),
                        json!({"scope_id": p, "scope_revision": 1}),
                    );
                w["schema_version"] = json!("unleash.workflow.v1.2");
                w["model_policy"] = json!("forbidden");
                w["bindings"] = json!({});
                w["budget"] = json!({
                    "max_duration_seconds": 120,
                    "max_step_activations": max_acts,
                    "max_llm_calls": 0,
                    "max_output_tokens": 0,
                    "max_cost_microusd": 0,
                    "max_agent_executions": 0,
                    "max_concurrent_action_executions": 1
                });
                w["body"] = body;
                w["completion"] = json!({"success_when": success_when});
            });
        create.payload.insert("inputs".to_owned(), inputs);
        f.store
            .configure_execution_pool(ExecutionPoolParams {
                pool_id: POOL,
                ..Default::default()
            })
            .unwrap();
        f.store
            .create_prepared_workflow_run(create, caller.clone())
            .unwrap();
        f.store
            .start_prepared_workflow_run(
                f.envelope(23, RUN.as_uuid(), Revision::new(1), "StartRun"),
                caller,
            )
            .unwrap();
        Self {
            _dir: dir,
            clock,
            cfg,
            store: Some(f.store),
        }
    }

    fn db(&self) -> &UnleashStore {
        self.store.as_ref().unwrap()
    }

    fn set_ms(&self, ms: i64) {
        self.clock.0.store(ms, Ordering::SeqCst);
    }

    fn due_ms(&self) -> i64 {
        self.db()
            .read_snapshot(|conn, _| {
                Ok(conn.query_row(
                    "SELECT due_at_ms FROM workflow_timers WHERE run_id = ?1 AND timer_kind = 'run_deadline' ORDER BY rowid DESC LIMIT 1",
                    [RUN.to_string()],
                    |r| r.get::<_, i64>(0),
                )?)
            })
            .unwrap()
    }

    fn reopen(&mut self) {
        self.store.take().unwrap().shutdown().unwrap();
        self.store = Some(UnleashStore::open(self.cfg.clone()).unwrap());
    }

    fn state(&self) -> unleash_store::MechanicalReplayState {
        self.db().inspect_mechanical_replay_state(RUN).unwrap()
    }

    fn activate(&self) -> AdmissionCommit {
        let worker = self.state().worker.replay_worker_id;
        assert!(
            self.db()
                .observe_replay_worker_eligibility(worker)
                .unwrap()
                .is_some()
        );
        let snap = self.db().execution_admission_snapshot(POOL).unwrap();
        let unit = AdmissionUnit::Replay(worker);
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
        let (outcome, ()) = self
            .db()
            .commit_execution_admission_with_report(POOL, snap.token, move |_| {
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
        let AdmissionOutcome::Admitted(adm) = outcome else {
            unreachable!("admission worker replay attendue");
        };
        self.db()
            .start_mechanical_replay_worker(
                worker,
                adm.reservation_id,
                adm.lease.lease_id,
                adm.lease.fence,
            )
            .unwrap();
        *adm
    }

    fn run_action(&self, adm: &AdmissionCommit, node_id: &str, outputs: Value) {
        let st = self.state();
        let outcome = self
            .db()
            .begin_timed_replay_action(
                BeginMechanicalActionRequest {
                    definition_node_id: Some(node_id.to_owned()),
                    run_id: RUN,
                    step_id: st.step_id,
                    replay_worker_id: st.worker.replay_worker_id,
                    lease_id: adm.lease.lease_id,
                    fence: adm.lease.fence,
                    action_type: String::from("demo.data.observe"),
                    scope_key: String::from("implementation"),
                    provider_idempotency_key: format!("wf:{node_id}:root"),
                    payload_hash: Sha256Digest::from_bytes(node_id.as_bytes()),
                },
                Some(30),
            )
            .unwrap();
        let BeginMechanicalActionOutcome::Dispatched { action_id, .. } = outcome else {
            unreachable!("dispatch attendu pour {node_id}");
        };
        self.db()
            .finish_mechanical_item_action_with_outputs(
                FinishMechanicalItemActionRequest {
                    action_id,
                    replay_worker_id: st.worker.replay_worker_id,
                    lease_id: adm.lease.lease_id,
                    fence: adm.lease.fence,
                    outcome_state: String::from("observed_success"),
                    advance_item: None,
                },
                outputs,
            )
            .unwrap();
    }
}

impl Drop for ReplayBench {
    fn drop(&mut self) {
        if let Some(store) = self.store.take() {
            let _ = store.shutdown();
        }
    }
}

#[test]
fn fiab_1393_skipped_empty_for_each_cursor_omitted_while_visited_empty_kept() {
    for selection in [false, true] {
        for n in [0_usize, 1] {
            let body = json!({
                "id": "racine",
                "kind": "choice",
                "cases": [{
                    "when": {"op": "eq", "path": "/input/visiter", "value": true},
                    "then": {
                        "id": "detail",
                        "kind": "for_each",
                        "items": {"source": "path", "path": "/input/lignes"},
                        "max_items": 2,
                        "batch_size": 1,
                        "body": action_json("observer")
                    }
                }],
                "otherwise": action_json("ignorer")
            });
            let inputs = json!({"visiter": selection, "lignes": (0..n).collect::<Vec<_>>()});
            let mut bench = ReplayBench::bespoke(
                body,
                inputs,
                &json!({"op": "exists", "path": "/results/racine/outputs"}),
                30,
            );
            assert_eq!(bench.state().cursors.len(), 1);
            let adm = bench.activate();
            let st = bench.state();
            let visited = if selection {
                let rev_ref = st
                    .cursors
                    .first()
                    .and_then(|c| c.data_revision_ref.as_deref())
                    .unwrap_or("pinned_input:/input/lignes:sha256:00");
                let digest = st
                    .cursors
                    .first()
                    .map_or("sha256:00", |c| c.data_digest.as_str());
                bench
                    .db()
                    .ensure_for_each_cursor(
                        RUN,
                        st.step_id,
                        "detail",
                        st.worker.replay_worker_id,
                        adm.lease.lease_id,
                        adm.lease.fence,
                        digest,
                        rev_ref,
                        u64::try_from(n).unwrap(),
                    )
                    .unwrap();
                let item_entry = json!({"item_index": 0, "data_revision_ref": rev_ref});
                if n == 1 {
                    bench.run_action(&adm, "observer", json!({"mutation_count": 0}));
                    let _ = bench
                        .db()
                        .publish_for_each_item_results_and_advance(
                            RUN,
                            st.step_id,
                            "detail",
                            rev_ref,
                            st.worker.replay_worker_id,
                            adm.lease.lease_id,
                            adm.lease.fence,
                            ItemCursorAdvance {
                                item_index: 0,
                                batch_size: 1,
                                has_after_batch: false,
                                item_results_ref: None,
                            },
                            0,
                            std::slice::from_ref(&item_entry),
                        )
                        .unwrap();
                }
                let final_entries = if n == 1 { vec![item_entry] } else { Vec::new() };
                let _ = bench
                    .db()
                    .publish_for_each_final_item_results(
                        RUN,
                        st.step_id,
                        "detail",
                        rev_ref,
                        st.worker.replay_worker_id,
                        adm.lease.lease_id,
                        adm.lease.fence,
                        &final_entries,
                    )
                    .unwrap();
                vec![String::from("detail")]
            } else {
                bench.run_action(&adm, "ignorer", json!({"mutation_count": 0}));
                Vec::new()
            };

            bench
                .db()
                .complete_mechanical_replay_run_with_visited_loops(
                    RUN,
                    st.worker.replay_worker_id,
                    adm.reservation_id,
                    adm.lease.lease_id,
                    adm.lease.fence,
                    GuardTruth::True,
                    None,
                    false,
                    Some(&visited),
                )
                .unwrap();
            bench.reopen();
            let after = bench.state();
            let snap = bench
                .db()
                .get_run_snapshot(RUN, after.project_id, None)
                .unwrap()
                .value;
            assert_eq!(snap.state, "succeeded");
            assert_eq!(
                snap.for_each_cursors.len(),
                usize::from(selection),
                "FIAB-1393: selection={selection} n={n} curseurs attendus={}",
                usize::from(selection)
            );
            if selection {
                assert!(
                    snap.for_each_cursors
                        .first()
                        .unwrap()
                        .item_results_ref
                        .is_some()
                );
            }
        }
    }
}

fn assert_fiab_1394_three_votes(body_fn: impl Fn() -> Value, success_when: &Value) {
    for vote in [None, Some(false), Some(true)] {
        let mut bench = ReplayBench::bespoke(body_fn(), json!({"montant": 42}), success_when, 30);
        let adm = bench.activate();
        bench.run_action(&adm, "preparer", json!({"mutation_count": 0}));
        bench.run_action(
            &adm,
            "verifier",
            json!({"mutation_count": 0, "verdict": "ok"}),
        );
        let st = bench.state();
        let mut body_results = serde_json::Map::new();
        let _ = body_results.insert(
            String::from("seq"),
            json!({"status": "succeeded", "outputs": {"verdict": "ok"}}),
        );
        bench
            .db()
            .complete_mechanical_replay_run_with_options(
                RUN,
                st.worker.replay_worker_id,
                adm.reservation_id,
                adm.lease.lease_id,
                adm.lease.fence,
                CompleteMechanicalReplayOptions {
                    done: GuardTruth::Unknown,
                    detail: Some(String::from("fait de fin absent")),
                    skipped_loop: false,
                    visited_loops: Some(Vec::new()),
                    stopped_loops: Vec::new(),
                    body_results: Some(body_results),
                },
            )
            .unwrap();
        bench.reopen();
        let blocked = bench.state();
        assert_eq!(blocked.run_state, "blocked");
        assert_eq!(blocked.step_state, "succeeded");
        assert_eq!(blocked.worker.state, "ended");
        let due = bench.due_ms();

        let facts = match vote {
            Some(v) => json!({"approuve": v}),
            None => json!({"autre": 42}),
        };
        bench
            .db()
            .resolve_mechanical_replay_need_evidence(
                RUN,
                blocked.definition_hash,
                bench.db().daemon_state().unwrap().daemon_epoch,
                facts.as_object().unwrap().clone(),
            )
            .unwrap();
        bench.reopen();
        let resolved = bench.state();
        assert_eq!(resolved.actions.len(), 2);
        assert_eq!(resolved.worker.state, "ended");
        assert_eq!(resolved.step_state, "succeeded");
        assert_eq!(
            resolved.step_activations_used,
            blocked.step_activations_used
        );

        match vote {
            Some(true) => {
                assert_eq!(
                    resolved.run_state, "succeeded",
                    "FIAB-1394: preuve positive doit clore en succeeded"
                );
                assert!(
                    bench
                        .db()
                        .resolve_mechanical_replay_need_evidence(
                            RUN,
                            resolved.definition_hash,
                            bench.db().daemon_state().unwrap().daemon_epoch,
                            json!({"approuve": false}).as_object().unwrap().clone(),
                        )
                        .is_err()
                );
                bench.set_ms(due);
                assert_eq!(bench.db().expire_due_workflow_timers().unwrap().len(), 0);
                assert_eq!(bench.state().run_state, "succeeded");
            }
            Some(false) => {
                assert_eq!(
                    resolved.run_state, "failed",
                    "FIAB-1394: preuve négative doit clore en failed (DONE_NOT_MET)"
                );
                bench.set_ms(due);
                assert_eq!(bench.db().expire_due_workflow_timers().unwrap().len(), 0);
                assert_eq!(bench.state().run_state, "failed");
            }
            None => {
                assert_eq!(
                    resolved.run_state, "blocked",
                    "FIAB-1394: preuve non concluante maintient blocked et la deadline"
                );
                bench.set_ms(due);
                assert_eq!(bench.db().expire_due_workflow_timers().unwrap().len(), 1);
                bench.reopen();
                assert_eq!(bench.state().run_state, "failed");
                assert_eq!(bench.state().actions.len(), 2);
            }
        }
    }
}

fn assert_fiab_1394_successive_race_and_mid(body_fn: impl Fn() -> Value) {
    let mut seq_bench = ReplayBench::bespoke(
        body_fn(),
        json!({"montant": 42}),
        &json!({"op": "eq", "path": "/facts/approuve", "value": true}),
        30,
    );
    let adm = seq_bench.activate();
    seq_bench.run_action(&adm, "preparer", json!({"mutation_count": 0}));
    seq_bench.run_action(&adm, "verifier", json!({"mutation_count": 0}));
    let st = seq_bench.state();
    seq_bench
        .db()
        .complete_mechanical_replay_run_with_guard(
            RUN,
            st.worker.replay_worker_id,
            adm.reservation_id,
            adm.lease.lease_id,
            adm.lease.fence,
            GuardTruth::Unknown,
            Some("attente vote"),
        )
        .unwrap();
    seq_bench.reopen();
    let epoch = seq_bench.db().daemon_state().unwrap().daemon_epoch;
    let def_hash = seq_bench.state().definition_hash;
    seq_bench
        .db()
        .resolve_mechanical_replay_need_evidence(
            RUN,
            def_hash,
            epoch,
            json!({"note": "partiel"}).as_object().unwrap().clone(),
        )
        .unwrap();
    assert_eq!(seq_bench.state().run_state, "blocked");
    seq_bench
        .db()
        .resolve_mechanical_replay_need_evidence(
            RUN,
            def_hash,
            epoch,
            json!({"approuve": true}).as_object().unwrap().clone(),
        )
        .unwrap();
    seq_bench.reopen();
    assert_eq!(seq_bench.state().run_state, "succeeded");
    assert_eq!(seq_bench.state().actions.len(), 2);
    assert_eq!(seq_bench.state().worker.state, "ended");

    let race_bench = ReplayBench::bespoke(
        body_fn(),
        json!({"montant": 42}),
        &json!({"op": "eq", "path": "/facts/approuve", "value": true}),
        30,
    );
    let adm = race_bench.activate();
    race_bench.run_action(&adm, "preparer", json!({"mutation_count": 0}));
    race_bench.run_action(&adm, "verifier", json!({"mutation_count": 0}));
    let st = race_bench.state();
    race_bench
        .db()
        .complete_mechanical_replay_run_with_guard(
            RUN,
            st.worker.replay_worker_id,
            adm.reservation_id,
            adm.lease.lease_id,
            adm.lease.fence,
            GuardTruth::Unknown,
            None,
        )
        .unwrap();
    let due = race_bench.due_ms();
    race_bench.set_ms(due);
    let late = race_bench.db().resolve_mechanical_replay_need_evidence(
        RUN,
        st.definition_hash,
        race_bench.db().daemon_state().unwrap().daemon_epoch,
        json!({"approuve": true}).as_object().unwrap().clone(),
    );
    assert!(late.is_err());
    assert_eq!(race_bench.state().run_state, "failed");

    let mid_bench = ReplayBench::bespoke(
        body_fn(),
        json!({}),
        &json!({"op": "exists", "path": "/results/seq/outputs"}),
        30,
    );
    let adm = mid_bench.activate();
    let st = mid_bench.state();
    mid_bench
        .db()
        .suspend_mechanical_replay_for_evidence(SuspendReplayForEvidenceRequest {
            run_id: RUN,
            replay_worker_id: st.worker.replay_worker_id,
            reservation_id: adm.reservation_id,
            lease_id: adm.lease.lease_id,
            fence: adm.lease.fence,
            node_id: String::from("choix"),
            node_kind: String::from("choice"),
            activation_scope: String::from("root"),
            reason: String::from("garde intermédiaire"),
        })
        .unwrap();
    mid_bench
        .db()
        .resolve_mechanical_replay_need_evidence(
            RUN,
            st.definition_hash,
            mid_bench.db().daemon_state().unwrap().daemon_epoch,
            json!({"pret": true}).as_object().unwrap().clone(),
        )
        .unwrap();
    let resumed = mid_bench.state();
    assert_eq!(resumed.run_state, "running");
    assert_eq!(resumed.step_state, "ready");
    assert_eq!(resumed.worker.state, "queued");
}

#[test]
fn fiab_1394_final_guard_unknown_resolves_without_replaying_body() {
    let body = || {
        json!({
            "id": "seq",
            "kind": "sequence",
            "steps": [action_json("preparer"), action_json("verifier")]
        })
    };
    let success_when = json!({
        "op": "all",
        "terms": [
            {"op": "eq", "path": "/facts/approuve", "value": true},
            {"op": "eq", "path": "/results/seq/outputs/verdict", "value": "ok"}
        ]
    });
    assert_fiab_1394_three_votes(body, &success_when);
    assert_fiab_1394_successive_race_and_mid(body);
}

#[test]
fn fiab_1395_get_run_orders_iteration_vectors_numerically_before_limit_1000() {
    for n in [9_u32, 12, 1001] {
        let body = json!({
            "id": "racine",
            "kind": "repeat",
            "max_iterations": 11,
            "body": {
                "id": "interne",
                "kind": "repeat",
                "max_iterations": 100,
                "body": action_json("a"),
                "until": {"op": "eq", "path": "/input/fin", "value": true}
            },
            "until": {"op": "eq", "path": "/input/fin", "value": true}
        });
        let mut bench = ReplayBench::bespoke(
            body,
            json!({"fin": false}),
            &json!({"op": "exists", "path": "/results/racine/outputs"}),
            2000,
        );
        let project = bench.state().project_id;
        bench
            .db()
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
                for i in (0..n).rev() {
                    let id = IterationId::from_u128(7000 + u128::from(i)).to_string();
                    let step = StepId::from_u128(8000 + u128::from(i)).to_string();
                    let coords = json!([i / 100, i % 100]).to_string();
                    tx.execute(
                        "INSERT INTO workflow_iterations(iteration_id,run_id,loop_node_id,iteration_vector,state,revision)
                         VALUES(?1,?2,'interne',?3,'succeeded',2)",
                        params![id, RUN.to_string(), coords],
                    )?;
                    tx.execute(
                        "INSERT INTO step_instances(step_id,run_id,iteration_id,definition_node_id,iteration_vector,step_attempt,state,revision)
                         VALUES(?1,?2,?3,'a',?4,1,'succeeded',3)",
                        params![step, RUN.to_string(), id, coords],
                    )?;
                }
                Ok(())
            })
            .unwrap();
        bench.reopen();
        let snap = bench
            .db()
            .get_run_snapshot(RUN, project, None)
            .unwrap()
            .value;
        let got: Vec<Vec<u32>> = snap
            .steps
            .iter()
            .filter(|s| s.definition_node_id == "a")
            .map(|s| s.iteration_vector.clone())
            .collect();
        let expected_len = usize::try_from(n.min(1000)).unwrap();
        let expected: Vec<Vec<u32>> = (0..n.min(1000)).map(|i| vec![i / 100, i % 100]).collect();
        assert_eq!(got.len(), expected_len);
        assert_eq!(
            got, expected,
            "FIAB-1395: l'ordre des vecteurs d'itération (n={n}) doit être numérique avant LIMIT 1000"
        );
        if n > 1000 {
            assert_eq!(
                snap.steps_coverage.status,
                WorkflowStepsCoverageStatus::Truncated
            );
            assert!(got.contains(&vec![9, 9]));
            assert!(!got.contains(&vec![10, 0]));
        }
    }
}

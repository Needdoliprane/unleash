// SPDX-License-Identifier: Apache-2.0
//! Témoins de régression M241 (`185-R6`) pour `unleash-store` :
//! - `FIAB-1263` : le rejeu idempotent de `RequestDependency` restitue l'état, la révision,
//!   la ressource, la condition et l'horodatage de son propre reçu d'origine.
//! - `FIAB-1264` (`ARBITRAGE_METIER`) : deux `RunEvidenceResolved` portant des faits disjoints
//!   sous un objet imbriqué (`/facts/lot/pret` puis `/facts/lot/termine`) sont fusionnés
//!   récursivement dans `read_admitted_facts_conn`.
//! - `FIAB-1267` (P1) : une racine `action` ne consomme qu'une activation au total et démarre
//!   avec `max_step_activations = 1` (y compris après interruption/réouverture avant émission).
//! - `FIAB-1268` (P1) : deux boucles `for_each` sœurs sont bornées chacune par la taille de son
//!   propre tableau dans `StartRun`.

#![expect(
    clippy::unwrap_used,
    reason = "Fixture partagée workflow_run et assertions de régression Store isolées"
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
    ActorId, AgentLevel, ClockPort, CommandId, MissionId, PoolId, RequestId, Revision,
    Sha256Digest, TimestampMs, WaitReason,
};
use unleash_store::{
    AdmissionCommit, AdmissionDecision, AdmissionOutcome, AdmissionUnit,
    BeginMechanicalActionOutcome, BeginMechanicalActionRequest, ExecutionPoolParams,
    FinishMechanicalItemActionRequest, StoreConfig, StoreError, SuspendReplayForEvidenceRequest,
    UnleashStore, WriteCriticality,
    budgets::BudgetReservationRequest,
    knowledge_index::{DependencyEdgeState, KnowledgeCommandContext, RequestDependencyRequest},
};
use workflow_run::RUN;

const POOL: PoolId = PoolId::from_u128(0x6101);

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
    ActorId::new("user:m241-r6-fixture").unwrap()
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

fn for_each_json(id: &str, path: &str, max_items: u64, leaf_id: &str) -> Value {
    json!({
        "id": id,
        "kind": "for_each",
        "items": {"source": "path", "path": path},
        "max_items": max_items,
        "batch_size": 1,
        "body": action_json(leaf_id)
    })
}

impl ReplayBench {
    fn bespoke(body: Value, inputs: Value, max_step_activations: u64) -> Result<Self, StoreError> {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = StoreConfig::new(dir.path());
        let clock = Arc::new(ManualClock(AtomicI64::new(1_810_000_000_000)));
        cfg.clock = clock.clone();
        let root_id = body
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("root")
            .to_owned();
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
                    "max_step_activations": max_step_activations,
                    "max_llm_calls": 0,
                    "max_output_tokens": 0,
                    "max_cost_microusd": 0,
                    "max_agent_executions": 0,
                    "max_concurrent_action_executions": 1
                });
                w["body"] = body;
                w["completion"] = json!({
                    "success_when": {
                        "op": "exists",
                        "path": format!("/results/{root_id}/outputs")
                    }
                });
            });
        create.payload.insert("inputs".to_owned(), inputs);
        f.store
            .configure_execution_pool(ExecutionPoolParams {
                pool_id: POOL,
                ..Default::default()
            })
            .unwrap();
        f.store
            .create_prepared_workflow_run(create, caller.clone())?;
        f.store.start_prepared_workflow_run(
            f.envelope(23, RUN.as_uuid(), Revision::new(1), "StartRun"),
            caller,
        )?;
        Ok(Self {
            _dir: dir,
            clock,
            cfg,
            store: Some(f.store),
        })
    }

    fn db(&self) -> &UnleashStore {
        self.store.as_ref().unwrap()
    }

    fn set_ms(&self, ms: i64) {
        self.clock.0.store(ms, Ordering::SeqCst);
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
                .is_some(),
            "observation d'éligibilité worker replay attendue"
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
}

impl Drop for ReplayBench {
    fn drop(&mut self) {
        if let Some(store) = self.store.take() {
            let _ = store.shutdown();
        }
    }
}

#[test]
fn fiab_1263_request_dependency_replay_preserves_original_receipt_state() {
    let mut bench = ReplayBench::bespoke(
        json!({"id": "seq", "kind": "sequence", "steps": [action_json("a")]}),
        json!({"ok": true}),
        10,
    )
    .unwrap();
    let base_mission = bench.state().mission_id.clone();
    bench
        .db()
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            for i in [31_u128, 32] {
                tx.execute(
                    "INSERT INTO missions (mission_id, project_id, owner_kind, owner_user_id, completion_policy, state, revision)
                     SELECT ?1, project_id, owner_kind, owner_user_id, completion_policy, state, 1
                     FROM missions WHERE mission_id = ?2",
                    params![MissionId::from_u128(i).to_string(), base_mission],
                )?;
            }
            Ok(())
        })
        .unwrap();

    let make_req = |seq: u128, rev: u64, state: DependencyEdgeState| RequestDependencyRequest {
        command: KnowledgeCommandContext {
            actor_id: actor(),
            command_id: CommandId::from_u128(800 + seq),
            request_id: RequestId::from_u128(900 + seq),
            authority_generation: bench.db().active_authority_generation().unwrap(),
        },
        dependency_id: String::from("dep-31-32"),
        project_id: bench.state().project_id,
        producer_mission_id: MissionId::from_u128(31),
        consumer_mission_id: MissionId::from_u128(32),
        expected_resource_ref: format!("bilan-v{}", rev + 1),
        condition: json!({"lot": seq}),
        state,
        satisfied_evidence_id: None,
        expected_revision: Revision::new(rev),
    };

    let first_cmd = make_req(1, 0, DependencyEdgeState::Pending);
    let first_out = bench.db().request_dependency(first_cmd.clone()).unwrap();
    let mut retry_first = first_cmd;
    retry_first.command.request_id = RequestId::from_u128(999);
    assert_eq!(
        bench.db().request_dependency(retry_first.clone()).unwrap(),
        first_out
    );

    bench.set_ms(1_810_000_005_000);
    let second_cmd = make_req(2, 1, DependencyEdgeState::Blocked);
    let second_out = bench.db().request_dependency(second_cmd.clone()).unwrap();

    bench.set_ms(1_810_000_010_000);
    let third_out = bench
        .db()
        .request_dependency(make_req(3, 2, DependencyEdgeState::Cancelled))
        .unwrap();

    bench.reopen();
    assert_eq!(
        bench.db().request_dependency(retry_first).unwrap(),
        first_out,
        "FIAB-1263: le rejeu de la commande 1 doit restituer Pending v1 et bilan-v1"
    );
    assert_eq!(
        bench.db().request_dependency(second_cmd).unwrap(),
        second_out,
        "FIAB-1263: le rejeu de la commande 2 doit restituer Blocked v2 et bilan-v2"
    );
    assert_eq!(
        bench.db().get_dependency("dep-31-32").unwrap(),
        third_out.dependency
    );
}

#[test]
fn fiab_1264_disjoint_admitted_facts_merge_recursively_across_suspensions() {
    let mut bench = ReplayBench::bespoke(
        json!({"id": "seq", "kind": "sequence", "steps": [action_json("a")]}),
        json!({"ok": true}),
        10,
    )
    .unwrap();

    for (node, facts) in [
        ("premier", json!({"lot": {"pret": true}})),
        ("second", json!({"lot": {"termine": true}})),
    ] {
        let adm = bench.activate();
        let st = bench.state();
        bench
            .db()
            .suspend_mechanical_replay_for_evidence(SuspendReplayForEvidenceRequest {
                run_id: RUN,
                replay_worker_id: st.worker.replay_worker_id,
                reservation_id: adm.reservation_id,
                lease_id: adm.lease.lease_id,
                fence: adm.lease.fence,
                node_id: node.to_owned(),
                node_kind: String::from("choice"),
                activation_scope: String::from("root"),
                reason: String::from("attente du lot"),
            })
            .unwrap();
        let blocked = bench.state();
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
    }

    let facts = bench.state().admitted_facts;
    assert_eq!(
        facts.get("lot"),
        Some(&json!({"pret": true, "termine": true})),
        "FIAB-1264: deux faits disjoints sous /facts/lot doivent être fusionnés récursivement"
    );
}

#[test]
fn fiab_1267_single_root_action_consumes_one_activation_with_exact_budget() {
    for cap in [2_u64, 1] {
        for interrupt in [false, true] {
            let mut bench =
                ReplayBench::bespoke(action_json("a"), json!({"ok": true}), cap).unwrap();
            let mut adm = bench.activate();
            if interrupt {
                bench
                    .db()
                    .checkpoint_mechanical_replay_worker(
                        bench.state().worker.replay_worker_id,
                        adm.reservation_id,
                        adm.lease.lease_id,
                        adm.lease.fence,
                        WaitReason::Timer,
                        false,
                    )
                    .unwrap();
                bench.reopen();
                bench
                    .db()
                    .recover_or_requeue_mechanical_worker(RUN)
                    .unwrap();
                adm = bench.activate();
            }
            let st = bench.state();
            assert_eq!(
                st.step_activations_used, 0,
                "FIAB-1267: une racine action ne doit pas être débitée avant son premier envoi (cap={cap}, interrupt={interrupt})"
            );
            let outcome = bench
                .db()
                .begin_timed_replay_action(
                    BeginMechanicalActionRequest {
                        definition_node_id: Some(String::from("a")),
                        run_id: RUN,
                        step_id: st.step_id,
                        replay_worker_id: st.worker.replay_worker_id,
                        lease_id: adm.lease.lease_id,
                        fence: adm.lease.fence,
                        action_type: String::from("demo.data.observe"),
                        scope_key: String::from("implementation"),
                        provider_idempotency_key: String::from("root:a"),
                        payload_hash: Sha256Digest::from_bytes(b"a"),
                    },
                    Some(30),
                )
                .unwrap();
            let BeginMechanicalActionOutcome::Dispatched { action_id, .. } = outcome else {
                unreachable!("dispatch attendu");
            };
            bench
                .db()
                .finish_mechanical_item_action_with_outputs(
                    FinishMechanicalItemActionRequest {
                        action_id,
                        replay_worker_id: st.worker.replay_worker_id,
                        lease_id: adm.lease.lease_id,
                        fence: adm.lease.fence,
                        outcome_state: String::from("observed_success"),
                        advance_item: None,
                    },
                    json!({"etape": "a"}),
                )
                .unwrap();
            bench
                .db()
                .complete_mechanical_replay_run(
                    RUN,
                    st.worker.replay_worker_id,
                    adm.reservation_id,
                    adm.lease.lease_id,
                    adm.lease.fence,
                )
                .unwrap();
            bench.reopen();
            let final_state = bench.state();
            assert_eq!(final_state.run_state, "succeeded");
            assert_eq!(
                final_state.step_activations_used, 1,
                "FIAB-1267: une action racine réussie doit consommer exactement 1 activation"
            );
        }
    }
}

#[test]
fn fiab_1268_independent_sibling_for_each_loops_bounded_by_own_lengths() {
    let cases = [
        (8_u64, 8_u64, 20_u64, json!([1]), true),
        (8, 8, 5, json!([1]), false),
        (1, 2, 20, json!([1, 4]), false),
        (1, 2, 20, json!([1]), true),
        (8, 8, 6, json!([1]), true),
        (2, 2, 7, json!([1, 4]), true),
        (8, 8, 7, json!([1]), true),
        (8, 8, 6, json!([]), true),
    ];

    for (left_max, right_max, cap, left_values, expected_ok) in cases {
        let body = json!({
            "id": "seq",
            "kind": "sequence",
            "steps": [
                for_each_json("gauche", "/input/a", left_max, "a"),
                for_each_json("droite", "/input/b", right_max, "b")
            ]
        });
        let inputs = json!({"a": left_values, "b": [2, 3]});
        let left_len = i64::try_from(left_values.as_array().unwrap().len()).unwrap();
        let res = ReplayBench::bespoke(body, inputs, cap);
        assert_eq!(
            res.is_ok(),
            expected_ok,
            "FIAB-1268: tailles=({left_len},2) max=({left_max},{right_max}) cap={cap} attendu ok={expected_ok}, obtenu {:?}",
            res.err()
        );
        if let Ok(mut bench) = res {
            bench.reopen();
            let counts: BTreeMap<String, i64> = bench
                .state()
                .cursors
                .into_iter()
                .map(|c| (c.loop_id, c.item_count))
                .collect();
            assert_eq!(counts.get("gauche"), Some(&left_len));
            assert_eq!(counts.get("droite"), Some(&2));
        }
    }
}

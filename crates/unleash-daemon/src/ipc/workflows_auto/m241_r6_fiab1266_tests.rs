// SPDX-License-Identifier: Apache-2.0
// Témoin de régression M241 (`185-R6`) — `FIAB-1266` (`PLAN_SANS_DIFF`) :
// Le compteur durable `step_activations_used` doit comptabiliser chaque bloc de contrôle
// intermédiaire traversé exactement une fois par identité logique `(node_id, iteration_vector, step_attempt)`,
// indépendamment des suspensions, reprises et réouvertures SQLite.

fn fiab_1266_action(id: &str) -> Value {
    json!({
        "id": id,
        "kind": "action",
        "operation": {"id": "demo.data.observe", "version": 1},
        "contract_profile": {"id": "demo.contract.observe", "version": 1},
        "scope_key": "selected.exports",
        "inputs": {},
        "timeout_seconds": 30,
        "max_attempts": 1,
        "retry_policy": "never"
    })
}

fn fiab_1266_choice(name: &str, path: &str) -> Value {
    json!({
        "id": name,
        "kind": "choice",
        "cases": [{
            "when": {"op": "eq", "path": path, "value": true},
            "then": fiab_1266_action(&format!("observe-{name}"))
        }],
        "otherwise": {
            "id": format!("stop-{name}"),
            "kind": "fail",
            "code": "STOP",
            "message": "donnée absente"
        }
    })
}

fn fiab_1266_workflow(body: &Value, max_step_activations: u64) -> Value {
    let root_id = body.get("id").and_then(Value::as_str).unwrap_or("seq");
    json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "wf.m241.fiab1266",
        "version": 1,
        "name": "Compteur durable blocs intermédiaires FIAB-1266",
        "description": "Validation des activations durables de blocs intermédiaires.",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 120,
            "max_step_activations": max_step_activations,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 1
        },
        "body": body,
        "completion": {
            "success_when": {"op": "exists", "path": format!("/results/{root_id}/outputs")}
        }
    })
}

fn fiab_1266_reopen_bench(bench: DriverTestBench) -> DriverTestBench {
    let dir = bench.dir;
    let caller = bench.caller;
    let project = bench.project;
    let mission = bench.mission;
    let pool = bench.pool;
    let scope_hash = bench.scope_hash;
    let next_seq = bench.next_seq;
    let store = bench.runtime.store;
    drop(bench.runtime.workers);
    drop(bench.runtime.activity);
    drop(bench.runtime.subscriptions);
    drop(bench.runtime.last_published_seq);
    drop(bench.runtime.drain_started_tx);
    drop(bench.runtime.mode);
    Arc::try_unwrap(store).unwrap().shutdown().unwrap();

    let cfg = StoreConfig::new(dir.path());
    let reopened = Arc::new(UnleashStore::open(cfg).unwrap());
    let (_, prev, ev) = reopened
        .enter_daemon_recovery("boot-driver-2", DaemonInstanceId::from_u128(0x00D0_0002))
        .unwrap();
    reopened
        .finish_daemon_recovery(prev, ev.event_id, Vec::new())
        .unwrap();
    let daemon = reopened.daemon_state().unwrap();
    let (drain_started_tx, _) = watch::channel(false);
    let runtime = MechanicalReplayRuntime {
        store: Arc::clone(&reopened),
        subscriptions: SubscriptionHub::new(64),
        last_published_seq: Arc::new(AsyncMutex::new(None)),
        activity: BrokerActivity::new(),
        workers: ManagedWorkers::default(),
        drain_started_tx,
        mode: Arc::new(RwLock::new(DaemonMode::Ready)),
        stream_id: daemon.stream_id,
    };
    DriverTestBench {
        dir,
        caller,
        project,
        mission,
        pool,
        scope_hash,
        runtime,
        next_seq,
    }
}

fn fiab_1266_run_with_deliveries(
    label: &str,
    body: &Value,
    inputs: Option<serde_json::Map<String, Value>>,
    max_step_activations: u64,
    deliveries: Vec<Value>,
) -> (String, usize, u64) {
    let dir = local_test_dir(label).unwrap();
    let cfg = StoreConfig::new(dir.path());
    let mut bench = DriverTestBench::new_with_definition(
        dir,
        cfg,
        Some(fiab_1266_workflow(body, max_step_activations)),
    );
    let run_id = RunId::from_u128(0xF1AB_1266_0001);
    bench.create_and_start_run_with_inputs(run_id, inputs);
    let mut pending = deliveries.into_iter();
    let (tx, _rx) = mpsc::channel(32);

    loop {
        let (worker_id, active) = bench.admit_worker(run_id);
        bench
            .runtime
            .store
            .start_mechanical_replay_worker(
                worker_id,
                active.reservation_id,
                active.lease_id,
                active.fence,
            )
            .unwrap();
        let state = bench
            .runtime
            .store
            .inspect_mechanical_replay_state(run_id)
            .unwrap();
        let outcome = run_blocking_ast_replay(&bench.runtime, &state, &active, &tx);
        match outcome {
            BlockingReplayOutcome::Completed { .. } => {
                bench
                    .runtime
                    .store
                    .complete_mechanical_replay_run(
                        run_id,
                        worker_id,
                        active.reservation_id,
                        active.lease_id,
                        active.fence,
                    )
                    .unwrap();
                break;
            }
            BlockingReplayOutcome::NeedEvidence {
                node_id,
                node_kind,
                activation_scope,
                reason,
            } => {
                bench
                    .runtime
                    .store
                    .suspend_mechanical_replay_for_evidence(
                        unleash_store::SuspendReplayForEvidenceRequest {
                            run_id,
                            replay_worker_id: worker_id,
                            reservation_id: active.reservation_id,
                            lease_id: active.lease_id,
                            fence: active.fence,
                            node_id,
                            node_kind: node_kind.to_owned(),
                            activation_scope,
                            reason,
                        },
                    )
                    .unwrap();
                let Some(facts) = pending.next() else {
                    break;
                };
                bench = fiab_1266_reopen_bench(bench);
                let blocked = bench
                    .runtime
                    .store
                    .inspect_mechanical_replay_state(run_id)
                    .unwrap();
                let epoch = bench.runtime.store.daemon_state().unwrap().daemon_epoch;
                bench
                    .runtime
                    .store
                    .resolve_mechanical_replay_need_evidence(
                        run_id,
                        blocked.definition_hash,
                        epoch,
                        facts.as_object().unwrap().clone(),
                    )
                    .unwrap();
            }
            BlockingReplayOutcome::Failed { code, message } => {
                bench
                    .runtime
                    .store
                    .fail_or_block_mechanical_replay_run(
                        run_id,
                        worker_id,
                        Some((active.reservation_id, active.lease_id, active.fence)),
                        &code,
                        &message,
                        false,
                    )
                    .unwrap();
                break;
            }
            _ => panic!("issue inattendue FIAB-1266"),
        }
    }

    bench = fiab_1266_reopen_bench(bench);
    let final_state = bench
        .runtime
        .store
        .inspect_mechanical_replay_state(run_id)
        .unwrap();
    let snap = bench
        .runtime
        .store
        .get_run_snapshot(run_id, final_state.project_id, None)
        .unwrap()
        .value;
    (
        snap.state,
        snap.replay_actions.len(),
        final_state.step_activations_used,
    )
}

#[test]
fn fiab_1266_durable_ledger_counts_intermediate_blocks_once_across_suspensions_and_loops() {
    // 1. Séquence simple : 1 (seq) + 2 (actions a, b) = 3 activations.
    let (plain_state, plain_actions, plain_used) = fiab_1266_run_with_deliveries(
        "m241-fiab1266-plain",
        &json!({
            "id": "seq",
            "kind": "sequence",
            "steps": [fiab_1266_action("a"), fiab_1266_action("b")]
        }),
        None,
        30,
        vec![],
    );
    assert_eq!(plain_state, "succeeded");
    assert_eq!(plain_actions, 2);
    assert_eq!(plain_used, 3);

    // 2. Séquence + deux choix + deux actions avec suspensions multiples et réouvertures SQLite :
    // 1 (seq) + 1 (premier) + 1 (observe-premier) + 1 (second) + 1 (observe-second) = 5 activations.
    // Un choix suspendu puis réévalué ne doit jamais être débité deux fois ; la branche `otherwise`
    // non prise ne consomme aucune activation.
    let choices_body = json!({
        "id": "seq",
        "kind": "sequence",
        "steps": [
            fiab_1266_choice("premier", "/facts/lot/pret"),
            fiab_1266_choice("second", "/facts/lot/termine")
        ]
    });
    let (choices_state, choices_actions, choices_used) = fiab_1266_run_with_deliveries(
        "m241-fiab1266-choices-multi-suspend",
        &choices_body,
        None,
        30,
        vec![
            json!({"lot": {"pret": true}}),
            json!({"lot": {"termine": true}}),
        ],
    );
    assert_eq!(choices_state, "succeeded");
    assert_eq!(choices_actions, 2);
    assert_eq!(
        choices_used, 5,
        "FIAB-1266: les deux choix traversés doivent être débités une fois chacun (total 5)"
    );

    // 3. Boucle `for_each` vide dans une séquence : 1 (seq) + 1 (empty_loop) = 2 activations.
    let empty_loop_inputs = json!({"rows": []}).as_object().cloned();
    let (empty_state, empty_actions, empty_used) = fiab_1266_run_with_deliveries(
        "m241-fiab1266-empty-loop",
        &json!({
            "id": "seq",
            "kind": "sequence",
            "steps": [{
                "id": "empty_loop",
                "kind": "for_each",
                "items": {"source": "path", "path": "/input/rows"},
                "max_items": 5,
                "batch_size": 1,
                "body": fiab_1266_action("never_called")
            }]
        }),
        empty_loop_inputs,
        10,
        vec![],
    );
    assert_eq!(empty_state, "succeeded");
    assert_eq!(empty_actions, 0);
    assert_eq!(
        empty_used, 2,
        "FIAB-1266: une boucle for_each vide dans une séquence doit consommer 1 (seq) + 1 (for_each) = 2"
    );

    // 4. Passages successifs dans un même bloc `choice` sur deux éléments d'une boucle `for_each` :
    // 1 (seq) + 1 (items_loop) + 2 (branch_pick itérations [0] et [1]) + 2 (observe-branch_pick) = 6.
    let loop_inputs = json!({"rows": [1, 2]}).as_object().cloned();
    let (iter_state, iter_actions, iter_used) = fiab_1266_run_with_deliveries(
        "m241-fiab1266-iter-blocks",
        &json!({
            "id": "seq",
            "kind": "sequence",
            "steps": [{
                "id": "items_loop",
                "kind": "for_each",
                "items": {"source": "path", "path": "/input/rows"},
                "max_items": 5,
                "batch_size": 1,
                "body": fiab_1266_choice("branch_pick", "/facts/lot/pret")
            }]
        }),
        loop_inputs,
        20,
        vec![json!({"lot": {"pret": true}})],
    );
    assert_eq!(iter_state, "succeeded");
    assert_eq!(iter_actions, 2);
    assert_eq!(
        iter_used, 6,
        "FIAB-1266: deux itérations distinctes du même bloc choice doivent chacune débiter 1 activation (total 6)"
    );

    // 5. Contrôle atomique du plafond : si le budget ne couvre que 4 activations (pour 5 nécessaires),
    // l'entrée dans le second choix ou la seconde action échoue sur épuisement de budget.
    let (cap_state, _cap_actions, cap_used) = fiab_1266_run_with_deliveries(
        "m241-fiab1266-budget-cap",
        &choices_body,
        None,
        4,
        vec![json!({"lot": {"pret": true, "termine": true}})],
    );
    assert_eq!(cap_state, "failed");
    assert_eq!(cap_used, 4);
}

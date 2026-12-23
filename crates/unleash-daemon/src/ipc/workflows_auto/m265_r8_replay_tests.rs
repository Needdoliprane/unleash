// SPDX-License-Identifier: Apache-2.0
// Témoins de régression M265 (`185-R8`) :
// - `FIAB-1433` (P1) : une boucle `for_each` sous `repeat` ne laisse aucun curseur fantôme sur son
//   identifiant nu de définition et se clôt en succès avec son unique clé d'activation.
// - `FIAB-1434` (P2) : à la reprise d'une boucle `for_each`, chaque résumé de lot retrouve sa propre
//   référence `item_results_ref` (via `confirmed_item_refs`) et sa page exacte d'éléments.
// - `FIAB-1435` (P1) : une observation locale `demo.data.observe` dans `after_batch` publie
//   `{"mutation_count": 0}` et reste lisible par un `choice` aval, y compris après réouverture.

fn m265_rows(count: usize) -> serde_json::Map<String, Value> {
    let items: Vec<Value> = (0..count)
        .map(|i| json!({"index": i, "amount": (i + 1) * 10 + i * 4}))
        .collect();
    let mut map = serde_json::Map::new();
    let _ = map.insert("rows".to_owned(), Value::Array(items));
    map
}

fn m265_run_worker_once(
    bench: &DriverTestBench,
    run_id: RunId,
) -> (
    ReplayWorkerId,
    unleash_store::ActiveMechanicalReservation,
    BlockingReplayOutcome,
) {
    let (tx, _rx) = mpsc::channel(32);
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
    (worker_id, active, outcome)
}

fn m265_resolve_and_reopen(bench: DriverTestBench, run_id: RunId, facts: &Value) -> DriverTestBench {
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
    let bench = fiab_1266_reopen_bench(bench);
    let _ = bench
        .runtime
        .store
        .recover_or_requeue_mechanical_worker(run_id)
        .unwrap();
    bench
}

#[test]
fn fiab_1433_for_each_inside_repeat_closes_without_phantom_definition_cursor() {
    let body = json!({
        "id": "tour",
        "kind": "repeat",
        "max_iterations": 2,
        "until": {"op": "exists", "path": "/results/lignes/outputs/item_count"},
        "body": {
            "id": "lignes",
            "kind": "for_each",
            "items": {"source": "path", "path": "/input/rows"},
            "max_items": 10,
            "batch_size": 2,
            "body": m250_action("observe_ligne")
        }
    });
    let dir = local_test_dir("m265-fiab1433-repeat-foreach").unwrap();
    let cfg = StoreConfig::new(dir.path());
    let mut bench = DriverTestBench::new_with_definition(dir, cfg, Some(m250_workflow(&body, 100)));
    let run_id = RunId::from_u128(0xF1AB_1433_0001);
    bench.create_and_start_run_with_inputs(run_id, Some(m265_rows(5)));

    let (worker_id, active, outcome) = m265_run_worker_once(&bench, run_id);
    let BlockingReplayOutcome::Completed {
        visited_loops,
        stopped_loops,
        body_results,
        done,
        detail,
    } = outcome
    else {
        panic!("FIAB-1433: la boucle for_each sous repeat doit aboutir sans suspension");
    };
    assert_eq!(done, GuardTruth::True, "FIAB-1433: la garde finale doit réussir");
    assert_eq!(
        visited_loops.len(),
        1,
        "FIAB-1433: seule la clé d'activation réelle doit être visitée, reçu {visited_loops:?}"
    );
    assert!(
        !visited_loops.iter().any(|k| k == "lignes"),
        "FIAB-1433: l'identifiant nu `lignes` ne doit pas être inséré ({visited_loops:?})"
    );

    bench
        .runtime
        .store
        .complete_mechanical_replay_run_with_options(
            run_id,
            worker_id,
            active.reservation_id,
            active.lease_id,
            active.fence,
            CompleteMechanicalReplayOptions {
                done,
                detail,
                skipped_loop: false,
                visited_loops: Some(visited_loops),
                stopped_loops,
                body_results,
            },
        )
        .unwrap();

    let reopened = fiab_1266_reopen_bench(bench);
    let final_st = reopened
        .runtime
        .store
        .inspect_mechanical_replay_state(run_id)
        .unwrap();
    assert_eq!(final_st.run_state, "succeeded");
    assert_eq!(final_st.actions.len(), 5);
    assert_eq!(final_st.cursors.len(), 1);
    let cursor = final_st.cursors.first().unwrap();
    assert_eq!(cursor.next_index, 5);
    assert_eq!(cursor.item_count, 5);
    assert_ne!(cursor.loop_id, "lignes");
}

#[test]
fn fiab_1434_confirmed_item_refs_preserve_each_batch_page_across_reopen() {
    let body = json!({
        "id": "racine",
        "kind": "sequence",
        "steps": [
            {
                "id": "lignes",
                "kind": "for_each",
                "items": {"source": "path", "path": "/input/rows"},
                "max_items": 10,
                "batch_size": 2,
                "body": m250_action("observe_ligne"),
                "after_batch": m250_action("observe_lot")
            },
            m250_branch("suite", "/facts/ok")
        ]
    });
    let dir = local_test_dir("m265-fiab1434-batch-refs").unwrap();
    let cfg = StoreConfig::new(dir.path());
    let mut bench = DriverTestBench::new_with_definition(dir, cfg, Some(m250_workflow(&body, 100)));
    let run_id = RunId::from_u128(0xF1AB_1434_0001);
    bench.create_and_start_run_with_inputs(run_id, Some(m265_rows(5)));

    let (worker_id, active, outcome1) = m265_run_worker_once(&bench, run_id);
    let BlockingReplayOutcome::NeedEvidence {
        node_id,
        node_kind,
        activation_scope,
        reason,
    } = outcome1
    else {
        panic!("FIAB-1434: suspension attendue sur `suite` après clôture de la boucle");
    };
    bench
        .runtime
        .store
        .suspend_mechanical_replay_for_evidence(SuspendReplayForEvidenceRequest {
            run_id,
            replay_worker_id: worker_id,
            reservation_id: active.reservation_id,
            lease_id: active.lease_id,
            fence: active.fence,
            node_id,
            node_kind: node_kind.to_owned(),
            activation_scope,
            reason,
        })
        .unwrap();

    let bench = fiab_1266_reopen_bench(bench);
    let st_reopened = bench
        .runtime
        .store
        .inspect_mechanical_replay_state(run_id)
        .unwrap();
    let refs = bench
        .runtime
        .store
        .confirmed_item_refs(run_id, st_reopened.step_id, "lignes")
        .unwrap();
    assert_eq!(refs.len(), 5);
    assert_ne!(refs.get(&1), refs.get(&3));
    assert_ne!(refs.get(&3), refs.get(&4));

    let bench = m265_resolve_and_reopen(bench, run_id, &json!({"ok": true}));
    let (tx, _rx) = mpsc::channel(32);
    let (worker_id2, active2) = bench.admit_worker(run_id);
    bench
        .runtime
        .store
        .start_mechanical_replay_worker(
            worker_id2,
            active2.reservation_id,
            active2.lease_id,
            active2.fence,
        )
        .unwrap();
    let st2 = bench
        .runtime
        .store
        .inspect_mechanical_replay_state(run_id)
        .unwrap();
    let def = ast::decode(&serde_json::to_vec(&st2.workflow_json).unwrap()).unwrap();
    let items = build_items_for_replay(&bench.runtime.store, &st2, &def).unwrap();
    let mut barrier = rebuild_effect_barrier(&st2, &def);
    let mut port = DurableReplayPort::new(&bench.runtime, &st2, &active2, &def, &tx);
    let mut null_port = NullModelPort;
    let mut gate = ModelDispatchGate::forbidden(&mut null_port);
    let budget = ReplayExecutionBudget {
        max_items: 10_000,
        max_bytes: 10 * 1024 * 1024,
        max_steps: def.budget().max_step_activations().get(),
        max_concurrent_workers: 1,
    };
    let exec_ctx = ReplayExecutionContext {
        pinned_inputs: st2.pinned_inputs.as_ref(),
        admitted_facts: Some(&st2.admitted_facts),
        automation_data_revision_ref: None,
        automation_data_digest: None,
        has_automation_rows: false,
    };
    let exec_res = execute_mechanical_replay_with_context(
        &def,
        &items,
        &exec_ctx,
        &budget,
        &mut port,
        &mut gate,
        &mut barrier,
        &builtin_replay_capabilities(),
    )
    .expect("FIAB-1434: la reprise après preuve doit achever le run");
    assert_eq!(exec_res.batches.len(), 3);

    for (batch, (start, end, closing_item, expected_indices)) in exec_res.batches.iter().zip([
        (0_usize, 2_usize, 1_u64, &[0_u64, 1][..]),
        (2, 4, 3, &[2, 3][..]),
        (4, 5, 4, &[4][..]),
    ]) {
        assert_eq!((batch.start_index, batch.end_exclusive), (start, end));
        let batch_ref = batch
            .item_results_ref
            .as_deref()
            .expect("FIAB-1434: item_results_ref requis sur chaque résumé de lot");
        assert_eq!(Some(batch_ref), refs.get(&closing_item).map(String::as_str));
        let page = bench
            .runtime
            .store
            .read_for_each_item_results_page(run_id, batch_ref, 0, 10)
            .unwrap();
        let observed: Vec<u64> = page
            .items
            .iter()
            .filter_map(|item| item.get("item_index").and_then(Value::as_u64))
            .collect();
        assert_eq!(observed, expected_indices);
    }

    let BlockingReplayOutcome::Completed {
        visited_loops,
        stopped_loops,
        body_results,
        done,
        detail,
    } = map_replay_outcome(Ok(exec_res), &port)
    else {
        panic!("FIAB-1434: outcome Completed attendu");
    };

    bench
        .runtime
        .store
        .complete_mechanical_replay_run_with_options(
            run_id,
            worker_id2,
            active2.reservation_id,
            active2.lease_id,
            active2.fence,
            CompleteMechanicalReplayOptions {
                done,
                detail,
                skipped_loop: false,
                visited_loops: Some(visited_loops),
                stopped_loops,
                body_results,
            },
        )
        .unwrap();
    assert_eq!(
        bench
            .runtime
            .store
            .inspect_mechanical_replay_state(run_id)
            .unwrap()
            .run_state,
        "succeeded"
    );
}

#[test]
fn fiab_1435_after_batch_demo_data_observe_publishes_outputs_for_following_branch() {
    let body = json!({
        "id": "racine",
        "kind": "sequence",
        "steps": [
            {
                "id": "lignes",
                "kind": "for_each",
                "items": {"source": "path", "path": "/input/rows"},
                "max_items": 10,
                "batch_size": 2,
                "body": m250_action("observe_ligne"),
                "after_batch": {
                    "id": "fin_lot",
                    "kind": "sequence",
                    "steps": [
                        m250_action("mesure_lot"),
                        {
                            "id": "verifie_lot",
                            "kind": "choice",
                            "cases": [{
                                "when": {
                                    "op": "eq",
                                    "path": "/results/mesure_lot/outputs/mutation_count",
                                    "value": 0
                                },
                                "then": m250_action("valide_lot")
                            }],
                            "otherwise": m250_stop("echec_lot")
                        }
                    ]
                }
            },
            m250_branch("suite", "/facts/suite")
        ]
    });
    let dir = local_test_dir("m265-fiab1435-after-batch-observe").unwrap();
    let cfg = StoreConfig::new(dir.path());
    let mut bench = DriverTestBench::new_with_definition(dir, cfg, Some(m250_workflow(&body, 100)));
    let run_id = RunId::from_u128(0xF1AB_1435_0001);
    bench.create_and_start_run_with_inputs(run_id, Some(m265_rows(3)));

    let (worker_id, active, outcome1) = m265_run_worker_once(&bench, run_id);
    let BlockingReplayOutcome::NeedEvidence {
        node_id,
        node_kind,
        activation_scope,
        reason,
    } = outcome1
    else {
        panic!("FIAB-1435: doit atteindre `suite` après validation des deux lots");
    };
    assert_eq!(node_id, "suite");
    bench
        .runtime
        .store
        .suspend_mechanical_replay_for_evidence(SuspendReplayForEvidenceRequest {
            run_id,
            replay_worker_id: worker_id,
            reservation_id: active.reservation_id,
            lease_id: active.lease_id,
            fence: active.fence,
            node_id,
            node_kind: node_kind.to_owned(),
            activation_scope,
            reason,
        })
        .unwrap();

    let bench = fiab_1266_reopen_bench(bench);
    let mid_st = bench
        .runtime
        .store
        .inspect_mechanical_replay_state(run_id)
        .unwrap();
    let observe_batch_actions: Vec<_> = mid_st
        .actions
        .iter()
        .filter(|a| {
            a.provider_idempotency_key
                .as_deref()
                .is_some_and(|k| k.contains(":mesure_lot:"))
        })
        .collect();
    assert_eq!(observe_batch_actions.len(), 2);
    for act in observe_batch_actions {
        assert_eq!(act.state, "observed_success");
        assert_eq!(act.outputs, Some(json!({"mutation_count": 0})));
    }
    assert_eq!(mid_st.actions.len(), 7);

    let bench = m265_resolve_and_reopen(bench, run_id, &json!({"suite": true}));
    let (worker_id2, active2, outcome2) = m265_run_worker_once(&bench, run_id);
    let BlockingReplayOutcome::Completed {
        visited_loops,
        stopped_loops,
        body_results,
        done,
        detail,
    } = outcome2
    else {
        panic!("FIAB-1435: la reprise après réouverture doit terminer le run");
    };
    bench
        .runtime
        .store
        .complete_mechanical_replay_run_with_options(
            run_id,
            worker_id2,
            active2.reservation_id,
            active2.lease_id,
            active2.fence,
            CompleteMechanicalReplayOptions {
                done,
                detail,
                skipped_loop: false,
                visited_loops: Some(visited_loops),
                stopped_loops,
                body_results,
            },
        )
        .unwrap();
    let final_st = bench
        .runtime
        .store
        .inspect_mechanical_replay_state(run_id)
        .unwrap();
    assert_eq!(final_st.run_state, "succeeded");
    assert_eq!(final_st.actions.len(), 8);
}

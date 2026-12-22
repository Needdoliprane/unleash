// SPDX-License-Identifier: Apache-2.0
// Témoins de régression M250 (`185-R7` + contre-audits R8 `jointures8` & R9 `choix9/bornes.rs`) :
// - `FIAB-1391` (P1) : décision durable de jointure `parallel` (`ParallelJoinCommitted`) empêchant
//   toute réactivation de branche écartée par preuve tardive, révision de `/facts/approuve`, ou
//   historiques autrement indiscernables (victoire par boucle `for_each` vide vs choix échoué),
//   tout en laissant résoluble une jointure encore ouverte (`r7_08_unfinished_join`).
// - `FIAB-1392` (`PLAN_SANS_DIFF`, P1) : clôture réussie d'une jointure `any_success`/`quorum`
//   lorsqu'une branche perdante arrête explicitement une boucle `for_each` (`STOP`) à 0 ou 1 sur 2
//   sans jamais avancer son curseur, tout en rejetant un seuil impossible ou un curseur réellement
//   inachevé hors branche arrêtée, y compris avec interruption/réouverture entre les éléments.

fn m250_action(id: &str) -> Value {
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

fn m250_stop(id: &str) -> Value {
    json!({
        "id": id,
        "kind": "fail",
        "code": "STOP",
        "message": "arrêt explicite"
    })
}

fn m250_branch(name: &str, path: &str) -> Value {
    json!({
        "id": name,
        "kind": "choice",
        "cases": [{
            "when": {"op": "eq", "path": path, "value": true},
            "then": m250_action(&format!("observe-{name}"))
        }],
        "otherwise": m250_stop(&format!("stop-{name}"))
    })
}

fn m250_par(branches: &[Value], k: usize) -> Value {
    if k == 1 {
        json!({"id": "racine", "kind": "parallel", "join": "any_success", "branches": branches})
    } else {
        json!({
            "id": "racine",
            "kind": "parallel",
            "join": "quorum",
            "required_successes": k,
            "branches": branches
        })
    }
}

fn m250_workflow(body: &Value, max_acts: u64) -> Value {
    let root_id = body.get("id").and_then(Value::as_str).unwrap_or("racine");
    json!({
        "schema_version": "unleash.workflow.v1.2",
        "workflow_id": "wf.m250.r7",
        "version": 1,
        "name": "Témoin M250 R7",
        "description": "Validation durable FIAB-1391 et FIAB-1392.",
        "model_policy": "forbidden",
        "bindings": {},
        "budget": {
            "max_duration_seconds": 120,
            "max_step_activations": max_acts,
            "max_llm_calls": 0,
            "max_output_tokens": 0,
            "max_cost_microusd": 0,
            "max_agent_executions": 0,
            "max_concurrent_action_executions": 1
        },
        "body": body,
        "completion": {
            "success_when": {"op": "exists", "path": format!("/results/{root_id}/status")}
        }
    })
}

fn m250_snapshot_replay_inputs(ready: &MechanicalReplayState) -> Value {
    let keys: BTreeMap<String, Value> = ready
        .actions
        .iter()
        .filter_map(|a| {
            Some((
                a.provider_idempotency_key.clone()?,
                json!([a.state, a.outputs]),
            ))
        })
        .collect();
    json!({
        "definition": ready.workflow_json,
        "entrees": ready.pinned_inputs,
        "faits": ready.admitted_facts,
        "actions": keys,
    })
}

type M250CursorRow = (String, i64, i64, bool);

fn m250_run_to_end(
    label: &str,
    body: &Value,
    inputs: Option<serde_json::Map<String, Value>>,
    deliveries: Vec<Value>,
) -> (String, Vec<String>, Vec<M250CursorRow>, Value) {
    let dir = local_test_dir(label).unwrap();
    let cfg = StoreConfig::new(dir.path());
    let mut bench = DriverTestBench::new_with_definition(dir, cfg, Some(m250_workflow(body, 100)));
    let run_id = RunId::from_u128(0xF1AB_1391_0001);
    bench.create_and_start_run_with_inputs(run_id, inputs);
    let mut pending = deliveries.into_iter();
    let (tx, _rx) = mpsc::channel(32);
    let mut snapshot_before_last = Value::Null;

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
        match run_blocking_ast_replay(&bench.runtime, &state, &active, &tx) {
            BlockingReplayOutcome::Completed {
                visited_loops,
                stopped_loops,
                body_results,
                done,
                detail,
            } => {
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
                bench = fiab_1266_reopen_bench(bench);
                let _ = bench
                    .runtime
                    .store
                    .recover_or_requeue_mechanical_worker(run_id)
                    .unwrap();
                let ready = bench
                    .runtime
                    .store
                    .inspect_mechanical_replay_state(run_id)
                    .unwrap();
                snapshot_before_last = m250_snapshot_replay_inputs(&ready);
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
            _ => panic!("issue inattendue M250"),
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
    let action_nodes: Vec<String> = final_state
        .actions
        .iter()
        .filter_map(|a| {
            a.provider_idempotency_key
                .as_deref()
                .and_then(|k| k.split(':').nth(1))
                .map(str::to_owned)
        })
        .collect();
    let cursors: Vec<(String, i64, i64, bool)> = snap
        .for_each_cursors
        .iter()
        .map(|c| {
            (
                c.loop_id.clone(),
                c.next_index,
                c.item_count,
                c.item_results_ref.is_some(),
            )
        })
        .collect();
    (snap.state, action_nodes, cursors, snapshot_before_last)
}

fn m250_build_bornes_body(zero: bool, reverse: bool) -> Value {
    let mut decision = m250_branch("decision", "/facts/approuve");
    if zero && let Some(then_slot) = decision.pointer_mut("/cases/0/then") {
        *then_slot = json!({
            "id": "vide",
            "kind": "for_each",
            "items": {"source": "path", "path": "/input/lignes"},
            "max_items": 1,
            "batch_size": 1,
            "body": m250_action("detail")
        });
    }
    let mut arms = vec![
        m250_branch("retard", "/facts/livraison"),
        json!({"id": "etapes", "kind": "sequence", "steps": [m250_action("debut"), decision]}),
    ];
    if reverse {
        arms.reverse();
    }
    json!({
        "id": "programme",
        "kind": "sequence",
        "steps": [
            m250_branch("ouverture", "/facts/ouverte"),
            m250_par(&arms, 1),
            m250_branch("utile", "/facts/livraison")
        ]
    })
}

fn m250_assert_fiab_1391_r7_and_open_join() {
    for k in [1_usize, 2] {
        for fact in [false, true] {
            let mut branches = vec![m250_branch("attente", "/facts/ok"), m250_action("secours")];
            if k == 2 {
                branches.insert(0, m250_action("controle"));
            }
            let mut follow = m250_branch("suite", "/facts/ok");
            if let Some(obj) = follow.as_object_mut() {
                let _ = obj.insert(String::from("otherwise"), m250_action("suite-non"));
            }
            let body = json!({
                "id": "seq",
                "kind": "sequence",
                "steps": [m250_par(&branches, k), follow]
            });
            let (state, actions, _, _) = m250_run_to_end(
                &format!("m250-fiab1391-r7-{k}-{fact}"),
                &body,
                Some(serde_json::Map::new()),
                vec![json!({"ok": fact})],
            );
            assert_eq!(state, "succeeded");
            let mut expected = Vec::new();
            if k == 2 {
                expected.push(String::from("controle"));
            }
            expected.push(String::from("secours"));
            expected.push(String::from(if fact { "observe-suite" } else { "suite-non" }));
            assert_eq!(
                actions, expected,
                "FIAB-1391: jointure k={k} fact={fact} ne doit jamais réactiver observe-attente"
            );
        }
    }

    let (open_state, open_actions, _, _) = m250_run_to_end(
        "m250-fiab1391-unfinished",
        &m250_par(
            &[m250_branch("attente", "/facts/ok"), m250_stop("impossible")],
            1,
        ),
        Some(serde_json::Map::new()),
        vec![json!({"ok": true})],
    );
    assert_eq!(open_state, "succeeded");
    assert_eq!(open_actions, vec!["observe-attente"]);
}

#[test]
fn fiab_1391_committed_parallel_join_survives_late_evidence_revised_facts_and_empty_loop_histories()
{
    m250_assert_fiab_1391_r7_and_open_join();

    // R9 `bornes.rs` — `j9_limit_two_histories` : deux historiques aux entrées de rejeu identiques.
    let empty_inputs = json!({"lignes": []}).as_object().cloned();
    let bornes_zero_body = m250_build_bornes_body(true, false);
    let (state_a, actions_a, cursors_a, inputs_a) = m250_run_to_end(
        "m250-fiab1391-bornes-hist-a",
        &bornes_zero_body,
        empty_inputs.clone(),
        vec![
            json!({"ouverte": true, "approuve": true}),
            json!({"approuve": false, "livraison": true}),
        ],
    );
    let (state_b, actions_b, cursors_b, inputs_b) = m250_run_to_end(
        "m250-fiab1391-bornes-hist-b",
        &bornes_zero_body,
        empty_inputs.clone(),
        vec![
            json!({"ouverte": true, "approuve": false}),
            json!({"approuve": false, "livraison": true}),
        ],
    );
    assert_eq!(state_a, "succeeded");
    assert_eq!(state_b, "succeeded");
    assert_eq!(cursors_a, vec![(String::from("vide"), 0, 0, true)]);
    assert!(cursors_b.is_empty());
    assert_eq!(
        inputs_a, inputs_b,
        "FIAB-1391 bornes: même définition, mêmes entrées, mêmes faits courants et mêmes actions"
    );
    assert_eq!(
        actions_a,
        vec!["observe-ouverture", "debut", "observe-utile"],
        "FIAB-1391 bornes: victoire sans action terminale (for_each vide) ne réactive pas observe-retard"
    );
    assert_eq!(
        actions_b,
        vec!["observe-ouverture", "debut", "observe-retard", "observe-utile"],
        "FIAB-1391 bornes: jointure non encore gagnée doit exécuter observe-retard"
    );

    // R9 `bornes.rs` — `j9_limit_changed_facts` : révision ultérieure de `/facts/approuve`.
    for reverse in [false, true] {
        for verdict in [true, false] {
            let body = m250_build_bornes_body(false, reverse);
            let (state, actions, _, _) = m250_run_to_end(
                &format!("m250-fiab1391-bornes-changed-{reverse}-{verdict}"),
                &body,
                empty_inputs.clone(),
                vec![
                    json!({"ouverte": true, "approuve": true}),
                    json!({"approuve": verdict, "livraison": true}),
                ],
            );
            assert_eq!(state, "succeeded");
            assert_eq!(
                actions,
                vec![
                    "observe-ouverture",
                    "debut",
                    "observe-decision",
                    "observe-utile"
                ],
                "FIAB-1391 bornes: reverse={reverse} verdict={verdict} ne révoque jamais la victoire acquise"
            );
        }
    }
}

fn m250_partial_loop_node() -> Value {
    json!({
        "id": "lignes",
        "kind": "for_each",
        "items": {"source": "path", "path": "/input/donnees"},
        "max_items": 2,
        "batch_size": 1,
        "body": {
            "id": "choix",
            "kind": "choice",
            "cases": [{
                "when": {"op": "eq", "path": "/items/lignes/value/ok", "value": true},
                "then": m250_action("traite")
            }],
            "otherwise": m250_stop("refus")
        }
    })
}

fn m250_assert_fiab_1392_nominal_six_cases() {
    for k in [1_usize, 2] {
        for bad in [None, Some(0_usize), Some(1)] {
            let mut branches = vec![m250_partial_loop_node(), m250_action("secours")];
            if k == 2 {
                branches.push(m250_action("suite"));
            }
            let body = m250_par(&branches, k);
            let inputs = json!({
                "donnees": (0..2_usize).map(|i| json!({"ok": Some(i) != bad})).collect::<Vec<_>>()
            })
            .as_object()
            .cloned();
            let (state, _actions, cursors, _) = m250_run_to_end(
                &format!("m250-fiab1392-k{k}-{bad:?}"),
                &body,
                inputs,
                vec![],
            );
            assert_eq!(
                state, "succeeded",
                "FIAB-1392: seuil={k} bad={bad:?} doit réussir avec branche perdante arrêtée"
            );
            let expected_next = i64::try_from(bad.unwrap_or(2)).unwrap();
            let cursor = cursors.first().unwrap();
            assert_eq!(cursors.len(), 1);
            assert_eq!(cursor.0, "lignes");
            assert_eq!(
                cursor.1, expected_next,
                "FIAB-1392: next_index ne doit jamais être avancé artificiellement"
            );
            assert_eq!(cursor.2, 2);
            if expected_next > 0 {
                assert!(cursor.3);
            }
        }
    }
}

#[test]
fn fiab_1392_losing_branch_stopped_loop_allows_join_completion_while_rejecting_incomplete_active_loops()
{
    m250_assert_fiab_1392_nominal_six_cases();

    // Seuil impossible : le run échoue.
    let impossible_body = m250_par(&[m250_partial_loop_node(), m250_action("secours")], 2);
    let (imp_state, _, _, _) = m250_run_to_end(
        "m250-fiab1392-impossible-threshold",
        &impossible_body,
        json!({"donnees": [{"ok": true}, {"ok": false}]})
            .as_object()
            .cloned(),
        vec![],
    );
    assert_eq!(imp_state, "failed");

    // Curseur réellement actif / inachevé sans branche perdante arrêtée : toujours refusé.
    let dir = local_test_dir("m250-fiab1392-active-incomplete-rejected").unwrap();
    let cfg = StoreConfig::new(dir.path());
    let active_body = json!({
        "id": "lignes",
        "kind": "for_each",
        "items": {"source": "path", "path": "/input/donnees"},
        "max_items": 2,
        "batch_size": 1,
        "body": m250_action("traite")
    });
    let mut bench =
        DriverTestBench::new_with_definition(dir, cfg, Some(m250_workflow(&active_body, 30)));
    let run_id = RunId::from_u128(0xF1AB_1392_0002);
    bench.create_and_start_run_with_inputs(
        run_id,
        json!({"donnees": [{"ok": true}, {"ok": true}]})
            .as_object()
            .cloned(),
    );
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
    let err = bench
        .runtime
        .store
        .complete_mechanical_replay_run_with_options(
            run_id,
            worker_id,
            active.reservation_id,
            active.lease_id,
            active.fence,
            CompleteMechanicalReplayOptions {
                done: GuardTruth::True,
                detail: None,
                skipped_loop: false,
                visited_loops: Some(vec![String::from("lignes")]),
                stopped_loops: Vec::new(),
                body_results: None,
            },
        )
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("curseur for_each `lignes` n'est pas terminé")
    );

    // Interruption/réouverture entre item 0 réussi et STOP sur item 1.
    let body_interrupt = json!({
        "id": "seq",
        "kind": "sequence",
        "steps": [
            m250_par(
                &[
                    json!({
                        "id": "lignes",
                        "kind": "for_each",
                        "items": {"source": "path", "path": "/input/donnees"},
                        "max_items": 2,
                        "batch_size": 1,
                        "body": {
                            "id": "etape_item",
                            "kind": "choice",
                            "cases": [{
                                "when": {"op": "eq", "path": "/items/lignes/value/step", "value": 0},
                                "then": m250_action("traite")
                            }],
                            "otherwise": {
                                "id": "verif_second",
                                "kind": "choice",
                                "cases": [{
                                    "when": {"op": "eq", "path": "/facts/continuer", "value": true},
                                    "then": m250_action("jamais")
                                }],
                                "otherwise": m250_stop("refus_second")
                            }
                        }
                    }),
                    m250_action("secours")
                ],
                1,
            ),
            m250_branch("suite", "/facts/clore")
        ]
    });
    let (int_state, _, int_cursors, _) = m250_run_to_end(
        "m250-fiab1392-interrupt-between-item0-and-stop",
        &body_interrupt,
        json!({"donnees": [{"step": 0}, {"step": 1}]})
            .as_object()
            .cloned(),
        vec![json!({"continuer": false, "clore": true})],
    );
    assert_eq!(int_state, "succeeded");
    let int_cursor = int_cursors.first().unwrap();
    assert_eq!(int_cursor.0, "lignes");
    assert_eq!(int_cursor.1, 1);
    assert_eq!(int_cursor.2, 2);
    assert!(int_cursor.3);

    // Boucle perdante arrêtée à index=0 (next_index=0, revision=1, item_results_ref=None) suivie
    // d'une suspension aval NeedEvidence + réouverture SQLite : le curseur arrêté n'est jamais
    // purgé à tort et la clôture réussit avec next_index=0 conservé.
    let body_stop_zero_downstream = json!({
        "id": "seq",
        "kind": "sequence",
        "steps": [
            m250_par(&[m250_partial_loop_node(), m250_action("secours")], 1),
            m250_branch("suite", "/facts/clore")
        ]
    });
    let (z_state, z_actions, z_cursors, _) = m250_run_to_end(
        "m250-fiab1392-stop-zero-downstream-suspend",
        &body_stop_zero_downstream,
        json!({"donnees": [{"ok": false}, {"ok": true}]})
            .as_object()
            .cloned(),
        vec![json!({"clore": true})],
    );
    assert_eq!(z_state, "succeeded");
    assert_eq!(z_actions, vec!["secours", "observe-suite"]);
    assert_eq!(z_cursors, vec![(String::from("lignes"), 0, 2, false)]);
}

#[test]
fn fiab_1394_end_to_end_body_closed_composite_results_resolve_final_guard() {
    let body = m250_par(&[m250_stop("echec"), m250_action("secours")], 1);
    let mut workflow = m250_workflow(&body, 30);
    // La garde combine un chemin de bloc composé absent du repli actions-seules
    // (`/results/racine/outputs/branches/secours/status`) et le fait tardif `/facts/approuve`.
    *workflow.pointer_mut("/completion/success_when").unwrap() = json!({
        "op": "all",
        "terms": [
            {"op": "eq", "path": "/results/racine/outputs/branches/secours/status", "value": "succeeded"},
            {"op": "eq", "path": "/results/racine/outputs/branches/echec/status", "value": "failed"},
            {"op": "eq", "path": "/facts/approuve", "value": true}
        ]
    });

    for (label, vote, expected_state) in [
        ("m250-fiab1394-e2e-true", Some(true), "succeeded"),
        ("m250-fiab1394-e2e-false", Some(false), "failed"),
        ("m250-fiab1394-e2e-unknown", None, "blocked"),
    ] {
        let dir = local_test_dir(label).unwrap();
        let cfg = StoreConfig::new(dir.path());
        let mut bench = DriverTestBench::new_with_definition(dir, cfg, Some(workflow.clone()));
        let run_id = RunId::from_u128(0xF1AB_1394_0001);
        bench.create_and_start_run_with_inputs(run_id, Some(serde_json::Map::new()));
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
        let (tx, _rx) = mpsc::channel(32);
        let outcome = run_blocking_ast_replay(&bench.runtime, &state, &active, &tx);
        let BlockingReplayOutcome::Completed {
            visited_loops,
            stopped_loops,
            body_results,
            done,
            detail,
        } = outcome
        else {
            panic!("FIAB-1394 e2e: attendu Completed(GuardUnknown)");
        };
        assert_eq!(done, GuardTruth::Unknown);
        assert!(
            body_results
                .as_ref()
                .and_then(|m| m.get("racine"))
                .is_some(),
            "FIAB-1394 e2e: on_body_closed_results doit capturer le bloc composé `racine`"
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
        bench = fiab_1266_reopen_bench(bench);
        let blocked = bench
            .runtime
            .store
            .inspect_mechanical_replay_state(run_id)
            .unwrap();
        assert_eq!(blocked.run_state, "blocked");
        assert_eq!(blocked.step_state, "succeeded");
        assert_eq!(blocked.worker.state, "ended");
        let epoch = bench.runtime.store.daemon_state().unwrap().daemon_epoch;
        let facts = match vote {
            Some(v) => json!({"approuve": v}),
            None => json!({"note": "inconcluant"}),
        };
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
        bench = fiab_1266_reopen_bench(bench);
        let after = bench
            .runtime
            .store
            .inspect_mechanical_replay_state(run_id)
            .unwrap();
        assert_eq!(
            after.run_state, expected_state,
            "FIAB-1394 e2e: vote={vote:?} doit mener à {expected_state}"
        );
        assert_eq!(after.actions.len(), 1);
        assert_eq!(after.step_state, "succeeded");
        assert_eq!(after.worker.state, "ended");
    }
}

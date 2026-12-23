// SPDX-License-Identifier: Apache-2.0
// Truthful counters and unavailable rendering at the real daemon replay port.

fn demo_truth_definition(operation: &str, guard: &Value) -> Value {
    json!({
        "schema_version": "unleash.workflow.v1.2", "workflow_id": "wf.demo.truth", "version": 1,
        "name": "Local operation truth", "description": "Bounded local receipt fixture.",
        "model_policy": "forbidden", "bindings": {},
        "budget": { "max_duration_seconds": 60, "max_step_activations": 10,
            "max_llm_calls":0,"max_output_tokens":0,"max_cost_microusd":0,
            "max_agent_executions":0,"max_concurrent_action_executions":1 },
        "body": {"id":"probe","kind":"action","operation":{"id":operation,"version":1},
            "contract_profile":{"id": if operation == "demo.data.render" { "demo.contract.render" } else { "demo.contract.observe" },"version":1},
            "scope_key":"selected.exports","inputs":{},"timeout_seconds":5,"max_attempts":1,"retry_policy":"never"},
        "completion":{"success_when":guard}
    })
}

fn demo_truth_bench(
    label: &str,
    operation: &str,
    guard: &Value,
) -> (
    DriverTestBench,
    MechanicalReplayState,
    unleash_store::ActiveMechanicalReservation,
) {
    demo_truth_bench_with_definition(label, demo_truth_definition(operation, guard))
}

fn demo_truth_bench_with_definition(
    label: &str,
    definition: Value,
) -> (
    DriverTestBench,
    MechanicalReplayState,
    unleash_store::ActiveMechanicalReservation,
) {
    demo_truth_bench_with_definition_and_inputs(label, definition, None)
}

fn demo_truth_bench_with_definition_and_inputs(
    label: &str,
    definition: Value,
    inputs: Option<serde_json::Map<String, Value>>,
) -> (
    DriverTestBench,
    MechanicalReplayState,
    unleash_store::ActiveMechanicalReservation,
) {
    let dir = local_test_dir(label).unwrap();
    let cfg = StoreConfig::new(dir.path());
    let mut bench = DriverTestBench::new_with_definition(dir, cfg, Some(definition));
    let run = RunId::from_u128(0xD019_1601);
    bench.create_and_start_run_with_inputs(run, inputs);
    let (worker, active) = bench.admit_worker(run);
    bench
        .runtime
        .store
        .start_mechanical_replay_worker(
            worker,
            active.reservation_id,
            active.lease_id,
            active.fence,
        )
        .unwrap();
    let state = bench
        .runtime
        .store
        .inspect_mechanical_replay_state(run)
        .unwrap();
    (bench, state, active)
}

#[test]
fn t_f019_demo_observe_records_zero_external_mutations() {
    let (bench, state, active) = demo_truth_bench(
        "f019-demo-observe-truth",
        "demo.data.observe",
        &json!({"op":"eq","path":"/results/probe/status","value":"succeeded"}),
    );
    let (tx, mut rx) = mpsc::channel(16);
    let outcome = run_blocking_ast_replay(&bench.runtime, &state, &active, &tx);
    while rx.try_recv().is_ok() {}
    assert!(matches!(
        outcome,
        BlockingReplayOutcome::Completed {
            done: GuardTruth::True,
            ..
        }
    ));
    let snapshot = bench
        .runtime
        .store
        .get_run_snapshot(state.run_id, bench.project, None)
        .unwrap();
    let wire = serde_json::to_value(snapshot.value).unwrap();
    assert_eq!(
        wire.pointer("/replay_actions/0/outputs/mutation_count")
            .unwrap(),
        0,
        "the local observation receipt does not mutate an external resource"
    );
    assert!(
        wire.pointer("/replay_actions/0/outputs")
            .unwrap()
            .get("report_content_hash")
            .is_none()
    );
    assert!(
        wire.pointer("/replay_actions/0/outputs")
            .unwrap()
            .get("safe_to_continue")
            .is_none(),
        "a local receipt never fabricates a business safety judgment"
    );
}

#[test]
fn t_f019_demo_render_does_not_confirm_an_unproduced_artifact() {
    let (bench, state, active) = demo_truth_bench(
        "f019-demo-render-truth",
        "demo.data.render",
        &json!({"op":"eq","path":"/results/probe/status","value":"succeeded"}),
    );
    let (tx, mut rx) = mpsc::channel(16);
    let outcome = run_blocking_ast_replay(&bench.runtime, &state, &active, &tx);
    while rx.try_recv().is_ok() {}
    assert!(
        matches!(outcome, BlockingReplayOutcome::Failed { ref code, ref message }
        if code == "CONTRACT_REJECTED" && message.contains("demo.data.render")),
        "this daemon has no renderer and must not invent a successful artifact"
    );
    assert!(
        bench
            .runtime
            .store
            .inspect_mechanical_replay_state(state.run_id)
            .unwrap()
            .actions
            .is_empty()
    );
}

#[test]
fn t_f019_demo_confirmed_without_outputs_keeps_mutation_guard_unknown() {
    let (bench, state, active) = demo_truth_bench(
        "f019-demo-confirmed-counter",
        "demo.data.observe",
        &json!({"op":"eq","path":"/results/probe/outputs/mutation_count","value":1}),
    );
    let BeginMechanicalActionOutcome::Dispatched { action_id, .. } = bench
        .runtime
        .store
        .begin_mechanical_replay_action(BeginMechanicalActionRequest {
            definition_node_id: Some("probe".to_owned()),
            run_id: state.run_id,
            step_id: state.step_id,
            replay_worker_id: state.worker.replay_worker_id,
            lease_id: active.lease_id,
            fence: active.fence,
            action_type: "demo.data.observe".to_owned(),
            scope_key: "selected.exports".to_owned(),
            provider_idempotency_key: "wf.demo.truth:probe:root".to_owned(),
            payload_hash: Sha256Digest::from_bytes(b"observation"),
        })
        .unwrap()
    else {
        panic!("fresh receipt expected");
    };
    bench
        .runtime
        .store
        .finish_mechanical_item_action(FinishMechanicalItemActionRequest {
            action_id,
            replay_worker_id: state.worker.replay_worker_id,
            lease_id: active.lease_id,
            fence: active.fence,
            outcome_state: "observed_success".to_owned(),
            advance_item: None,
        })
        .unwrap();
    let retained = bench
        .runtime
        .store
        .inspect_mechanical_replay_state(state.run_id)
        .unwrap();
    assert!(retained.actions.first().unwrap().outputs.is_none());
    let (tx, mut rx) = mpsc::channel(16);
    let outcome = run_blocking_ast_replay(&bench.runtime, &retained, &active, &tx);
    while rx.try_recv().is_ok() {}
    assert!(
        matches!(
            outcome,
            BlockingReplayOutcome::Completed {
                done: GuardTruth::Unknown,
                ..
            }
        ),
        "ObservedSuccess without retained outputs does not prove a mutation count"
    );
    assert_eq!(
        bench
            .runtime
            .store
            .inspect_mechanical_replay_state(state.run_id)
            .unwrap()
            .actions
            .len(),
        1
    );
}

#[test]
fn t_f019_demo_unreached_render_does_not_block_empty_loop() {
    let mut definition = demo_truth_definition(
        "demo.data.render",
        &json!({"op":"eq","path":"/results/rows/outputs/all_items_completed","value":true}),
    );
    let render = definition.get_mut("body").unwrap().take();
    *definition.get_mut("body").unwrap() = json!({
        "id":"rows","kind":"for_each",
        "items":{"source":"path","path":"/input/rows"},
        "max_items":1,"batch_size":1,"body":render
    });
    let mut empty_rows = serde_json::Map::new();
    empty_rows.insert("rows".to_owned(), json!([]));
    let (bench, state, active) = demo_truth_bench_with_definition_and_inputs(
        "f019-demo-unreached-render",
        definition,
        Some(empty_rows),
    );
    let (tx, mut rx) = mpsc::channel(16);
    let outcome = run_blocking_ast_replay(&bench.runtime, &state, &active, &tx);
    while rx.try_recv().is_ok() {}
    assert!(
        matches!(
            outcome,
            BlockingReplayOutcome::Completed {
                done: GuardTruth::True,
                ..
            }
        ),
        "an empty loop never reaches the renderer and needs no renderer implementation"
    );
    assert!(
        bench
            .runtime
            .store
            .inspect_mechanical_replay_state(state.run_id)
            .unwrap()
            .actions
            .is_empty()
    );
}

#[test]
fn t_f019_demo_render_in_flight_remains_unresolved() {
    let (bench, state, active) = demo_truth_bench(
        "f019-demo-render-unknown",
        "demo.data.render",
        &json!({"op":"eq","path":"/results/probe/status","value":"succeeded"}),
    );
    let begun = bench
        .runtime
        .store
        .begin_mechanical_replay_action(BeginMechanicalActionRequest {
            definition_node_id: Some("probe".to_owned()),
            run_id: state.run_id,
            step_id: state.step_id,
            replay_worker_id: state.worker.replay_worker_id,
            lease_id: active.lease_id,
            fence: active.fence,
            action_type: "demo.data.render".to_owned(),
            scope_key: "selected.exports".to_owned(),
            provider_idempotency_key: "wf.demo.truth:probe:root".to_owned(),
            payload_hash: Sha256Digest::from_bytes(b"pending renderer"),
        })
        .unwrap();
    let BeginMechanicalActionOutcome::Dispatched { action_id, .. } = begun else {
        panic!("fresh dispatched intention expected");
    };
    let retained = bench
        .runtime
        .store
        .inspect_mechanical_replay_state(state.run_id)
        .unwrap();
    let (tx, mut rx) = mpsc::channel(16);
    let outcome = run_blocking_ast_replay(&bench.runtime, &retained, &active, &tx);
    while rx.try_recv().is_ok() {}
    assert!(matches!(outcome, BlockingReplayOutcome::Unresolved { .. }));
    let after = bench
        .runtime
        .store
        .inspect_mechanical_replay_state(state.run_id)
        .unwrap();
    assert_eq!(after.actions.len(), 1);
    assert_eq!(after.actions.first().unwrap().action_id, action_id);
    assert_eq!(
        after.actions.first().unwrap().state,
        retained.actions.first().unwrap().state
    );
    assert!(after.actions.first().unwrap().outputs.is_none());
}

#[test]
fn t_f019_007_m16_any_success_releases_skipped_loop() {
    for loop_first in [false, true] {
        let mut def = demo_truth_definition(
            "demo.data.observe",
            &json!({"op":"eq","path":"/results/root/status","value":"succeeded"}),
        );
        let mut direct = def.get_mut("body").unwrap().take();
        let rows = json!({"id":"rows","kind":"for_each","items":{"source":"path","path":"/input/rows"},"max_items":1,"batch_size":1,"body":direct});
        *direct.get_mut("id").unwrap() = json!("direct");
        let mut branches = vec![direct, rows];
        if loop_first {
            branches.reverse();
        }
        *def.get_mut("body").unwrap() =
            json!({"id":"root","kind":"parallel","join":"any_success","branches":branches});
        let dir = local_test_dir("m16-loop").unwrap();
        let cfg = StoreConfig::new(dir.path());
        let mut bench = DriverTestBench::new_with_definition(dir, cfg, Some(def));
        let run = RunId::from_u128(0xD019_0711);
        bench.create_and_start_run_with_inputs(
            run,
            Some(serde_json::Map::from_iter([(
                "rows".to_owned(),
                json!([1]),
            )])),
        );
        let (_, active) = bench.admit_worker(run);
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(drive_mechanical_run_once(&bench.runtime, run));
        let store = &bench.runtime.store;
        let after = store.inspect_mechanical_replay_state(run).unwrap();
        assert_eq!(after.run_state, "succeeded", "loop_first={loop_first}");
        assert_eq!(after.worker.state, "ended");
        assert_eq!(after.cursor.map(|c| c.next_index), loop_first.then_some(1));
        let released: (String,String) =store.read_snapshot(|conn,_| Ok(conn.query_row(
            "SELECT (SELECT state FROM capacity_reservations WHERE reservation_id=?1),(SELECT state FROM resource_leases WHERE lease_id=?2)",
            rusqlite::params![active.reservation_id.to_string(),active.lease_id.to_string()],|r|Ok((r.get(0)?,r.get(1)?)))?)).unwrap();
        assert_eq!(
            (released.0.as_str(), released.1.as_str()),
            ("released", "released")
        );
    }
}

#[test]
fn t_f005_m16_deadline_retains_inflight_capacity() {
    let dir = local_test_dir("m16-deadline").unwrap();
    let mut cfg = StoreConfig::new(dir.path());
    let clock = Arc::new(unleash_testkit::ManualClock::default());
    cfg.clock = clock.clone();
    let mut bench = DriverTestBench::new_with_dir_and_config(dir, cfg);
    let run_id = RunId::from_u128(0xD005_8010);
    bench.create_and_start_run(run_id);
    let (worker_id, active) = bench.admit_worker(run_id);
    let store = &bench.runtime.store;
    store
        .start_mechanical_replay_worker(
            worker_id,
            active.reservation_id,
            active.lease_id,
            active.fence,
        )
        .unwrap();
    let state = store.inspect_mechanical_replay_state(run_id).unwrap();
    let (tx, _rx) = mpsc::channel(16);
    let definition = ast::decode(&serde_json::to_vec(&state.workflow_json).unwrap()).unwrap();
    let mut port = DurableReplayPort::new(&bench.runtime, &state, &active, &definition, &tx);
    let action = port
        .begin_action("observe_0", "implementation", "m16:observe")
        .unwrap();
    assert!(matches!(
        action,
        BeginMechanicalActionOutcome::Dispatched { .. }
    ));
    clock.advance_ms(4999);
    assert!(store.expire_due_workflow_timers().unwrap().is_empty());
    clock.advance_ms(1);
    assert_eq!(store.expire_due_workflow_timers().unwrap().len(), 1);
    let after = store.inspect_mechanical_replay_state(run_id).unwrap();
    assert_eq!(after.run_state, "blocked");
    assert_eq!(after.worker.state, "reconciling");
    assert!(store.expire_due_workflow_timers().unwrap().is_empty());
    assert!(store.read_snapshot(|conn,_| Ok(conn.query_row(
        "SELECT c.state='reconciling' AND l.state='reconciling' FROM capacity_reservations c,resource_leases l WHERE c.reservation_id=?1 AND l.lease_id=?2",
        rusqlite::params![active.reservation_id.to_string(),active.lease_id.to_string()],|r|r.get::<_,bool>(0))?)).unwrap());

    // Simuler la décision de réconciliation pour isoler le deuxième passage du balayage.
    store
        .execute_in_writer_tx(WriteCriticality::Critical, |tx, _| {
            assert_eq!(
                tx.execute(
                    "UPDATE actions SET disposition='external_effect_confirmed_by_evidence'
             WHERE state='outcome_unknown' AND disposition IS NULL",
                    []
                )?,
                1
            );
            Ok(())
        })
        .unwrap();
    assert_eq!(store.expire_due_workflow_timers().unwrap().len(), 1);
    let ended = store.inspect_mechanical_replay_state(run_id).unwrap();
    assert_eq!(ended.run_state, "failed");
    assert!(ended.active_reservation.is_none());
    assert!(store.expire_due_workflow_timers().unwrap().is_empty());
}

#[test]
fn t_f005_m16_deadline_beats_driver_failure() {
    let dir = local_test_dir("m16-before-sweep").unwrap();
    let mut cfg = StoreConfig::new(dir.path());
    let clock = Arc::new(unleash_testkit::ManualClock::default());
    cfg.clock = clock.clone();
    let mut bench = DriverTestBench::new_with_dir_and_config(dir, cfg);
    let run_id = RunId::from_u128(0xD005_8010);
    bench.create_and_start_run(run_id);
    let (worker_id, active) = bench.admit_worker(run_id);
    let store = &bench.runtime.store;
    store
        .start_mechanical_replay_worker(
            worker_id,
            active.reservation_id,
            active.lease_id,
            active.fence,
        )
        .unwrap();
    clock.advance_ms(86_400_000);
    let cursor = store
        .fail_or_block_mechanical_replay_run(
            run_id,
            worker_id,
            Some((active.reservation_id, active.lease_id, active.fence)),
            "CONTRACT_REJECTED",
            "late",
            false,
        )
        .unwrap();
    let fired: bool = store.read_snapshot(|conn,_| Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM workflow_timers t JOIN events e ON e.event_id=t.fired_event_id
        WHERE t.state='fired' AND e.sequence=?1)",[i64::try_from(cursor.sequence.as_u64()).unwrap()],|r|r.get(0))?)).unwrap();
    assert!(fired);
    let ended = store.inspect_mechanical_replay_state(run_id).unwrap();
    assert_eq!(ended.run_state, "failed");
    assert!(ended.actions.is_empty());
}

#[test]
fn t_f006_008_m37_complex_guards_match_sqlite_on_first_admission() {
    use super::super::workflows::{m16_batch_body, m16_simulated_actions};
    use unleash_aifm_bootstrap::MaterializedWorkflowBundleV1 as Bundle;

    for length in (3_usize..=25).chain([30]) {
        let unknown = json!({"op":"eq","path":"/input/missing","value":true});
        let present = json!({"op":"exists","path":"/input/rows"});
        let yes = json!({"op":"any","terms":[unknown,present]});
        let no = json!({"op":"all","terms":[{"op":"not","term":present},unknown]});
        let mut def = demo_truth_definition("demo.data.observe", &yes);
        *def.pointer_mut("/budget/max_step_activations").unwrap() = json!(100);
        *def.pointer_mut("/budget/max_duration_seconds").unwrap() = json!(600);
        let mut steps = Vec::new();
        let batch_actions = if length < 5 { 3 } else { 5 };
        for i in 0..length - batch_actions {
            let mut action = def.get("body").unwrap().clone();
            *action.get_mut("id").unwrap() = json!(format!("observe_{i}"));
            steps.push(action);
        }
        steps.push(json!({"id":"route","kind":"choice","cases":[
            {"when":no,"then":{"id":"bad","kind":"fail","code":"STOP","message":"wrong branch"}},
            {"when":yes,"then":m16_batch_body()}
        ],"otherwise":{"id":"miss","kind":"fail","code":"MISS","message":"wrong fallback"}}));
        *def.get_mut("body").unwrap() = json!({"id":"root","kind":"sequence","steps":steps});
        let rows = if length < 5 {
            json!([1, 2])
        } else {
            json!([1, 2, 3])
        };
        let inputs = serde_json::Map::from_iter([("rows".to_owned(), rows)]);
        let digest = Sha256Digest::from_bytes(&serde_json::to_vec(&def).unwrap());
        let mut bundle = Bundle {
            event_uid: uuid::Uuid::new_v4().to_string(),
            trigger_id: uuid::Uuid::new_v4().to_string(),
            trust_mode: "untrusted".into(),
            workflow_sha256: digest.as_prefixed_str(),
            inputs: json!(inputs),
            attachments: vec![],
            workspace_dir: "unused".into(),
        };
        let admitted = Bundle::pinned_run_inputs(Some(&bundle), digest).unwrap();
        assert_eq!(Bundle::pinned_run_inputs(None, digest).unwrap(), None);
        let dir = local_test_dir("m37-guard").unwrap();
        let mut cfg = StoreConfig::new(dir.path());
        cfg.clock = Arc::new(unleash_testkit::ManualClock::default());
        let mut bench = DriverTestBench::new_with_definition(dir, cfg, Some(def.clone()));
        let run = RunId::from_u128(0xD006_0837);
        bench.create_and_start_run_with_inputs(run, admitted);
        let _ = bench.admit_worker(run);
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(drive_mechanical_run_once(&bench.runtime, run));
        let store = &bench.runtime.store;
        let after = store.inspect_mechanical_replay_state(run).unwrap();
        assert_eq!(after.run_state, "succeeded");
        assert_eq!(after.worker.state, "ended");
        let snap = store.get_run_snapshot(run, bench.project, None).unwrap();
        let ids: Vec<_> = snap
            .value
            .replay_actions
            .iter()
            .map(|action| {
                assert_eq!(action.state, "observed_success");
                action.definition_node_id.as_deref().unwrap()
            })
            .collect();
        assert_eq!(ids.len(), length);
        assert_eq!(ids, m16_simulated_actions(&def, &inputs));
        assert!(
            Bundle::pinned_run_inputs(Some(&bundle), Sha256Digest::from_bytes(b"other")).is_err()
        );
        bundle.inputs = json!([1, 2]);
        assert!(Bundle::pinned_run_inputs(Some(&bundle), digest).is_err());
        bundle.inputs = Value::Null;
        assert_eq!(
            Bundle::pinned_run_inputs(Some(&bundle), digest).unwrap(),
            None
        );
    }
}

#[test]
fn t_f019_m16_after_batch_matches_sqlite_replay() {
    use super::super::workflows::{m16_batch_body, m16_simulated_actions};

    let mut def = demo_truth_definition(
        "demo.data.observe",
        &json!({"op":"exists","path":"/input/rows"}),
    );
    *def.get_mut("body").unwrap() = m16_batch_body();
    let inputs = serde_json::Map::from_iter([("rows".to_owned(), json!([1, 2, 3]))]);
    let simulated = m16_simulated_actions(&def, &inputs);
    assert_eq!(simulated, ["row", "row", "more", "row", "tail"]);

    let dir = local_test_dir("m16-batch-parity").unwrap();
    let cfg = StoreConfig::new(dir.path());
    let mut bench = DriverTestBench::new_with_definition(dir, cfg, Some(def));
    let run = RunId::from_u128(0xD019_1612);
    bench.create_and_start_run_with_inputs(run, Some(inputs));
    let _ = bench.admit_worker(run);
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(drive_mechanical_run_once(&bench.runtime, run));
    let store = &bench.runtime.store;
    let after = store.inspect_mechanical_replay_state(run).unwrap();
    assert_eq!(after.run_state, "succeeded");
    assert_eq!(after.worker.state, "ended");
    let cursor = after.cursor.unwrap();
    assert_eq!(
        (cursor.next_index, cursor.batch_start, cursor.phase.as_str()),
        (3, 3, "body")
    );
    let snap = store.get_run_snapshot(run, bench.project, None).unwrap();
    let actual: Vec<_> = snap
        .value
        .replay_actions
        .iter()
        .map(|action| {
            assert_eq!(action.state, "observed_success");
            action.definition_node_id.as_deref().unwrap()
        })
        .collect();
    assert_eq!(actual, simulated);
}

#[test]
fn astra_194_manifest_failure_waits_and_the_same_run_can_continue() {
    use super::super::workflows::m16_batch_body;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    for bad_json in [false, true] {
        let dir = local_test_dir("astra-194").unwrap();
        let cfg = StoreConfig::new(dir.path());
        let mut definition = demo_truth_definition(
            "demo.data.observe",
            &json!({"op":"exists","path":"/input/rows"}),
        );
        let mut body = m16_batch_body();
        body.as_object_mut().unwrap().remove("after_batch");
        *definition.get_mut("body").unwrap() = body;
        let mut bench = DriverTestBench::new_with_definition(dir, cfg, Some(definition));
        let run_id = RunId::from_u128(0xD005_0194);
        bench.create_and_start_run_with_inputs(
            run_id,
            Some(serde_json::Map::from_iter([(
                "rows".to_owned(),
                json!([1]),
            )])),
        );
        let (worker, lease) = bench.admit_worker(run_id);
        let store = &bench.runtime.store;
        store
            .start_mechanical_replay_worker(
                worker,
                lease.reservation_id,
                lease.lease_id,
                lease.fence,
            )
            .unwrap();
        let original_hash = store
            .get_run_snapshot(run_id, bench.project, None)
            .unwrap()
            .value
            .effective_bundle_hash;
        let relative: String = store
            .read_snapshot(|conn, _| {
                Ok(conn.query_row(
                    "SELECT relative_path FROM object_records WHERE object_hash=?1",
                    [original_hash.as_prefixed_str()],
                    |row| row.get(0),
                )?)
            })
            .unwrap();
        let path = store.config().artifacts_dir.join(relative);
        let backup_path = bench.dir.path().join("bundle-under-test");
        let replace_bundle = |hash: Sha256Digest| {
            store
                .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
                    tx.execute(
                        "UPDATE workflow_runs SET effective_bundle_hash=?1 WHERE run_id=?2",
                        rusqlite::params![hash.as_prefixed_str(), run_id.to_string()],
                    )?;
                    Ok(())
                })
                .unwrap();
        };
        if bad_json {
            let invalid =
                retain_test_object(store, b"{", "fixture", "astra-194", "invalid_manifest");
            replace_bundle(invalid);
        } else {
            std::fs::rename(&path, &backup_path).unwrap();
        }

        runtime.block_on(drive_mechanical_run_once(&bench.runtime, run_id));
        let (state, actions): (String, i64) = store.read_snapshot(|conn, _| Ok(conn.query_row(
            "SELECT state, (SELECT count(*) FROM actions WHERE run_id=?1) FROM workflow_runs WHERE run_id=?1",
            [run_id.to_string()], |row| Ok((row.get(0)?, row.get(1)?)),
        )?)).unwrap();
        assert_eq!(
            state, "running",
            "a manifest fault must not become terminal input failure"
        );
        assert_eq!(actions, 0);
        let read = store.inspect_mechanical_replay_state(run_id);
        assert!(if bad_json {
            matches!(read, Err(StoreError::StorageCorrupt(_)))
        } else {
            matches!(read, Err(StoreError::EvidenceUnavailable(_)))
        });

        if bad_json {
            replace_bundle(original_hash);
        } else {
            std::fs::rename(&backup_path, &path).unwrap();
        }
        for _ in 0..2 {
            runtime.block_on(drive_mechanical_run_once(&bench.runtime, run_id));
        }
        let after = store.inspect_mechanical_replay_state(run_id).unwrap();
        assert_eq!(after.run_state, "succeeded");
        assert_eq!(after.actions.len(), 1);
        assert_eq!(after.actions.first().unwrap().state, "observed_success");
    }
}

#[test]
fn astra_194_an_empty_collection_or_permitted_absence_still_runs() {
    use super::super::workflows::m16_batch_body;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    for empty_collection in [true, false] {
        let dir = local_test_dir("a194-empty").unwrap();
        let cfg = StoreConfig::new(dir.path());
        let mut definition = demo_truth_definition(
            "demo.data.observe",
            &json!({"op":"exists","path":"/results/probe/status"}),
        );
        let inputs =
            empty_collection.then(|| serde_json::Map::from_iter([("rows".to_owned(), json!([]))]));
        if empty_collection {
            *definition.get_mut("body").unwrap() = m16_batch_body();
            *definition.pointer_mut("/completion/success_when").unwrap() =
                json!({"op":"exists","path":"/input/rows"});
        }
        let mut bench = DriverTestBench::new_with_definition(dir, cfg, Some(definition));
        let run_id = RunId::from_u128(0xD005_0195);
        bench.create_and_start_run_with_inputs(run_id, inputs);
        let _ = bench.admit_worker(run_id);
        runtime.block_on(drive_mechanical_run_once(&bench.runtime, run_id));
        let after = bench
            .runtime
            .store
            .inspect_mechanical_replay_state(run_id)
            .unwrap();
        assert_eq!(after.run_state, "succeeded");
        assert_eq!(after.actions.len(), usize::from(!empty_collection));
    }
}

#[test]
fn t_f005_astra_032_deadline_refuses_replay_reservation() {
    let (bench, clock, run_id, worker_id) = astra_032_short_deadline_run();
    let store = &bench.runtime.store;
    assert!(
        store
            .observe_replay_worker_eligibility(worker_id)
            .unwrap()
            .is_some()
    );
    assert!(store.expire_due_workflow_timers().unwrap().is_empty());
    let unit = AdmissionUnit::Replay(worker_id);
    let (outcome, ()) = store
        .commit_replay_worker_admission(bench.pool, worker_id, move |snapshot| {
            let candidate = snapshot
                .queued
                .iter()
                .find(|candidate| candidate.unit == unit)
                .unwrap();
            clock.advance_ms(1_000);
            Ok((
                AdmissionDecision::Admit {
                    unit,
                    deficit_deltas: BTreeMap::from([(candidate.project_id, 0)]),
                    consecutive_controls: 0,
                    budgets: Vec::new(),
                },
                (),
            ))
        })
        .unwrap();
    assert!(
        matches!(outcome, AdmissionOutcome::Unchanged),
        "an expired run must never be reserved"
    );
    astra_032_assert_expiration_committed(store, run_id);
}

#[test]
fn t_f005_astra_032_deadline_refuses_start_after_valid_admission() {
    let (bench, clock, run_id, worker_id) = astra_032_short_deadline_run();
    let (admitted, lease) = bench.admit_worker(run_id);
    assert_eq!(admitted, worker_id);
    let store = &bench.runtime.store;
    assert!(
        store
            .inspect_mechanical_replay_state(run_id)
            .unwrap()
            .active_reservation
            .is_some()
    );
    clock.advance_ms(1_000);
    let outcome = store.start_mechanical_replay_worker(
        worker_id,
        lease.reservation_id,
        lease.lease_id,
        lease.fence,
    );
    assert!(
        matches!(outcome, Err(StoreError::ReplayExpired { .. })),
        "a valid reservation may not start after expiry"
    );
    astra_032_assert_expiration_committed(store, run_id);
}

fn astra_032_short_deadline_run() -> (
    DriverTestBench,
    Arc<unleash_testkit::ManualClock>,
    RunId,
    ReplayWorkerId,
) {
    let dir = local_test_dir("astra-032").unwrap();
    let clock = Arc::new(unleash_testkit::ManualClock::default());
    let mut cfg = StoreConfig::new(dir.path());
    cfg.clock = clock.clone();
    let mut definition = demo_truth_definition(
        "demo.data.observe",
        &json!({"op":"exists","path":"/results/probe"}),
    );
    *definition
        .pointer_mut("/budget/max_duration_seconds")
        .unwrap() = json!(1);
    *definition.pointer_mut("/body/timeout_seconds").unwrap() = json!(1);
    let mut bench = DriverTestBench::new_with_definition(dir, cfg, Some(definition));
    let run_id = RunId::from_u128(0xD005_8032);
    bench.create_and_start_run(run_id);
    let worker_id = bench
        .runtime
        .store
        .inspect_mechanical_replay_state(run_id)
        .unwrap()
        .worker
        .replay_worker_id;
    (bench, clock, run_id, worker_id)
}

fn astra_032_assert_expiration_committed(store: &UnleashStore, run_id: RunId) {
    let state = store.inspect_mechanical_replay_state(run_id).unwrap();
    assert_eq!(state.run_state, "failed");
    assert_eq!(state.worker.state, "failed");
    assert!(state.active_reservation.is_none());
    assert!(state.actions.is_empty());
    assert!(store.expire_due_workflow_timers().unwrap().is_empty());
}

#[test]
fn t_f005_m16_deadline_commits_before_refusing_late_replay() {
    for late_finish in [false, true] {
        let dir = local_test_dir("m16-late").unwrap();
        let mut cfg = StoreConfig::new(dir.path());
        let clock = Arc::new(unleash_testkit::ManualClock::default());
        cfg.clock = clock.clone();
        let mut bench = DriverTestBench::new_with_dir_and_config(dir, cfg);
        let run = RunId::from_u128(0xD005_8011);
        bench.create_and_start_run(run);
        let (worker, lease) = bench.admit_worker(run);
        let store = &bench.runtime.store;
        store
            .start_mechanical_replay_worker(
                worker,
                lease.reservation_id,
                lease.lease_id,
                lease.fence,
            )
            .unwrap();
        let state = store.inspect_mechanical_replay_state(run).unwrap();
        let (tx, _rx) = mpsc::channel(16);
        let def = ast::decode(&serde_json::to_vec(&state.workflow_json).unwrap()).unwrap();
        let mut port = DurableReplayPort::new(&bench.runtime, &state, &lease, &def, &tx);
        if late_finish {
            clock.advance_ms(1_000);
            let BeginMechanicalActionOutcome::Dispatched { action_id, .. } = port
                .begin_action("observe_0", "implementation", "late-finish")
                .unwrap()
            else {
                panic!()
            };
            clock.advance_ms(4_999);
            assert!(store.expire_due_workflow_timers().unwrap().is_empty());
            clock.advance_ms(1);
            let err = store
                .finish_mechanical_item_action(FinishMechanicalItemActionRequest {
                    action_id,
                    replay_worker_id: worker,
                    lease_id: lease.lease_id,
                    fence: lease.fence,
                    outcome_state: "observed_success".into(),
                    advance_item: None,
                })
                .unwrap_err();
            assert!(err.to_string().contains("échéance"));
        } else {
            clock.advance_ms(60_000);
            assert!(
                port.begin_action("observe_0", "implementation", "late-begin")
                    .is_err()
            );
        }
        let after = store.inspect_mechanical_replay_state(run).unwrap();
        if late_finish {
            assert_eq!(after.run_state, "blocked");
            assert_eq!(after.actions.first().unwrap().state, "outcome_unknown");
            assert_eq!(after.worker.state, "reconciling");
        } else {
            assert_eq!(after.run_state, "failed");
            assert!(after.actions.is_empty());
            assert!(after.active_reservation.is_none());
        }
        assert!(store.expire_due_workflow_timers().unwrap().is_empty());
    }
}

#[test]
fn t_f005_m16_deadline_reaches_live_subscriber_without_another_commit() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut counts = Vec::new();
    for at_completion in [false, true] {
        let dir = local_test_dir("m16-feed").unwrap();
        let mut cfg = StoreConfig::new(dir.path());
        let clock = Arc::new(unleash_testkit::ManualClock::default());
        cfg.clock = clock.clone();
        let mut bench = DriverTestBench::new_with_dir_and_config(dir, cfg);
        let run = RunId::from_u128(0xD005_8012);
        bench.create_and_start_run(run);
        let (worker, lease) = bench.admit_worker(run);
        let runtime = &bench.runtime;
        let store = &runtime.store;
        let cursor = store
            .start_mechanical_replay_worker(
                worker,
                lease.reservation_id,
                lease.lease_id,
                lease.fence,
            )
            .unwrap();
        rt.block_on(runtime.publish_cursor(cursor, 1));
        let state = store.inspect_mechanical_replay_state(run).unwrap();
        let mut sub = runtime.subscriptions.observe_internal();
        clock.advance_ms(60_000);
        if at_completion {
            rt.block_on(complete_run_and_notify(
                runtime,
                run,
                worker,
                &lease,
                CompleteMechanicalReplayOptions {
                    done: GuardTruth::True,
                    visited_loops: Some(Vec::new()),
                    ..Default::default()
                },
            ));
        } else {
            rt.block_on(execute_replay_body(runtime, state, lease));
        }
        let events = rt.block_on(drain_published(&mut sub));
        assert_eq!(
            store
                .inspect_mechanical_replay_state(run)
                .unwrap()
                .run_state,
            "failed"
        );
        counts.push(
            events
                .iter()
                .filter(|e| {
                    e.aggregate_id == run.as_uuid()
                        && e.event_type == "RunTerminated"
                        && e.payload.get("code") == Some(&json!("DEADLINE_EXCEEDED"))
                })
                .count(),
        );
    }
    assert_eq!(counts, [1, 1]);
}

#[test]
fn t_astra_023_multiple_for_each_independent_sources_nested_and_reopen() {
    use super::super::workflows::m16_simulated_actions;

    let observe = |id: &str| {
        json!({
            "id": id,
            "kind": "action",
            "operation": {"id": "demo.data.observe", "version": 1},
            "contract_profile": {"id": "demo.contract.observe", "version": 1},
            "scope_key": "selected.exports",
            "inputs": {},
            "timeout_seconds": 5,
            "max_attempts": 1,
            "retry_policy": "never"
        })
    };

    // 1) Deux boucles de taille égale [A] et [B], la 2e feuille exigeant tag == "B".
    let mut def_eq = demo_truth_definition(
        "demo.data.observe",
        &json!({
            "op": "all",
            "terms": [
                {"op": "exists", "path": "/input/first"},
                {"op": "exists", "path": "/input/second"}
            ]
        }),
    );
    *def_eq.pointer_mut("/budget/max_step_activations").unwrap() = json!(50);
    *def_eq.get_mut("body").unwrap() = json!({
        "id": "root",
        "kind": "sequence",
        "steps": [
            {
                "id": "loop_a",
                "kind": "for_each",
                "items": {"source": "path", "path": "/input/first"},
                "max_items": 5,
                "batch_size": 1,
                "body": {
                    "id": "check_a",
                    "kind": "choice",
                    "cases": [{
                        "when": {"op": "eq", "path": "/items/loop_a/value/tag", "value": "A"},
                        "then": observe("act_a")
                    }],
                    "otherwise": {"id": "wrong_a", "kind": "fail", "code": "WRONG_A", "message": "A attendu"}
                }
            },
            {
                "id": "loop_b",
                "kind": "for_each",
                "items": {"source": "path", "path": "/input/second"},
                "max_items": 5,
                "batch_size": 1,
                "body": {
                    "id": "check_b",
                    "kind": "choice",
                    "cases": [{
                        "when": {"op": "eq", "path": "/items/loop_b/value/tag", "value": "B"},
                        "then": observe("act_b")
                    }],
                    "otherwise": {"id": "wrong_b", "kind": "fail", "code": "WRONG_B", "message": "B attendu"}
                }
            }
        ]
    });
    let inputs_eq = serde_json::Map::from_iter([
        ("first".to_owned(), json!([{"tag": "A"}])),
        ("second".to_owned(), json!([{"tag": "B"}])),
    ]);
    let expected_eq = m16_simulated_actions(&def_eq, &inputs_eq);
    assert_eq!(expected_eq, ["act_a", "act_b"]);

    let dir_eq = local_test_dir("astra-023-eq").unwrap();
    let cfg_eq = StoreConfig::new(dir_eq.path());
    let mut bench_eq = DriverTestBench::new_with_definition(dir_eq, cfg_eq, Some(def_eq.clone()));
    let run_eq = RunId::from_u128(0xA574_0231);
    bench_eq.create_and_start_run_with_inputs(run_eq, Some(inputs_eq));
    let _ = bench_eq.admit_worker(run_eq);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(drive_mechanical_run_once(&bench_eq.runtime, run_eq));
    let snap_eq = bench_eq
        .runtime
        .store
        .get_run_snapshot(run_eq, bench_eq.project, None)
        .unwrap();
    assert_eq!(snap_eq.value.state, "succeeded");
    let actual_eq: Vec<_> = snap_eq
        .value
        .replay_actions
        .iter()
        .map(|a| a.definition_node_id.as_deref().unwrap())
        .collect();
    assert_eq!(actual_eq, expected_eq);
    assert_eq!(snap_eq.value.for_each_cursors.len(), 2);
    let c0 = snap_eq.value.for_each_cursors.first().unwrap();
    let c1 = snap_eq.value.for_each_cursors.get(1).unwrap();
    assert_eq!(
        (c0.loop_id.as_str(), c0.item_count, c0.next_index),
        ("loop_a", 1, 1)
    );
    assert_eq!(
        (c1.loop_id.as_str(), c1.item_count, c1.next_index),
        ("loop_b", 1, 1)
    );
    assert_ne!(c0.data_digest, c1.data_digest);

    // 2) Tailles différentes, boucle vide, branche non sélectionnée et boucle imbriquée.
    let mut def_mix = demo_truth_definition(
        "demo.data.observe",
        &json!({"op":"exists","path":"/input/groups"}),
    );
    *def_mix.pointer_mut("/budget/max_step_activations").unwrap() = json!(100);
    *def_mix.get_mut("body").unwrap() = json!({
        "id": "root",
        "kind": "sequence",
        "steps": [
            {
                "id": "empty_loop",
                "kind": "for_each",
                "items": {"source": "path", "path": "/input/empty"},
                "max_items": 3,
                "batch_size": 1,
                "body": observe("never_empty")
            },
            {
                "id": "branch_pick",
                "kind": "choice",
                "cases": [{
                    "when": {"op": "eq", "path": "/input/take_second", "value": true},
                    "then": {
                        "id": "outer",
                        "kind": "for_each",
                        "items": {"source": "path", "path": "/input/groups"},
                        "max_items": 4,
                        "batch_size": 1,
                        "body": {
                            "id": "inner",
                            "kind": "for_each",
                            "items": {"source": "path", "path": "/items/outer/value/members"},
                            "max_items": 4,
                            "batch_size": 1,
                            "body": observe("nested_act")
                        }
                    }
                }],
                "otherwise": {
                    "id": "unselected_loop",
                    "kind": "for_each",
                    "items": {"source": "path", "path": "/input/first"},
                    "max_items": 4,
                    "batch_size": 1,
                    "body": observe("never_unselected")
                }
            }
        ]
    });
    let inputs_mix = serde_json::Map::from_iter([
        ("empty".to_owned(), json!([])),
        ("take_second".to_owned(), json!(true)),
        ("first".to_owned(), json!([1, 2])),
        (
            "groups".to_owned(),
            json!([{"members": ["m1", "m2"]}, {"members": ["m3"]}]),
        ),
    ]);
    let expected_mix = m16_simulated_actions(&def_mix, &inputs_mix);
    assert_eq!(expected_mix, ["nested_act", "nested_act", "nested_act"]);

    let dir_mix = local_test_dir("astra-023-mix").unwrap();
    let cfg_mix = StoreConfig::new(dir_mix.path());
    let mut bench_mix = DriverTestBench::new_with_definition(dir_mix, cfg_mix, Some(def_mix));
    let run_mix = RunId::from_u128(0xA574_0232);
    bench_mix.create_and_start_run_with_inputs(run_mix, Some(inputs_mix));
    let _ = bench_mix.admit_worker(run_mix);
    rt.block_on(drive_mechanical_run_once(&bench_mix.runtime, run_mix));
    let snap_mix = bench_mix
        .runtime
        .store
        .get_run_snapshot(run_mix, bench_mix.project, None)
        .unwrap();
    assert_eq!(snap_mix.value.state, "succeeded");
    let actual_mix: Vec<_> = snap_mix
        .value
        .replay_actions
        .iter()
        .map(|a| a.definition_node_id.as_deref().unwrap())
        .collect();
    assert_eq!(actual_mix, expected_mix);

    // 3) Reprise après coupure entre la fin de loop_a et le début de loop_b + réouverture SQLite.
    let dir_reopen = local_test_dir("astra-023-reopen").unwrap();
    let path_reopen = dir_reopen.path().to_path_buf();
    let mut bench_r = DriverTestBench::new_with_definition(
        dir_reopen,
        StoreConfig::new(&path_reopen),
        Some(def_eq),
    );
    let run_r = RunId::from_u128(0xA574_0233);
    let inputs_r = serde_json::Map::from_iter([
        ("first".to_owned(), json!([{"tag": "A"}])),
        ("second".to_owned(), json!([{"tag": "B"}])),
    ]);
    bench_r.create_and_start_run_with_inputs(run_r, Some(inputs_r));
    let (worker_r, active_r) = bench_r.admit_worker(run_r);
    bench_r
        .runtime
        .store
        .start_mechanical_replay_worker(
            worker_r,
            active_r.reservation_id,
            active_r.lease_id,
            active_r.fence,
        )
        .unwrap();
    let state_r = bench_r
        .runtime
        .store
        .inspect_mechanical_replay_state(run_r)
        .unwrap();
    let item_a_digest =
        Sha256Digest::from_bytes(&canonicalize_to_vec(&json!({"tag": "A"})).unwrap());
    let BeginMechanicalActionOutcome::Dispatched { action_id, .. } = bench_r
        .runtime
        .store
        .begin_mechanical_replay_action(BeginMechanicalActionRequest {
            definition_node_id: Some("act_a".to_owned()),
            run_id: run_r,
            step_id: state_r.step_id,
            replay_worker_id: worker_r,
            lease_id: active_r.lease_id,
            fence: active_r.fence,
            action_type: "demo.data.observe".to_owned(),
            scope_key: "selected.exports".to_owned(),
            provider_idempotency_key: format!("wf.demo.truth:act_a:{item_a_digest}:0"),
            payload_hash: Sha256Digest::from_bytes(b"precommitted-a"),
        })
        .unwrap()
    else {
        panic!("action loop_a attendue");
    };
    bench_r
        .runtime
        .store
        .finish_mechanical_item_action(FinishMechanicalItemActionRequest {
            action_id,
            replay_worker_id: worker_r,
            lease_id: active_r.lease_id,
            fence: active_r.fence,
            outcome_state: "observed_success".to_owned(),
            advance_item: None,
        })
        .unwrap();
    bench_r
        .runtime
        .store
        .advance_confirmed_for_each_cursor_for_loop(
            run_r,
            state_r.step_id,
            Some("loop_a"),
            worker_r,
            active_r.lease_id,
            active_r.fence,
            ItemCursorAdvance {
                item_index: 0,
                batch_size: 1,
                has_after_batch: false,
                item_results_ref: None,
            },
        )
        .unwrap();
    let project_r = bench_r.project;
    let pool_r = bench_r.pool;
    let actor_r = bench_r.caller.actor_id.clone();
    let pause_seq = bench_r.alloc_seq();
    let resume_seq = bench_r.alloc_seq();
    let cur_rev_r = bench_r
        .runtime
        .store
        .inspect_mechanical_replay_state(run_r)
        .unwrap()
        .run_revision;
    bench_r
        .runtime
        .store
        .pause_run(PauseRunRequest {
            command_id: CommandId::from_u128(pause_seq),
            request_id: RequestId::from_u128(pause_seq),
            actor_id: actor_r.clone(),
            authority_generation: bench_r.runtime.store.active_authority_generation().unwrap(),
            run_id: run_r,
            expected_revision: cur_rev_r,
            activities_reconciled: true,
            reason: "checkpoint between loop_a and loop_b".to_owned(),
        })
        .unwrap();
    let state_before_pause = bench_r
        .runtime
        .store
        .inspect_mechanical_replay_state(run_r)
        .unwrap();
    rt.block_on(execute_replay_body(
        &bench_r.runtime,
        state_before_pause,
        active_r,
    ));
    let paused_r = bench_r
        .runtime
        .store
        .inspect_mechanical_replay_state(run_r)
        .unwrap();
    assert_eq!(paused_r.run_state, "paused");
    assert_eq!(paused_r.actions.len(), 1);
    // Simule une réouverture SQLite en fermant le store initial puis en le rouvrant.
    let raw_store = Arc::clone(&bench_r.runtime.store);
    let _keep_dir = bench_r.dir;
    drop(bench_r.runtime);
    Arc::try_unwrap(raw_store).ok().unwrap().shutdown().unwrap();

    let reopened = Arc::new(UnleashStore::open(StoreConfig::new(&path_reopen)).unwrap());
    let (_, prev, ev) = reopened
        .enter_daemon_recovery("boot-driver-2", DaemonInstanceId::from_u128(0x00D0_0002))
        .unwrap();
    reopened
        .finish_daemon_recovery(prev, ev.event_id, Vec::new())
        .unwrap();
    reopened
        .resume_run(ResumeRunRequest {
            command_id: CommandId::from_u128(resume_seq),
            request_id: RequestId::from_u128(resume_seq),
            actor_id: actor_r,
            authority_generation: reopened.active_authority_generation().unwrap(),
            run_id: run_r,
            expected_revision: paused_r.run_revision,
            reason: "resume loop_b after reopen".to_owned(),
        })
        .unwrap();
    let daemon_after = reopened.daemon_state().unwrap();
    let (drain_tx, _) = watch::channel(false);
    let runtime2 = MechanicalReplayRuntime {
        store: Arc::clone(&reopened),
        subscriptions: SubscriptionHub::new(64),
        last_published_seq: Arc::new(AsyncMutex::new(None)),
        activity: BrokerActivity::new(),
        workers: ManagedWorkers::default(),
        drain_started_tx: drain_tx,
        mode: Arc::new(RwLock::new(DaemonMode::Ready)),
        stream_id: daemon_after.stream_id,
    };
    let _ = reopened.execution_pool_state(pool_r).unwrap();
    rt.block_on(drive_mechanical_run_once(&runtime2, run_r));
    let snap_r = reopened.get_run_snapshot(run_r, project_r, None).unwrap();
    assert_eq!(snap_r.value.state, "succeeded");
    assert_eq!(
        snap_r.value.replay_actions.len(),
        2,
        "loop_a ne doit jamais être dupliqué après réouverture"
    );
    let ids_r: Vec<_> = snap_r
        .value
        .replay_actions
        .iter()
        .map(|a| a.definition_node_id.as_deref().unwrap())
        .collect();
    assert_eq!(ids_r, ["act_a", "act_b"]);
}

#[test]
fn t_astra_034_intermediate_guard_need_evidence_vs_terminal_guard_unknown() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let observe = |id: &str| {
        json!({
            "id": id,
            "kind": "action",
            "operation": {"id": "demo.data.observe", "version": 1},
            "contract_profile": {"id": "demo.contract.observe", "version": 1},
            "scope_key": "selected.exports",
            "inputs": {},
            "timeout_seconds": 5,
            "max_attempts": 1,
            "retry_policy": "never"
        })
    };

    // 1) Choix initial sur /facts/approved absent -> NeedEvidence (run=blocked, step=waiting_evidence,
    //    place libérée après checkpoint), réouverture SQLite, résolution puis exécution unique.
    let mut def_init = demo_truth_definition(
        "demo.data.observe",
        &json!({"op":"eq","path":"/results/gate/status","value":"succeeded"}),
    );
    *def_init.get_mut("body").unwrap() = json!({
        "id": "gate",
        "kind": "choice",
        "cases": [{
            "when": {"op": "eq", "path": "/facts/approved", "value": true},
            "then": observe("approved_act")
        }],
        "otherwise": observe("fallback_act")
    });
    let dir1 = local_test_dir("astra-034-init").unwrap();
    let path1 = dir1.path().to_path_buf();
    let mut bench1 =
        DriverTestBench::new_with_definition(dir1, StoreConfig::new(&path1), Some(def_init));
    let run1 = RunId::from_u128(0xA574_0341);
    let pinned1 = serde_json::Map::from_iter([("marker".to_owned(), json!("immutable"))]);
    bench1.create_and_start_run_with_inputs(run1, Some(pinned1.clone()));
    let _ = bench1.admit_worker(run1);
    rt.block_on(drive_mechanical_run_once(&bench1.runtime, run1));
    let blocked1 = bench1
        .runtime
        .store
        .inspect_mechanical_replay_state(run1)
        .unwrap();
    assert_eq!(blocked1.run_state, "blocked");
    assert_eq!(blocked1.worker.state, "waiting_durable");
    assert!(blocked1.actions.is_empty());
    assert_eq!(
        bench1
            .runtime
            .store
            .execution_pool_state(bench1.pool)
            .unwrap()
            .current_occupation,
        0,
        "la place doit être libérée par checkpoint sûr"
    );
    let step_state1: String = bench1
        .runtime
        .store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT state FROM step_instances WHERE run_id = ?1",
                [run1.to_string()],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(step_state1, "waiting_evidence");

    // Réouverture SQLite + vérification du refus mauvaise définition / mauvaise époque.
    let project1 = bench1.project;
    let pool1 = bench1.pool;
    let def_hash1 = blocked1.definition_hash;
    let raw1 = Arc::clone(&bench1.runtime.store);
    let _keep1 = bench1.dir;
    drop(bench1.runtime);
    Arc::try_unwrap(raw1).ok().unwrap().shutdown().unwrap();

    let store1 = Arc::new(UnleashStore::open(StoreConfig::new(&path1)).unwrap());
    let (_, prev1, ev1) = store1
        .enter_daemon_recovery("boot-034-2", DaemonInstanceId::from_u128(0x00D0_0342))
        .unwrap();
    store1
        .finish_daemon_recovery(prev1, ev1.event_id, Vec::new())
        .unwrap();
    let d1 = store1.daemon_state().unwrap();
    assert!(
        store1
            .resolve_mechanical_replay_need_evidence(
                run1,
                Sha256Digest::from_bytes(b"wrong-def"),
                d1.daemon_epoch,
                serde_json::Map::new(),
            )
            .is_err()
    );
    assert!(
        store1
            .resolve_mechanical_replay_need_evidence(
                run1,
                def_hash1,
                unleash_domain::DaemonEpoch::new(d1.daemon_epoch.as_u64() + 9),
                serde_json::Map::new(),
            )
            .is_err()
    );
    store1
        .resolve_mechanical_replay_need_evidence(
            run1,
            def_hash1,
            d1.daemon_epoch,
            serde_json::Map::from_iter([("approved".to_owned(), json!(true))]),
        )
        .unwrap();
    let _ = store1.execution_pool_state(pool1).unwrap();
    let (drain1, _) = watch::channel(false);
    let rt1_runtime = MechanicalReplayRuntime {
        store: Arc::clone(&store1),
        subscriptions: SubscriptionHub::new(64),
        last_published_seq: Arc::new(AsyncMutex::new(None)),
        activity: BrokerActivity::new(),
        workers: ManagedWorkers::default(),
        drain_started_tx: drain1,
        mode: Arc::new(RwLock::new(DaemonMode::Ready)),
        stream_id: d1.stream_id,
    };
    rt.block_on(drive_mechanical_run_once(&rt1_runtime, run1));
    let done1 = store1.inspect_mechanical_replay_state(run1).unwrap();
    assert_eq!(done1.run_state, "succeeded");
    assert_eq!(done1.pinned_inputs.as_ref(), Some(&pinned1));
    let snap1 = store1.get_run_snapshot(run1, project1, None).unwrap();
    assert_eq!(snap1.value.replay_actions.len(), 1);
    assert_eq!(
        snap1
            .value
            .replay_actions
            .first()
            .unwrap()
            .definition_node_id
            .as_deref(),
        Some("approved_act")
    );

    // 2) Garde intermédiaire inconnue APRÈS une ligne confirmée dans for_each -> pas de
    //    REPLAY_COMPLETION_FAILED, pas de répétition de la ligne 0 après résolution.
    let mut def_mid = demo_truth_definition(
        "demo.data.observe",
        &json!({"op":"eq","path":"/results/loop_ev/status","value":"succeeded"}),
    );
    *def_mid.pointer_mut("/budget/max_step_activations").unwrap() = json!(50);
    *def_mid.get_mut("body").unwrap() = json!({
        "id": "loop_ev",
        "kind": "for_each",
        "items": {"source": "path", "path": "/input/rows"},
        "max_items": 4,
        "batch_size": 2,
        "body": {
            "id": "item_seq",
            "kind": "sequence",
            "steps": [
                observe("row_obs"),
                {
                    "id": "mid_gate",
                    "kind": "choice",
                    "cases": [{
                        "when": {"op": "eq", "path": "/facts/proceed", "value": true},
                        "then": observe("post_gate")
                    }],
                    "otherwise": {"id": "mid_fail", "kind": "fail", "code": "NO", "message": "stop"}
                }
            ]
        }
    });
    let dir2 = local_test_dir("astra-034-mid").unwrap();
    let cfg2 = StoreConfig::new(dir2.path());
    let mut bench2 = DriverTestBench::new_with_definition(dir2, cfg2, Some(def_mid));
    let run2 = RunId::from_u128(0xA574_0342);
    bench2.create_and_start_run_with_inputs(
        run2,
        Some(serde_json::Map::from_iter([(
            "rows".to_owned(),
            json!([1, 2]),
        )])),
    );
    let _ = bench2.admit_worker(run2);
    rt.block_on(drive_mechanical_run_once(&bench2.runtime, run2));
    let mid_state = bench2
        .runtime
        .store
        .inspect_mechanical_replay_state(run2)
        .unwrap();
    assert_eq!(mid_state.run_state, "blocked");
    assert_eq!(mid_state.actions.len(), 1);
    let d2 = bench2.runtime.store.daemon_state().unwrap();
    bench2
        .runtime
        .store
        .resolve_mechanical_replay_need_evidence(
            run2,
            mid_state.definition_hash,
            d2.daemon_epoch,
            serde_json::Map::from_iter([("proceed".to_owned(), json!(true))]),
        )
        .unwrap();
    let _ = bench2.admit_worker(run2);
    rt.block_on(drive_mechanical_run_once(&bench2.runtime, run2));
    let final2 = bench2
        .runtime
        .store
        .get_run_snapshot(run2, bench2.project, None)
        .unwrap();
    assert_eq!(final2.value.state, "succeeded");
    let ids2: Vec<_> = final2
        .value
        .replay_actions
        .iter()
        .map(|a| a.definition_node_id.as_deref().unwrap())
        .collect();
    assert_eq!(
        ids2,
        ["row_obs", "post_gate", "row_obs", "post_gate"],
        "la ligne déjà confirmée avant suspension ne doit pas être dupliquée"
    );

    // 3) Verdict final success_when inconnu -> BodyClosed (step=succeeded, worker=ended, run=blocked).
    let def_term = demo_truth_definition(
        "demo.data.observe",
        &json!({"op":"eq","path":"/facts/final_ok","value":true}),
    );
    let dir3 = local_test_dir("astra-034-term").unwrap();
    let cfg3 = StoreConfig::new(dir3.path());
    let mut bench3 = DriverTestBench::new_with_definition(dir3, cfg3, Some(def_term));
    let run3 = RunId::from_u128(0xA574_0343);
    bench3.create_and_start_run(run3);
    let _ = bench3.admit_worker(run3);
    rt.block_on(drive_mechanical_run_once(&bench3.runtime, run3));
    let term_state = bench3
        .runtime
        .store
        .inspect_mechanical_replay_state(run3)
        .unwrap();
    assert_eq!(term_state.run_state, "blocked");
    assert_eq!(term_state.worker.state, "ended");
    assert_eq!(term_state.actions.len(), 1);
    let step_state3: String = bench3
        .runtime
        .store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT state FROM step_instances WHERE run_id = ?1",
                [run3.to_string()],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(step_state3, "succeeded");

    // 4) Information définitivement absente dans /input -> CancelRun et expiration restent valides.
    let mut def_missing_input = demo_truth_definition(
        "demo.data.observe",
        &json!({"op":"eq","path":"/results/gate/status","value":"succeeded"}),
    );
    *def_missing_input.get_mut("body").unwrap() = json!({
        "id": "gate",
        "kind": "choice",
        "cases": [{
            "when": {"op": "eq", "path": "/input/never_present", "value": true},
            "then": observe("a1")
        }],
        "otherwise": observe("a2")
    });
    let dir4 = local_test_dir("astra-034-cancel").unwrap();
    let cfg4 = StoreConfig::new(dir4.path());
    let mut bench4 = DriverTestBench::new_with_definition(dir4, cfg4, Some(def_missing_input));
    let run4 = RunId::from_u128(0xA574_0344);
    bench4.create_and_start_run(run4);
    let _ = bench4.admit_worker(run4);
    rt.block_on(drive_mechanical_run_once(&bench4.runtime, run4));
    let st4 = bench4
        .runtime
        .store
        .inspect_mechanical_replay_state(run4)
        .unwrap();
    assert_eq!(st4.run_state, "blocked");
    let cancel_seq = bench4.alloc_seq();
    let cancel_commit = bench4
        .runtime
        .store
        .cancel_run(CancelRunRequest {
            command_id: CommandId::from_u128(cancel_seq),
            request_id: RequestId::from_u128(cancel_seq),
            actor_id: bench4.caller.actor_id.clone(),
            authority_generation: bench4.runtime.store.active_authority_generation().unwrap(),
            run_id: run4,
            expected_revision: st4.run_revision,
            reconcile_immediately: true,
            reason: "evidence permanently missing".to_owned(),
        })
        .unwrap();
    assert!(matches!(
        cancel_commit.state,
        RunState::Cancelling | RunState::Cancelled
    ));
}

#[test]
fn t_astra_035_data_revision_ref_and_paginated_item_results_ref() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let observe = |id: &str| {
        json!({
            "id": id,
            "kind": "action",
            "operation": {"id": "demo.data.observe", "version": 1},
            "contract_profile": {"id": "demo.contract.observe", "version": 1},
            "scope_key": "selected.exports",
            "inputs": {},
            "timeout_seconds": 5,
            "max_attempts": 1,
            "retry_policy": "never"
        })
    };

    // 1) 3 lignes avec batch_size=2 : vérifie data_revision_ref dans portée ligne,
    //    item_results_ref dans after_batch, dans results.rows.outputs et dans GetRun,
    //    puis pagination avant et après réouverture SQLite.
    let mut def = demo_truth_definition(
        "demo.data.observe",
        &json!({
            "op": "all",
            "terms": [
                {"op": "exists", "path": "/results/rows/outputs/item_results_ref"},
                {"op": "eq", "path": "/results/rows/outputs/all_items_completed", "value": true}
            ]
        }),
    );
    *def.pointer_mut("/budget/max_step_activations").unwrap() = json!(50);
    *def.get_mut("body").unwrap() = json!({
        "id": "rows",
        "kind": "for_each",
        "items": {"source": "path", "path": "/input/rows"},
        "max_items": 10,
        "batch_size": 2,
        "body": {
            "id": "check_rev_ref",
            "kind": "choice",
            "cases": [{
                "when": {"op": "exists", "path": "/items/rows/data_revision_ref"},
                "then": observe("row_obs")
            }],
            "otherwise": {"id": "missing_rev", "kind": "fail", "code": "NO_REV_REF", "message": "data_revision_ref absent"}
        },
        "after_batch": {
            "id": "check_batch_ref",
            "kind": "choice",
            "cases": [{
                "when": {"op": "exists", "path": "/items/rows/batch/item_results_ref"},
                "then": observe("batch_obs")
            }],
            "otherwise": {"id": "missing_batch_ref", "kind": "fail", "code": "NO_BATCH_REF", "message": "item_results_ref absent"}
        }
    });

    let dir = local_test_dir("astra-035-pages").unwrap();
    let path = dir.path().to_path_buf();
    let mut bench =
        DriverTestBench::new_with_definition(dir, StoreConfig::new(&path), Some(def.clone()));
    let run = RunId::from_u128(0xA574_0351);
    bench.create_and_start_run_with_inputs(
        run,
        Some(serde_json::Map::from_iter([(
            "rows".to_owned(),
            json!([10, 20, 30]),
        )])),
    );
    let _ = bench.admit_worker(run);
    rt.block_on(drive_mechanical_run_once(&bench.runtime, run));
    let snap = bench
        .runtime
        .store
        .get_run_snapshot(run, bench.project, None)
        .unwrap();
    assert_eq!(snap.value.state, "succeeded");
    let cursor = snap.value.for_each_cursors.first().unwrap();
    let rev_ref = cursor.data_revision_ref.as_deref().unwrap();
    assert!(rev_ref.starts_with("pinned_input:/input/rows:"));
    let results_ref = cursor.item_results_ref.as_deref().unwrap().to_owned();
    assert!(results_ref.starts_with("obj:sha256:"));

    let p0 = bench
        .runtime
        .store
        .read_for_each_item_results_page(run, &results_ref, 0, 2)
        .unwrap();
    let p1 = bench
        .runtime
        .store
        .read_for_each_item_results_page(run, &results_ref, 2, 2)
        .unwrap();
    assert_eq!((p0.total_items, p0.items.len()), (3, 2));
    assert_eq!((p1.total_items, p1.items.len()), (3, 1));
    assert_eq!(p0.data_revision_ref, rev_ref);

    // Contrôle d'accès fail-closed pour un autre run ou une référence absente.
    let foreign = RunId::from_u128(0xA574_FFFF);
    assert!(matches!(
        bench
            .runtime
            .store
            .read_for_each_item_results_page(foreign, &results_ref, 0, 2),
        Err(StoreError::EvidenceUnavailable(_))
    ));

    // Réouverture SQLite : les pages restent strictement identiques.
    let raw = Arc::clone(&bench.runtime.store);
    let _keep = bench.dir;
    drop(bench.runtime);
    Arc::try_unwrap(raw).ok().unwrap().shutdown().unwrap();

    let reopened = UnleashStore::open(StoreConfig::new(&path)).unwrap();
    let p0_after = reopened
        .read_for_each_item_results_page(run, &results_ref, 0, 2)
        .unwrap();
    let p1_after = reopened
        .read_for_each_item_results_page(run, &results_ref, 2, 2)
        .unwrap();
    assert_eq!(p0_after, p0);
    assert_eq!(p1_after, p1);
    reopened.shutdown().unwrap();

    // 2) Collection vide [] -> item_results_ref immuable présent et page vide.
    let dir_empty = local_test_dir("astra-035-empty").unwrap();
    let cfg_empty = StoreConfig::new(dir_empty.path());
    let mut bench_e = DriverTestBench::new_with_definition(dir_empty, cfg_empty, Some(def));
    let run_e = RunId::from_u128(0xA574_0352);
    bench_e.create_and_start_run_with_inputs(
        run_e,
        Some(serde_json::Map::from_iter([("rows".to_owned(), json!([]))])),
    );
    let _ = bench_e.admit_worker(run_e);
    rt.block_on(drive_mechanical_run_once(&bench_e.runtime, run_e));
    let snap_e = bench_e
        .runtime
        .store
        .get_run_snapshot(run_e, bench_e.project, None)
        .unwrap();
    assert_eq!(snap_e.value.state, "succeeded");
    let ref_e = snap_e
        .value
        .for_each_cursors
        .first()
        .unwrap()
        .item_results_ref
        .as_deref()
        .unwrap();
    let page_e = bench_e
        .runtime
        .store
        .read_for_each_item_results_page(run_e, ref_e, 0, 10)
        .unwrap();
    assert_eq!(page_e.total_items, 0);
    assert!(page_e.items.is_empty());
}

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

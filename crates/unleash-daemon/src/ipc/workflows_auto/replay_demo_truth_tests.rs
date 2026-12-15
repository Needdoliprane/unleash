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
        let rows = if length < 5 { json!([1, 2]) } else { json!([1, 2, 3]) };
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
        let cfg = StoreConfig::new(dir.path());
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
        assert!(Bundle::pinned_run_inputs(Some(&bundle), Sha256Digest::from_bytes(b"other")).is_err());
        bundle.inputs = json!([1, 2]);
        assert!(Bundle::pinned_run_inputs(Some(&bundle), digest).is_err());
        bundle.inputs = Value::Null;
        assert_eq!(Bundle::pinned_run_inputs(Some(&bundle), digest).unwrap(), None);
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
                GuardTruth::True,
                None,
                false,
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

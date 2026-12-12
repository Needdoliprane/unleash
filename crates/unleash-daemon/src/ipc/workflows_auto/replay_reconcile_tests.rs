// SPDX-License-Identifier: Apache-2.0
// Regression at the real mechanical driver/Store seam; GUI covers public automation preparation.

fn reconciliation_bench(
    label: &str,
) -> (
    DriverTestBench,
    MechanicalReplayState,
    unleash_store::ActiveMechanicalReservation,
) {
    reconciliation_bench_with_guard(label, None)
}

fn reconciliation_bench_with_guard(
    label: &str,
    guard: Option<Value>,
) -> (
    DriverTestBench,
    MechanicalReplayState,
    unleash_store::ActiveMechanicalReservation,
) {
    use unleash_harness::templates::{GuidedTemplateId, compile_template_from_value};
    let compiled = compile_template_from_value(
        GuidedTemplateId::ReconcileCsv,
        &json!({
            "left_source": "left.csv", "right_source": "right.csv", "join_key": "id",
            "compare_columns": ["currency"], "amount_columns": ["qty"],
            "max_items": 10, "max_bytes": 10000
        }),
    )
    .unwrap();
    let mut definition: Value = serde_json::from_slice(&compiled.normalized_bytes).unwrap();
    if let Some(guard) = guard {
        *definition
            .get_mut("completion")
            .unwrap()
            .get_mut("success_when")
            .unwrap() = guard;
    }
    let dir = local_test_dir(label).unwrap();
    let cfg = StoreConfig::new(dir.path());
    let mut bench = DriverTestBench::new_with_definition(dir, cfg, Some(definition));
    let root = bench.dir.path().join("csv-sources");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(
        root.join("right.csv"),
        b"id,qty,currency\ninvoice-a,3,EUR\n",
    )
    .unwrap();
    let project = bench.project;
    let root_string = root.to_str().unwrap().to_owned();
    bench
        .runtime
        .store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            tx.execute(
                "UPDATE projects SET primary_root_path=?1 WHERE project_id=?2",
                rusqlite::params![root_string, project.to_string()],
            )?;
            Ok(())
        })
        .unwrap();
    let run = RunId::from_u128(0xD019_1501);
    bench.create_and_start_run(run);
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
    let mut state = bench
        .runtime
        .store
        .inspect_mechanical_replay_state(run)
        .unwrap();
    let left = b"id,qty,currency\ninvoice-a,2,EUR\n".to_vec();
    let data_hash = retain_test_object(
        &bench.runtime.store,
        &left,
        "automation_data_revision",
        "repaired-left",
        "content_hash",
    );
    let profile_hash = Sha256Digest::from_bytes(b"rfc4180");
    state.automation = Some(unleash_store::MechanicalAutomationInputs {
        automation_version_id: "fixture.reconciliation:v1".to_owned(),
        data_revision_id: "repaired-left".to_owned(),
        automation_mode: "replay".to_owned(),
        model_policy: "forbidden".to_owned(),
        data_content_hash: data_hash,
        parser_profile_hash: profile_hash,
        row_count: 1,
        data_bytes: left,
    });
    (bench, state, active)
}

#[test]
fn t_f019_015_repaired_csv_produces_real_report_for_completion() {
    let (bench, state, active) = reconciliation_bench("f019-reconciliation-output");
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
        "repaired CSV must actually produce the report required by its completion guard"
    );
    let snapshot = bench
        .runtime
        .store
        .get_run_snapshot(state.run_id, bench.project, None)
        .unwrap();
    let wire = serde_json::to_value(snapshot.value).unwrap();
    let outputs = wire.pointer("/replay_actions/0/outputs").unwrap();
    assert_eq!(outputs.pointer("/report_complete").unwrap(), true);
    assert_eq!(
        outputs.pointer("/all_matched").unwrap(),
        false,
        "qty 2 != 3 must remain an observed discrepancy"
    );
    assert_eq!(outputs.pointer("/summary/left_row_count").unwrap(), 1);
    assert_eq!(outputs.pointer("/summary/right_row_count").unwrap(), 1);
    assert_eq!(outputs.pointer("/summary/mismatch_count").unwrap(), 1);
    assert_eq!(
        outputs
            .pointer("/summary/amount_totals/0/delta_minor")
            .unwrap(),
        "-1"
    );
    assert!(
        outputs
            .pointer("/report_digest")
            .unwrap()
            .as_str()
            .unwrap()
            .starts_with("sha256:")
    );
    let hash: Sha256Digest = outputs
        .pointer("/report_content_hash")
        .unwrap()
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let bytes = bench
        .runtime
        .store
        .read_verified_object_bytes(hash)
        .unwrap();
    assert_eq!(Sha256Digest::from_bytes(&bytes), hash);
    let report: unleash_harness::engine::automation::replay::ReconciliationReport =
        serde_json::from_slice(&bytes).unwrap();
    assert!(report.verify_digest());
    assert_eq!(
        report.report_digest.as_prefixed_str(),
        outputs.pointer("/report_digest").unwrap().as_str().unwrap()
    );
    assert_eq!(report.discrepancies.len(), 1);
    match report.discrepancies.first().unwrap() {
        unleash_harness::engine::automation::replay::ReconciliationDiscrepancy::ColumnMismatch {
            key, column, left_value, right_value, amount_delta_minor,
        } => {
            assert_eq!(key, "invoice-a");
            assert_eq!(column, "qty");
            assert_eq!(left_value, "2");
            assert_eq!(right_value, "3");
            assert_eq!(*amount_delta_minor, Some(-1));
        }
        other => panic!("expected the actual corrected row mismatch, got {other:?}"),
    }
    assert_eq!(
        report
            .summary
            .amount_totals
            .first()
            .unwrap()
            .left_total_minor,
        2
    );
    assert_eq!(
        report
            .summary
            .amount_totals
            .first()
            .unwrap()
            .right_total_minor,
        3
    );
    let outputs = outputs.clone();
    std::fs::remove_file(bench.dir.path().join("csv-sources/right.csv")).unwrap();
    let DriverTestBench {
        runtime,
        dir,
        project,
        caller,
        mission,
        pool,
        scope_hash,
        next_seq,
    } = bench;
    let MechanicalReplayRuntime {
        store,
        subscriptions,
        last_published_seq,
        activity,
        workers,
        drain_started_tx,
        mode,
        stream_id,
    } = runtime;
    drop(store);
    let runtime = MechanicalReplayRuntime {
        store: Arc::new(UnleashStore::open(StoreConfig::new(dir.path())).unwrap()),
        subscriptions,
        last_published_seq,
        activity,
        workers,
        drain_started_tx,
        mode,
        stream_id,
    };
    let bench = DriverTestBench {
        dir,
        caller,
        project,
        mission,
        pool,
        scope_hash,
        runtime,
        next_seq,
    };
    let (_, previous, entered) = bench
        .runtime
        .store
        .enter_daemon_recovery(
            "boot-driver-reconciliation-2",
            DaemonInstanceId::from_u128(0xD019_1502),
        )
        .unwrap();
    bench
        .runtime
        .store
        .finish_daemon_recovery(previous, entered.event_id, Vec::new())
        .unwrap();
    let worker = bench
        .runtime
        .store
        .recover_or_requeue_mechanical_worker(state.run_id)
        .unwrap()
        .unwrap();
    let (admitted_worker, renewed) = bench.admit_worker(state.run_id);
    assert_eq!(admitted_worker, worker);
    assert!(renewed.fence > active.fence);
    bench
        .runtime
        .store
        .start_mechanical_replay_worker(
            worker,
            renewed.reservation_id,
            renewed.lease_id,
            renewed.fence,
        )
        .unwrap();
    let runtime = &bench.runtime;
    let reopened = runtime
        .store
        .inspect_mechanical_replay_state(state.run_id)
        .unwrap();
    assert_eq!(reopened.actions.len(), 1);
    assert_eq!(
        reopened.actions.first().unwrap().outputs.as_ref(),
        Some(&outputs)
    );
    assert!(reopened.worker.attempt_ordinal > state.worker.attempt_ordinal);
    let resumed = run_blocking_ast_replay(runtime, &reopened, &renewed, &tx);
    assert!(
        matches!(
            resumed,
            BlockingReplayOutcome::Completed {
                done: GuardTruth::True,
                ..
            }
        ),
        "confirmed report must resume without re-reading the deleted right source"
    );
    assert_eq!(
        runtime
            .store
            .inspect_mechanical_replay_state(state.run_id)
            .unwrap()
            .actions
            .len(),
        1
    );
    assert_eq!(
        runtime
            .store
            .get_run_snapshot(state.run_id, project, None)
            .unwrap()
            .value
            .replay_actions
            .len(),
        1
    );
}

#[test]
fn t_f019_015_reconcile_missing_source_is_not_observed_success() {
    let (bench, state, active) = reconciliation_bench("f019-reconciliation-missing-source");
    std::fs::remove_file(bench.dir.path().join("csv-sources/right.csv")).unwrap();
    assert_reconciliation_input_failure(&bench, &state, &active, "AUTOMATION_INPUT_INVALID");
}

#[test]
fn t_f019_m16_followup_right_source_changed_before_dispatch() {
    let (mut bench, state, active) = reconciliation_bench("m16-source-change");
    let unchanged = RunId::from_u128(0xD019_1502);
    bench.prepare_run(unchanged, None);
    std::fs::write(
        bench.dir.path().join("csv-sources/right.csv"),
        b"id,qty,currency\ninvoice-a,2,EUR\n",
    )
    .unwrap();
    let changed = RunId::from_u128(0xD019_1503);
    bench.prepare_run(changed, None);
    let preview = |run| {
        bench
            .runtime
            .store
            .get_run_snapshot(run, bench.project, None)
            .unwrap()
            .value
            .preview_digest
    };
    assert_eq!(preview(state.run_id), preview(unchanged));
    assert_ne!(preview(state.run_id), preview(changed));
    assert_reconciliation_input_failure(&bench, &state, &active, "STALE_EVIDENCE");
}

fn assert_reconciliation_input_failure(
    bench: &DriverTestBench,
    state: &MechanicalReplayState,
    active: &unleash_store::ActiveMechanicalReservation,
    expected: &str,
) {
    let (tx, mut rx) = mpsc::channel(16);
    let outcome = run_blocking_ast_replay(&bench.runtime, state, active, &tx);
    while rx.try_recv().is_ok() {}
    assert!(matches!(outcome, BlockingReplayOutcome::Failed { ref code, .. } if code == expected));
    let after = bench
        .runtime
        .store
        .inspect_mechanical_replay_state(state.run_id)
        .unwrap();
    assert_eq!(after.actions.len(), 1);
    assert_eq!(after.actions.first().unwrap().state, "observed_failure");
    assert!(after.actions.first().unwrap().outputs.is_none());
}

#[test]
fn t_f019_015_reconcile_scope_revision_refused_before_source_read() {
    let (bench, state, active) = reconciliation_bench("f019-reconciliation-scope");
    let project = bench.project;
    bench
        .runtime
        .store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            tx.execute(
                "UPDATE projects SET revision=revision+1 WHERE project_id=?1",
                [project.to_string()],
            )?;
            Ok(())
        })
        .unwrap();
    let (tx, mut rx) = mpsc::channel(16);
    let outcome = run_blocking_ast_replay(&bench.runtime, &state, &active, &tx);
    while rx.try_recv().is_ok() {}
    assert!(
        matches!(outcome, BlockingReplayOutcome::Failed { ref code, .. } if code == "PERMISSION_EXPANSION_DENIED")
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
fn t_f019_015_reconcile_preserves_false_and_unknown_completion_guards() {
    for (label, guard, expected) in [
        (
            "f019-reconciliation-done-false",
            json!({"op":"eq","path":"/results/compare/outputs/report_complete","value":false}),
            GuardTruth::False,
        ),
        (
            "f019-reconciliation-done-unknown",
            json!({"op":"eq","path":"/results/compare/outputs/unobserved","value":true}),
            GuardTruth::Unknown,
        ),
    ] {
        let (bench, state, active) = reconciliation_bench_with_guard(label, Some(guard));
        let (tx, mut rx) = mpsc::channel(16);
        let outcome = run_blocking_ast_replay(&bench.runtime, &state, &active, &tx);
        while rx.try_recv().is_ok() {}
        assert!(
            matches!(outcome, BlockingReplayOutcome::Completed { done, .. } if done == expected)
        );
        assert_eq!(
            bench
                .runtime
                .store
                .inspect_mechanical_replay_state(state.run_id)
                .unwrap()
                .actions
                .first()
                .unwrap()
                .state,
            "observed_success"
        );
    }
}

#[test]
fn t_m11_2_3_reconcile_rejects_modified_right_source_after_pinning() {
    let (bench, state, active) = reconciliation_bench("m11-reconcile-right-drift");
    // Mutate right.csv on disk AFTER preview/pinning (CreateRun) and BEFORE execution!
    let right_path = bench.dir.path().join("csv-sources").join("right.csv");
    std::fs::write(&right_path, b"id,qty,currency\ninvoice-a,999,EUR\n").unwrap();
    let (tx, mut rx) = mpsc::channel(16);
    let outcome = run_blocking_ast_replay(&bench.runtime, &state, &active, &tx);
    while rx.try_recv().is_ok() {}
    match outcome {
        BlockingReplayOutcome::Failed { code, message } => {
            assert_eq!(
                code, "STALE_EVIDENCE",
                "modified right.csv must fail fail-closed with STALE_EVIDENCE, got {code}: {message}"
            );
            assert!(
                message.contains("right.csv"),
                "message must mention right.csv, got: {message}"
            );
        }
        _ => panic!("expected Failed(STALE_EVIDENCE) when right.csv drifts after CreateRun"),
    }
}

include!("replay_demo_truth_tests.rs");

#[test]
fn t_f019_m16_followup_business_id() {
    use unleash_harness::engine::automation::csv::CsvSchema;
    use unleash_store::automations::{AutomationDataContent, ImportAutomationDataRequest};
    let (bench, state, _active) = reconciliation_bench("m16-stable-row-id");
    let store = &bench.runtime.store;
    let project = bench.project;
    store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            tx.execute(
                "INSERT INTO source_bindings VALUES ('billing',?1,'file','left.csv','active',1,0)",
                [project.to_string()],
            )?;
            Ok(())
        })
        .unwrap();
    let schema = CsvSchema {
        columns: vec![],
        row_id_column: Some("id".into()),
    };
    let bytes = canonicalize_to_vec(&schema).unwrap();
    let input = state.automation.as_ref().unwrap();
    let req = ImportAutomationDataRequest {
        command_id: CommandId::from_u128(0xd019_3030),
        request_id: RequestId::from_u128(0xd019_3031),
        actor_id: bench.caller.actor_id.clone(),
        authority_generation: store.active_authority_generation().unwrap(),
        data_revision_id: input.data_revision_id.clone(),
        source_binding_id: "billing".into(),
        parent_data_revision_id: None,
        correction_provenance_ref: None,
        schema_hash: Sha256Digest::from_bytes(&bytes),
        parser_profile_hash: input.parser_profile_hash,
        content: AutomationDataContent::ExistingLiveObject {
            content_hash: input.data_content_hash,
        },
        row_count: 1,
    };
    for replayed in [false, true] {
        assert_eq!(
            store
                .import_automation_data_with_schema(req.clone(), Some(bytes.clone()))
                .unwrap()
                .replayed,
            replayed
        );
    }
    assert!(matches!(
        store.import_automation_data(req.clone()),
        Err(unleash_store::StoreError::IdempotencyConflict { .. })
    ));
    let def = ast::decode(&serde_json::to_vec(&state.workflow_json).unwrap()).unwrap();
    let items = build_items_for_replay(store, &state, &def).unwrap();
    assert_eq!(items.first().unwrap().get("row_id").unwrap(), "invoice-a");
    store
        .tombstone_object_references(req.schema_hash, "test")
        .unwrap();
    assert!(build_items_for_replay(store, &state, &def).is_err());
}

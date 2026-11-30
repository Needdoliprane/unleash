//! Negative, cutpoint, suspect-lease and linked-run Store tests for F011-D (`REQ-TERM-010`).

use super::*;
use std::collections::HashSet;
use terminal_allocations::terminal_release_history::{
    TerminalReleaseHistoryTarget, qualify_terminal_release_history_source,
};
use terminal_allocations::terminal_release_types::{
    ResolveTerminalReleaseRequest, TerminalReleaseNativeAck, TerminalReleaseObservation,
    TerminalReleaseRecord, TerminalReleaseRequest, TerminalReleaseState,
};
use unleash_domain::{ActionState, CommandId, DaemonMode, RunId, TimestampMs};
use unleash_protocol::CommandReceipt;

struct UnknownFixture {
    store: Arc<UnleashStore>,
    clock: Arc<ManualClock>,
    caller: CallerAuthority,
    source_command: CommandId,
    source_dispatch: DispatchId,
    unknown: TerminalReleaseRecord,
    directory: Box<dyn std::fmt::Debug>,
}

struct AttestedFixture {
    store: Arc<UnleashStore>,
    clock: Arc<ManualClock>,
    caller: CallerAuthority,
    source_command: CommandId,
    source_dispatch: DispatchId,
    unknown: TerminalReleaseRecord,
    history_receipt: CommandReceipt,
    history_ref: String,
    proof_hash: Sha256Digest,
    _directory: Box<dyn std::fmt::Debug>,
}

fn launch_ready_terminal(
    store: &UnleashStore,
    clock: &ManualClock,
    preparation: TerminalAllocationPreparation,
    terminal_number: u128,
) -> TerminalAllocationRecord {
    store
        .commit_command(request(store, preparation, terminal_number))
        .unwrap();
    let allocation = read(store, terminal_number);
    clock.set_utc_ms(100);
    let launch_dispatch = dispatch(store, &allocation);
    store
        .resolve_terminal_launch(resolution(&allocation, launch_dispatch))
        .unwrap();
    let resolved = read(store, terminal_number);
    clock.set_utc_ms(105);
    let (launch, launch_phase) =
        launch_observation_state_fixture(store, &resolved, launch_dispatch, 101, 103, false);
    store
        .commit_terminal_launch_observation(launch, launch_phase)
        .unwrap();
    allocation
}

fn commit_unknown_release_observation(
    store: &UnleashStore,
    clock: &ManualClock,
    prepared: &TerminalReleaseRecord,
    first: &BrokerPhaseRequest,
    intent: &BrokerIntent,
    source_dispatch: DispatchId,
) {
    clock.set_utc_ms(205);
    let dispatched = store
        .inspect_broker_action(prepared.context.action_id)
        .unwrap()
        .unwrap();
    store
        .commit_broker_phase(BrokerPhaseRequest {
            authority_generation: prepared.context.authority_generation,
            expected_revision: dispatched.revision,
            evaluation: first.evaluation,
            phase: BrokerPhase::Observation {
                action_id: intent.action_id,
                intent_digest: intent.intent_digest,
                receipt: BrokerActionReceipt {
                    action_id: intent.action_id,
                    evaluation_id: AuthorizationEvaluationId::from_uuid(intent.action_id.as_uuid()),
                    dispatch_id: source_dispatch,
                    decision_ref: "synthetic-sqlite-release-allow".to_owned(),
                    state: ActionState::OutcomeUnknown,
                    output_digest: None,
                    enforcement_refs: vec![],
                    remote_audit_ref: None,
                    remote_audit_unavailable: false,
                    observed_at_ms: TimestampMs::new(clock.utc_ms()),
                },
                observation_revision: Revision::new(1),
                cause: BrokerObservationCause::Execution,
                reason: None,
            },
        })
        .unwrap();
}

fn prepare_unknown_release(
    observer: Arc<dyn CutpointObserver>,
    terminal_number: u128,
) -> UnknownFixture {
    let (store, _config, clock, preparation, directory) = fixture(observer);
    let allocation = launch_ready_terminal(&store, &clock, preparation, terminal_number);
    let caller = CallerAuthority {
        actor_id: allocation.context.actor_id.clone(),
        role: CallerRole::HumanOperator,
    };
    let control_revision = store
        .read_snapshot(|conn, _| {
            let rev: i64 = conn.query_row(
                "SELECT control_revision FROM terminal_sessions",
                [],
                |row| row.get(0),
            )?;
            Ok(Revision::new(u64::try_from(rev).unwrap()))
        })
        .unwrap();
    let source_command = CommandId::from_u128(terminal_number + 100);
    let release_request = TerminalReleaseRequest {
        terminal_id: allocation.context.terminal_id,
        process_run_uuid: allocation.context.process_run_uuid,
        lease_id: allocation.context.lease_id,
        fence: allocation.context.resource_fence,
    };
    clock.set_utc_ms(200);
    store
        .commit_command(CommitCommandRequest {
            actor_id: caller.actor_id.clone(),
            envelope: disposition_envelope(
                &store,
                &caller,
                release_request.terminal_id,
                control_revision,
                source_command,
                "ReleaseTerminal",
                serde_json::to_value(&release_request).unwrap(),
            ),
            target_aggregate: AggregateKind::TerminalControl,
            operation_id: None,
            receipt_state: ReceiptState::Accepted,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::PrepareTerminalRelease {
                caller: caller.clone(),
                request: release_request,
            },
            events: vec![],
            capacity_reservations: vec![],
            budget_reservations: vec![],
        })
        .unwrap();
    let prepared = disposition_release_record(&store, &caller, source_command);
    let (first, intent, source_dispatch) = disposition_release_dispatch(&store, &prepared);
    store
        .resolve_terminal_release(ResolveTerminalReleaseRequest {
            caller: caller.clone(),
            action_id: prepared.context.action_id,
            context_digest: prepared.context_digest,
            expected_revision: prepared.revision,
            dispatch_id: source_dispatch,
        })
        .unwrap();
    commit_unknown_release_observation(
        &store,
        &clock,
        &prepared,
        &first,
        &intent,
        source_dispatch,
    );
    let unknown = disposition_release_record(&store, &caller, source_command);
    UnknownFixture {
        store,
        clock,
        caller,
        source_command,
        source_dispatch,
        unknown,
        directory: Box::new(directory),
    }
}

fn prepare_attested_release(
    observer: Arc<dyn CutpointObserver>,
    terminal_number: u128,
) -> AttestedFixture {
    let u = prepare_unknown_release(observer, terminal_number);
    let store = &u.store;
    let c = &u.unknown.context;
    let target = TerminalReleaseHistoryTarget {
        project_id: PROJECT,
        terminal_id: c.terminal_id,
        process_run_uuid: c.process_run_uuid,
        action_id: c.action_id,
        dispatch_id: u.source_dispatch,
    };
    let authority = u.caller.clone();
    let source = store
        .read_snapshot(move |conn, _| {
            qualify_terminal_release_history_source(conn, &authority, target)
        })
        .unwrap();
    u.clock.set_utc_ms(210);
    let observation = TerminalReleaseObservation {
        schema_version: 1,
        ack: TerminalReleaseNativeAck {
            key: source.key,
            host_id: c.host_id,
            process_id: c.process_id,
            terminal_id: c.terminal_id,
            os_identity: c.expected_os_identity.clone(),
            durable_log_seq: 0,
            last_confirmed_input_seq: 0,
            unknown_input_seqs: vec![],
        },
        manifest_digest: Sha256Digest::from_bytes(b"sqlite-only-release-disposition-fixture"),
        captured_at_ms: TimestampMs::new(210),
    };
    let proof_hash = canonical_sha256(&observation).unwrap();
    let bytes = canonicalize_to_vec(&observation).unwrap();
    let proof = store
        .prepare_object(PrepareObjectRequest {
            object_hash: proof_hash,
            byte_length: u64::try_from(bytes.len()).unwrap(),
            media_type: "application/json".to_owned(),
            owner_kind: "action".to_owned(),
            owner_id: c.action_id.to_string(),
        })
        .unwrap();
    store.write_prepared_object_bytes(&proof, &bytes).unwrap();
    let history_envelope = disposition_envelope(
        store,
        &u.caller,
        c.terminal_id,
        c.control_revision,
        CommandId::from_u128(terminal_number + 200),
        "ReconcileProcess",
        json!({
            "kind": "attest_terminal_release",
            "terminal_id": c.terminal_id,
            "process_run_uuid": c.process_run_uuid,
            "source_action_id": c.action_id,
            "source_dispatch_id": u.source_dispatch
        }),
    );
    let history_receipt = store
        .commit_terminal_release_reconciliation(u.caller.clone(), history_envelope, Some(proof))
        .unwrap()
        .receipt()
        .clone();
    let history_ref = history_receipt.result_ref.clone().unwrap();
    AttestedFixture {
        store: u.store,
        clock: u.clock,
        caller: u.caller,
        source_command: u.source_command,
        source_dispatch: u.source_dispatch,
        unknown: u.unknown,
        history_receipt,
        history_ref,
        proof_hash,
        _directory: u.directory,
    }
}

fn dispose_envelope_for(f: &AttestedFixture, command_id: u128) -> CommandEnvelope {
    let c = &f.unknown.context;
    disposition_envelope(
        &f.store,
        &f.caller,
        c.terminal_id,
        c.control_revision,
        CommandId::from_u128(command_id),
        "ReconcileProcess",
        json!({
            "kind": "dispose_terminal_release",
            "terminal_id": c.terminal_id,
            "process_run_uuid": c.process_run_uuid,
            "source_action_id": c.action_id,
            "source_dispatch_id": f.source_dispatch,
            "source_receipt_id": c.receipt_id,
            "history_command_id": f.history_receipt.command_id,
            "history_receipt_id": f.history_receipt.receipt_id,
            "history_result_ref": f.history_ref,
            "observation_object_hash": f.proof_hash
        }),
    )
}

fn try_dispose(f: &AttestedFixture, env: CommandEnvelope) -> Result<CommitOutcome, StoreError> {
    f.store.dispose_terminal_release(f.caller.clone(), env)
}

fn set_daemon_mode(store: &UnleashStore, mode: &'static str) {
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
            tx.execute(
                "UPDATE daemon_state SET mode = ?1 WHERE singleton = 1",
                [mode],
            )?;
            Ok(())
        })
        .unwrap();
}

#[test]
fn t_f011_010_dispose_rejects_unattested_and_scope_or_authority_violations() {
    let u = prepare_unknown_release(Arc::new(NoopCutpointObserver), 0xf011_e001);
    let c = &u.unknown.context;
    let history_ref = format!(
        "terminal-release-history:{}:{}",
        c.action_id, u.source_dispatch
    );
    let unattested = disposition_envelope(
        &u.store,
        &u.caller,
        c.terminal_id,
        c.control_revision,
        CommandId::from_u128(0xf011_e010),
        "ReconcileProcess",
        json!({
            "kind": "dispose_terminal_release",
            "terminal_id": c.terminal_id,
            "process_run_uuid": c.process_run_uuid,
            "source_action_id": c.action_id,
            "source_dispatch_id": u.source_dispatch,
            "source_receipt_id": c.receipt_id,
            "history_command_id": CommandId::from_u128(0xf011_e011),
            "history_receipt_id": unleash_domain::ReceiptId::from_u128(0xf011_e012),
            "history_result_ref": history_ref,
            "observation_object_hash": Sha256Digest::from_bytes(b"missing")
        }),
    );
    let store = &u.store;
    assert!(matches!(
        store.dispose_terminal_release(u.caller.clone(), unattested),
        Err(StoreError::NotFound(_))
    ));
    assert_eq!(
        disposition_release_record(store, &u.caller, u.source_command).state,
        TerminalReleaseState::OutcomeUnknown
    );

    let f = prepare_attested_release(Arc::new(NoopCutpointObserver), 0xf011_e101);
    let stable = disposition_conserved_rows(&f.store);
    for bad_role in [
        CallerRole::Agent,
        CallerRole::Model,
        CallerRole::SystemMaintenance,
    ] {
        let bad_caller = CallerAuthority {
            actor_id: f.caller.actor_id.clone(),
            role: bad_role,
        };
        let env = dispose_envelope_for(&f, 0xf011_e201);
        assert!(matches!(
            f.store.dispose_terminal_release(bad_caller, env),
            Err(StoreError::Unauthorized(_))
        ));
    }

    let bob = CallerAuthority {
        actor_id: ActorId::new("uid:fixture-bob").unwrap(),
        role: CallerRole::HumanOperator,
    };
    let mut bob_env = dispose_envelope_for(&f, 0xf011_e202);
    bob_env.actor_ref = Some(bob.actor_id.to_string());
    assert!(matches!(
        f.store.dispose_terminal_release(bob, bob_env),
        Err(StoreError::NotFound(_))
    ));

    let mut foreign_project = dispose_envelope_for(&f, 0xf011_e203);
    foreign_project.project_id = Some(ProjectId::from_u128(999));
    assert!(matches!(
        try_dispose(&f, foreign_project),
        Err(StoreError::NotFound(_))
    ));

    let mut stale_gen = dispose_envelope_for(&f, 0xf011_e204);
    stale_gen.authority_generation = AuthorityGeneration::from_u128(0xdead_beef);
    assert!(matches!(
        try_dispose(&f, stale_gen),
        Err(StoreError::StaleAuthorityGeneration { .. })
    ));
    assert_eq!(disposition_conserved_rows(&f.store), stable);
}

#[test]
fn t_f011_010_dispose_rejects_mismatched_inputs_proof_and_idempotency_conflicts() {
    let f = prepare_attested_release(Arc::new(NoopCutpointObserver), 0xf011_e211);
    let stable = disposition_conserved_rows(&f.store);

    let mut wrong_rev = dispose_envelope_for(&f, 0xf011_e225);
    wrong_rev.expected_revision = wrong_rev.expected_revision.next();
    assert!(matches!(
        try_dispose(&f, wrong_rev),
        Err(StoreError::RevisionConflict { .. })
    ));

    let mut wrong_hash = dispose_envelope_for(&f, 0xf011_e226);
    wrong_hash.payload.insert(
        "observation_object_hash".to_owned(),
        json!(Sha256Digest::from_bytes(b"wrong-proof")),
    );
    assert!(matches!(
        try_dispose(&f, wrong_hash),
        Err(StoreError::ContractViolation { reason: None, .. })
    ));

    let mut extra_field = dispose_envelope_for(&f, 0xf011_e227);
    extra_field
        .payload
        .insert("principal_id".to_owned(), json!("forged"));
    assert!(matches!(
        try_dispose(&f, extra_field),
        Err(StoreError::InvalidArgument { .. })
    ));

    let bytes = b"unexpected-proof";
    let store = &f.store;
    let bogus = store
        .prepare_object(PrepareObjectRequest {
            object_hash: Sha256Digest::from_bytes(bytes),
            byte_length: u64::try_from(bytes.len()).unwrap(),
            media_type: "application/json".to_owned(),
            owner_kind: "action".to_owned(),
            owner_id: f.unknown.context.action_id.to_string(),
        })
        .unwrap();
    let with_proof = store.commit_terminal_release_reconciliation(
        f.caller.clone(),
        dispose_envelope_for(&f, 0xf011_e228),
        Some(bogus),
    );
    assert!(matches!(
        with_proof,
        Err(StoreError::InvalidArgument { .. })
    ));
    assert_eq!(disposition_conserved_rows(&f.store), stable);
    assert_eq!(
        disposition_release_record(&f.store, &f.caller, f.source_command).state,
        TerminalReleaseState::OutcomeUnknown
    );

    let valid = dispose_envelope_for(&f, 0xf011_e229);
    try_dispose(&f, valid.clone()).unwrap();
    let second_key = dispose_envelope_for(&f, 0xf011_e230);
    assert!(matches!(
        try_dispose(&f, second_key),
        Err(StoreError::RevisionConflict { .. })
    ));
    let mut divergent = valid;
    divergent.payload.insert(
        "observation_object_hash".to_owned(),
        json!(Sha256Digest::from_bytes(b"divergent-digest")),
    );
    assert!(matches!(
        try_dispose(&f, divergent),
        Err(StoreError::IdempotencyConflict { .. })
    ));
}

struct SingleCutpoint {
    point: StoreCutpoint,
    armed: AtomicBool,
}

impl CutpointObserver for SingleCutpoint {
    fn hit(&self, cutpoint: StoreCutpoint) -> Result<(), StoreError> {
        if cutpoint == self.point && self.armed.swap(false, Ordering::AcqRel) {
            return Err(StoreError::CutpointInjected {
                cutpoint: format!("{cutpoint:?}"),
                message: "injected disposition fault".to_owned(),
            });
        }
        Ok(())
    }
}

fn assert_disposed_snapshot(f: &AttestedFixture) {
    let c = &f.unknown.context;
    let actor = f.caller.actor_id.clone();
    let store = &f.store;
    let page = store
        .read_snapshot(move |conn, _| {
            let allowed: Option<&HashSet<ProjectId>> = None;
            terminal_allocations::read_terminal_metadata(conn, &actor, Some(PROJECT), allowed)
        })
        .unwrap();
    assert_eq!(page.items.len(), 1);
    let item = serde_json::to_value(page.items.first().unwrap()).unwrap();
    assert_eq!(item.get("lease_state"), Some(&json!("released")));
    assert_eq!(
        item.get("control_revision"),
        Some(&json!(c.control_revision.as_u64() + 1))
    );
    assert_eq!(item.get("terminal_state"), Some(&json!("ready")));
    assert_eq!(item.get("process_state"), Some(&json!("live")));
    assert_eq!(store.daemon_state().unwrap().mode, DaemonMode::Ready);
}

#[test]
fn t_f011_010_dispose_handles_suspect_expired_lease_cutpoints_modes_and_snapshot() {
    for cutpoint in [
        StoreCutpoint::C1BeforeCommandCommit,
        StoreCutpoint::C2AfterCommandCommit,
    ] {
        let fault = Arc::new(SingleCutpoint {
            point: cutpoint,
            armed: AtomicBool::new(false),
        });
        let f = prepare_attested_release(fault.clone(), 0xf011_e301);
        let store = &f.store;
        let c = &f.unknown.context;
        let lease_id = c.lease_id.to_string();
        store
            .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
                tx.execute(
                    "UPDATE resource_leases SET state = 'suspect' WHERE lease_id = ?1",
                    [lease_id],
                )?;
                Ok(())
            })
            .unwrap();
        let expired_ms = c.source_expires_at_ms.as_i64() + 60_000;
        f.clock.set_utc_ms(expired_ms);

        set_daemon_mode(&f.store, "read_only_recovery");
        let ro_env = dispose_envelope_for(&f, 0xf011_e350);
        assert!(matches!(
            try_dispose(&f, ro_env),
            Err(StoreError::RecoveryInProgress(_))
        ));
        set_daemon_mode(&f.store, "recovering");
        let rec_env = dispose_envelope_for(&f, 0xf011_e351);
        assert!(matches!(
            try_dispose(&f, rec_env),
            Err(StoreError::RecoveryInProgress(_))
        ));
        set_daemon_mode(&f.store, "ready");

        let env = dispose_envelope_for(&f, 0xf011_e352);
        fault.armed.store(true, Ordering::Release);
        assert!(matches!(
            try_dispose(&f, env.clone()),
            Err(StoreError::CutpointInjected { .. })
        ));
        let expected_before_retry = if cutpoint == StoreCutpoint::C2AfterCommandCommit {
            TerminalReleaseState::Disposed
        } else {
            TerminalReleaseState::OutcomeUnknown
        };
        assert_eq!(
            disposition_release_record(&f.store, &f.caller, f.source_command).state,
            expected_before_retry
        );
        let outcome = try_dispose(&f, env).unwrap();
        assert_eq!(
            matches!(outcome, CommitOutcome::IdempotentReplay(_)),
            cutpoint == StoreCutpoint::C2AfterCommandCommit
        );
        assert_disposed_snapshot(&f);
    }
}

fn seed_blocked_run_for_disposition(f: &AttestedFixture, run_id: RunId, with_second_barrier: bool) {
    let c = &f.unknown.context;
    let other_action = unleash_domain::ActionId::from_u128(0xf011_e451);
    let action_id = c.action_id.to_string();
    let principal = c.principal_id.to_string();
    let auth = c.authority_generation.to_string();
    let store = &f.store;
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            tx.execute(
                "INSERT INTO workflow_versions
                 (workflow_version_id, schema_version, visibility, content_hash, created_at_ms)
                 VALUES ('wf-v1', 1, 'published', ?1, ?2)",
                rusqlite::params![
                    Sha256Digest::from_bytes(b"wf-v1").as_prefixed_str(),
                    now.as_i64()
                ],
            )?;
            tx.execute(
                "INSERT INTO workflow_runs
                 (run_id, mission_id, workflow_version_id, purpose, selection_reason,
                  effective_bundle_hash, state, revision, started_at_ms)
                 VALUES (?1, ?2, 'wf-v1', 'operational', 'fixture', ?3, 'blocked', 1, ?4)",
                rusqlite::params![
                    run_id.to_string(),
                    MISSION.to_string(),
                    Sha256Digest::from_bytes(b"bundle").as_prefixed_str(),
                    now.as_i64()
                ],
            )?;
            tx.execute(
                "UPDATE actions SET run_id = ?1 WHERE action_id = ?2",
                rusqlite::params![run_id.to_string(), action_id],
            )?;
            if with_second_barrier {
                tx.execute(
                    "INSERT INTO actions
                     (action_id, origin_kind, control_principal_id, run_id, action_type,
                      payload_hash, policy_revision, authority_generation, daemon_epoch, fence,
                      state, reconcile_strategy, revision, created_at_ms, project_id, updated_at_ms)
                     VALUES (?1, 'control_plane', ?2, ?3, 'other.effect', ?4, 0, ?5, 0, 0,
                      'outcome_unknown', 'observe_then_decide', 1, ?6, ?7, ?6)",
                    rusqlite::params![
                        other_action.to_string(),
                        principal,
                        run_id.to_string(),
                        Sha256Digest::from_bytes(b"other").as_prefixed_str(),
                        auth,
                        now.as_i64(),
                        PROJECT.to_string()
                    ],
                )?;
            }
            Ok(())
        })
        .unwrap();
}

#[test]
fn t_f011_010_dispose_resolves_linked_blocked_run_and_preserves_other_barriers() {
    for with_second_barrier in [false, true] {
        let f = prepare_attested_release(Arc::new(NoopCutpointObserver), 0xf011_e401);
        let run_id = RunId::from_u128(0xf011_e450);
        seed_blocked_run_for_disposition(&f, run_id, with_second_barrier);

        let receipt = try_dispose(&f, dispose_envelope_for(&f, 0xf011_e460))
            .unwrap()
            .receipt()
            .clone();
        let expected_run_state = if with_second_barrier {
            "blocked"
        } else {
            "running"
        };
        let expected_remaining = i64::from(with_second_barrier);
        let cmd = receipt.command_id.to_string();
        let disp_seq = i64::try_from(receipt.event_cursor.sequence.as_u64()).unwrap();
        let store = &f.store;
        store
            .read_snapshot(move |conn, _| {
                let (state, rev): (String, i64) = conn.query_row(
                    "SELECT state, revision FROM workflow_runs WHERE run_id = ?1",
                    [run_id.to_string()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                assert_eq!(state, expected_run_state);
                assert_eq!(rev, 2);
                let reconciled_id: String = conn.query_row(
                    "SELECT event_id FROM events
                     WHERE event_type = 'ActionReconciled' AND command_id = ?1",
                    [&cmd],
                    |row| row.get(0),
                )?;
                let (run_seq, causation_kind, causation_id, payload_json): (
                    i64,
                    String,
                    String,
                    String,
                ) = conn.query_row(
                    "SELECT sequence, causation_kind, causation_id, payload_json FROM events
                     WHERE event_type = 'EffectOutcomeResolved' AND aggregate_id = ?1
                       AND command_id = ?2",
                    rusqlite::params![run_id.to_string(), &cmd],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )?;
                assert!(
                    run_seq > disp_seq,
                    "receipt.event_cursor must still point to TerminalReleaseDispositionRecorded"
                );
                assert_eq!(causation_kind, "event");
                assert_eq!(causation_id, reconciled_id);
                let payload: serde_json::Value = serde_json::from_str(&payload_json).unwrap();
                assert_eq!(
                    payload.get("remaining_unresolved_actions"),
                    Some(&json!(expected_remaining))
                );
                assert_eq!(
                    payload.get("new_run_state"),
                    Some(&json!(expected_run_state))
                );
                Ok(())
            })
            .unwrap();
    }
}

fn prepare_retire_resolved_after_crash(terminal_number: u128) -> UnknownFixture {
    let (store, _config, clock, preparation, directory) = fixture(Arc::new(NoopCutpointObserver));
    let allocation = launch_ready_terminal(&store, &clock, preparation, terminal_number);
    let caller = CallerAuthority {
        actor_id: allocation.context.actor_id.clone(),
        role: CallerRole::HumanOperator,
    };
    let control_revision = store
        .read_snapshot(|conn, _| {
            let rev: i64 = conn.query_row(
                "SELECT control_revision FROM terminal_sessions",
                [],
                |row| row.get(0),
            )?;
            Ok(Revision::new(u64::try_from(rev).unwrap()))
        })
        .unwrap();
    let source_command = CommandId::from_u128(terminal_number + 100);
    let release_request = TerminalReleaseRequest {
        terminal_id: allocation.context.terminal_id,
        process_run_uuid: allocation.context.process_run_uuid,
        lease_id: allocation.context.lease_id,
        fence: allocation.context.resource_fence,
    };
    clock.set_utc_ms(200);
    store
        .commit_command(CommitCommandRequest {
            actor_id: caller.actor_id.clone(),
            envelope: disposition_envelope(
                &store,
                &caller,
                release_request.terminal_id,
                control_revision,
                source_command,
                "ReleaseTerminal",
                serde_json::to_value(&release_request).unwrap(),
            ),
            target_aggregate: AggregateKind::TerminalControl,
            operation_id: None,
            receipt_state: ReceiptState::Accepted,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::PrepareTerminalRelease {
                caller: caller.clone(),
                request: release_request,
            },
            events: vec![],
            capacity_reservations: vec![],
            budget_reservations: vec![],
        })
        .unwrap();
    let prepared = disposition_release_record(&store, &caller, source_command);
    let (_, _, source_dispatch) = disposition_release_dispatch(&store, &prepared);
    store
        .resolve_terminal_release(ResolveTerminalReleaseRequest {
            caller: caller.clone(),
            action_id: prepared.context.action_id,
            context_digest: prepared.context_digest,
            expected_revision: prepared.revision,
            dispatch_id: source_dispatch,
        })
        .unwrap();
    let action_id = prepared.context.action_id.to_string();
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            tx.execute(
                "UPDATE actions
                 SET state = 'outcome_unknown',
                     reconciliation_status = 'outcome_unknown',
                     revision = revision + 1,
                     updated_at_ms = ?1
                 WHERE action_id = ?2",
                rusqlite::params![now.as_i64(), action_id],
            )?;
            Ok(())
        })
        .unwrap();
    let unknown = disposition_release_record(&store, &caller, source_command);
    UnknownFixture {
        store,
        clock,
        caller,
        source_command,
        source_dispatch,
        unknown,
        directory: Box::new(directory),
    }
}

fn attest_unknown_release(
    u: &UnknownFixture,
    command_id: u128,
    label: &[u8],
) -> (CommandReceipt, String, Sha256Digest) {
    let store = &u.store;
    let c = &u.unknown.context;
    let target = TerminalReleaseHistoryTarget {
        project_id: PROJECT,
        terminal_id: c.terminal_id,
        process_run_uuid: c.process_run_uuid,
        action_id: c.action_id,
        dispatch_id: u.source_dispatch,
    };
    let authority = u.caller.clone();
    let source = store
        .read_snapshot(move |conn, _| {
            qualify_terminal_release_history_source(conn, &authority, target)
        })
        .unwrap();
    u.clock.set_utc_ms(210);
    let observation = TerminalReleaseObservation {
        schema_version: 1,
        ack: TerminalReleaseNativeAck {
            key: source.key,
            host_id: c.host_id,
            process_id: c.process_id,
            terminal_id: c.terminal_id,
            os_identity: c.expected_os_identity.clone(),
            durable_log_seq: 0,
            last_confirmed_input_seq: 0,
            unknown_input_seqs: vec![],
        },
        manifest_digest: Sha256Digest::from_bytes(label),
        captured_at_ms: TimestampMs::new(210),
    };
    let proof_hash = canonical_sha256(&observation).unwrap();
    let bytes = canonicalize_to_vec(&observation).unwrap();
    let proof = store
        .prepare_object(PrepareObjectRequest {
            object_hash: proof_hash,
            byte_length: u64::try_from(bytes.len()).unwrap(),
            media_type: "application/json".to_owned(),
            owner_kind: "action".to_owned(),
            owner_id: c.action_id.to_string(),
        })
        .unwrap();
    store.write_prepared_object_bytes(&proof, &bytes).unwrap();
    let hist_env = disposition_envelope(
        store,
        &u.caller,
        c.terminal_id,
        c.control_revision,
        CommandId::from_u128(command_id),
        "ReconcileProcess",
        json!({
            "kind": "attest_terminal_release",
            "terminal_id": c.terminal_id,
            "process_run_uuid": c.process_run_uuid,
            "source_action_id": c.action_id,
            "source_dispatch_id": u.source_dispatch
        }),
    );
    let hist_receipt = store
        .commit_terminal_release_reconciliation(u.caller.clone(), hist_env, Some(proof))
        .unwrap()
        .receipt()
        .clone();
    let hist_ref = hist_receipt.result_ref.clone().unwrap();
    (hist_receipt, hist_ref, proof_hash)
}

#[test]
fn t_f011_010_dispose_accepts_crash_recovered_retire_resolved_intent() {
    let u = prepare_retire_resolved_after_crash(0xf011_e501);
    assert_eq!(u.unknown.state, TerminalReleaseState::RetireResolved);
    let (hist_receipt, hist_ref, proof_hash) =
        attest_unknown_release(&u, 0xf011_e701, b"crash-recovered-retire-resolved");
    let store = &u.store;
    let c = &u.unknown.context;
    let disp_env = disposition_envelope(
        store,
        &u.caller,
        c.terminal_id,
        c.control_revision,
        CommandId::from_u128(0xf011_e702),
        "ReconcileProcess",
        json!({
            "kind": "dispose_terminal_release",
            "terminal_id": c.terminal_id,
            "process_run_uuid": c.process_run_uuid,
            "source_action_id": c.action_id,
            "source_dispatch_id": u.source_dispatch,
            "source_receipt_id": c.receipt_id,
            "history_command_id": hist_receipt.command_id,
            "history_receipt_id": hist_receipt.receipt_id,
            "history_result_ref": hist_ref,
            "observation_object_hash": proof_hash
        }),
    );
    let receipt = store
        .dispose_terminal_release(u.caller.clone(), disp_env)
        .unwrap()
        .receipt()
        .clone();
    assert_eq!(receipt.state, ReceiptState::Completed);
    assert_eq!(
        disposition_release_record(store, &u.caller, u.source_command).state,
        TerminalReleaseState::Disposed
    );
}

//! T-F003-001/003/004/005/006/009: admission `SQLite`, sans réseau ni modèle.
#![expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "Fixtures et assertions synthétiques de contrat, jamais du code produit"
)]

use serde_json::{Map, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Barrier};
use unleash_domain::{
    ActorId, AttemptId, CommandId, InvocationId, InvocationState, PoolId, ProjectId, RequestId,
    ReservationId, Revision, Sequence, Sha256Digest, WaitReason,
};
use unleash_protocol::{
    CommandEnvelope, EventCausationKind, ProtocolVersion, ReasonCode, ReceiptState, Sensitivity,
};
use unleash_store::{
    AdmissionCommit, AdmissionDecision, AdmissionEligibilityObservation, AdmissionOutcome,
    AdmissionUnit, AdmissionUrgency, AggregateKind, CommandMutation, CommitCommandRequest,
    EventAppendSpec, ExecutionCheckpointObservation, ExecutionPoolParams, FenceAssertion,
    PrepareObjectRequest, PublishObjectReferenceRequest, ReadEventsOutcome, StoreConfig,
    StoreError, UnleashStore, WorkerProcessObservation, WriteCriticality,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

#[path = "common/admission_fixture.rs"]
mod admission_fixture;
use admission_fixture::{
    OTHER_PROJECT, POOL, PROJECT, next_evidence, observe, seed, seed_invocation, unit,
};

fn proposal(unit: AdmissionUnit) -> AdmissionDecision {
    AdmissionDecision::Admit {
        unit,
        deficit_deltas: BTreeMap::from([(Some(unleash_domain::ProjectId::from_uuid(PROJECT)), 0)]),
        consecutive_controls: 0,
        budgets: vec![],
    }
}

fn admit(store: &UnleashStore, object: Sha256Digest, n: u128) -> AdmissionCommit {
    observe(store, object);
    let snapshot = store.execution_admission_snapshot(POOL).unwrap();
    match store
        .commit_execution_admission(POOL, snapshot.token, move |_| Ok(proposal(unit(n))))
        .unwrap()
    {
        AdmissionOutcome::Admitted(commit) => *commit,
        other @ AdmissionOutcome::Unchanged => panic!("expected admission: {other:?}"),
    }
}

fn read_invocation_and_attempt(
    store: &UnleashStore,
    invocation: InvocationId,
    attempt: AttemptId,
) -> (String, i64, String) {
    store
        .read_snapshot(|conn, _| {
            conn.query_row(
                "SELECT i.state, i.revision, a.state FROM invocations i
                 JOIN invocation_attempts a ON a.invocation_id=i.invocation_id
                 WHERE i.invocation_id=?1 AND a.attempt_id=?2",
                rusqlite::params![invocation.to_string(), attempt.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(StoreError::from)
        })
        .unwrap()
}

fn mark_fixture_invocation_running(
    store: &UnleashStore,
    invocation: InvocationId,
    attempt: AttemptId,
) {
    let started = store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
            let invocation_rows = tx.execute(
                "UPDATE invocations SET state='running',revision=revision+1
                 WHERE invocation_id=?1 AND state='admitted'",
                [invocation.to_string()],
            )?;
            let attempt_rows = tx.execute(
                "UPDATE invocation_attempts SET state='running'
                 WHERE attempt_id=?1 AND invocation_id=?2 AND state='admitted'",
                rusqlite::params![attempt.to_string(), invocation.to_string()],
            )?;
            Ok((invocation_rows, attempt_rows))
        })
        .unwrap();
    assert_eq!(started, (1, 1));
}

#[test]
fn t_f003_001_invocation_completion_requires_durable_output() {
    let dir = local_test_dir("f003-completion-evidence").unwrap();
    let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
    let object = seed(&store, false);
    let admission = admit(&store, object, 1);
    let invocation = InvocationId::from_u128(1);
    let attempt = admission.attempt_id.unwrap();
    assert_eq!(admission.revision, Revision::new(1));
    mark_fixture_invocation_running(&store, invocation, attempt);
    let before = read_invocation_and_attempt(&store, invocation, attempt);
    assert_eq!(before, ("running".to_owned(), 2, "running".to_owned()));
    let pool = store.execution_pool_state(POOL).unwrap();
    assert_eq!(pool.current_occupation, 1);
    let read_journal = || {
        store
            .read_events(admission.event_cursor.stream_id, Sequence::new(0), 64, None)
            .unwrap()
    };
    let journal = read_journal();
    assert!(matches!(&journal, ReadEventsOutcome::Events { cursor, .. }
            if *cursor == admission.event_cursor));

    let actor = ActorId::new("admission-bench").unwrap();
    let command = CommandId::from_u128(0xf3001);
    let project = ProjectId::from_uuid(PROJECT);
    let fence = FenceAssertion {
        lease_id: admission.lease.lease_id,
        authority_generation: admission.lease.authority_generation,
        daemon_epoch: admission.lease.daemon_epoch,
        fence: admission.lease.fence,
        owner_id: admission.lease.owner_id,
    };
    let result = store.commit_command(CommitCommandRequest {
        actor_id: actor.clone(),
        envelope: CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0xf3001),
            command_id: command,
            authority_generation: fence.authority_generation,
            actor_ref: None,
            project_id: Some(project),
            aggregate_id: invocation.as_uuid(),
            expected_revision: Revision::new(2),
            command_type: "TransitionInvocation".to_owned(),
            payload: Map::from_iter([("target_state".to_owned(), json!("completed"))]),
        },
        target_aggregate: AggregateKind::Invocation,
        operation_id: None,
        receipt_state: ReceiptState::Completed,
        result_ref: None,
        retention_days_override: None,
        fence_assertion: Some(fence.clone()),
        mutation: CommandMutation::TransitionInvocation {
            invocation_id: invocation,
            target_state: InvocationState::Completed,
            wait_reason: None,
        },
        events: vec![EventAppendSpec {
            event_type: "InvocationCompleted".to_owned(),
            aggregate_type: AggregateKind::Invocation,
            aggregate_id: invocation.as_uuid(),
            aggregate_revision: Revision::new(3),
            project_id: Some(project),
            correlation_id: invocation.as_uuid(),
            causation_kind: EventCausationKind::Command,
            causation_id: None,
            payload: Map::new(),
            sensitivity: Sensitivity::Project,
            outbox_destinations: vec![],
        }],
        capacity_reservations: vec![],
        budget_reservations: vec![],
    });
    assert!(
        matches!(&result, Err(StoreError::EvidenceUnavailable(_))),
        "La clôture sans sortie ni preuve doit être refusée, reçu {result:?}"
    );
    assert_eq!(
        read_invocation_and_attempt(&store, invocation, attempt),
        before
    );
    assert_eq!(store.execution_pool_state(POOL).unwrap(), pool);
    store.validate_lease_fence(&fence).unwrap();
    assert_eq!(read_journal(), journal);
    assert!(matches!(
        store.inspect_command_receipt(&actor, command),
        Err(StoreError::NotFound(_))
    ));
    store.shutdown().unwrap();
}

fn publish_text_fixture(store: &UnleashStore, bytes: &[u8]) {
    let object_hash = Sha256Digest::from_bytes(bytes);
    let handle = store
        .prepare_object(PrepareObjectRequest {
            object_hash,
            byte_length: u64::try_from(bytes.len()).unwrap(),
            media_type: "text/plain".to_owned(),
            owner_kind: "evidence".to_owned(),
            owner_id: "fixture-text".to_owned(),
        })
        .unwrap();
    store.write_prepared_object_bytes(&handle, bytes).unwrap();
    store
        .publish_object_reference(PublishObjectReferenceRequest {
            pin_id: handle.pin_id,
            object_hash,
            object_generation: handle.object_generation,
            owner_kind: "evidence".to_owned(),
            owner_id: "fixture-text".to_owned(),
            source_field: "notes".to_owned(),
        })
        .unwrap();
}

#[test]
fn t_f003_001_records_invocation_output_candidate() {
    let dir = local_test_dir("f003-output-candidate").unwrap();
    let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
    let evidence = seed(&store, false);
    let admitted = admit(&store, evidence, 1);
    let attempt = admitted.attempt_id.unwrap();
    let (preparation, manifest) = store.claim_invocation_worker(admitted).unwrap();
    assert_eq!(preparation.attempt_id, attempt);
    assert_eq!(Sha256Digest::from_bytes(&manifest), evidence);
    let invocation = preparation.invocation_id;
    let daemon = store.daemon_state().unwrap();
    let identity = WorkerProcessObservation {
        pid: 101,
        owner_uid: daemon.owner_uid,
        boot_identity: daemon.boot_identity,
        start_identity: "synthetic-output-attempt".to_owned(),
    };
    let start = store
        .commit_invocation_worker_running(preparation.clone(), identity.clone())
        .unwrap();
    assert_ne!(start, preparation.event_cursor);
    let assert_running = |store: &UnleashStore| {
        let (invocation_state, _, attempt_state) =
            read_invocation_and_attempt(store, invocation, attempt);
        assert_eq!(invocation_state, "running");
        assert_eq!(attempt_state, "running");
        assert_eq!(
            store.execution_pool_state(POOL).unwrap().current_occupation,
            1
        );
    };
    assert_running(&store);

    let output = " {\r\n  \"z\": \"été\",\r\n  \"a\": 1.0\r\n}\r\n".as_bytes();
    let read_candidate =
        |store: &UnleashStore| store.read_invocation_output_candidate(attempt).unwrap();
    let record = |cursor, bytes: &[u8]| {
        store.record_invocation_output_candidate(
            preparation.clone(),
            cursor,
            identity.clone(),
            bytes,
        )
    };

    assert!(matches!(
        record(preparation.event_cursor, output),
        Err(StoreError::StaleFence { .. })
    ));
    assert_eq!(read_candidate(&store), None);

    let text_fixture = br#"{"already_retained_as_text":true}"#;
    publish_text_fixture(&store, text_fixture);
    assert!(matches!(
        record(start, text_fixture),
        Err(StoreError::EvidenceUnavailable(_))
    ));
    assert_eq!(read_candidate(&store), None);
    assert_eq!(
        record(start, output).unwrap(),
        Sha256Digest::from_bytes(output)
    );
    assert_eq!(
        record(start, output).unwrap(),
        Sha256Digest::from_bytes(output)
    );
    assert_eq!(read_candidate(&store).as_deref(), Some(output));
    assert!(matches!(
        record(start, br#"{"a":2}"#),
        Err(StoreError::EvidenceUnavailable(_))
    ));
    assert_eq!(read_candidate(&store).as_deref(), Some(output));
    assert_running(&store);

    let store = store.restart_same_lineage().unwrap();
    assert!(store.daemon_state().unwrap().daemon_epoch > daemon.daemon_epoch);
    assert_eq!(read_candidate(&store).as_deref(), Some(output));
    assert_running(&store);
    store.shutdown().unwrap();
}

#[test]
fn t_f003_003_five_mixed_units_share_the_sqlite_pool() {
    let dir = local_test_dir("f003-mixed").unwrap();
    let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
    let object = seed(&store, false);
    for n in 1..=5 {
        let commit = admit(&store, object, n);
        assert_eq!(commit.unit, unit(n));
        assert_eq!(
            store.execution_pool_state(POOL).unwrap().current_occupation,
            i64::try_from(n).unwrap()
        );
    }
    let snapshot = store.execution_admission_snapshot(POOL).unwrap();
    assert_eq!(snapshot.active.len(), 5);
    observe(&store, object);
    let snapshot = store.execution_admission_snapshot(POOL).unwrap();
    assert!(matches!(
        store.commit_execution_admission(POOL, snapshot.token, |_| Ok(proposal(unit(6)))),
        Err(StoreError::CapacityBlocked(_))
    ));
    assert_eq!(
        store.execution_pool_state(POOL).unwrap().current_occupation,
        5
    );
    let count:i64=store.read_snapshot(|conn,_|Ok(conn.query_row("SELECT COUNT(*) FROM events WHERE event_type IN ('InvocationAdmitted','ReplayWorkerAdmitted','ProviderProbeAdmitted')",[],|row|row.get(0))?)).unwrap();
    assert_eq!(count, 5);
}

// T-F003-003 / AC-F003-003 / REQ-AGENT-003 : occupation ≤ effective ≤ 50, défaut 5, jamais de 51e place.
#[test]
fn t_f003_003_fifty_mixed_units_fill_the_pool_and_the_fifty_first_is_refused() {
    let dir = local_test_dir("f003-mixed-fifty").unwrap();
    let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
    let object = seed(&store, false);
    // Default admission is five; fifty is the hard ceiling of the pool.
    let initial = store.execution_pool_state(POOL).unwrap();
    assert_eq!(
        (
            initial.requested_limit,
            initial.effective_limit,
            initial.hard_limit,
        ),
        (5, 5, 50)
    );
    assert_eq!(ExecutionPoolParams::default().requested_limit, 5);
    let daemon = store.daemon_state().unwrap();
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            for number in 10..54 {
                seed_invocation(tx, number, PROJECT, false, object, &daemon, now)?;
            }
            Ok(())
        })
        .unwrap();
    let raised = store
        .configure_execution_pool(ExecutionPoolParams {
            requested_limit: 50,
            ..ExecutionPoolParams::default()
        })
        .unwrap();
    assert_eq!((raised.effective_limit, raised.hard_limit), (50, 50));
    // Invocations, replay workers and probes share the same fifty places.
    let mut mixed: Vec<u128> = vec![5, 1, 3, 6, 2, 4, 8, 9];
    mixed.extend(10..54);
    let (fifty, spare) = mixed.split_at(50);
    assert_eq!(spare.len(), 2);
    for (position, number) in fifty.iter().enumerate() {
        let commit = admit(&store, object, *number);
        assert_eq!(commit.unit, unit(*number));
        let pool = store.execution_pool_state(POOL).unwrap();
        assert_eq!(
            pool.current_occupation,
            i64::try_from(position + 1).unwrap()
        );
        assert!(pool.current_occupation <= pool.effective_limit);
        assert!(pool.effective_limit <= pool.hard_limit);
    }
    observe(&store, object);
    let snapshot = store.execution_admission_snapshot(POOL).unwrap();
    let fifty_first = spare.first().copied().unwrap();
    let refused = store.commit_execution_admission(POOL, snapshot.token, move |_| {
        Ok(proposal(unit(fifty_first)))
    });
    assert!(matches!(refused, Err(StoreError::CapacityBlocked(_))));
    let full = store.execution_pool_state(POOL).unwrap();
    assert_eq!(full.current_occupation, 50);
    // Fifty-one is not a setting: the typed refusal leaves the pool exactly as it was.
    let refused = store.configure_execution_pool(ExecutionPoolParams {
        requested_limit: 51,
        ..ExecutionPoolParams::default()
    });
    assert!(
        matches!(&refused, Err(StoreError::ControlReserveIncoherent(message)) if message.as_str() == "requested_limit 51 hors [1..=50]"),
        "{refused:?}"
    );
    let unchanged = store.execution_pool_state(POOL).unwrap();
    assert_eq!(
        (
            unchanged.requested_limit,
            unchanged.effective_limit,
            unchanged.hard_limit,
            unchanged.current_occupation,
            unchanged.revision,
        ),
        (50, 50, 50, 50, full.revision)
    );
    assert_eq!(
        refused.as_ref().err().map(StoreError::reason_code),
        Some(Some(ReasonCode::ControlReserveIncoherent))
    );
    let admitted: i64 = store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM capacity_reservations WHERE state IN ('held','reconciling')",
                [],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(admitted, 50);
}

#[test]
#[expect(
    clippy::print_stderr,
    reason = "Mesures locales du cas volumineux demandées pour la remise, visibles avec --nocapture"
)]
fn t_f003_005_control_after_more_than_4096_ineligible_candidates_is_admitted() {
    let dir = local_test_dir("f003-large-queue").unwrap();
    let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
    let object = seed(&store, false);
    let daemon = store.daemon_state().unwrap();
    let seeded_at = std::time::Instant::now();
    let control = unit(20_000);
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            // Equal timestamps force the durable ID tie-break. All 4096 work
            // entries sort before the control, and none has eligibility proof.
            for number in 10_000..14_096 {
                seed_invocation(tx, number, PROJECT, false, object, &daemon, now)?;
            }
            seed_invocation(tx, 20_000, OTHER_PROJECT, true, object, &daemon, now)
        })
        .unwrap();
    let seed_elapsed = seeded_at.elapsed();
    let read_at = std::time::Instant::now();
    let snapshot = store.execution_admission_snapshot(POOL).unwrap();
    let snapshot_elapsed = read_at.elapsed();
    assert_eq!(snapshot.queued.len(), 4105);
    let control_index = snapshot
        .queued
        .iter()
        .position(|candidate| candidate.unit == control)
        .unwrap();
    assert!(control_index > 4096);
    assert!(
        snapshot
            .queued
            .iter()
            .all(|candidate| candidate.eligibility_evidence.is_none())
    );
    let candidate = snapshot.queued.get(control_index).unwrap();
    store
        .record_admission_eligibility(AdmissionEligibilityObservation {
            evidence_id: next_evidence(),
            observer_principal_id: "admission-bench".to_owned(),
            object_hash: object,
            unit: control,
            unit_revision: candidate.revision,
            source_revision: snapshot.source_revision,
            authority_generation: snapshot.authority_generation,
            daemon_epoch: snapshot.daemon_epoch,
            valid_until: unleash_domain::TimestampMs::new(i64::MAX),
            urgency: AdmissionUrgency::UrgentControl,
        })
        .unwrap();
    let eligible = store.execution_admission_snapshot(POOL).unwrap();
    let commit_at = std::time::Instant::now();
    let outcome = store
        .commit_execution_admission(POOL, eligible.token, move |current| {
            assert_eq!(current.queued.len(), 4105);
            let admissible: Vec<_> = current
                .queued
                .iter()
                .filter(|candidate| candidate.eligibility_evidence.is_some())
                .map(|candidate| candidate.unit)
                .collect();
            assert_eq!(admissible, vec![control]);
            Ok(AdmissionDecision::Admit {
                unit: control,
                deficit_deltas: BTreeMap::from([(
                    Some(unleash_domain::ProjectId::from_uuid(OTHER_PROJECT)),
                    0,
                )]),
                consecutive_controls: 0,
                budgets: vec![],
            })
        })
        .unwrap();
    let commit_elapsed = commit_at.elapsed();
    assert!(matches!(outcome, AdmissionOutcome::Admitted(ref commit) if commit.unit == control));
    let after = store.execution_admission_snapshot(POOL).unwrap();
    assert_eq!(after.queued.len(), 4104);
    assert_eq!(after.pool.current_occupation, 1);
    assert_eq!(after.pool.effective_limit, 5);
    assert!(
        after
            .queued
            .iter()
            .all(|candidate| candidate.unit != control)
    );
    eprintln!(
        "large_queue candidates=4105 control_index={control_index} seed_ms={} snapshot_ms={} commit_ms={} occupation=1 effective_limit=5",
        seed_elapsed.as_millis(),
        snapshot_elapsed.as_millis(),
        commit_elapsed.as_millis()
    );
}

#[test]
fn t_f003_003_same_last_slot_proposal_commits_once() {
    let dir = local_test_dir("f003-race").unwrap();
    let store = Arc::new(UnleashStore::open(StoreConfig::new(dir.path())).unwrap());
    let object = seed(&store, false);
    for n in 1..=4 {
        admit(&store, object, n);
    }
    // A second project in the work queue makes the deficit update observable.
    store
        .execute_in_writer_tx(WriteCriticality::Critical, |tx, _| {
            tx.execute(
                "UPDATE agents SET project_id=?1 WHERE agent_id=?2",
                rusqlite::params![OTHER_PROJECT.to_string(), Uuid::from_u128(1008).to_string()],
            )?;
            Ok(())
        })
        .unwrap();
    observe(&store, object);
    let revision = store.execution_admission_snapshot(POOL).unwrap().token;
    let barrier = Arc::new(Barrier::new(2));
    let threads: Vec<_> = (0..2)
        .map(|_| {
            let store = Arc::clone(&store);
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                store.commit_execution_admission(POOL, revision, |_| {
                    Ok(AdmissionDecision::Admit {
                        unit: unit(5),
                        deficit_deltas: BTreeMap::from([
                            (Some(unleash_domain::ProjectId::from_uuid(PROJECT)), -1),
                            (Some(unleash_domain::ProjectId::from_uuid(OTHER_PROJECT)), 1),
                        ]),
                        consecutive_controls: 0,
                        budgets: vec![],
                    })
                })
            })
        })
        .collect();
    let outcomes: Vec<_> = threads
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .collect();
    assert_eq!(outcomes.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        outcomes
            .iter()
            .filter(|result| matches!(result, Err(StoreError::RevisionConflict { .. })))
            .count(),
        1
    );
    let snapshot = store.execution_admission_snapshot(POOL).unwrap();
    assert_eq!(snapshot.pool.current_occupation, 5);
    assert_eq!(
        snapshot
            .fairness
            .get(&Some(unleash_domain::ProjectId::from_uuid(PROJECT)))
            .unwrap()
            .1,
        -1
    );
    assert_eq!(
        snapshot
            .fairness
            .get(&Some(unleash_domain::ProjectId::from_uuid(OTHER_PROJECT)))
            .unwrap()
            .1,
        1
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Oracle complet demande, absence de preuves, checkpoint, libération et nouvelle incarnation"
)]
fn t_f003_004_checkpoint_observations_precede_release_and_new_attempt() {
    let dir = local_test_dir("f003-checkpoint").unwrap();
    let config = StoreConfig::new(dir.path());
    let clock_uncertain = Arc::clone(&config.clock_uncertain);
    let store = UnleashStore::open(config).unwrap();
    let object = seed(&store, true);
    let target = admit(&store, object, 1);
    for n in 2..=5 {
        admit(&store, object, n);
    }
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
            tx.execute(
                "UPDATE invocations SET state='running',revision=revision+1 WHERE invocation_id=?1",
                [unit(1).id().to_string()],
            )?;
            tx.execute(
                "UPDATE invocation_attempts SET state='running' WHERE attempt_id=?1",
                [target.attempt_id.unwrap().to_string()],
            )?;
            Ok(())
        })
        .unwrap();
    let daemon = store.daemon_state().unwrap();
    let observation = ExecutionCheckpointObservation {
        reservation_id: target.reservation_id,
        unit: unit(1),
        unit_revision: Revision::new(2),
        lease_id: target.lease.lease_id,
        authority_generation: daemon.authority_generation,
        daemon_epoch: daemon.daemon_epoch,
        fence: target.lease.fence,
        boot_identity: daemon.boot_identity,
        checkpoint_published: next_evidence(),
        local_model_quiescent: next_evidence(),
        continuation_neutralized: next_evidence(),
        resources_disposed: next_evidence(),
    };
    observe(&store, object);
    clock_uncertain.store(true, std::sync::atomic::Ordering::Release);
    assert!(
        store
            .request_execution_checkpoint(InvocationId::from_u128(7), observation.continuation())
            .is_err()
    );
    clock_uncertain.store(false, std::sync::atomic::Ordering::Release);
    store
        .request_execution_checkpoint(InvocationId::from_u128(7), observation.continuation())
        .unwrap();
    assert!(
        store
            .request_execution_checkpoint(InvocationId::from_u128(7), observation.continuation())
            .is_err()
    );
    assert_eq!(
        store.execution_pool_state(POOL).unwrap().current_occupation,
        5
    );
    assert!(
        store
            .complete_execution_checkpoint(target.reservation_id, WaitReason::WaitingChildren)
            .is_err()
    );
    assert!(
        store
            .record_execution_checkpoint(observation.clone())
            .is_err()
    );
    // The bench is the named synthetic observer. Each fact has separate durable
    // provenance; the Store does not turn these fixtures into OS qualification.
    let proofs = [
        ("checkpoint-published", observation.checkpoint_published),
        ("local-model-quiescent", observation.local_model_quiescent),
        (
            "continuation-neutralized",
            observation.continuation_neutralized,
        ),
        ("resources-disposed", observation.resources_disposed),
    ];
    let insert = observation.clone();
    store.execute_in_writer_tx(WriteCriticality::Critical,move|tx,now|{for(role,id)in proofs{tx.execute("INSERT INTO evidence(evidence_id,kind,snapshot_ref,object_hash,producer_id,observed_at_ms,schema_version,availability) VALUES(?1,'observation',?2,?3,'admission-bench',?4,1,'available')",rusqlite::params![id.to_string(),insert.evidence_binding(role),object.to_string(),now.as_i64()])?;}Ok(())}).unwrap();
    store
        .record_execution_checkpoint(observation.clone())
        .unwrap();
    assert_eq!(
        store.execution_pool_state(POOL).unwrap().current_occupation,
        5
    );
    store
        .complete_execution_checkpoint(target.reservation_id, WaitReason::WaitingChildren)
        .unwrap();
    assert_eq!(
        store.execution_pool_state(POOL).unwrap().current_occupation,
        4
    );
    assert!(
        store
            .record_execution_checkpoint(observation.clone())
            .is_err()
    );
    store
        .requeue_checkpointed_execution(unit(1), Revision::new(3))
        .unwrap();
    let resumed = admit(&store, object, 1);
    assert_ne!(resumed.reservation_id, target.reservation_id);
    assert_ne!(resumed.attempt_id, target.attempt_id);
    assert!(resumed.lease.fence > target.lease.fence);
    assert!(matches!(
        store.record_execution_checkpoint(observation),
        Err(StoreError::StaleFence { .. })
    ));
}

#[test]
fn t_f003_006_lease_from_another_lineage_is_never_a_checkpoint_capability() {
    let dir = local_test_dir("f003-lease-lineage").unwrap();
    let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
    let object = seed(&store, false);
    let target = admit(&store, object, 1);
    let daemon = store.daemon_state().unwrap();
    let observation = ExecutionCheckpointObservation {
        reservation_id: target.reservation_id,
        unit: unit(1),
        unit_revision: target.revision,
        lease_id: target.lease.lease_id,
        authority_generation: daemon.authority_generation,
        daemon_epoch: daemon.daemon_epoch,
        fence: target.lease.fence,
        boot_identity: daemon.boot_identity,
        checkpoint_published: next_evidence(),
        local_model_quiescent: next_evidence(),
        continuation_neutralized: next_evidence(),
        resources_disposed: next_evidence(),
    };
    store.execute_in_writer_tx(WriteCriticality::Critical,move|tx,_|{
        tx.execute("INSERT INTO resource_fences(authority_generation,resource_kind,resource_key,last_fence) SELECT 'foreign-lineage',resource_kind,resource_key,fence FROM resource_leases WHERE lease_id=?1",[target.lease.lease_id.to_string()])?;
        tx.execute("UPDATE resource_leases SET authority_generation='foreign-lineage' WHERE lease_id=?1",[target.lease.lease_id.to_string()])?;Ok(())}).unwrap();
    assert!(matches!(
        store.record_execution_checkpoint(observation),
        Err(StoreError::StaleFence { .. })
    ));
    assert_eq!(
        store.execution_pool_state(POOL).unwrap().current_occupation,
        1
    );
}

#[test]
fn t_f003_006_current_lease_cannot_substitute_for_an_older_replay_activation() {
    let dir = local_test_dir("f003-activation-fence").unwrap();
    let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
    let object = seed(&store, false);
    let target = admit(&store, object, 3);
    let daemon = store.daemon_state().unwrap();
    let replacement = store
        .revoke_and_reassign_lease(
            target.lease.lease_id,
            unleash_store::AcquireLeaseRequest {
                resource_kind: target.lease.resource_kind,
                resource_key: target.lease.resource_key,
                owner_type: target.lease.owner_type,
                owner_id: target.lease.owner_id,
                ttl_ms: 60_000,
            },
        )
        .unwrap();
    let observation = ExecutionCheckpointObservation {
        reservation_id: target.reservation_id,
        unit: unit(3),
        unit_revision: target.revision,
        lease_id: replacement.lease_id,
        authority_generation: daemon.authority_generation,
        daemon_epoch: daemon.daemon_epoch,
        fence: replacement.fence,
        boot_identity: daemon.boot_identity,
        checkpoint_published: next_evidence(),
        local_model_quiescent: next_evidence(),
        continuation_neutralized: next_evidence(),
        resources_disposed: next_evidence(),
    };
    assert!(matches!(
        store.record_execution_checkpoint(observation),
        Err(StoreError::StaleFence { .. })
    ));
    assert_eq!(
        store.execution_pool_state(POOL).unwrap().current_occupation,
        1
    );
}

#[test]
fn t_f003_003_reopening_keeps_unproven_reservation_in_reconciliation() {
    let dir = local_test_dir("f003-unproven-reservation").unwrap();
    let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
    store
        .configure_execution_pool(ExecutionPoolParams::default())
        .unwrap();
    let daemon = store.daemon_state().unwrap();
    let reservation = ReservationId::from_u128(9000);
    let owner = Uuid::from_u128(9001);
    let inserted = store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            Ok(tx.execute(
                "INSERT INTO capacity_reservations
                    (reservation_id,pool_id,owner_type,owner_id,admission_class,amount,state,
                     authority_generation,daemon_epoch,created_at_ms)
                 VALUES (?1,?2,'replay_worker',?3,'work',1,'reconciling',?4,?5,?6)",
                rusqlite::params![
                    reservation.to_string(),
                    POOL.to_string(),
                    owner.to_string(),
                    daemon.authority_generation.to_string(),
                    i64::try_from(daemon.daemon_epoch.as_u64()).unwrap(),
                    now.as_i64(),
                ],
            )?)
        })
        .unwrap();
    assert_eq!(inserted, 1);
    let store = store.restart_same_lineage().unwrap();
    assert_eq!(
        store.daemon_state().unwrap().schema_version,
        unleash_store::CURRENT_SCHEMA_VERSION
    );
    assert!(matches!(
        store.execution_admission_snapshot(POOL),
        Err(StoreError::InvalidArgument { .. })
    ));
    assert!(matches!(
        store.release_capacity_reservation(reservation),
        Err(StoreError::InvalidArgument { .. })
    ));
    assert_eq!(
        store.execution_pool_state(POOL).unwrap().current_occupation,
        1
    );
    let state: (String, Option<i64>, i64, i64, i64) = store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT state,released_at_ms,
                        (SELECT COUNT(*) FROM execution_reservation_owners WHERE reservation_id=?1),
                        (SELECT COUNT(*) FROM admission_eligibility_observations),
                        (SELECT COUNT(*) FROM execution_checkpoint_observations)
                 FROM capacity_reservations WHERE reservation_id=?1",
                [reservation.to_string()],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )?)
        })
        .unwrap();
    assert_eq!(state, ("reconciling".to_owned(), None, 0, 0, 0));
    store.shutdown().unwrap();
}

#[test]
fn t_f003_006_replay_checkpoint_keeps_cursor_and_increments_activation_ordinal() {
    let dir = local_test_dir("f003-replay-checkpoint").unwrap();
    let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
    let object = seed(&store, false);
    let target = admit(&store, object, 3);
    let daemon = store.daemon_state().unwrap();
    store.execute_in_writer_tx(WriteCriticality::Critical,|tx,_|{tx.execute("UPDATE replay_workers SET state='running',revision=revision+1 WHERE replay_worker_id=?1",[unit(3).id().to_string()])?;Ok(())}).unwrap();
    let observation = ExecutionCheckpointObservation {
        reservation_id: target.reservation_id,
        unit: unit(3),
        unit_revision: Revision::new(2),
        lease_id: target.lease.lease_id,
        authority_generation: daemon.authority_generation,
        daemon_epoch: daemon.daemon_epoch,
        fence: target.lease.fence,
        boot_identity: daemon.boot_identity,
        checkpoint_published: next_evidence(),
        local_model_quiescent: next_evidence(),
        continuation_neutralized: next_evidence(),
        resources_disposed: next_evidence(),
    };
    let insert = observation.clone();
    store.execute_in_writer_tx(WriteCriticality::Critical,move|tx,now|{for(role,id)in[("checkpoint-published",insert.checkpoint_published),("local-model-quiescent",insert.local_model_quiescent),("continuation-neutralized",insert.continuation_neutralized),("resources-disposed",insert.resources_disposed)]{tx.execute("INSERT INTO evidence(evidence_id,kind,snapshot_ref,object_hash,producer_id,observed_at_ms,schema_version,availability) VALUES(?1,'observation',?2,?3,'admission-bench',?4,1,'available')",rusqlite::params![id.to_string(),insert.evidence_binding(role),object.to_string(),now.as_i64()])?;}Ok(())}).unwrap();
    store.record_execution_checkpoint(observation).unwrap();
    store
        .complete_execution_checkpoint(target.reservation_id, WaitReason::Timer)
        .unwrap();
    store
        .requeue_checkpointed_execution(unit(3), Revision::new(3))
        .unwrap();
    let resumed = admit(&store, object, 3);
    assert_ne!(resumed.reservation_id, target.reservation_id);
    assert!(resumed.lease.fence > target.lease.fence);
    let (ordinal, checkpoint, events): (i64, String, i64) = store
        .read_snapshot(|conn, _| {
            Ok((
                conn.query_row(
                    "SELECT attempt_ordinal FROM replay_workers WHERE replay_worker_id=?1",
                    [unit(3).id().to_string()],
                    |row| row.get(0),
                )?,
                conn.query_row(
                    "SELECT checkpoint_hash FROM replay_workers WHERE replay_worker_id=?1",
                    [unit(3).id().to_string()],
                    |row| row.get(0),
                )?,
                conn.query_row(
                    "SELECT COUNT(*) FROM events WHERE event_type='ReplayWorkerCheckpointed'",
                    [],
                    |row| row.get(0),
                )?,
            ))
        })
        .unwrap();
    assert_eq!(ordinal, 2);
    assert_eq!(checkpoint, object.to_string());
    assert_eq!(events, 1);
}

#[test]
fn t_f003_004_execution_release_requires_checkpoint_and_neutralization() {
    let dir = local_test_dir("f003-release-proof").unwrap();
    let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
    let pool_id = PoolId::from_u128(1);
    store
        .configure_execution_pool(ExecutionPoolParams {
            pool_id,
            ..ExecutionPoolParams::default()
        })
        .unwrap();
    let reservation_id = ReservationId::from_u128(10);
    let daemon = store.daemon_state().unwrap();
    // Intentionally incomplete historical row: neither an owner nor a checkpoint
    // is evidence that the former executor has ceased to act.
    store.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
        tx.execute("INSERT INTO capacity_reservations(reservation_id,pool_id,owner_type,owner_id,admission_class,amount,state,authority_generation,daemon_epoch,created_at_ms) VALUES (?1,?2,'provider_probe','unproven','work',1,'reconciling',?3,?4,?5)", rusqlite::params![reservation_id.to_string(), pool_id.to_string(), daemon.authority_generation.to_string(), i64::try_from(daemon.daemon_epoch.as_u64()).unwrap(), now.as_i64()]).unwrap();
        Ok(())
    }).unwrap();
    assert!(
        store.release_capacity_reservation(reservation_id).is_err(),
        "a naked release cannot attest neutralization"
    );
    assert_eq!(
        store
            .execution_pool_state(pool_id)
            .unwrap()
            .current_occupation,
        1
    );
}

#[test]
fn t_f003_005_observation_changes_invalidate_the_complete_snapshot_token() {
    let dir = local_test_dir("f003-observation-cas").unwrap();
    let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
    let object = seed(&store, false);
    let before = store.execution_admission_snapshot(POOL).unwrap();
    assert!(
        store
            .commit_execution_admission(POOL, before.token, |_| Ok(proposal(unit(1))))
            .is_err()
    );
    observe(&store, object);
    let after = store.execution_admission_snapshot(POOL).unwrap();
    assert_eq!(before.source_revision, after.source_revision);
    assert_ne!(before.token, after.token);
    assert!(matches!(
        store.commit_execution_admission(POOL, before.token, |_| Ok(proposal(unit(1)))),
        Err(StoreError::RevisionConflict { .. })
    ));
    assert_eq!(after.pool.current_occupation, 0);
}

#[test]
fn t_f003_006_stale_status_and_epoch_never_reserve() {
    let dir = local_test_dir("f003-stale-inputs").unwrap();
    let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
    let object = seed(&store, false);
    observe(&store, object);
    let before = store.execution_admission_snapshot(POOL).unwrap();
    store.execute_in_writer_tx(WriteCriticality::Critical,|tx,_|{tx.execute("UPDATE invocations SET state='cancelled',revision=revision+1 WHERE invocation_id=?1",[unit(1).id().to_string()])?;Ok(())}).unwrap();
    assert!(matches!(
        store.commit_execution_admission(POOL, before.token, |_| Ok(proposal(unit(1)))),
        Err(StoreError::RevisionConflict { .. })
    ));
    let observation = AdmissionEligibilityObservation {
        evidence_id: next_evidence(),
        observer_principal_id: "admission-bench".to_owned(),
        object_hash: object,
        unit: unit(2),
        unit_revision: Revision::INITIAL,
        source_revision: store
            .execution_admission_snapshot(POOL)
            .unwrap()
            .source_revision,
        authority_generation: before.authority_generation,
        daemon_epoch: before.daemon_epoch,
        valid_until: unleash_domain::TimestampMs::new(i64::MAX),
        urgency: AdmissionUrgency::Ordinary,
    };
    let store = store.restart_same_lineage().unwrap();
    assert!(matches!(
        store.commit_execution_admission(POOL, before.token, |_| Ok(proposal(unit(2)))),
        Err(StoreError::StaleFence { .. })
    ));
    assert!(matches!(
        store.record_admission_eligibility(observation),
        Err(StoreError::StaleFence { .. })
    ));
    assert_eq!(
        store.execution_pool_state(POOL).unwrap().current_occupation,
        0
    );
}

#[test]
fn t_f003_005_expired_or_user_claims_do_not_become_eligibility() {
    let dir = local_test_dir("f003-expired-evidence").unwrap();
    let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
    let object = seed(&store, false);
    store
        .register_principal("client", "user", "test:client")
        .unwrap();
    let snapshot = store.execution_admission_snapshot(POOL).unwrap();
    let observation = AdmissionEligibilityObservation {
        evidence_id: next_evidence(),
        observer_principal_id: "client".to_owned(),
        object_hash: object,
        unit: unit(1),
        unit_revision: Revision::INITIAL,
        source_revision: snapshot.source_revision,
        authority_generation: snapshot.authority_generation,
        daemon_epoch: snapshot.daemon_epoch,
        valid_until: unleash_domain::TimestampMs::new(i64::MAX),
        urgency: AdmissionUrgency::Ordinary,
    };
    assert!(
        store
            .record_admission_eligibility(observation.clone())
            .is_err()
    );
    let mut expired = observation;
    expired.observer_principal_id = "admission-bench".to_owned();
    expired.valid_until = unleash_domain::TimestampMs::new(0);
    assert!(store.record_admission_eligibility(expired).is_err());
    assert!(
        store
            .execution_admission_snapshot(POOL)
            .unwrap()
            .queued
            .iter()
            .all(|c| c.eligibility_evidence.is_none())
    );
}

#[test]
fn t_f003_005_snapshot_expires_without_a_write_and_old_observation_never_revives() {
    let dir = local_test_dir("f003-timed-snapshot").unwrap();
    let clock = Arc::new(unleash_testkit::ManualClock::new(1_700_000_000_000));
    let mut config = StoreConfig::new(dir.path());
    config.clock = clock.clone();
    let store = UnleashStore::open(config).unwrap();
    let object = seed(&store, false);
    observe(&store, object);
    let before = store.execution_admission_snapshot(POOL).unwrap();
    store
        .record_admission_eligibility(AdmissionEligibilityObservation {
            // Lower than the first observation ID, at the SAME clock instant:
            // insertion order must win over UUID order.
            evidence_id: Uuid::from_u128(1),
            observer_principal_id: "admission-bench".to_owned(),
            object_hash: object,
            unit: unit(1),
            unit_revision: Revision::INITIAL,
            source_revision: before.source_revision,
            authority_generation: before.authority_generation,
            daemon_epoch: before.daemon_epoch,
            valid_until: unleash_domain::TimestampMs::new(1_700_000_000_001),
            urgency: AdmissionUrgency::Ordinary,
        })
        .unwrap();
    let expiring = store.execution_admission_snapshot(POOL).unwrap();
    let decision_clock = Arc::clone(&clock);
    let expired_wait =
        store.commit_execution_admission_with_report(POOL, expiring.token, move |_| {
            decision_clock.advance_ms(1);
            Ok((AdmissionDecision::Wait, "checkpoint proposé"))
        });
    assert!(matches!(
        expired_wait,
        Err(StoreError::InvalidArgument { message, .. })
            if message == "snapshot admission expiré pendant la décision"
    ));
    let after = store.execution_admission_snapshot(POOL).unwrap();
    assert_eq!(expiring.source_revision, after.source_revision);
    assert_ne!(expiring.token, after.token);
    assert!(
        after
            .queued
            .iter()
            .find(|c| c.unit == unit(1))
            .unwrap()
            .eligibility_evidence
            .is_none()
    );
    assert!(matches!(
        store.commit_execution_admission(POOL, expiring.token, |_| Ok(proposal(unit(2)))),
        Err(StoreError::RevisionConflict { .. })
    ));
}

#[test]
fn t_f003_005_clock_rollback_during_decision_does_not_admit() {
    let dir = local_test_dir("f003-admission-clock-rollback").unwrap();
    let clock = Arc::new(unleash_testkit::ManualClock::new(1_700_000_000_000));
    let mut config = StoreConfig::new(dir.path());
    config.clock = clock.clone();
    let store = UnleashStore::open(config).unwrap();
    observe(&store, seed(&store, false));
    let before = store.execution_admission_snapshot(POOL).unwrap();
    let decision_clock = clock.clone();
    let outcome = store.commit_execution_admission(POOL, before.token, move |_| {
        decision_clock.set_utc_ms(1_699_999_999_999);
        Ok(proposal(unit(1)))
    });
    clock.set_utc_ms(1_700_000_000_000);

    let after = store.execution_admission_snapshot(POOL).unwrap();
    assert_eq!(after.pool.current_occupation, 0, "{outcome:?}");
    assert_eq!(after.token, before.token);
    assert_eq!(
        store
            .read_snapshot(|connection, _| {
                Ok(connection.query_row(
                    "SELECT (SELECT COUNT(*) FROM invocation_attempts)
                           + (SELECT COUNT(*) FROM resource_leases WHERE resource_kind='execution')
                           + (SELECT COUNT(*) FROM events WHERE event_type='InvocationAdmitted')",
                    [],
                    |row| row.get::<_, i64>(0),
                )?)
            })
            .unwrap(),
        0
    );
    assert!(matches!(outcome, Err(StoreError::InvalidArgument { .. })));
}

#[test]
fn t_f003_005_uncertain_clock_during_decision_does_not_return_wait_report() {
    use std::sync::atomic::Ordering;

    let dir = local_test_dir("f003-admission-clock-uncertain").unwrap();
    let config = StoreConfig::new(dir.path());
    let uncertain = Arc::clone(&config.clock_uncertain);
    let decision_uncertain = Arc::clone(&uncertain);
    let store = UnleashStore::open(config).unwrap();
    observe(&store, seed(&store, true));
    let before = store.execution_admission_snapshot(POOL).unwrap();
    let outcome = store.commit_execution_admission_with_report(POOL, before.token, move |_| {
        decision_uncertain.store(true, Ordering::Release);
        Ok((AdmissionDecision::Wait, "checkpoint proposal"))
    });
    assert!(uncertain.swap(false, Ordering::AcqRel));
    assert!(
        matches!(outcome, Err(StoreError::InvalidArgument { .. })),
        "{outcome:?}"
    );
    assert_eq!(
        store.execution_admission_snapshot(POOL).unwrap().token,
        before.token
    );
}

#[test]
fn t_f003_005_forward_clock_during_decision_sets_full_execution_lease() {
    let dir = local_test_dir("f003-admission-clock-forward").unwrap();
    let clock = Arc::new(unleash_testkit::ManualClock::new(1_700_000_000_000));
    let mut config = StoreConfig::new(dir.path());
    config.clock = clock.clone();
    let store = UnleashStore::open(config).unwrap();
    observe(&store, seed(&store, false));
    let before = store.execution_admission_snapshot(POOL).unwrap();
    let outcome = store
        .commit_execution_admission(POOL, before.token, move |_| {
            clock.advance_ms(9_000);
            Ok(proposal(unit(1)))
        })
        .unwrap();
    let AdmissionOutcome::Admitted(commit) = outcome else {
        panic!("Invocation did not receive a lease");
    };
    let (expires, ttl): (i64, i64) = store
        .read_snapshot(move |connection, _| {
            Ok(connection.query_row(
                "SELECT expires_at_ms, ttl_ms FROM resource_leases WHERE lease_id=?1",
                [commit.lease.lease_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .unwrap();
    assert_eq!(expires - ttl, 1_700_000_009_000);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Oracle atomique : coût insuffisant, action étrangère puis réservation positive sans effet partiel"
)]
fn t_f003_009_budget_failure_rolls_back_attempt_lease_capacity_and_deficit() {
    use unleash_domain::{AccountId, ActionId, MicrosAmount};
    use unleash_store::{
        BudgetAccountCharge, BudgetReservationRequest, BudgetScopeType, PricingCheckStatus,
    };
    let dir = local_test_dir("f003-budget-rollback").unwrap();
    let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
    let object = seed(&store, false);
    let account = AccountId::from_u128(999);
    let action = ActionId::from_u128(999);
    store
        .upsert_budget_account(
            account,
            BudgetScopeType::Global,
            "global",
            "USD",
            MicrosAmount::new(1),
        )
        .unwrap();
    let daemon = store.daemon_state().unwrap();
    store.execute_in_writer_tx(WriteCriticality::Critical,move|tx,now|{
        tx.execute("INSERT INTO actions(action_id,origin_kind,replay_worker_id,run_id,step_id,action_type,payload_hash,policy_revision,authority_generation,daemon_epoch,fence,state,reconcile_strategy,revision,created_at_ms) VALUES(?1,'replay',?2,'00000000-0000-0000-0000-0000000000c8',?2,'fixture_cost',?3,0,?4,?5,0,'prepared','observe_then_decide',0,?6)",rusqlite::params![action.to_string(),unit(3).id().to_string(),object.to_string(),daemon.authority_generation.to_string(),i64::try_from(daemon.daemon_epoch.as_u64()).unwrap(),now.as_i64()])?;Ok(())}).unwrap();
    observe(&store, object);
    let snapshot = store.execution_admission_snapshot(POOL).unwrap();
    let result = store.commit_execution_admission(POOL, snapshot.token, move |_| {
        Ok(AdmissionDecision::Admit {
            unit: unit(3),
            deficit_deltas: BTreeMap::from([(
                Some(unleash_domain::ProjectId::from_uuid(PROJECT)),
                0,
            )]),
            consecutive_controls: 0,
            budgets: vec![BudgetReservationRequest {
                action_id: action,
                model_id: "fixture".to_owned(),
                pricing_version: "zero".to_owned(),
                pricing_status: PricingCheckStatus::Valid,
                max_request_hash: object,
                charges: vec![BudgetAccountCharge {
                    account_id: account,
                    max_micros: MicrosAmount::new(2),
                }],
            }],
        })
    });
    assert!(matches!(result, Err(StoreError::BudgetExhausted { .. })));
    let counts: (i64, i64, i64, i64) = store
        .read_snapshot(|conn, _| {
            Ok((
                conn.query_row("SELECT COUNT(*) FROM capacity_reservations", [], |row| {
                    row.get(0)
                })?,
                conn.query_row("SELECT COUNT(*) FROM invocation_attempts", [], |row| {
                    row.get(0)
                })?,
                conn.query_row("SELECT COUNT(*) FROM resource_leases", [], |row| row.get(0))?,
                conn.query_row("SELECT COUNT(*) FROM execution_fairness", [], |row| {
                    row.get(0)
                })?,
            ))
        })
        .unwrap();
    assert_eq!(counts, (0, 0, 0, 0));
    assert_eq!(
        store.budget_account(account).unwrap().reserved_micros,
        MicrosAmount::ZERO
    );
    // An invocation may not charge an action belonging to the replay worker;
    // its tentatively allocated attempt must also roll back.
    let snapshot = store.execution_admission_snapshot(POOL).unwrap();
    let foreign = store.commit_execution_admission(POOL, snapshot.token, move |_| {
        Ok(AdmissionDecision::Admit {
            unit: unit(1),
            deficit_deltas: BTreeMap::from([(
                Some(unleash_domain::ProjectId::from_uuid(PROJECT)),
                0,
            )]),
            consecutive_controls: 0,
            budgets: vec![BudgetReservationRequest {
                action_id: action,
                model_id: "fixture".to_owned(),
                pricing_version: "zero".to_owned(),
                pricing_status: PricingCheckStatus::Valid,
                max_request_hash: object,
                charges: vec![BudgetAccountCharge {
                    account_id: account,
                    max_micros: MicrosAmount::new(1),
                }],
            }],
        })
    });
    assert!(matches!(foreign, Err(StoreError::InvalidArgument { .. })));
    let attempts: i64 = store
        .read_snapshot(|conn, _| {
            Ok(
                conn.query_row("SELECT COUNT(*) FROM invocation_attempts", [], |row| {
                    row.get(0)
                })?,
            )
        })
        .unwrap();
    assert_eq!(attempts, 0);
    store
        .upsert_budget_account(
            account,
            BudgetScopeType::Global,
            "global",
            "USD",
            MicrosAmount::new(5),
        )
        .unwrap();
    observe(&store, object);
    let snapshot = store.execution_admission_snapshot(POOL).unwrap();
    let funded = store
        .commit_execution_admission(POOL, snapshot.token, move |_| {
            Ok(AdmissionDecision::Admit {
                unit: unit(3),
                deficit_deltas: BTreeMap::from([(
                    Some(unleash_domain::ProjectId::from_uuid(PROJECT)),
                    0,
                )]),
                consecutive_controls: 0,
                budgets: vec![BudgetReservationRequest {
                    action_id: action,
                    model_id: "fixture".to_owned(),
                    pricing_version: "zero".to_owned(),
                    pricing_status: PricingCheckStatus::Valid,
                    max_request_hash: object,
                    charges: vec![BudgetAccountCharge {
                        account_id: account,
                        max_micros: MicrosAmount::new(2),
                    }],
                }],
            })
        })
        .unwrap();
    assert!(matches!(funded, AdmissionOutcome::Admitted(_)));
    assert_eq!(
        store.budget_account(account).unwrap().reserved_micros,
        MicrosAmount::new(2)
    );
}

// T-F003-005 — Un document d'invocation illisible ne bloque pas les autres unités.
#[test]
fn t_f003_005_unreadable_bundle_does_not_block_other_units() {
    let dir = local_test_dir("f003-unreadable-bundle").unwrap();
    let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
    let object = seed(&store, false);
    store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            let invocation = InvocationId::from_u128(1).to_string();
            // Le banc conserve également une observation textuelle. Simuler une entrée
            // incomplète dont le document pointe sur cet objet au lieu d'un bundle JSON.
            tx.execute(
                "INSERT INTO effective_bundles
                    (bundle_hash,schema_version,role_version_id,requested_model_profile_version_id,
                     allowed_model_policy_hash,initial_context_manifest_id,scope_id,scope_revision,
                     content_object_hash)
                 SELECT ?1,schema_version,role_version_id,requested_model_profile_version_id,
                        allowed_model_policy_hash,initial_context_manifest_id,scope_id,scope_revision,
                        ?1 FROM effective_bundles WHERE bundle_hash=?2",
                rusqlite::params![object.to_string(), invocation],
            )?;
            tx.execute(
                "UPDATE invocations SET effective_bundle_hash=?1 WHERE invocation_id=?2",
                rusqlite::params![object.to_string(), invocation],
            )?;
            Ok(())
        })
        .unwrap();

    let snapshot = store.execution_admission_snapshot(POOL).unwrap();
    let queued: Vec<_> = snapshot
        .queued
        .iter()
        .map(|candidate| candidate.unit)
        .collect();
    assert!(!queued.contains(&unit(1)));
    assert!(queued.contains(&unit(2)));
    assert!(queued.contains(&unit(5)));
    let commit = admit(&store, object, 2);
    assert_eq!(commit.unit, unit(2));
    assert_eq!(
        store.execution_pool_state(POOL).unwrap().current_occupation,
        1
    );
}

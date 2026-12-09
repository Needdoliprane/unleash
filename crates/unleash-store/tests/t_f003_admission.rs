// SPDX-License-Identifier: Apache-2.0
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
    StoreError, UnleashStore, VerifiedWorkerNeutralization, WorkerNeutralizationOutcome,
    WorkerProcessObservation, WriteCriticality,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

#[path = "common/admission_fixture.rs"]
mod admission_fixture;
#[path = "support/workflow_run.rs"]
mod workflow_run;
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

// T-F003-005 / AC-F003-005 / REQ-AGENT-005 — Le Store possède la définition d'une affectation en
// file : invocation `queued`, sans motif d'attente, rattachée à une tâche.
#[test]
fn t_f003_005_store_lists_only_queued_task_assignments() {
    use std::collections::BTreeSet;

    let dir = local_test_dir("f003-queued-assignments").unwrap();
    let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
    seed(&store, false);
    let assigned: InvocationId = unit(1).id().to_string().parse().unwrap();
    assert!(store.queued_task_assignments().unwrap().is_empty());
    let id = unit(1).id().to_string();
    let with_task = id.clone();
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
            let task_id = Uuid::from_u128(0x5a01).to_string();
            tx.execute(
                "INSERT INTO tasks
                    (task_id,mission_id,run_id,contract_version_id,scope_id,scope_revision,
                     state,revision)
                 VALUES (?1,'mission','00000000-0000-0000-0000-0000000000c8',
                         'fixture-contract:v1','fixture',0,'queued',1)",
                [&task_id],
            )?;
            tx.execute(
                "UPDATE invocations SET task_id=?2 WHERE invocation_id=?1",
                rusqlite::params![id, task_id],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(
        store.queued_task_assignments().unwrap(),
        BTreeSet::from([assigned])
    );
    let waiting = with_task.clone();
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
            tx.execute(
                "UPDATE invocations SET wait_reason='timer' WHERE invocation_id=?1",
                [waiting],
            )?;
            Ok(())
        })
        .unwrap();
    assert!(store.queued_task_assignments().unwrap().is_empty());
    let released = with_task;
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
            tx.execute(
                "UPDATE invocations SET wait_reason=NULL WHERE invocation_id=?1",
                [released],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(
        store.queued_task_assignments().unwrap(),
        BTreeSet::from([assigned])
    );
}

fn seed_claim_observation_fixture(
    store: &UnleashStore,
    object: Sha256Digest,
    run_id: unleash_domain::RunId,
) -> (
    unleash_domain::ActionId,
    unleash_domain::ActionId,
    unleash_domain::ActionId,
) {
    use unleash_domain::ActionId;

    store
        .register_principal("worker-agent", "agent", "agent:worker-007")
        .unwrap();
    store
        .register_principal("human-op", "user", "user:operator-007")
        .unwrap();
    store
        .register_principal("verifier-svc", "service", "service:verifier-007")
        .unwrap();
    store
        .register_principal("judge-sys", "system", "system:judge-007")
        .unwrap();
    let act_ok = ActionId::from_u128(0x7001);
    let act_fail = ActionId::from_u128(0x7002);
    let act_unk = ActionId::from_u128(0x7003);
    let lineage = store.active_authority_generation().unwrap().to_string();
    let hash = object.to_string();
    let run_str = run_id.to_string();
    store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            for (aid, state) in [
                (act_ok, "observed_success"),
                (act_fail, "observed_failure"),
                (act_unk, "outcome_unknown"),
            ] {
                tx.execute(
                    "INSERT INTO actions(
                        action_id, origin_kind, control_principal_id, run_id, action_type,
                        payload_hash, policy_revision, authority_generation, daemon_epoch, fence,
                        state, reconcile_strategy, revision, created_at_ms, updated_at_ms
                     ) VALUES(
                        ?1, 'control_plane', 'verifier-svc', ?2, 'verify',
                        ?3, 0, ?4, 1, 1, ?5, 'observe_then_decide', 1, ?6, ?6
                     )",
                    rusqlite::params![aid.to_string(), run_str, hash, lineage, state, now.as_i64()],
                )?;
            }
            Ok(())
        })
        .unwrap();
    (act_ok, act_fail, act_unk)
}

fn assert_claim_negative_cases(
    store: &UnleashStore,
    run_id: unleash_domain::RunId,
    object: Sha256Digest,
    claim_id: Uuid,
    (act_ok, act_fail, act_unk): (
        unleash_domain::ActionId,
        unleash_domain::ActionId,
        unleash_domain::ActionId,
    ),
) -> Uuid {
    use unleash_domain::TimestampMs;
    use unleash_store::{ContractualClosureRequest, TrustedObservationRecord};

    // Un agent ou un utilisateur ne peut jamais émettre une observation fiable.
    for untrusted in ["worker-agent", "human-op"] {
        let err = store
            .record_trusted_observation(TrustedObservationRecord {
                evidence_id: Uuid::from_u128(0x7102),
                run_id: Some(run_id),
                action_id: Some(act_ok),
                snapshot_ref: "snap:v1".to_owned(),
                object_hash: object,
                producer_id: untrusted.to_owned(),
                observed_at_ms: TimestampMs::new(1001),
                schema_version: 1,
            })
            .unwrap_err();
        assert_eq!(err.reason_code(), Some(ReasonCode::EvidenceUnavailable));
    }

    // Le déclencheur SQLite interdit la conversion d'un claim en observation par UPDATE.
    let trigger_err = store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            tx.execute(
                "UPDATE evidence SET kind = 'observation' WHERE evidence_id = ?1",
                [claim_id.to_string()],
            )?;
            Ok(())
        })
        .unwrap_err();
    assert!(matches!(trigger_err, StoreError::InvariantViolation(_)));

    let obs_wrong_snap = Uuid::from_u128(0x7110);
    let obs_failed = Uuid::from_u128(0x7111);
    let obs_unknown = Uuid::from_u128(0x7112);
    let obs_exact = Uuid::from_u128(0x7113);
    for (id, aid, snap) in [
        (obs_wrong_snap, act_ok, "snap:v2"),
        (obs_failed, act_fail, "snap:v1"),
        (obs_unknown, act_unk, "snap:v1"),
        (obs_exact, act_ok, "snap:v1"),
    ] {
        store
            .record_trusted_observation(TrustedObservationRecord {
                evidence_id: id,
                run_id: Some(run_id),
                action_id: Some(aid),
                snapshot_ref: snap.to_owned(),
                object_hash: object,
                producer_id: "verifier-svc".to_owned(),
                observed_at_ms: TimestampMs::new(1005),
                schema_version: 1,
            })
            .unwrap();
    }

    for (judgment_id, observations, expected) in [
        (0x7201_u128, vec![], ReasonCode::EvidenceUnavailable),
        (0x7202, vec![claim_id], ReasonCode::EvidenceUnavailable),
        (
            0x7203,
            vec![obs_wrong_snap],
            ReasonCode::EvidenceSnapshotMismatch,
        ),
        (0x7204, vec![obs_failed], ReasonCode::ClaimContradicted),
        (0x7205, vec![obs_unknown], ReasonCode::EvidenceUnavailable),
    ] {
        let err = store
            .record_contractual_closure_judgment(ContractualClosureRequest {
                judgment_evidence_id: Uuid::from_u128(judgment_id),
                run_id: Some(run_id),
                expected_snapshot_ref: "snap:v1".to_owned(),
                claim_id,
                observation_ids: observations,
                require_observation: true,
                object_hash: object,
                judge_principal_id: "judge-sys".to_owned(),
                judged_at_ms: TimestampMs::new(1010),
                schema_version: 1,
            })
            .unwrap_err();
        assert_eq!(err.reason_code(), Some(expected));
    }
    obs_exact
}

// T-F003-007 / AC-F003-007 / REQ-AGENT-007 — Un claim sans reçu durable, produit par une identité
// non fiable ou fondé sur un reçu d'un autre snapshot/échec est refusé ; seule une observation
// fiable exacte autorise un jugement distinct, conservé au redémarrage.
#[test]
fn t_f003_007_claim_without_receipt_or_wrong_snapshot_is_refused_until_exact_observation() {
    use unleash_domain::{RunId, TimestampMs};
    use unleash_store::{ContractualClosureRequest, WorkerClaimRecord};

    let dir = local_test_dir("f003-007-claims").unwrap();
    let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
    let object = seed(&store, false);
    let run_id = RunId::from_u128(0xC8);
    let actions = seed_claim_observation_fixture(&store, object, run_id);

    let claim_id = Uuid::from_u128(0x7101);
    store
        .record_worker_claim(WorkerClaimRecord {
            evidence_id: claim_id,
            run_id: Some(run_id),
            action_id: None,
            snapshot_ref: "snap:v1".to_owned(),
            object_hash: object,
            producer_id: "worker-agent".to_owned(),
            observed_at_ms: TimestampMs::new(1000),
            schema_version: 1,
        })
        .unwrap();

    let obs_exact = assert_claim_negative_cases(&store, run_id, object, claim_id, actions);

    // Observation exacte acceptée : jugement distinct durable + rejeu idempotent.
    let request = ContractualClosureRequest {
        judgment_evidence_id: Uuid::from_u128(0x7206),
        run_id: Some(run_id),
        expected_snapshot_ref: "snap:v1".to_owned(),
        claim_id,
        observation_ids: vec![obs_exact],
        require_observation: true,
        object_hash: object,
        judge_principal_id: "judge-sys".to_owned(),
        judged_at_ms: TimestampMs::new(1010),
        schema_version: 1,
    };
    let accepted = store
        .record_contractual_closure_judgment(request.clone())
        .unwrap();
    assert!(!accepted.replayed);
    let replay = store.record_contractual_closure_judgment(request).unwrap();
    assert!(replay.replayed);

    let reopened = store.restart_same_lineage().unwrap();
    let kinds: Vec<(String, String)> = reopened
        .read_snapshot(|conn, _| {
            let mut stmt = conn.prepare(
                "SELECT evidence_id, kind FROM evidence
                  WHERE evidence_id IN (?1, ?2, ?3)
                  ORDER BY kind",
            )?;
            let rows = stmt
                .query_map(
                    rusqlite::params![
                        claim_id.to_string(),
                        obs_exact.to_string(),
                        accepted.judgment_evidence_id.to_string(),
                    ],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .unwrap();
    assert_eq!(
        kinds,
        vec![
            (claim_id.to_string(), "claim".to_owned()),
            (
                accepted.judgment_evidence_id.to_string(),
                "judgment".to_owned()
            ),
            (obs_exact.to_string(), "observation".to_owned()),
        ]
    );
}

fn publish_registry_version_num(
    fixture: &workflow_run::Fixture,
    principal: &str,
    project: unleash_domain::ProjectId,
    (kind, entry, version_id, version_num): (&str, &str, &str, u32),
    document: &serde_json::Value,
) {
    let bytes = unleash_protocol::canonicalize_to_vec(document).unwrap();
    let digest = Sha256Digest::from_bytes(&bytes);
    fixture.retain_object(&bytes, "registry_version", version_id, "content_hash");
    let lineage = fixture.store.active_authority_generation().unwrap();
    let (kind, entry, version_id) = (kind.to_owned(), entry.to_owned(), version_id.to_owned());
    let principal = principal.to_owned();
    fixture
        .store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, time| {
            let discovery = format!("{version_id}-discovery");
            let evaluation = format!("{version_id}-evaluation");
            tx.execute(
                "INSERT INTO discovery_receipts
                  (discovery_receipt_id,authority_generation,decision,content_hash,created_at_ms)
                 VALUES (?1,?2,'reuse',?3,?4)",
                rusqlite::params![
                    discovery,
                    lineage.to_string(),
                    digest.to_string(),
                    time.as_i64()
                ],
            )?;
            tx.execute(
                "INSERT INTO evaluation_reports
                  (evaluation_report_id,subject_kind,subject_id,required_checks,judge_policy,
                   result,content_hash,created_at_ms)
                 VALUES (?1,?2,?3,'[]','fixture','passed',?4,?5)",
                rusqlite::params![
                    evaluation,
                    kind,
                    version_id,
                    digest.to_string(),
                    time.as_i64()
                ],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO registry_entries
                  (entry_kind,scope_kind,scope_owner_key,entry_id,state,revision)
                 VALUES (?1,'project',?2,?3,'active',1)",
                rusqlite::params![kind, project.to_string(), entry],
            )?;
            tx.execute(
                "INSERT INTO registry_versions
                  (registry_version_id,entry_kind,scope_kind,scope_owner_key,entry_id,version,
                   schema_version,content_hash,publication_state,author_principal_id,
                   discovery_receipt_id,evaluation_report_id,published_at_ms)
                 VALUES (?1,?2,'project',?3,?4,?5,1,?6,'published',?7,?8,?9,?10)",
                rusqlite::params![
                    version_id,
                    kind,
                    project.to_string(),
                    entry,
                    version_num,
                    digest.to_string(),
                    principal,
                    discovery,
                    evaluation,
                    time.as_i64(),
                ],
            )?;
            Ok(())
        })
        .unwrap();
}

fn build_late_binding_fixture(
    dir: &std::path::Path,
) -> (
    workflow_run::Fixture,
    unleash_protocol::CommandEnvelope,
    unleash_store::CallerAuthority,
    unleash_domain::ProjectId,
    serde_json::Value,
    Sha256Digest,
) {
    use serde_json::json;
    use unleash_domain::{ActorId, AgentLevel};

    let actor = ActorId::new("user:f003-008-owner").unwrap();
    let mut captured_wf = serde_json::Value::Null;
    let (fixture, create, caller) = workflow_run::prepare(
        StoreConfig::new(dir),
        actor,
        AgentLevel::N,
        |workflow, scope, project| {
            *scope.pointer_mut("/scopes/implementation").unwrap() = json!({
                "scope_id": project.to_string(),
                "scope_revision": 1
            });
            let max_steps = workflow.pointer_mut("/budget/max_step_activations");
            *max_steps.unwrap() = json!(20);
            *workflow
                .pointer_mut("/bindings/future/capability_ceiling")
                .unwrap() = json!(["fs.read"]);
            let develop = workflow.get("body").unwrap().clone();
            let mut review = develop.clone();
            let review_obj = review.as_object_mut().unwrap();
            review_obj.insert("id".to_owned(), json!("review"));
            review_obj.insert("binding".to_owned(), json!("future"));
            review_obj.insert("max_attempts".to_owned(), json!(3));
            workflow.as_object_mut().unwrap().insert(
                "body".to_owned(),
                json!({
                    "kind": "sequence",
                    "id": "main",
                    "steps": [develop, review]
                }),
            );
            captured_wf = workflow.clone();
        },
    );
    let project = create.project_id.unwrap();
    let scope_hash: Sha256Digest =
        serde_json::from_value(create.payload.get("scope_manifest_hash").unwrap().clone()).unwrap();
    (fixture, create, caller, project, captured_wf, scope_hash)
}

fn build_role_doc(
    id: &str,
    ver: u32,
    level: &str,
    (project, principal): (unleash_domain::ProjectId, &str),
    skill: &serde_json::Value,
    caps: &[&str],
) -> serde_json::Value {
    use serde_json::json;

    let mut role = workflow_run::workflow_task::fixture_role(
        id,
        &format!("{id}-v{ver}-disc"),
        level,
        project,
        principal,
    );
    let obj = role.as_object_mut().unwrap();
    obj.insert("version".to_owned(), json!(ver));
    obj.insert("entry_skill".to_owned(), skill.clone());
    obj.insert("skills".to_owned(), json!([skill]));
    obj.insert("requested_capabilities".to_owned(), json!(caps));
    role
}

fn publish_candidate_roles(
    fixture: &workflow_run::Fixture,
    principal: &str,
    project: unleash_domain::ProjectId,
    scope: &serde_json::Value,
) {
    use serde_json::json;

    let next_skill = json!({"id": "skill.fixture", "version": 2, "scope": scope});
    let bad_skill = json!({"id": "skill.bad-contract", "version": 1, "scope": scope});
    let read = ["fs.read"];
    let over = ["fs.read", "shell.exec"];
    let none: [&str; 0] = [];
    for (entry, ver_id, ver_num, level, skill, caps) in [
        (
            "role.fixture",
            "role-v2",
            2_u32,
            "N",
            &next_skill,
            read.as_slice(),
        ),
        (
            "role.fixture",
            "role-v3",
            3_u32,
            "N",
            &next_skill,
            read.as_slice(),
        ),
        (
            "role.over-cap",
            "role-over-cap-v1",
            1,
            "N",
            &next_skill,
            over.as_slice(),
        ),
        (
            "role.wrong-level",
            "role-wrong-level-v1",
            1,
            "N+1",
            &next_skill,
            none.as_slice(),
        ),
        (
            "role.bad-contract",
            "role-bad-contract-v1",
            1,
            "N",
            &bad_skill,
            none.as_slice(),
        ),
    ] {
        let doc = build_role_doc(entry, ver_num, level, (project, principal), skill, caps);
        publish_registry_version_num(
            fixture,
            principal,
            project,
            ("role", entry, ver_id, ver_num),
            &doc,
        );
    }
}

fn publish_v2_and_incompatible_candidates(
    fixture: &workflow_run::Fixture,
    principal: &str,
    project: unleash_domain::ProjectId,
    workflow_initial: &serde_json::Value,
) {
    use serde_json::json;

    let scope = json!({"kind": "project", "owner_id": project});
    let rule = json!({
        "id": "output-shape", "validator": "json_schema", "phase": "completion",
        "severity": "required", "on_unknown": "block", "parameters": {"target": "output"}
    });
    let skill_next = json!({
        "schema_version": "unleash.skill.v1", "skill_id": "skill.fixture", "version": 2,
        "scope": scope, "name": "Check v2", "description": "Compatible v2 skill.",
        "instructions": "Return a JSON object.", "input_schema": {"type": "object"},
        "output_schema": {"type": "object"}, "requested_capabilities": ["fs.read"],
        "tools": [], "resources": [], "acl": {"read_scopes": ["project"], "requested_grants": []},
        "evaluation_policy": {"required_checks": ["schema"], "judge_policy": "none"},
        "contract": {"contract_id": "contract.fixture", "version": 1, "rules": [rule]},
        "provenance": {"author": principal, "source_uri": null, "license": "Apache-2.0",
                       "discovery_receipt_id": "skill-v2-discovery", "derived_from": []}
    });
    publish_registry_version_num(
        fixture,
        principal,
        project,
        ("skill", "skill.fixture", "skill-v2", 2),
        &skill_next,
    );
    let mut bad_skill = skill_next;
    let bad_obj = bad_skill.as_object_mut().unwrap();
    bad_obj.insert("skill_id".to_owned(), json!("skill.bad-contract"));
    bad_obj.insert("version".to_owned(), json!(1));
    bad_obj.insert("output_schema".to_owned(), json!({"type": "array"}));
    *bad_skill
        .pointer_mut("/provenance/discovery_receipt_id")
        .unwrap() = json!("skill-bad-discovery");
    publish_registry_version_num(
        fixture,
        principal,
        project,
        ("skill", "skill.bad-contract", "skill-bad-v1", 1),
        &bad_skill,
    );
    publish_candidate_roles(fixture, principal, project, &scope);

    let mut next_workflow = workflow_initial.clone();
    next_workflow
        .as_object_mut()
        .unwrap()
        .insert("version".to_owned(), json!(2));
    *next_workflow
        .pointer_mut("/budget/max_step_activations")
        .unwrap() = json!(25);
    let wf_bytes = unleash_protocol::canonicalize_to_vec(&next_workflow).unwrap();
    let wf_hash = Sha256Digest::from_bytes(&wf_bytes);
    fixture.retain_object(
        &wf_bytes,
        "workflow_version",
        "fixture.prepared-workflow:v2",
        "content_hash",
    );
    fixture
        .store
        .register_workflow_version("fixture.prepared-workflow:v2", "published", wf_hash)
        .unwrap();
}

fn assert_agent_role_for_review_task(
    fixture: &workflow_run::Fixture,
    caller: &unleash_store::CallerAuthority,
    cmd_id: u128,
    agent_id: u128,
    task_id: unleash_domain::TaskId,
    expected_role: &str,
) {
    use serde_json::json;

    let mut env = fixture.envelope(
        cmd_id,
        Uuid::from_u128(agent_id),
        Revision::INITIAL,
        "CreateAgent",
    );
    env.payload = serde_json::from_value(json!({
        "mission_id": fixture.mission,
        "mission_revision": 1,
        "task_id": task_id,
        "task_revision": 1,
    }))
    .unwrap();
    fixture
        .store
        .create_agent_from_task(env, caller.clone())
        .unwrap();
    let role_ver: String = fixture
        .store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT role_version_id FROM mission_assignments WHERE agent_id = ?1",
                [Uuid::from_u128(agent_id).to_string()],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(role_ver, expected_role);
}

fn assert_review_activations_keep_late_binding(
    fixture: &workflow_run::Fixture,
    caller: &unleash_store::CallerAuthority,
    project: unleash_domain::ProjectId,
    (def_hash, bundle_hash): (Sha256Digest, Sha256Digest),
) {
    use unleash_domain::{IterationId, StepId, TaskId};

    let iter_second = IterationId::from_u128(0x8201);
    fixture
        .store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            tx.execute(
                "INSERT INTO workflow_iterations
                  (iteration_id, run_id, loop_node_id, iteration_vector, state, revision)
                 VALUES(?1, ?2, 'loop-review', '[1]', 'running', 1)",
                rusqlite::params![iter_second.to_string(), workflow_run::RUN.to_string()],
            )?;
            Ok(())
        })
        .unwrap();
    for (cmd_id, rev, step_id, task_id, attempt, iter, ag_cmd, ag_id) in [
        (
            31_u128,
            3_u64,
            0x8002_u128,
            0x8102_u128,
            1_u32,
            None,
            41_u128,
            0x8301_u128,
        ),
        (32, 4, 0x8003, 0x8103, 2, None, 42, 0x8302),
        (33, 5, 0x8004, 0x8104, 1, Some(iter_second), 43, 0x8303),
    ] {
        let mut plan = fixture.plan.clone();
        plan.daemon_epoch = fixture.store.daemon_state().unwrap().daemon_epoch;
        plan.definition_hash = def_hash;
        plan.effective_bundle_hash = bundle_hash;
        "review".clone_into(&mut plan.definition_node_id);
        plan.iteration_id = iter;
        plan.step_attempt = attempt;
        plan.step_id = StepId::from_u128(step_id);
        plan.task_id = TaskId::from_u128(task_id);
        "contract-v1".clone_into(&mut plan.contract_version_id);
        plan.scope_id = project.to_string();
        plan.scope_revision = Revision::new(1);
        let mut act = fixture.envelope(
            cmd_id,
            workflow_run::RUN.as_uuid(),
            Revision::new(rev),
            "ActivateWorkflowTask",
        );
        act.payload = serde_json::from_value(serde_json::to_value(&plan).unwrap()).unwrap();
        fixture.store.activate_workflow_task(act).unwrap();
        assert_agent_role_for_review_task(
            fixture,
            caller,
            ag_cmd,
            ag_id,
            TaskId::from_u128(task_id),
            "role-v2",
        );
    }
}

fn run_started_at_ms(store: &UnleashStore) -> i64 {
    store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT started_at_ms FROM workflow_runs WHERE run_id = ?1",
                [workflow_run::RUN.to_string()],
                |row| row.get(0),
            )?)
        })
        .unwrap()
}

fn assert_successor_run_migration_boundary(
    fixture: &workflow_run::Fixture,
    caller: &unleash_store::CallerAuthority,
    project: unleash_domain::ProjectId,
    scope_hash: Sha256Digest,
) {
    use serde_json::json;
    use unleash_domain::{RunId, RunState};
    use unleash_store::{
        AggregateKind, CommandMutation, CommitCommandRequest, LateSlotBindingRequest,
    };

    let make_successor = |cmd_id: u128, run_id: RunId| {
        let mut env = fixture.envelope(cmd_id, run_id.as_uuid(), Revision::INITIAL, "CreateRun");
        env.payload = serde_json::from_value(json!({
            "mission_id": fixture.mission,
            "mission_revision": 1,
            "workflow_version_id": "fixture.prepared-workflow:v2",
            "scope_manifest_hash": scope_hash,
            "predecessor_run_id": workflow_run::RUN,
            "selection_reason": "adopt workflow v2 after quiescence",
        }))
        .unwrap();
        env
    };
    let successor_run = RunId::from_u128(0x5902);
    assert!(matches!(
        fixture
            .store
            .create_prepared_workflow_run(make_successor(50, successor_run), caller.clone()),
        Err(StoreError::PredecessorNotTerminal { .. })
    ));

    let ended_at = unleash_domain::TimestampMs::new(run_started_at_ms(&fixture.store) + 1);
    let mut finish = fixture.envelope(
        51,
        workflow_run::RUN.as_uuid(),
        Revision::new(6),
        "FinishRun",
    );
    finish.actor_ref = Some(caller.actor_id.to_string());
    fixture
        .store
        .commit_command(CommitCommandRequest {
            actor_id: caller.actor_id.clone(),
            envelope: finish,
            target_aggregate: AggregateKind::WorkflowRun,
            operation_id: None,
            receipt_state: unleash_protocol::ReceiptState::Completed,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::TransitionWorkflowRun {
                run_id: workflow_run::RUN,
                target_state: RunState::Succeeded,
                ended_at_ms: Some(ended_at),
            },
            events: vec![],
            capacity_reservations: vec![],
            budget_reservations: vec![],
        })
        .unwrap();
    assert_eq!(
        fixture
            .store
            .bind_late_workflow_slot(LateSlotBindingRequest {
                run_id: workflow_run::RUN,
                expected_revision: Revision::new(7),
                slot_id: "future".to_owned(),
                role_id: "role.fixture".to_owned(),
                role_version: 3,
                role_scope_kind: Some("project".to_owned()),
                role_scope_owner_id: Some(project.to_string()),
                actor_id: caller.actor_id.clone(),
            })
            .unwrap_err()
            .reason_code(),
        Some(ReasonCode::TerminalImmutable)
    );
    fixture
        .store
        .create_prepared_workflow_run(make_successor(52, successor_run), caller.clone())
        .unwrap();
    assert!(matches!(
        fixture.store.create_prepared_workflow_run(
            make_successor(53, RunId::from_u128(0x5903)),
            caller.clone(),
        ),
        Err(StoreError::SuccessorExists)
    ));
}

fn assert_unbound_review_refused(
    fixture: &workflow_run::Fixture,
    project: unleash_domain::ProjectId,
    (def_hash, bundle_hash): (Sha256Digest, Sha256Digest),
) {
    use unleash_domain::{StepId, TaskId};

    let mut plan = fixture.plan.clone();
    plan.daemon_epoch = fixture.store.daemon_state().unwrap().daemon_epoch;
    plan.definition_hash = def_hash;
    plan.effective_bundle_hash = bundle_hash;
    "review".clone_into(&mut plan.definition_node_id);
    plan.step_id = StepId::from_u128(0x8001);
    plan.task_id = TaskId::from_u128(0x8101);
    "contract-v1".clone_into(&mut plan.contract_version_id);
    plan.scope_id = project.to_string();
    plan.scope_revision = Revision::new(1);
    let mut act = fixture.envelope(
        30,
        workflow_run::RUN.as_uuid(),
        Revision::new(2),
        "ActivateWorkflowTask",
    );
    act.payload = serde_json::from_value(serde_json::to_value(&plan).unwrap()).unwrap();
    assert!(matches!(
        fixture.store.activate_workflow_task(act),
        Err(StoreError::InvalidArgument { .. })
    ));
}

// T-F003-008 / AC-F003-008 / REQ-AGENT-008 — Un run actif conserve de façon immuable sa définition
// et ses bindings engagés ; un slot `late` vierge accepte une seule liaison explicite sous plafond
// avant activation, la conserve sur retry et itération, et la nouvelle définition n'est adoptée
// qu'au run successeur après quiescence terminale.
#[test]
fn t_f003_008_engaged_workflow_and_bindings_immutable_with_late_slot_under_ceiling() {
    use unleash_store::LateSlotBindingRequest;

    let dir = local_test_dir("f003-008-immutability").unwrap();
    let (fixture, create, caller, project, workflow_initial, scope_hash) =
        build_late_binding_fixture(dir.path());
    fixture
        .store
        .create_prepared_workflow_run(create, caller.clone())
        .unwrap();
    fixture
        .store
        .start_prepared_workflow_run(
            fixture.envelope(
                23,
                workflow_run::RUN.as_uuid(),
                Revision::new(1),
                "StartRun",
            ),
            caller.clone(),
        )
        .unwrap();

    let (def_hash, bundle_hash): (Sha256Digest, Sha256Digest) = fixture
        .store
        .read_snapshot(|db, _| {
            let (def, bundle): (String, String) = db.query_row(
                "SELECT v.content_hash, r.effective_bundle_hash FROM workflow_runs r
                 JOIN workflow_versions v USING(workflow_version_id) WHERE r.run_id = ?1",
                [workflow_run::RUN.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            Ok((def.parse().unwrap(), bundle.parse().unwrap()))
        })
        .unwrap();
    publish_v2_and_incompatible_candidates(
        &fixture,
        caller.actor_id.as_str(),
        project,
        &workflow_initial,
    );

    let bind_req = |rev: u64, slot: &str, role_id: &str, role_ver: u32| LateSlotBindingRequest {
        run_id: workflow_run::RUN,
        expected_revision: Revision::new(rev),
        slot_id: slot.to_owned(),
        role_id: role_id.to_owned(),
        role_version: role_ver,
        role_scope_kind: Some("project".to_owned()),
        role_scope_owner_id: Some(project.to_string()),
        actor_id: caller.actor_id.clone(),
    };
    assert_eq!(
        fixture
            .store
            .bind_late_workflow_slot(bind_req(2, "developer", "role.fixture", 2))
            .unwrap_err()
            .reason_code(),
        Some(ReasonCode::BindingAlreadyEngaged)
    );
    assert_unbound_review_refused(&fixture, project, (def_hash, bundle_hash));

    for incompatible in ["role.over-cap", "role.wrong-level", "role.bad-contract"] {
        assert_eq!(
            fixture
                .store
                .bind_late_workflow_slot(bind_req(2, "future", incompatible, 1))
                .unwrap_err()
                .reason_code(),
            Some(ReasonCode::IncompatibleRole)
        );
    }

    let bound = fixture
        .store
        .bind_late_workflow_slot(bind_req(2, "future", "role.fixture", 2))
        .unwrap();
    assert_eq!(bound.run_revision, Revision::new(3));
    assert_eq!(bound.role_version_id, "role-v2");
    assert_eq!(bound.entry_skill_version_id, "skill-v2");
    assert_eq!(bound.skill_bound_event_ids.len(), 1);
    assert_eq!(
        fixture
            .store
            .bind_late_workflow_slot(bind_req(3, "future", "role.fixture", 3))
            .unwrap_err()
            .reason_code(),
        Some(ReasonCode::BindingAlreadyEngaged)
    );

    assert_review_activations_keep_late_binding(
        &fixture,
        &caller,
        project,
        (def_hash, bundle_hash),
    );
    assert_successor_run_migration_boundary(&fixture, &caller, project, scope_hash);
}

fn mark_unit_running(store: &UnleashStore, commit: &AdmissionCommit) -> Revision {
    let unit_id = commit.unit.id().to_string();
    let unit = commit.unit;
    let attempt_id = commit.attempt_id.map(|id| id.to_string());
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
            let (table, key) = match unit {
                AdmissionUnit::Invocation(_) => ("invocations", "invocation_id"),
                AdmissionUnit::Replay(_) => ("replay_workers", "replay_worker_id"),
                AdmissionUnit::Probe(_) => ("provider_probes", "probe_id"),
            };
            tx.execute(
                &format!("UPDATE {table} SET state='running',revision=revision+1 WHERE {key}=?1"),
                [&unit_id],
            )?;
            if let Some(attempt) = attempt_id {
                tx.execute(
                    "UPDATE invocation_attempts SET state='running' WHERE attempt_id=?1",
                    [attempt],
                )?;
            }
            Ok(())
        })
        .unwrap();
    commit.revision.next()
}

fn prepare_checkpoint_observation(
    store: &UnleashStore,
    commit: &AdmissionCommit,
    running_revision: Revision,
    object: Sha256Digest,
) -> ExecutionCheckpointObservation {
    let daemon = store.daemon_state().unwrap();
    let observation = ExecutionCheckpointObservation {
        reservation_id: commit.reservation_id,
        unit: commit.unit,
        unit_revision: running_revision,
        lease_id: commit.lease.lease_id,
        authority_generation: daemon.authority_generation,
        daemon_epoch: daemon.daemon_epoch,
        fence: commit.lease.fence,
        boot_identity: daemon.boot_identity,
        checkpoint_published: next_evidence(),
        local_model_quiescent: next_evidence(),
        continuation_neutralized: next_evidence(),
        resources_disposed: next_evidence(),
    };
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
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            for (role, id) in proofs {
                tx.execute(
                    "INSERT INTO evidence
                      (evidence_id,kind,snapshot_ref,object_hash,producer_id,observed_at_ms,
                       schema_version,availability)
                     VALUES(?1,'observation',?2,?3,'admission-bench',?4,1,'available')",
                    rusqlite::params![
                        id.to_string(),
                        insert.evidence_binding(role),
                        object.to_string(),
                        now.as_i64(),
                    ],
                )?;
            }
            Ok(())
        })
        .unwrap();
    observation
}

fn checkpoint_and_release_unit(
    store: &UnleashStore,
    commit: &AdmissionCommit,
    object: Sha256Digest,
    reason: WaitReason,
) -> ExecutionCheckpointObservation {
    let running_rev = mark_unit_running(store, commit);
    let observation = prepare_checkpoint_observation(store, commit, running_rev, object);
    store
        .record_execution_checkpoint(observation.clone())
        .unwrap();
    store
        .complete_execution_checkpoint(commit.reservation_id, reason)
        .unwrap();
    observation
}

fn assert_event_prefix_occupation_bounds(store: &UnleashStore, expected_max: i64) {
    let events: Vec<String> = store
        .read_snapshot(|conn, _| {
            let mut stmt = conn.prepare(
                "SELECT event_type FROM events
                  WHERE event_type IN (
                      'InvocationAdmitted', 'ReplayWorkerAdmitted', 'ProviderProbeAdmitted',
                      'InvocationCheckpointed', 'ReplayWorkerCheckpointed',
                      'ProviderProbeCheckpointed'
                  )
                  ORDER BY sequence ASC",
            )?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .unwrap();
    let mut occ = 0_i64;
    let mut max_occ = 0_i64;
    for kind in events {
        if kind.ends_with("Admitted") {
            occ += 1;
        } else {
            occ -= 1;
        }
        assert!(occ >= 0, "occupation must never go negative");
        assert!(occ <= 50, "prefix {occ} exceeded hard ceiling 50");
        max_occ = max_occ.max(occ);
    }
    assert_eq!(max_occ, expected_max);
}

fn pool_occ(store: &UnleashStore) -> i64 {
    store.execution_pool_state(POOL).unwrap().current_occupation
}

fn assert_frozen_during_drain(store: &UnleashStore, object: Sha256Digest, candidate: u128) {
    observe(store, object);
    let snap = store.execution_admission_snapshot(POOL).unwrap();
    assert!(matches!(
        store.commit_execution_admission(POOL, snap.token, move |_| Ok(proposal(unit(candidate)))),
        Err(StoreError::CapacityBlocked(_))
    ));
    let state = store.execution_pool_state(POOL).unwrap();
    assert!(state.admissions_frozen && state.draining_to_limit);
    assert_eq!(state.effective_limit, 50);
}

fn admit_control(store: &UnleashStore, object: Sha256Digest, n: u128) -> AdmissionCommit {
    observe(store, object);
    let snapshot = store.execution_admission_snapshot(POOL).unwrap();
    let burst = snapshot.consecutive_controls.saturating_add(1);
    let decision = AdmissionDecision::Admit {
        unit: unit(n),
        deficit_deltas: BTreeMap::from([(
            Some(unleash_domain::ProjectId::from_uuid(OTHER_PROJECT)),
            0,
        )]),
        consecutive_controls: burst,
        budgets: vec![],
    };
    match store
        .commit_execution_admission(POOL, snapshot.token, move |_| Ok(decision))
        .unwrap()
    {
        AdmissionOutcome::Admitted(commit) => *commit,
        other @ AdmissionOutcome::Unchanged => panic!("expected control admission: {other:?}"),
    }
}

// T-F003-003 / AC-F003-003 / REQ-AGENT-003 — Charge mixte 5 -> 50, 51e refusée, baisse 50 -> 5
// avec gel des admissions pendant tout le drainage, bascule atomique à 5 et borne respectée sur
// chaque préfixe durable.
#[test]
fn t_f003_003_mixed_load_five_to_fifty_and_drain_fifty_to_five_enforces_prefix_limit() {
    let dir = local_test_dir("f003-003-drain-50-to-5").unwrap();
    let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
    let object = seed(&store, false);
    let daemon = store.daemon_state().unwrap();
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            for number in 10..55 {
                seed_invocation(tx, number, PROJECT, false, object, &daemon, now)?;
            }
            Ok(())
        })
        .unwrap();

    // 1) Charge mixte à C=5 (invocations + replay workers + probe), 6e refusée.
    let mut active = Vec::new();
    for number in [1_u128, 2, 3, 4, 5] {
        active.push(admit(&store, object, number));
    }
    observe(&store, object);
    let snap = store.execution_admission_snapshot(POOL).unwrap();
    assert!(matches!(
        store.commit_execution_admission(POOL, snap.token, |_| Ok(proposal(unit(6)))),
        Err(StoreError::CapacityBlocked(_))
    ));

    // 2) Hausse à C=50, occupation mixte complète, 51e refusée.
    store
        .configure_execution_pool(ExecutionPoolParams {
            requested_limit: 50,
            ..ExecutionPoolParams::default()
        })
        .unwrap();
    for number in [6_u128, 8, 9].into_iter().chain(10..52) {
        active.push(admit(&store, object, number));
    }
    assert_eq!(active.len(), 50);
    assert_eq!(pool_occ(&store), 50);
    observe(&store, object);
    let snap = store.execution_admission_snapshot(POOL).unwrap();
    assert!(matches!(
        store.commit_execution_admission(POOL, snap.token, |_| Ok(proposal(unit(52)))),
        Err(StoreError::CapacityBlocked(_))
    ));

    // 3) Baisse 50 -> 5 : draining_to_limit + gel des nouvelles admissions jusqu'à occupation <= 5.
    let draining = store
        .configure_execution_pool(ExecutionPoolParams {
            requested_limit: 5,
            ..ExecutionPoolParams::default()
        })
        .unwrap();
    assert_eq!(
        (
            draining.requested_limit,
            draining.effective_limit,
            draining.admissions_frozen,
            draining.draining_to_limit,
        ),
        (5, 50, true, true)
    );
    for idx in 0..45 {
        if matches!(idx, 0 | 10 | 25 | 44) {
            assert_frozen_during_drain(&store, object, 52);
        }
        let seat = active.pop().unwrap();
        checkpoint_and_release_unit(&store, &seat, object, WaitReason::WaitingChildren);
    }

    // 4) Bascule atomique dès que l'occupation atteint 5 : effective_limit=5 et levée du gel.
    let flipped = store.execution_pool_state(POOL).unwrap();
    assert_eq!(
        (
            flipped.current_occupation,
            flipped.requested_limit,
            flipped.effective_limit,
            flipped.admissions_frozen,
            flipped.draining_to_limit,
        ),
        (5, 5, 5, false, false)
    );
    let fifth = active.pop().unwrap();
    checkpoint_and_release_unit(&store, &fifth, object, WaitReason::WaitingChildren);
    assert_eq!(admit(&store, object, 52).unit, unit(52));
    assert_eq!(pool_occ(&store), 5);
    observe(&store, object);
    let snap = store.execution_admission_snapshot(POOL).unwrap();
    assert!(matches!(
        store.commit_execution_admission(POOL, snap.token, |_| Ok(proposal(unit(53)))),
        Err(StoreError::CapacityBlocked(_))
    ));
    assert_event_prefix_occupation_bounds(&store, 50);
}

fn attach_inflight_local_model_call(
    store: &UnleashStore,
    commit: &AdmissionCommit,
    invocation_number: u128,
    object: Sha256Digest,
) -> (unleash_domain::ActionId, Uuid) {
    let action_id = unleash_domain::ActionId::from_u128(0x9001);
    let call_id = Uuid::from_u128(0x9002);
    let trigger_event = Uuid::from_u128(4000 + invocation_number);
    let inv_id = commit.unit.id().to_string();
    let attempt_id = commit.attempt_id.unwrap().to_string();
    let lineage = store.active_authority_generation().unwrap().to_string();
    let hash = object.to_string();
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            tx.execute(
                "INSERT INTO actions(
                    action_id, origin_kind, invocation_id, attempt_id, action_type,
                    payload_hash, policy_revision, authority_generation, daemon_epoch, fence,
                    state, reconcile_strategy, revision, created_at_ms, updated_at_ms
                 ) VALUES(
                    ?1, 'invocation', ?2, ?3, 'local_model_call',
                    ?4, 0, ?5, 1, 1, 'in_flight', 'observe_then_decide', 1, ?6, ?6
                 )",
                rusqlite::params![
                    action_id.to_string(),
                    inv_id,
                    attempt_id,
                    hash,
                    lineage,
                    now.as_i64(),
                ],
            )?;
            tx.execute(
                "INSERT INTO model_calls(
                    model_call_id, action_id, owner_kind, invocation_id,
                    trigger_event_id, state, revision
                 ) VALUES(?1, ?2, 'invocation', ?3, ?4, 'in_flight', 1)",
                rusqlite::params![
                    call_id.to_string(),
                    action_id.to_string(),
                    inv_id,
                    trigger_event.to_string(),
                ],
            )?;
            Ok(())
        })
        .unwrap();
    (action_id, call_id)
}

// T-F003-004 / AC-F003-004 / REQ-AGENT-004 — Progression sous attente circulaire après checkpoint
// sûr (parent `waiting_children` + worker `waiting_owner`), tandis qu'un worker tenant un appel
// modèle local en vol conserve sa place jusqu'à quiescence.
#[test]
fn t_f003_004_circular_wait_releases_only_after_safe_checkpoint_and_inflight_model_keeps_slot() {
    let dir = local_test_dir("f003-004-circular-wait").unwrap();
    let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
    let object = seed(&store, true);

    let parent_seat = admit(&store, object, 1);
    let worker_seat = admit(&store, object, 2);
    let model_seat = admit(&store, object, 8);
    let _replay_a = admit(&store, object, 3);
    let _replay_b = admit(&store, object, 4);
    assert_eq!(pool_occ(&store), 5);

    // Contre-épreuve : appel modèle local en vol -> checkpoint et libération refusés.
    let model_running_rev = mark_unit_running(&store, &model_seat);
    let model_obs = prepare_checkpoint_observation(&store, &model_seat, model_running_rev, object);
    let (action_id, call_id) = attach_inflight_local_model_call(&store, &model_seat, 8, object);
    assert!(matches!(
        store.record_execution_checkpoint(model_obs.clone()),
        Err(StoreError::CapacityBlocked(_))
    ));
    assert_eq!(pool_occ(&store), 5);

    // Libération du parent (`waiting_children`) et du worker (`waiting_owner`) après checkpoint sûr.
    let old_parent_obs =
        checkpoint_and_release_unit(&store, &parent_seat, object, WaitReason::WaitingChildren);
    checkpoint_and_release_unit(&store, &worker_seat, object, WaitReason::WaitingOwner);
    assert_eq!(pool_occ(&store), 3);

    // Le contrôle urgent (unit 7) et l'enfant en file (unit 9) progressent sans deadlock.
    let control = admit_control(&store, object, 7);
    let child = admit(&store, object, 9);
    assert_eq!(control.unit, unit(7));
    assert_eq!(child.unit, unit(9));
    assert_eq!(pool_occ(&store), 5);

    // Fin de l'appel modèle local : la place peut désormais être libérée proprement.
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
            tx.execute(
                "UPDATE actions SET state = 'observed_success' WHERE action_id = ?1",
                [action_id.to_string()],
            )?;
            tx.execute(
                "UPDATE model_calls SET state = 'completed' WHERE model_call_id = ?1",
                [call_id.to_string()],
            )?;
            Ok(())
        })
        .unwrap();
    store.record_execution_checkpoint(model_obs).unwrap();
    store
        .complete_execution_checkpoint(model_seat.reservation_id, WaitReason::WaitingOwner)
        .unwrap();
    assert_eq!(pool_occ(&store), 4);

    // Reprise du parent : nouvelle tentative, nouvelle réservation, fence strictement plus haute.
    store
        .requeue_checkpointed_execution(unit(1), parent_seat.revision.next().next())
        .unwrap();
    let resumed = admit(&store, object, 1);
    assert_ne!(resumed.reservation_id, parent_seat.reservation_id);
    assert_ne!(resumed.attempt_id, parent_seat.attempt_id);
    assert!(resumed.lease.fence > parent_seat.lease.fence);
    assert!(matches!(
        store.record_execution_checkpoint(old_parent_obs),
        Err(StoreError::StaleFence { .. })
    ));
}

// T-F003-004 / AC-F003-004 / REQ-AGENT-004 — Un redémarrage conserve intégralement l'occupation
// durable (`held` + `reconciling`) et refuse toute libération nue, réadmission non neutralisée
// ou checkpoint d'époque obsolète.
#[test]
fn t_f003_004_restart_preserves_durable_occupation_until_neutralized_checkpoint() {
    let dir = local_test_dir("f003-004-restart-durable-counts").unwrap();
    let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
    let object = seed(&store, false);
    let mut seats = Vec::new();
    for number in [1_u128, 2, 3, 4, 5] {
        seats.push(admit(&store, object, number));
    }
    let seat_one = seats.first().unwrap().clone();
    let seat_two = seats.get(1).unwrap().clone();
    let running_rev = mark_unit_running(&store, &seat_one);
    let old_epoch_obs = prepare_checkpoint_observation(&store, &seat_one, running_rev, object);
    let reconciling_res = seat_two.reservation_id.to_string();
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
            tx.execute(
                "UPDATE capacity_reservations SET state = 'reconciling' WHERE reservation_id = ?1",
                [reconciling_res],
            )?;
            Ok(())
        })
        .unwrap();

    let reopened = store.restart_same_lineage().unwrap();
    assert_eq!(pool_occ(&reopened), 5);
    let snap = reopened.execution_admission_snapshot(POOL).unwrap();
    reopened
        .record_admission_eligibility(AdmissionEligibilityObservation {
            evidence_id: next_evidence(),
            observer_principal_id: "admission-bench".to_owned(),
            object_hash: object,
            unit: unit(8),
            unit_revision: Revision::INITIAL,
            urgency: AdmissionUrgency::Ordinary,
            source_revision: snap.source_revision,
            authority_generation: snap.authority_generation,
            daemon_epoch: snap.daemon_epoch,
            valid_until: unleash_domain::TimestampMs::new(i64::MAX),
        })
        .unwrap();
    let snap = reopened.execution_admission_snapshot(POOL).unwrap();
    assert!(matches!(
        reopened.commit_execution_admission(POOL, snap.token, |_| Ok(proposal(unit(8)))),
        Err(StoreError::CapacityBlocked(_))
    ));
    let naked_one = reopened.release_capacity_reservation(seat_one.reservation_id);
    let naked_two = reopened.release_capacity_reservation(seat_two.reservation_id);
    assert!(naked_one.is_err());
    assert!(naked_two.is_err());
    assert!(
        reopened
            .requeue_checkpointed_execution(unit(1), running_rev)
            .is_err()
    );
    assert!(matches!(
        reopened.record_execution_checkpoint(old_epoch_obs),
        Err(StoreError::StaleFence { .. })
    ));
    assert_eq!(pool_occ(&reopened), 5);
}

fn prepare_two_reconciling_seats(store: &UnleashStore) -> (AdmissionCommit, AdmissionCommit) {
    let object = seed(store, false);
    let seat_one = admit(store, object, 1);
    let seat_two = admit(store, object, 2);
    let _rev1 = mark_unit_running(store, &seat_one);
    let _rev2 = mark_unit_running(store, &seat_two);
    let inv1 = InvocationId::from_u128(1);
    let inv2 = InvocationId::from_u128(2);
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
            for inv in [inv1, inv2] {
                tx.execute(
                    "UPDATE invocations SET state = 'reconciling', revision = revision + 1
                     WHERE invocation_id = ?1",
                    [inv.to_string()],
                )?;
                tx.execute(
                    "UPDATE invocation_attempts SET state = 'reconciling'
                     WHERE invocation_id = ?1",
                    [inv.to_string()],
                )?;
            }
            for res in [seat_one.reservation_id, seat_two.reservation_id] {
                tx.execute(
                    "UPDATE capacity_reservations SET state = 'reconciling'
                     WHERE reservation_id = ?1",
                    [res.to_string()],
                )?;
            }
            Ok(())
        })
        .unwrap();
    (seat_one, seat_two)
}

fn insert_existing_checkpoint_observation(store: &UnleashStore, reservation_id: ReservationId) {
    let res_str = reservation_id.to_string();
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            tx.execute(
                "INSERT INTO execution_checkpoint_observations(reservation_id, observation_json, recorded_at_ms)
                 VALUES(?1, '{}', ?2)",
                rusqlite::params![res_str, now.as_i64()],
            )?;
            Ok(())
        })
        .unwrap();
}

#[test]
fn t_g0011_neutralization_skipped_or_replayed_never_leaks_cas_pin_or_orphan_ref() {
    let dir = local_test_dir("g0011-neutralize-cas-leak").unwrap();
    let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
    let (seat_one, seat_two) = prepare_two_reconciling_seats(&store);
    let inv1 = InvocationId::from_u128(1);
    let inv2 = InvocationId::from_u128(2);
    let expected_targets = store
        .read_reconciling_invocations_for_neutralization(false, None)
        .unwrap();
    let mk_input = |invocation_id, reservation_id, verification: &str, reason: &str| {
        VerifiedWorkerNeutralization {
            expected_target: expected_targets
                .iter()
                .find(|target| target.invocation_id == invocation_id)
                .unwrap()
                .clone(),
            invocation_id,
            reservation_id: Some(reservation_id),
            process_exit_observed: true,
            exit_code: None,
            exit_signal: Some(9),
            verification: verification.to_owned(),
            reason: reason.to_owned(),
        }
    };

    // Case 1: same-epoch invocation with already_recorded observation -> must NOT leak pin or add orphan ref.
    insert_existing_checkpoint_observation(&store, seat_two.reservation_id);
    let out_same = store
        .record_verified_worker_neutralization(
            mk_input(
                inv2,
                seat_two.reservation_id,
                "os_process_exited",
                "already recorded same epoch",
            ),
            WaitReason::WaitingOwner,
            false,
        )
        .unwrap();
    assert!(matches!(
        out_same,
        WorkerNeutralizationOutcome::ProofsRecordedSameEpoch { .. }
    ));

    // Advance daemon epoch to trigger prior-epoch Skipped branches on seat_one.
    let reopened = store.restart_same_lineage().unwrap();

    // Case 2: prior epoch with allow_prior_epoch=false -> returns Skipped without leaking CAS pin.
    let out_disallowed = reopened
        .record_verified_worker_neutralization(
            mk_input(
                inv1,
                seat_one.reservation_id,
                "os_process_not_found",
                "prior epoch disallowed",
            ),
            WaitReason::WaitingOwner,
            false,
        )
        .unwrap();
    assert!(matches!(
        out_disallowed,
        WorkerNeutralizationOutcome::Skipped
    ));

    // Case 3: prior epoch with allow_prior_epoch=true AND already_recorded=true -> Skipped, zero orphan ref/pin.
    insert_existing_checkpoint_observation(&reopened, seat_one.reservation_id);
    let out_prior_dup = reopened
        .record_verified_worker_neutralization(
            mk_input(
                inv1,
                seat_one.reservation_id,
                "os_process_not_found",
                "already recorded prior epoch",
            ),
            WaitReason::WaitingOwner,
            true,
        )
        .unwrap();
    assert!(matches!(
        out_prior_dup,
        WorkerNeutralizationOutcome::Skipped
    ));

    let (held_pins, orphan_refs): (i64, i64) = reopened
        .read_snapshot(|conn, _| {
            let held: i64 = conn.query_row(
                "SELECT COUNT(*) FROM object_pins WHERE state IN ('held', 'reconciling')",
                [],
                |r| r.get(0),
            )?;
            let refs: i64 = conn.query_row(
                "SELECT COUNT(*) FROM object_references WHERE owner_kind = 'evidence' AND source_field = 'neutralization'",
                [],
                |r| r.get(0),
            )?;
            Ok((held, refs))
        })
        .unwrap();
    assert_eq!(
        held_pins, 0,
        "CAS pins must be released on Skipped and already_recorded outcomes"
    );
    assert_eq!(
        orphan_refs, 0,
        "no orphan object_references row may be published when already_recorded"
    );
}

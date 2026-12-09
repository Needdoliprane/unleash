// SPDX-License-Identifier: Apache-2.0
//! Exact worker interruption, retained uncertainty, and native recovery regression.

use super::*;
use unleash_domain::{ActorId, CommandId, RequestId, Revision};
use unleash_store::conversations::{InterruptionTarget, RequestInterruptionRequest};

fn interrupt(store: &UnleashStore, invocation: InvocationId, revision: i64) -> Revision {
    store
        .request_interruption(RequestInterruptionRequest {
            actor_id: ActorId::new("admission-bench").unwrap(),
            command_id: CommandId::from_u128(90001),
            request_id: RequestId::from_u128(90001),
            authority_generation: store.daemon_state().unwrap().authority_generation,
            target: InterruptionTarget::Invocation(invocation),
            expected_revision: Revision::new(u64::try_from(revision).unwrap()),
            reason: "interrupt the exact ordinary invocation".into(),
        })
        .unwrap()
        .new_revision
}

fn observation(identity: &unleash_platform::OsProcessIdentity) -> WorkerProcessObservation {
    WorkerProcessObservation {
        pid: identity.pid,
        owner_uid: identity.owner_uid,
        boot_identity: identity.boot_identity.as_str().to_owned(),
        start_identity: identity.start_identity.as_str().to_owned(),
    }
}

#[test]
#[ignore = "requires the packaged Rust worker via UNLEASH_TEST_AGENT_WORKER_BIN"]
#[expect(
    clippy::too_many_lines,
    reason = "Keep the single worker lifecycle, fence fault injections, retained holds and concurrent exact replay assertions in their execution order."
)]
fn interruption_keeps_worker_identity_fences_resources_and_exact_replay() {
    let data = local_test_dir("interrupted-worker-guards").unwrap();
    let store = worker_test_store(data.path());
    let runtime = worker_test_runtime();
    let (grant, _) = admit_worker_fixture(&store);
    let pending = runtime
        .block_on(prepare_invocation_worker(
            Arc::clone(&store),
            grant.clone(),
            &worker_test_executable(),
        ))
        .unwrap();
    let identity = pending.identity().clone();
    let preparation = pending.preparation().clone();
    let running = runtime
        .block_on(pending.activate(Arc::clone(&store)))
        .unwrap();
    let start = running.start_cursor();
    let before = worker_preparation_state(&store, &grant);
    let resources = invocation_worker_resources(&store, &grant);
    let revision = interrupt(&store, preparation.invocation_id, before.2);
    assert_eq!(
        verify_process_identity(&identity).unwrap(),
        ProcessVerification::Match
    );
    let exact = observation(&identity);
    let mut wrong_attempt = preparation.clone();
    wrong_attempt.attempt_id = unleash_domain::AttemptId::from_u128(90002);
    assert!(matches!(
        store.record_invocation_worker_channel_closed(wrong_attempt, start, exact.clone(), false,),
        Err(StoreError::StaleFence { .. })
    ));
    // Fault injection through the fixture writer: the durable lease fence changed.
    let lease = grant.lease.lease_id;
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
            assert_eq!(
                tx.execute(
                    "UPDATE resource_leases SET fence=fence+1 WHERE lease_id=?1",
                    [lease.to_string()]
                )?,
                1
            );
            Ok(())
        })
        .unwrap();
    assert!(matches!(
        store.record_invocation_worker_channel_closed(
            preparation.clone(),
            start,
            exact.clone(),
            false,
        ),
        Err(StoreError::StaleFence { .. })
    ));
    let fence = i64::try_from(grant.lease.fence.as_u64()).unwrap();
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
            assert_eq!(
                tx.execute(
                    "UPDATE resource_leases SET fence=?1 WHERE lease_id=?2",
                    rusqlite::params![fence, lease.to_string()]
                )?,
                1
            );
            Ok(())
        })
        .unwrap();
    let mut wrong_identity = exact.clone();
    wrong_identity.start_identity.push_str("-other");
    assert!(matches!(
        store.record_invocation_worker_channel_closed(
            preparation.clone(),
            start,
            wrong_identity,
            true,
        ),
        Err(StoreError::StaleFence { .. })
    ));
    assert_eq!(
        worker_preparation_state(&store, &grant),
        (
            "running".into(),
            "running".into(),
            i64::try_from(revision.as_u64()).unwrap(),
            1
        )
    );
    assert_eq!(invocation_worker_resources(&store, &grant), resources);
    runtime.block_on(running.close()).unwrap();
    assert_eq!(
        verify_process_identity(&identity).unwrap(),
        ProcessVerification::Exited
    );
    let record = || {
        store
            .record_invocation_worker_channel_closed_with_exit(
                preparation.clone(),
                start,
                exact.clone(),
                true,
                Some(0),
                None,
            )
            .unwrap()
    };
    std::thread::scope(|scope| {
        let first = scope.spawn(record);
        let second = scope.spawn(record);
        assert_eq!(first.join().unwrap(), second.join().unwrap());
    });
    assert!(matches!(
        store.record_invocation_worker_channel_closed(preparation, start, exact, false,),
        Err(StoreError::StaleFence { .. })
    ));
    assert_eq!(
        worker_preparation_state(&store, &grant),
        (
            "reconciling".into(),
            "reconciling".into(),
            i64::try_from(revision.as_u64()).unwrap() + 1,
            1
        )
    );
    assert_worker_reconciliation(&store, &grant, start, "worker_control_channel_closed");
    assert_eq!(invocation_worker_resources(&store, &grant), resources);
    Arc::try_unwrap(store).ok().unwrap().shutdown().unwrap();
}

#[test]
#[ignore = "requires the packaged Rust worker via UNLEASH_TEST_AGENT_WORKER_BIN"]
fn an_unexplained_revision_cannot_be_consumed_as_worker_interruption() {
    let data = local_test_dir("unrelated-worker-revision").unwrap();
    let store = worker_test_store(data.path());
    let runtime = worker_test_runtime();
    let (grant, _) = admit_worker_fixture(&store);
    let pending = runtime
        .block_on(prepare_invocation_worker(
            Arc::clone(&store),
            grant.clone(),
            &worker_test_executable(),
        ))
        .unwrap();
    let identity = pending.identity().clone();
    let preparation = pending.preparation().clone();
    let running = runtime
        .block_on(pending.activate(Arc::clone(&store)))
        .unwrap();
    let start = running.start_cursor();
    let before = worker_preparation_state(&store, &grant);
    let resources = invocation_worker_resources(&store, &grant);
    interrupt(&store, preparation.invocation_id, before.2);
    // Fault injection: a different actor/transition advanced the aggregate after interruption.
    let invocation = preparation.invocation_id;
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
            assert_eq!(
                tx.execute(
                    "UPDATE invocations SET revision=revision+1 WHERE invocation_id=?1",
                    [invocation.to_string()]
                )?,
                1
            );
            Ok(())
        })
        .unwrap();
    let unexplained = worker_preparation_state(&store, &grant);
    let outbox = reconciliation_outbox_count(&store);
    assert!(matches!(runtime.block_on(running.close()),
        Err(WorkerLaunchError::ContinuationNotRecorded { start_cursor }) if start_cursor==start));
    assert_eq!(
        verify_process_identity(&identity).unwrap(),
        ProcessVerification::Exited
    );
    assert_eq!(worker_preparation_state(&store, &grant), unexplained);
    assert_eq!(invocation_worker_resources(&store, &grant), resources);
    assert_eq!(reconciliation_outbox_count(&store), outbox);
    Arc::try_unwrap(store).ok().unwrap().shutdown().unwrap();
}

#[test]
#[ignore = "requires the packaged Rust worker via UNLEASH_TEST_AGENT_WORKER_BIN"]
#[expect(
    clippy::too_many_lines,
    reason = "Keep the interrupted worker, confirmed native exit, cold restart and durable proof assertions together so their shared lifecycle is explicit."
)]
fn native_restart_recovers_an_interrupted_reaped_worker_without_replaying_it() {
    let directory = local_test_dir("interrupted-worker-native-recovery").unwrap();
    let data_root = directory.path().join("data");
    let store = worker_test_store(&data_root);
    let runtime = worker_test_runtime();
    // The fixture represents a prior daemon, not a Store that has never entered recovery.
    let (previous, started) = enter_worker_recovery(&store);
    classify_and_finish_recovery(&store, previous, started).unwrap();
    let (grant, _) = admit_worker_fixture(&store);
    let pending = runtime
        .block_on(prepare_invocation_worker(
            Arc::clone(&store),
            grant.clone(),
            &worker_test_executable(),
        ))
        .unwrap();
    let identity = pending.identity().clone();
    let preparation = pending.preparation().clone();
    let running = runtime
        .block_on(pending.activate(Arc::clone(&store)))
        .unwrap();
    let start = running.start_cursor();
    let revision = worker_preparation_state(&store, &grant).2;
    interrupt(&store, preparation.invocation_id, revision);
    reject_reconciliation_delivery(&store);
    assert!(matches!(runtime.block_on(running.close()),
        Err(WorkerLaunchError::ContinuationNotRecorded { start_cursor }) if start_cursor==start));
    assert_eq!(
        verify_process_identity(&identity).unwrap(),
        ProcessVerification::Exited
    );
    assert_eq!(
        worker_preparation_state(&store, &grant),
        ("running".into(), "running".into(), revision + 1, 1)
    );
    // Remove only the injected failure. Durable invocation/attempt/event history stays intact.
    allow_reconciliation_during_drain(&store);
    let authority = store.daemon_state().unwrap().authority_generation;
    let database = store.config().db_path.clone();
    Arc::try_unwrap(store).ok().unwrap().shutdown().unwrap();

    let unleash_daemon::DaemonStartOutcome::Started(handle) = runtime
        .block_on(unleash_daemon::UnleashDaemon::start(
            unleash_daemon::DaemonConfig {
                data_root: Some(data_root),
                rendezvous_dir: Some(directory.path().join("rdv")),
                ..unleash_daemon::DaemonConfig::default()
            },
        ))
        .unwrap()
    else {
        panic!("the prior daemon is absent");
    };
    let client = runtime
        .block_on(unleash_client::UnleashClient::connect(
            unleash_client::ClientConfig::new(
                handle.socket_path().to_path_buf(),
                unleash_protocol::ClientKind::Cli,
                "0.1.0",
            ),
        ))
        .unwrap();
    assert_eq!(client.hello().authority_generation, authority);
    drop(client);
    let reader =
        rusqlite::Connection::open_with_flags(database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let result = reader.query_row(
        "SELECT i.state,i.wait_reason,t.state,c.state,l.state,
           (SELECT count(*) FROM invocation_attempts WHERE invocation_id=i.invocation_id),
           (SELECT count(*) FROM events WHERE aggregate_id=i.invocation_id AND event_type='InvocationStarted'),
           (SELECT count(*) FROM events WHERE aggregate_id=i.invocation_id AND event_type='InterruptionRequested'),
           (SELECT count(*) FROM events WHERE aggregate_id=i.invocation_id AND event_type='InvocationCheckpointed')
         FROM invocations i JOIN invocation_attempts t USING(invocation_id)
         JOIN capacity_reservations c ON c.reservation_id=?2
         JOIN resource_leases l ON l.lease_id=?3 WHERE i.invocation_id=?1", rusqlite::params![
             grant.unit.id().to_string(),grant.reservation_id.to_string(),grant.lease.lease_id.to_string()
         ], |row| Ok((row.get::<_,String>(0)?,row.get::<_,Option<String>>(1)?,row.get::<_,String>(2)?,
             row.get::<_,String>(3)?,row.get::<_,String>(4)?,row.get::<_,i64>(5)?,
             row.get::<_,i64>(6)?,row.get::<_,i64>(7)?,row.get::<_,i64>(8)?)),
    ).unwrap();
    assert_eq!(
        result,
        (
            "waiting_durable".into(),
            Some("waiting_owner".into()),
            "ended".into(),
            "released".into(),
            "released".into(),
            1,
            1,
            1,
            1
        )
    );
    let proof =
        worker_recovery_provenance::checkpoint_proof(&runtime, &handle, &reader, grant.unit.id());
    assert_ne!(
        proof
            .get("verification")
            .expect("checkpoint proof requires verification"),
        "prior_epoch_never_started"
    );
    assert_eq!(
        proof
            .get("start_sequence")
            .expect("checkpoint proof requires start_sequence"),
        &serde_json::json!(start.sequence)
    );
    assert_eq!(
        proof
            .get("process_identity")
            .expect("started worker proof requires process_identity")
            .get("pid")
            .expect("process_identity requires pid"),
        &serde_json::json!(identity.pid)
    );
    assert_eq!(
        proof
            .get("process_identity")
            .expect("started worker proof requires process_identity")
            .get("start_identity")
            .expect("process_identity requires start_identity"),
        &serde_json::json!(identity.start_identity)
    );
    assert_eq!(
        proof
            .get("never_started")
            .expect("checkpoint proof requires never_started"),
        false
    );
    drop(reader);
    assert_eq!(
        runtime
            .block_on(handle.shutdown_graceful("recovery fixture complete"))
            .unwrap()
            .outcome,
        unleash_domain::StopOutcome::Complete
    );
}

#[test]
#[ignore = "requires the packaged Rust worker via UNLEASH_TEST_AGENT_WORKER_BIN"]
fn unobserved_exit_retains_capacity_until_exact_native_verification_and_checkpoint() {
    let data = local_test_dir("worker-exit-unobserved").unwrap();
    let store = worker_test_store(data.path());
    let runtime = worker_test_runtime();
    let (grant, _) = admit_worker_fixture(&store);
    let pending = runtime
        .block_on(prepare_invocation_worker(
            Arc::clone(&store),
            grant.clone(),
            &worker_test_executable(),
        ))
        .unwrap();
    let identity = pending.identity().clone();
    let preparation = pending.preparation().clone();
    let running = runtime
        .block_on(pending.activate(Arc::clone(&store)))
        .unwrap();
    let start = running.start_cursor();
    let before = worker_preparation_state(&store, &grant);
    let resources = invocation_worker_resources(&store, &grant);
    interrupt(&store, preparation.invocation_id, before.2);
    assert_eq!(
        verify_process_identity(&identity).unwrap(),
        ProcessVerification::Match
    );
    store
        .record_invocation_worker_channel_closed(
            preparation.clone(),
            start,
            observation(&identity),
            false,
        )
        .unwrap();
    let targets = store
        .read_reconciling_invocations_for_neutralization(false, None)
        .unwrap();
    let exact = targets
        .iter()
        .find(|target| target.invocation_id == preparation.invocation_id)
        .unwrap();
    assert_eq!(exact.pid, Some(identity.pid));
    assert_eq!(
        exact.start_identity.as_deref(),
        Some(identity.start_identity.as_str())
    );
    assert!(!exact.exit_observed_in_ledger);
    assert_eq!(invocation_worker_resources(&store, &grant), resources);
    assert!(
        store
            .complete_execution_checkpoint(
                grant.reservation_id,
                unleash_domain::WaitReason::WaitingOwner
            )
            .is_err()
    );
    assert_eq!(invocation_worker_resources(&store, &grant), resources);
    assert_eq!(
        verify_process_identity(&identity).unwrap(),
        ProcessVerification::Match
    );
    // A changed exit observation cannot rewrite the already committed uncertain observation.
    assert!(matches!(runtime.block_on(running.close()),
        Err(WorkerLaunchError::ContinuationNotRecorded { start_cursor }) if start_cursor==start));
    assert_eq!(
        verify_process_identity(&identity).unwrap(),
        ProcessVerification::Exited
    );
    assert_eq!(invocation_worker_resources(&store, &grant), resources);
    let neutralized = store
        .record_verified_worker_neutralization(
            unleash_store::VerifiedWorkerNeutralization {
                expected_target: exact.clone(),
                invocation_id: preparation.invocation_id,
                reservation_id: Some(grant.reservation_id),
                process_exit_observed: false,
                exit_code: None,
                exit_signal: None,
                verification: "os_process_exited".into(),
                reason: "exact identity verified exited after the retained unknown observation"
                    .into(),
            },
            unleash_domain::WaitReason::WaitingOwner,
            false,
        )
        .unwrap();
    assert!(matches!(neutralized,
        unleash_store::WorkerNeutralizationOutcome::ProofsRecordedSameEpoch { reservation_id }
            if reservation_id==grant.reservation_id));
    store
        .complete_execution_checkpoint(
            grant.reservation_id,
            unleash_domain::WaitReason::WaitingOwner,
        )
        .unwrap();
    assert_eq!(
        worker_preparation_state(&store, &grant).0,
        "waiting_durable"
    );
    let released = invocation_worker_resources(&store, &grant);
    assert_eq!(released.0, "released");
    assert_eq!(released.4, "released");
    Arc::try_unwrap(store).ok().unwrap().shutdown().unwrap();
}

#[test]
#[ignore = "requires the packaged Rust worker via UNLEASH_TEST_AGENT_WORKER_BIN"]
fn native_restart_must_retain_a_started_worker_that_is_still_alive() {
    let directory = local_test_dir("worker-still-alive-recovery").unwrap();
    let data_root = directory.path().join("data");
    let store = worker_test_store(&data_root);
    let runtime = worker_test_runtime();
    let (previous, started) = enter_worker_recovery(&store);
    classify_and_finish_recovery(&store, previous, started).unwrap();
    let (grant, _) = admit_worker_fixture(&store);
    let pending = runtime
        .block_on(prepare_invocation_worker(
            Arc::clone(&store),
            grant.clone(),
            &worker_test_executable(),
        ))
        .unwrap();
    let identity = pending.identity().clone();
    let running = runtime
        .block_on(pending.activate(Arc::clone(&store)))
        .unwrap();
    let start = running.start_cursor();
    let database = store.config().db_path.clone();
    Arc::try_unwrap(store).ok().unwrap().shutdown().unwrap();
    let unleash_daemon::DaemonStartOutcome::Started(handle) = runtime
        .block_on(unleash_daemon::UnleashDaemon::start(
            unleash_daemon::DaemonConfig {
                data_root: Some(data_root),
                rendezvous_dir: Some(directory.path().join("rdv")),
                ..unleash_daemon::DaemonConfig::default()
            },
        ))
        .unwrap()
    else {
        panic!("the prior daemon is absent");
    };
    let native = verify_process_identity(&identity).unwrap();
    let reader =
        rusqlite::Connection::open_with_flags(database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let durable = reader.query_row(
        "SELECT i.state,t.state,c.state,l.state,
           (SELECT count(*) FROM events WHERE aggregate_id=i.invocation_id AND event_type='InvocationCheckpointed')
         FROM invocations i JOIN invocation_attempts t USING(invocation_id)
         JOIN capacity_reservations c ON c.reservation_id=?2
         JOIN resource_leases l ON l.lease_id=?3 WHERE i.invocation_id=?1", rusqlite::params![
             grant.unit.id().to_string(),grant.reservation_id.to_string(),grant.lease.lease_id.to_string()
         ], |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,
             row.get::<_,String>(2)?,row.get::<_,String>(3)?,row.get::<_,i64>(4)?)),
    ).unwrap();
    drop(reader);
    // Close only our owned child even if the assertion fails; no real runtime is involved.
    assert!(matches!(runtime.block_on(running.close()),
        Err(WorkerLaunchError::ContinuationNotRecorded { start_cursor }) if start_cursor==start));
    assert_eq!(
        verify_process_identity(&identity).unwrap(),
        ProcessVerification::Exited
    );
    runtime
        .block_on(handle.shutdown_graceful("alive-worker recovery fixture complete"))
        .unwrap();
    assert_eq!(native, ProcessVerification::Match);
    assert_eq!(
        durable,
        (
            "reconciling".into(),
            "reconciling".into(),
            "held".into(),
            "suspect".into(),
            0
        )
    );
}

#[path = "worker_recovery_provenance.rs"]
mod worker_recovery_provenance;

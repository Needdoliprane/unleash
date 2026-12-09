// SPDX-License-Identifier: Apache-2.0
//! Distinguish an authenticated native start, unknown history, and no launch preparation.

use super::*;

pub(super) fn checkpoint_proof(
    runtime: &tokio::runtime::Runtime,
    handle: &unleash_daemon::DaemonHandle,
    reader: &rusqlite::Connection,
    invocation: uuid::Uuid,
) -> serde_json::Value {
    let evidence: String = reader.query_row(
        "SELECT json_extract(payload_json,'$.checkpoint_evidence') FROM events
         WHERE aggregate_id=?1 AND event_type='InvocationCheckpointed' ORDER BY sequence DESC LIMIT 1",
        [invocation.to_string()], |row| row.get(0),
    ).unwrap();
    runtime.block_on(async {
        let mut client = unleash_client::UnleashClient::connect(unleash_client::ClientConfig::new(
            handle.socket_path().to_path_buf(),
            unleash_protocol::ClientKind::Cli,
            "0.1.0",
        ))
        .await
        .unwrap();
        let response = client
            .query(&unleash_protocol::QueryEnvelope {
                protocol_version: unleash_protocol::ProtocolVersion,
                request_id: RequestId::from_u128(90005),
                query_type: "ReadEvidence".into(),
                project_id: None,
                payload: serde_json::json!({"evidence_id":evidence})
                    .as_object()
                    .unwrap()
                    .clone(),
            })
            .await
            .unwrap();
        serde_json::from_str(response.result.get("content").unwrap().as_str().unwrap()).unwrap()
    })
}

fn start_native(
    runtime: &tokio::runtime::Runtime,
    root: &std::path::Path,
) -> unleash_daemon::DaemonHandle {
    let unleash_daemon::DaemonStartOutcome::Started(handle) = runtime
        .block_on(unleash_daemon::UnleashDaemon::start(
            unleash_daemon::DaemonConfig {
                data_root: Some(root.join("data")),
                rendezvous_dir: Some(root.join("rdv")),
                ..unleash_daemon::DaemonConfig::default()
            },
        ))
        .unwrap()
    else {
        panic!("a new daemon is required");
    };
    handle
}

#[test]
fn an_admission_with_no_launch_preparation_is_really_never_started() {
    let directory = local_test_dir("worker-never-prepared").unwrap();
    let store = worker_test_store(&directory.path().join("data"));
    let runtime = worker_test_runtime();
    let (previous, started) = enter_worker_recovery(&store);
    classify_and_finish_recovery(&store, previous, started).unwrap();
    let (grant, _) = admit_worker_fixture(&store);
    let database = store.config().db_path.clone();
    Arc::try_unwrap(store).ok().unwrap().shutdown().unwrap();
    let handle = start_native(&runtime, directory.path());
    let reader =
        rusqlite::Connection::open_with_flags(database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let launches: i64 = reader
        .query_row(
            "SELECT count(*) FROM events WHERE aggregate_id=?1
         AND event_type IN ('InvocationStarted','InvocationWorkerLaunchPrepared')",
            [grant.unit.id().to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(launches, 0);
    let state: (String,String) = reader.query_row(
        "SELECT i.state,c.state FROM invocations i JOIN capacity_reservations c ON c.reservation_id=?2
         WHERE i.invocation_id=?1", rusqlite::params![grant.unit.id().to_string(),grant.reservation_id.to_string()],
        |row| Ok((row.get(0)?,row.get(1)?)),
    ).unwrap();
    let mut statement = reader
        .prepare(
            "SELECT event_type,payload_json FROM events WHERE aggregate_id=?1 ORDER BY sequence",
        )
        .unwrap();
    let history: Vec<(String, String)> = statement
        .query_map([grant.unit.id().to_string()], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        state,
        ("waiting_durable".into(), "released".into()),
        "history={history:?}"
    );
    drop(statement);
    let proof = checkpoint_proof(&runtime, &handle, &reader, grant.unit.id());
    assert_eq!(
        proof
            .get("verification")
            .expect("checkpoint proof requires verification"),
        "prior_epoch_never_started"
    );
    assert_eq!(
        proof
            .get("never_started")
            .expect("checkpoint proof requires never_started"),
        true
    );
    assert!(
        proof
            .get("start_sequence")
            .expect("checkpoint proof requires start_sequence")
            .is_null()
    );

    drop(reader);
    runtime
        .block_on(handle.shutdown_graceful("never-prepared fixture complete"))
        .unwrap();
}

#[test]
#[ignore = "requires the packaged Rust worker via UNLEASH_TEST_AGENT_WORKER_BIN"]
fn missing_or_divergent_start_history_preserves_the_native_worker_hold() {
    for tombstone in [true, false] {
        let directory = local_test_dir("worker-unknown-start").unwrap();
        let store = worker_test_store(&directory.path().join("data"));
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
        store
            .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
                if tombstone {
                    tx.execute(
                        "UPDATE events SET payload_state='tombstone' WHERE sequence=?1",
                        [i64::try_from(start.sequence.as_u64()).unwrap()],
                    )?;
                } else {
                    let mut payload: serde_json::Value = serde_json::from_str(&tx.query_row(
                        "SELECT payload_json FROM events WHERE sequence=?1",
                        [i64::try_from(start.sequence.as_u64()).unwrap()],
                        |row| row.get::<_, String>(0),
                    )?)
                    .unwrap();
                    *payload
                        .get_mut("prepared_sequence")
                        .expect("Started fixture requires prepared_sequence") =
                        serde_json::json!(start.sequence);
                    tx.execute(
                        "UPDATE events SET payload_json=?1,payload_hash=?2 WHERE sequence=?3",
                        rusqlite::params![
                            serde_json::to_string(&payload).unwrap(),
                            unleash_protocol::canonical_sha256(&payload)
                                .unwrap()
                                .to_string(),
                            i64::try_from(start.sequence.as_u64()).unwrap()
                        ],
                    )?;
                }
                Ok(())
            })
            .unwrap();
        let database = store.config().db_path.clone();
        Arc::try_unwrap(store).ok().unwrap().shutdown().unwrap();
        let handle = start_native(&runtime, directory.path());
        let native = verify_process_identity(&identity).unwrap();
        let reader = rusqlite::Connection::open_with_flags(
            database,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let state:(String,i64)=reader.query_row(
            "SELECT c.state,(SELECT count(*) FROM events WHERE aggregate_id=?1 AND event_type='InvocationCheckpointed')
             FROM capacity_reservations c WHERE c.reservation_id=?2",
            rusqlite::params![grant.unit.id().to_string(),grant.reservation_id.to_string()],
            |row|Ok((row.get(0)?,row.get(1)?)),
        ).unwrap();
        drop(reader);
        assert!(runtime.block_on(running.close()).is_err());
        assert_eq!(
            verify_process_identity(&identity).unwrap(),
            ProcessVerification::Exited
        );
        runtime
            .block_on(handle.shutdown_graceful("unknown-start fixture complete"))
            .unwrap();
        assert_eq!(native, ProcessVerification::Match);
        assert_eq!(state, ("held".into(), 0), "tombstone={tombstone}");
    }
}

#[test]
#[ignore = "requires the packaged Rust worker via UNLEASH_TEST_AGENT_WORKER_BIN"]
fn a_later_interruption_invalidates_the_previously_observed_neutralization_target() {
    let directory = local_test_dir("worker-stale-neutralization").unwrap();
    let store = worker_test_store(directory.path());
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
    runtime.block_on(running.close()).unwrap();
    assert_eq!(
        verify_process_identity(&identity).unwrap(),
        ProcessVerification::Exited
    );
    let target = store
        .read_reconciling_invocations_for_neutralization(false, None)
        .unwrap()
        .into_iter()
        .find(|target| target.invocation_id == preparation.invocation_id)
        .unwrap();
    let resources = invocation_worker_resources(&store, &grant);
    interrupt(
        &store,
        preparation.invocation_id,
        i64::try_from(target.unit_revision.as_u64()).unwrap(),
    );
    let result = store.record_verified_worker_neutralization(
        unleash_store::VerifiedWorkerNeutralization {
            expected_target: target,
            invocation_id: preparation.invocation_id,
            reservation_id: Some(grant.reservation_id),
            process_exit_observed: true,
            exit_code: Some(0),
            exit_signal: None,
            verification: "reaped_child".into(),
            reason: "stale observation must not neutralize a newer revision".into(),
        },
        unleash_domain::WaitReason::WaitingOwner,
        false,
    );
    assert!(matches!(result, Err(StoreError::StaleFence { .. })));
    assert_eq!(invocation_worker_resources(&store, &grant), resources);
    assert_eq!(worker_preparation_state(&store, &grant).0, "reconciling");
    Arc::try_unwrap(store).ok().unwrap().shutdown().unwrap();
}

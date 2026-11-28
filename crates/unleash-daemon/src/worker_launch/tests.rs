//! In-memory output frames for a durably started invocation.
#![expect(clippy::unwrap_used, reason = "Synthetic Store and channel fixture")]

use std::sync::Arc;

use serde_json::json;
use unleash_agent_worker::{WorkerBinding, WorkerReply, WorkerReplyKind, WorkerWireVersion};
use unleash_domain::{AttemptId, Sha256Digest};
use unleash_store::{StoreConfig, UnleashStore, WorkerProcessObservation};
use unleash_testkit::local_test_dir;

use super::{WorkerLaunchError, collect_owned_invocation_output, encode_frame, prepare_frame};
use crate::execution_scheduler::{ExecutionSchedulingInputs, schedule_execution};

#[allow(dead_code, reason = "Shared with the mixed-unit admission suite")]
#[path = "../../../unleash-store/tests/common/admission_fixture.rs"]
mod admission_fixture;
#[allow(dead_code, reason = "Shared with the packaged worker lifecycle suite")]
#[path = "../../tests/support/worker_admission_fixture.rs"]
mod worker_admission_fixture;

use admission_fixture::POOL;
use worker_admission_fixture::admit_worker_fixture;

const OUTPUT_JSON: &str = " {\r\n  \"bulk\": true,\r\n  \"nom\": \"été\"\r\n}\r\n";

#[test]
fn t_f003_001_collects_owned_invocation_output() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let directory = local_test_dir("worker-collect-output").unwrap();
    let store = Arc::new(UnleashStore::open(StoreConfig::new(directory.path())).unwrap());
    let (admission, _) = admit_worker_fixture(&store);
    let (preparation, binding, _) = prepare_frame(&store, admission).unwrap();
    let daemon = store.daemon_state().unwrap();
    let identity = WorkerProcessObservation {
        pid: 101,
        owner_uid: daemon.owner_uid,
        boot_identity: daemon.boot_identity,
        start_identity: "worker-output-fixture".to_owned(),
    };
    let start = store
        .commit_invocation_worker_running(preparation.clone(), identity.clone())
        .unwrap();
    let activated = WorkerReply {
        wire_version: WorkerWireVersion::V1,
        kind: WorkerReplyKind::Activated,
        pid: identity.pid,
        binding,
    };
    let before = read_attempt_state(&store, &activated.binding);
    assert_eq!(before.invocation, "running");
    assert_eq!(before.attempt, "running");
    assert_eq!(before.reservation, "held");

    let attempt = activated.binding.attempt_id;
    let mut other_binding = activated.binding.clone();
    other_binding.attempt_id = AttemptId::from_u128(0xf003_0101);
    assert_ne!(other_binding.attempt_id, attempt);
    let frame = output_frame(&activated, &other_binding);
    let refusal = runtime.block_on(collect_owned_invocation_output(
        &mut frame.as_slice(),
        &store,
        &preparation,
        start,
        &identity,
        &activated,
        std::future::pending(),
    ));
    assert!(
        matches!(&refusal, Err(WorkerLaunchError::Identity)),
        "a frame for another attempt must be refused: {refusal:?}"
    );
    assert_eq!(store.read_invocation_output_candidate(attempt).unwrap(), None);
    assert_eq!(read_attempt_state(&store, &activated.binding), before);

    let frame = output_frame(&activated, &activated.binding);
    let mut unread = frame.as_slice();
    let cancelled = runtime
        .block_on(collect_owned_invocation_output(
            &mut unread,
            &store,
            &preparation,
            start,
            &identity,
            &activated,
            std::future::ready(()),
        ))
        .unwrap();
    assert_eq!(cancelled, None);
    assert_eq!(unread, frame.as_slice());
    let retained = store.read_invocation_output_candidate(attempt).unwrap();
    assert!(retained.is_none());

    let digest = runtime
        .block_on(collect_owned_invocation_output(
            &mut unread,
            &store,
            &preparation,
            start,
            &identity,
            &activated,
            std::future::pending(),
        ))
        .unwrap();
    assert_eq!(digest, Some(Sha256Digest::from_bytes(OUTPUT_JSON.as_bytes())));
    let retained = store.read_invocation_output_candidate(attempt).unwrap();
    assert_eq!(retained.as_deref(), Some(OUTPUT_JSON.as_bytes()));
    assert_eq!(read_attempt_state(&store, &activated.binding), before);
    assert_eq!(
        store.execution_pool_state(POOL).unwrap().current_occupation,
        1
    );
    Arc::into_inner(store).unwrap().shutdown().unwrap();
}

fn output_frame(activated: &WorkerReply, binding: &WorkerBinding) -> Vec<u8> {
    encode_frame(&json!({
        "wire_version": activated.wire_version,
        "kind": "output_candidate",
        "pid": activated.pid,
        "binding": binding,
        "output_json": OUTPUT_JSON,
    }))
    .unwrap()
}

#[derive(Debug, PartialEq, Eq)]
struct AttemptState {
    invocation: String,
    revision: i64,
    attempt: String,
    reservation: String,
}

fn read_attempt_state(store: &UnleashStore, binding: &WorkerBinding) -> AttemptState {
    store
        .read_snapshot(|conn, _| {
            conn.query_row(
                "SELECT i.state,i.revision,a.state,c.state
                 FROM invocations AS i
                 JOIN invocation_attempts AS a ON a.invocation_id=i.invocation_id
                 JOIN execution_reservation_owners AS o
                   ON o.invocation_id=i.invocation_id AND o.attempt_id=a.attempt_id
                 JOIN capacity_reservations AS c ON c.reservation_id=o.reservation_id
                 WHERE i.invocation_id=?1 AND a.attempt_id=?2 AND c.reservation_id=?3",
                rusqlite::params![
                    binding.invocation_id.to_string(),
                    binding.attempt_id.to_string(),
                    binding.reservation_id.to_string(),
                ],
                |row| {
                    Ok(AttemptState {
                        invocation: row.get(0)?,
                        revision: row.get(1)?,
                        attempt: row.get(2)?,
                        reservation: row.get(3)?,
                    })
                },
            )
            .map_err(Into::into)
        })
        .unwrap()
}

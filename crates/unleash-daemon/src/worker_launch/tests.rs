//! In-memory worker channels for durably started invocations.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::{Value, json};
use unleash_agent_worker::{
    WorkerActivationReply, WorkerBinding, WorkerChannelError, WorkerReply, WorkerReplyKind,
    WorkerWireVersion, run_inherited_channel,
};
use unleash_domain::{ActorId, AttemptId, Sha256Digest};
use unleash_protocol::{EventCursor, canonical_sha256, canonicalize_to_vec, read_frame};
use unleash_store::{
    AdmissionCommit, AdmissionDecision, AdmissionOutcome, AdmissionUnit, CommitOutcome,
    ExecutionPoolParams, StoreConfig, UnleashStore, WorkerLaunchPreparation,
    WorkerProcessObservation,
};
use unleash_testkit::local_test_dir;

use super::{
    WorkerLaunchError, collect_owned_invocation_output, encode_frame, encode_worker_permit,
    prepare_frame,
};
use crate::worker_shutdown_tests::{
    admission_fixture::{POOL, observe},
    worker_admission_fixture::admit_worker_fixture,
};

#[allow(dead_code, reason = "Shared with the Store and IPC workflow fixtures")]
#[path = "../../../unleash-store/tests/support/workflow_task.rs"]
mod workflow_task;

use workflow_task::{Fixture, VERSION};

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
    assert_eq!(
        store.read_invocation_output_candidate(attempt).unwrap(),
        None
    );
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
    assert_eq!(
        digest,
        Some(Sha256Digest::from_bytes(OUTPUT_JSON.as_bytes()))
    );
    let retained = store.read_invocation_output_candidate(attempt).unwrap();
    assert_eq!(retained.as_deref(), Some(OUTPUT_JSON.as_bytes()));
    assert_eq!(read_attempt_state(&store, &activated.binding), before);
    assert_eq!(
        store.execution_pool_state(POOL).unwrap().current_occupation,
        1
    );
    Arc::into_inner(store).unwrap().shutdown().unwrap();
}

#[test]
fn t_f005_001_delivers_pinned_task_after_activation() {
    assert_ordinary_worker_protocol();

    let directory = local_test_dir("worker-pinned-task").unwrap();
    let mut config = StoreConfig::new(directory.path());
    // The storage floor is exercised separately by the Store tests.
    config.min_free_space_bytes = 64 * 1024 * 1024;
    let store = UnleashStore::open(config).unwrap();
    let actor = ActorId::new("user:worker-task-fixture").unwrap();
    let fixture = Fixture::on_store(store, "worker-task-fixture", actor, true);
    let admission = admit_task_fixture(&fixture);
    register_later_task_definition(&fixture);

    let store = &fixture.store;
    let (preparation, binding, bootstrap) = prepare_frame(store, admission).unwrap();
    let task = preparation.workflow_task().unwrap();
    let work = json!({
        "run_id": task.run_id(),
        "step_id": task.step_id(),
        "task_id": task.task_id(),
        "workflow_version_id": task.workflow_version_id(),
        "definition_hash": task.definition_hash(),
        "contract_version_id": task.contract_version_id(),
        "inputs": task.inputs(),
    });
    assert_eq!(
        work,
        json!({
            "run_id": fixture.run,
            "step_id": fixture.plan.step_id,
            "task_id": fixture.plan.task_id,
            "workflow_version_id": VERSION,
            "definition_hash": fixture.plan.definition_hash,
            "contract_version_id": fixture.plan.contract_version_id,
            "inputs": {
                "change_request": "Réaliser la modification du scope",
                "base_snapshot": "fixture-snapshot-base",
            },
        })
    );

    let (permit, digest) = encode_worker_permit(&preparation, &binding).unwrap();
    let expected_digest = canonical_sha256(&work).unwrap();
    assert_eq!(digest, Some(expected_digest));
    let prepared = preparation.event_cursor;
    let started = commit_fixture_start(store, preparation);
    assert_eq!(started.stream_id, prepared.stream_id);
    assert!(started.sequence > prepared.sequence);
    let before = read_attempt_state(store, &binding);
    assert_eq!(before.invocation, "running");
    assert_eq!(before.attempt, "running");
    assert_eq!(before.reservation, "held");

    let version = "unleash.agent-worker.v2";
    let (result, replies) = run_fixture_worker(&bootstrap, &permit);
    assert!(result.is_ok(), "task permit refused: {result:?}");
    let ready = worker_reply(version, "ready", &binding);
    let mut activated = worker_reply(version, "activated", &binding);
    activated["workflow_task_digest"] = json!(expected_digest);
    assert_eq!(replies, vec![ready.clone(), activated]);
    assert_worker_confirmation(&replies, digest);

    let (without_permit, replies) = run_fixture_worker(&bootstrap, &[]);
    assert!(without_permit.is_ok());
    assert_eq!(replies, vec![ready.clone()]);

    let mut other = binding.clone();
    other.attempt_id = AttemptId::from_u128(0xf005_0101);
    assert_ne!(other.attempt_id, binding.attempt_id);
    let (refused, replies) = run_fixture_worker(&bootstrap, &task_permit(version, &other, &work));
    assert!(matches!(refused, Err(WorkerChannelError::Permit)));
    assert_eq!(replies, vec![ready.clone()]);

    let mut unrecognized_work = work;
    unrecognized_work["latest_version"] = json!(true);
    let (invalid, replies) = run_fixture_worker(
        &bootstrap,
        &task_permit(version, &binding, &unrecognized_work),
    );
    assert!(matches!(invalid, Err(WorkerChannelError::Message)));
    assert_eq!(replies, vec![ready]);
    assert_eq!(read_attempt_state(store, &binding), before);
    assert!(
        store
            .read_invocation_output_candidate(binding.attempt_id)
            .unwrap()
            .is_none()
    );
    fixture.store.shutdown().unwrap();
}

fn admit_task_fixture(fixture: &Fixture) -> AdmissionCommit {
    let store = &fixture.store;
    let (envelope, caller, _) = fixture.prepared_assignment();
    let assignment = store.assign_published_task(envelope, caller).unwrap();
    assert!(matches!(assignment, CommitOutcome::Committed(_)));
    let invocation = assignment
        .receipt()
        .result_ref
        .as_deref()
        .and_then(|reference| reference.strip_prefix("invocation:"))
        .unwrap()
        .parse()
        .unwrap();
    let unit = AdmissionUnit::Invocation(invocation);

    store
        .configure_execution_pool(ExecutionPoolParams::default())
        .unwrap();
    store
        .register_principal("admission-bench", "system", "test:worker-task-observer")
        .unwrap();
    let evidence = br#"{"source":"worker task fixture","eligible":true}"#;
    fixture.retain_object(evidence, "evidence", "worker-task", "admission");
    observe(store, Sha256Digest::from_bytes(evidence));
    let snapshot = store.execution_admission_snapshot(POOL).unwrap();
    let project = snapshot
        .queued
        .iter()
        .find(|candidate| candidate.unit == unit)
        .unwrap()
        .project_id;
    let admitted = store
        .commit_execution_admission(POOL, snapshot.token, move |_| {
            Ok(AdmissionDecision::Admit {
                unit,
                deficit_deltas: BTreeMap::from([(project, 0)]),
                consecutive_controls: 0,
                budgets: vec![],
            })
        })
        .unwrap();
    let admission = match admitted {
        AdmissionOutcome::Admitted(admission) => Some(*admission),
        AdmissionOutcome::Unchanged => None,
    };
    admission.unwrap()
}

fn register_later_task_definition(fixture: &Fixture) {
    let v1 = fixture
        .store
        .read_verified_object_bytes(fixture.plan.definition_hash)
        .unwrap();
    let mut v2: Value = serde_json::from_slice(&v1).unwrap();
    v2["version"] = json!(2);
    *v2.pointer_mut("/body/steps/0/inputs/base_snapshot")
        .unwrap() = json!("fixture-snapshot-v2");
    let bytes = canonicalize_to_vec(&v2).unwrap();
    let version = "workflow.fixture.m2-task:v2";
    fixture.retain_object(&bytes, "workflow_version", version, "content_hash");
    fixture
        .store
        .register_workflow_version(version, "published", Sha256Digest::from_bytes(&bytes))
        .unwrap();
}

fn commit_fixture_start(store: &UnleashStore, preparation: WorkerLaunchPreparation) -> EventCursor {
    let daemon = store.daemon_state().unwrap();
    let identity = WorkerProcessObservation {
        pid: std::process::id(),
        owner_uid: daemon.owner_uid,
        boot_identity: daemon.boot_identity,
        start_identity: "worker-task-fixture".to_owned(),
    };
    store
        .commit_invocation_worker_running(preparation, identity)
        .unwrap()
}

fn assert_ordinary_worker_protocol() {
    let directory = local_test_dir("worker-ordinary-permit").unwrap();
    let mut config = StoreConfig::new(directory.path());
    config.min_free_space_bytes = 64 * 1024 * 1024;
    let store = UnleashStore::open(config).unwrap();
    let (admission, _) = admit_worker_fixture(&store);
    let (preparation, binding, bootstrap) = prepare_frame(&store, admission).unwrap();
    assert!(preparation.workflow_task().is_none());
    let (permit, digest) = encode_worker_permit(&preparation, &binding).unwrap();
    assert!(digest.is_none());
    commit_fixture_start(&store, preparation);
    let (result, replies) = run_fixture_worker(&bootstrap, &permit);
    assert!(result.is_ok());
    let version = "unleash.agent-worker.v1";
    assert_eq!(
        replies,
        vec![
            worker_reply(version, "ready", &binding),
            worker_reply(version, "activated", &binding),
        ]
    );
    assert_worker_confirmation(&replies, digest);
    store.shutdown().unwrap();
}

fn assert_worker_confirmation(replies: &[Value], expected: Option<Sha256Digest>) {
    let ready: WorkerReply = serde_json::from_value(replies.first().unwrap().clone()).unwrap();
    let read_acknowledgement = || {
        serde_json::from_value::<WorkerActivationReply>(replies.get(1).unwrap().clone()).unwrap()
    };
    let confirmed = read_acknowledgement().confirm(&ready, expected).unwrap();
    assert_eq!(confirmed.binding, ready.binding);
    if expected.is_some() {
        let other = Sha256Digest::from_bytes(b"some other workflow task");
        assert!(
            read_acknowledgement()
                .confirm(&ready, Some(other))
                .is_none()
        );
    }
}

fn task_permit(version: &str, binding: &WorkerBinding, work: &Value) -> Vec<u8> {
    encode_frame(&json!({
        "wire_version": version,
        "binding": binding,
        "workflow_task": work,
    }))
    .unwrap()
}

fn worker_reply(version: &str, kind: &str, binding: &WorkerBinding) -> Value {
    json!({
        "wire_version": version,
        "kind": kind,
        "pid": std::process::id(),
        "binding": binding,
    })
}

fn run_fixture_worker(
    bootstrap: &[u8],
    permit: &[u8],
) -> (Result<(), WorkerChannelError>, Vec<Value>) {
    let mut input = bootstrap.to_vec();
    input.extend_from_slice(permit);
    let mut output = Vec::new();
    let result = run_inherited_channel(input.as_slice(), &mut output);
    let mut reader = output.as_slice();
    let mut replies = Vec::new();
    while let Some(frame) = read_frame(&mut reader).unwrap() {
        replies.push(serde_json::from_slice(&frame).unwrap());
    }
    (result, replies)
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

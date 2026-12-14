// SPDX-License-Identifier: Apache-2.0
//! In-memory worker channels for durably started invocations.

#[path = "../../tests/support/workflow_sequence.rs"]
mod workflow_sequence;

use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use unleash_agent_worker::{
    WorkerActivationReply, WorkerBinding, WorkerChannelError, WorkerOutputFrame, WorkerReply,
    WorkerReplyKind, WorkerWireVersion, run_inherited_channel,
};
use unleash_domain::{
    ActorId, AgentLevel, AttemptId, DaemonInstanceId, GuardTruth, InvocationId, ProjectId,
    Revision, RunId, RunState, Sha256Digest,
};
use unleash_harness::contract::{SchemaCheck, SchemaVerdict, evaluate_schema_rule};
use unleash_platform::{current_boot_identity, effective_uid};
use unleash_protocol::{
    CommandEnvelope, EventCursor, ReceiptState, canonical_sha256, canonicalize_to_vec, read_frame,
};
use unleash_store::{
    AdmissionCommit, AggregateKind, CallerAuthority, CommandMutation, CommitCommandRequest,
    CommitOutcome, ConfiguredProviderProfile, FenceAssertion, PreparedTaskAssignment,
    ProviderProfileConfiguration, ProviderProfilePreparation, ReadEventsOutcome, StoreConfig,
    StoreError, UnleashStore, WorkerLaunchPreparation, WorkerProcessObservation,
    WorkerWorkflowTask, WorkflowEntryContract, WorkflowEntryRulePass,
    WorkflowValidationRegistryScope,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

use super::{
    WorkerLaunchError, WorkerPermitExpectation, collect_owned_invocation_output, encode_frame,
    encode_worker_permit, evaluate_owned_invocation_output, prepare_frame,
};
use crate::admission_fixture::POOL;
use crate::worker_shutdown_tests::worker_admission_fixture::{
    admit_worker_fixture, worker_test_executable,
};
use crate::workflow_run::{
    self,
    workflow_task::{Fixture, initial_context_fixture, zero_call_limits},
};
use crate::workflow_validation_catalogue::{local_contract_rules, matches_local_contract_profile};

const OUTPUT_JSON: &str = " {\r\n  \"bulk\": true,\r\n  \"nom\": \"été\"\r\n}\r\n";
const SKILL_OPERATOR: &str = "user:worker-skill-fixture";

#[test]
fn t_f003_001_collects_owned_invocation_output() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let directory = local_test_dir("worker-collect-output").unwrap();
    let store = Arc::new(UnleashStore::open(StoreConfig::new(directory.path())).unwrap());
    let (admission, _) = admit_worker_fixture(&store);
    let (preparation, header, _) = prepare_frame(&store, admission).unwrap();
    let binding = header.binding;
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

/// T-F005-001 — La tâche d'un run réel est livrée au worker après activation, avec sa compétence
/// d'entrée épinglée (canal V3). Depuis la réconciliation du 29 novembre, une affectation n'est
/// admise que sur l'inventaire attesté de ses effets (REQ-AGENT-005) : la fixture synthétique sans
/// compétence d'entrée (permis V2) n'est plus admissible ; les refus de permis sont vérifiés en V3.
#[test]
fn t_f005_001_delivers_pinned_task_after_activation() {
    assert_ordinary_worker_protocol();

    let directory = local_test_dir("worker-pinned-task").unwrap();
    let mut config = StoreConfig::new(directory.path());
    // The storage floor is exercised separately by the Store tests.
    config.min_free_space_bytes = 64 * 1024 * 1024;
    let (fixture, _, _, admission) = prepare_skill_activation(config, |_| {}, |_, _| {});
    let store = &fixture.store;
    let (task_id, step_id): (String, String) = store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT t.task_id,t.step_id FROM tasks t WHERE t.run_id=?1",
                [workflow_run::RUN.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .unwrap();
    let (preparation, header, bootstrap) = prepare_frame(store, admission).unwrap();
    let binding = header.binding;
    let task = preparation.workflow_task().unwrap();
    let definition_hash = task.definition_hash();
    register_later_task_definition(&fixture, definition_hash);
    let work = worker_task_document(task);
    assert_eq!(
        work,
        json!({
            "run_id": workflow_run::RUN,
            "step_id": step_id,
            "task_id": task_id,
            "workflow_version_id": workflow_run::PUBLISHED,
            "definition_hash": definition_hash,
            "contract_version_id": "contract-v1",
            "inputs": {
                "change_request": "Réaliser la modification du scope",
                "base_snapshot": "fixture-snapshot-base",
            },
        })
    );
    // La définition livrée est celle que le run a engagée, pas la version postérieure.
    let engaged: Value =
        serde_json::from_slice(&store.read_verified_object_bytes(definition_hash).unwrap())
            .unwrap();
    assert_eq!(
        engaged.pointer("/body/inputs/base_snapshot"),
        Some(&json!("fixture-snapshot-base"))
    );
    assert_eq!(
        Sha256Digest::from_bytes(&canonicalize_to_vec(&engaged).unwrap()),
        definition_hash
    );

    let (permit, expectation) =
        encode_worker_permit(&preparation, &binding, header.wire_version).unwrap();
    let expected_digest = canonical_sha256(&work).unwrap();
    let prepared = preparation.event_cursor;
    let started = commit_fixture_start(store, preparation);
    assert_eq!(started.stream_id, prepared.stream_id);
    assert!(started.sequence > prepared.sequence);
    let before = read_attempt_state(store, &binding);
    assert_eq!(before.invocation, "running");
    assert_eq!(before.attempt, "running");
    assert_eq!(before.reservation, "held");

    let version = "unleash.agent-worker.v3";
    assert_eq!(
        read_worker_message(&bootstrap).get("wire_version"),
        Some(&json!(version)),
        "a workflow task with a retained entry skill requires V3"
    );
    let entry_skill = read_worker_message(&permit)
        .get("entry_skill")
        .cloned()
        .unwrap();
    let (result, replies) = run_fixture_worker(&bootstrap, &permit);
    assert!(result.is_ok(), "task permit refused: {result:?}");
    let ready = worker_reply(version, "ready", &binding);
    let mut activated = worker_reply(version, "activated", &binding);
    let fields = activated.as_object_mut().unwrap();
    fields.insert("workflow_task_digest".into(), json!(expected_digest));
    fields.insert(
        "entry_skill_pin_digest".into(),
        json!(canonical_sha256(entry_skill.get("pin").unwrap()).unwrap()),
    );
    assert_eq!(replies, vec![ready, activated]);
    assert_skill_confirmation(&replies, expectation);
    assert_task_permit_refusals(version, &bootstrap, &binding, &work, &entry_skill);
    assert_eq!(read_attempt_state(store, &binding), before);
    assert!(
        store
            .read_invocation_output_candidate(binding.attempt_id)
            .unwrap()
            .is_none()
    );
    fixture.store.shutdown().unwrap();
}

fn assert_task_permit_refusals(
    version: &str,
    bootstrap: &[u8],
    binding: &WorkerBinding,
    work: &Value,
    entry_skill: &Value,
) {
    let ready = worker_reply(version, "ready", binding);
    let (without_permit, replies) = run_fixture_worker(bootstrap, &[]);
    assert!(without_permit.is_ok());
    assert_eq!(replies, vec![ready.clone()]);

    let mut other = binding.clone();
    other.attempt_id = AttemptId::from_u128(0xf005_0101);
    assert_ne!(other.attempt_id, binding.attempt_id);
    let wrong_permit = task_permit(version, &other, work, entry_skill);
    let (refused, replies) = run_fixture_worker(bootstrap, &wrong_permit);
    assert!(matches!(refused, Err(WorkerChannelError::Permit)));
    assert_eq!(replies, vec![ready.clone()]);

    let mut bad_work = work.clone();
    bad_work
        .as_object_mut()
        .unwrap()
        .insert("latest_version".into(), json!(true));
    let invalid_permit = task_permit(version, binding, &bad_work, entry_skill);
    let (invalid, replies) = run_fixture_worker(bootstrap, &invalid_permit);
    assert!(matches!(invalid, Err(WorkerChannelError::Message)));
    assert_eq!(replies, vec![ready]);
}

#[test]
fn t_f005_001_delivers_pinned_skill_after_activation() {
    let directory = local_test_dir("worker-pinned-skill").unwrap();
    let mut config = StoreConfig::new(directory.path());
    // The storage floor is exercised separately by the Store tests.
    config.min_free_space_bytes = 64 * 1024 * 1024;
    let (fixture, project, skill_json, admission) =
        prepare_skill_activation(config, |_| {}, |_, _| {});
    let store = &fixture.store;
    let attempt = admission.attempt_id.unwrap();
    let (preparation, header, bootstrap) = prepare_frame(store, admission).unwrap();
    let binding = header.binding;
    assert_eq!(binding.attempt_id, attempt);
    let task = preparation.workflow_task().unwrap();
    assert_eq!(task.run_id(), workflow_run::RUN);
    assert_eq!(task.workflow_version_id(), workflow_run::PUBLISHED);
    let work = worker_task_document(task);
    let skill = task.entry_skill().unwrap();
    let pin = skill.pin();
    let content_hash = Sha256Digest::from_bytes(skill_json.as_bytes());
    assert_eq!(pin.entry_kind, "skill");
    assert_eq!(pin.entry_id.as_str(), "skill.fixture");
    assert_eq!(pin.registry_version_id.as_str(), "skill-v1");
    assert_eq!(pin.version, 1);
    assert_eq!(pin.scope, WorkflowValidationRegistryScope::Project(project));
    assert_eq!(pin.content_hash, content_hash);
    assert_eq!(skill.bytes(), skill_json.as_bytes());

    let expected_pin = json!({
        "entry_kind": "skill",
        "entry_id": "skill.fixture",
        "registry_version_id": "skill-v1",
        "version": 1,
        "scope": {"kind": "project", "owner_id": project},
        "content_hash": content_hash,
        "byte_length": skill_json.len(),
    });
    let (permit, expectation) =
        encode_worker_permit(&preparation, &binding, header.wire_version).unwrap();
    let prepared = preparation.event_cursor;
    let started = commit_fixture_start(store, preparation);
    assert_eq!(started.stream_id, prepared.stream_id);
    assert!(started.sequence > prepared.sequence);

    let version = "unleash.agent-worker.v3";
    assert_eq!(
        read_worker_message(&bootstrap).get("wire_version"),
        Some(&json!(version)),
        "a workflow task with a retained entry skill requires V3"
    );
    assert_eq!(
        read_worker_message(&permit),
        json!({
            "wire_version": version,
            "binding": binding,
            "workflow_task": work,
            "entry_skill": {"pin": expected_pin, "bundle_json": skill_json},
        })
    );
    let (result, replies) = run_fixture_worker(&bootstrap, &permit);
    assert!(result.is_ok(), "skill permit refused: {result:?}");
    let mut activated = worker_reply(version, "activated", &binding);
    let fields = activated.as_object_mut().unwrap();
    fields.insert(
        "workflow_task_digest".into(),
        json!(canonical_sha256(&work).unwrap()),
    );
    fields.insert(
        "entry_skill_pin_digest".into(),
        json!(canonical_sha256(&expected_pin).unwrap()),
    );
    assert_eq!(
        replies,
        [worker_reply(version, "ready", &binding), activated]
    );
    assert_skill_confirmation(&replies, expectation);
    fixture.store.shutdown().unwrap();
}

#[test]
fn t_f005_001_delivers_native_skill_on_the_v4_worker_channel() {
    const WIRE_VERSION: &str = "unleash.agent-worker.v4";
    const OUTPUT: &str =
        r#"{"sha256":"sha256:abaa47f5ad3f64724ed045d310d2014af03eecd815771656b85c7f7d76d1accf"}"#;
    let directory = local_test_dir("worker-native-skill-wire").unwrap();
    let mut config = StoreConfig::new(directory.path());
    config.min_free_space_bytes = 64 * 1024 * 1024;
    let (fixture, _, skill_json, admission) =
        prepare_skill_activation(config, |_| {}, configure_native_skill);
    let (preparation, header, bootstrap) = prepare_frame(&fixture.store, admission).unwrap();
    let binding = header.binding;
    let (permit, expectation) =
        encode_worker_permit(&preparation, &binding, header.wire_version).unwrap();
    commit_fixture_start(&fixture.store, preparation);

    assert_eq!(
        read_worker_message(&bootstrap).get("wire_version"),
        Some(&json!(WIRE_VERSION)),
        "the pinned native skill selects the V4 bootstrap"
    );
    let sent = read_worker_message(&permit);
    assert_eq!(sent.get("wire_version"), Some(&json!(WIRE_VERSION)));
    assert_eq!(
        sent.pointer("/entry_skill/bundle_json")
            .and_then(Value::as_str),
        Some(skill_json.as_str())
    );
    let (result, replies) = run_fixture_worker(&bootstrap, &permit);
    assert!(result.is_ok(), "native permit refused: {result:?}");
    assert_eq!(replies.len(), 3);
    assert_eq!(
        replies.first(),
        Some(&worker_reply(WIRE_VERSION, "ready", &binding))
    );
    assert_skill_confirmation(&replies, expectation);
    assert_eq!(
        replies.get(2),
        Some(&json!({
            "kind": "output_candidate", "wire_version": WIRE_VERSION, "pid": std::process::id(),
            "binding": binding, "output_json": OUTPUT
        }))
    );
    fixture.store.shutdown().unwrap();
}

fn configure_native_skill(skill: &mut Value, profile: &mut Value) {
    let mut native: Value = serde_json::from_str(include_str!(
        "../../../../.claude/examples/native-json-sha256-skill.json"
    ))
    .unwrap();
    for key in ["skill_id", "version", "scope"] {
        native
            .as_object_mut()
            .unwrap()
            .insert(key.into(), skill.get(key).unwrap().clone());
    }
    let rule = native.pointer("/contract/rules/0").unwrap().clone();
    let input = native.get("input_schema").unwrap().clone();
    let output = native.get("output_schema").unwrap().clone();
    configure_fixture_contract_schemas(&mut native, profile, &rule, input, output);
    *skill = native;
}

fn configure_native_sequence_skill(skill: &mut Value, profile: &mut Value) {
    configure_native_skill(skill, profile);
    let input = json!({
        "id": "input-shape", "validator": "json_schema", "phase": "input",
        "severity": "required", "on_unknown": "fail", "parameters": {"target": "input"}
    });
    let pin = json!({"id": "input-shape", "sha256": canonical_sha256(&input).unwrap().hex()});
    skill
        .pointer_mut("/contract/rules")
        .and_then(Value::as_array_mut)
        .expect("pinned completion rule")
        .insert(0, input);
    profile
        .get_mut("required_rules")
        .and_then(Value::as_array_mut)
        .expect("pinned completion rule digest")
        .push(pin);
}

pub(crate) fn prepare_native_sequence_admission(directory: &Path) -> (Fixture, AdmissionCommit) {
    let boot = current_boot_identity().unwrap();
    let config = native_sequence_store_config(directory);
    // The daemon installs the observed boot during recovery, before granting a lease.
    let fresh = UnleashStore::open(config.clone()).unwrap();
    fresh.initialize_daemon_principals().unwrap();
    let instance = DaemonInstanceId::from_uuid(config.id_generator.new_uuid());
    let (_, previous, started) = fresh
        .enter_daemon_recovery(boot.as_str(), instance)
        .unwrap();
    crate::recovery::classify_and_finish_recovery(&fresh, previous, started.event_id).unwrap();
    fresh.shutdown().unwrap();
    let (fixture, _, _, admission) = prepare_skill_activation(
        config,
        |workflow| {
            let developer = workflow.pointer("/bindings/developer").unwrap().clone();
            *workflow.get_mut("bindings").unwrap() = json!({"developer": developer});
            let expected = canonical_sha256(workflow.pointer("/body/inputs").unwrap()).unwrap();
            workflow_sequence::sequence_at_budget(workflow, 2);
            *workflow.pointer_mut("/completion/success_when").unwrap() = json!({
                "op": "eq", "path": "/results/delivery/outputs/sha256", "value": expected
            });
            unleash_harness::ast::decode(&canonicalize_to_vec(workflow).unwrap())
                .expect("the complete one-child native workflow must decode before publication");
        },
        configure_native_sequence_skill,
    );
    assert_eq!(admission.lease.boot_identity, boot.as_str());
    (fixture, admission)
}

/// The store directory of a native sequence fixture, on any later reopening.
fn native_sequence_store_config(directory: &Path) -> StoreConfig {
    let mut config = StoreConfig::new(directory);
    config.owner_uid = effective_uid();
    let boot = current_boot_identity().unwrap();
    boot.as_str().clone_into(&mut config.boot_identity);
    config.min_free_space_bytes = 64 * 1024 * 1024;
    config
}

/// The fixture's real worker until its owned normal exit: its validated output has a
/// persisted completion verdict, and nothing has closed the attempt yet.
struct ObservedCompletion {
    store: Arc<UnleashStore>,
    preparation: WorkerLaunchPreparation,
    identity: WorkerProcessObservation,
    start: EventCursor,
    verdict: (EventCursor, Sha256Digest),
    exit: std::process::ExitStatus,
    binding: WorkerBinding,
}

fn observe_native_sequence_completion(
    fixture: Fixture,
    admission: AdmissionCommit,
) -> ObservedCompletion {
    let store = Arc::new(fixture.store);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let pending = runtime
        .block_on(super::prepare_invocation_worker(
            Arc::clone(&store),
            admission,
            &worker_test_executable(),
        ))
        .unwrap();
    let preparation = pending.preparation().clone();
    let identity = pending.process_observation();
    let binding = pending.ready().binding.clone();
    assert_eq!(
        preparation.workflow_task().unwrap().run_id(),
        workflow_run::RUN
    );
    let mut worker = runtime
        .block_on(pending.activate(Arc::clone(&store)))
        .unwrap();
    let start = worker.start_cursor();
    let verdict = runtime
        .block_on(worker.collect_output_until_shutdown(std::future::pending()))
        .unwrap()
        .expect("pinned completion verdict for the native sequence");
    let exit = runtime.block_on(worker.pending.reap()).unwrap();
    assert!(exit.success());
    ObservedCompletion {
        store,
        preparation,
        identity,
        start,
        verdict,
        exit,
        binding,
    }
}

#[test]
#[ignore = "requires the packaged Rust worker via UNLEASH_TEST_AGENT_WORKER_BIN"]
fn t_f008_006_refuses_native_sequence_completion_after_run_revision_advances() {
    assert_native_sequence_revision_conflict(RevisionChange::DuringGuard);
}

#[test]
#[ignore = "requires the packaged Rust worker via UNLEASH_TEST_AGENT_WORKER_BIN"]
fn t_f008_006_refuses_native_sequence_completion_when_run_advanced_after_verdict() {
    assert_native_sequence_revision_conflict(RevisionChange::BeforeSnapshot);
}

// T-F008-006 / AC-F008-006 / REQ-CONTRACT-006 — a committed completion is served again
// from its recorded verdict once the store is reopened, and it appends nothing.
#[test]
#[ignore = "requires the packaged Rust worker via UNLEASH_TEST_AGENT_WORKER_BIN"]
fn t_f008_006_replays_committed_native_sequence_completion_from_the_recorded_verdict() {
    let directory = local_test_dir("native-sequence-completion-replay").unwrap();
    let (fixture, admission) = prepare_native_sequence_admission(directory.path());
    let run = workflow_run::RUN;
    let project = fixture_run_project(&fixture);
    let ObservedCompletion {
        store,
        preparation,
        identity,
        start,
        verdict: completion,
        exit,
        binding,
    } = observe_native_sequence_completion(fixture, admission);
    let owned = read_attempt_state(&store, &binding);
    let verdict_revision = completion_verdict_run_revision(
        &store,
        start,
        completion.0,
        binding.attempt_id,
        owned.revision,
    );
    let committed = store
        .finish_native_sequence(
            preparation.clone(),
            (start, identity.clone()),
            completion,
            exit,
            super::sequence::evaluate_done,
        )
        .expect("the passing recorded verdict closes the native sequence");
    let closed = store.get_run_snapshot(run, project, None).unwrap();
    assert_eq!(closed.value.state, "succeeded");
    assert_eq!(closed.cursor, committed);
    // The causal closure is engaged at the revision the verdict was recorded at.
    assert_eq!(
        u64::try_from(closed.value.revision).unwrap(),
        verdict_revision.next().as_u64()
    );
    assert_eq!(
        run_journal(&store, start, run),
        ["ContractEvaluated", "RunTerminated"]
    );
    Arc::into_inner(store).unwrap().shutdown().unwrap();

    // Restart: a new store writer reopens the same directory; the former writer is gone.
    let store = UnleashStore::open(native_sequence_store_config(directory.path())).unwrap();
    let reopened = store.get_run_snapshot(run, project, None).unwrap();
    let replayed = store
        .finish_native_sequence(
            preparation,
            (start, identity),
            completion,
            exit,
            super::sequence::evaluate_done,
        )
        .expect("the committed causal chain is served again from its recorded verdict");
    assert_eq!(replayed, committed);
    let after = store.get_run_snapshot(run, project, None).unwrap();
    assert_eq!(
        after.cursor, reopened.cursor,
        "the replay must append no event"
    );
    assert_eq!(after.value.revision, reopened.value.revision);
    assert_eq!(
        run_journal(&store, start, run),
        ["ContractEvaluated", "RunTerminated"]
    );
    store.shutdown().unwrap();
}

/// The project of the fixture's run, read from one of its command envelopes.
fn fixture_run_project(fixture: &Fixture) -> ProjectId {
    let envelope = fixture.envelope(
        0xf008_0061,
        workflow_run::RUN.as_uuid(),
        Revision::INITIAL,
        "FixtureTransitionRun",
    );
    envelope.project_id.unwrap()
}

/// Event types recorded on the run aggregate after the attempt start.
fn run_journal(store: &UnleashStore, start: EventCursor, run: RunId) -> Vec<String> {
    let ReadEventsOutcome::Events { events, .. } = store
        .read_events(start.stream_id, start.sequence, 64, None)
        .unwrap()
    else {
        panic!("the native worker journal must be readable after InvocationStarted");
    };
    events
        .iter()
        .filter(|event| event.aggregate_id == run.as_uuid())
        .map(|event| event.event_type.clone())
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RevisionChange {
    BeforeSnapshot,
    DuringGuard,
}

fn assert_native_sequence_revision_conflict(change: RevisionChange) {
    let directory = local_test_dir("native-sequence-run-revision").unwrap();
    let (fixture, admission) = prepare_native_sequence_admission(directory.path());
    let run = workflow_run::RUN;
    let mut advance = fixture.envelope(
        0xf008_0060,
        run.as_uuid(),
        Revision::INITIAL,
        "FixtureTransitionRun",
    );
    let project = advance.project_id.unwrap();
    let lease = admission.lease.clone();
    let ObservedCompletion {
        store,
        preparation,
        identity,
        start,
        verdict: completion,
        exit,
        binding,
    } = observe_native_sequence_completion(fixture, admission);

    let before = store.get_run_snapshot(run, project, None).unwrap();
    assert_eq!(before.value.state, "running");
    assert_eq!(before.cursor, completion.0);
    let owned = read_attempt_state(&store, &binding);
    assert_eq!(owned.attempt, "running");
    assert_eq!(owned.reservation, "held");
    let revision = completion_verdict_run_revision(
        &store,
        start,
        completion.0,
        binding.attempt_id,
        owned.revision,
    );
    assert_eq!(
        revision.as_u64(),
        u64::try_from(before.value.revision).unwrap()
    );
    advance.expected_revision = revision;
    let mut pending_advance = Some(advance);
    let mut advance_at = |point| {
        if change == point {
            let envelope = pending_advance.take().expect("one revision change");
            advance_running_fixture_revision(&store, envelope);
        }
    };
    advance_at(RevisionChange::BeforeSnapshot);
    let result = store.finish_native_sequence(
        preparation,
        (start, identity),
        completion,
        exit,
        |definition, candidate| {
            let done = super::sequence::evaluate_done(definition, candidate)
                .expect("evaluate the pinned guard against the actual worker output");
            assert_eq!(done, GuardTruth::True);
            advance_at(RevisionChange::DuringGuard);
            Ok(done)
        },
    );
    assert!(
        pending_advance.is_none(),
        "missing run revision change: {result:?}"
    );
    assert_completion_conflict(&result, revision);
    let after = store.get_run_snapshot(run, project, None).unwrap();
    assert_eq!(after.value.state, "running");
    assert_eq!(after.value.revision, before.value.revision + 1);
    assert_eq!(
        after.cursor, before.cursor,
        "the journal must end at the persisted output verdict"
    );
    assert_eq!(read_attempt_state(&store, &binding), owned);
    store
        .validate_lease_fence(&FenceAssertion {
            lease_id: lease.lease_id,
            authority_generation: lease.authority_generation,
            daemon_epoch: lease.daemon_epoch,
            fence: lease.fence,
            owner_id: lease.owner_id,
        })
        .unwrap();
    Arc::into_inner(store).unwrap().shutdown().unwrap();
}

fn completion_verdict_run_revision(
    store: &UnleashStore,
    start: EventCursor,
    completion: EventCursor,
    attempt: AttemptId,
    invocation_revision: i64,
) -> Revision {
    let ReadEventsOutcome::Events { events, .. } = store
        .read_events(start.stream_id, start.sequence, 32, None)
        .unwrap()
    else {
        panic!("the native worker journal must be readable after InvocationStarted");
    };
    let verdict = events
        .iter()
        .find(|event| EventCursor::new(event.stream_id, event.sequence) == completion)
        .expect("the worker's persisted completion cursor must identify its verdict");
    assert_eq!(verdict.event_type, "ContractEvaluated");
    assert_eq!(verdict.aggregate_id, workflow_run::RUN.as_uuid());
    assert_eq!(verdict.payload.get("phase"), Some(&json!("completion")));
    assert_eq!(verdict.payload.get("verdict"), Some(&json!("pass")));
    assert_eq!(verdict.payload.get("attempt_id"), Some(&json!(attempt)));
    assert_eq!(
        verdict.payload.get("evaluated_subject_revision"),
        Some(&json!(invocation_revision))
    );
    verdict.aggregate_revision
}

fn assert_completion_conflict(result: &Result<EventCursor, StoreError>, revision: Revision) {
    let Err(StoreError::RevisionConflict {
        current_revision,
        expected_revision,
        command_id: None,
    }) = result
    else {
        panic!("completion evaluated at {revision:?} must refuse the advanced run: {result:?}");
    };
    assert_eq!(*expected_revision, revision);
    assert_eq!(*current_revision, revision.next());
}

fn advance_running_fixture_revision(store: &UnleashStore, mut envelope: CommandEnvelope) {
    let actor = ActorId::new(SKILL_OPERATOR).unwrap();
    envelope.actor_ref = Some(actor.to_string());
    let run_id = RunId::from_uuid(envelope.aggregate_id);
    let project = envelope.project_id.unwrap();
    let next = envelope.expected_revision.next();
    let outcome = store
        .commit_command(CommitCommandRequest {
            actor_id: actor,
            envelope,
            target_aggregate: AggregateKind::WorkflowRun,
            operation_id: None,
            receipt_state: ReceiptState::Completed,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::TransitionWorkflowRun {
                run_id,
                target_state: RunState::Running,
                ended_at_ms: None,
            },
            events: vec![],
            capacity_reservations: vec![],
            budget_reservations: vec![],
        })
        .expect("the independent fixture command must advance the running revision");
    assert!(matches!(outcome, CommitOutcome::Committed(_)));
    assert_eq!(outcome.receipt().new_revision, next);
    let advanced = store.get_run_snapshot(run_id, project, None).unwrap().value;
    assert_eq!(advanced.state, "running");
    assert_eq!(u64::try_from(advanced.revision).unwrap(), next.as_u64());
}

#[test]
fn t_f005_001_retains_and_checks_v3_skill_output() {
    let rule = fixture_schema_rule("output-shape", "completion", "output");
    assert_fixture_skill_output(
        &rule,
        |length| json!(length),
        r#"{"length":3}"#,
        SchemaVerdict::Pass,
    );
    assert_fixture_skill_output(
        &rule,
        |length| json!(length.to_string()),
        r#"{"length":"3"}"#,
        SchemaVerdict::Fail,
    );
}

#[test]
fn t_f005_001_checks_v3_output_shape_with_an_input_only_contract() {
    let rule = fixture_schema_rule("input-shape", "input", "input");
    assert_fixture_skill_output(
        &rule,
        |length| json!(length.to_string()),
        r#"{"length":"3"}"#,
        SchemaVerdict::Fail,
    );
}

fn fixture_schema_rule(id: &str, phase: &str, target: &str) -> Value {
    json!({
        "id": id, "validator": "json_schema", "phase": phase,
        "severity": "required", "on_unknown": "block", "parameters": {"target": target}
    })
}

fn assert_fixture_skill_output(
    rule: &Value,
    encode_length: impl FnOnce(usize) -> Value,
    expected_json: &str,
    expected_verdict: SchemaVerdict,
) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let directory = local_test_dir("worker-skill-output").unwrap();
    let mut config = StoreConfig::new(directory.path());
    config.min_free_space_bytes = 64 * 1024 * 1024;
    let (fixture, project, skill_json, admission) = prepare_skill_activation(
        config,
        |workflow| {
            workflow
                .get_mut("body")
                .and_then(Value::as_object_mut)
                .unwrap()
                .insert("inputs".into(), json!({"text": "abc"}));
        },
        |skill, profile| configure_fixture_output_contract(skill, profile, rule),
    );
    let store = Arc::new(fixture.store);
    let attempt = admission.attempt_id.unwrap();
    let (preparation, header, bootstrap) = prepare_frame(&store, admission).unwrap();
    let binding = header.binding;
    let (permit, expectation) =
        encode_worker_permit(&preparation, &binding, header.wire_version).unwrap();
    let identity = fixture_process_observation(&store);
    let start = store
        .commit_invocation_worker_running(preparation.clone(), identity.clone())
        .unwrap();
    let (result, replies) = run_fixture_worker(&bootstrap, &permit);
    assert!(result.is_ok(), "skill permit refused: {result:?}");
    let ready: WorkerReply = serde_json::from_value(replies.first().unwrap().clone()).unwrap();
    let reply = serde_json::from_value(replies.get(1).unwrap().clone()).unwrap();
    let activated = expectation.confirm(reply, &ready).unwrap();
    assert_eq!(activated.wire_version, WorkerWireVersion::V3);
    assert_eq!(activated.binding, binding);
    assert_eq!(activated.binding.attempt_id, attempt);
    assert_eq!(activated.pid, identity.pid);

    let received = read_worker_message(&permit);
    assert_eq!(
        received
            .pointer("/entry_skill/pin/registry_version_id")
            .and_then(Value::as_str),
        Some("skill-v1")
    );
    assert_eq!(
        received
            .pointer("/entry_skill/bundle_json")
            .and_then(Value::as_str),
        Some(skill_json.as_str())
    );
    assert_fixture_output_contract(&store, project, &received, rule);
    let input = received.pointer("/workflow_task/inputs").unwrap();
    assert_eq!(input, &json!({"text": "abc"}));
    // The fixture produces a result for the confirmed permit on the inherited channel.
    let length = input.get("text").and_then(Value::as_str).unwrap().len();
    let output_json = json!({"length": encode_length(length)}).to_string();
    let frame = encode_frame(&WorkerOutputFrame::OutputCandidate {
        wire_version: activated.wire_version,
        pid: activated.pid,
        binding: activated.binding.clone(),
        output_json,
    })
    .unwrap();

    let before = read_attempt_state(&store, &activated.binding);
    let digest = runtime
        .block_on(collect_owned_invocation_output(
            &mut frame.as_slice(),
            &store,
            &preparation,
            start,
            &identity,
            &activated,
            std::future::pending(),
        ))
        .unwrap()
        .unwrap();
    assert_eq!(digest, Sha256Digest::from_bytes(expected_json.as_bytes()));
    let retained = store.read_invocation_output_candidate(attempt).unwrap();
    assert_eq!(retained.as_deref(), Some(expected_json.as_bytes()));
    assert_eq!(
        evaluate_owned_invocation_output(&store, &preparation, digest).unwrap(),
        expected_verdict
    );
    assert_eq!(read_attempt_state(&store, &activated.binding), before);
    Arc::into_inner(store).unwrap().shutdown().unwrap();
}

fn configure_fixture_output_contract(skill: &mut Value, profile: &mut Value, rule: &Value) {
    let input = json!({
        "type": "object",
        "required": ["text"],
        "properties": {"text": {"type": "string"}},
        "additionalProperties": false
    });
    let output = json!({
        "type": "object",
        "required": ["length"],
        "properties": {"length": {"type": "integer"}},
        "additionalProperties": false
    });
    configure_fixture_contract_schemas(skill, profile, rule, input, output);
}

fn configure_fixture_contract_schemas(
    skill: &mut Value,
    profile: &mut Value,
    rule: &Value,
    input: Value,
    output: Value,
) {
    // REQ-SKILL-005 : le catalogue du profil suit le format de la compétence (v1 : version 1,
    // compétence native v2 : version 2) ; seuls ces profils ferment un inventaire d'effets établi.
    let catalogue_version = if skill.get("native_executor").is_some() {
        2
    } else {
        1
    };
    *profile = json!({
        "schema_version": "unleash.contract-profile.v1",
        "profile_id": "contract.fixture",
        "version": 1,
        "canonicalization": "RFC8785",
        "input_schema_sha256": canonical_sha256(&input).unwrap().hex(),
        "output_schema_sha256": canonical_sha256(&output).unwrap().hex(),
        "required_rules": [{
            "id": rule.get("id").unwrap(),
            "sha256": canonical_sha256(rule).unwrap().hex()
        }],
        "allowed_extension_validators": [],
        "execution_versions": {
            "compiler": {"id": "workflow-compiler", "version": 1},
            "evaluator": {"id": "contract-evaluator", "version": 1},
            "validator_catalog": {"id": "validator-catalog", "version": catalogue_version}
        }
    });
    let fields = skill.as_object_mut().unwrap();
    let _ = fields.remove("contract_profile");
    fields.insert("input_schema".into(), input);
    fields.insert("output_schema".into(), output);
    fields.insert(
        "contract".into(),
        json!({"contract_id": "contract.fixture", "version": 1, "rules": [rule]}),
    );
}

fn assert_fixture_output_contract(
    store: &UnleashStore,
    project: ProjectId,
    permit: &Value,
    rule: &Value,
) {
    let contract = permit
        .pointer("/workflow_task/contract_version_id")
        .and_then(Value::as_str)
        .unwrap();
    assert_eq!(contract, "contract-v1");
    let pin = store
        .read_workflow_validation_registry_entries(project)
        .unwrap()
        .into_iter()
        .find(|entry| {
            entry.entry_kind == "contract" && entry.registry_version_id.as_str() == contract
        })
        .unwrap();
    assert_eq!(pin.scope, WorkflowValidationRegistryScope::Project(project));
    assert_eq!(pin.version, 1);
    let bytes = store.read_verified_object_bytes(pin.content_hash).unwrap();
    let profile: Value = serde_json::from_slice(&bytes).unwrap();
    let bundle = permit
        .pointer("/entry_skill/bundle_json")
        .and_then(Value::as_str)
        .unwrap();
    let skill: Value = serde_json::from_str(bundle).unwrap();
    let rules = skill.pointer("/contract/rules").unwrap();
    assert_eq!(rules, &json!([rule]));
    let schema_digest = canonical_sha256(skill.get("output_schema").unwrap())
        .unwrap()
        .hex();
    let rule_digest = canonical_sha256(rules.get(0).unwrap()).unwrap().hex();
    assert_eq!(
        profile.get("output_schema_sha256"),
        Some(&json!(schema_digest))
    );
    assert_eq!(
        profile.get("required_rules"),
        Some(&json!([{"id": rule.get("id").unwrap(), "sha256": rule_digest}]))
    );
}

fn worker_task_document(task: &WorkerWorkflowTask) -> Value {
    json!({
        "run_id": task.run_id(),
        "step_id": task.step_id(),
        "task_id": task.task_id(),
        "workflow_version_id": task.workflow_version_id(),
        "definition_hash": task.definition_hash(),
        "contract_version_id": task.contract_version_id(),
        "inputs": task.inputs(),
    })
}

fn prepare_skill_activation(
    config: StoreConfig,
    customize_workflow: impl FnOnce(&mut Value),
    customize_contract: impl FnOnce(&mut Value, &mut Value),
) -> (Fixture, ProjectId, String, AdmissionCommit) {
    let mut skill = Value::Null;
    // Le rôle est exécutable sans arbre de travail : condition de l'inventaire d'effets attesté
    // de l'affectation (REQ-AGENT-005), lequel seul permet son admission.
    let (fixture, create, caller) = workflow_run::prepare_with_role_and_entry_documents(
        config,
        ActorId::new(SKILL_OPERATOR).unwrap(),
        AgentLevel::N,
        |workflow, scopes, project| {
            customize_workflow(workflow);
            *scopes.pointer_mut("/scopes/implementation").unwrap() =
                json!({"scope_id": project, "scope_revision": 1});
        },
        |role| {
            assert!(
                workflow_run::without_worktree(role),
                "la fixture doit déclarer une politique d arbre de travail"
            );
        },
        |entry, profile| {
            customize_contract(entry, profile);
            entry
                .as_object_mut()
                .unwrap()
                .insert("name".into(), json!("Résumer le texte d’été"));
            skill.clone_from(entry);
        },
    );
    let project = create.project_id.unwrap();
    let skill_bytes = canonicalize_to_vec(&skill).unwrap();
    fixture
        .store
        .create_prepared_workflow_run(create, caller.clone())
        .unwrap();
    let _ = fixture
        .store
        .start_prepared_workflow_run_with_contract(
            fixture.envelope(
                23,
                workflow_run::RUN.as_uuid(),
                Revision::new(1),
                "StartRun",
            ),
            caller.clone(),
            evaluate_fixture_entry_contract,
        )
        .unwrap();
    let assign = publish_skill_task_bundle(&fixture, &caller);
    let admission = assign_and_admit_task(&fixture, assign, caller.clone());

    skill
        .as_object_mut()
        .unwrap()
        .insert("version".into(), json!(2));
    let later_hash = workflow_run::publish_scoped_fixture_version(
        &fixture,
        caller.actor_id.as_str(),
        "skill",
        ("project", &project.to_string()),
        "skill.fixture",
        ("skill-v2", 2),
        &skill,
    );
    assert_ne!(later_hash, Sha256Digest::from_bytes(&skill_bytes));
    (
        fixture,
        project,
        String::from_utf8(skill_bytes).unwrap(),
        admission,
    )
}

fn evaluate_fixture_entry_contract(
    evidence: WorkflowEntryContract<'_>,
) -> Result<Vec<WorkflowEntryRulePass>, StoreError> {
    let pin = evidence.contract;
    let rules = local_contract_rules(evidence.skill, pin.entry_id.as_str(), pin.version).unwrap();
    assert!(matches_local_contract_profile(
        evidence.profile,
        pin.entry_id.as_str(),
        pin.version,
        evidence.skill,
        rules,
    )?);
    let mut inputs = rules
        .iter()
        .filter(|rule| rule.get("phase").and_then(Value::as_str) == Some("input"));
    let rule = inputs.next().expect("one pinned input rule");
    assert!(inputs.next().is_none(), "the fixture has one input rule");
    let validator = rule.get("validator").and_then(Value::as_str).unwrap();
    let result = evaluate_schema_rule(
        validator,
        rule.get("parameters").unwrap(),
        SchemaCheck {
            schema: evidence.skill.get("input_schema").unwrap(),
            instance: evidence.inputs,
        },
        SchemaCheck {
            schema: &Value::Null,
            instance: &Value::Null,
        },
    )
    .unwrap();
    assert_eq!(result, SchemaVerdict::Pass);
    Ok(vec![WorkflowEntryRulePass {
        rule_id: rule.get("id").and_then(Value::as_str).unwrap().to_owned(),
        rule_sha256: canonical_sha256(rule)?,
        validator: validator.to_owned(),
    }])
}

fn publish_skill_task_bundle(fixture: &Fixture, caller: &CallerAuthority) -> CommandEnvelope {
    let store = &fixture.store;
    let run = workflow_run::RUN;
    let (task, step, scope, trigger): (String, String, String, String) = store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT t.task_id,t.step_id,t.scope_id,e.event_id
                   FROM tasks t JOIN events e ON e.aggregate_id=t.run_id
                    AND e.event_type='NodeActivated'
                    AND json_extract(e.payload_json,'$.task_id')=t.task_id
                  WHERE t.run_id=?1",
                [run.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )?)
        })
        .unwrap();
    let agent = Uuid::from_u128(0x5102);
    let task_id = task.parse().unwrap();
    let mut create = fixture.envelope(24, agent, Revision::INITIAL, "CreateAgent");
    create.payload = serde_json::from_value(json!({
        "mission_id": fixture.mission, "mission_revision": 1,
        "task_id": task_id, "task_revision": 1,
    }))
    .unwrap();
    store
        .create_agent_from_task(create, caller.clone())
        .unwrap();
    let (assignment, session): (String, String) = store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT a.assignment_id,s.session_id
                   FROM mission_assignments a JOIN sessions s ON s.agent_id=a.agent_id
                  WHERE a.mission_id=?1 AND a.agent_id=?2 AND a.role_version_id='role-v1'",
                rusqlite::params![fixture.mission.to_string(), agent.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .unwrap();
    let profile = configure_skill_task_profile(fixture, caller);
    // REQ-MODEL-002 : le bundle est matérielisé depuis la politique de rôle épinglée. Ses
    // plafonds nuls rendent l'inventaire d'effets de l'affectation attestable (REQ-AGENT-005).
    let policy = fixture.publish_role_policy(caller, &profile, &zero_call_limits(), 0x5130);
    let (context_plan, context) = initial_context_fixture(store, &session, &[]);
    store
        .publish_initial_context(context_plan, &context, vec![])
        .unwrap();
    let mut assign = fixture.envelope(26, task_id, Revision::new(1), "AssignTask");
    let project = assign.project_id.unwrap();
    let bundle = json!({
        "schema_version": 1, "agent_id": agent, "session_id": session, "trigger_event_id": trigger,
        "mission_id": fixture.mission, "run_id": run, "step_id": step, "task_id": task_id,
        "role_version_id": "role-v1", "workflow_version_id": workflow_run::PUBLISHED,
        "contract_version_ids": ["contract-v1"],
        "requested_model_profile_version_id": profile.profile_version_ref,
        "requested_model_profile_digest": profile.configuration_digest,
        "allowed_model_policy_hash": canonical_sha256(&policy).unwrap(),
        "limits": policy.get("limits").unwrap(),
        "role_model_policy": policy.get("role_model_policy").unwrap(),
        "effective_model_policy": policy,
        "model_selection_binding": {
            "skill_ref": {"skill_id": "skill.fixture", "skill_version": 1,
                "skill_scope": {"kind": "project", "owner_id": project}}
        },
        "scope_id": scope, "scope_revision": 1, "initial_context_manifest_id": context_plan.manifest_id,
    });
    let preparation = PreparedTaskAssignment {
        daemon_epoch: context_plan.daemon_epoch,
        assignment_id: assignment.parse().unwrap(),
        assignment_epoch: 1,
        assignment_revision: Revision::new(1),
        trigger_event_id: trigger.parse().unwrap(),
        effective_bundle_hash: canonical_sha256(&bundle).unwrap(),
        invocation_id: InvocationId::from_u128(0x5103),
    };
    assign.payload.insert("agent_id".to_owned(), json!(agent));
    store
        .publish_effective_task_bundle(assign.clone(), caller.clone(), preparation, &bundle)
        .unwrap();
    assign
}

fn configure_skill_task_profile(
    fixture: &Fixture,
    caller: &CallerAuthority,
) -> ConfiguredProviderProfile {
    let profile_id = Uuid::from_u128(0x5104);
    let mut envelope = fixture.envelope(25, profile_id, Revision::INITIAL, "SetProviderProfile");
    envelope.actor_ref = Some(caller.actor_id.to_string());
    envelope.payload = serde_json::from_value(json!({
        "provider_kind": "lmstudio",
        "dialect": {"kind": "openai_chat_completions", "version": 1},
        "endpoint": "http://127.0.0.1:9/v1", "model": "entry-task-fixture",
        "locality": "local_only", "server_management": "user_managed", "auth": {"kind": "none"},
        "pricing": {"kind": "none_local"}, "declared_capabilities": ["text"],
        "limits": {"max_inflight": 1, "connect_timeout_ms": 2000, "queue_timeout_ms": 1000,
                   "load_timeout_ms": 180_000, "first_token_timeout_ms": 60_000,
                   "generation_timeout_ms": 300_000}
    }))
    .unwrap();
    let configuration = ProviderProfileConfiguration {
        schema_version: 1,
        profile_id,
        profile_version: 1,
        project_id: envelope.project_id,
        payload: serde_json::from_value(Value::Object(envelope.payload.clone())).unwrap(),
        secret_binding: None,
        catalog_binding: None,
    };
    let bytes = canonicalize_to_vec(&configuration).unwrap();
    let hash = Sha256Digest::from_bytes(&bytes);
    fixture.retain_object(
        &bytes,
        "entry_task_fixture",
        &profile_id.to_string(),
        "configuration",
    );
    fixture
        .store
        .commit_command(CommitCommandRequest {
            actor_id: caller.actor_id.clone(),
            envelope,
            target_aggregate: AggregateKind::ProviderProfile,
            operation_id: None,
            receipt_state: ReceiptState::Completed,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::SetProviderProfile {
                caller: caller.clone(),
                preparation: Box::new(ProviderProfilePreparation {
                    configuration,
                    content_object_hash: hash,
                }),
            },
            events: vec![],
            capacity_reservations: vec![],
            budget_reservations: vec![],
        })
        .unwrap();
    fixture
        .store
        .resolve_provider_profile_snapshot(profile_id, 1)
        .unwrap()
        .value
        .unwrap()
}

/// Admet l'affectation publiée sur l'inventaire attesté de ses effets (REQ-AGENT-005).
fn assign_and_admit_task(
    fixture: &Fixture,
    envelope: CommandEnvelope,
    caller: CallerAuthority,
) -> AdmissionCommit {
    let assignment = fixture
        .store
        .assign_published_task(envelope, caller)
        .unwrap();
    assert!(matches!(assignment, CommitOutcome::Committed(_)));
    let invocation = assignment
        .receipt()
        .result_ref
        .as_deref()
        .and_then(|reference| reference.strip_prefix("invocation:"))
        .unwrap()
        .parse()
        .unwrap();
    fixture.admit_attested_task(invocation)
}

/// Définition postérieure du même workflow : le run engagé garde la sienne.
fn register_later_task_definition(fixture: &Fixture, definition_hash: Sha256Digest) {
    let v1 = fixture
        .store
        .read_verified_object_bytes(definition_hash)
        .unwrap();
    let mut v2: Value = serde_json::from_slice(&v1).unwrap();
    v2.as_object_mut()
        .unwrap()
        .insert("version".into(), json!(2));
    // La fixture engage une définition réduite à sa tâche d'entrée : `body` est la tâche.
    *v2.pointer_mut("/body/inputs/base_snapshot").unwrap() = json!("fixture-snapshot-v2");
    let bytes = canonicalize_to_vec(&v2).unwrap();
    let version = "fixture.prepared-workflow:v2";
    fixture.retain_object(&bytes, "workflow_version", version, "content_hash");
    fixture
        .store
        .register_workflow_version(version, "published", Sha256Digest::from_bytes(&bytes))
        .unwrap();
}

fn commit_fixture_start(store: &UnleashStore, preparation: WorkerLaunchPreparation) -> EventCursor {
    store
        .commit_invocation_worker_running(preparation, fixture_process_observation(store))
        .unwrap()
}

fn fixture_process_observation(store: &UnleashStore) -> WorkerProcessObservation {
    let daemon = store.daemon_state().unwrap();
    WorkerProcessObservation {
        pid: std::process::id(),
        owner_uid: daemon.owner_uid,
        boot_identity: daemon.boot_identity,
        start_identity: "worker-task-fixture".to_owned(),
    }
}

fn assert_ordinary_worker_protocol() {
    let directory = local_test_dir("worker-ordinary-permit").unwrap();
    let mut config = StoreConfig::new(directory.path());
    config.min_free_space_bytes = 64 * 1024 * 1024;
    let store = UnleashStore::open(config).unwrap();
    let (admission, _) = admit_worker_fixture(&store);
    let (preparation, header, bootstrap) = prepare_frame(&store, admission).unwrap();
    let binding = header.binding;
    assert!(preparation.workflow_task().is_none());
    let (permit, expectation) =
        encode_worker_permit(&preparation, &binding, header.wire_version).unwrap();
    assert!(matches!(expectation, WorkerPermitExpectation::Legacy(None)));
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
    assert_worker_confirmation(&replies, expectation);
    store.shutdown().unwrap();
}

fn assert_worker_confirmation(replies: &[Value], expectation: WorkerPermitExpectation) {
    let ready: WorkerReply = serde_json::from_value(replies.first().unwrap().clone()).unwrap();
    let read_acknowledgement = || {
        serde_json::from_value::<WorkerActivationReply>(replies.get(1).unwrap().clone()).unwrap()
    };
    let confirmed = expectation.confirm(read_acknowledgement(), &ready).unwrap();
    assert_eq!(confirmed.binding, ready.binding);
    if let WorkerPermitExpectation::Legacy(Some(_)) = expectation {
        let other = Sha256Digest::from_bytes(b"some other workflow task");
        assert!(
            WorkerPermitExpectation::Legacy(Some(other))
                .confirm(read_acknowledgement(), &ready)
                .is_none()
        );
    }
}

fn assert_skill_confirmation(replies: &[Value], expectation: WorkerPermitExpectation) {
    assert!(matches!(expectation, WorkerPermitExpectation::Skill(_)));
    let ready: WorkerReply = serde_json::from_value(replies.first().unwrap().clone()).unwrap();
    let acknowledgement = replies.get(1).unwrap();
    let confirm = |message| {
        serde_json::from_value::<WorkerActivationReply>(message)
            .ok()
            .and_then(|reply| expectation.confirm(reply, &ready))
    };
    assert_eq!(
        confirm(acknowledgement.clone()),
        Some(WorkerReply {
            kind: WorkerReplyKind::Activated,
            ..ready.clone()
        })
    );

    let other_attempt = AttemptId::from_u128(0xf005_0102);
    assert_ne!(other_attempt, ready.binding.attempt_id);
    for (field, replacement) in [
        (
            "/entry_skill_pin_digest",
            json!(Sha256Digest::from_bytes(b"another pinned skill")),
        ),
        (
            "/workflow_task_digest",
            json!(Sha256Digest::from_bytes(b"another workflow task")),
        ),
        ("/pid", json!(ready.pid ^ 1)),
        ("/binding/attempt_id", json!(other_attempt)),
        ("/wire_version", json!(WorkerWireVersion::V2)),
    ] {
        let mut altered = acknowledgement.clone();
        *altered.pointer_mut(field).unwrap() = replacement;
        assert!(confirm(altered).is_none(), "different {field} was accepted");
    }
    let mut incomplete = acknowledgement.clone();
    let removed = incomplete
        .as_object_mut()
        .unwrap()
        .remove("entry_skill_pin_digest");
    assert!(removed.is_some());
    assert!(
        confirm(incomplete).is_none(),
        "missing pin digest was accepted"
    );
}

/// Permis V3 construit à la main : la tâche et sa compétence d'entrée épinglée.
fn task_permit(
    version: &str,
    binding: &WorkerBinding,
    work: &Value,
    entry_skill: &Value,
) -> Vec<u8> {
    encode_frame(&json!({
        "wire_version": version,
        "binding": binding,
        "workflow_task": work,
        "entry_skill": entry_skill,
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

fn read_worker_message(mut input: &[u8]) -> Value {
    let message = read_frame(&mut input).unwrap().unwrap();
    assert!(input.is_empty());
    serde_json::from_slice(&message).unwrap()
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

async fn blocking<T: Send + 'static>(task: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(task).await.unwrap()
}

fn build_test_runtime_state(
    store: Arc<UnleashStore>,
    daemon: &unleash_store::DaemonStateRow,
    rendezvous_dir: &Path,
    last_published: EventCursor,
) -> Arc<crate::ipc::DaemonRuntimeState> {
    use std::sync::{Mutex, RwLock};
    use tokio::sync::{Mutex as AsyncMutex, Semaphore, mpsc, watch};

    let config = crate::DaemonConfig::default();
    let (drain_started_tx, _) = watch::channel(false);
    let (stop_tx, _) = mpsc::channel(1);
    let subscriptions = crate::subscriptions::SubscriptionHub::new(64);
    let last_published_seq = Arc::new(AsyncMutex::new(Some((
        last_published.stream_id,
        last_published.sequence.as_u64(),
    ))));
    let state = Arc::new(crate::ipc::DaemonRuntimeState {
        rendezvous_dir: rendezvous_dir.to_path_buf(),
        terminal_children: Mutex::new(Vec::new()),
        terminal_host_launcher: config.terminal_host_launcher,
        broker_activity: crate::broker_activity::BrokerActivity::new(),
        invocation_workers: crate::managed_workers::ManagedWorkers::default(),
        provider_service_hosts:
            crate::provider_service_evaluation::ManagedProviderServiceHosts::new(
                rendezvous_dir.to_path_buf(),
            ),
        provider_transport:
            crate::provider_probe_generation_service::RemoteProbeEnvironment::default(),
        store,
        worktree_inventories: crate::worktree_inventory::RetainedWorktreeInventories::default(),
        authority_generation: daemon.authority_generation,
        daemon_epoch: daemon.daemon_epoch,
        daemon_instance_id: daemon.daemon_instance_id,
        stream_id: daemon.stream_id,
        mode: Arc::new(RwLock::new(daemon.mode)),
        browser_search_paths: unleash_browser::LocalInventorySearchPaths::default(),
        access: crate::ipc::SocketAccess::new(config.auth_verifier, 1),
        post_commit_hook: None,
        subscriptions: Arc::clone(&subscriptions),
        last_published_seq: Arc::clone(&last_published_seq),
        subscriber_write_timeout: config.subscriber_write_timeout,
        in_flight_mutations: Arc::new(Semaphore::new(1)),
        drain_started_tx,
        stop_tx,
        supported_execution_versions: crate::config::ExecutionVersionsAvailability::default(),
        restore_activation_supported: true,
    });
    let weak_state = Arc::downgrade(&state);
    state
        .invocation_workers
        .bind_event_sink(super::WorkerEventSink::new(
            subscriptions,
            last_published_seq,
            move || {
                if let Some(state) = weak_state.upgrade() {
                    state.wake_scheduler();
                }
            },
        ));
    state
}

fn start_second_waiting_run(
    fixture: &Fixture,
    caller: &CallerAuthority,
    project: ProjectId,
    actor: &ActorId,
) -> (unleash_domain::MissionId, RunId) {
    use unleash_domain::{CompletionPolicy, MissionId, MissionState};

    let mission_2 = MissionId::from_u128(0xe102);
    let run_2 = RunId::from_u128(0xe103);
    let mut create_mission = fixture.envelope(
        0xe110,
        mission_2.as_uuid(),
        Revision::INITIAL,
        "CreateMission",
    );
    create_mission.actor_ref = Some(actor.to_string());
    let outcome = fixture
        .store
        .commit_command(CommitCommandRequest {
            actor_id: actor.clone(),
            envelope: create_mission,
            target_aggregate: AggregateKind::Mission,
            operation_id: None,
            receipt_state: ReceiptState::Completed,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::CreateMission {
                mission_id: mission_2,
                goal_id: None,
                project_id: project,
                owner_principal_id: Some(actor.to_string()),
                owner_agent_id: None,
                completion_policy: CompletionPolicy::Mechanical,
                state: MissionState::Ready,
            },
            events: vec![],
            capacity_reservations: vec![],
            budget_reservations: vec![],
        })
        .unwrap();
    assert!(matches!(outcome, CommitOutcome::Committed(_)));

    let scope_document = json!({
        "schema_version": 1,
        "mission_id": mission_2,
        "mission_revision": 1,
        "scopes": {"implementation": {"scope_id": project, "scope_revision": 1}},
    });
    let scope_bytes = canonicalize_to_vec(&scope_document).unwrap();
    let scope_hash = Sha256Digest::from_bytes(&scope_bytes);
    fixture.retain_object(
        &scope_bytes,
        "mission",
        &mission_2.to_string(),
        "scope_manifest:1",
    );

    let mut create_run = fixture.envelope(0xe111, run_2.as_uuid(), Revision::INITIAL, "CreateRun");
    create_run.payload = serde_json::from_value(json!({
        "mission_id": mission_2,
        "mission_revision": 1,
        "workflow_version_id": workflow_run::PUBLISHED,
        "scope_manifest_hash": scope_hash,
        "predecessor_run_id": null,
        "selection_reason": "second queued run for E1 wakeup fixture",
    }))
    .unwrap();
    fixture
        .store
        .create_prepared_workflow_run(create_run, caller.clone())
        .unwrap();
    let _ = fixture
        .store
        .start_prepared_workflow_run_with_contract(
            fixture.envelope(0xe112, run_2.as_uuid(), Revision::new(1), "StartRun"),
            caller.clone(),
            evaluate_fixture_entry_contract,
        )
        .unwrap();
    (mission_2, run_2)
}

fn seed_waiting_task_on_single_seat_pool(fixture: &Fixture) -> InvocationId {
    use unleash_domain::TaskId;
    use unleash_store::CallerRole;

    let agent = Uuid::from_u128(0xe106);
    let manifest_id = Uuid::from_u128(0xe108);
    let actor = ActorId::new(SKILL_OPERATOR).unwrap();
    let caller = CallerAuthority {
        actor_id: actor.clone(),
        role: CallerRole::HumanOperator,
    };
    let project = fixture
        .envelope(0xe10f, Uuid::nil(), Revision::INITIAL, "CreateMission")
        .project_id
        .unwrap();
    let (mission_2, run_2) = start_second_waiting_run(fixture, &caller, project, &actor);

    let store = &fixture.store;
    let (task, step, scope, trigger): (String, String, String, String) = store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT t.task_id,t.step_id,t.scope_id,e.event_id
                   FROM tasks t JOIN events e ON e.aggregate_id=t.run_id
                    AND e.event_type='NodeActivated'
                    AND json_extract(e.payload_json,'$.task_id')=t.task_id
                  WHERE t.run_id=?1",
                [run_2.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )?)
        })
        .unwrap();
    let task_id: TaskId = task.parse().unwrap();
    let mut create_agent = fixture.envelope(0xe113, agent, Revision::INITIAL, "CreateAgent");
    create_agent.payload = serde_json::from_value(json!({
        "mission_id": mission_2,
        "mission_revision": 1,
        "task_id": task_id,
        "task_revision": 1,
    }))
    .unwrap();
    store
        .create_agent_from_task(create_agent, caller.clone())
        .unwrap();
    let (assignment, session): (String, String) = store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT a.assignment_id,s.session_id
                   FROM mission_assignments a JOIN sessions s ON s.agent_id=a.agent_id
                  WHERE a.mission_id=?1 AND a.agent_id=?2 AND a.role_version_id='role-v1'",
                rusqlite::params![mission_2.to_string(), agent.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .unwrap();

    assign_and_observe_waiting_task(
        fixture,
        &caller,
        project,
        (mission_2, run_2),
        (task_id, step, scope, trigger),
        (agent, assignment, session, manifest_id),
    )
}

fn assign_and_observe_waiting_task(
    fixture: &Fixture,
    caller: &CallerAuthority,
    project: ProjectId,
    (mission_2, run_2): (unleash_domain::MissionId, RunId),
    (task_id, step, scope, trigger): (unleash_domain::TaskId, String, String, String),
    (agent, assignment, session, manifest_id): (Uuid, String, String, Uuid),
) -> InvocationId {
    use unleash_store::ExecutionPoolParams;

    use crate::workflow_run::workflow_task::fixture_model_policy;

    let store = &fixture.store;
    let (profile, policy) = fixture_model_policy(store, project, Uuid::from_u128(0x5104));
    let (mut context_plan, context) = initial_context_fixture(store, &session, &[]);
    context_plan.manifest_id = manifest_id;
    store
        .publish_initial_context(context_plan, &context, vec![])
        .unwrap();
    let mut assign = fixture.envelope(0xe114, task_id.as_uuid(), Revision::new(1), "AssignTask");
    let bundle = json!({
        "schema_version": 1, "agent_id": agent, "session_id": session, "trigger_event_id": trigger,
        "mission_id": mission_2, "run_id": run_2, "step_id": step, "task_id": task_id,
        "role_version_id": "role-v1", "workflow_version_id": workflow_run::PUBLISHED,
        "contract_version_ids": ["contract-v1"],
        "requested_model_profile_version_id": profile.profile_version_ref,
        "requested_model_profile_digest": profile.configuration_digest,
        "allowed_model_policy_hash": canonical_sha256(&policy).unwrap(),
        "limits": policy.get("limits").unwrap(),
        "role_model_policy": policy.get("role_model_policy").unwrap(),
        "effective_model_policy": policy,
        "model_selection_binding": {
            "skill_ref": {"skill_id": "skill.fixture", "skill_version": 1,
                "skill_scope": {"kind": "project", "owner_id": project}}
        },
        "scope_id": scope, "scope_revision": 1, "initial_context_manifest_id": context_plan.manifest_id,
    });
    let preparation = PreparedTaskAssignment {
        daemon_epoch: context_plan.daemon_epoch,
        assignment_id: assignment.parse().unwrap(),
        assignment_epoch: 1,
        assignment_revision: Revision::new(1),
        trigger_event_id: trigger.parse().unwrap(),
        effective_bundle_hash: canonical_sha256(&bundle).unwrap(),
        invocation_id: InvocationId::from_u128(0xe101),
    };
    assign.payload.insert("agent_id".to_owned(), json!(agent));
    store
        .publish_effective_task_bundle(assign.clone(), caller.clone(), preparation, &bundle)
        .unwrap();
    let assigned = store.assign_published_task(assign, caller.clone()).unwrap();
    assert!(matches!(assigned, CommitOutcome::Committed(_)));
    let waiting_inv: InvocationId = assigned
        .receipt()
        .result_ref
        .as_deref()
        .and_then(|reference| reference.strip_prefix("invocation:"))
        .unwrap()
        .parse()
        .unwrap();

    store
        .configure_execution_pool(ExecutionPoolParams {
            pool_id: POOL,
            requested_limit: 1,
            ..ExecutionPoolParams::default()
        })
        .unwrap();
    let attested = store
        .observe_invocation_admission_eligibility(waiting_inv)
        .unwrap();
    assert!(
        attested.is_some(),
        "l'affectation en attente doit produire un inventaire d'effets attesté"
    );
    waiting_inv
}

async fn setup_single_seat_wakeup_runtime(
    store: &Arc<UnleashStore>,
    directory: &Path,
    admission: &AdmissionCommit,
    waiting_inv: InvocationId,
) -> (Arc<crate::ipc::DaemonRuntimeState>, u64) {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;
    use unleash_domain::DaemonMode;

    let script = directory.join("noop-worker.sh");
    std::fs::write(&script, b"#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();

    let daemon = blocking({
        let store = Arc::clone(store);
        move || store.daemon_state().unwrap()
    })
    .await;
    let state = build_test_runtime_state(
        Arc::clone(store),
        &daemon,
        directory,
        admission.event_cursor,
    );
    state
        .invocation_workers
        .wakeup()
        .select_packaged_worker(script);
    state.set_mode(DaemonMode::Ready);
    // Absorber le réveil initial de passage en `ready` (pool encore plein 1/1 -> attente).
    let (sent_initial, mut done_rx) = state.scheduler_progress();
    tokio::time::timeout(
        Duration::from_secs(5),
        done_rx.wait_for(|done| *done >= sent_initial),
    )
    .await
    .unwrap()
    .unwrap();
    let waiting_before: String = blocking({
        let store = Arc::clone(store);
        move || {
            store
                .read_snapshot(|conn, _| {
                    conn.query_row(
                        "SELECT state FROM invocations WHERE invocation_id = ?1",
                        [waiting_inv.to_string()],
                        |row| row.get(0),
                    )
                    .map_err(Into::into)
                })
                .unwrap()
        }
    })
    .await;
    assert_eq!(waiting_before, "queued");
    (state, sent_initial)
}

async fn assert_wakeup_events_and_settled_state(
    sub: &mut crate::subscriptions::InternalEventSubscription,
    state: &crate::ipc::DaemonRuntimeState,
    store: &Arc<UnleashStore>,
    waiting_inv: InvocationId,
    sent_after_verdict: u64,
) {
    use std::time::Duration;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut published = Vec::new();
    let mut saw_waiting_admitted = false;
    while !saw_waiting_admitted {
        let batch = tokio::time::timeout_at(deadline, sub.next_events())
            .await
            .unwrap()
            .unwrap();
        saw_waiting_admitted = batch.iter().any(|ev| {
            ev.event_type == "InvocationAdmitted" && ev.aggregate_id == waiting_inv.as_uuid()
        });
        published.extend(batch);
    }

    let event_types: Vec<_> = published.iter().map(|ev| ev.event_type.as_str()).collect();
    for expected in [
        "InvocationStarted",
        "TaskStarted",
        "ContractEvaluated",
        "InvocationCompleted",
        "TaskCompleted",
        "RunTerminated",
        "InvocationAdmitted",
    ] {
        assert!(
            event_types.contains(&expected),
            "événement attendu absent de SubscriptionHub : {expected} dans {event_types:?}"
        );
    }

    let (sent_final, mut done_final) = state.scheduler_progress();
    assert!(
        sent_final > sent_after_verdict,
        "finish_native_sequence doit réveiller l'ordonnanceur"
    );
    tokio::time::timeout(
        Duration::from_secs(5),
        done_final.wait_for(|done| *done >= sent_final),
    )
    .await
    .unwrap()
    .unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;
    let (sent_quiescent, done_quiescent) = state.scheduler_progress();
    assert_eq!(sent_quiescent, sent_final);
    assert_eq!(*done_quiescent.borrow(), sent_final);

    let (occupation, waiting_after) = blocking({
        let store = Arc::clone(store);
        move || {
            let occupation = store.execution_pool_state(POOL).unwrap().current_occupation;
            let waiting_after: String = store
                .read_snapshot(|conn, _| {
                    conn.query_row(
                        "SELECT state FROM invocations WHERE invocation_id = ?1",
                        [waiting_inv.to_string()],
                        |row| row.get(0),
                    )
                    .map_err(Into::into)
                })
                .unwrap();
            (occupation, waiting_after)
        }
    })
    .await;
    assert_eq!(occupation, 1);
    assert_eq!(waiting_after, "admitted");
}

async fn drain_and_shutdown_runtime(
    state: Arc<crate::ipc::DaemonRuntimeState>,
    store: Arc<UnleashStore>,
) {
    use std::time::Duration;

    state.mark_draining();
    assert!(state.invocation_workers.close_and_wait().await);
    for _ in 0..100 {
        if Arc::strong_count(&state) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // Zéro cycle `Arc<DaemonRuntimeState>` : `try_unwrap` libère l'état et le Store.
    let owned_state = Arc::try_unwrap(state)
        .unwrap_or_else(|_| panic!("aucun cycle Arc<DaemonRuntimeState> ne doit subsister"));
    drop(owned_state);
    for _ in 0..100 {
        if Arc::strong_count(&store) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    blocking(move || {
        Arc::try_unwrap(store).ok().unwrap().shutdown().unwrap();
    })
    .await;
}

#[tokio::test]
async fn t_e1_native_sequence_completion_publishes_events_and_wakes_waiting_queue() {
    use std::collections::BTreeSet;

    let directory = local_test_dir("e1-native-sequence-wakeup").unwrap();
    let path = directory.path().to_path_buf();
    let (store, admission, waiting_inv, prep_frame, header_frame) = blocking(move || {
        let (fixture, admission) = prepare_native_sequence_admission(&path);
        let waiting_inv = seed_waiting_task_on_single_seat_pool(&fixture);
        let store = Arc::new(fixture.store);
        assert_eq!(
            store.execution_pool_state(POOL).unwrap().current_occupation,
            1
        );
        assert_eq!(
            store.queued_task_assignments().unwrap(),
            BTreeSet::from([waiting_inv])
        );
        let (prep_frame, header_frame, _) = prepare_frame(&store, admission.clone()).unwrap();
        (store, admission, waiting_inv, prep_frame, header_frame)
    })
    .await;

    let pending = super::spawn_paused_shell_pending_worker(prep_frame, header_frame).unwrap();
    let preparation = pending.preparation().clone();
    let wire_version = pending.ready().wire_version;
    let observation = pending.process_observation();
    let start_cursor = blocking({
        let store = Arc::clone(&store);
        let preparation = preparation.clone();
        let observation = observation.clone();
        move || {
            store
                .commit_invocation_worker_running(preparation, observation)
                .unwrap()
        }
    })
    .await;

    let (state, sent_initial) =
        setup_single_seat_wakeup_runtime(&store, directory.path(), &admission, waiting_inv).await;
    let mut sub = state.subscriptions.observe_internal();
    let sink = super::WorkerEventSink::new(
        Arc::clone(&state.subscriptions),
        Arc::clone(&state.last_published_seq),
        {
            let weak_state = Arc::downgrade(&state);
            move || {
                if let Some(state) = weak_state.upgrade() {
                    state.wake_scheduler();
                }
            }
        },
    );
    sink.publish_admitted_step(&store, admission.event_cursor, Ok(start_cursor))
        .await;

    let expected_sha = canonical_sha256(preparation.workflow_task().unwrap().inputs()).unwrap();
    let output_json = json!({ "sha256": expected_sha }).to_string();
    let digest = blocking({
        let store = Arc::clone(&store);
        let preparation = preparation.clone();
        let observation = observation.clone();
        move || {
            store
                .record_invocation_output_candidate(
                    preparation,
                    start_cursor,
                    observation,
                    output_json.as_bytes(),
                )
                .unwrap()
        }
    })
    .await;
    let completion = super::record_output_contract_verdict(
        &store,
        &preparation,
        (start_cursor, observation),
        wire_version,
        digest,
        Some(&sink),
    )
    .await
    .unwrap()
    .unwrap();
    let (sent_after_verdict, _) = state.scheduler_progress();
    assert_eq!(
        sent_after_verdict, sent_initial,
        "le verdict de sortie seul ne réveille pas l'ordonnanceur"
    );

    let worker = super::running_worker_from_pending(pending, start_cursor, &store, Some(sink));
    worker
        .close_with_completion(Some(completion))
        .await
        .unwrap();

    assert_wakeup_events_and_settled_state(
        &mut sub,
        &state,
        &store,
        waiting_inv,
        sent_after_verdict,
    )
    .await;
    drop(sub);
    drain_and_shutdown_runtime(state, store).await;
}

#[tokio::test]
async fn t_e1_channel_closed_publishes_reconciling_without_waking_scheduler() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::sync::Mutex as AsyncMutex;

    let directory = local_test_dir("e1-channel-closed-publish").unwrap();
    let path = directory.path().to_path_buf();
    let (store, admission, prep_frame, header_frame) = blocking(move || {
        let (fixture, admission) = prepare_native_sequence_admission(&path);
        let store = Arc::new(fixture.store);
        let (prep_frame, header_frame, _) = prepare_frame(&store, admission.clone()).unwrap();
        (store, admission, prep_frame, header_frame)
    })
    .await;
    let pending = super::spawn_paused_shell_pending_worker(prep_frame, header_frame).unwrap();
    let preparation = pending.preparation().clone();
    let observation = pending.process_observation();
    let start_cursor = blocking({
        let store = Arc::clone(&store);
        move || {
            store
                .commit_invocation_worker_running(preparation, observation)
                .unwrap()
        }
    })
    .await;

    let subscriptions = crate::subscriptions::SubscriptionHub::new(32);
    let mut sub = subscriptions.observe_internal();
    let last_published_seq = Arc::new(AsyncMutex::new(Some((
        start_cursor.stream_id,
        start_cursor.sequence.as_u64().saturating_sub(1),
    ))));
    let wake_count = Arc::new(AtomicUsize::new(0));
    let sink = super::WorkerEventSink::new(
        Arc::clone(&subscriptions),
        Arc::clone(&last_published_seq),
        {
            let wake_count = Arc::clone(&wake_count);
            move || {
                wake_count.fetch_add(1, Ordering::SeqCst);
            }
        },
    );
    sink.publish_admitted_step(&store, admission.event_cursor, Ok(start_cursor))
        .await;
    let start_batch = tokio::time::timeout(Duration::from_secs(5), sub.next_events())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        start_batch
            .iter()
            .map(|ev| ev.event_type.as_str())
            .collect::<Vec<_>>(),
        ["InvocationStarted", "TaskStarted"]
    );

    let worker = super::running_worker_from_pending(pending, start_cursor, &store, Some(sink));
    worker.close_with_completion(None).await.unwrap();

    let batch = tokio::time::timeout(Duration::from_secs(5), sub.next_events())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(batch.len(), 1);
    assert_eq!(
        batch.first().map(|ev| ev.event_type.as_str()),
        Some("InvocationReconciling")
    );
    assert_eq!(
        batch.first().map(|ev| ev.aggregate_id),
        Some(admission.unit.id())
    );
    assert_eq!(
        *last_published_seq.lock().await,
        batch.first().map(|ev| (ev.stream_id, ev.sequence.as_u64()))
    );
    assert_eq!(wake_count.load(Ordering::SeqCst), 0);
    let occupation = blocking({
        let store = Arc::clone(&store);
        move || store.execution_pool_state(POOL).unwrap().current_occupation
    })
    .await;
    assert_eq!(occupation, 1);

    drop(sub);
    blocking(move || {
        Arc::try_unwrap(store).ok().unwrap().shutdown().unwrap();
    })
    .await;
}

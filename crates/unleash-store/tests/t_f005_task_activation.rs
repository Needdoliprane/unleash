// SPDX-License-Identifier: Apache-2.0
//! Sous-cas T-F005-001/009 : matérialisation locale d'une activation publiée.
#![expect(
    clippy::unwrap_used,
    reason = "Scénario de persistance dans un Store jetable"
)]

use std::collections::BTreeMap;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[expect(
    dead_code,
    reason = "This suite uses the shared run fixture with custom entry documents"
)]
#[path = "support/workflow_run.rs"]
mod workflow_run;

use serde_json::{Value, json};
use unleash_domain::{
    ActorId, AgentLevel, AttemptId, InvocationId, ProjectId, RequestId, Revision, Sha256Digest,
    StepId, TaskId, TimestampMs,
};
use unleash_protocol::{MAX_FRAME_BYTES, ReceiptState, canonical_sha256, canonicalize_to_vec};
use unleash_store::{
    AdmissionCommit, AdmissionDecision, AdmissionEligibilityObservation, AdmissionUnit,
    AdmissionUrgency, AggregateKind, CallerAuthority, CommandMutation, CommitCommandRequest,
    CommitOutcome, ConfiguredProviderProfile, CutpointObserver, ExecutionAdmissionSnapshot,
    ExecutionPoolParams, InitialContextPlan, PreparedAgentCreation, PreparedTaskAssignment,
    ProviderProfileConfiguration, ProviderProfilePreparation, StoreConfig, StoreCutpoint,
    StoreError, UnleashStore, WorkflowValidationRegistryScope, WriteCriticality,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;
use workflow_run::workflow_task::{Fixture, VERSION, initial_context_fixture, zero_call_limits};

#[derive(Default)]
struct ActivationCommitCutpoint(AtomicBool);

impl CutpointObserver for ActivationCommitCutpoint {
    fn hit(&self, point: StoreCutpoint) -> Result<(), StoreError> {
        if point == StoreCutpoint::C1BeforeCommandCommit && self.0.swap(false, Ordering::SeqCst) {
            return Err(StoreError::CutpointInjected {
                cutpoint: "C1".to_owned(),
                message: "activation fixture before commit".to_owned(),
            });
        }
        Ok(())
    }
}

impl Fixture {
    fn new(retain_definition: bool) -> (impl Drop, Self, Arc<ActivationCommitCutpoint>) {
        let directory = local_test_dir("f005-task-activation").unwrap();
        let cutpoint = Arc::new(ActivationCommitCutpoint::default());
        let mut config = StoreConfig::new(directory.path());
        config.cutpoints = cutpoint.clone();
        let store = UnleashStore::open(config).unwrap();
        let actor = ActorId::new("user:fixture-owner").unwrap();
        (
            directory,
            Self::on_store(store, "fixture-owner", actor, retain_definition),
            cutpoint,
        )
    }

    fn bundle_document(&self, hash: Sha256Digest) -> Value {
        serde_json::from_slice(&self.store.read_verified_object_bytes(hash).unwrap()).unwrap()
    }

    fn assert_assignment_pending(&self) {
        self.store.read_snapshot(|conn, _| {
            let revisions: (i64, i64) = conn.query_row(
                "SELECT t.revision,s.revision FROM tasks t JOIN step_instances s ON s.step_id=t.step_id
                 WHERE t.task_id=?1 AND t.state='ready' AND s.state='ready'",
                [self.plan.task_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            assert_eq!(revisions, (1, 1));
            let effects: (i64, i64, i64, i64) = conn.query_row(
                "SELECT (SELECT COUNT(*) FROM invocations),
                        (SELECT COUNT(*) FROM events WHERE event_type IN ('TaskAssigned','InvocationQueued')),
                        (SELECT COUNT(*) FROM object_references WHERE owner_kind='invocation'),
                        (SELECT COUNT(*) FROM command_receipts WHERE command_type='AssignTask')",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )?;
            assert_eq!(effects, (0, 0, 0, 0));
            Ok(())
        }).unwrap();
    }

    fn assert_unmaterialized(&self) {
        self.store.read_snapshot(|conn, _| {
            let state: (i64, i64, i64, i64, i64) = conn.query_row(
                "SELECT
                    (SELECT revision FROM workflow_runs WHERE run_id=?1),
                    (SELECT COUNT(*) FROM step_instances),
                    (SELECT COUNT(*) FROM tasks),
                    (SELECT COUNT(*) FROM events WHERE event_type='NodeActivated'),
                    (SELECT COUNT(*) FROM command_receipts WHERE command_type='ActivateWorkflowTask')",
                [self.run.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            )?;
            assert_eq!(state, (2, 0, 0, 0, 0));
            Ok(())
        }).unwrap();
    }
}

#[test]
fn t_f005_004_starts_with_the_pinned_canonical_entry_contract() {
    let directory = local_test_dir("f005-store-canonical-skill").unwrap();
    let mut skill: Value = serde_json::from_str(include_str!(
        "../../../.claude/examples/integration-skill.json"
    ))
    .unwrap();
    let mut profile: Value = serde_json::from_str(include_str!(
        "../../../.claude/examples/contract-profile.json"
    ))
    .unwrap();
    *skill.get_mut("skill_id").unwrap() = json!("skill.fixture");
    *skill.pointer_mut("/contract/contract_id").unwrap() = json!("contract.fixture");
    *skill.pointer_mut("/acl/read_scopes").unwrap() = json!(["project"]);
    *profile.get_mut("profile_id").unwrap() = json!("contract.fixture");
    let profile_hash = canonical_sha256(&profile).unwrap();

    let (fixture, create, caller) = workflow_run::prepare_with_entry_documents(
        StoreConfig::new(directory.path()),
        ActorId::new("user:fixture-owner").unwrap(),
        AgentLevel::N,
        |workflow, scope, project| {
            let mut task = workflow.get_mut("body").unwrap().take();
            *task.get_mut("max_attempts").unwrap() = json!(1);
            *task.get_mut("inputs").unwrap() = json!({
                "source_missions": ["fixture-source"],
                "target_ref": "refs/heads/fixture",
            });
            *workflow.get_mut("body").unwrap() =
                json!({"id": "delivery", "kind": "sequence", "steps": [task]});
            *workflow
                .pointer_mut("/budget/max_step_activations")
                .unwrap() = json!(2);
            *scope.pointer_mut("/scopes/implementation").unwrap() =
                json!({"scope_id": project, "scope_revision": 1});
        },
        |legacy_skill, legacy_profile| {
            skill
                .get_mut("scope")
                .unwrap()
                .clone_from(legacy_skill.get("scope").unwrap());
            *legacy_skill = skill;
            *legacy_profile = profile;
        },
    );
    let run = workflow_run::RUN;
    let project = create.project_id.unwrap();
    fixture
        .store
        .create_prepared_workflow_run(create, caller.clone())
        .unwrap();
    let plan = fixture
        .store
        .get_run_snapshot(run, project, None)
        .unwrap()
        .value
        .plan
        .unwrap();
    assert_eq!(
        plan.pointer("/bindings/developer/contracts"),
        Some(&json!([{
            "registry_version_id": "contract-v1",
            "content_hash": profile_hash,
            "scope": {"kind": "project", "owner_id": project}
        }]))
    );
    let started = fixture
        .store
        .start_prepared_workflow_run(
            fixture.envelope(23, run.as_uuid(), Revision::new(1), "StartRun"),
            caller,
        )
        .unwrap();
    assert!(matches!(started, CommitOutcome::Committed(_)));
    assert_eq!(started.receipt().state, ReceiptState::Completed);
    assert_eq!(started.receipt().new_revision, Revision::new(2));
    let ready = fixture
        .store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT COUNT(*) FROM tasks t
                  JOIN step_instances s ON s.step_id=t.step_id AND s.run_id=t.run_id
                 WHERE t.run_id=?1 AND t.contract_version_id='contract-v1'
                   AND t.state='ready' AND s.state='ready'
                   AND s.definition_node_id='develop' AND s.step_attempt=1",
                [run.to_string()],
                |row| row.get::<_, i64>(0),
            )?)
        })
        .unwrap();
    assert_eq!(ready, 1);
    fixture.store.shutdown().unwrap();
}

#[test]
fn commits_ready_task_and_reuses_receipt_on_replay() {
    let (_directory, fixture, _cutpoint) = Fixture::new(true);
    let mut request = fixture.activation(5, 2, &fixture.plan);
    let committed = fixture
        .store
        .activate_workflow_task(request.clone())
        .unwrap();
    assert!(matches!(committed, CommitOutcome::Committed(_)));
    let receipt = committed.receipt();
    assert_eq!(receipt.new_revision, Revision::new(3));
    assert_eq!(
        receipt.result_ref.as_deref(),
        Some(format!("task:{}", fixture.plan.task_id).as_str()),
    );
    request.request_id = RequestId::from_u128(0xABC);
    let replay = fixture.store.activate_workflow_task(request).unwrap();
    assert!(matches!(replay, CommitOutcome::IdempotentReplay(_)));
    assert_eq!(receipt, replay.receipt());

    let mut duplicate = fixture.plan.clone();
    duplicate.step_id = StepId::from_u128(0x5006);
    duplicate.task_id = TaskId::from_u128(0x5007);
    assert!(matches!(
        fixture
            .store
            .activate_workflow_task(fixture.activation(6, 3, &duplicate)),
        Err(StoreError::InvalidArgument { .. })
    ));

    fixture.store.read_snapshot(|conn, _| {
        let task: (String, String, String, String, i64) = conn.query_row(
            "SELECT t.mission_id, s.definition_node_id, s.state, t.state, t.revision
               FROM tasks t JOIN step_instances s ON s.step_id=t.step_id
              WHERE t.task_id=?1 AND t.run_id=?2 AND s.run_id=t.run_id AND s.step_id=?3",
            [
                fixture.plan.task_id.to_string(),
                fixture.run.to_string(),
                fixture.plan.step_id.to_string(),
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?;
        assert_eq!(task, (fixture.mission.to_string(), "develop".to_owned(), "ready".to_owned(), "ready".to_owned(), 1));
        let effects: (i64, i64, i64, i64, i64) = conn.query_row(
            "SELECT
                (SELECT COUNT(*) FROM tasks),
                (SELECT COUNT(*) FROM events WHERE event_type='NodeActivated' AND causation_receipt_id=?1),
                (SELECT COUNT(*) FROM outbox WHERE event_id IN (SELECT event_id FROM events
                   WHERE event_type='NodeActivated' AND causation_receipt_id=?1)),
                (SELECT COUNT(*) FROM invocations),
                (SELECT COUNT(*) FROM capacity_reservations)",
            [receipt.receipt_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?;
        assert_eq!(effects, (1, 1, 2, 0, 0));
        let payload: String = conn.query_row(
            "SELECT payload_json FROM events
              WHERE event_type='NodeActivated' AND causation_receipt_id=?1",
            [receipt.receipt_id.to_string()],
            |row| row.get(0),
        )?;
        assert_eq!(
            serde_json::from_str::<Value>(&payload)?,
            serde_json::json!({
                "run_id": fixture.run,
                "workflow_version_id": VERSION,
                "definition_hash": fixture.plan.definition_hash,
                "definition_node_id": "develop",
                "step_id": fixture.plan.step_id,
                "task_id": fixture.plan.task_id,
                "iteration_vector": [],
                "step_attempt": 1,
                "state": "ready"
            }),
        );

        Ok(())
    }).unwrap();
}

#[test]
fn refuses_a_definition_retained_by_another_version() {
    let (_directory, fixture, _cutpoint) = Fixture::new(false);
    assert!(
        fixture
            .store
            .read_verified_object_bytes(fixture.plan.definition_hash)
            .is_ok()
    );
    assert!(matches!(
        fixture
            .store
            .activate_workflow_task(fixture.activation(5, 2, &fixture.plan)),
        Err(StoreError::EvidenceUnavailable(_))
    ));
    fixture.assert_unmaterialized();
}

#[test]
fn requires_an_exact_task_node_and_bounded_attempt() {
    let (_directory, fixture, _cutpoint) = Fixture::new(true);
    for (node, attempt) in [("delivery", 1), ("not-in-definition", 1), ("develop", 3)] {
        let mut plan = fixture.plan.clone();
        plan.definition_node_id = node.to_owned();
        plan.step_attempt = attempt;
        assert!(matches!(
            fixture
                .store
                .activate_workflow_task(fixture.activation(5, 2, &plan)),
            Err(StoreError::InvalidArgument { .. })
        ));
        fixture.assert_unmaterialized();
    }
    let mut plan = fixture.plan.clone();
    plan.effective_bundle_hash = Sha256Digest::from_bytes(b"different run plan");
    assert!(matches!(
        fixture
            .store
            .activate_workflow_task(fixture.activation(5, 2, &plan)),
        Err(StoreError::EvidenceUnavailable(_))
    ));
    fixture.assert_unmaterialized();
}

#[test]
fn rolls_back_activation_and_retries_the_same_command() {
    let (_directory, fixture, cutpoint) = Fixture::new(true);
    let request = fixture.activation(5, 2, &fixture.plan);
    cutpoint.0.store(true, Ordering::SeqCst);
    assert!(matches!(
        fixture.store.activate_workflow_task(request.clone()),
        Err(StoreError::CutpointInjected { .. })
    ));
    fixture.assert_unmaterialized();
    assert!(matches!(
        fixture.store.activate_workflow_task(request).unwrap(),
        CommitOutcome::Committed(_)
    ));
}

#[test]
fn publishes_initial_context_once_with_its_ordered_input() {
    let (_directory, fixture, _cutpoint) = Fixture::new(true);
    let (_, session, _) = fixture.activate_with_assignee();
    let data = b"operator input retained in the session fixture";
    let input = fixture.retain_object(data, "session", &session, "fixture_input");
    let (plan, document) =
        initial_context_fixture(&fixture.store, &session, &[Sha256Digest::from_bytes(data)]);
    let bytes = canonicalize_to_vec(&document).unwrap();
    let digest = fixture
        .store
        .publish_initial_context(plan, &document, vec![input.clone()])
        .unwrap();
    assert_eq!(digest, Sha256Digest::from_bytes(&bytes));
    assert_eq!(
        fixture
            .store
            .publish_initial_context(plan, &document, vec![input])
            .unwrap(),
        digest
    );
    assert_eq!(
        fixture.store.read_verified_object_bytes(digest).unwrap(),
        bytes
    );
    fixture
        .store
        .read_snapshot(|conn, _| {
            let state: (i64, i64, i64, Option<String>, i64) = conn.query_row(
                "SELECT
                (SELECT COUNT(*) FROM context_manifests WHERE manifest_id=?1 AND content_hash=?2
                    AND session_id=?3 AND base_session_revision=0 AND parent_manifest_id IS NULL),
                (SELECT COUNT(*) FROM object_references WHERE owner_kind='context_manifest'
                    AND owner_id=?1 AND state='live'),
                revision,head_manifest_id,
                (SELECT COUNT(*) FROM object_pins WHERE owner_kind='context_manifest'
                    AND owner_id=?1 AND state='held')
             FROM sessions WHERE session_id=?3",
                [plan.manifest_id.to_string(), digest.to_string(), session],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )?;
            assert_eq!(state, (1, 2, 0, None, 0));
            Ok(())
        })
        .unwrap();
}

#[test]
fn preserves_the_published_context_when_the_session_moves() {
    let (_directory, fixture, _cutpoint) = Fixture::new(true);
    let (_, session, _) = fixture.activate_with_assignee();
    let (plan, document) = initial_context_fixture(&fixture.store, &session, &[]);
    let digest = fixture
        .store
        .publish_initial_context(plan, &document, vec![])
        .unwrap();

    let mut changed = document.clone();
    changed.as_object_mut().unwrap().insert(
        "selection_reason".to_owned(),
        serde_json::json!("another legitimate selection"),
    );
    assert!(matches!(
        fixture
            .store
            .publish_initial_context(plan, &changed, vec![]),
        Err(StoreError::InvalidArgument { .. })
    ));
    let original_session = session.clone();
    fixture
        .store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            tx.execute(
                "UPDATE sessions SET revision=1 WHERE session_id=?1",
                [original_session],
            )?;
            Ok(())
        })
        .unwrap();
    let pending = InitialContextPlan {
        manifest_id: Uuid::from_u128(0x5011),
        ..plan
    };
    assert!(matches!(
        fixture
            .store
            .publish_initial_context(pending, &document, vec![]),
        Err(StoreError::RevisionConflict { .. })
    ));
    assert_eq!(
        fixture
            .store
            .publish_initial_context(plan, &document, vec![])
            .unwrap(),
        digest
    );
    assert_unpublished_context(&fixture.store, pending.manifest_id);
}

#[test]
fn releases_the_context_pin_if_an_input_is_retired() {
    let (_directory, fixture, _cutpoint) = Fixture::new(true);
    let (_, session, _) = fixture.activate_with_assignee();
    let first = b"first authorized fixture entry";
    let last = b"last authorized fixture entry";
    let first_ref = fixture.retain_object(first, "session", &session, "first_entry");
    let last_ref = fixture.retain_object(last, "session", &session, "last_entry");
    let (plan, document) = initial_context_fixture(
        &fixture.store,
        &session,
        &[
            Sha256Digest::from_bytes(first),
            Sha256Digest::from_bytes(last),
        ],
    );
    fixture
        .store
        .retire_owned_object_reference(last_ref.clone(), "fixture_input_retired")
        .unwrap();

    assert!(matches!(
        fixture
            .store
            .publish_initial_context(plan, &document, vec![first_ref, last_ref]),
        Err(StoreError::EvidenceUnavailable(_))
    ));
    assert_unpublished_context(&fixture.store, plan.manifest_id);
}

fn assert_unpublished_context(store: &UnleashStore, manifest: Uuid) {
    store.read_snapshot(|conn, _| {
        let retained: (i64, i64, i64) = conn.query_row(
            "SELECT
                (SELECT COUNT(*) FROM context_manifests WHERE manifest_id=?1),
                (SELECT COUNT(*) FROM object_references WHERE owner_kind='context_manifest' AND owner_id=?1),
                (SELECT COUNT(*) FROM object_pins WHERE owner_kind='context_manifest' AND owner_id=?1 AND state='held')",
            [manifest.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        assert_eq!(retained, (0, 0, 0));
        Ok(())
    }).unwrap();
}

#[test]
fn refuses_a_stale_assignment_revision_before_queueing() {
    let (_directory, fixture, _cutpoint) = Fixture::new(true);
    let (envelope, caller, preparation) = fixture.prepared_assignment();
    let mut stale = preparation.clone();
    stale.assignment_revision = Revision::new(2);
    assert!(matches!(
        fixture
            .store
            .assign_task(envelope.clone(), caller.clone(), stale),
        Err(StoreError::StaleFence { .. })
    ));
    fixture.assert_assignment_pending();
    fixture
        .store
        .assign_task(envelope, caller, preparation)
        .unwrap();
}

#[test]
fn rolls_back_assignment_and_retries_the_same_command() {
    let (_directory, fixture, cutpoint) = Fixture::new(true);
    let (envelope, caller, preparation) = fixture.prepared_assignment();
    cutpoint.0.store(true, Ordering::SeqCst);
    assert!(matches!(
        fixture
            .store
            .assign_task(envelope.clone(), caller.clone(), preparation.clone()),
        Err(StoreError::CutpointInjected { .. })
    ));
    fixture.assert_assignment_pending();
    assert!(matches!(
        fixture
            .store
            .assign_task(envelope, caller, preparation)
            .unwrap(),
        CommitOutcome::Committed(_)
    ));
}

#[test]
fn commits_assignment_and_queues_the_exact_invocation() {
    let (_directory, fixture, _cutpoint) = Fixture::new(true);
    let (mut envelope, caller, preparation) = fixture.prepared_assignment();
    let outcome = fixture
        .store
        .assign_task(envelope.clone(), caller.clone(), preparation.clone())
        .unwrap();
    assert!(matches!(outcome, CommitOutcome::Committed(_)));
    assert_eq!(outcome.receipt().new_revision, Revision::new(2));
    assert_eq!(
        outcome.receipt().result_ref.as_deref(),
        Some(format!("invocation:{}", preparation.invocation_id).as_str())
    );
    envelope.request_id = RequestId::from_u128(0xDEF);
    let replay = fixture
        .store
        .assign_task(envelope, caller, preparation.clone())
        .unwrap();
    assert!(matches!(replay, CommitOutcome::IdempotentReplay(_)));
    assert_eq!(outcome.receipt(), replay.receipt());

    fixture
        .store
        .configure_execution_pool(ExecutionPoolParams::default())
        .unwrap();
    let pool_id = fixture.store.global_execution_pool_id().unwrap();
    let snapshot = fixture.store.execution_admission_snapshot(pool_id).unwrap();
    assert_eq!(snapshot.queued.len(), 1);
    assert_eq!(
        snapshot.queued.first().unwrap().unit,
        AdmissionUnit::Invocation(preparation.invocation_id)
    );
    assert!(snapshot.active.is_empty());
    fixture.store.read_snapshot(|conn, _| {
        let lineage: (String, String, String, String, String, String) = conn.query_row(
            "SELECT i.task_id, i.run_id, i.step_id, i.effective_bundle_hash, t.state, s.state
             FROM invocations i JOIN tasks t ON t.task_id=i.task_id
             JOIN step_instances s ON s.step_id=i.step_id
             WHERE i.invocation_id=?1 AND i.state='queued'",
            [preparation.invocation_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
        )?;
        assert_eq!(lineage, (
            fixture.plan.task_id.to_string(), fixture.run.to_string(), fixture.plan.step_id.to_string(),
            preparation.effective_bundle_hash.to_string(), "queued".to_owned(), "queued".to_owned(),
        ));
        let committed: (i64, i64, i64) = conn.query_row(
            "SELECT
                (SELECT COUNT(*) FROM invocations WHERE task_id=?1),
                (SELECT COUNT(*) FROM events WHERE causation_receipt_id=?2
                    AND event_type IN ('TaskAssigned', 'InvocationQueued')),
                (SELECT COUNT(*) FROM object_references WHERE owner_kind='invocation' AND owner_id=?3 AND state='live')",
            [fixture.plan.task_id.to_string(), outcome.receipt().receipt_id.to_string(), preparation.invocation_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        assert_eq!(committed, (1, 2, 3));
        Ok(())
    }).unwrap();
}

/// Admet l'affectation d'une tâche sur l'inventaire attesté de ses effets. REQ-AGENT-005 : une
/// observation d'éligibilité synthétique ne suffit plus depuis la réconciliation du 29 novembre.
fn admit_workflow_invocation(fixture: &Fixture, invocation: InvocationId) -> AdmissionCommit {
    fixture.admit_attested_task(invocation)
}

/// Enregistre une observation d'éligibilité synthétique, sans inventaire d'effets attesté.
fn record_synthetic_observation(fixture: &Fixture, invocation: InvocationId) -> Uuid {
    let store = &fixture.store;
    store
        .configure_execution_pool(ExecutionPoolParams::default())
        .unwrap();
    let pool = store.global_execution_pool_id().unwrap();
    let observer = "fixture-task-admission";
    store
        .register_principal(observer, "system", "system:fixture-task-admission")
        .unwrap();
    let evidence_id = Uuid::from_u128(0x5100);
    let evidence = br#"{"source":"test fixture","eligible":true}"#;
    fixture.retain_object(
        evidence,
        "admission_eligibility",
        &evidence_id.to_string(),
        "evidence_hash",
    );
    let unit = AdmissionUnit::Invocation(invocation);
    let snapshot = store.execution_admission_snapshot(pool).unwrap();
    let candidate = snapshot
        .queued
        .iter()
        .find(|candidate| candidate.unit == unit)
        .unwrap();
    store
        .record_admission_eligibility(AdmissionEligibilityObservation {
            evidence_id,
            observer_principal_id: observer.to_owned(),
            object_hash: Sha256Digest::from_bytes(evidence),
            unit,
            unit_revision: candidate.revision,
            source_revision: snapshot.source_revision,
            authority_generation: snapshot.authority_generation,
            daemon_epoch: snapshot.daemon_epoch,
            valid_until: TimestampMs::new(i64::MAX),
            urgency: AdmissionUrgency::Ordinary,
        })
        .unwrap();
    evidence_id
}

/// Relit le document CAS d'une observation d'éligibilité publiée.
fn read_observation_document(store: &UnleashStore, evidence: Uuid) -> Value {
    let hash: Sha256Digest = store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT object_hash FROM evidence WHERE evidence_id=?1",
                [evidence.to_string()],
                |row| row.get::<_, String>(0),
            )?)
        })
        .unwrap()
        .parse()
        .unwrap();
    let bytes = store.read_verified_object_bytes(hash).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

/// Une observation d'éligibilité sans inventaire d'effets attesté ne permet jamais l'admission :
/// ni une décision directe ni un tour filtré ne modifient le pool ou le jeton.
fn assert_unattested_observation_never_admits(store: &UnleashStore, unit: AdmissionUnit) {
    let pool = store.global_execution_pool_id().unwrap();
    let observed = store.execution_admission_snapshot(pool).unwrap();
    let project = observed
        .queued
        .iter()
        .find(|candidate| candidate.unit == unit)
        .unwrap()
        .project_id;
    assert!(matches!(
        store.commit_execution_admission(pool, observed.token, move |_| {
            Ok(AdmissionDecision::Admit {
                unit,
                deficit_deltas: BTreeMap::from([(project, 0)]),
                consecutive_controls: 0,
                budgets: vec![],
            })
        }),
        Err(StoreError::EvidenceUnavailable(_))
    ));
    let decide = move |snapshot: &ExecutionAdmissionSnapshot| {
        let candidate = snapshot
            .queued
            .iter()
            .find(|candidate| candidate.unit == unit)
            .unwrap();
        assert!(candidate.eligibility_evidence.is_none());
        Ok((AdmissionDecision::Idle, ()))
    };
    let filtered = store.commit_execution_admission_with_report(pool, observed.token, decide);
    assert!(matches!(
        filtered,
        Err(StoreError::EvidenceUnavailable(message))
            if message == "no verified billable effect inventory for this assignment"
    ));
    let after = store.execution_admission_snapshot(pool).unwrap();
    assert_eq!(after.token, observed.token);
    assert_eq!(after.pool.current_occupation, 0);
    assert!(after.active.is_empty());
}

/// Empreinte de la définition de workflow publiée que le run de la fixture a engagée.
fn published_definition_hash(fixture: &Fixture) -> Sha256Digest {
    fixture
        .store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT content_hash FROM workflow_versions WHERE workflow_version_id=?1",
                [workflow_run::PUBLISHED],
                |row| row.get::<_, String>(0),
            )?)
        })
        .unwrap()
        .parse()
        .unwrap()
}

/// Publie une définition postérieure du même workflow : le run engagé garde la sienne.
fn publish_later_workflow_version(fixture: &Fixture, definition_hash: Sha256Digest) {
    let mut definition: Value = serde_json::from_slice(
        &fixture
            .store
            .read_verified_object_bytes(definition_hash)
            .unwrap(),
    )
    .unwrap();
    definition
        .as_object_mut()
        .unwrap()
        .insert("version".into(), json!(2));
    let bytes = canonicalize_to_vec(&definition).unwrap();
    let version = "fixture.prepared-workflow:v2";
    fixture.retain_object(&bytes, "workflow_version", version, "content_hash");
    fixture
        .store
        .register_workflow_version(version, "published", Sha256Digest::from_bytes(&bytes))
        .unwrap();
}

#[test]
fn t_f005_001_prepares_the_pinned_task_for_its_admitted_attempt() {
    let directory = local_test_dir("f005-admitted-attempt-preparation").unwrap();
    let (fixture, _project, skill_bytes, admission) =
        admit_task_with_published_entry_skill(StoreConfig::new(directory.path()), AgentLevel::N);
    let store = &fixture.store;
    let definition_hash = published_definition_hash(&fixture);
    publish_later_workflow_version(&fixture, definition_hash);
    let (task_id, step_id): (TaskId, StepId) = store
        .read_snapshot(|db, _| {
            let raw: (String, String) = db.query_row(
                "SELECT task_id,step_id FROM tasks WHERE run_id=?1",
                [workflow_run::RUN.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            Ok((raw.0.parse().unwrap(), raw.1.parse().unwrap()))
        })
        .unwrap();
    let AdmissionUnit::Invocation(invocation) = admission.unit else {
        panic!("expected an invocation admission");
    };

    let pool = store.global_execution_pool_id().unwrap();
    let before_claim = store.execution_admission_snapshot(pool).unwrap();
    assert_eq!(before_claim.pool.current_occupation, 1);
    let active = before_claim.active.first().unwrap();
    assert_eq!(active.reservation_id, admission.reservation_id);
    assert_eq!(active.unit, admission.unit);

    let attempt = admission.attempt_id.unwrap();
    let mut wrong_attempt = admission.clone();
    wrong_attempt.attempt_id = Some(AttemptId::from_u128(0x5101));
    assert!(matches!(
        store.claim_invocation_worker(wrong_attempt),
        Err(StoreError::StaleFence { .. })
    ));

    let (preparation, manifest) = store.claim_invocation_worker(admission).unwrap();
    assert_eq!(preparation.invocation_id, invocation);
    assert_eq!(preparation.attempt_id, attempt);
    assert_eq!(
        Sha256Digest::from_bytes(&manifest),
        preparation.context_manifest_digest
    );
    let task = preparation.workflow_task().unwrap();
    assert_eq!(task.run_id(), workflow_run::RUN);
    assert_eq!(task.step_id(), step_id);
    assert_eq!(task.task_id(), task_id);
    assert_eq!(task.workflow_version_id(), workflow_run::PUBLISHED);
    assert_eq!(task.definition_hash(), definition_hash);
    assert_eq!(task.contract_version_id(), "contract-v1");
    // Le run engagé porte sa compétence d'entrée épinglée ; elle est livrée avec la tâche.
    assert!(
        task.entry_skill().is_some(),
        "le run engagé épingle sa compétence d entrée"
    );
    let entry_skill = task.entry_skill().unwrap();
    assert_eq!(
        entry_skill.pin().content_hash,
        Sha256Digest::from_bytes(&skill_bytes)
    );
    assert_eq!(
        task.inputs(),
        &json!({
            "change_request": "Réaliser la modification du scope",
            "base_snapshot": "fixture-snapshot-base",
        })
    );

    let after_claim = store.execution_admission_snapshot(pool).unwrap();
    assert_eq!(after_claim.pool.current_occupation, 1);
    assert_eq!(after_claim.active, before_claim.active);
    fixture.store.shutdown().unwrap();
}

#[test]
fn t_f005_001_resolves_the_committed_entry_skill_for_the_worker() {
    for entry_skill_available in [true, false] {
        let directory = local_test_dir("f005-entry-skill-claim").unwrap();
        let (fixture, project, skill_bytes, admission) = admit_task_with_published_entry_skill(
            StoreConfig::new(directory.path()),
            AgentLevel::N,
        );
        let store = &fixture.store;
        let pool = store.global_execution_pool_id().unwrap();
        let before = store.execution_admission_snapshot(pool).unwrap();
        assert_eq!(before.pool.current_occupation, 1);
        let active = before.active.first().unwrap();
        assert_eq!(active.reservation_id, admission.reservation_id);
        assert_eq!(active.unit, admission.unit);
        let expected_hash = Sha256Digest::from_bytes(&skill_bytes);

        if entry_skill_available {
            let attempt = admission.attempt_id.unwrap();
            let (preparation, _) = store.claim_invocation_worker(admission).unwrap();
            assert_eq!(preparation.attempt_id, attempt);
            let task = preparation.workflow_task().unwrap();
            assert_eq!(task.run_id(), workflow_run::RUN);
            let entry_skill = task.entry_skill().unwrap();
            let pin = entry_skill.pin();
            assert_eq!(pin.entry_kind, "skill");
            assert_eq!(pin.entry_id.as_str(), "skill.fixture");
            assert_eq!(pin.scope, WorkflowValidationRegistryScope::Project(project));
            assert_eq!(pin.version, 1);
            assert_eq!(pin.registry_version_id.as_str(), "skill-v1");
            assert_eq!(pin.content_hash, expected_hash);
            assert_eq!(entry_skill.bytes(), skill_bytes.as_slice());
        } else {
            let reference =
                fixture.retain_object(&skill_bytes, "registry_version", "skill-v1", "content_hash");
            assert_eq!(
                store
                    .retire_owned_object_reference(reference, "fixture: retained skill unavailable")
                    .unwrap(),
                1
            );
            assert_eq!(
                store.read_verified_object_bytes(expected_hash).unwrap(),
                skill_bytes
            );
            assert!(
                store
                    .read_workflow_validation_registry_entries(project)
                    .unwrap()
                    .iter()
                    .any(|entry| entry.registry_version_id.as_str() == "skill-v2")
            );
            assert!(matches!(
                store.claim_invocation_worker(admission),
                Err(StoreError::EvidenceUnavailable(_))
            ));
        }

        let after = store.execution_admission_snapshot(pool).unwrap();
        assert_eq!(after.pool.current_occupation, 1);
        assert_eq!(after.active, before.active);
        fixture.store.shutdown().unwrap();
    }
}

/// T-F005-001 — L'affectation préparée par le port interne est conservée jusqu'au claim du
/// worker. Seuls les rôles locaux et fermés de niveau N ont un inventaire d'effets attesté
/// (REQ-AGENT-005) : une affectation de niveau N+1 ne produit qu'une observation d'éligibilité
/// sans inventaire d'effets et n'est jamais admise, ni sur cette observation ni sur une
/// observation synthétique.
#[test]
fn t_f005_001_worker_claim_keeps_a_prepared_port_assignment() {
    let directory = local_test_dir("f005-prepared-port-role-claim").unwrap();
    let (fixture, _, skill_bytes, admission) =
        admit_prepared_port_entry_skill_task(StoreConfig::new(directory.path()), AgentLevel::N);
    let store = &fixture.store;
    let pool = store.global_execution_pool_id().unwrap();
    let before = store.execution_admission_snapshot(pool).unwrap();
    assert_eq!(before.pool.current_occupation, 1);
    assert_eq!(
        before.active.first().unwrap().reservation_id,
        admission.reservation_id
    );

    let attempt = admission.attempt_id.unwrap();
    let (preparation, _) = store.claim_invocation_worker(admission).unwrap();
    assert_eq!(preparation.attempt_id, attempt);
    let skill = preparation.workflow_task().unwrap().entry_skill().unwrap();
    assert_eq!(skill.pin().registry_version_id.as_str(), "skill-v1");
    assert_eq!(skill.bytes(), skill_bytes.as_slice());
    let after = store.execution_admission_snapshot(pool).unwrap();
    assert_eq!(after.active, before.active);
    fixture.store.shutdown().unwrap();

    // Le rôle de niveau N+1 n'entre que par le port interne d'affectation préparée :
    // l'observateur publie son éligibilité locale sans inventaire d'effets et l'admission refuse
    // toujours l'affectation, qui ne rejoint jamais un claim de worker.
    let directory = local_test_dir("f005-prepared-port-role-n1-claim").unwrap();
    let (fixture, _, _skill_bytes, invocation) = queue_prepared_port_entry_skill_task(
        StoreConfig::new(directory.path()),
        AgentLevel::NPlus1,
    );
    let store = &fixture.store;
    store.initialize_daemon_principals().unwrap();
    store
        .configure_execution_pool(ExecutionPoolParams::default())
        .unwrap();
    let pool = store.global_execution_pool_id().unwrap();
    let unit = AdmissionUnit::Invocation(invocation);
    let observed = store
        .observe_invocation_admission_eligibility(invocation)
        .unwrap()
        .unwrap();
    let proof = read_observation_document(store, observed);
    assert_eq!(proof.get("invocation_id"), Some(&json!(invocation)));
    assert!(
        proof.get("effect_documents").is_none(),
        "a level N+1 role has no attested effect documents: {proof}"
    );
    assert!(
        proof.get("billable_effects").is_none(),
        "a level N+1 role has no attested billable effect inventory: {proof}"
    );
    let queued = store.execution_admission_snapshot(pool).unwrap();
    assert_eq!(queued.pool.current_occupation, 0);
    assert!(queued.queued.iter().any(|candidate| {
        candidate.unit == unit && candidate.eligibility_evidence == Some(observed)
    }));
    assert_unattested_observation_never_admits(store, unit);

    let synthetic = record_synthetic_observation(&fixture, invocation);
    assert!(
        store
            .execution_admission_snapshot(pool)
            .unwrap()
            .queued
            .iter()
            .any(|candidate| {
                candidate.unit == unit && candidate.eligibility_evidence == Some(synthetic)
            })
    );
    assert_unattested_observation_never_admits(store, unit);
    let attempts = store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT COUNT(*) FROM invocation_attempts WHERE invocation_id=?1",
                [invocation.to_string()],
                |row| row.get::<_, i64>(0),
            )?)
        })
        .unwrap();
    assert_eq!(attempts, 0);
    fixture.store.shutdown().unwrap();
}

#[test]
fn t_f005_001_worker_claim_bounds_the_retained_plan() {
    assert_worker_claim_rejects_oversized_object(
        "workflow_run",
        workflow_run::RUN.to_string(),
        "effective_bundle_hash",
    );
}

#[test]
fn t_f005_001_worker_claim_bounds_the_retained_role() {
    assert_worker_claim_rejects_oversized_object(
        "registry_version",
        "role-v1".to_owned(),
        "content_hash",
    );
}

fn assert_worker_claim_rejects_oversized_object(
    owner_kind: &'static str,
    owner_id: String,
    source_field: &'static str,
) {
    let directory = local_test_dir("f005-worker-claim-bound").unwrap();
    let (fixture, _, _, admission) =
        admit_task_with_published_entry_skill(StoreConfig::new(directory.path()), AgentLevel::N);
    let store = &fixture.store;
    let pool = store.global_execution_pool_id().unwrap();
    let before = store.execution_admission_snapshot(pool).unwrap();
    assert_eq!(before.pool.current_occupation, 1);
    assert_eq!(
        before.active.first().unwrap().reservation_id,
        admission.reservation_id
    );
    // Keep the exact digest and file in place. The retained length alone exceeds the bound.
    let oversized = i64::try_from(MAX_FRAME_BYTES).unwrap() + 1;
    let changed = store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            Ok(tx.execute(
                "UPDATE object_records SET byte_length=?1 WHERE object_hash IN (
                     SELECT object_hash FROM object_references
                      WHERE owner_kind=?2 AND owner_id=?3 AND source_field=?4 AND state='live'
                 )",
                rusqlite::params![oversized, owner_kind, owner_id, source_field],
            )?)
        })
        .unwrap();
    assert_eq!(changed, 1);
    assert!(matches!(
        store.claim_invocation_worker(admission),
        Err(StoreError::EvidenceUnavailable(_))
    ));
    let after = store.execution_admission_snapshot(pool).unwrap();
    assert_eq!(after.active, before.active);
    fixture.store.shutdown().unwrap();
}

/// Fixture dont le rôle est exécutable sans arbre de travail : condition de l'inventaire
/// d'effets attesté de l'affectation (REQ-AGENT-005).
fn prepare_local_entry_skill_run(
    config: StoreConfig,
    role_level: AgentLevel,
) -> (Fixture, ProjectId, Vec<u8>, CallerAuthority) {
    let mut skill = Value::Null;
    let (fixture, create, caller) = workflow_run::prepare_with_role_and_entry_documents(
        config,
        ActorId::new("user:fixture-owner").unwrap(),
        role_level,
        |_, scope, project| {
            *scope.pointer_mut("/scopes/implementation").unwrap() =
                json!({"scope_id": project, "scope_revision": 1});
        },
        |role| {
            assert!(
                workflow_run::without_worktree(role),
                "la fixture doit déclarer une politique d arbre de travail"
            );
        },
        |published_skill, _| skill.clone_from(published_skill),
    );
    let store = &fixture.store;
    let run = workflow_run::RUN;
    let project = create.project_id.unwrap();
    let skill_bytes = canonicalize_to_vec(&skill).unwrap();
    store
        .create_prepared_workflow_run(create, caller.clone())
        .unwrap();
    let plan = store
        .get_run_snapshot(run, project, None)
        .unwrap()
        .value
        .plan
        .unwrap();
    assert_eq!(
        plan.pointer("/bindings/developer/entry_skill"),
        Some(&json!({
            "registry_version_id": "skill-v1",
            "content_hash": Sha256Digest::from_bytes(&skill_bytes),
            "scope": {"kind": "project", "owner_id": project}
        }))
    );
    store
        .start_prepared_workflow_run(
            fixture.envelope(23, run.as_uuid(), Revision::new(1), "StartRun"),
            caller.clone(),
        )
        .unwrap();
    (fixture, project, skill_bytes, caller)
}

/// Publie une version postérieure de la compétence d'entrée : le run engagé garde la sienne.
fn publish_later_entry_skill(
    fixture: &Fixture,
    project: ProjectId,
    skill_bytes: &[u8],
    caller: &CallerAuthority,
) {
    let mut skill: Value = fixture.bundle_document(Sha256Digest::from_bytes(skill_bytes));
    skill
        .as_object_mut()
        .unwrap()
        .insert("version".into(), json!(2));
    let later_hash = workflow_run::publish_scoped_fixture_version(
        fixture,
        caller.actor_id.as_str(),
        "skill",
        ("project", &project.to_string()),
        "skill.fixture",
        ("skill-v2", 2),
        &skill,
    );
    assert_ne!(later_hash, Sha256Digest::from_bytes(skill_bytes));
}

fn admit_task_with_published_entry_skill(
    config: StoreConfig,
    role_level: AgentLevel,
) -> (Fixture, ProjectId, Vec<u8>, AdmissionCommit) {
    let (fixture, project, skill_bytes, caller) = prepare_local_entry_skill_run(config, role_level);
    let invocation = queue_published_entry_task(&fixture, &caller, role_level, false);
    let admission = admit_workflow_invocation(&fixture, invocation);
    publish_later_entry_skill(&fixture, project, &skill_bytes, &caller);
    (fixture, project, skill_bytes, admission)
}

/// Affectation d'entrée née du port d'affectation préparée, attestée puis admise.
fn admit_prepared_port_entry_skill_task(
    config: StoreConfig,
    role_level: AgentLevel,
) -> (Fixture, ProjectId, Vec<u8>, AdmissionCommit) {
    let (fixture, project, skill_bytes, caller) = prepare_local_entry_skill_run(config, role_level);
    let invocation = queue_published_entry_task(&fixture, &caller, role_level, true);
    let admission = admit_workflow_invocation(&fixture, invocation);
    publish_later_entry_skill(&fixture, project, &skill_bytes, &caller);
    (fixture, project, skill_bytes, admission)
}

/// Affectation d'entrée née du port d'affectation préparée, laissée en file.
fn queue_prepared_port_entry_skill_task(
    config: StoreConfig,
    role_level: AgentLevel,
) -> (Fixture, ProjectId, Vec<u8>, InvocationId) {
    let (fixture, project, skill_bytes, caller) = prepare_local_entry_skill_run(config, role_level);
    let invocation = queue_published_entry_task(&fixture, &caller, role_level, true);
    (fixture, project, skill_bytes, invocation)
}

fn queue_published_entry_task(
    fixture: &Fixture,
    caller: &CallerAuthority,
    role_level: AgentLevel,
    prepared_port: bool,
) -> InvocationId {
    let store = &fixture.store;
    let run = workflow_run::RUN;
    let (task, step, scope, trigger): (String, String, String, String) = store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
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
    create_entry_task_agent(
        fixture,
        caller,
        agent,
        task.parse().unwrap(),
        &scope,
        role_level,
        prepared_port,
    );
    let (assignment, session): (String, String) = store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT a.assignment_id,s.session_id
                   FROM mission_assignments a JOIN sessions s ON s.agent_id=a.agent_id
                  WHERE a.mission_id=?1 AND a.agent_id=?2 AND a.role_version_id='role-v1'",
                [fixture.mission.to_string(), agent.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .unwrap();
    let profile = configured_entry_task_profile(fixture, caller);
    // REQ-MODEL-002 : le bundle est matérielisé depuis la politique de rôle épinglée. Ses
    // plafonds nuls rendent l'inventaire d'effets de l'affectation attestable (REQ-AGENT-005).
    let policy = fixture.publish_role_policy(caller, &profile, &zero_call_limits(), 0x5130);
    let (context_plan, context) = initial_context_fixture(store, &session, &[]);
    store
        .publish_initial_context(context_plan, &context, vec![])
        .unwrap();
    let mut assign = fixture.envelope(26, task.parse().unwrap(), Revision::new(1), "AssignTask");
    let project = assign.project_id.unwrap();
    let bundle = json!({
        "schema_version": 1, "agent_id": agent, "session_id": session, "trigger_event_id": trigger,
        "mission_id": fixture.mission, "run_id": run, "step_id": step, "task_id": task,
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
        "scope_id": scope, "scope_revision": 1,
        "initial_context_manifest_id": context_plan.manifest_id,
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
    assign.actor_ref = Some(caller.actor_id.to_string());
    assign.payload.insert("agent_id".to_owned(), json!(agent));
    if role_level != AgentLevel::N {
        assert_requires_level_n(store.resolve_task_skill_model_binding(&assign, caller));
    }
    store
        .publish_effective_task_bundle(assign.clone(), caller.clone(), preparation, &bundle)
        .unwrap();
    let assigned = store.assign_published_task(assign, caller.clone()).unwrap();
    assert!(matches!(assigned, CommitOutcome::Committed(_)));
    assigned
        .receipt()
        .result_ref
        .as_deref()
        .and_then(|reference| reference.strip_prefix("invocation:"))
        .unwrap()
        .parse()
        .unwrap()
}

fn create_entry_task_agent(
    fixture: &Fixture,
    caller: &CallerAuthority,
    agent: Uuid,
    task: TaskId,
    scope: &str,
    role_level: AgentLevel,
    prepared_port: bool,
) {
    let store = &fixture.store;
    let mut create = fixture.envelope(24, agent, Revision::INITIAL, "CreateAgent");
    create.payload = serde_json::from_value(json!({
        "mission_id": fixture.mission, "mission_revision": 1, "task_id": task, "task_revision": 1
    }))
    .unwrap();
    if role_level == AgentLevel::N && !prepared_port {
        store
            .create_agent_from_task(create, caller.clone())
            .unwrap();
        return;
    }
    if role_level != AgentLevel::N {
        assert_requires_level_n(store.create_agent_from_task(create.clone(), caller.clone()));
    }

    // Exercise the existing prepared assignment port with the same retained role.
    let role = store
        .read_workflow_validation_registry_entries(create.project_id.unwrap())
        .unwrap()
        .into_iter()
        .find(|entry| entry.registry_version_id.as_str() == "role-v1")
        .unwrap();
    let plan = PreparedAgentCreation {
        daemon_epoch: store.daemon_state().unwrap().daemon_epoch,
        assignment_id: Uuid::from_u128(0x5105),
        mission_id: fixture.mission,
        mission_revision: Revision::new(1),
        task_id: task,
        task_revision: Revision::new(1),
        scope_id: scope.to_owned(),
        scope_revision: Revision::new(1),
        role_version_id: role.registry_version_id.as_str().to_owned(),
        role_content_hash: role.content_hash,
    };
    create.payload = serde_json::from_value(serde_json::to_value(plan).unwrap()).unwrap();
    store.create_assigned_agent(create, caller.clone()).unwrap();
}

#[track_caller]
fn assert_requires_level_n<T>(result: Result<T, StoreError>) {
    let error = result.err();
    assert!(
        matches!(error.as_ref(), Some(StoreError::InvalidArgument { message, .. })
            if message == "task agent requires a retained role at level N"),
        "expected the level N refusal, got {error:?}"
    );
}

fn configured_entry_task_profile(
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
                    content_object_hash: Sha256Digest::from_bytes(&bytes),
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

#[test]
fn queues_with_the_published_bundle_without_a_client_selector() {
    let (_directory, fixture, _cutpoint) = Fixture::new(true);
    let (mut envelope, caller, preparation) = fixture.prepared_assignment();
    assert_eq!(envelope.payload.len(), 1);
    let published = fixture
        .store
        .assign_published_task(envelope.clone(), caller.clone())
        .unwrap();
    assert!(matches!(published, CommitOutcome::Committed(_)));
    envelope.request_id = RequestId::from_u128(0x9091);
    let replay = fixture
        .store
        .assign_published_task(envelope, caller)
        .unwrap();
    assert!(matches!(replay, CommitOutcome::IdempotentReplay(_)));
    assert_eq!(published.receipt(), replay.receipt());

    fixture
        .store
        .read_snapshot(|conn, _| {
            let queued: (i64, String, i64) = conn.query_row(
                "SELECT COUNT(*),i.effective_bundle_hash,
                (SELECT COUNT(*) FROM object_references
                 WHERE owner_kind='task' AND owner_id=i.task_id
                   AND object_hash=i.effective_bundle_hash AND state='live')
             FROM invocations i WHERE i.task_id=?1 AND i.state='queued'
             GROUP BY i.task_id,i.effective_bundle_hash",
                [fixture.plan.task_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            assert_eq!(
                queued,
                (1, preparation.effective_bundle_hash.to_string(), 1)
            );
            Ok(())
        })
        .unwrap();
}

#[test]
fn keeps_one_bundle_for_the_same_durable_selection() {
    let (_directory, fixture, _cutpoint) = Fixture::new(true);
    let (envelope, caller, preparation) = fixture.prepared_assignment();
    let mut alternate = fixture.bundle_document(preparation.effective_bundle_hash);
    assert_eq!(
        fixture
            .store
            .publish_effective_task_bundle(
                envelope.clone(),
                caller.clone(),
                preparation.clone(),
                &alternate,
            )
            .unwrap(),
        preparation.effective_bundle_hash
    );
    alternate.as_object_mut().unwrap().insert(
        "selection_reason".to_owned(),
        serde_json::json!("a different resolved document"),
    );
    let another = PreparedTaskAssignment {
        effective_bundle_hash: Sha256Digest::from_bytes(&canonicalize_to_vec(&alternate).unwrap()),
        ..preparation.clone()
    };
    assert!(matches!(
        fixture
            .store
            .publish_effective_task_bundle(envelope, caller, another, &alternate),
        Err(StoreError::InvalidArgument { .. })
    ));
    fixture.assert_assignment_pending();
    fixture
        .store
        .read_snapshot(|conn, _| {
            let (count, hash): (i64, String) = conn.query_row(
                "SELECT COUNT(*),MIN(bundle_hash) FROM effective_bundles",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            assert_eq!(
                (count, hash),
                (1, preparation.effective_bundle_hash.to_string())
            );
            Ok(())
        })
        .unwrap();
}

#[test]
fn resolves_a_new_bundle_after_the_session_revision_changes() {
    let (_directory, fixture, _cutpoint) = Fixture::new(true);
    let (envelope, caller, first) = fixture.prepared_assignment();
    let mut document = fixture.bundle_document(first.effective_bundle_hash);
    let session = document
        .get("session_id")
        .and_then(Value::as_str)
        .unwrap()
        .to_owned();
    let changed_session = session.clone();
    fixture
        .store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            tx.execute(
                "UPDATE sessions SET revision=1 WHERE session_id=?1",
                [changed_session],
            )?;
            Ok(())
        })
        .unwrap();
    assert!(matches!(
        fixture
            .store
            .assign_task(envelope.clone(), caller.clone(), first.clone()),
        Err(StoreError::EvidenceUnavailable(_) | StoreError::NotFound(_))
    ));
    fixture.assert_assignment_pending();

    let (mut context_plan, mut context) = initial_context_fixture(&fixture.store, &session, &[]);
    context_plan.manifest_id = Uuid::from_u128(0x9095);
    context
        .as_object_mut()
        .unwrap()
        .insert("base_session_revision".to_owned(), serde_json::json!(1));
    fixture
        .store
        .publish_initial_context(context_plan, &context, vec![])
        .unwrap();
    document.as_object_mut().unwrap().insert(
        "initial_context_manifest_id".to_owned(),
        serde_json::json!(context_plan.manifest_id),
    );
    let replacement = PreparedTaskAssignment {
        effective_bundle_hash: Sha256Digest::from_bytes(&canonicalize_to_vec(&document).unwrap()),
        ..first.clone()
    };
    fixture
        .store
        .publish_effective_task_bundle(
            envelope.clone(),
            caller.clone(),
            replacement.clone(),
            &document,
        )
        .unwrap();
    fixture
        .store
        .assign_published_task(envelope, caller)
        .unwrap();
    fixture
        .store
        .read_snapshot(|conn, _| {
            let hash: String = conn.query_row(
                "SELECT effective_bundle_hash FROM invocations WHERE task_id=?1",
                [fixture.plan.task_id.to_string()],
                |row| row.get(0),
            )?;
            assert_eq!(hash, replacement.effective_bundle_hash.to_string());
            Ok(())
        })
        .unwrap();
    fixture
        .store
        .read_verified_object_bytes(first.effective_bundle_hash)
        .unwrap();
}

// T-F005-001 / REQ-WF-001. A run that expires in the queue has no work left to admit.
#[test]
fn expired_entry_leaves_no_queued_invocation_after_reopening() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = StoreConfig::new(dir.path());
    let clock = Arc::new(unleash_testkit::ManualClock::default());
    config.clock = clock.clone();
    let (fixture, _, _, invocation) =
        queue_prepared_port_entry_skill_task(config.clone(), AgentLevel::N);
    let store = &fixture.store;
    store
        .configure_execution_pool(ExecutionPoolParams::default())
        .unwrap();
    let pool = store.global_execution_pool_id().unwrap();
    let run = workflow_run::RUN;
    let due: i64 = store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT MIN(due_at_ms) FROM workflow_timers WHERE run_id=?1 AND state='armed'",
                [run.to_string()],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    clock.set_utc_ms(due - 1);
    assert!(store.expire_due_workflow_timers().unwrap().is_empty());
    let before = store.execution_admission_snapshot(pool).unwrap();
    assert_eq!(before.queued.len(), 1);
    assert_eq!(
        before.queued.first().unwrap().unit,
        AdmissionUnit::Invocation(invocation)
    );
    clock.set_utc_ms(due);
    assert_eq!(store.expire_due_workflow_timers().unwrap().len(), 1);
    fixture.store.shutdown().unwrap();

    let store = UnleashStore::open(config).unwrap();
    assert!(store.expire_due_workflow_timers().unwrap().is_empty());
    let after = store.execution_admission_snapshot(pool).unwrap();
    let facts: (String, String, String, String, i64) = store.read_snapshot(|db, _| {
        Ok(db.query_row(
            "SELECT r.state,s.state,t.state,i.state,
             (SELECT COUNT(*) FROM events WHERE aggregate_id=i.invocation_id AND event_type='InvocationCancelled')
             FROM workflow_runs r JOIN step_instances s USING(run_id)
             JOIN tasks t USING(run_id,step_id) JOIN invocations i USING(run_id,step_id,task_id)
             WHERE i.invocation_id=?1",
            [invocation.to_string()], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)),
        )?)
    }).unwrap();
    assert_eq!(
        facts,
        (
            "failed".into(),
            "failed".into(),
            "failed".into(),
            "cancelled".into(),
            1
        )
    );
    assert!(after.queued.is_empty());
    store.shutdown().unwrap();
}

// T-F005-002. Cancelling before the first assignment closes its materialized task as well.
#[test]
fn cancelled_entry_leaves_no_ready_task() {
    let dir = tempfile::tempdir().unwrap();
    let (fixture, _, _, caller) =
        prepare_local_entry_skill_run(StoreConfig::new(dir.path()), AgentLevel::N);
    let store = &fixture.store;
    let run = workflow_run::RUN;
    let request = unleash_store::workflow_simulations::CancelRunRequest {
        command_id: unleash_domain::CommandId::from_u128(0x5812),
        request_id: RequestId::from_u128(0x5813),
        actor_id: caller.actor_id,
        authority_generation: store.active_authority_generation().unwrap(),
        run_id: run,
        expected_revision: Revision::new(2),
        reconcile_immediately: true,
        reason: "cancel before assignment".into(),
    };
    let cancelled = store.cancel_run(request.clone()).unwrap();
    assert_eq!(cancelled.state, unleash_domain::RunState::Cancelled);
    assert!(store.cancel_run(request).unwrap().replayed);
    let facts: (String, String, i64) = store.read_snapshot(|db, _| {
        Ok(db.query_row(
            "SELECT s.state,t.state,t.revision FROM step_instances s JOIN tasks t USING(run_id,step_id)
             WHERE s.run_id=?1", [run.to_string()], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
        )?)
    }).unwrap();
    assert_eq!(facts, ("cancelled".into(), "cancelled".into(), 2));
    fixture.store.shutdown().unwrap();
}

// FIAB-831 (T-F005-004): Admission precedes a later parent transition or deadline; launch preparation must fail closed.
#[test]
fn fiab_831_launch_preparation_respects_later_parent_transition_or_deadline() {
    use unleash_domain::{CommandId, RunState};
    use unleash_store::workflow_simulations::{CancelRunRequest, PauseRunRequest};
    let mut discrepancies = Vec::new();
    for mode in ["normal", "paused", "cancelled", "due", "expired"] {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(unleash_testkit::ManualClock::default());
        let mut config = StoreConfig::new(dir.path());
        config.clock = clock.clone();
        let (f, project, _, caller) = prepare_local_entry_skill_run(config, AgentLevel::N);
        let run = workflow_run::RUN;
        let invocation = queue_published_entry_task(&f, &caller, AgentLevel::N, true);
        let store = &f.store;
        let due: i64 = store
            .read_snapshot(|db, _| {
                Ok(db.query_row(
                    "SELECT MIN(due_at_ms) FROM workflow_timers WHERE run_id=?1 AND state='armed'",
                    [run.to_string()],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        clock.set_utc_ms(due - 1);
        let admission = admit_workflow_invocation(&f, invocation);
        let rev = store
            .get_run_snapshot(run, project, None)
            .unwrap()
            .value
            .revision;
        let expected_revision = Revision::new(u64::try_from(rev).unwrap());
        let authority_generation = store.active_authority_generation().unwrap();
        let command_id = CommandId::from_u128(6200);
        let request_id = RequestId::from_u128(6201);
        match mode {
            "paused" => assert_eq!(
                store
                    .pause_run(PauseRunRequest {
                        command_id,
                        request_id,
                        run_id: run,
                        authority_generation,
                        expected_revision,
                        activities_reconciled: true,
                        actor_id: caller.actor_id,
                        reason: "wait".into(),
                    })
                    .unwrap()
                    .state,
                RunState::Blocked
            ),
            "cancelled" => assert_eq!(
                store
                    .cancel_run(CancelRunRequest {
                        command_id,
                        request_id,
                        run_id: run,
                        authority_generation,
                        expected_revision,
                        reconcile_immediately: true,
                        actor_id: caller.actor_id,
                        reason: "stop".into(),
                    })
                    .unwrap()
                    .state,
                RunState::Cancelling
            ),
            "due" => clock.set_utc_ms(due),
            "expired" => {
                clock.set_utc_ms(due);
                assert_eq!(store.expire_due_workflow_timers().unwrap().len(), 1);
            }
            _ => {}
        }
        let claimed = store.claim_invocation_worker(admission).is_ok();
        let count: i64 = store
            .read_snapshot(|db, _| {
                Ok(db.query_row(
                    "SELECT COUNT(*) FROM events WHERE aggregate_id=?1 AND event_type='InvocationWorkerLaunchPrepared'",
                    [invocation.to_string()],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        if (claimed, count) != (mode == "normal", i64::from(mode == "normal")) {
            discrepancies.push(mode);
        }
        f.store.shutdown().unwrap();
    }
    assert!(
        discrepancies.is_empty(),
        "FIAB-831: late launch accepted for {discrepancies:?}"
    );
}

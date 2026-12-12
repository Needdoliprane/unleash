// SPDX-License-Identifier: Apache-2.0
//! REQ-WF-001: an exact plan for the prepared run.

#![expect(
    clippy::unwrap_used,
    reason = "Isolated Store fixture and contract assertions"
)]

#[path = "support/workflow_run.rs"]
mod workflow_run;

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use serde_json::{Value, json};
use unleash_domain::{
    ActorId, AgentLevel, CompletionPolicy, DraftId, MissionId, MissionState, ProjectId, Revision,
    RunId, Sha256Digest,
};
use unleash_protocol::{
    CommandEnvelope, CreateRunPayload, CreateRunPurpose, CreateRunSource, ReceiptState,
    WorkflowValidationProjection, canonicalize_to_vec,
    workflow_validation::{
        WorkflowCatalogueSnapshotRef, WorkflowValidationBounds, WorkflowValidationProfile,
        WorkflowValidationStatus,
    },
};
use unleash_store::{
    AggregateKind, CallerAuthority, CallerRole, CommandMutation, CommitCommandRequest,
    CommitOutcome, CutpointObserver, PrepareObjectRequest, StoreConfig, StoreCutpoint, StoreError,
    UnleashStore, WriteCriticality,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;
use workflow_run::{Fixture, PUBLISHED, RUN};

const OWNER: &str = "user:workflow-fixture";
const LOGICAL_SOURCE: &str = "workflow.f005-published-fixture";
const DRAFT: DraftId = DraftId::from_u128(0x59b0);
const REPORT: Uuid = Uuid::from_u128(0x59b1);

#[derive(Default)]
struct InterruptCommit(AtomicBool);

impl CutpointObserver for InterruptCommit {
    fn hit(&self, point: StoreCutpoint) -> Result<(), StoreError> {
        if point == StoreCutpoint::C1BeforeCommandCommit && self.0.swap(false, Ordering::AcqRel) {
            return Err(StoreError::CutpointInjected {
                cutpoint: "C1".to_owned(),
                message: "fixture interrupts prepared run".to_owned(),
            });
        }
        Ok(())
    }
}

fn prepare(config: StoreConfig) -> (Fixture, CommandEnvelope, CallerAuthority) {
    workflow_run::prepare(
        config,
        ActorId::new(OWNER).unwrap(),
        AgentLevel::N,
        |_, _, _| {},
    )
}

fn effects(store: &UnleashStore) -> (i64, i64, i64, i64) {
    store.read_snapshot(|db,_| {
        Ok(db.query_row(
            "SELECT (SELECT count(*) FROM workflow_runs WHERE run_id=?1),
                    (SELECT count(*) FROM object_references WHERE owner_kind='workflow_run' AND owner_id=?1 AND state='live'),
                    (SELECT count(*) FROM command_receipts WHERE aggregate_id=?1 AND command_type='CreateRun'),
                    (SELECT count(*) FROM invocations WHERE run_id=?1)",
            [RUN.to_string()], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)),
        )?)
    }).unwrap()
}

struct PublishedSource {
    project: ProjectId,
    key: String,
    digest: Sha256Digest,
    pins: [Value; 3],
}

fn publication_fixture(config: StoreConfig) -> (Fixture, CallerAuthority, PublishedSource) {
    let actor_id = ActorId::new(OWNER).unwrap();
    let store = UnleashStore::open(config).unwrap();
    let fixture = Fixture::on_store(store, OWNER, actor_id.clone(), true);
    let caller = CallerAuthority {
        actor_id,
        role: CallerRole::HumanOperator,
    };
    let mut create = fixture.envelope(
        30,
        DRAFT.as_uuid(),
        Revision::INITIAL,
        "CreateWorkflowDraft",
    );
    let project = create.project_id.unwrap();
    let pins = publish_source_catalogue(&fixture, None);
    let definition = published_source_definition();
    let text = serde_json::to_string_pretty(&definition).unwrap();
    let normalized = canonicalize_to_vec(&definition).unwrap();
    let digest = Sha256Digest::from_bytes(&normalized);
    create.payload =
        serde_json::from_value(json!({"source": {"kind": "text", "text": text}})).unwrap();
    fixture
        .store
        .commit_command(fixture_request(
            create,
            AggregateKind::WorkflowDraft,
            CommandMutation::CreateWorkflowDraft {
                draft_id: DRAFT,
                project_id: project,
                text_utf8: text.as_bytes().to_vec(),
            },
        ))
        .unwrap();
    let manifest = canonicalize_to_vec(&json!({
        "schema_version": 1, "profiles": [WorkflowValidationProfile::V1], "versions": pins,
    }))
    .unwrap();
    retain_source_report(&fixture, project, &text, &normalized, manifest);

    let mut publish = fixture.envelope(
        32,
        DRAFT.as_uuid(),
        Revision::new(1),
        "PublishWorkflowVersion",
    );
    publish.payload = serde_json::from_value(json!({
        "draft_id": DRAFT, "draft_revision": 1, "validation_report_id": REPORT,
        "normalized_digest": digest, "workflow_id": LOGICAL_SOURCE, "expected_previous_version": 0,
    }))
    .unwrap();
    let published = fixture
        .store
        .publish_workflow_version(publish, caller.clone(), None)
        .unwrap();
    assert!(matches!(published, CommitOutcome::Committed(_)));
    let key = published
        .receipt()
        .result_ref
        .as_deref()
        .unwrap()
        .strip_prefix("workflow-version:")
        .unwrap()
        .to_owned();
    (
        fixture,
        caller,
        PublishedSource {
            project,
            key,
            digest,
            pins,
        },
    )
}

fn published_source_definition() -> Value {
    let mut definition: Value = serde_json::from_str(include_str!(
        "../../../.claude/examples/merge-only-workflow.json"
    ))
    .unwrap();
    let mut task = definition.pointer("/body/steps/0").unwrap().clone();
    *task.get_mut("inputs").unwrap() = json!({
        "source_missions": ["fixture-source"], "target_ref": "refs/heads/fixture",
    });
    *definition.get_mut("workflow_id").unwrap() = json!(LOGICAL_SOURCE);
    *definition.get_mut("body").unwrap() = task;
    *definition.get_mut("bindings").unwrap() = json!({
        "developer": {"mode": "fixed", "role": {"id": "role.publication", "version": 1}},
    });
    *definition.get_mut("completion").unwrap() = json!({
        "success_when": {"op": "eq", "path": "/results/develop/outputs/integrated", "value": true},
    });
    definition
}

fn publish_source_catalogue(fixture: &Fixture, project: Option<ProjectId>) -> [Value; 3] {
    let kind = if project.is_some() {
        "project"
    } else {
        "global"
    };
    let owner = project.map_or_else(|| "global".to_owned(), |id| id.to_string());
    let scope = json!({"kind": kind, "owner_id": project});
    let skill_ref = json!({"id": "skill.publication", "version": 1, "scope": scope});
    let profile_ref = json!({"id": "contract.publication", "version": 1, "scope": scope});
    let role = json!({
        "schema_version": "unleash.role.v1", "role_id": "role.publication", "version": 1,
        "level": "N", "scope": scope, "entry_skill": skill_ref, "skills": [skill_ref],
        "contracts": [profile_ref],
    });
    let mut skill: Value = serde_json::from_str(include_str!(
        "../../../.claude/examples/integration-skill.json"
    ))
    .unwrap();
    *skill.get_mut("skill_id").unwrap() = json!("skill.publication");
    *skill.get_mut("scope").unwrap() = scope.clone();
    *skill.pointer_mut("/contract/contract_id").unwrap() = json!("contract.publication");
    *skill.pointer_mut("/acl/read_scopes").unwrap() = json!([kind]);
    let mut profile: Value = serde_json::from_str(include_str!(
        "../../../.claude/examples/contract-profile.json"
    ))
    .unwrap();
    *profile.get_mut("profile_id").unwrap() = json!("contract.publication");
    let publish = |entry_kind: &str, id: &str, document: &Value| {
        let key = format!("publication-{entry_kind}-{kind}-v1");
        let digest = workflow_run::publish_scoped_fixture_version(
            fixture,
            OWNER,
            entry_kind,
            (kind, &owner),
            id,
            (&key, 1),
            document,
        );
        json!({
            "entry_kind": entry_kind, "entry_id": id, "version": 1, "scope": scope,
            "registry_version_id": key, "content_hash": digest,
        })
    };
    [
        publish("role", "role.publication", &role),
        publish("skill", "skill.publication", &skill),
        publish("contract", "contract.publication", &profile),
    ]
}

fn retain_source_report(
    fixture: &Fixture,
    project: ProjectId,
    text: &str,
    normalized: &[u8],
    manifest: Vec<u8>,
) {
    let digest = Sha256Digest::from_bytes(normalized);
    let aggregate = AggregateKind::WorkflowValidationReport;
    let prepared = fixture
        .store
        .prepare_object(PrepareObjectRequest {
            object_hash: digest,
            byte_length: u64::try_from(normalized.len()).unwrap(),
            media_type: "application/json".to_owned(),
            owner_kind: aggregate.as_str().to_owned(),
            owner_id: REPORT.to_string(),
        })
        .unwrap();
    fixture
        .store
        .write_prepared_object_bytes(&prepared, normalized)
        .unwrap();
    let report = WorkflowValidationProjection {
        schema_version: 1,
        project_id: project,
        validation_report_id: REPORT,
        draft_id: DRAFT,
        draft_revision: Revision::new(1),
        draft_digest: Sha256Digest::from_bytes(text.as_bytes()),
        catalogue_snapshot_ref: WorkflowCatalogueSnapshotRef {
            schema_version: 1,
            digest: Sha256Digest::from_bytes(&manifest),
        },
        compiler_version: "fixture-compiler".to_owned(),
        workflow_profile: Some(WorkflowValidationProfile::V1),
        status: WorkflowValidationStatus::Valid,
        diagnostics: Vec::new(),
        diagnostics_truncated: false,
        bounds: Some(WorkflowValidationBounds {
            activation_upper_bound: 1,
            max_step_activations: 100,
            max_agent_executions: 5,
            max_concurrent_action_executions: 0,
        }),
        required_capabilities: Some(Vec::new()),
        normalized_digest: Some(digest),
    };
    let mut validate = fixture.envelope(31, REPORT, Revision::INITIAL, "ValidateWorkflowDraft");
    validate.payload = serde_json::from_value(json!({
        "draft_id": DRAFT, "draft_revision": 1, "catalogue_snapshot_ref": null,
    }))
    .unwrap();
    let mut request = fixture_request(
        validate,
        aggregate,
        CommandMutation::RecordWorkflowValidation {
            report: Box::new(report),
            catalogue_manifest_jcs: manifest,
        },
    );
    request.result_ref = Some(format!("workflow-validation:{REPORT}"));
    fixture
        .store
        .record_workflow_validation_with_normalized_object(request, prepared)
        .unwrap();
}

fn fixture_request(
    mut envelope: CommandEnvelope,
    target_aggregate: AggregateKind,
    mutation: CommandMutation,
) -> CommitCommandRequest {
    envelope.actor_ref = Some(OWNER.to_owned());
    CommitCommandRequest {
        actor_id: ActorId::new(OWNER).unwrap(),
        envelope,
        target_aggregate,
        operation_id: None,
        receipt_state: ReceiptState::Completed,
        result_ref: None,
        retention_days_override: None,
        fence_assertion: None,
        mutation,
        events: Vec::new(),
        capacity_reservations: Vec::new(),
        budget_reservations: Vec::new(),
    }
}

fn run_from_source(
    fixture: &Fixture,
    command: u128,
    run: RunId,
    (project, mission): (ProjectId, MissionId),
    digest: Sha256Digest,
) -> CommandEnvelope {
    let scopes = canonicalize_to_vec(&json!({
        "schema_version": 1, "mission_id": mission, "mission_revision": 1,
        "scopes": {"implementation": {"scope_id": project, "scope_revision": 1}},
    }))
    .unwrap();
    fixture.retain_object(&scopes, "mission", &mission.to_string(), "scope_manifest:1");
    let payload = CreateRunPayload {
        mission_id: mission,
        source: CreateRunSource::WorkflowVersion {
            id: LOGICAL_SOURCE.to_owned(),
            version: 1,
            digest,
        },
        purpose: CreateRunPurpose::Operational,
        predecessor_run_id: None,
        selection_reason: "select the exact published workflow".to_owned(),
        scope_ref: Sha256Digest::from_bytes(&scopes),
        inputs: None,
    };
    let mut envelope = fixture.envelope(command, run.as_uuid(), Revision::INITIAL, "CreateRun");
    envelope.project_id = Some(project);
    envelope.payload = serde_json::from_value(serde_json::to_value(payload).unwrap()).unwrap();
    envelope
}

fn assert_source_plan(store: &UnleashStore, source: &PublishedSource) {
    let prepared = store
        .get_run_snapshot(RUN, source.project, None)
        .unwrap()
        .value;
    assert_eq!(prepared.workflow_version_id, source.key);
    assert_eq!(prepared.definition_hash, source.digest);
    assert_eq!(prepared.state, "prepared");
    assert_eq!(prepared.revision, 1);
    let plan = prepared.plan.unwrap();
    for (pointer, entry) in [
        "/bindings/developer/role",
        "/bindings/developer/entry_skill",
        "/bindings/developer/contracts/0",
    ]
    .into_iter()
    .zip(&source.pins)
    {
        assert_eq!(
            plan.pointer(pointer),
            Some(&json!({
                "registry_version_id": entry.get("registry_version_id").unwrap(),
                "content_hash": entry.get("content_hash").unwrap(),
                "scope": {"kind": "global"},
            })),
            "{pointer}"
        );
    }
}

fn assert_no_run_effects(store: &UnleashStore, run: RunId) {
    let counts: (i64, i64, i64, i64) = store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT (SELECT count(*) FROM workflow_runs WHERE run_id=?1),
                        (SELECT count(*) FROM object_references WHERE owner_kind='workflow_run' AND owner_id=?1),
                        (SELECT count(*) FROM command_receipts WHERE aggregate_id=?1),
                        (SELECT count(*) FROM events WHERE aggregate_id=?1)",
                [run.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )?)
        })
        .unwrap();
    assert_eq!(counts, (0, 0, 0, 0));
}

#[test]
fn t_f005_create_run_publication_scope_is_project_local() {
    let directory = local_test_dir("f005-publication-source-scope").unwrap();
    let (fixture, caller, source) = publication_fixture(StoreConfig::new(directory.path()));
    let store = &fixture.store;
    let own = run_from_source(
        &fixture,
        33,
        RUN,
        (source.project, fixture.mission),
        source.digest,
    );
    let outcome = store
        .create_prepared_workflow_run(own, caller.clone())
        .unwrap();
    assert!(matches!(outcome, CommitOutcome::Committed(_)));
    assert_source_plan(store, &source);

    let other_project = create_other_registry_project(&fixture, caller.actor_id.clone());
    let other_mission = MissionId::from_u128(0x59b2);
    let mut mission = fixture.envelope(
        34,
        other_mission.as_uuid(),
        Revision::INITIAL,
        "CreateMission",
    );
    mission.project_id = Some(other_project);
    store
        .commit_command(fixture_request(
            mission,
            AggregateKind::Mission,
            CommandMutation::CreateMission {
                mission_id: other_mission,
                goal_id: None,
                project_id: other_project,
                owner_principal_id: Some(OWNER.to_owned()),
                owner_agent_id: None,
                completion_policy: CompletionPolicy::Mechanical,
                state: MissionState::Ready,
            },
        ))
        .unwrap();
    let denied_run = RunId::from_u128(0x59b3);
    let denied = run_from_source(
        &fixture,
        35,
        denied_run,
        (other_project, other_mission),
        source.digest,
    );
    let absent_run = RunId::from_u128(0x59b4);
    let mut absent = fixture.envelope(36, absent_run.as_uuid(), Revision::INITIAL, "CreateRun");
    absent.project_id = denied.project_id;
    absent.payload = denied.payload.clone();
    let source_ref = absent
        .payload
        .get_mut("source")
        .unwrap()
        .as_object_mut()
        .unwrap();
    *source_ref.get_mut("digest").unwrap() =
        json!(Sha256Digest::from_bytes(b"unpublished workflow version"));
    let absent = store
        .create_prepared_workflow_run(absent, caller.clone())
        .unwrap_err();
    assert!(matches!(absent, StoreError::EvidenceUnavailable(_)));
    assert_no_run_effects(store, absent_run);

    let refused = store
        .create_prepared_workflow_run(denied, caller)
        .unwrap_err();
    assert_eq!(refused.error_code(), absent.error_code());
    assert_eq!(refused.to_string(), absent.to_string());
    assert_no_run_effects(store, denied_run);
    fixture.store.shutdown().unwrap();
}

#[test]
fn t_f005_create_run_publication_keeps_the_reported_registry_pins() {
    let directory = local_test_dir("f005-publication-source-pins").unwrap();
    let (fixture, caller, source) = publication_fixture(StoreConfig::new(directory.path()));
    // Les entrées projet homonymes restent éligibles au registre à côté des pins globaux.
    let _ = publish_source_catalogue(&fixture, Some(source.project));
    let command = run_from_source(
        &fixture,
        33,
        RUN,
        (source.project, fixture.mission),
        source.digest,
    );
    let outcome = fixture
        .store
        .create_prepared_workflow_run(command, caller)
        .unwrap();
    assert!(matches!(outcome, CommitOutcome::Committed(_)));
    assert_source_plan(&fixture.store, &source);
    fixture.store.shutdown().unwrap();
}

#[test]
fn t_f005_run_preparation_pins_the_resolved_manifest_before_start() {
    let directory = local_test_dir("f005-run-plan").unwrap();
    let config = StoreConfig::new(directory.path());
    let (fixture, command, caller) = prepare(config.clone());
    let first = fixture
        .store
        .create_prepared_workflow_run(command.clone(), caller.clone())
        .unwrap();
    assert!(matches!(first, CommitOutcome::Committed(_)));
    assert_eq!(first.receipt().new_revision, Revision::new(1));
    let (hash, state): (String, String) = fixture
        .store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT effective_bundle_hash,state FROM workflow_runs WHERE run_id=?1",
                [RUN.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .unwrap();
    assert_eq!(state, "prepared");
    let bytes = fixture
        .store
        .read_verified_object_bytes(hash.parse().unwrap())
        .unwrap();
    let manifest: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        manifest.pointer("/workflow_version_id"),
        Some(&json!(PUBLISHED))
    );
    assert_eq!(
        manifest.pointer("/scopes/implementation/scope_revision"),
        Some(&json!(7))
    );
    assert_eq!(
        manifest.pointer("/bindings/developer/role/registry_version_id"),
        Some(&json!("role-v1"))
    );
    assert_eq!(
        manifest.pointer("/bindings/developer/entry_skill/registry_version_id"),
        Some(&json!("skill-v1"))
    );
    assert_eq!(
        manifest.pointer("/bindings/developer/contracts/0/registry_version_id"),
        Some(&json!("contract-v1"))
    );
    assert_eq!(
        manifest.pointer("/bindings/future/state"),
        Some(&json!("unbound"))
    );
    let proof = effects(&fixture.store);
    assert_eq!(proof, (1, 6, 1, 0));
    fixture.store.shutdown().unwrap();
    let reopened = UnleashStore::open(config).unwrap();
    let replay = reopened
        .create_prepared_workflow_run(command, caller)
        .unwrap();
    assert!(matches!(replay, CommitOutcome::IdempotentReplay(_)));
    assert_eq!(first.receipt(), replay.receipt());
    assert_eq!(effects(&reopened), proof);
    let restored_bytes = reopened
        .read_verified_object_bytes(hash.parse().unwrap())
        .unwrap();
    assert_eq!(restored_bytes, bytes);
    reopened.shutdown().unwrap();
}

#[test]
fn t_f005_run_preparation_requires_the_mandate_and_current_publication() {
    let directory = local_test_dir("f005-run-plan-inputs").unwrap();
    let (fixture, command, caller) = prepare(StoreConfig::new(directory.path()));
    let mut wrong_scope = command.clone();
    wrong_scope
        .payload
        .insert("mission_revision".to_owned(), 2.into());
    assert!(
        fixture
            .store
            .create_prepared_workflow_run(wrong_scope, caller.clone())
            .is_err()
    );
    assert_eq!(effects(&fixture.store), (0, 0, 0, 0));
    fixture.store.execute_in_writer_tx(WriteCriticality::Normal, |tx,_| {
        tx.execute("UPDATE registry_versions SET publication_state='revoked' WHERE registry_version_id='skill-v1'",[])?;
        Ok(())
    }).unwrap();
    assert!(
        fixture
            .store
            .create_prepared_workflow_run(command, caller)
            .is_err()
    );
    assert_eq!(effects(&fixture.store), (0, 0, 0, 0));
    fixture.store.shutdown().unwrap();
}

#[test]
fn t_f007_validation_registry_snapshot_lists_eligible_published_versions() {
    use unleash_store::WorkflowValidationRegistryScope::{Global, Project};

    let directory = local_test_dir("f007-workflow-validation-registry").unwrap();
    let (fixture, command, caller) = prepare(StoreConfig::new(directory.path()));
    let project = command.project_id.unwrap();
    let expected_global_digests = publish_registry_homonyms(&fixture, caller.actor_id);

    let store = &fixture.store;
    let entries = store
        .read_workflow_validation_registry_entries(project)
        .unwrap();
    let identities = entries
        .iter()
        .map(|entry| {
            (
                entry.entry_kind.as_str(),
                entry.scope,
                entry.entry_id.as_str(),
                entry.version,
                entry.registry_version_id.as_str(),
            )
        })
        .collect::<Vec<_>>();
    let project_scope = Project(project);
    assert_eq!(
        identities,
        [
            (
                "contract",
                project_scope,
                "contract.fixture",
                1,
                "contract-v1"
            ),
            ("role", Global, "role.fixture", 2, "global-role-v2"),
            ("role", Global, "role.fixture", 10, "global-role-v10"),
            ("role", project_scope, "role.fixture", 1, "role-v1"),
            ("skill", project_scope, "skill.fixture", 1, "skill-v1"),
        ]
    );
    let global_digests = entries
        .iter()
        .filter(|entry| entry.scope == Global)
        .map(|entry| entry.content_hash)
        .collect::<Vec<_>>();
    assert_eq!(global_digests, expected_global_digests);

    store
        .execute_in_writer_tx(WriteCriticality::Normal, |tx, _| {
            tx.execute(
                "UPDATE registry_versions SET publication_state='revoked' WHERE registry_version_id='skill-v1'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    let expected = entries
        .into_iter()
        .filter(|entry| entry.registry_version_id.as_str() != "skill-v1")
        .collect::<Vec<_>>();
    assert_eq!(
        store
            .read_workflow_validation_registry_entries(project)
            .unwrap(),
        expected
    );
    fixture.store.shutdown().unwrap();
}

fn publish_registry_homonyms(fixture: &Fixture, actor_id: ActorId) -> [Sha256Digest; 2] {
    let other = create_other_registry_project(fixture, actor_id);
    let other_owner = other.to_string();
    let publish = |scope: (&str, &str), version_id: &str, version: u32, scope_value: Value| {
        workflow_run::publish_scoped_fixture_version(
            fixture,
            OWNER,
            "role",
            scope,
            "role.fixture",
            (version_id, version),
            &json!({
                "schema_version": "unleash.role.v1",
                "role_id": "role.fixture",
                "version": version,
                "scope": scope_value,
            }),
        )
    };
    let global_v10 = publish(
        ("global", "global"),
        "global-role-v10",
        10,
        json!({"kind": "global"}),
    );
    let global_v2 = publish(
        ("global", "global"),
        "global-role-v2",
        2,
        json!({"kind": "global"}),
    );
    publish(
        ("project", &other_owner),
        "other-role-v1",
        1,
        json!({"kind": "project", "owner_id": other}),
    );
    [global_v2, global_v10]
}

fn create_other_registry_project(fixture: &Fixture, actor_id: ActorId) -> ProjectId {
    use unleash_protocol::ReceiptState;
    use unleash_store::{AggregateKind, CommandMutation, CommitCommandRequest};

    let project = ProjectId::from_u128(0x59a0);
    let mut envelope = fixture.envelope(
        0x59a1,
        project.as_uuid(),
        Revision::INITIAL,
        "CreateProject",
    );
    envelope.project_id = Some(project);
    let result = fixture
        .store
        .commit_command(CommitCommandRequest {
            actor_id,
            envelope,
            target_aggregate: AggregateKind::Project,
            operation_id: None,
            receipt_state: ReceiptState::Completed,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::CreateProject {
                project_id: project,
                name: "Other registry project".to_owned(),
                weight: 1,
            },
            events: Vec::new(),
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        })
        .unwrap();
    assert!(matches!(result, CommitOutcome::Committed(_)));
    project
}

#[test]
fn t_f005_run_preparation_rolls_back_the_run_and_its_manifest_together() {
    let directory = local_test_dir("f005-run-plan-c1").unwrap();
    let stopper = Arc::new(InterruptCommit::default());
    let mut config = StoreConfig::new(directory.path());
    config.cutpoints = stopper.clone();
    let (fixture, command, caller) = prepare(config);
    stopper.0.store(true, Ordering::Release);
    assert!(matches!(
        fixture
            .store
            .create_prepared_workflow_run(command.clone(), caller.clone()),
        Err(StoreError::CutpointInjected { .. }),
    ));
    assert_eq!(effects(&fixture.store), (0, 0, 0, 0));
    fixture
        .store
        .create_prepared_workflow_run(command, caller)
        .unwrap();
    assert_eq!(effects(&fixture.store), (1, 6, 1, 0));
    fixture.store.shutdown().unwrap();
}

#[test]
fn t_f005_activation_uses_the_scope_and_contract_pinned_to_its_slot() {
    use unleash_domain::RunState;
    use unleash_protocol::ReceiptState;
    use unleash_store::{AggregateKind, CommandMutation, CommitCommandRequest};

    let directory = local_test_dir("f005-run-plan-activation").unwrap();
    let (fixture, command, caller) = prepare(StoreConfig::new(directory.path()));
    fixture
        .store
        .create_prepared_workflow_run(command, caller.clone())
        .unwrap();

    // The StartRun service has its own acceptance. This test establishes
    // a running run through the existing internal state writer.
    fixture
        .store
        .commit_command(CommitCommandRequest {
            actor_id: caller.actor_id,
            envelope: fixture.envelope(23, RUN.as_uuid(), Revision::new(1), "FixtureTransitionRun"),
            target_aggregate: AggregateKind::WorkflowRun,
            operation_id: None,
            receipt_state: ReceiptState::Completed,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::TransitionWorkflowRun {
                run_id: RUN,
                target_state: RunState::Running,
                ended_at_ms: None,
            },
            events: vec![],
            capacity_reservations: vec![],
            budget_reservations: vec![],
        })
        .unwrap();
    fixture.seed_activation_budget(RUN, 100);

    let (definition, plan_hash): (String, String) = fixture
        .store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT v.content_hash,r.effective_bundle_hash FROM workflow_runs r
             JOIN workflow_versions v ON v.workflow_version_id=r.workflow_version_id
             WHERE r.run_id=?1",
                [RUN.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .unwrap();
    let mut plan = fixture.plan.clone();
    plan.definition_hash = definition.parse().unwrap();
    plan.effective_bundle_hash = plan_hash.parse().unwrap();
    plan.contract_version_id = "contract-v1".to_owned();
    plan.scope_id = "fixture.restricted".to_owned();
    plan.scope_revision = Revision::new(7);

    let activation = |plan: &unleash_store::WorkflowTaskActivationPlan| {
        let mut envelope =
            fixture.envelope(24, RUN.as_uuid(), Revision::new(2), "ActivateWorkflowTask");
        envelope.payload = serde_json::from_value(serde_json::to_value(plan).unwrap()).unwrap();
        envelope
    };
    let mut wrong_scope = plan.clone();
    wrong_scope.scope_revision = Revision::new(8);
    assert!(
        fixture
            .store
            .activate_workflow_task(activation(&wrong_scope))
            .is_err()
    );
    let mut wrong_contract = plan.clone();
    wrong_contract.contract_version_id = "other-contract".to_owned();
    assert!(
        fixture
            .store
            .activate_workflow_task(activation(&wrong_contract))
            .is_err()
    );
    let api = fixture
        .store
        .activate_workflow_task(activation(&plan))
        .unwrap();
    assert_eq!(api.receipt().new_revision, Revision::new(3));
    let task: (String, i64, String, String) = fixture
        .store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
            "SELECT scope_id,scope_revision,contract_version_id,state FROM tasks WHERE run_id=?1",
            [RUN.to_string()], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)),
        )?)
        })
        .unwrap();
    assert_eq!(
        task,
        (
            "fixture.restricted".to_owned(),
            7,
            "contract-v1".to_owned(),
            "ready".to_owned()
        )
    );
    fixture.store.shutdown().unwrap();
}

#[test]
fn t_f005_002_retains_local_failure_without_tasks_after_reopen() {
    use unleash_domain::RequestId;
    use unleash_protocol::EventCausation;

    const CODE: &str = "LOCAL_RULE_FAILED";
    const MESSAGE: &str = "Fixture stopped by its local rule";

    let directory = local_test_dir("f005-local-failure-at-start").unwrap();
    let (fixture, create, caller) = workflow_run::prepare(
        StoreConfig::new(directory.path()),
        ActorId::new(OWNER).unwrap(),
        AgentLevel::N,
        |workflow, scope, project| {
            *scope.pointer_mut("/scopes/implementation").unwrap() = json!({
                "scope_id": project,
                "scope_revision": 1,
            });
            *workflow.get_mut("body").unwrap() = json!({
                "id": "local-fail", "kind": "fail", "code": CODE, "message": MESSAGE,
            });
            *workflow.pointer_mut("/completion/success_when").unwrap() = json!({
                "op": "exists", "path": "/results/local-fail/status",
            });
        },
    );
    let project = create.project_id.unwrap();
    fixture
        .store
        .create_prepared_workflow_run(create, caller.clone())
        .unwrap();
    let prepared = fixture.store.get_run_snapshot(RUN, project, None).unwrap();
    assert_eq!(prepared.value.state, "prepared");
    assert_eq!(prepared.value.revision, 1);
    assert_eq!(prepared.value.workflow_version_id, PUBLISHED);

    let mut start = fixture.envelope(23, RUN.as_uuid(), Revision::new(1), "StartRun");
    let committed = fixture
        .store
        .start_prepared_workflow_run(start.clone(), caller.clone())
        .unwrap();
    assert!(matches!(committed, CommitOutcome::Committed(_)));
    let receipt = committed.receipt();
    assert_eq!(receipt.state, ReceiptState::Completed);
    assert_eq!(receipt.new_revision, Revision::new(2));
    assert_local_failure(&fixture.store, &prepared);

    let events = local_failure_run_events(&fixture.store, prepared.cursor);
    let [started, terminated] = events.as_slice() else {
        panic!("expected start and termination in the run journal, got {events:?}");
    };
    assert_eq!(started.event_type, "RunStarted");
    assert_eq!(terminated.event_type, "RunTerminated");
    assert!(started.sequence < terminated.sequence);
    let cause = EventCausation::from_command_receipt(receipt.receipt_id);
    for event in [started, terminated] {
        assert_eq!(event.stream_id, prepared.cursor.stream_id);
        assert_eq!(event.aggregate_revision, receipt.new_revision);
        assert_eq!(event.causation, cause);
    }
    assert_eq!(
        started.payload.get("definition_hash"),
        Some(&json!(prepared.value.definition_hash)),
    );
    assert_eq!(
        terminated.payload.get("definition_node_id"),
        Some(&json!("local-fail")),
    );
    assert_eq!(terminated.payload.get("code"), Some(&json!(CODE)));
    assert_eq!(terminated.payload.get("message"), Some(&json!(MESSAGE)));

    let store = fixture.store.restart_same_lineage().unwrap();
    assert_local_failure(&store, &prepared);
    assert_eq!(local_failure_run_events(&store, prepared.cursor), events);

    start.request_id = RequestId::from_u128(0x5950);
    let replay = store.start_prepared_workflow_run(start, caller).unwrap();
    assert!(matches!(replay, CommitOutcome::IdempotentReplay(_)));
    assert_eq!(replay.receipt(), receipt);
    assert_local_failure(&store, &prepared);
    assert_eq!(local_failure_run_events(&store, prepared.cursor), events);
    store.shutdown().unwrap();
}

#[test]
fn t_f005_002_model_forbidden_local_failure_uses_no_agent_budget() {
    assert_model_forbidden_local_failure("unleash.workflow.v1.1");
}

#[test]
fn t_f005_002_v12_model_forbidden_local_failure_uses_no_agent_budget() {
    assert_model_forbidden_local_failure("unleash.workflow.v1.2");
}

fn assert_model_forbidden_local_failure(schema_version: &str) {
    let directory = local_test_dir("f005-model-forbidden-local-failure").unwrap();
    let (fixture, create, caller) = workflow_run::prepare(
        StoreConfig::new(directory.path()),
        ActorId::new(OWNER).unwrap(),
        AgentLevel::N,
        |workflow, scope, project| {
            *scope.pointer_mut("/scopes/implementation").unwrap() = json!({
                "scope_id": project,
                "scope_revision": 1,
            });
            let fields = workflow.as_object_mut().unwrap();
            fields.insert("schema_version".to_owned(), json!(schema_version));
            fields.insert("model_policy".to_owned(), json!("forbidden"));
            fields.insert("bindings".to_owned(), json!({}));
            fields.insert(
                "budget".to_owned(),
                json!({
                    "max_duration_seconds": 1,
                    "max_step_activations": 1,
                    "max_llm_calls": 0,
                    "max_output_tokens": 0,
                    "max_cost_microusd": 0,
                    "max_agent_executions": 0,
                    "max_concurrent_action_executions": 0,
                }),
            );
            fields.insert(
                "body".to_owned(),
                json!({
                    "id": "local-fail",
                    "kind": "fail",
                    "code": "LOCAL_RULE_FAILED",
                    "message": "Fixture stopped without an agent",
                }),
            );
            *workflow.pointer_mut("/completion/success_when").unwrap() = json!({
                "op": "exists", "path": "/results/local-fail/status",
            });
        },
    );
    let project = create.project_id.unwrap();
    fixture
        .store
        .create_prepared_workflow_run(create, caller.clone())
        .unwrap();
    let prepared = fixture.store.get_run_snapshot(RUN, project, None).unwrap();
    assert_eq!(prepared.value.state, "prepared");
    assert_eq!(prepared.value.revision, 1);

    let committed = fixture
        .store
        .start_prepared_workflow_run(
            fixture.envelope(23, RUN.as_uuid(), Revision::new(1), "StartRun"),
            caller,
        )
        .unwrap();
    assert!(matches!(committed, CommitOutcome::Committed(_)));
    assert_eq!(committed.receipt().state, ReceiptState::Completed);
    assert_eq!(committed.receipt().new_revision, Revision::new(2));
    assert_local_failure(&fixture.store, &prepared);

    let events = local_failure_run_events(&fixture.store, prepared.cursor);
    assert_eq!(events.len(), 2);
    let started = events.first().unwrap();
    assert_eq!(started.event_type, "RunStarted");
    assert_eq!(started.payload.get("max_step_activations"), Some(&json!(1)));
    let started_at = started
        .payload
        .get("started_at_ms")
        .unwrap()
        .as_i64()
        .unwrap();
    let due_at = started
        .payload
        .get("deadline_at_ms")
        .unwrap()
        .as_i64()
        .unwrap();
    assert_eq!(due_at - started_at, 1_000);
    fixture.store.shutdown().unwrap();
}

fn assert_local_failure(
    store: &UnleashStore,
    prepared: &unleash_store::SnapshotProjection<unleash_store::WorkflowRunProjection>,
) {
    let pinned = &prepared.value;
    let failed = store
        .get_run_snapshot(RUN, pinned.project_id, None)
        .unwrap();
    assert_eq!(failed.value.state, "failed");
    assert_eq!(failed.value.revision, 2);
    assert_eq!(failed.value.workflow_version_id, pinned.workflow_version_id);
    assert_eq!(failed.value.definition_hash, pinned.definition_hash);
    assert_eq!(
        failed.value.effective_bundle_hash,
        pinned.effective_bundle_hash
    );
    assert_eq!(failed.cursor.stream_id, prepared.cursor.stream_id);

    let effects: (i64, bool, i64, i64, i64) = store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT step_activations_used,
                    ended_at_ms IS NOT NULL AND started_at_ms=ended_at_ms,
                    (SELECT count(*) FROM tasks WHERE run_id=?1),
                    (SELECT count(*) FROM invocations WHERE run_id=?1),
                    (SELECT count(*) FROM workflow_timers WHERE run_id=?1)
                 FROM workflow_runs WHERE run_id=?1",
                [RUN.to_string()],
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
    assert_eq!(effects, (1, true, 0, 0, 0));
}

#[expect(
    clippy::panic,
    reason = "An unservable retained cursor must fail the fixture with its journal outcome"
)]
fn local_failure_run_events(
    store: &UnleashStore,
    after: unleash_protocol::EventCursor,
) -> Vec<unleash_protocol::EventEnvelope> {
    let journal = store
        .read_events(after.stream_id, after.sequence, 64, None)
        .unwrap();
    let unleash_store::ReadEventsOutcome::Events { events, .. } = journal else {
        panic!("the same lineage should serve the retained cursor, got {journal:?}");
    };
    events
        .into_iter()
        .filter(|event| event.aggregate_id == RUN.as_uuid())
        .collect()
}

#[test]
fn t_f005_003_choice_waits_for_its_producer() {
    use unleash_domain::{StepId, TaskId};

    let directory = local_test_dir("f005-choice-readiness").unwrap();
    let (fixture, create, caller) = workflow_run::prepare(
        StoreConfig::new(directory.path()),
        ActorId::new(OWNER).unwrap(),
        AgentLevel::N,
        |workflow, scope, project| {
            *scope.pointer_mut("/scopes/implementation").unwrap() = json!({
                "scope_id": project,
                "scope_revision": 1,
            });
            let mut producer = workflow.get_mut("body").unwrap().take();
            *producer.get_mut("max_attempts").unwrap() = json!(1);
            let mut then = producer.clone();
            *then.get_mut("id").unwrap() = json!("finish");
            let mut otherwise = producer.clone();
            *otherwise.get_mut("id").unwrap() = json!("fallback");
            *workflow.get_mut("body").unwrap() = json!({
                "id": "delivery", "kind": "sequence",
                "steps": [producer, {
                    "id": "choose", "kind": "choice",
                    "cases": [{
                        "when": {"op": "exists", "path": "/results/develop/status"},
                        "then": then,
                    }],
                    "otherwise": {
                        "id": "recover", "kind": "sequence", "steps": [otherwise],
                    },
                }],
            });
            *workflow
                .pointer_mut("/budget/max_step_activations")
                .unwrap() = json!(5);
        },
    );
    let project = create.project_id.unwrap();
    fixture
        .store
        .create_prepared_workflow_run(create, caller.clone())
        .unwrap();
    fixture
        .store
        .start_prepared_workflow_run(
            fixture.envelope(23, RUN.as_uuid(), Revision::new(1), "StartRun"),
            caller,
        )
        .unwrap();

    let pinned = fixture
        .store
        .get_run_snapshot(RUN, project, None)
        .unwrap()
        .value;
    assert_eq!(pinned.revision, 2);
    assert_eq!(pinned.workflow_version_id, PUBLISHED);
    let mut plan = fixture.plan.clone();
    plan.definition_hash = pinned.definition_hash;
    plan.effective_bundle_hash = pinned.effective_bundle_hash;
    plan.scope_id = project.to_string();
    plan.scope_revision = Revision::new(1);
    plan.contract_version_id = "contract-v1".to_owned();
    for (number, node, step, task) in [
        (24, "finish", 0x5941, 0x5942),
        (25, "fallback", 0x5943, 0x5944),
    ] {
        plan.definition_node_id = node.to_owned();
        plan.step_id = StepId::from_u128(step);
        plan.task_id = TaskId::from_u128(task);
        let mut request = fixture.envelope(
            number,
            RUN.as_uuid(),
            Revision::new(2),
            "ActivateWorkflowTask",
        );
        request.payload = serde_json::from_value(serde_json::to_value(&plan).unwrap()).unwrap();
        let command = request.command_id;

        let before = choice_activation_state(&fixture.store, command);
        assert_eq!(before.run, (2, 5, 2));
        assert_eq!(
            before
                .tasks
                .iter()
                .map(|(_, node, task, step)| (node.as_str(), task.as_str(), step.as_str()))
                .collect::<Vec<_>>(),
            [("develop", "ready", "ready")],
        );
        assert!(!before.has_receipt);

        let result = fixture.store.activate_workflow_task(request);
        let after = choice_activation_state(&fixture.store, command);
        assert!(
            matches!(&result, Err(StoreError::EvidenceUnavailable(_))),
            "guard awaits a result from develop before {node}. Got {result:?}. Before {before:?}. After {after:?}",
        );
        assert_eq!(after, before);
    }
    fixture.store.shutdown().unwrap();
}

#[derive(Debug, PartialEq, Eq)]
struct ChoiceActivationState {
    run: (i64, i64, i64),
    tasks: Vec<(String, String, String, String)>,
    events: Vec<String>,
    has_receipt: bool,
}

fn choice_activation_state(
    store: &UnleashStore,
    command: unleash_domain::CommandId,
) -> ChoiceActivationState {
    store
        .read_snapshot(|db, _| {
            let run_id = RUN.to_string();
            let run = db.query_row(
                "SELECT revision,max_step_activations,step_activations_used
                 FROM workflow_runs WHERE run_id=?1",
                [&run_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            let tasks = db
                .prepare(
                    "SELECT t.task_id,s.definition_node_id,t.state,s.state
                     FROM tasks t JOIN step_instances s ON s.step_id=t.step_id AND s.run_id=t.run_id
                     WHERE t.run_id=?1 ORDER BY t.task_id",
                )?
                .query_map([&run_id], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })?
                .collect::<Result<_, _>>()?;
            let events = db
                .prepare("SELECT event_id FROM events WHERE aggregate_id=?1 ORDER BY event_id")?
                .query_map([&run_id], |row| row.get(0))?
                .collect::<Result<_, _>>()?;
            let has_receipt = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM command_receipts WHERE command_id=?1 AND aggregate_id=?2)",
                [command.to_string(), run_id],
                |row| row.get(0),
            )?;
            Ok(ChoiceActivationState {
                run,
                tasks,
                events,
                has_receipt,
            })
        })
        .unwrap()
}

#[test]
fn t_f005_004_debits_later_tasks_once_and_refuses_exhaustion_after_reopen() {
    use unleash_domain::{StepId, TaskId};

    let directory = local_test_dir("f005-budget-continuation").unwrap();
    let (fixture, create, caller) = workflow_run::prepare(
        StoreConfig::new(directory.path()),
        ActorId::new(OWNER).unwrap(),
        AgentLevel::N,
        |workflow, scope, project| {
            *scope.pointer_mut("/scopes/implementation").unwrap() = json!({
                "scope_id": project,
                "scope_revision": 1,
            });
            let mut first = workflow.get_mut("body").unwrap().take();
            *first.get_mut("max_attempts").unwrap() = json!(1);
            let mut second = first.clone();
            *second.get_mut("id").unwrap() = json!("second");
            let mut third = first.clone();
            *third.get_mut("id").unwrap() = json!("third");
            *workflow.get_mut("body").unwrap() = json!({
                "id": "delivery", "kind": "sequence", "steps": [first, second, third],
            });
            *workflow
                .pointer_mut("/budget/max_step_activations")
                .unwrap() = json!(3);
        },
    );
    let project = create.project_id.unwrap();
    fixture
        .store
        .create_prepared_workflow_run(create, caller.clone())
        .unwrap();
    fixture
        .store
        .start_prepared_workflow_run(
            fixture.envelope(23, RUN.as_uuid(), Revision::new(1), "StartRun"),
            caller,
        )
        .unwrap();

    let mut plan = fixture.plan.clone();
    (plan.definition_hash, plan.effective_bundle_hash) = fixture
        .store
        .read_snapshot(|db, _| {
            let (definition, bundle): (String, String) = db.query_row(
                "SELECT v.content_hash,r.effective_bundle_hash FROM workflow_runs r
               JOIN workflow_versions v USING(workflow_version_id) WHERE r.run_id=?1",
                [RUN.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            Ok((definition.parse().unwrap(), bundle.parse().unwrap()))
        })
        .unwrap();
    plan.scope_id = project.to_string();
    plan.scope_revision = Revision::new(1);
    plan.contract_version_id = "contract-v1".to_owned();
    plan.definition_node_id = "second".to_owned();
    plan.step_id = StepId::from_u128(0x5933);
    plan.task_id = TaskId::from_u128(0x5934);
    let mut second = fixture.envelope(24, RUN.as_uuid(), Revision::new(2), "ActivateWorkflowTask");
    second.payload = serde_json::from_value(serde_json::to_value(&plan).unwrap()).unwrap();
    let receipt = fixture
        .store
        .activate_workflow_task(second.clone())
        .unwrap();
    assert_eq!(receipt.receipt().new_revision, Revision::new(3));

    let mut third = fixture.envelope(25, RUN.as_uuid(), Revision::new(3), "ActivateWorkflowTask");
    let store = fixture.store.restart_same_lineage().unwrap();
    let replay = store.activate_workflow_task(second).unwrap();
    assert!(matches!(replay, CommitOutcome::IdempotentReplay(_)));
    assert_eq!(receipt.receipt(), replay.receipt());

    plan.daemon_epoch = store.daemon_state().unwrap().daemon_epoch;
    plan.definition_node_id = "third".to_owned();
    plan.step_id = StepId::from_u128(0x5935);
    plan.task_id = TaskId::from_u128(0x5936);
    third.payload = serde_json::from_value(serde_json::to_value(&plan).unwrap()).unwrap();
    assert!(matches!(
        store.activate_workflow_task(third),
        Err(StoreError::WorkflowActivationBudgetExhausted)
    ));
    let state: (i64, i64, i64, i64, i64) = store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT revision,max_step_activations,step_activations_used,
                    (SELECT count(*) FROM tasks WHERE run_id=?1),
                    (SELECT count(*) FROM command_receipts WHERE aggregate_id=?1
                        AND command_type='ActivateWorkflowTask')
             FROM workflow_runs WHERE run_id=?1",
                [RUN.to_string()],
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
    assert_eq!(state, (3, 3, 3, 2, 1));
    store.shutdown().unwrap();
}

#[test]
fn t_f005_004_refuses_activation_with_unknown_budget_after_reopen() {
    let directory = local_test_dir("f005-budget-unknown").unwrap();
    let config = StoreConfig::new(directory.path());
    let actor = ActorId::new(OWNER).unwrap();
    let store = UnleashStore::open(config.clone()).unwrap();
    let fixture = Fixture::on_store(store, OWNER, actor, true);
    let run = fixture.run;
    let plan = fixture.activation(26, 2, &fixture.plan);
    let updated = fixture
        .store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            Ok(tx.execute(
                "UPDATE workflow_runs SET max_step_activations=NULL,step_activations_used=NULL
                 WHERE run_id=?1 AND max_step_activations IS NOT NULL AND step_activations_used=0",
                [run.to_string()],
            )?)
        })
        .unwrap();
    assert_eq!(updated, 1);
    fixture.store.shutdown().unwrap();

    let store = UnleashStore::open(config).unwrap();
    assert_eq!(
        store.daemon_state().unwrap().schema_version,
        unleash_store::CURRENT_SCHEMA_VERSION
    );
    let inspect = || {
        store
            .read_snapshot(|db, _| {
                Ok(db.query_row(
                    "SELECT state,revision,max_step_activations,step_activations_used,
                            (SELECT count(*) FROM tasks WHERE run_id=?1),
                            (SELECT count(*) FROM command_receipts
                             WHERE aggregate_id=?1 AND command_type='ActivateWorkflowTask'),
                            (SELECT count(*) FROM events
                             WHERE aggregate_id=?1 AND event_type='NodeActivated')
                     FROM workflow_runs WHERE run_id=?1",
                    [run.to_string()],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, Option<i64>>(2)?,
                            row.get::<_, Option<i64>>(3)?,
                            row.get::<_, i64>(4)?,
                            row.get::<_, i64>(5)?,
                            row.get::<_, i64>(6)?,
                        ))
                    },
                )?)
            })
            .unwrap()
    };
    let before = inspect();
    assert_eq!(before, ("running".to_owned(), 2, None, None, 0, 0, 0));
    assert!(matches!(
        store.activate_workflow_task(plan),
        Err(StoreError::EvidenceUnavailable(message))
            if message == "workflow activation budget is unavailable for this run"
    ));
    assert_eq!(inspect(), before);
    store.shutdown().unwrap();
}

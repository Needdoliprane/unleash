//! Témoins TDD des gardes F003-C (E1-E5) sur `REQ-AGENT-007` et `REQ-AGENT-008`.

#![expect(
    clippy::unwrap_used,
    reason = "Tests d'intégration isolés sur Store jetable"
)]

#[path = "support/workflow_run.rs"]
mod workflow_run;

use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use serde_json::{Value, json};
use unleash_domain::{
    ActionId, ActorId, AgentLevel, ProjectId, Revision, RunId, Sha256Digest, StepId, TaskId,
    TimestampMs,
};
use unleash_protocol::{CommandEnvelope, ReasonCode, canonicalize_to_vec};
use unleash_store::{
    CallerAuthority, ContractualClosureRequest, CutpointObserver, LateSlotBindingRequest,
    StoreConfig, StoreCutpoint, StoreError, TrustedObservationRecord, UnleashStore,
    WorkflowTaskActivationPlan, WorkerClaimRecord, WriteCriticality,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;
use workflow_run::{Fixture, RUN};

const OWNER_ACTOR: &str = "user:f003-close-guard";

fn required_output_rule() -> Value {
    json!({
        "id": "output-shape",
        "validator": "json_schema",
        "phase": "completion",
        "severity": "required",
        "on_unknown": "block",
        "parameters": {"target": "output"}
    })
}

fn build_skill_doc(
    skill_id: &str,
    version: u32,
    project: ProjectId,
    principal: &str,
    rules: Vec<Value>,
) -> Value {
    json!({
        "schema_version": "unleash.skill.v1",
        "skill_id": skill_id,
        "version": version,
        "scope": {"kind": "project", "owner_id": project},
        "name": "Candidate skill",
        "description": "Skill de test pour liaison tardive.",
        "instructions": "Return a JSON object.",
        "input_schema": {"type": "object"},
        "output_schema": {"type": "object"},
        "requested_capabilities": ["fs.read"],
        "tools": [],
        "resources": [],
        "acl": {"read_scopes": ["project"], "requested_grants": []},
        "evaluation_policy": {"required_checks": ["schema"], "judge_policy": "none"},
        "contract": {"contract_id": "contract.fixture", "version": 1, "rules": rules},
        "provenance": {
            "author": principal,
            "source_uri": null,
            "license": "Apache-2.0",
            "discovery_receipt_id": format!("{skill_id}-v{version}-disc"),
            "derived_from": []
        }
    })
}

fn build_role_doc(
    role_id: &str,
    version: u32,
    project: ProjectId,
    principal: &str,
    (skill_id, skill_version): (&str, u32),
) -> Value {
    let mut role = workflow_run::workflow_task::fixture_role(
        role_id,
        &format!("{role_id}-v{version}-disc"),
        "N",
        project,
        principal,
    );
    let scope = json!({"kind": "project", "owner_id": project});
    let skill_ref = json!({"id": skill_id, "version": skill_version, "scope": scope});
    let obj = role.as_object_mut().unwrap();
    obj.insert("version".to_owned(), json!(version));
    obj.insert("entry_skill".to_owned(), skill_ref.clone());
    obj.insert("skills".to_owned(), json!([skill_ref]));
    obj.insert("requested_capabilities".to_owned(), json!(["fs.read"]));
    role
}

fn publish_registry_doc(
    fixture: &Fixture,
    principal: &str,
    project: ProjectId,
    (kind, entry, version_id, version_num): (&str, &str, &str, u32),
    document: &Value,
) {
    let bytes = canonicalize_to_vec(document).unwrap();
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
                    time.as_i64(),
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
                    time.as_i64(),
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

fn publish_candidate_pair(
    fixture: &Fixture,
    project: ProjectId,
    (skill_entry, skill_vid, skill_ver): (&str, &str, u32),
    (role_entry, role_vid, role_ver): (&str, &str, u32),
    skill_doc: &Value,
) {
    publish_registry_doc(
        fixture,
        OWNER_ACTOR,
        project,
        ("skill", skill_entry, skill_vid, skill_ver),
        skill_doc,
    );
    let role_doc = build_role_doc(
        role_entry,
        role_ver,
        project,
        OWNER_ACTOR,
        (skill_entry, skill_ver),
    );
    publish_registry_doc(
        fixture,
        OWNER_ACTOR,
        project,
        ("role", role_entry, role_vid, role_ver),
        &role_doc,
    );
}

fn publish_valid_v2_candidate(fixture: &Fixture, project: ProjectId) {
    let skill = build_skill_doc(
        "skill.fixture",
        2,
        project,
        OWNER_ACTOR,
        vec![required_output_rule()],
    );
    publish_candidate_pair(
        fixture,
        project,
        ("skill.fixture", "skill-v2", 2),
        ("role.fixture", "role-v2", 2),
        &skill,
    );
}

fn prepare_two_task_fixture(
    config: StoreConfig,
    entry_slot: &str,
) -> (Fixture, CommandEnvelope, CallerAuthority, ProjectId) {
    let entry_slot_owned = entry_slot.to_owned();
    let actor = ActorId::new(OWNER_ACTOR).unwrap();
    let (fixture, create, caller) =
        workflow_run::prepare(config, actor, AgentLevel::N, |workflow, scope, project| {
            *scope.pointer_mut("/scopes/implementation").unwrap() = json!({
                "scope_id": project.to_string(),
                "scope_revision": 1
            });
            *workflow
                .pointer_mut("/budget/max_step_activations")
                .unwrap() = json!(20);
            *workflow
                .pointer_mut("/bindings/future/capability_ceiling")
                .unwrap() = json!(["fs.read"]);
            let mut develop = workflow.get("body").unwrap().clone();
            develop
                .as_object_mut()
                .unwrap()
                .insert("binding".to_owned(), json!(entry_slot_owned));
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
        });
    let project = create.project_id.unwrap();
    (fixture, create, caller, project)
}

fn late_bind_request(
    expected_revision: Revision,
    role_id: &str,
    role_version: u32,
) -> LateSlotBindingRequest {
    LateSlotBindingRequest {
        run_id: RUN,
        expected_revision,
        slot_id: "future".to_owned(),
        role_id: role_id.to_owned(),
        role_version,
        role_scope_kind: None,
        role_scope_owner_id: None,
        actor_id: ActorId::new(OWNER_ACTOR).unwrap(),
    }
}

fn closure_request(
    judgment_id: u128,
    run_id: Option<RunId>,
    snapshot_ref: &str,
    (claim_id, observation_ids): (Uuid, Vec<Uuid>),
    (object_hash, judge_principal_id): (Sha256Digest, &str),
) -> ContractualClosureRequest {
    ContractualClosureRequest {
        judgment_evidence_id: Uuid::from_u128(judgment_id),
        run_id,
        expected_snapshot_ref: snapshot_ref.to_owned(),
        claim_id,
        observation_ids,
        require_observation: true,
        object_hash,
        judge_principal_id: judge_principal_id.to_owned(),
        judged_at_ms: TimestampMs::new(1010),
        schema_version: 1,
    }
}

fn insert_action(
    store: &UnleashStore,
    action_id: ActionId,
    run_id: RunId,
    object: Sha256Digest,
    state: &str,
) {
    let lineage = store.active_authority_generation().unwrap().to_string();
    let state_owned = state.to_owned();
    store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            tx.execute(
                "INSERT INTO actions(
                    action_id, origin_kind, control_principal_id, run_id, action_type,
                    payload_hash, policy_revision, authority_generation, daemon_epoch, fence,
                    state, reconcile_strategy, revision, created_at_ms, updated_at_ms
                 ) VALUES(
                    ?1, 'control_plane', 'verifier-svc', ?2, 'verify',
                    ?3, 0, ?4, 1, 1, ?5, 'observe_then_decide', 1, ?6, ?6
                 )",
                rusqlite::params![
                    action_id.to_string(),
                    run_id.to_string(),
                    object.to_string(),
                    lineage,
                    state_owned,
                    now.as_i64(),
                ],
            )?;
            Ok(())
        })
        .unwrap();
}

fn set_role_publication_state(store: &UnleashStore, version_id: &str, state: &str) {
    let vid = version_id.to_owned();
    let target = state.to_owned();
    store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            tx.execute(
                "UPDATE registry_versions SET publication_state = ?1
                  WHERE registry_version_id = ?2",
                rusqlite::params![target, vid],
            )?;
            Ok(())
        })
        .unwrap();
}

fn run_hashes(store: &UnleashStore, run_id: RunId) -> (Sha256Digest, Sha256Digest) {
    store
        .read_snapshot(|db, _| {
            let (def, bundle): (String, String) = db.query_row(
                "SELECT v.content_hash, r.effective_bundle_hash
                   FROM workflow_runs r
                   JOIN workflow_versions v USING(workflow_version_id)
                  WHERE r.run_id = ?1",
                [run_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            Ok((def.parse().unwrap(), bundle.parse().unwrap()))
        })
        .unwrap()
}

struct RevokeRoleAtC0 {
    db_path: PathBuf,
    armed: AtomicBool,
}

impl CutpointObserver for RevokeRoleAtC0 {
    fn hit(&self, point: StoreCutpoint) -> Result<(), StoreError> {
        if point == StoreCutpoint::C0BeforeCommandTx && self.armed.swap(false, Ordering::AcqRel) {
            let conn = rusqlite::Connection::open(&self.db_path).unwrap();
            conn.busy_timeout(Duration::from_secs(5)).unwrap();
            conn.execute(
                "UPDATE registry_versions SET publication_state = 'revoked'
                  WHERE registry_version_id = 'role-v2'",
                [],
            )
            .unwrap();
        }
        Ok(())
    }
}

fn seed_e1_invalid_candidates(fixture: &Fixture, project: ProjectId) {
    let sneaky_rule = json!({
        "id": "output-shape",
        "validator": "observed_process_exit",
        "phase": "completion",
        "severity": "informational",
        "on_unknown": "block",
        "parameters": {"expected_exit_code": 0}
    });
    let dup_skill = build_skill_doc(
        "skill.dup-rule",
        1,
        project,
        OWNER_ACTOR,
        vec![required_output_rule(), sneaky_rule],
    );
    publish_candidate_pair(
        fixture,
        project,
        ("skill.dup-rule", "skill-dup-v1", 1),
        ("role.dup-rule", "role-dup-v1", 1),
        &dup_skill,
    );

    let mut over_rules = vec![required_output_rule()];
    for idx in 1..=128_u32 {
        over_rules.push(json!({
            "id": format!("extra-{idx}"),
            "validator": "json_schema",
            "phase": "completion",
            "severity": "required",
            "on_unknown": "block",
            "parameters": {"target": "output"}
        }));
    }
    let over_skill = build_skill_doc("skill.over-128", 1, project, OWNER_ACTOR, over_rules);
    publish_candidate_pair(
        fixture,
        project,
        ("skill.over-128", "skill-over-v1", 1),
        ("role.over-128", "role-over-v1", 1),
        &over_skill,
    );

    let mut unknown_skill = build_skill_doc(
        "skill.extra-field",
        1,
        project,
        OWNER_ACTOR,
        vec![required_output_rule()],
    );
    unknown_skill
        .as_object_mut()
        .unwrap()
        .insert("unexpected_field".to_owned(), json!(true));
    publish_candidate_pair(
        fixture,
        project,
        ("skill.extra-field", "skill-extra-v1", 1),
        ("role.extra-field", "role-extra-v1", 1),
        &unknown_skill,
    );

    let mismatch_skill = build_skill_doc(
        "skill.other",
        1,
        project,
        OWNER_ACTOR,
        vec![required_output_rule()],
    );
    publish_candidate_pair(
        fixture,
        project,
        ("skill.mismatched", "skill-mismatch-v1", 1),
        ("role.mismatched", "role-mismatch-v1", 1),
        &mismatch_skill,
    );
}

// T-F003-008 / AC-F003-008 / REQ-AGENT-008 (E1) — Doublon d'id de règle, dépassement 128 règles,
// champ inconnu et identité divergente refusés ; execution_versions épinglées.
#[test]
fn t_f003_008_e1_late_binding_refuses_duplicate_rule_id_over_128_and_pins_execution_versions() {
    let dir = local_test_dir("f003-008-e1").unwrap();
    let (fixture, create, caller, project) =
        prepare_two_task_fixture(StoreConfig::new(dir.path()), "developer");
    fixture
        .store
        .create_prepared_workflow_run(create, caller.clone())
        .unwrap();
    fixture
        .store
        .start_prepared_workflow_run(
            fixture.envelope(101, RUN.as_uuid(), Revision::new(1), "StartRun"),
            caller,
        )
        .unwrap();

    seed_e1_invalid_candidates(&fixture, project);
    for role_id in ["role.dup-rule", "role.over-128", "role.mismatched"] {
        let err = fixture
            .store
            .bind_late_workflow_slot(late_bind_request(Revision::new(2), role_id, 1))
            .unwrap_err();
        assert_eq!(err.reason_code(), Some(ReasonCode::IncompatibleRole));
    }
    assert!(
        fixture
            .store
            .bind_late_workflow_slot(late_bind_request(Revision::new(2), "role.extra-field", 1))
            .is_err()
    );

    publish_valid_v2_candidate(&fixture, project);
    let commit = fixture
        .store
        .bind_late_workflow_slot(late_bind_request(Revision::new(2), "role.fixture", 2))
        .unwrap();
    let bytes = fixture
        .store
        .read_verified_object_bytes(commit.bound_versions_hash)
        .unwrap();
    let bound_doc: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        bound_doc.pointer("/execution_versions/compiler/id"),
        Some(&json!("workflow-compiler"))
    );
    assert_eq!(
        bound_doc.pointer("/execution_versions/evaluator/id"),
        Some(&json!("contract-evaluator"))
    );
    assert_eq!(
        bound_doc.pointer("/execution_versions/validator_catalog/id"),
        Some(&json!("validator-catalog"))
    );
    assert_eq!(
        bound_doc.pointer("/execution_versions/compiler/version"),
        Some(&json!(1))
    );
    fixture.store.shutdown().unwrap();
}

fn assert_cancelling_and_paused_late_binding_refused() {
    let dir_cancel = local_test_dir("f003-008-e2-cancel").unwrap();
    let (fixture, create, caller, project) =
        prepare_two_task_fixture(StoreConfig::new(dir_cancel.path()), "developer");
    fixture
        .store
        .create_prepared_workflow_run(create, caller.clone())
        .unwrap();
    fixture
        .store
        .start_prepared_workflow_run(
            fixture.envelope(112, RUN.as_uuid(), Revision::new(1), "StartRun"),
            caller,
        )
        .unwrap();
    publish_valid_v2_candidate(&fixture, project);
    fixture
        .store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            tx.execute(
                "UPDATE workflow_runs SET state = 'cancelling' WHERE run_id = ?1",
                [RUN.to_string()],
            )?;
            Ok(())
        })
        .unwrap();
    let err = fixture
        .store
        .bind_late_workflow_slot(late_bind_request(Revision::new(2), "role.fixture", 2))
        .unwrap_err();
    assert_eq!(err.reason_code(), Some(ReasonCode::TerminalImmutable));

    let mission_id = fixture.mission;
    fixture
        .store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            tx.execute(
                "UPDATE workflow_runs SET state = 'running' WHERE run_id = ?1",
                [RUN.to_string()],
            )?;
            tx.execute(
                "UPDATE missions SET state = 'paused' WHERE mission_id = ?1",
                [mission_id.to_string()],
            )?;
            Ok(())
        })
        .unwrap();
    let err = fixture
        .store
        .bind_late_workflow_slot(late_bind_request(Revision::new(2), "role.fixture", 2))
        .unwrap_err();
    assert_eq!(err.reason_code(), Some(ReasonCode::TerminalImmutable));
    fixture.store.shutdown().unwrap();
}

// T-F003-008 / AC-F003-008 / REQ-AGENT-008 (E2) — RoleBound et SkillBound inscrits dans l'outbox,
// et liaison tardive refusée en état `cancelling` ou sur mission inactive.
#[test]
fn t_f003_008_e2_late_binding_writes_outbox_and_refuses_cancelling_or_inactive_run() {
    let dir_ok = local_test_dir("f003-008-e2-outbox").unwrap();
    let (fixture, create, caller, project) =
        prepare_two_task_fixture(StoreConfig::new(dir_ok.path()), "developer");
    fixture
        .store
        .create_prepared_workflow_run(create, caller.clone())
        .unwrap();
    fixture
        .store
        .start_prepared_workflow_run(
            fixture.envelope(111, RUN.as_uuid(), Revision::new(1), "StartRun"),
            caller,
        )
        .unwrap();
    publish_valid_v2_candidate(&fixture, project);
    let commit = fixture
        .store
        .bind_late_workflow_slot(late_bind_request(Revision::new(2), "role.fixture", 2))
        .unwrap();
    let skill_event_id = *commit.skill_bound_event_ids.first().unwrap();
    for event_id in [commit.role_bound_event_id, skill_event_id] {
        let rows: Vec<(String, String)> = fixture
            .store
            .read_snapshot(|conn, _| {
                let mut stmt = conn.prepare(
                    "SELECT destination, state FROM outbox
                      WHERE event_id = ?1 ORDER BY destination",
                )?;
                let collected = stmt
                    .query_map([event_id.to_string()], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(collected)
            })
            .unwrap();
        assert_eq!(
            rows,
            vec![
                ("clients".to_owned(), "pending".to_owned()),
                ("harness".to_owned(), "pending".to_owned()),
            ]
        );
    }
    fixture.store.shutdown().unwrap();
    assert_cancelling_and_paused_late_binding_refused();
}

// T-F003-007 / AC-F003-007 / REQ-AGENT-007 (E3) — Un principal `agent` ne peut jamais émettre
// un `judgment` et un producteur de claim ne peut jamais s'auto-certifier.
#[test]
fn t_f003_007_e3_judgment_refuses_agent_principal_and_claim_self_certification() {
    let dir = local_test_dir("f003-007-e3").unwrap();
    let (fixture, create, caller, _project) =
        prepare_two_task_fixture(StoreConfig::new(dir.path()), "developer");
    fixture
        .store
        .create_prepared_workflow_run(create, caller)
        .unwrap();
    let object = fixture
        .retain_object(
            br#"{"result":"ok"}"#,
            "workflow_run",
            &RUN.to_string(),
            "e3_evidence_blob",
        )
        .object_hash;
    for (id, kind, actor) in [
        ("agent-worker", "agent", "agent:e3-worker"),
        ("agent-judge", "agent", "agent:e3-judge"),
        ("user-producer", "user", "user:e3-producer"),
        ("user-reviewer", "user", "user:e3-reviewer"),
        ("verifier-svc", "service", "service:e3-verifier"),
    ] {
        fixture.store.register_principal(id, kind, actor).unwrap();
    }
    let claim_agent = Uuid::from_u128(0xE301);
    let claim_user = Uuid::from_u128(0xE302);
    let obs_id = Uuid::from_u128(0xE303);
    for (id, producer) in [(claim_agent, "agent-worker"), (claim_user, "user-producer")] {
        fixture
            .store
            .record_worker_claim(WorkerClaimRecord {
                evidence_id: id,
                run_id: Some(RUN),
                action_id: None,
                snapshot_ref: "snap:e3".to_owned(),
                object_hash: object,
                producer_id: producer.to_owned(),
                observed_at_ms: TimestampMs::new(1000),
                schema_version: 1,
            })
            .unwrap();
    }
    fixture
        .store
        .record_trusted_observation(TrustedObservationRecord {
            evidence_id: obs_id,
            run_id: Some(RUN),
            action_id: None,
            snapshot_ref: "snap:e3".to_owned(),
            object_hash: object,
            producer_id: "verifier-svc".to_owned(),
            observed_at_ms: TimestampMs::new(1002),
            schema_version: 1,
        })
        .unwrap();

    let err = fixture
        .store
        .record_contractual_closure_judgment(closure_request(
            0xE310,
            Some(RUN),
            "snap:e3",
            (claim_agent, vec![obs_id]),
            (object, "agent-judge"),
        ))
        .unwrap_err();
    assert_eq!(err.reason_code(), Some(ReasonCode::EvidenceUnavailable));

    let err = fixture
        .store
        .record_contractual_closure_judgment(closure_request(
            0xE311,
            Some(RUN),
            "snap:e3",
            (claim_user, vec![obs_id]),
            (object, "user-producer"),
        ))
        .unwrap_err();
    assert_eq!(err.reason_code(), Some(ReasonCode::ContractRejected));

    let accepted = fixture
        .store
        .record_contractual_closure_judgment(closure_request(
            0xE312,
            Some(RUN),
            "snap:e3",
            (claim_user, vec![obs_id]),
            (object, "user-reviewer"),
        ))
        .unwrap();
    assert!(!accepted.replayed);
    fixture.store.shutdown().unwrap();
}

struct E4Records {
    claim_fail: Uuid,
    claim_ok: Uuid,
    claim_clean: Uuid,
    claim_cross: Uuid,
    obs_no_act: Uuid,
    obs_ok_a: Uuid,
    obs_clean_a: Uuid,
    obs_ok_b: Uuid,
}

fn seed_e4_records(
    store: &UnleashStore,
    (run_a, run_b): (RunId, RunId),
    object: Sha256Digest,
) -> E4Records {
    let act_fail = ActionId::from_u128(0xE401);
    let act_ok = ActionId::from_u128(0xE402);
    let act_clean = ActionId::from_u128(0xE403);
    let act_ok_b = ActionId::from_u128(0xE404);
    insert_action(store, act_fail, run_a, object, "observed_failure");
    insert_action(store, act_ok, run_a, object, "observed_success");
    insert_action(store, act_clean, run_a, object, "observed_success");
    insert_action(store, act_ok_b, run_b, object, "observed_success");

    let rec = E4Records {
        claim_fail: Uuid::from_u128(0xE410),
        claim_ok: Uuid::from_u128(0xE411),
        claim_clean: Uuid::from_u128(0xE412),
        claim_cross: Uuid::from_u128(0xE413),
        obs_no_act: Uuid::from_u128(0xE420),
        obs_ok_a: Uuid::from_u128(0xE421),
        obs_clean_a: Uuid::from_u128(0xE422),
        obs_ok_b: Uuid::from_u128(0xE423),
    };
    for (id, aid) in [
        (rec.claim_fail, Some(act_fail)),
        (rec.claim_ok, Some(act_ok)),
        (rec.claim_clean, Some(act_clean)),
        (rec.claim_cross, None),
    ] {
        store
            .record_worker_claim(WorkerClaimRecord {
                evidence_id: id,
                run_id: Some(run_a),
                action_id: aid,
                snapshot_ref: "snap:e4".to_owned(),
                object_hash: object,
                producer_id: "worker-agent".to_owned(),
                observed_at_ms: TimestampMs::new(1000),
                schema_version: 1,
            })
            .unwrap();
    }
    for (id, run, aid, snap) in [
        (rec.obs_no_act, run_a, None, "snap:e4"),
        (rec.obs_ok_a, run_a, Some(act_ok), "snap:e4"),
        (rec.obs_clean_a, run_a, Some(act_clean), "snap:e4"),
        (rec.obs_ok_b, run_b, Some(act_ok_b), "snap:e4"),
        (Uuid::from_u128(0xE424), run_a, Some(act_ok), "snap:other"),
    ] {
        store
            .record_trusted_observation(TrustedObservationRecord {
                evidence_id: id,
                run_id: Some(run),
                action_id: aid,
                snapshot_ref: snap.to_owned(),
                object_hash: object,
                producer_id: "verifier-svc".to_owned(),
                observed_at_ms: TimestampMs::new(1005),
                schema_version: 1,
            })
            .unwrap();
    }
    rec
}

fn assert_e4_strict_replay(
    store: &UnleashStore,
    run_a: RunId,
    object: Sha256Digest,
    rec: &E4Records,
) {
    let base_req = closure_request(
        0xE434,
        Some(run_a),
        "snap:e4",
        (rec.claim_clean, vec![rec.obs_clean_a]),
        (object, "judge-sys"),
    );
    let first = store
        .record_contractual_closure_judgment(base_req.clone())
        .unwrap();
    assert!(!first.replayed);
    let exact_replay = store
        .record_contractual_closure_judgment(base_req.clone())
        .unwrap();
    assert!(exact_replay.replayed);

    for divergent in [
        ContractualClosureRequest {
            claim_id: rec.claim_cross,
            ..base_req.clone()
        },
        ContractualClosureRequest {
            observation_ids: vec![rec.obs_clean_a, rec.obs_no_act],
            ..base_req.clone()
        },
        ContractualClosureRequest {
            require_observation: false,
            ..base_req
        },
    ] {
        let err = store
            .record_contractual_closure_judgment(divergent)
            .unwrap_err();
        assert_eq!(err.reason_code(), Some(ReasonCode::ContractRejected));
    }
}

// T-F003-007 / AC-F003-007 / REQ-AGENT-007 (E4) — Vérification de `claim.action_id`, détection
// d'observation contradictoire omise, étanchéité inter-runs avec `run_id: None` et rejeu strict.
#[test]
fn t_f003_007_e4_judgment_enforces_claim_action_cross_run_and_strict_replay() {
    let dir = local_test_dir("f003-007-e4").unwrap();
    let (fixture, create, caller, _project) =
        prepare_two_task_fixture(StoreConfig::new(dir.path()), "developer");
    fixture
        .store
        .create_prepared_workflow_run(create, caller)
        .unwrap();
    let run_a = fixture.run;
    let object = fixture
        .retain_object(
            br#"{"suite":"e4"}"#,
            "workflow_run",
            &run_a.to_string(),
            "e4_evidence_blob",
        )
        .object_hash;
    for (id, kind, actor) in [
        ("worker-agent", "agent", "agent:e4-worker"),
        ("verifier-svc", "service", "service:e4-verifier"),
        ("judge-sys", "system", "system:e4-judge"),
    ] {
        fixture.store.register_principal(id, kind, actor).unwrap();
    }
    let rec = seed_e4_records(&fixture.store, (run_a, RUN), object);

    for (jid, req_run, claim_id, obs_ids, expected) in [
        (
            0xE430_u128,
            Some(run_a),
            rec.claim_fail,
            vec![rec.obs_clean_a],
            ReasonCode::ClaimContradicted,
        ),
        (
            0xE431,
            Some(run_a),
            rec.claim_clean,
            vec![rec.obs_no_act],
            ReasonCode::EvidenceUnavailable,
        ),
        (
            0xE432,
            Some(run_a),
            rec.claim_ok,
            vec![rec.obs_ok_a],
            ReasonCode::EvidenceSnapshotMismatch,
        ),
        (
            0xE433,
            None,
            rec.claim_cross,
            vec![rec.obs_ok_b],
            ReasonCode::EvidenceSnapshotMismatch,
        ),
    ] {
        let err = fixture
            .store
            .record_contractual_closure_judgment(closure_request(
                jid,
                req_run,
                "snap:e4",
                (claim_id, obs_ids),
                (object, "judge-sys"),
            ))
            .unwrap_err();
        assert_eq!(err.reason_code(), Some(expected));
    }
    assert_e4_strict_replay(&fixture.store, run_a, object, &rec);
    fixture.store.shutdown().unwrap();
}

fn assert_review_activation_revalidates(fixture: &Fixture, project: ProjectId) {
    let (definition_hash, effective_bundle_hash) = run_hashes(&fixture.store, RUN);
    let review_plan = WorkflowTaskActivationPlan {
        daemon_epoch: fixture.store.daemon_state().unwrap().daemon_epoch,
        definition_hash,
        effective_bundle_hash,
        definition_node_id: "review".to_owned(),
        iteration_id: None,
        step_attempt: 1,
        step_id: StepId::from_u128(0xE501),
        task_id: TaskId::from_u128(0xE502),
        contract_version_id: "contract-v1".to_owned(),
        scope_id: project.to_string(),
        scope_revision: Revision::new(1),
    };
    let payload: serde_json::Map<String, Value> =
        serde_json::from_value(serde_json::to_value(&review_plan).unwrap()).unwrap();

    set_role_publication_state(&fixture.store, "role-v2", "revoked");
    let mut blocked_act =
        fixture.envelope(124, RUN.as_uuid(), Revision::new(3), "ActivateWorkflowTask");
    blocked_act.payload = payload.clone();
    assert!(matches!(
        fixture.store.activate_workflow_task(blocked_act),
        Err(StoreError::EvidenceUnavailable(_))
    ));

    set_role_publication_state(&fixture.store, "role-v2", "published");
    let mut allowed_act =
        fixture.envelope(125, RUN.as_uuid(), Revision::new(3), "ActivateWorkflowTask");
    allowed_act.payload = payload;
    let activated = fixture.store.activate_workflow_task(allowed_act).unwrap();
    assert_eq!(activated.receipt().new_revision, Revision::new(4));
}

// T-F003-008 / AC-F003-008 / REQ-AGENT-008 (E5) — `GetRun` projette le slot `late` lié,
// `StartRun` résout une tâche d'entrée sur slot `late` et revalide en transaction écrivain,
// et `activate_tx` refuse une révocation sans incrément de révision du run.
#[test]
fn t_f003_008_e5_late_slot_projects_in_get_run_starts_entry_and_revalidates_in_writer_tx() {
    let dir = local_test_dir("f003-008-e5").unwrap();
    let mut config = StoreConfig::new(dir.path());
    let revoke_at_c0 = Arc::new(RevokeRoleAtC0 {
        db_path: config.db_path.clone(),
        armed: AtomicBool::new(false),
    });
    config.cutpoints = revoke_at_c0.clone();

    let (fixture, create, caller, project) = prepare_two_task_fixture(config, "future");
    fixture
        .store
        .create_prepared_workflow_run(create, caller.clone())
        .unwrap();

    let before = fixture
        .store
        .get_run_snapshot(RUN, project, None)
        .unwrap()
        .value
        .plan
        .unwrap();
    assert_eq!(
        before.pointer("/bindings/future/state"),
        Some(&json!("unbound"))
    );
    assert!(matches!(
        fixture.store.start_prepared_workflow_run(
            fixture.envelope(121, RUN.as_uuid(), Revision::new(1), "StartRun"),
            caller.clone(),
        ),
        Err(StoreError::EvidenceUnavailable(_))
    ));

    publish_valid_v2_candidate(&fixture, project);
    let commit = fixture
        .store
        .bind_late_workflow_slot(late_bind_request(Revision::new(1), "role.fixture", 2))
        .unwrap();
    assert_eq!(commit.run_revision, Revision::new(2));
    let after = fixture
        .store
        .get_run_snapshot(RUN, project, None)
        .unwrap()
        .value
        .plan
        .unwrap();
    assert_eq!(
        after.pointer("/bindings/future/state"),
        Some(&json!("bound"))
    );
    assert_eq!(
        after.pointer("/bindings/future/role/registry_version_id"),
        Some(&json!("role-v2"))
    );
    assert_eq!(
        after.pointer("/bindings/future/execution_versions/compiler/id"),
        Some(&json!("workflow-compiler"))
    );

    revoke_at_c0.armed.store(true, Ordering::Release);
    assert!(matches!(
        fixture.store.start_prepared_workflow_run(
            fixture.envelope(122, RUN.as_uuid(), Revision::new(2), "StartRun"),
            caller.clone(),
        ),
        Err(StoreError::EvidenceUnavailable(_))
    ));
    let still_prepared: (String, i64) = fixture
        .store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT r.state, (SELECT count(*) FROM tasks WHERE run_id = ?1)
                   FROM workflow_runs r WHERE r.run_id = ?1",
                [RUN.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .unwrap();
    assert_eq!(still_prepared, ("prepared".to_owned(), 0));

    set_role_publication_state(&fixture.store, "role-v2", "published");
    let started = fixture
        .store
        .start_prepared_workflow_run(
            fixture.envelope(123, RUN.as_uuid(), Revision::new(2), "StartRun"),
            caller,
        )
        .unwrap();
    assert_eq!(started.receipt().new_revision, Revision::new(3));
    assert_review_activation_revalidates(&fixture, project);
    fixture.store.shutdown().unwrap();
}

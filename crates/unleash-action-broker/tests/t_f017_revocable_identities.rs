// SPDX-License-Identifier: Apache-2.0
// REQ-SEC-007 / REQ-SEC-009 / EXT-GUARD Lot 1
//! Tests TDD des 7 catégories d'identités révocables (`agent`, `invocation`, `replay_worker`,
//! `principal`, `role_version`, `skill_version`, `control_plane`), de leur projection complète dans
//! `GuardEvaluateRequest` et du refus immédiat `SUBJECT_REVOKED` après révocation sur action réelle.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use unleash_action_broker::{
    ActionBroker, ActionIntent, ActionProvenance, ActionState, ActionSubject, AuthorityLayer,
    AuthorizationOutcome, BrokerConfig, CallerIdentity, ConfigureGuardCommand, EffectsClass,
    GuardMode, IsolationMode, IsolationRequirements, LocalAuthorityFallbackPolicy,
    NormalizedResourceRef, RevokeSubjectCommand, RoleVersionRef, ScopeKind, SkillVersionRef,
    SubjectKind, TypedSubjectRef, compute_effective_authority,
};
use unleash_domain::{
    ActorId, AgentId, AttemptId, AuthorityGeneration, DaemonEpoch, DataLocality, Fence,
    IdGeneratorPort, InvocationId, LineageFence, MissionId, ModelPolicy, ProjectId,
    ReconcileStrategy, ReplayWorkerId, Revision, TimestampMs,
};
use unleash_protocol::ReasonCode;
use unleash_testkit::{
    BrokerExecutionSpy, DeterministicGuardDouble, DeterministicIdGenerator, ManualClock,
    ManualClockTimer, SecretResolutionSpy, TestIsolationProbe, local_test_dir,
};

fn test_fence() -> LineageFence {
    LineageFence::new(
        AuthorityGeneration::from_u128(101),
        DaemonEpoch::INITIAL,
        Fence::new(1),
    )
}

fn project_authority(
    project_id: ProjectId,
    root: PathBuf,
) -> unleash_action_broker::EffectiveAuthority {
    compute_effective_authority(
        Some(project_id),
        Revision::INITIAL,
        Revision::new(1),
        &[AuthorityLayer {
            layer_name: String::from("project"),
            allowed_effects: Some(BTreeSet::from([EffectsClass::LocalWrite])),
            denied_effects: BTreeSet::new(),
            allowed_verbs: Some(BTreeSet::from([String::from("fs.write")])),
            denied_verbs: BTreeSet::new(),
            allowed_roots: Some(vec![root]),
            allowed_network_hosts: None,
            allowed_secret_refs: Some(BTreeSet::new()),
            model_policy: ModelPolicy::Forbidden,
            data_locality: DataLocality::LocalOnly,
            isolation_mode: IsolationMode::Standard,
            require_action_isolation: false,
            max_scope_kind: ScopeKind::Project,
            allow_delegation: false,
            allow_cross_repository: false,
        }],
    )
}

fn inv_subject(
    actor: &str,
    cause: &str,
    inv: u128,
    att: u128,
    agent: u128,
    mission: Option<MissionId>,
    role: Option<RoleVersionRef>,
) -> ActionSubject {
    ActionSubject::new_invocation(
        ActorId::new(actor).unwrap(),
        String::from(cause),
        InvocationId::from_u128(inv),
        AttemptId::from_u128(att),
        Some(AgentId::from_u128(agent)),
        mission,
        role,
    )
    .unwrap()
}

fn build_seven_revocable_cases() -> Vec<(&'static str, ActionSubject, TypedSubjectRef)> {
    let cat_agent = AgentId::from_u128(201);
    let cat_inv = InvocationId::from_u128(202);
    let cat_rw = ReplayWorkerId::from_u128(205);
    let cat_role = RoleVersionRef {
        role_id: String::from("reviewer"),
        version: 3,
    };
    let cat_skill = SkillVersionRef {
        skill_id: String::from("patch_writer"),
        version: 7,
    };

    vec![
        (
            "agent",
            inv_subject(
                "user-agent",
                "inv:agent",
                301,
                302,
                201,
                Some(MissionId::from_u128(204)),
                None,
            ),
            TypedSubjectRef::Agent(cat_agent),
        ),
        (
            "invocation",
            inv_subject("user-inv", "inv:direct", 202, 203, 303, None, None),
            TypedSubjectRef::Invocation(cat_inv),
        ),
        (
            "replay_worker",
            ActionSubject::new_replay(
                ActorId::new("replay-runner").unwrap(),
                String::from("replay:step-1"),
                cat_rw,
            )
            .unwrap(),
            TypedSubjectRef::ReplayWorker(cat_rw),
        ),
        (
            "principal",
            ActionSubject::new_control_plane(
                ActorId::new("user-principal").unwrap(),
                String::from("receipt:0193a8c0-0001-7000-8000-000000000111"),
            )
            .unwrap(),
            TypedSubjectRef::Principal(ActorId::new("user-principal").unwrap()),
        ),
        (
            "role_version",
            inv_subject(
                "user-role",
                "inv:role",
                304,
                305,
                306,
                None,
                Some(cat_role.clone()),
            ),
            TypedSubjectRef::RoleVersion(cat_role),
        ),
        (
            "skill_version",
            inv_subject("user-skill", "inv:skill", 307, 308, 309, None, None)
                .with_skill_version(cat_skill.clone())
                .unwrap(),
            TypedSubjectRef::SkillVersion(cat_skill),
        ),
        (
            "control_plane",
            ActionSubject::new_control_plane(
                ActorId::new("daemon-cp").unwrap(),
                String::from("control_plane:scheduler-01"),
            )
            .unwrap(),
            TypedSubjectRef::ControlPlane(String::from("scheduler-01")),
        ),
    ]
}

fn assert_snapshot_matches(
    req: &unleash_action_broker::GuardEvaluateRequest,
    subject: &ActionSubject,
) {
    assert_eq!(req.subject.kind, subject.kind());
    assert_eq!(req.subject.principal_id, *subject.principal_id());
    assert_eq!(req.subject.cause_ref, subject.cause_ref());
    assert_eq!(req.subject.invocation_id, subject.invocation_id());
    assert_eq!(req.subject.attempt_id, subject.attempt_id());
    assert_eq!(req.subject.replay_worker_id, subject.replay_worker_id());
    assert_eq!(req.subject.agent_id, subject.agent_id());
    assert_eq!(req.subject.role_version.as_ref(), subject.role_version());
    assert_eq!(req.subject.skill_version.as_ref(), subject.skill_version());
    assert_eq!(req.subject.mission_id, subject.mission_id());
    if subject.kind() != SubjectKind::Invocation {
        assert_eq!(req.subject.invocation_id, None);
        assert_eq!(req.subject.attempt_id, None);
        assert_eq!(req.subject.agent_id, None);
    }
    if subject.kind() != SubjectKind::Replay {
        assert_eq!(req.subject.replay_worker_id, None);
    }
}

#[tokio::test]
async fn t_lot1_all_seven_revocable_categories_propagate_and_deny_after_revocation() {
    let clock = Arc::new(ManualClock::new(1_767_225_600_000));
    let ids = Arc::new(DeterministicIdGenerator::new(10_101));
    let dir = local_test_dir("lot1-7-categories").unwrap();
    let root = dir.path().to_path_buf();
    let project_id = ProjectId::from_u128(101);
    let authority = project_authority(project_id, root.clone());
    let spy = Arc::new(BrokerExecutionSpy::new());
    let secret_spy = Arc::new(SecretResolutionSpy::in_memory());

    let broker = ActionBroker::new_for_test_memory(
        clock.clone(),
        clock.clone(),
        Arc::new(ManualClockTimer::new(clock.as_ref().clone())),
        ids.clone(),
        Arc::new(TestIsolationProbe::standard_available()),
        spy.clone(),
        Arc::new(LocalAuthorityFallbackPolicy::default()),
        BrokerConfig::for_test(test_fence()),
    );
    let guard = Arc::new(DeterministicGuardDouble::allowing_unconditional(
        clock.clone(),
    ));
    let admin = CallerIdentity::admin(ActorId::new("uid:501").unwrap());
    broker
        .configure_guard(
            &admin,
            ConfigureGuardCommand {
                endpoint: Some(String::from("https://guard.internal:8443")),
                guard_mode: Some(GuardMode::GuardRequired),
                ..ConfigureGuardCommand::default()
            },
            Some(guard.clone()),
        )
        .await
        .unwrap();

    let make_intent = |subject: ActionSubject, tag: &str| ActionIntent {
        action_id: ids.new_action_id(),
        subject,
        project_id: Some(project_id),
        verb: String::from("fs.write"),
        resource_refs: vec![NormalizedResourceRef::Path(root.join(format!("{tag}.txt")))],
        payload_digest: ActionIntent::compute_payload_digest(&serde_json::json!({ "tag": tag }))
            .unwrap(),
        reconcile_strategy: ReconcileStrategy::LocalCompareAndSet,
        effects_class: EffectsClass::LocalWrite,
        scope_revision: Revision::new(1),
        policy_revision: Revision::INITIAL,
        lineage_fence: test_fence(),
        action_deadline: TimestampMs::new(clock.utc_ms() + 60_000),
        isolation_requirements: IsolationRequirements::from_authority(&authority),
        secret_refs: Vec::new(),
        provenance: ActionProvenance::EngineInternal,
    };

    for (idx, (label, subject, revoke_target)) in
        build_seven_revocable_cases().into_iter().enumerate()
    {
        let intent_ok = make_intent(subject.clone(), &format!("{label}-before"));
        let out = broker
            .authorize_action(intent_ok, &authority)
            .await
            .unwrap();
        assert!(matches!(out, AuthorizationOutcome::Authorized(_)));

        let recorded = guard.recorded_evaluate_requests();
        assert_snapshot_matches(recorded.last().unwrap(), &subject);

        let receipt = broker
            .revoke_subject(
                &admin,
                RevokeSubjectCommand {
                    subject: revoke_target.clone(),
                    project_id: Some(project_id),
                    expected_revision: Revision::INITIAL,
                    reason: format!("revoke category {label}"),
                },
            )
            .await
            .unwrap();
        assert_eq!(receipt.subject, revoke_target);

        let calls_before_denied = guard.evaluate_call_count();
        let intent_revoked = make_intent(subject, &format!("{label}-after"));
        let denied_id = intent_revoked.action_id;
        let err = broker
            .authorize_action(intent_revoked, &authority)
            .await
            .unwrap_err();
        assert_eq!(
            err.to_ipc_error(None).reason_code,
            Some(ReasonCode::SubjectRevoked),
            "category {label} (case {idx}) must fail with SUBJECT_REVOKED"
        );
        assert_eq!(broker.action_state(denied_id), Some(ActionState::Denied));
        assert_eq!(guard.evaluate_call_count(), calls_before_denied);
    }

    spy.assert_zero_dispatches();
    secret_spy.assert_zero_secret_resolutions();
}

#[test]
fn t_lot1_action_subject_json_omits_none_skill_version_and_roundtrips_some() {
    let cp = ActionSubject::new_control_plane(
        ActorId::new("uid:501").unwrap(),
        String::from("receipt:0193a8c0-0001-7000-8000-000000000111"),
    )
    .unwrap();
    let cp_json = serde_json::to_value(&cp).unwrap();
    assert!(
        cp_json.get("skill_version").is_none(),
        "skill_version=None doit être omis du manifeste JSON pour la parité store: {cp_json}"
    );
    let cp_roundtrip: ActionSubject = serde_json::from_value(cp_json).unwrap();
    assert_eq!(cp_roundtrip, cp);

    let inv_with_skill = inv_subject("user-skill", "inv:skill", 307, 308, 309, None, None)
        .with_skill_version(SkillVersionRef {
            skill_id: String::from("patch_writer"),
            version: 7,
        })
        .unwrap();
    let inv_json = serde_json::to_value(&inv_with_skill).unwrap();
    assert_eq!(
        inv_json.get("skill_version"),
        Some(&serde_json::json!({ "skill_id": "patch_writer", "version": 7 }))
    );
    let inv_roundtrip: ActionSubject = serde_json::from_value(inv_json).unwrap();
    assert_eq!(inv_roundtrip, inv_with_skill);
}

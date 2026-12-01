//! Suite d'intégration Wave 2D — `unleash-store` :
//! - F004 Conversations / Goals / Missions / Agents (14 opérations)
//! - F004/F017 Décisions métier append-only (5 opérations)
//! - F004/Q-20 Préparation guidée et catalogue de 6 templates (8 opérations)
//! - F016 Rapports scellés, exports CAS, activité, preuves et événements (9 opérations)
//! - F007 Studio Skills & Rôles, validation, évaluation, diff et usages (22 opérations)

use std::error::Error;

use rusqlite::params;
use serde_json::json;
use unleash_domain::{
    ActionId, ActorId, AgentId, AuthorityGeneration, CommandId, DiscoveryReceiptId, DraftId,
    GoalId, InvocationId, MissionId, ProjectId, RequestId, Revision, RunId, Sequence, Sha256Digest,
    TimestampMs,
};
use unleash_protocol::{ErrorCode, ReasonCode};
use unleash_store::conversations::{
    CompletionPolicy, ConversationSubjectKind, GetConversationQuery, GoalStatePatch,
    InterruptionTarget, ListAgentsQuery, ListConversationsQuery, ListGoalsQuery, ListMissionsQuery,
    MessageAttachment, MessageAudience, ReassignmentDrainPolicy, RequestAgentReassignmentRequest,
    RequestInterruptionRequest, ReviseGoalRequest, ReviseMissionRequest, SearchConversationsQuery,
    SendHumanMessageRequest,
};
use unleash_store::decisions::{
    ClosureVerdict, DeclassificationVerdict, DomainDecisionKind, ListDecisionsQuery,
    RecordDeclassificationDecisionRequest, RecordGoalDecisionRequest, RecordMissionDecisionRequest,
};
use unleash_store::guided_setup::{
    ApplyGuidedSetupRequest, CreateGuidedSetupDraftRequest, GuidedModelPolicy, GuidedSetupDocument,
    GuidedValidationStatus, ListGuidedTemplatesQuery, SaveGuidedSetupDraftRequest,
    ValidateGuidedSetupRequest,
};
use unleash_store::registry_studio::{
    ChangeVersionStateRequest, CreateRegistryDraftRequest, GetRegistryVersionQuery,
    PublicationState, PublishRegistryVersionRequest, RegistryBundleDocument, RegistryScopeKind,
    RequestSkillEvaluationRequest, SaveRegistryDraftRequest, SearchRegistryQuery, StudioEntryKind,
    ValidateRegistryDraftRequest,
};
use unleash_store::reports::{
    ActivitySnapshotQuery, CreateReportSnapshotRequest, EvidenceKind, ExportBundleRequest,
    ExportBundleTarget, ExportReportRequest, ListReportsQuery, REPORT_BOUNDARY_CURRENT_SNAPSHOT,
    ReadEvidenceQuery, ReportFormat, SearchEventsQuery,
};
use unleash_store::{
    ContractualClosureRequest, PrepareObjectRequest, PublishObjectReferenceRequest,
    ReceiptInspectionOutcome, StoreConfig, StoreError, TrustedObservationRecord, UnleashStore,
    WorkerClaimRecord, WriteCriticality,
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

struct TestEnv {
    _dir: tempfile::TempDir,
    store: UnleashStore,
    auth: AuthorityGeneration,
    actor: ActorId,
    user_principal: String,
    service_principal: String,
    agent_principal: String,
}

fn open_test_env() -> Result<TestEnv, Box<dyn Error>> {
    let dir = local_test_dir("m5s2d")?;
    let cfg = StoreConfig::new(dir.path());
    let store = UnleashStore::open(cfg)?;
    let daemon = store.daemon_state()?;
    let user_principal = "principal-human-1".to_owned();
    let service_principal = "principal-service-1".to_owned();
    let agent_principal = "principal-agent-1".to_owned();

    let u_p = user_principal.clone();
    let s_p = service_principal.clone();
    let a_p = agent_principal.clone();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        tx.execute(
            "INSERT INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
             VALUES(?1, 'user', 'actor-human-1', 'active', ?2)",
            params![u_p, now.as_i64()],
        )?;
        tx.execute(
            "INSERT INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
             VALUES(?1, 'service', 'actor-service-1', 'active', ?2)",
            params![s_p, now.as_i64()],
        )?;
        tx.execute(
            "INSERT INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
             VALUES(?1, 'agent', 'actor-agent-1', 'active', ?2)",
            params![a_p, now.as_i64()],
        )?;
        Ok(())
    })?;

    Ok(TestEnv {
        _dir: dir,
        store,
        auth: daemon.authority_generation,
        actor: ActorId::new("actor-human-1")?,
        user_principal,
        service_principal,
        agent_principal,
    })
}

fn seed_project_goal_mission_agents(
    env: &TestEnv,
) -> Result<(ProjectId, GoalId, MissionId, AgentId, AgentId, AgentId), Box<dyn Error>> {
    let project_id = ProjectId::from_uuid(Uuid::from_u128(0x1001));
    let goal_id = GoalId::from_uuid(Uuid::from_u128(0x1002));
    let mission_id = MissionId::from_uuid(Uuid::from_u128(0x1003));
    let n2_agent = AgentId::from_uuid(Uuid::from_u128(0x1004));
    let n1_agent = AgentId::from_uuid(Uuid::from_u128(0x1005));
    let n0_agent = AgentId::from_uuid(Uuid::from_u128(0x1006));
    let user_p = env.user_principal.clone();

    env.store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            tx.execute(
                "INSERT INTO projects(project_id, name, weight, state, revision, created_at_ms, updated_at_ms)
                 VALUES(?1, 'Projet Alpha', 1, 'active', 1, ?2, ?2)",
                params![project_id.to_string(), now.as_i64()],
            )?;
            tx.execute(
                "INSERT INTO agents(agent_id, level, organization_parent_id, created_by_agent_id, project_id, state, revision)
                 VALUES(?1, 'N+2', NULL, NULL, ?2, 'active', 1)",
                params![n2_agent.to_string(), project_id.to_string()],
            )?;
            tx.execute(
                "INSERT INTO agents(agent_id, level, organization_parent_id, created_by_agent_id, project_id, state, revision)
                 VALUES(?1, 'N+1', ?2, ?2, ?3, 'active', 1)",
                params![
                    n1_agent.to_string(),
                    n2_agent.to_string(),
                    project_id.to_string()
                ],
            )?;
            tx.execute(
                "INSERT INTO agents(agent_id, level, organization_parent_id, created_by_agent_id, project_id, state, revision)
                 VALUES(?1, 'N', ?2, ?3, ?4, 'active', 1)",
                params![
                    n0_agent.to_string(),
                    n1_agent.to_string(),
                    n1_agent.to_string(),
                    project_id.to_string()
                ],
            )?;
            tx.execute(
                "INSERT INTO sessions(session_id, agent_id, head_manifest_id, revision, state, created_at_ms)
                 VALUES(?1, ?2, NULL, 1, 'open', ?3)",
                params![
                    Uuid::from_u128(0x1007).to_string(),
                    n1_agent.to_string(),
                    now.as_i64()
                ],
            )?;
            tx.execute(
                "INSERT INTO goals(goal_id, project_id, owner_kind, owner_user_id, owner_agent_id, owner_epoch, completion_policy, state, definition_ref, revision, created_at_ms)
                 VALUES(?1, ?2, 'user', ?3, NULL, 0, 'human', 'active', 'goal:def:v1', 1, ?4)",
                params![
                    goal_id.to_string(),
                    project_id.to_string(),
                    user_p,
                    now.as_i64()
                ],
            )?;
            tx.execute(
                "INSERT INTO missions(mission_id, goal_id, project_id, owner_kind, owner_user_id, owner_agent_id, completion_policy, leader_agent_id, worktree_id, state, revision)
                 VALUES(?1, ?2, ?3, 'user', ?4, NULL, 'human', ?5, NULL, 'active', 1)",
                params![
                    mission_id.to_string(),
                    goal_id.to_string(),
                    project_id.to_string(),
                    user_p,
                    n1_agent.to_string()
                ],
            )?;
            Ok(())
        })?;

    Ok((
        project_id, goal_id, mission_id, n2_agent, n1_agent, n0_agent,
    ))
}

fn seed_discovery_receipt(
    env: &TestEnv,
    id_u128: u128,
) -> Result<DiscoveryReceiptId, Box<dyn Error>> {
    let disc_id = DiscoveryReceiptId::from_uuid(Uuid::from_u128(id_u128));
    let auth = env.auth;
    env.store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            tx.execute(
                "INSERT INTO discovery_receipts(discovery_receipt_id, authority_generation, decision, content_hash, created_at_ms)
                 VALUES(?1, ?2, 'create', ?3, ?4)",
                params![
                    disc_id.to_string(),
                    auth.to_string(),
                    Sha256Digest::from_bytes(b"discovery-receipt").as_prefixed_str(),
                    now.as_i64()
                ],
            )?;
            Ok(())
        })?;
    Ok(disc_id)
}

fn publish_cas_fixture(store: &UnleashStore, bytes: &[u8]) -> Result<Sha256Digest, Box<dyn Error>> {
    let hash = Sha256Digest::from_bytes(bytes);
    let handle = store.prepare_object(PrepareObjectRequest {
        object_hash: hash,
        byte_length: u64::try_from(bytes.len())?,
        media_type: "application/json".to_owned(),
        owner_kind: "evidence".to_owned(),
        owner_id: "fixture-owner".to_owned(),
    })?;
    store.write_prepared_object_bytes(&handle, bytes)?;
    store.publish_object_reference(PublishObjectReferenceRequest {
        pin_id: handle.pin_id,
        object_hash: hash,
        object_generation: handle.object_generation,
        owner_kind: "evidence".to_owned(),
        owner_id: "fixture-owner".to_owned(),
        source_field: "object_hash".to_owned(),
    })?;
    Ok(hash)
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Scénario bout-en-bout couvrant les 14 opérations F004 Conversations/Goals/Missions/Agents"
)]
fn t_f004_conversations_goals_missions_agents_14_ops() -> TestResult {
    let env = open_test_env()?;
    let (project_id, goal_id, mission_id, n2_agent, n1_agent, n0_agent) =
        seed_project_goal_mission_agents(&env)?;

    // 1. SendHumanMessage vers N+1 : force visible_to_n2 = true, crée la conversation, lie receipt + event.
    let msg_req = SendHumanMessageRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(101),
        request_id: RequestId::from_uuid(Uuid::from_u128(201)),
        authority_generation: env.auth,
        conversation_id: None,
        project_id: Some(project_id),
        mission_id: Some(mission_id),
        subject_kind: ConversationSubjectKind::Mission,
        subject_id: mission_id.to_string(),
        title: Some("Fil de mission Alpha".to_owned()),
        sender_principal_id: env.user_principal.clone(),
        recipient_agent_id: Some(n1_agent),
        audience: MessageAudience::Direct,
        body_text: "Prioriser la réconciliation des lignes CSV".to_owned(),
        attachments: vec![MessageAttachment {
            kind: "file".to_owned(),
            target_ref: "csv:batch-01".to_owned(),
            label: "Batch 01".to_owned(),
        }],
        visible_to_n2: false,
        needs_processing: true,
        scheduled_invocation_id: None,
    };
    let sent = env.store.send_human_message(msg_req.clone())?;
    assert!(!sent.replayed);
    assert!(
        sent.message.visible_to_n2,
        "message vers N+1 doit être visible au N+2"
    );
    assert!(sent.message.needs_processing);
    assert_eq!(
        sent.message.command_receipt_id,
        Some(sent.receipt.receipt_id)
    );
    assert!(sent.message.causation_event_id.is_some());

    // Rejeu idempotent exact + inspection du reçu canonique.
    let replayed = env.store.send_human_message(msg_req.clone())?;
    assert!(replayed.replayed);
    assert_eq!(replayed.message.message_id, sent.message.message_id);
    assert_eq!(replayed.receipt.receipt_id, sent.receipt.receipt_id);
    let inspected = env
        .store
        .inspect_command_receipt(&env.actor, CommandId::from_u128(101))?;
    assert!(matches!(inspected, ReceiptInspectionOutcome::Full(_)));

    // Conflit d'idempotence si même command_id avec payload différent.
    let mut conflicting = msg_req;
    conflicting.body_text = "Autre corps".to_owned();
    let conflict_err = env.store.send_human_message(conflicting);
    assert!(matches!(
        conflict_err,
        Err(StoreError::IdempotencyConflict { .. })
    ));

    // 2. Réutilisation de la même conversation + lectures GetConversation, ListConversations, SearchConversations, GetMessage.
    let second = env.store.send_human_message(SendHumanMessageRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(102),
        request_id: RequestId::from_uuid(Uuid::from_u128(202)),
        authority_generation: env.auth,
        conversation_id: Some(sent.conversation.conversation_id),
        project_id: Some(project_id),
        mission_id: Some(mission_id),
        subject_kind: ConversationSubjectKind::Mission,
        subject_id: mission_id.to_string(),
        title: None,
        sender_principal_id: env.user_principal.clone(),
        recipient_agent_id: Some(n0_agent),
        audience: MessageAudience::Mission,
        body_text: "Vérifier l'alignement du journal d'audit".to_owned(),
        attachments: Vec::new(),
        visible_to_n2: true,
        needs_processing: false,
        scheduled_invocation_id: None,
    })?;
    assert_eq!(second.conversation.revision, Revision::new(2));

    let detail = env.store.get_conversation(GetConversationQuery {
        conversation_id: sent.conversation.conversation_id,
        limit: Some(10),
        offset: Some(0),
    })?;
    assert_eq!(detail.value.total_messages, 2);
    assert_eq!(detail.value.messages.len(), 2);

    let listed = env.store.list_conversations(ListConversationsQuery {
        project_id: Some(project_id),
        ..Default::default()
    })?;
    assert_eq!(listed.value.total, 1);

    let searched = env.store.search_conversations(SearchConversationsQuery {
        term: "réconciliation".to_owned(),
        project_id: Some(project_id),
        ..Default::default()
    })?;
    assert_eq!(searched.value.total, 1);

    let got_msg = env.store.get_message(sent.message.message_id)?;
    assert_eq!(got_msg.value.body_text, sent.message.body_text);

    // 3. ReviseGoal + GetGoal + ListGoals.
    let revised_goal = env.store.revise_goal(ReviseGoalRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(103),
        request_id: RequestId::from_uuid(Uuid::from_u128(203)),
        authority_generation: env.auth,
        goal_id,
        expected_revision: Revision::new(1),
        definition_ref: Some("goal:def:v2".to_owned()),
        completion_policy: Some(CompletionPolicy::Human),
        state: Some(GoalStatePatch::Active),
        reason: "Clarification des critères de fin".to_owned(),
    })?;
    assert_eq!(revised_goal.goal.revision, Revision::new(2));
    assert_eq!(revised_goal.goal.definition_ref, "goal:def:v2");

    let rev_conflict = env.store.revise_goal(ReviseGoalRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(104),
        request_id: RequestId::from_uuid(Uuid::from_u128(204)),
        authority_generation: env.auth,
        goal_id,
        expected_revision: Revision::new(1),
        definition_ref: Some("stale".to_owned()),
        completion_policy: None,
        state: None,
        reason: "Révision périmée".to_owned(),
    });
    assert!(matches!(
        rev_conflict,
        Err(StoreError::RevisionConflict { .. })
    ));

    assert_eq!(
        env.store.get_goal(goal_id)?.value.definition_ref,
        "goal:def:v2"
    );
    assert_eq!(
        env.store
            .list_goals(ListGoalsQuery {
                project_id: Some(project_id),
                ..Default::default()
            })?
            .value
            .total,
        1
    );

    // 4. ReviseMission + GetMission + ListMissions.
    let revised_mission = env.store.revise_mission(ReviseMissionRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(105),
        request_id: RequestId::from_uuid(Uuid::from_u128(205)),
        authority_generation: env.auth,
        mission_id,
        expected_revision: Revision::new(1),
        goal_id: Some(goal_id),
        completion_policy: Some(CompletionPolicy::Human),
        leader_agent_id: Some(n1_agent),
        worktree_id: None,
        reason: "Ajustement du mandat de mission".to_owned(),
    })?;
    assert_eq!(revised_mission.mission.revision, Revision::new(2));
    assert_eq!(
        env.store.get_mission(mission_id)?.value.revision,
        Revision::new(2)
    );
    assert_eq!(
        env.store
            .list_missions(ListMissionsQuery {
                project_id: Some(project_id),
                ..Default::default()
            })?
            .value
            .total,
        1
    );

    // 5. RequestAgentReassignment + ListAgents (created_by_agent_id reste immuable).
    let reassigned = env
        .store
        .request_agent_reassignment(RequestAgentReassignmentRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(106),
            request_id: RequestId::from_uuid(Uuid::from_u128(206)),
            authority_generation: env.auth,
            agent_id: n0_agent,
            expected_revision: Revision::new(1),
            new_organization_parent_id: Some(n2_agent),
            new_project_id: Some(project_id),
            target_mission_id: Some(mission_id),
            role_version_id: Some("role:global:global:dev@1".to_owned()),
            scope_id: Some("scope-alpha".to_owned()),
            scope_revision: Some(Revision::new(1)),
            drain_policy: ReassignmentDrainPolicy::SafePoint,
            reason: "Rattachement direct au N+2".to_owned(),
        })?;
    assert_eq!(reassigned.agent.organization_parent_id, Some(n2_agent));
    assert_eq!(reassigned.agent.created_by_agent_id, Some(n1_agent));
    assert_eq!(reassigned.assignment_epoch, Some(1));

    let agents = env.store.list_agents(ListAgentsQuery {
        project_id: Some(project_id),
        ..Default::default()
    })?;
    assert_eq!(agents.value.total, 3);
    assert!(
        agents
            .value
            .items
            .iter()
            .any(|a| a.agent_id == n1_agent && a.open_session_id.is_some())
    );

    // 6. RequestInterruption sur la mission.
    let interrupted = env.store.request_interruption(RequestInterruptionRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(107),
        request_id: RequestId::from_uuid(Uuid::from_u128(207)),
        authority_generation: env.auth,
        target: InterruptionTarget::Mission(mission_id),
        expected_revision: Revision::new(2),
        reason: "Demande d'arrêt propre opérateur".to_owned(),
    })?;
    assert_eq!(interrupted.observed_state, "active");
    assert_eq!(interrupted.new_revision, Revision::new(3));

    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Scénario bout-en-bout couvrant les 5 opérations F004/F017 domain_decisions"
)]
fn t_f004_f017_decisions_append_only_5_ops() -> TestResult {
    let env = open_test_env()?;
    let (project_id, goal_id, mission_id, _, _, _) = seed_project_goal_mission_agents(&env)?;

    // Refus owner_epoch obsolète -> StaleFence / OWNER_EPOCH_CHANGED.
    let stale_epoch = env.store.record_goal_decision(RecordGoalDecisionRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(301),
        request_id: RequestId::from_uuid(Uuid::from_u128(401)),
        authority_generation: env.auth,
        goal_id,
        expected_revision: Revision::new(1),
        criteria_revision: Revision::new(1),
        reviewed_revision: Revision::new(1),
        owner_epoch: 99,
        verdict: ClosureVerdict::Accept,
        criteria_satisfied: true,
        evidence_bundle_id: None,
        decided_by_principal_id: env.user_principal.clone(),
        human_override: false,
        reason: "Epoch périmé".to_owned(),
    });
    match stale_epoch {
        Err(err) => {
            assert_eq!(err.error_code(), ErrorCode::StaleFence);
            assert_eq!(err.reason_code(), Some(ReasonCode::OwnerEpochChanged));
        }
        Ok(_) => return Err("attendu StaleFence/OWNER_EPOCH_CHANGED".into()),
    }

    // Refus autorité agent sur goal human -> CapabilityDenied / DECISION_AUTHORITY_REQUIRED.
    let bad_auth = env.store.record_goal_decision(RecordGoalDecisionRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(302),
        request_id: RequestId::from_uuid(Uuid::from_u128(402)),
        authority_generation: env.auth,
        goal_id,
        expected_revision: Revision::new(1),
        criteria_revision: Revision::new(1),
        reviewed_revision: Revision::new(1),
        owner_epoch: 0,
        verdict: ClosureVerdict::Accept,
        criteria_satisfied: true,
        evidence_bundle_id: None,
        decided_by_principal_id: env.agent_principal.clone(),
        human_override: false,
        reason: "Tentative non autorisée".to_owned(),
    });
    match bad_auth {
        Err(err) => {
            assert_eq!(err.error_code(), ErrorCode::CapabilityDenied);
            assert_eq!(
                err.reason_code(),
                Some(ReasonCode::DecisionAuthorityRequired)
            );
        }
        Ok(_) => return Err("attendu DecisionAuthorityRequired".into()),
    }

    // Refus criteria_satisfied = false -> DONE_NOT_MET.
    let not_met = env.store.record_goal_decision(RecordGoalDecisionRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(303),
        request_id: RequestId::from_uuid(Uuid::from_u128(403)),
        authority_generation: env.auth,
        goal_id,
        expected_revision: Revision::new(1),
        criteria_revision: Revision::new(1),
        reviewed_revision: Revision::new(1),
        owner_epoch: 0,
        verdict: ClosureVerdict::Accept,
        criteria_satisfied: false,
        evidence_bundle_id: None,
        decided_by_principal_id: env.user_principal.clone(),
        human_override: false,
        reason: "Critères incomplets".to_owned(),
    });
    match not_met {
        Err(err) => assert_eq!(err.reason_code(), Some(ReasonCode::DoneNotMet)),
        Ok(_) => return Err("attendu DoneNotMet".into()),
    }

    // Acceptation valide du goal -> state = achieved.
    let goal_dec = env.store.record_goal_decision(RecordGoalDecisionRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(304),
        request_id: RequestId::from_uuid(Uuid::from_u128(404)),
        authority_generation: env.auth,
        goal_id,
        expected_revision: Revision::new(1),
        criteria_revision: Revision::new(1),
        reviewed_revision: Revision::new(1),
        owner_epoch: 0,
        verdict: ClosureVerdict::Accept,
        criteria_satisfied: true,
        evidence_bundle_id: Some("bundle-goal-1".to_owned()),
        decided_by_principal_id: env.user_principal.clone(),
        human_override: false,
        reason: "Critères vérifiés et acceptés".to_owned(),
    })?;
    assert_eq!(
        goal_dec.resulting_subject_state.as_deref(),
        Some("achieved")
    );
    assert_eq!(
        goal_dec.decision.decision_kind,
        DomainDecisionKind::GoalDecision
    );

    // RecordMissionDecision -> Accept -> succeeded.
    let mission_dec = env
        .store
        .record_mission_decision(RecordMissionDecisionRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(305),
            request_id: RequestId::from_uuid(Uuid::from_u128(405)),
            authority_generation: env.auth,
            mission_id,
            expected_revision: Revision::new(1),
            criteria_revision: Revision::new(1),
            reviewed_revision: Revision::new(1),
            owner_epoch: 0,
            verdict: ClosureVerdict::Accept,
            criteria_satisfied: true,
            evidence_bundle_id: Some("bundle-mission-1".to_owned()),
            decided_by_principal_id: env.user_principal.clone(),
            human_override: false,
            reason: "Mission menée à bien".to_owned(),
        })?;
    assert_eq!(
        mission_dec.resulting_subject_state.as_deref(),
        Some("succeeded")
    );

    // RecordDeclassificationDecision : refus pour principal non humain.
    let agent_declass =
        env.store
            .record_declassification_decision(RecordDeclassificationDecisionRequest {
                actor_id: env.actor.clone(),
                command_id: CommandId::from_u128(306),
                request_id: RequestId::from_uuid(Uuid::from_u128(406)),
                authority_generation: env.auth,
                project_id: Some(project_id),
                subject_kind: "context_manifest".to_owned(),
                subject_id: "manifest-1".to_owned(),
                reviewed_revision: Revision::new(1),
                sources: vec!["source:confidential-csv".to_owned()],
                before_policy: "confidential".to_owned(),
                after_policy: "project".to_owned(),
                transformation: "anonymization".to_owned(),
                destination: "report:summary".to_owned(),
                content_digest: Sha256Digest::from_bytes(b"redacted-summary"),
                scope: "project:alpha".to_owned(),
                valid_until_ms: TimestampMs::new(i64::MAX / 2),
                verdict: DeclassificationVerdict::Approved,
                decided_by_principal_id: env.agent_principal.clone(),
                authorized_on_sources: true,
                authorized_on_destination: true,
                reason: "Refus attendu pour agent".to_owned(),
            });
    match agent_declass {
        Err(err) => {
            assert_eq!(
                err.reason_code(),
                Some(ReasonCode::DeclassificationAuthorityRequired)
            );
        }
        Ok(_) => return Err("attendu DeclassificationAuthorityRequired".into()),
    }

    // RecordDeclassificationDecision valide par principal humain.
    let human_declass =
        env.store
            .record_declassification_decision(RecordDeclassificationDecisionRequest {
                actor_id: env.actor.clone(),
                command_id: CommandId::from_u128(307),
                request_id: RequestId::from_uuid(Uuid::from_u128(407)),
                authority_generation: env.auth,
                project_id: Some(project_id),
                subject_kind: "context_manifest".to_owned(),
                subject_id: "manifest-1".to_owned(),
                reviewed_revision: Revision::new(1),
                sources: vec!["source:confidential-csv".to_owned()],
                before_policy: "confidential".to_owned(),
                after_policy: "project".to_owned(),
                transformation: "anonymization".to_owned(),
                destination: "report:summary".to_owned(),
                content_digest: Sha256Digest::from_bytes(b"redacted-summary"),
                scope: "project:alpha".to_owned(),
                valid_until_ms: TimestampMs::new(i64::MAX / 2),
                verdict: DeclassificationVerdict::Approved,
                decided_by_principal_id: env.user_principal.clone(),
                authorized_on_sources: true,
                authorized_on_destination: true,
                reason: "Déclassification humaine bornée".to_owned(),
            })?;
    assert_eq!(
        human_declass.decision.decision_kind,
        DomainDecisionKind::Declassification
    );

    // GetDecision + ListDecisions.
    let fetched = env.store.get_decision(human_declass.decision.decision_id)?;
    assert_eq!(fetched.value.reason, "Déclassification humaine bornée");
    let all = env.store.list_decisions(ListDecisionsQuery {
        project_id: Some(project_id),
        ..Default::default()
    })?;
    assert_eq!(all.value.total, 3);

    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Scénario bout-en-bout couvrant les 8 opérations F004/Q-20 préparation guidée"
)]
fn t_f004_q20_guided_setup_8_ops_and_atomicity() -> TestResult {
    let env = open_test_env()?;

    // 1. ListGuidedTemplates sur profil vierge : `template.reconcile-csv` en tête, 6 templates Q-20.
    let templates = env
        .store
        .list_guided_templates(ListGuidedTemplatesQuery::default())?;
    assert_eq!(templates.value.total, 6);
    let first = templates.value.items.first().ok_or("catalogue Q-20 vide")?;
    assert_eq!(first.template_id, "template.reconcile-csv");
    assert!(first.recommended);
    assert!(first.missing_prerequisites.is_empty());
    let dev_tpl = templates
        .value
        .items
        .iter()
        .find(|t| t.template_id == "template.dev-feature")
        .ok_or("template.dev-feature absent")?;
    assert!(dev_tpl.accessible);
    assert!(!dev_tpl.recommended);
    assert!(
        dev_tpl
            .missing_prerequisites
            .iter()
            .any(|p| p == "registered_repository")
    );

    // 2. CreateGuidedSetupDraft (sans projet préalable, profil vierge).
    let invalid_doc = GuidedSetupDocument {
        goal_title: "Rapprochement CSV".to_owned(),
        goal_criteria: vec!["Toutes les lignes rapprochées".to_owned()],
        sources: vec!["file:bank.csv".to_owned(), "file:ledger.csv".to_owned()],
        parameters: json!({"delimiter": ","}),
        model_policy: GuidedModelPolicy::Forbidden,
        completion_policy: CompletionPolicy::Mechanical,
        provider_profile_ref: None,
        budget_limit_micros: None,
        policy_refs: vec!["policy:default".to_owned()],
        universal_llm_judge_requested: true,
        source_draft_id: None,
    };
    let created = env
        .store
        .create_guided_setup_draft(CreateGuidedSetupDraftRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(501),
            request_id: RequestId::from_uuid(Uuid::from_u128(601)),
            authority_generation: env.auth,
            draft_id: None,
            name: "Mon rapprochement mensuel".to_owned(),
            project_id: None,
            template_version_id: "template.reconcile-csv@1".to_owned(),
            document: invalid_doc,
        })?;
    let draft_id = created.draft.draft_id;
    assert_eq!(created.draft.state, "draft");

    // 3. ValidateGuidedSetup sur brouillon invalide -> status = invalid (append-only).
    let bad_val = env
        .store
        .validate_guided_setup(ValidateGuidedSetupRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(502),
            request_id: RequestId::from_uuid(Uuid::from_u128(602)),
            authority_generation: env.auth,
            draft_id,
            expected_revision: Revision::new(1),
        })?;
    assert_eq!(bad_val.validation.status, GuidedValidationStatus::Invalid);

    // 4. SaveGuidedSetupDraft corrige le document -> revision 2.
    let valid_doc = GuidedSetupDocument {
        goal_title: "Rapprochement CSV".to_owned(),
        goal_criteria: vec!["Toutes les lignes rapprochées".to_owned()],
        sources: vec!["file:bank.csv".to_owned(), "file:ledger.csv".to_owned()],
        parameters: json!({"delimiter": ","}),
        model_policy: GuidedModelPolicy::Forbidden,
        completion_policy: CompletionPolicy::Mechanical,
        provider_profile_ref: None,
        budget_limit_micros: None,
        policy_refs: vec!["policy:default".to_owned()],
        universal_llm_judge_requested: false,
        source_draft_id: None,
    };
    let saved = env
        .store
        .save_guided_setup_draft(SaveGuidedSetupDraftRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(503),
            request_id: RequestId::from_uuid(Uuid::from_u128(603)),
            authority_generation: env.auth,
            draft_id,
            expected_revision: Revision::new(1),
            name: Some("Rapprochement CSV v2".to_owned()),
            project_id: None,
            document: valid_doc.clone(),
        })?;
    assert_eq!(saved.draft.revision, Revision::new(2));
    assert!(saved.draft.validation_receipt_id.is_none());

    // 5. GetSetupPreview déterministe + ValidateGuidedSetup -> Valid + GetGuidedSetupValidation.
    let preview_a = env.store.get_setup_preview(draft_id)?;
    let preview_b = env.store.get_setup_preview(draft_id)?;
    assert_eq!(
        preview_a.value.preview_digest,
        preview_b.value.preview_digest
    );

    let ok_val = env
        .store
        .validate_guided_setup(ValidateGuidedSetupRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(504),
            request_id: RequestId::from_uuid(Uuid::from_u128(604)),
            authority_generation: env.auth,
            draft_id,
            expected_revision: Revision::new(2),
        })?;
    assert_eq!(ok_val.validation.status, GuidedValidationStatus::Valid);
    assert_eq!(
        ok_val.validation.preview_digest,
        preview_a.value.preview_digest
    );

    let fetched_val = env
        .store
        .get_guided_setup_validation(ok_val.validation.validation_id)?;
    assert_eq!(fetched_val.value.status, GuidedValidationStatus::Valid);

    // 6. ApplyGuidedSetup atomique (jamais StartRun implicite !).
    let applied = env.store.apply_guided_setup(ApplyGuidedSetupRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(505),
        request_id: RequestId::from_uuid(Uuid::from_u128(605)),
        authority_generation: env.auth,
        draft_id,
        expected_revision: Revision::new(2),
        validation_id: ok_val.validation.validation_id,
        preview_digest: preview_a.value.preview_digest,
        applied_by_principal_id: env.user_principal.clone(),
    })?;
    assert!(!applied.replayed);
    assert!(!applied.already_applied_reused);
    assert!(applied.application.project_id.is_some());
    assert!(applied.application.goal_id.is_some());
    assert!(applied.application.mission_id.is_some());
    assert!(applied.application.prepared_run_id.is_none());
    assert!(
        applied
            .application
            .remaining_steps
            .iter()
            .any(|s| s == "start_run")
    );

    // Vérifier qu'aucun `workflow_runs` n'a été démarré implicitement !
    let run_count: i64 = env.store.read_snapshot(|conn, _| {
        conn.query_row("SELECT COUNT(*) FROM workflow_runs", [], |r| r.get(0))
            .map_err(StoreError::from)
    })?;
    assert_eq!(
        run_count, 0,
        "ApplyGuidedSetup ne doit jamais lancer StartRun"
    );

    // Vérifier GetGuidedSetupDraft montre state = 'applied' + applied_receipt_id + application_id.
    let detail = env.store.get_guided_setup_draft(draft_id)?;
    assert_eq!(detail.value.draft.state, "applied");
    assert!(detail.value.draft.applied_receipt_id.is_some());
    assert_eq!(
        detail.value.application_id,
        Some(applied.application.application_id)
    );

    // 7. Unicité métier `draft_id -> application_id` : second command_id compatible réutilise l'application.
    let reused = env.store.apply_guided_setup(ApplyGuidedSetupRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(506),
        request_id: RequestId::from_uuid(Uuid::from_u128(606)),
        authority_generation: env.auth,
        draft_id,
        expected_revision: Revision::new(2),
        validation_id: ok_val.validation.validation_id,
        preview_digest: preview_a.value.preview_digest,
        applied_by_principal_id: env.user_principal.clone(),
    })?;
    assert!(reused.already_applied_reused);
    assert_eq!(
        reused.application.application_id,
        applied.application.application_id
    );
    assert_eq!(
        reused.application.mission_id,
        applied.application.mission_id
    );

    // 8. Second command_id avec digest divergent -> APPLIED_DRAFT_CONFLICT.
    let conflict = env.store.apply_guided_setup(ApplyGuidedSetupRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(507),
        request_id: RequestId::from_uuid(Uuid::from_u128(607)),
        authority_generation: env.auth,
        draft_id,
        expected_revision: Revision::new(2),
        validation_id: ok_val.validation.validation_id,
        preview_digest: Sha256Digest::from_bytes(b"divergent-digest"),
        applied_by_principal_id: env.user_principal.clone(),
    });
    match conflict {
        Err(err) => assert_eq!(err.reason_code(), Some(ReasonCode::AppliedDraftConflict)),
        Ok(_) => return Err("attendu AppliedDraftConflict".into()),
    }

    // 9. SaveGuidedSetupDraft sur brouillon appliqué -> APPLIED_DRAFT_IMMUTABLE.
    let immutable = env
        .store
        .save_guided_setup_draft(SaveGuidedSetupDraftRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(508),
            request_id: RequestId::from_uuid(Uuid::from_u128(608)),
            authority_generation: env.auth,
            draft_id,
            expected_revision: detail.value.draft.revision,
            name: Some("Mutated".to_owned()),
            project_id: None,
            document: valid_doc,
        });
    match immutable {
        Err(err) => assert_eq!(err.reason_code(), Some(ReasonCode::AppliedDraftImmutable)),
        Ok(_) => return Err("attendu AppliedDraftImmutable".into()),
    }

    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Scénario bout-en-bout couvrant les 9 opérations F016 rapports, activité, preuves et événements"
)]
fn t_f016_reports_activity_evidence_events_9_ops() -> TestResult {
    let env = open_test_env()?;
    let (project_id, _, mission_id, _, _, _) = seed_project_goal_mission_agents(&env)?;

    // Peupler des preuves distinctes : claim + observation + judgment.
    let claim_hash = publish_cas_fixture(&env.store, br#"{"claim":"tests ok"}"#)?;
    let obs_hash = publish_cas_fixture(&env.store, br#"{"exit_code":0}"#)?;
    let judg_hash = publish_cas_fixture(&env.store, br#"{"verdict":"pass"}"#)?;
    let claim_id = Uuid::from_u128(0x2001);
    let obs_id = Uuid::from_u128(0x2002);
    let judg_id = Uuid::from_u128(0x2003);

    env.store.record_worker_claim(WorkerClaimRecord {
        evidence_id: claim_id,
        run_id: None,
        action_id: None,
        snapshot_ref: "snap-r1".to_owned(),
        object_hash: claim_hash,
        producer_id: env.agent_principal.clone(),
        observed_at_ms: TimestampMs::new(1_000),
        schema_version: 1,
    })?;
    env.store
        .record_trusted_observation(TrustedObservationRecord {
            evidence_id: obs_id,
            run_id: None,
            action_id: None,
            snapshot_ref: "snap-r1".to_owned(),
            object_hash: obs_hash,
            producer_id: env.service_principal.clone(),
            observed_at_ms: TimestampMs::new(1_001),
            schema_version: 1,
        })?;
    env.store
        .record_contractual_closure_judgment(ContractualClosureRequest {
            judgment_evidence_id: judg_id,
            run_id: None,
            expected_snapshot_ref: "snap-r1".to_owned(),
            claim_id,
            observation_ids: vec![obs_id],
            require_observation: true,
            object_hash: judg_hash,
            judge_principal_id: env.user_principal.clone(),
            judged_at_ms: TimestampMs::new(1_002),
            schema_version: 1,
        })?;

    // 1. ReadEvidence sépare explicitement observations / claims / judgments.
    let ev_page = env.store.read_evidence(ReadEvidenceQuery::default())?;
    assert_eq!(ev_page.value.observations.len(), 1);
    assert_eq!(ev_page.value.claims.len(), 1);
    assert_eq!(ev_page.value.judgments.len(), 1);
    assert_eq!(
        ev_page.value.observations.first().map(|e| e.kind),
        Some(EvidenceKind::Observation)
    );
    assert_eq!(
        ev_page.value.claims.first().map(|e| e.kind),
        Some(EvidenceKind::Claim)
    );
    assert_eq!(
        ev_page.value.judgments.first().map(|e| e.kind),
        Some(EvidenceKind::Judgment)
    );

    // Preuve absente -> EVIDENCE_MISSING.
    let missing_ev = env.store.read_evidence(ReadEvidenceQuery {
        evidence_id: Some(Uuid::from_u128(0x9999)),
        ..Default::default()
    });
    match missing_ev {
        Err(err) => {
            assert_eq!(err.error_code(), ErrorCode::NotFoundOrHidden);
            assert_eq!(err.reason_code(), Some(ReasonCode::EvidenceMissing));
        }
        Ok(_) => return Err("attendu EvidenceMissing".into()),
    }

    // 2. CreateReportSnapshot refuse toute frontière autre que current_transactional_snapshot.
    let bad_boundary = env
        .store
        .create_report_snapshot(CreateReportSnapshotRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(700),
            request_id: RequestId::from_uuid(Uuid::from_u128(800)),
            authority_generation: env.auth,
            project_id: Some(project_id),
            subject_kind: "mission".to_owned(),
            subject_id: mission_id.to_string(),
            boundary: "arbitrary_sequence".to_owned(),
            sections: vec!["outcome".to_owned()],
            format: ReportFormat::Json,
            created_by_principal_id: env.user_principal.clone(),
        });
    assert!(matches!(
        bad_boundary,
        Err(StoreError::InvalidArgument { .. })
    ));

    // 3. CreateReportSnapshot v1 + GetReportSnapshot + ListReports.
    let rep1 = env
        .store
        .create_report_snapshot(CreateReportSnapshotRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(701),
            request_id: RequestId::from_uuid(Uuid::from_u128(801)),
            authority_generation: env.auth,
            project_id: Some(project_id),
            subject_kind: "mission".to_owned(),
            subject_id: mission_id.to_string(),
            boundary: REPORT_BOUNDARY_CURRENT_SNAPSHOT.to_owned(),
            sections: vec![
                "outcome".to_owned(),
                "evidence".to_owned(),
                "uncertainties".to_owned(),
            ],
            format: ReportFormat::Json,
            created_by_principal_id: env.user_principal.clone(),
        })?;
    assert_eq!(rep1.report.boundary, REPORT_BOUNDARY_CURRENT_SNAPSHOT);

    let got_rep = env.store.get_report_snapshot(rep1.report.report_id)?;
    assert!(got_rep.value.content_available);
    assert!(got_rep.value.content_utf8.is_some());

    // Rapport inconnu -> NotFoundOrHidden / HISTORY_UNAVAILABLE.
    let missing_rep = env.store.get_report_snapshot(Uuid::from_u128(0x8888));
    match missing_rep {
        Err(err) => {
            assert_eq!(err.error_code(), ErrorCode::NotFoundOrHidden);
            assert_eq!(err.reason_code(), Some(ReasonCode::HistoryUnavailable));
        }
        Ok(_) => return Err("attendu HistoryUnavailable".into()),
    }

    // 4. Second rapport après ajout d'une nouvelle section -> CompareReports.
    let rep2 = env
        .store
        .create_report_snapshot(CreateReportSnapshotRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(702),
            request_id: RequestId::from_uuid(Uuid::from_u128(802)),
            authority_generation: env.auth,
            project_id: Some(project_id),
            subject_kind: "mission".to_owned(),
            subject_id: mission_id.to_string(),
            boundary: REPORT_BOUNDARY_CURRENT_SNAPSHOT.to_owned(),
            sections: vec![
                "outcome".to_owned(),
                "evidence".to_owned(),
                "deliverables".to_owned(),
            ],
            format: ReportFormat::Json,
            created_by_principal_id: env.user_principal.clone(),
        })?;

    let listed = env.store.list_reports(ListReportsQuery {
        project_id: Some(project_id),
        ..Default::default()
    })?;
    assert_eq!(listed.value.total, 2);

    let cmp = env
        .store
        .compare_reports(rep1.report.report_id, rep2.report.report_id)?;
    assert!(!cmp.value.content_equal);
    assert!(
        cmp.value
            .section_diffs
            .iter()
            .any(|d| d.section == "deliverables" && d.status == "added")
    );
    assert!(
        cmp.value
            .section_diffs
            .iter()
            .any(|d| d.section == "uncertainties" && d.status == "removed")
    );

    // 5. ExportReport -> CAS artifact vérifiable (destination client_stream uniquement).
    let exp_rep = env.store.export_report(ExportReportRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(703),
        request_id: RequestId::from_uuid(Uuid::from_u128(803)),
        authority_generation: env.auth,
        report_id: rep1.report.report_id,
        format: ReportFormat::Json,
        destination_kind: "client_stream".to_owned(),
    })?;
    assert!(exp_rep.secrets_redacted);
    let exp_bytes = env
        .store
        .read_verified_object_bytes(exp_rep.artifact_hash)?;
    assert!(!exp_bytes.is_empty());

    // 6. GetActivitySnapshot synthétise missions, alertes et events réels.
    let activity = env.store.get_activity_snapshot(ActivitySnapshotQuery {
        project_id: Some(project_id),
        recent_events_limit: Some(10),
    })?;
    assert_eq!(activity.value.active_missions.len(), 1);
    assert!(!activity.value.recent_events.is_empty());

    // 7. SearchEvents filtre et pagine sur le journal durable `events`.
    let events_page = env.store.search_events(SearchEventsQuery {
        project_id: Some(project_id),
        event_type: Some("ReportSnapshotCreated".to_owned()),
        after_sequence: Some(Sequence::new(0)),
        limit: Some(10),
        offset: Some(0),
        ..Default::default()
    })?;
    assert_eq!(events_page.value.total, 2);

    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Scénario bout-en-bout couvrant les 22 opérations F007 Studio Skills & Rôles"
)]
fn t_f007_registry_studio_22_ops_and_export_bundle() -> TestResult {
    let env = open_test_env()?;
    let (project_id, _, _, _, _, _) = seed_project_goal_mission_agents(&env)?;
    let disc_skill = seed_discovery_receipt(&env, 0x3001)?;
    let disc_role = seed_discovery_receipt(&env, 0x3002)?;

    // === 1. Cycle Skill complet ===
    let skill_doc_v1 = RegistryBundleDocument {
        title: "CSV Reconciler".to_owned(),
        instructions_markdown: "# Reconcile CSV\nCompare rows deterministically.".to_owned(),
        contract: json!({"inputs": ["left_csv", "right_csv"], "outputs": ["diff_csv"]}),
        permissions: vec!["fs:read".to_owned()],
        dependencies: Vec::new(),
        metadata: json!({"license": "Apache-2.0", "api_key": "must-be-redacted-on-export"}),
    };
    let skill_draft = env.store.create_skill_draft(CreateRegistryDraftRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(901),
        request_id: RequestId::from_uuid(Uuid::from_u128(1001)),
        authority_generation: env.auth,
        draft_id: None,
        project_id: Some(project_id),
        scope_kind: RegistryScopeKind::Project,
        scope_owner_key: project_id.to_string(),
        entry_id: "skill.csv.reconcile".to_owned(),
        document: skill_doc_v1.clone(),
    })?;
    let skill_draft_id = skill_draft.draft.draft_id;
    assert_eq!(
        env.store
            .get_skill_draft(skill_draft_id)?
            .value
            .document
            .title,
        "CSV Reconciler"
    );

    let saved_skill = env.store.save_skill_draft(SaveRegistryDraftRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(902),
        request_id: RequestId::from_uuid(Uuid::from_u128(1002)),
        authority_generation: env.auth,
        project_id: Some(project_id),
        draft_id: skill_draft_id,
        expected_revision: Revision::new(1),
        document: skill_doc_v1.clone(),
    })?;
    assert_eq!(saved_skill.draft.revision, Revision::new(2));

    let val_skill = env.store.validate_skill(ValidateRegistryDraftRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(903),
        request_id: RequestId::from_uuid(Uuid::from_u128(1003)),
        authority_generation: env.auth,
        project_id: Some(project_id),
        draft_id: skill_draft_id,
        expected_revision: Revision::new(2),
    })?;
    assert_eq!(val_skill.report.result, "passed");

    let eval_skill = env
        .store
        .request_skill_evaluation(RequestSkillEvaluationRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(904),
            request_id: RequestId::from_uuid(Uuid::from_u128(1004)),
            authority_generation: env.auth,
            project_id: Some(project_id),
            draft_id: Some(skill_draft_id),
            registry_version_id: None,
            required_checks: vec!["structural".to_owned(), "fixtures".to_owned()],
            judge_policy: "deterministic_fixtures".to_owned(),
            fixtures: json!({"cases": 5, "passed": 5}),
            business_metrics: json!({"row_accuracy_bps": 10_000}),
            judgment: json!({"verdict": "passed", "judge": "fixture-harness"}),
            result: "passed".to_owned(),
        })?;
    let fetched_eval = env
        .store
        .get_evaluation_report(eval_skill.report.evaluation_report_id)?;
    assert_eq!(
        fetched_eval.value.fixtures,
        json!({"cases": 5, "passed": 5})
    );
    assert_eq!(
        fetched_eval.value.business_metrics,
        json!({"row_accuracy_bps": 10_000})
    );

    let skill_v1 = env
        .store
        .publish_skill_version(PublishRegistryVersionRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(905),
            request_id: RequestId::from_uuid(Uuid::from_u128(1005)),
            authority_generation: env.auth,
            project_id: Some(project_id),
            draft_id: skill_draft_id,
            expected_draft_revision: Revision::new(2),
            expected_content_hash: saved_skill.draft.content_hash,
            expected_previous_version: 0,
            author_principal_id: env.user_principal.clone(),
            discovery_receipt_id: disc_skill,
            evaluation_report_id: val_skill.report.evaluation_report_id,
            allow_permission_expansion: false,
        })?;
    assert_eq!(skill_v1.version.version, 1);
    assert_eq!(
        skill_v1.version.publication_state,
        PublicationState::Published
    );

    // Vérifier la compatibilité directe avec `read_workflow_validation_registry_entries` !
    let wf_reg = env
        .store
        .read_workflow_validation_registry_entries(project_id)?;
    assert!(
        wf_reg
            .iter()
            .any(|e| e.registry_version_id.as_str() == skill_v1.version.registry_version_id)
    );

    // ExportBundle sur la version de skill : redaction des champs secrets vérifiée !
    let exported_bundle = env.store.export_bundle(ExportBundleRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(906),
        request_id: RequestId::from_uuid(Uuid::from_u128(1006)),
        authority_generation: env.auth,
        project_id: Some(project_id),
        target: ExportBundleTarget::RegistryVersion(skill_v1.version.registry_version_id.clone()),
        destination_kind: "client_stream".to_owned(),
    })?;
    let bundle_bytes = env
        .store
        .read_verified_object_bytes(exported_bundle.artifact_hash)?;
    let bundle_text = String::from_utf8(bundle_bytes)?;
    assert!(!bundle_text.contains("must-be-redacted-on-export"));
    assert!(bundle_text.contains("[REDACTED]"));

    // === 2. Cycle Role complet + dépendance sur skill v1 + anti-élargissement permissions ===
    let role_doc_v1 = RegistryBundleDocument {
        title: "CSV Operator".to_owned(),
        instructions_markdown: "# Operator Role".to_owned(),
        contract: json!({"slot_profile": "csv_worker"}),
        permissions: vec!["fs:read".to_owned()],
        dependencies: vec![skill_v1.version.registry_version_id.clone()],
        metadata: json!({"tier": "N"}),
    };
    let role_draft = env.store.create_role_draft(CreateRegistryDraftRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(910),
        request_id: RequestId::from_uuid(Uuid::from_u128(1010)),
        authority_generation: env.auth,
        draft_id: None,
        project_id: Some(project_id),
        scope_kind: RegistryScopeKind::Project,
        scope_owner_key: project_id.to_string(),
        entry_id: "role.csv.operator".to_owned(),
        document: role_doc_v1.clone(),
    })?;
    let role_draft_id = role_draft.draft.draft_id;
    assert_eq!(
        env.store
            .get_role_draft(role_draft_id)?
            .value
            .document
            .title,
        "CSV Operator"
    );

    let val_role_v1 = env.store.validate_role(ValidateRegistryDraftRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(911),
        request_id: RequestId::from_uuid(Uuid::from_u128(1011)),
        authority_generation: env.auth,
        project_id: Some(project_id),
        draft_id: role_draft_id,
        expected_revision: Revision::new(1),
    })?;
    assert_eq!(val_role_v1.report.result, "passed");

    let role_v1 = env
        .store
        .publish_role_version(PublishRegistryVersionRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(912),
            request_id: RequestId::from_uuid(Uuid::from_u128(1012)),
            authority_generation: env.auth,
            project_id: Some(project_id),
            draft_id: role_draft_id,
            expected_draft_revision: Revision::new(1),
            expected_content_hash: role_draft.draft.content_hash,
            expected_previous_version: 0,
            author_principal_id: env.user_principal.clone(),
            discovery_receipt_id: disc_role,
            evaluation_report_id: val_role_v1.report.evaluation_report_id,
            allow_permission_expansion: false,
        })?;
    assert_eq!(role_v1.version.version, 1);

    // Tentative de publication v2 avec élargissement de permission -> PERMISSION_EXPANSION_DENIED.
    let mut role_doc_v2 = role_doc_v1;
    role_doc_v2.permissions.push("net:egress".to_owned());
    role_doc_v2.instructions_markdown = "# Operator Role v2".to_owned();
    let saved_role_v2 = env.store.save_role_draft(SaveRegistryDraftRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(913),
        request_id: RequestId::from_uuid(Uuid::from_u128(1013)),
        authority_generation: env.auth,
        project_id: Some(project_id),
        draft_id: role_draft_id,
        expected_revision: Revision::new(1),
        document: role_doc_v2,
    })?;
    let val_role_v2 = env.store.validate_role(ValidateRegistryDraftRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(914),
        request_id: RequestId::from_uuid(Uuid::from_u128(1014)),
        authority_generation: env.auth,
        project_id: Some(project_id),
        draft_id: role_draft_id,
        expected_revision: Revision::new(2),
    })?;
    let denied_exp = env
        .store
        .publish_role_version(PublishRegistryVersionRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(915),
            request_id: RequestId::from_uuid(Uuid::from_u128(1015)),
            authority_generation: env.auth,
            project_id: Some(project_id),
            draft_id: role_draft_id,
            expected_draft_revision: Revision::new(2),
            expected_content_hash: saved_role_v2.draft.content_hash,
            expected_previous_version: 1,
            author_principal_id: env.user_principal.clone(),
            discovery_receipt_id: disc_role,
            evaluation_report_id: val_role_v2.report.evaluation_report_id,
            allow_permission_expansion: false,
        });
    match denied_exp {
        Err(err) => assert_eq!(
            err.reason_code(),
            Some(ReasonCode::PermissionExpansionDenied)
        ),
        Ok(_) => return Err("attendu PermissionExpansionDenied".into()),
    }

    // Publication v2 autorisée explicitement -> GetVersionDiff compare toutes les composantes.
    let role_v2 = env
        .store
        .publish_role_version(PublishRegistryVersionRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(916),
            request_id: RequestId::from_uuid(Uuid::from_u128(1016)),
            authority_generation: env.auth,
            project_id: Some(project_id),
            draft_id: role_draft_id,
            expected_draft_revision: Revision::new(2),
            expected_content_hash: saved_role_v2.draft.content_hash,
            expected_previous_version: 1,
            author_principal_id: env.user_principal.clone(),
            discovery_receipt_id: disc_role,
            evaluation_report_id: val_role_v2.report.evaluation_report_id,
            allow_permission_expansion: true,
        })?;
    assert_eq!(role_v2.version.version, 2);

    let diff = env.store.get_version_diff(
        role_v1.version.registry_version_id.clone(),
        role_v2.version.registry_version_id.clone(),
    )?;
    assert_eq!(diff.value.entry_kind, StudioEntryKind::Role);
    assert!(!diff.value.identical);
    assert_eq!(diff.value.added_permissions, vec!["net:egress".to_owned()]);
    assert!(
        diff.value
            .component_diffs
            .iter()
            .any(|c| c.component == "permissions" && !c.equal)
    );
    assert!(
        diff.value
            .component_diffs
            .iter()
            .any(|c| c.component == "contract" && c.equal)
    );

    // === 3. SearchRoles / SearchSkills lecture seule + ListVersionUsages ===
    let found_roles = env.store.search_roles(SearchRegistryQuery {
        term: Some("csv".to_owned()),
        ..Default::default()
    })?;
    assert_eq!(found_roles.value.total, 2);
    assert_eq!(
        found_roles.value.resolution_order,
        vec!["repository", "project", "global"]
    );
    let found_skills = env.store.search_skills(SearchRegistryQuery {
        term: Some("reconcile".to_owned()),
        ..Default::default()
    })?;
    assert_eq!(found_skills.value.total, 1);

    let disc_queries_count: i64 = env.store.read_snapshot(|conn, _| {
        conn.query_row("SELECT COUNT(*) FROM discovery_queries", [], |r| r.get(0))
            .map_err(StoreError::from)
    })?;
    assert_eq!(
        disc_queries_count, 0,
        "SearchRoles/SearchSkills ne doivent jamais écrire dans discovery_queries"
    );

    let usages = env
        .store
        .list_version_usages(role_v2.version.registry_version_id.clone())?;
    assert!(usages.value.usages.iter().any(|u| u.usage_kind == "alias"));

    // === 4. Deprecate / Revoke : aucun repli silencieux vers latest ===
    let dep_role = env
        .store
        .deprecate_role_version(ChangeVersionStateRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(920),
            request_id: RequestId::from_uuid(Uuid::from_u128(1020)),
            authority_generation: env.auth,
            project_id: Some(project_id),
            registry_version_id: role_v1.version.registry_version_id.clone(),
            reason: "Remplacée par v2".to_owned(),
        })?;
    assert_eq!(
        dep_role.version.publication_state,
        PublicationState::Deprecated
    );

    let rev_role = env.store.revoke_role_version(ChangeVersionStateRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(921),
        request_id: RequestId::from_uuid(Uuid::from_u128(1021)),
        authority_generation: env.auth,
        project_id: Some(project_id),
        registry_version_id: role_v1.version.registry_version_id.clone(),
        reason: "Révocation sécurité".to_owned(),
    })?;
    assert_eq!(
        rev_role.version.publication_state,
        PublicationState::Revoked
    );

    // Lecture exacte avec reject_if_revoked = true -> DEFINITION_REVOKED (jamais de substitution par v2).
    let revoked_get = env.store.get_role_version(GetRegistryVersionQuery {
        registry_version_id: role_v1.version.registry_version_id.clone(),
        reject_if_revoked: true,
        reject_if_deprecated: false,
    });
    match revoked_get {
        Err(err) => assert_eq!(err.reason_code(), Some(ReasonCode::DefinitionRevoked)),
        Ok(_) => return Err("attendu DefinitionRevoked sans repli vers latest".into()),
    }

    // Lecture d'audit sans rejet rend la version exacte v1 et son état Revoked.
    let exact_v1 = env.store.get_role_version(GetRegistryVersionQuery {
        registry_version_id: role_v1.version.registry_version_id,
        reject_if_revoked: false,
        reject_if_deprecated: false,
    })?;
    assert_eq!(exact_v1.value.version.version, 1);
    assert_eq!(
        exact_v1.value.version.publication_state,
        PublicationState::Revoked
    );

    // DeprecateSkillVersion + RevokeSkillVersion + GetSkillVersion.
    let dep_skill = env
        .store
        .deprecate_skill_version(ChangeVersionStateRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(922),
            request_id: RequestId::from_uuid(Uuid::from_u128(1022)),
            authority_generation: env.auth,
            project_id: Some(project_id),
            registry_version_id: skill_v1.version.registry_version_id.clone(),
            reason: "Dépréciation skill v1".to_owned(),
        })?;
    assert_eq!(
        dep_skill.version.publication_state,
        PublicationState::Deprecated
    );

    let dep_rejected = env.store.get_skill_version(GetRegistryVersionQuery {
        registry_version_id: skill_v1.version.registry_version_id.clone(),
        reject_if_revoked: false,
        reject_if_deprecated: true,
    });
    assert!(dep_rejected.is_err());

    let rev_skill = env.store.revoke_skill_version(ChangeVersionStateRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(923),
        request_id: RequestId::from_uuid(Uuid::from_u128(1023)),
        authority_generation: env.auth,
        project_id: Some(project_id),
        registry_version_id: skill_v1.version.registry_version_id.clone(),
        reason: "Révocation skill v1".to_owned(),
    })?;
    assert_eq!(
        rev_skill.version.publication_state,
        PublicationState::Revoked
    );

    let got_skill = env.store.get_skill_version(GetRegistryVersionQuery {
        registry_version_id: skill_v1.version.registry_version_id,
        reject_if_revoked: false,
        reject_if_deprecated: false,
    })?;
    assert_eq!(
        got_skill.value.version.publication_state,
        PublicationState::Revoked
    );

    Ok(())
}

#[test]
fn t_v1_store_2d_serde_deny_unknown_fields() {
    let unknown_conv: Result<ListConversationsQuery, _> =
        serde_json::from_str(r#"{"unknown_field": true}"#);
    assert!(unknown_conv.is_err());

    let unknown_dec: Result<ListDecisionsQuery, _> =
        serde_json::from_str(r#"{"unknown_field": 1}"#);
    assert!(unknown_dec.is_err());

    let unknown_tpl: Result<ListGuidedTemplatesQuery, _> =
        serde_json::from_str(r#"{"extra": "bad"}"#);
    assert!(unknown_tpl.is_err());

    let unknown_rep: Result<ListReportsQuery, _> = serde_json::from_str(r#"{"rogue": 42}"#);
    assert!(unknown_rep.is_err());

    let unknown_studio: Result<SearchRegistryQuery, _> = serde_json::from_str(r#"{"bogus": []}"#);
    assert!(unknown_studio.is_err());

    // Vérifier aussi qu'un DraftId/RunId/InvocationId/ActionId restent bien typés.
    let _ = DraftId::from_uuid(Uuid::nil());
    let _ = RunId::from_uuid(Uuid::nil());
    let _ = InvocationId::from_uuid(Uuid::nil());
    let _ = ActionId::from_uuid(Uuid::nil());
}

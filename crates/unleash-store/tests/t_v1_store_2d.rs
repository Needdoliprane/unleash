// SPDX-License-Identifier: Apache-2.0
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

fn seed_reassignment_role(env: &TestEnv, project: ProjectId) -> Result<String, Box<dyn Error>> {
    let hash = publish_cas_fixture(&env.store, br#"{"title":"Pinned role"}"#)?;
    let discovery = seed_discovery_receipt(env, 0x7e001)?;
    let author = env.user_principal.clone();
    let role = format!("role:project:{project}:reassignment@1");
    let version = role.clone();
    env.store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        tx.execute("INSERT INTO registry_entries(entry_kind,scope_kind,scope_owner_key,entry_id,state,revision) VALUES('role','project',?1,'reassignment','active',1)", [project.to_string()])?;
        tx.execute("INSERT INTO evaluation_reports(evaluation_report_id,subject_kind,subject_id,required_checks,judge_policy,result,content_hash,created_at_ms) VALUES('reassignment-eval','role','reassignment','[]','fixture','passed',?1,?2)", params![hash.to_string(),now.as_i64()])?;
        tx.execute("INSERT INTO registry_versions(registry_version_id,entry_kind,scope_kind,scope_owner_key,entry_id,version,schema_version,content_hash,publication_state,author_principal_id,discovery_receipt_id,evaluation_report_id,published_at_ms) VALUES(?1,'role','project',?2,'reassignment',1,1,?3,'published',?4,?5,'reassignment-eval',?6)", params![version,project.to_string(),hash.to_string(),author,discovery.to_string(),now.as_i64()])?;
        tx.execute("INSERT INTO object_references(reference_id,object_hash,owner_kind,owner_id,source_field,state) VALUES('reassignment-role-ref',?1,'registry_version',?2,'content_hash','live')", params![hash.to_string(),version])?;
        Ok(())
    })?;
    Ok(role)
}

// T-F004-007 / REQ-ORCH-007: an owner/scope change preserves the exact retained role.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Exercise both role authorities and atomic negative cases on the real Store"
)]
fn t_f004_007_reassignment_preserves_role_and_rejects_unavailable_authority() -> TestResult {
    for mode in [
        "active",
        "bootstrap",
        "deprecated",
        "revoked",
        "foreign",
        "ambiguous",
        "unretained",
        "foreign-to-destination",
        "source-to-foreign",
        "absent",
        "unassigned",
    ] {
        let env = open_test_env()?;
        let (project, _, mission, _, _, agent) = seed_project_goal_mission_agents(&env)?;
        let role = seed_reassignment_role(&env, project)?;
        let role_for_seed = role.clone();
        env.store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            if mode == "bootstrap" {
                tx.execute("INSERT INTO object_references(reference_id,object_hash,owner_kind,owner_id,source_field,state) SELECT 'reassignment-bootstrap',content_hash,'agent',?1,'bootstrap_role','live' FROM registry_versions WHERE registry_version_id=?2", params![agent.to_string(),role_for_seed])?;
            } else if mode != "absent" {
                let pinned_role = if mode == "unassigned" { "role.unassigned@1" } else { &role_for_seed };
                tx.execute("INSERT INTO mission_assignments(assignment_id,mission_id,agent_id,role_version_id,scope_id,scope_revision,assignment_epoch,state,revision) VALUES('old-reassignment',?1,?2,?3,'old-scope',7,4,'active',1)",params![mission.to_string(),agent.to_string(),pinned_role])?;
            }
            match mode {
                "deprecated" | "revoked" => { tx.execute("UPDATE registry_versions SET publication_state=?1 WHERE registry_version_id=?2", params![mode,role_for_seed])?; }
                "foreign" | "foreign-to-destination" => {
                    let foreign_project = ProjectId::from_u128(0x7e004);
                    tx.execute("INSERT INTO registry_entries(entry_kind,scope_kind,scope_owner_key,entry_id,state,revision) VALUES('role','project',?1,'reassignment','active',1)",[foreign_project.to_string()])?;
                    tx.execute("UPDATE registry_versions SET scope_owner_key=?1 WHERE registry_version_id=?2",params![foreign_project.to_string(),role_for_seed])?;
                }
                "unretained" => { tx.execute("UPDATE object_references SET state='tombstone' WHERE owner_kind='registry_version' AND owner_id=?1",[&role_for_seed])?; }
                "ambiguous" => { tx.execute("INSERT INTO missions SELECT 'second-reassignment-mission',goal_id,project_id,owner_kind,owner_user_id,owner_agent_id,completion_policy,leader_agent_id,worktree_id,state,revision FROM missions WHERE mission_id=?1",[mission.to_string()])?; tx.execute("INSERT INTO mission_assignments(assignment_id,mission_id,agent_id,role_version_id,scope_id,scope_revision,assignment_epoch,state,revision) VALUES('ambiguous-reassignment','second-reassignment-mission',?1,'different-role','old-scope',7,5,'active',1)",[agent.to_string()])?; }
                _ => {}
            }
            if matches!(mode,"foreign-to-destination" | "source-to-foreign") {
                tx.execute("INSERT INTO projects(project_id,name,weight,state,revision,created_at_ms,updated_at_ms) SELECT ?1,'Destination',weight,state,revision,created_at_ms,updated_at_ms FROM projects WHERE project_id=?2",params![ProjectId::from_u128(0x7e004).to_string(),project.to_string()])?;
                tx.execute("INSERT INTO missions(mission_id,goal_id,project_id,owner_kind,owner_user_id,owner_agent_id,completion_policy,leader_agent_id,worktree_id,state,revision) SELECT ?1,goal_id,?2,owner_kind,owner_user_id,owner_agent_id,completion_policy,NULL,worktree_id,state,revision FROM missions WHERE mission_id=?3",params![MissionId::from_u128(0x7e005).to_string(),ProjectId::from_u128(0x7e004).to_string(),mission.to_string()])?;
            }
            Ok(())
        })?;
        let before = env
            .store
            .get_agent_snapshot(agent, Some(project), None)?
            .value
            .role_version_id;
        let request = RequestAgentReassignmentRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(0x7e002),
            request_id: RequestId::from_u128(0x7e003),
            authority_generation: env.auth,
            agent_id: agent,
            expected_revision: Revision::new(1),
            new_organization_parent_id: None,
            new_project_id: Some(
                if matches!(mode, "foreign-to-destination" | "source-to-foreign") {
                    ProjectId::from_u128(0x7e004)
                } else {
                    project
                },
            ),
            target_mission_id: Some(
                if matches!(mode, "foreign-to-destination" | "source-to-foreign") {
                    MissionId::from_u128(0x7e005)
                } else {
                    mission
                },
            ),
            role_version_id: None,
            scope_id: Some("destination-scope".to_owned()),
            scope_revision: Some(Revision::new(9)),
            drain_policy: ReassignmentDrainPolicy::SafePoint,
            reason: "Preserve exact role".to_owned(),
        };
        let result = env.store.request_agent_reassignment(request.clone());
        if matches!(
            mode,
            "active" | "bootstrap" | "deprecated" | "absent" | "unassigned"
        ) {
            let result = result?;
            assert_eq!(
                result.agent.role_version_id, before,
                "{mode}: public role changed"
            );
            assert_eq!(result.agent.revision, Revision::new(2));
            let expected_epoch = if matches!(mode, "active" | "deprecated" | "unassigned") {
                5
            } else {
                1
            };
            assert_eq!(result.assignment_epoch, Some(expected_epoch));
            let (stored_role, scope, revision): (String,String,i64) = env.store.read_snapshot(|conn,_| Ok(conn.query_row("SELECT role_version_id,scope_id,scope_revision FROM mission_assignments WHERE agent_id=?1 AND state='active'",[agent.to_string()],|r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?))?;
            assert_eq!(
                stored_role,
                if matches!(mode, "absent" | "unassigned") {
                    "role.unassigned@1"
                } else {
                    &role
                }
            );
            assert_eq!(scope, "destination-scope");
            assert_eq!(revision, 9);
            let replay = env.store.request_agent_reassignment(request)?;
            assert!(replay.replayed);
            assert_eq!(replay.receipt, result.receipt);
            assert_eq!(replay.agent.role_version_id, before);
        } else {
            assert!(
                matches!(result, Err(StoreError::ContractViolation { .. })),
                "{mode}: {result:?}"
            );
            let unchanged = env
                .store
                .get_agent_snapshot(agent, Some(project), None)?
                .value;
            assert_eq!(unchanged.revision, 1);
            assert_eq!(unchanged.project_id, Some(project));
            assert_eq!(unchanged.role_version_id, before);
            let superseded: i64 = env.store.read_snapshot(|conn,_| Ok(conn.query_row("SELECT COUNT(*) FROM mission_assignments WHERE agent_id=?1 AND state='superseded'",[agent.to_string()],|r| r.get(0))?))?;
            assert_eq!(superseded, 0, "{mode}: refusal changed old assignment");
            let receipts: i64 = env.store.read_snapshot(|conn, _| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM command_receipts WHERE command_id=?1",
                    [CommandId::from_u128(0x7e002).to_string()],
                    |r| r.get(0),
                )?)
            })?;
            assert_eq!(receipts, 0, "{mode}: refusal committed a receipt");
        }
        env.store.shutdown()?;
    }
    Ok(())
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
            version: None,
            digest: None,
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

    // Refus Accept sur goal alors que la mission associée est encore active -> quiescence (E7).
    let non_quiescent_goal = env.store.record_goal_decision(RecordGoalDecisionRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(3031),
        request_id: RequestId::from_uuid(Uuid::from_u128(4031)),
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
        reason: "Mission non terminée".to_owned(),
    });
    match non_quiescent_goal {
        Err(err) => assert_eq!(err.reason_code(), Some(ReasonCode::DoneNotMet)),
        Ok(_) => return Err("attendu DoneNotMet (quiescence goal)".into()),
    }

    // RecordMissionDecision -> Accept -> succeeded (rend le goal quiescent).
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

    // Acceptation valide du goal une fois quiescent -> state = achieved.
    let goal_accept_req = RecordGoalDecisionRequest {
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
    };
    let goal_dec = env.store.record_goal_decision(goal_accept_req.clone())?;
    assert_eq!(
        goal_dec.resulting_subject_state.as_deref(),
        Some("achieved")
    );
    assert_eq!(
        goal_dec.decision.decision_kind,
        DomainDecisionKind::GoalDecision
    );

    // Rejeu idempotent avec un NOUVEAU request_id conserve resulting_subject_state (B1 + M4).
    let mut replay_goal_req = goal_accept_req;
    replay_goal_req.request_id = RequestId::from_uuid(Uuid::from_u128(4049));
    let goal_replayed = env.store.record_goal_decision(replay_goal_req)?;
    assert!(goal_replayed.replayed);
    assert_eq!(
        goal_replayed.decision.decision_id,
        goal_dec.decision.decision_id
    );
    assert_eq!(
        goal_replayed.resulting_subject_state.as_deref(),
        Some("achieved")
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

    // Peuple un run sur Projet Alpha + un second Projet Beta avec ses propres preuves pour
    // vérifier l'isolation stricte par projet/sujet (E5).
    let run_alpha = RunId::from_uuid(Uuid::from_u128(0x2101));
    let proj_beta = ProjectId::from_uuid(Uuid::from_u128(0x2201));
    let goal_beta = GoalId::from_uuid(Uuid::from_u128(0x2202));
    let mission_beta = MissionId::from_uuid(Uuid::from_u128(0x2203));
    let run_beta = RunId::from_uuid(Uuid::from_u128(0x2204));
    let wf_hash = publish_cas_fixture(&env.store, br#"{"workflow":"demo"}"#)?;
    let user_p = env.user_principal.clone();
    env.store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            tx.execute(
                "INSERT INTO workflow_versions(workflow_version_id, schema_version, visibility, content_hash, created_at_ms)
                 VALUES('wf.demo@1', 1, 'published', ?1, ?2)",
                params![wf_hash.as_prefixed_str(), now.as_i64()],
            )?;
            tx.execute(
                "INSERT INTO workflow_runs(run_id, mission_id, workflow_version_id, purpose, selection_reason, effective_bundle_hash, state, revision, started_at_ms)
                 VALUES(?1, ?2, 'wf.demo@1', 'operational', 'test', ?3, 'succeeded', 1, ?4)",
                params![run_alpha.to_string(), mission_id.to_string(), wf_hash.as_prefixed_str(), now.as_i64()],
            )?;
            tx.execute(
                "INSERT INTO projects(project_id, name, weight, state, revision, created_at_ms, updated_at_ms)
                 VALUES(?1, 'Projet Beta', 1, 'active', 1, ?2, ?2)",
                params![proj_beta.to_string(), now.as_i64()],
            )?;
            tx.execute(
                "INSERT INTO goals(goal_id, project_id, owner_kind, owner_user_id, owner_agent_id, owner_epoch, completion_policy, state, definition_ref, revision, created_at_ms)
                 VALUES(?1, ?2, 'user', ?3, NULL, 0, 'human', 'active', 'goal:beta', 1, ?4)",
                params![goal_beta.to_string(), proj_beta.to_string(), user_p, now.as_i64()],
            )?;
            tx.execute(
                "INSERT INTO missions(mission_id, goal_id, project_id, owner_kind, owner_user_id, owner_agent_id, completion_policy, leader_agent_id, worktree_id, state, revision)
                 VALUES(?1, ?2, ?3, 'user', ?4, NULL, 'human', NULL, NULL, 'active', 1)",
                params![mission_beta.to_string(), goal_beta.to_string(), proj_beta.to_string(), user_p],
            )?;
            tx.execute(
                "INSERT INTO workflow_runs(run_id, mission_id, workflow_version_id, purpose, selection_reason, effective_bundle_hash, state, revision, started_at_ms)
                 VALUES(?1, ?2, 'wf.demo@1', 'operational', 'test', ?3, 'succeeded', 1, ?4)",
                params![run_beta.to_string(), mission_beta.to_string(), wf_hash.as_prefixed_str(), now.as_i64()],
            )?;
            Ok(())
        })?;

    // Peupler des preuves distinctes sur Projet Alpha : claim + observation + judgment.
    let claim_hash = publish_cas_fixture(&env.store, br#"{"claim":"tests ok"}"#)?;
    let obs_hash = publish_cas_fixture(&env.store, br#"{"exit_code":0}"#)?;
    let judg_hash = publish_cas_fixture(&env.store, br#"{"verdict":"pass"}"#)?;
    let beta_hash = publish_cas_fixture(&env.store, br#"{"other_project":true}"#)?;
    let claim_id = Uuid::from_u128(0x2001);
    let obs_id = Uuid::from_u128(0x2002);
    let judg_id = Uuid::from_u128(0x2003);
    let beta_obs_id = Uuid::from_u128(0x2004);

    env.store.record_worker_claim(WorkerClaimRecord {
        evidence_id: claim_id,
        run_id: Some(run_alpha),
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
            run_id: Some(run_alpha),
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
            run_id: Some(run_alpha),
            expected_snapshot_ref: "snap-r1".to_owned(),
            claim_id,
            observation_ids: vec![obs_id],
            require_observation: true,
            object_hash: judg_hash,
            judge_principal_id: env.user_principal.clone(),
            judged_at_ms: TimestampMs::new(1_002),
            schema_version: 1,
        })?;
    // Preuve appartenant au Projet Beta (ne doit jamais fuiter dans le rapport de Projet Alpha).
    env.store
        .record_trusted_observation(TrustedObservationRecord {
            evidence_id: beta_obs_id,
            run_id: Some(run_beta),
            action_id: None,
            snapshot_ref: "snap-beta".to_owned(),
            object_hash: beta_hash,
            producer_id: env.service_principal.clone(),
            observed_at_ms: TimestampMs::new(1_003),
            schema_version: 1,
        })?;

    // 1. ReadEvidence sépare explicitement observations / claims / judgments.
    let ev_page = env.store.read_evidence(ReadEvidenceQuery {
        run_id: Some(run_alpha),
        ..Default::default()
    })?;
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
    let rep1_json: serde_json::Value = serde_json::from_str(
        got_rep
            .value
            .content_utf8
            .as_deref()
            .ok_or("contenu absent")?,
    )?;
    let ev_section = rep1_json
        .get("sections")
        .and_then(|s| s.get("evidence"))
        .ok_or("section evidence absente")?;
    // Isolation cross-projets (E5) : seule la preuve du Projet Alpha est comptée (pas Beta).
    assert_eq!(ev_section.get("observations_count"), Some(&json!(1)));
    assert_eq!(ev_section.get("claims_count"), Some(&json!(1)));
    assert_eq!(ev_section.get("judgments_count"), Some(&json!(1)));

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

    // S2 : deny_unknown_fields sur les enums internes InterruptionTarget et ExportBundleTarget.
    let unknown_interrupt: Result<InterruptionTarget, _> = serde_json::from_str(
        r#"{"kind": "run", "id": "00000000-0000-0000-0000-000000000001", "extra": 1}"#,
    );
    assert!(unknown_interrupt.is_err());

    let unknown_bundle: Result<ExportBundleTarget, _> = serde_json::from_str(
        r#"{"kind": "registry_version", "id": "role:global:global:a@1", "extra": true}"#,
    );
    assert!(unknown_bundle.is_err());

    // Vérifier aussi qu'un DraftId/RunId/InvocationId/ActionId restent bien typés.
    let _ = DraftId::from_uuid(Uuid::nil());
    let _ = RunId::from_uuid(Uuid::nil());
    let _ = InvocationId::from_uuid(Uuid::nil());
    let _ = ActionId::from_uuid(Uuid::nil());
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Tests adversaires B1/B2/B3/E1/E4/S4 : replay avec nouveau request_id, collision command_type, autorité obsolète et atomicité CAS"
)]
fn t_v1_store_2d_adversarial_idempotency_authority_and_atomic_cas() -> TestResult {
    let env = open_test_env()?;
    let (project_id, _, mission_id, _, n1_agent, _) = seed_project_goal_mission_agents(&env)?;
    let disc = seed_discovery_receipt(&env, 0x4001)?;

    // 1. Replay avec NOUVEAU request_id sur SendHumanMessage (B1/E1).
    let mut msg_req = SendHumanMessageRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(4101),
        request_id: RequestId::from_uuid(Uuid::from_u128(4201)),
        authority_generation: env.auth,
        conversation_id: None,
        project_id: Some(project_id),
        mission_id: Some(mission_id),
        subject_kind: ConversationSubjectKind::Mission,
        subject_id: mission_id.to_string(),
        title: Some("Fil retry".to_owned()),
        sender_principal_id: env.user_principal.clone(),
        recipient_agent_id: Some(n1_agent),
        audience: MessageAudience::Direct,
        body_text: "Message idempotent".to_owned(),
        attachments: Vec::new(),
        visible_to_n2: true,
        needs_processing: true,
        scheduled_invocation_id: None,
    };
    let m1 = env.store.send_human_message(msg_req.clone())?;
    msg_req.request_id = RequestId::from_uuid(Uuid::from_u128(4202));
    let m2 = env.store.send_human_message(msg_req.clone())?;
    assert!(m2.replayed);
    assert_eq!(m2.message.message_id, m1.message.message_id);
    assert_eq!(m2.receipt.receipt_id, m1.receipt.receipt_id);

    // 2. StaleAuthorityGeneration rejeté AVANT idempotence même avec un command_id déjà connu.
    let stale_auth = AuthorityGeneration::from_uuid(Uuid::from_u128(0xdead_beef));
    let mut stale_req = msg_req;
    stale_req.authority_generation = stale_auth;
    assert!(matches!(
        env.store.send_human_message(stale_req),
        Err(StoreError::StaleAuthorityGeneration { .. })
    ));

    // 3. Replay avec NOUVEAU request_id sur CreateGuidedSetupDraft + atomicité CAS sur échec SaveGuidedSetupDraft (E4/S4).
    let doc = GuidedSetupDocument {
        goal_title: "Test CAS".to_owned(),
        goal_criteria: vec!["OK".to_owned()],
        sources: vec!["a.csv".to_owned()],
        parameters: json!({}),
        model_policy: GuidedModelPolicy::Forbidden,
        completion_policy: CompletionPolicy::Mechanical,
        provider_profile_ref: None,
        budget_limit_micros: None,
        policy_refs: Vec::new(),
        universal_llm_judge_requested: false,
        source_draft_id: None,
    };
    let mut g_req = CreateGuidedSetupDraftRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(4102),
        request_id: RequestId::from_uuid(Uuid::from_u128(4203)),
        authority_generation: env.auth,
        draft_id: None,
        name: "Brouillon CAS".to_owned(),
        project_id: Some(project_id),
        template_version_id: "template.reconcile-csv@1".to_owned(),
        document: doc.clone(),
    };
    let g1 = env.store.create_guided_setup_draft(g_req.clone())?;
    g_req.request_id = RequestId::from_uuid(Uuid::from_u128(4204));
    let g2 = env.store.create_guided_setup_draft(g_req)?;
    assert!(g2.replayed);
    assert_eq!(g2.draft.draft_id, g1.draft.draft_id);

    let refs_before: i64 = env.store.read_snapshot(|conn, _| {
        conn.query_row("SELECT COUNT(*) FROM object_references", [], |r| r.get(0))
            .map_err(StoreError::from)
    })?;
    let mut doc_new = doc;
    doc_new.goal_title = "Contenu modifié en échec de révision".to_owned();
    let failed_save = env
        .store
        .save_guided_setup_draft(SaveGuidedSetupDraftRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(4103),
            request_id: RequestId::from_uuid(Uuid::from_u128(4205)),
            authority_generation: env.auth,
            draft_id: g1.draft.draft_id,
            expected_revision: Revision::new(99),
            name: None,
            project_id: None,
            document: doc_new,
        });
    assert!(matches!(
        failed_save,
        Err(StoreError::RevisionConflict { .. })
    ));
    let (refs_after, active_pins): (i64, i64) = env.store.read_snapshot(|conn, _| {
        let r: i64 = conn.query_row("SELECT COUNT(*) FROM object_references", [], |row| {
            row.get(0)
        })?;
        let p: i64 = conn.query_row(
            "SELECT COUNT(*) FROM object_pins WHERE state != 'released'",
            [],
            |row| row.get(0),
        )?;
        Ok((r, p))
    })?;
    assert_eq!(
        refs_after, refs_before,
        "E4: aucun object_references ne doit être publié si la transaction writer échoue"
    );
    assert_eq!(
        active_pins, 0,
        "S4: le pin CAS stagé doit être libéré sur échec transactionnel"
    );

    // 4. Collision de command_type interdite (B2) : CreateRoleDraft vs CreateSkillDraft et Deprecate vs Revoke.
    let bundle_doc = RegistryBundleDocument {
        title: "Rôle collision".to_owned(),
        instructions_markdown: "# Rôle".to_owned(),
        contract: json!({}),
        permissions: vec!["fs:read".to_owned()],
        dependencies: Vec::new(),
        metadata: json!({}),
    };
    let role_req = CreateRegistryDraftRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(4104),
        request_id: RequestId::from_uuid(Uuid::from_u128(4206)),
        authority_generation: env.auth,
        draft_id: None,
        project_id: Some(project_id),
        scope_kind: RegistryScopeKind::Project,
        scope_owner_key: project_id.to_string(),
        entry_id: "entry.shared.name".to_owned(),
        document: bundle_doc,
    };
    let rd1 = env.store.create_role_draft(role_req.clone())?;
    let mut role_replay = role_req.clone();
    role_replay.request_id = RequestId::from_uuid(Uuid::from_u128(4207));
    let rd2 = env.store.create_role_draft(role_replay)?;
    assert!(rd2.replayed);
    assert_eq!(rd2.draft.draft_id, rd1.draft.draft_id);

    // Même command_id sur CreateSkillDraft -> IdempotencyConflict !
    let cross_kind = env.store.create_skill_draft(role_req);
    assert!(matches!(
        cross_kind,
        Err(StoreError::IdempotencyConflict { .. })
    ));

    let val_r = env.store.validate_role(ValidateRegistryDraftRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(4105),
        request_id: RequestId::from_uuid(Uuid::from_u128(4208)),
        authority_generation: env.auth,
        project_id: Some(project_id),
        draft_id: rd1.draft.draft_id,
        expected_revision: Revision::new(1),
    })?;
    let mut pub_req = PublishRegistryVersionRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(4106),
        request_id: RequestId::from_uuid(Uuid::from_u128(4209)),
        authority_generation: env.auth,
        project_id: Some(project_id),
        draft_id: rd1.draft.draft_id,
        expected_draft_revision: Revision::new(1),
        expected_content_hash: rd1.draft.content_hash,
        expected_previous_version: 0,
        author_principal_id: env.user_principal.clone(),
        discovery_receipt_id: disc,
        evaluation_report_id: val_r.report.evaluation_report_id,
        allow_permission_expansion: false,
    };
    let pv1 = env.store.publish_role_version(pub_req.clone())?;
    pub_req.request_id = RequestId::from_uuid(Uuid::from_u128(4210));
    let pv2 = env.store.publish_role_version(pub_req)?;
    assert!(pv2.replayed);
    assert_eq!(
        pv2.version.registry_version_id,
        pv1.version.registry_version_id
    );

    // DeprecateRoleVersion puis même command_id sur RevokeRoleVersion -> IdempotencyConflict !
    let change_req = ChangeVersionStateRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(4107),
        request_id: RequestId::from_uuid(Uuid::from_u128(4211)),
        authority_generation: env.auth,
        project_id: Some(project_id),
        registry_version_id: pv1.version.registry_version_id.clone(),
        reason: "Obsolète".to_owned(),
    };
    let _ = env.store.deprecate_role_version(change_req.clone())?;
    assert!(matches!(
        env.store.revoke_role_version(change_req),
        Err(StoreError::IdempotencyConflict { .. })
    ));

    // 5. Replay avec NOUVEAU request_id sur CreateReportSnapshot, ExportReport et ExportBundle (B1/B3).
    let mut rep_req = CreateReportSnapshotRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(4108),
        request_id: RequestId::from_uuid(Uuid::from_u128(4212)),
        authority_generation: env.auth,
        project_id: Some(project_id),
        subject_kind: "mission".to_owned(),
        subject_id: mission_id.to_string(),
        boundary: REPORT_BOUNDARY_CURRENT_SNAPSHOT.to_owned(),
        sections: vec!["outcome".to_owned()],
        format: ReportFormat::Json,
        created_by_principal_id: env.user_principal.clone(),
    };
    let r1 = env.store.create_report_snapshot(rep_req.clone())?;
    rep_req.request_id = RequestId::from_uuid(Uuid::from_u128(4213));
    let r2 = env.store.create_report_snapshot(rep_req)?;
    assert!(r2.replayed);
    assert_eq!(r2.report.report_id, r1.report.report_id);

    let mut report_export_req = ExportReportRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(4109),
        request_id: RequestId::from_uuid(Uuid::from_u128(4214)),
        authority_generation: env.auth,
        report_id: r1.report.report_id,
        format: ReportFormat::Markdown,
        destination_kind: "client_stream".to_owned(),
    };
    let er1 = env.store.export_report(report_export_req.clone())?;
    report_export_req.request_id = RequestId::from_uuid(Uuid::from_u128(4215));
    let er2 = env.store.export_report(report_export_req)?;
    assert!(er2.replayed);
    assert_eq!(er2.export_id, er1.export_id);
    assert_eq!(er2.artifact_hash, er1.artifact_hash);

    let mut bundle_export_req = ExportBundleRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(4110),
        request_id: RequestId::from_uuid(Uuid::from_u128(4216)),
        authority_generation: env.auth,
        project_id: Some(project_id),
        target: ExportBundleTarget::RegistryVersion(pv1.version.registry_version_id),
        destination_kind: "client_stream".to_owned(),
    };
    let eb1 = env.store.export_bundle(bundle_export_req.clone())?;
    bundle_export_req.request_id = RequestId::from_uuid(Uuid::from_u128(4217));
    let eb2 = env.store.export_bundle(bundle_export_req)?;
    assert!(eb2.replayed);
    assert_eq!(eb2.export_id, eb1.export_id);
    assert_eq!(eb2.artifact_hash, eb1.artifact_hash);

    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Tests adversaires E6/E8/S8/M3 sur conversations, mailbox N+2, mode forbidden, cycles transitifs et révisions Goal/Mission"
)]
fn t_v1_store_2d_adversarial_conversations_reassignment_mailbox_forbidden() -> TestResult {
    let env = open_test_env()?;
    let (project_id, goal_id, mission_id, n2_agent, n1_agent, n0_agent) =
        seed_project_goal_mission_agents(&env)?;

    // 1. SendHumanMessage avec visible_to_n2 = true alimente atomiquement `mailbox_items` pour N+2 (E6).
    let sent = env.store.send_human_message(SendHumanMessageRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(5101),
        request_id: RequestId::from_uuid(Uuid::from_u128(5201)),
        authority_generation: env.auth,
        conversation_id: None,
        project_id: Some(project_id),
        mission_id: Some(mission_id),
        subject_kind: ConversationSubjectKind::Mission,
        subject_id: mission_id.to_string(),
        title: Some("Mailbox N+2".to_owned()),
        sender_principal_id: env.user_principal.clone(),
        recipient_agent_id: Some(n1_agent),
        audience: MessageAudience::Direct,
        body_text: "Alerte N+2".to_owned(),
        attachments: Vec::new(),
        visible_to_n2: true,
        needs_processing: true,
        scheduled_invocation_id: None,
    })?;
    let mailbox_count: i64 = env.store.read_snapshot(|conn, _| {
        conn.query_row(
            "SELECT COUNT(*) FROM mailbox_items WHERE recipient_agent_id = ?1 AND visibility = 'n2_visible'",
            [n2_agent.to_string()],
            |r| r.get(0),
        )
        .map_err(StoreError::from)
    })?;
    assert_eq!(
        mailbox_count, 1,
        "E6: un message visible_to_n2 doit créer une entrée mailbox_items vers l'agent N+2"
    );

    // 2. Cohérence conversation_id existante : refus si subject_id diverge (E6).
    let mismatch_conv = env.store.send_human_message(SendHumanMessageRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(5102),
        request_id: RequestId::from_uuid(Uuid::from_u128(5202)),
        authority_generation: env.auth,
        conversation_id: Some(sent.conversation.conversation_id),
        project_id: Some(project_id),
        mission_id: Some(mission_id),
        subject_kind: ConversationSubjectKind::Mission,
        subject_id: "autre-sujet".to_owned(),
        title: None,
        sender_principal_id: env.user_principal.clone(),
        recipient_agent_id: Some(n1_agent),
        audience: MessageAudience::Direct,
        body_text: "Incohérent".to_owned(),
        attachments: Vec::new(),
        visible_to_n2: false,
        needs_processing: false,
        scheduled_invocation_id: None,
    });
    assert!(matches!(
        mismatch_conv,
        Err(StoreError::InvalidArgument { .. })
    ));

    // 3. Sous run `forbidden`, scheduled_invocation_id = Some(...) est refusé (`MODEL_CALLS_FORBIDDEN`, E6).
    let wf_hash = publish_cas_fixture(&env.store, br#"{"wf":"forb"}"#)?;
    let disc_forb = seed_discovery_receipt(&env, 0x5309)?;
    let run_forb = RunId::from_uuid(Uuid::from_u128(0x5301));
    let receipt_seed = sent.receipt.receipt_id;
    let eval_seed = Uuid::from_u128(0x5303);
    let user_p_forb = env.user_principal.clone();
    env.store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            tx.execute(
                "INSERT INTO registry_entries(entry_kind, scope_kind, scope_owner_key, entry_id, state, revision)
                 VALUES('automation', 'global', 'global', 'auto.forb', 'active', 1)",
                [],
            )?;
            tx.execute(
                "INSERT INTO evaluation_reports(evaluation_report_id, subject_kind, subject_id, required_checks, judge_policy, result, content_hash, created_at_ms)
                 VALUES(?1, 'automation', 'auto.forb', '[]', 'test', 'passed', ?2, ?3)",
                params![eval_seed.to_string(), wf_hash.as_prefixed_str(), now.as_i64()],
            )?;
            tx.execute(
                "INSERT INTO registry_versions(registry_version_id, entry_kind, scope_kind, scope_owner_key, entry_id, version, schema_version, content_hash, publication_state, author_principal_id, discovery_receipt_id, evaluation_report_id, published_at_ms)
                 VALUES('automation:global:global:auto.forb@1', 'automation', 'global', 'global', 'auto.forb', 1, 1, ?1, 'published', ?2, ?3, ?4, ?5)",
                params![
                    wf_hash.as_prefixed_str(),
                    user_p_forb,
                    disc_forb.to_string(),
                    eval_seed.to_string(),
                    now.as_i64(),
                ],
            )?;
            tx.execute(
                "INSERT INTO workflow_versions(workflow_version_id, schema_version, visibility, content_hash, created_at_ms)
                 VALUES('wf.forb@1', 1, 'published', ?1, ?2)",
                params![wf_hash.as_prefixed_str(), now.as_i64()],
            )?;
            tx.execute(
                "INSERT INTO automation_versions(automation_version_id, registry_version_id, parameter_schema_hash, content_hash)
                 VALUES('auto@1', 'automation:global:global:auto.forb@1', ?1, ?1)",
                params![wf_hash.as_prefixed_str()],
            )?;
            tx.execute(
                "INSERT INTO automation_version_modes(automation_version_id, automation_mode, workflow_version_id, model_policy, driver_manifest_hash, contract_manifest_hash)
                 VALUES('auto@1', 'replay', 'wf.forb@1', 'forbidden', ?1, ?1)",
                params![wf_hash.as_prefixed_str()],
            )?;
            tx.execute(
                "INSERT INTO workflow_runs(run_id, mission_id, workflow_version_id, purpose, selection_reason, effective_bundle_hash, state, revision, started_at_ms)
                 VALUES(?1, ?2, 'wf.forb@1', 'operational', 'test', ?3, 'running', 1, ?4)",
                params![run_forb.to_string(), mission_id.to_string(), wf_hash.as_prefixed_str(), now.as_i64()],
            )?;
            tx.execute(
                "INSERT INTO source_bindings(source_binding_id, project_id, kind, target_ref, state, revision, created_at_ms)
                 VALUES('sb-1', ?1, 'csv', 'file:a.csv', 'active', 1, ?2)",
                params![project_id.to_string(), now.as_i64()],
            )?;
            tx.execute(
                "INSERT INTO automation_data_revisions(data_revision_id, source_binding_id, schema_hash, parser_profile_hash, content_hash, row_count, validation_receipt_id, created_at_ms)
                 VALUES('dr-1', 'sb-1', ?1, ?1, ?1, 1, ?2, ?3)",
                params![wf_hash.as_prefixed_str(), receipt_seed.to_string(), now.as_i64()],
            )?;
            tx.execute(
                "INSERT INTO automation_runs(run_id, automation_version_id, data_revision_id, automation_mode, model_policy, driver_manifest_hash)
                 VALUES(?1, 'auto@1', 'dr-1', 'replay', 'forbidden', ?2)",
                params![run_forb.to_string(), wf_hash.as_prefixed_str()],
            )?;
            Ok(())
        })?;

    let forbidden_inv = env.store.send_human_message(SendHumanMessageRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(5103),
        request_id: RequestId::from_uuid(Uuid::from_u128(5203)),
        authority_generation: env.auth,
        conversation_id: None,
        project_id: Some(project_id),
        mission_id: Some(mission_id),
        subject_kind: ConversationSubjectKind::Mission,
        subject_id: mission_id.to_string(),
        title: None,
        sender_principal_id: env.user_principal.clone(),
        recipient_agent_id: Some(n1_agent),
        audience: MessageAudience::Direct,
        body_text: "Tenter invocation sous forbidden".to_owned(),
        attachments: Vec::new(),
        visible_to_n2: true,
        needs_processing: true,
        scheduled_invocation_id: Some(InvocationId::from_uuid(Uuid::from_u128(0x5399))),
    });
    match forbidden_inv {
        Err(err) => assert_eq!(err.reason_code(), Some(ReasonCode::ModelCallsForbidden)),
        Ok(_) => return Err("attendu ModelCallsForbidden".into()),
    }

    // 4. RequestAgentReassignment : cycle transitif A -> B -> A refusé (`DependencyCycle`, E8).
    let cycle_err = env
        .store
        .request_agent_reassignment(RequestAgentReassignmentRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(5104),
            request_id: RequestId::from_uuid(Uuid::from_u128(5204)),
            authority_generation: env.auth,
            agent_id: n2_agent,
            expected_revision: Revision::new(1),
            new_organization_parent_id: Some(n0_agent),
            new_project_id: Some(project_id),
            target_mission_id: None,
            role_version_id: None,
            scope_id: None,
            scope_revision: None,
            drain_policy: ReassignmentDrainPolicy::SafePoint,
            reason: "Cycle transitif N+2 -> N -> N+1 -> N+2".to_owned(),
        });
    match cycle_err {
        Err(err) => assert_eq!(err.reason_code(), Some(ReasonCode::DependencyCycle)),
        Ok(_) => return Err("attendu DependencyCycle sur cycle transitif".into()),
    }

    // Hiérarchie invalide sans cycle (N+2 sous un autre N+1 indépendant -> refus).
    let other_n1 = AgentId::from_uuid(Uuid::from_u128(0x5401));
    env.store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            tx.execute(
                "INSERT INTO agents(agent_id, level, organization_parent_id, created_by_agent_id, project_id, state, revision)
                 VALUES(?1, 'N+1', NULL, NULL, ?2, 'active', 1)",
                params![other_n1.to_string(), project_id.to_string()],
            )?;
            Ok(())
        })?;
    let bad_level = env
        .store
        .request_agent_reassignment(RequestAgentReassignmentRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(5105),
            request_id: RequestId::from_uuid(Uuid::from_u128(5205)),
            authority_generation: env.auth,
            agent_id: n2_agent,
            expected_revision: Revision::new(1),
            new_organization_parent_id: Some(other_n1),
            new_project_id: Some(project_id),
            target_mission_id: None,
            role_version_id: None,
            scope_id: None,
            scope_revision: None,
            drain_policy: ReassignmentDrainPolicy::SafePoint,
            reason: "N+2 ne peut avoir un parent N+1".to_owned(),
        });
    assert!(matches!(bad_level, Err(StoreError::InvalidArgument { .. })));

    // 5. ReviseGoal : interdit active -> draft et owner_agent sans owner_agent_id (M3).
    let back_to_draft = env.store.revise_goal(ReviseGoalRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(5106),
        request_id: RequestId::from_uuid(Uuid::from_u128(5206)),
        authority_generation: env.auth,
        goal_id,
        expected_revision: Revision::new(1),
        definition_ref: None,
        completion_policy: None,
        state: Some(GoalStatePatch::Draft),
        reason: "Retour draft interdit".to_owned(),
    });
    assert!(matches!(
        back_to_draft,
        Err(StoreError::ContractViolation { .. })
    ));

    let owner_agent_missing = env.store.revise_goal(ReviseGoalRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(5107),
        request_id: RequestId::from_uuid(Uuid::from_u128(5207)),
        authority_generation: env.auth,
        goal_id,
        expected_revision: Revision::new(1),
        definition_ref: None,
        completion_policy: Some(CompletionPolicy::OwnerAgent),
        state: None,
        reason: "Sans owner_agent_id".to_owned(),
    });
    assert!(matches!(
        owner_agent_missing,
        Err(StoreError::ContractViolation { .. })
    ));

    let mission_owner_missing = env.store.revise_mission(ReviseMissionRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(5108),
        request_id: RequestId::from_uuid(Uuid::from_u128(5208)),
        authority_generation: env.auth,
        mission_id,
        expected_revision: Revision::new(1),
        goal_id: None,
        completion_policy: Some(CompletionPolicy::OwnerAgent),
        leader_agent_id: None,
        worktree_id: None,
        reason: "Sans owner_agent_id".to_owned(),
    });
    assert!(matches!(
        mission_owner_missing,
        Err(StoreError::ContractViolation { .. })
    ));

    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Tests adversaires E7/S7 sur quiescence des runs et vérification stricte d'autorité agent"
)]
fn t_v1_store_2d_adversarial_decisions_quiescence_and_authority() -> TestResult {
    let env = open_test_env()?;
    let (project_id, goal_id, mission_id, _, n1_agent, _) = seed_project_goal_mission_agents(&env)?;

    // Run actif sur mission_id : bloque RecordMissionDecision(Accept | Fail) (E7).
    let wf_hash = publish_cas_fixture(&env.store, br#"{"wf":"q"}"#)?;
    let running_id = RunId::from_uuid(Uuid::from_u128(0x6101));
    let spoof_principal = format!("evil-prefix-{n1_agent}");
    let valid_agent_principal = format!("agent:{n1_agent}");
    let spoof_clone = spoof_principal.clone();
    let valid_clone = valid_agent_principal.clone();
    env.store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            tx.execute(
                "INSERT INTO workflow_versions(workflow_version_id, schema_version, visibility, content_hash, created_at_ms)
                 VALUES('wf.q@1', 1, 'published', ?1, ?2)",
                params![wf_hash.as_prefixed_str(), now.as_i64()],
            )?;
            tx.execute(
                "INSERT INTO workflow_runs(run_id, mission_id, workflow_version_id, purpose, selection_reason, effective_bundle_hash, state, revision, started_at_ms)
                 VALUES(?1, ?2, 'wf.q@1', 'operational', 'test', ?3, 'running', 1, ?4)",
                params![running_id.to_string(), mission_id.to_string(), wf_hash.as_prefixed_str(), now.as_i64()],
            )?;
            tx.execute(
                "INSERT INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
                 VALUES(?1, 'agent', 'actor-spoof', 'active', ?2)",
                params![spoof_clone, now.as_i64()],
            )?;
            tx.execute(
                "INSERT INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
                 VALUES(?1, 'agent', 'actor-real-n1', 'active', ?2)",
                params![valid_clone, now.as_i64()],
            )?;
            Ok(())
        })?;

    // 1. owner_epoch != 0 refusé même sans ligne mission_assignments active (E7).
    let bad_epoch = env
        .store
        .record_mission_decision(RecordMissionDecisionRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(6101),
            request_id: RequestId::from_uuid(Uuid::from_u128(6201)),
            authority_generation: env.auth,
            mission_id,
            expected_revision: Revision::new(1),
            criteria_revision: Revision::new(1),
            reviewed_revision: Revision::new(1),
            owner_epoch: 5,
            verdict: ClosureVerdict::Accept,
            criteria_satisfied: true,
            evidence_bundle_id: None,
            decided_by_principal_id: env.user_principal.clone(),
            human_override: false,
            reason: "Epoch inexistant".to_owned(),
        });
    match bad_epoch {
        Err(err) => assert_eq!(err.reason_code(), Some(ReasonCode::OwnerEpochChanged)),
        Ok(_) => return Err("attendu OwnerEpochChanged sans mission_assignments".into()),
    }

    // 2. Accept/Fail refusés tant qu'un workflow_run est actif (E7).
    let non_quiescent = env
        .store
        .record_mission_decision(RecordMissionDecisionRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(6102),
            request_id: RequestId::from_uuid(Uuid::from_u128(6202)),
            authority_generation: env.auth,
            mission_id,
            expected_revision: Revision::new(1),
            criteria_revision: Revision::new(1),
            reviewed_revision: Revision::new(1),
            owner_epoch: 0,
            verdict: ClosureVerdict::Fail,
            criteria_satisfied: true,
            evidence_bundle_id: None,
            decided_by_principal_id: env.user_principal.clone(),
            human_override: false,
            reason: "Run encore en cours".to_owned(),
        });
    match non_quiescent {
        Err(err) => assert_eq!(err.reason_code(), Some(ReasonCode::DoneNotMet)),
        Ok(_) => return Err("attendu DoneNotMet (run non quiescent)".into()),
    }

    // 3. Anti-usurpation S7 : un principal qui termine seulement par owner_agent_id est rejeté.
    let agent_mission = MissionId::from_uuid(Uuid::from_u128(0x6199));
    env.store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            tx.execute(
                "INSERT INTO missions(mission_id, goal_id, project_id, owner_kind, owner_user_id, owner_agent_id, completion_policy, leader_agent_id, worktree_id, state, revision)
                 VALUES(?1, ?2, ?3, 'agent', NULL, ?4, 'owner_agent', ?4, NULL, 'active', 1)",
                params![agent_mission.to_string(), goal_id.to_string(), project_id.to_string(), n1_agent.to_string()],
            )?;
            Ok(())
        })?;

    let spoofed = env
        .store
        .record_mission_decision(RecordMissionDecisionRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(6103),
            request_id: RequestId::from_uuid(Uuid::from_u128(6203)),
            authority_generation: env.auth,
            mission_id: agent_mission,
            expected_revision: Revision::new(1),
            criteria_revision: Revision::new(1),
            reviewed_revision: Revision::new(1),
            owner_epoch: 0,
            verdict: ClosureVerdict::Accept,
            criteria_satisfied: true,
            evidence_bundle_id: None,
            decided_by_principal_id: spoof_principal,
            human_override: false,
            reason: "Usurpation suffixe".to_owned(),
        });
    match spoofed {
        Err(err) => assert_eq!(
            err.reason_code(),
            Some(ReasonCode::DecisionAuthorityRequired)
        ),
        Ok(_) => return Err("attendu DecisionAuthorityRequired contre ends_with".into()),
    }

    // Principal exact `agent:<owner_agent_id>` accepté.
    let legit = env
        .store
        .record_mission_decision(RecordMissionDecisionRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(6104),
            request_id: RequestId::from_uuid(Uuid::from_u128(6204)),
            authority_generation: env.auth,
            mission_id: agent_mission,
            expected_revision: Revision::new(1),
            criteria_revision: Revision::new(1),
            reviewed_revision: Revision::new(1),
            owner_epoch: 0,
            verdict: ClosureVerdict::Accept,
            criteria_satisfied: true,
            evidence_bundle_id: None,
            decided_by_principal_id: valid_agent_principal,
            human_override: false,
            reason: "Décision propriétaire légitime".to_owned(),
        })?;
    assert_eq!(legit.resulting_subject_state.as_deref(), Some("succeeded"));

    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Tests adversaires E2/E3/S6 : rédaction de secrets sur ExportReport et ExportBundle, échappement HTML et empreintes post-rédaction"
)]
fn t_v1_store_2d_adversarial_reports_redaction_html_escape_and_bundle_digest() -> TestResult {
    let env = open_test_env()?;
    let (project_id, _, _, _, _, _) = seed_project_goal_mission_agents(&env)?;
    let disc = seed_discovery_receipt(&env, 0x7001)?;

    // 1. Rapport contenant XSS + secrets inline dans subject_id.
    let nasty_subject = "<script>alert('xss')</script> Bearer secretTok9999 sk-live-abcd1234";
    let html_rep = env
        .store
        .create_report_snapshot(CreateReportSnapshotRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(7101),
            request_id: RequestId::from_uuid(Uuid::from_u128(7201)),
            authority_generation: env.auth,
            project_id: Some(project_id),
            subject_kind: "mission".to_owned(),
            subject_id: nasty_subject.to_owned(),
            boundary: REPORT_BOUNDARY_CURRENT_SNAPSHOT.to_owned(),
            sections: vec!["outcome".to_owned()],
            format: ReportFormat::Html,
            created_by_principal_id: env.user_principal.clone(),
        })?;
    let html_detail = env.store.get_report_snapshot(html_rep.report.report_id)?;
    let html_body = html_detail.value.content_utf8.ok_or("html absent")?;
    assert!(
        !html_body.contains("<script>"),
        "S6: balise script doit être échappée"
    );
    assert!(html_body.contains("&lt;script&gt;"));

    // 2. Rapport JSON exporté en HTML : rédaction réelle + conversion de format (E2).
    let json_rep = env
        .store
        .create_report_snapshot(CreateReportSnapshotRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(7102),
            request_id: RequestId::from_uuid(Uuid::from_u128(7202)),
            authority_generation: env.auth,
            project_id: Some(project_id),
            subject_kind: "mission".to_owned(),
            subject_id: nasty_subject.to_owned(),
            boundary: REPORT_BOUNDARY_CURRENT_SNAPSHOT.to_owned(),
            sections: vec!["outcome".to_owned()],
            format: ReportFormat::Json,
            created_by_principal_id: env.user_principal.clone(),
        })?;

    let exp_html = env.store.export_report(ExportReportRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(7103),
        request_id: RequestId::from_uuid(Uuid::from_u128(7203)),
        authority_generation: env.auth,
        report_id: json_rep.report.report_id,
        format: ReportFormat::Html,
        destination_kind: "client_stream".to_owned(),
    })?;
    let exp_html_bytes = env
        .store
        .read_verified_object_bytes(exp_html.artifact_hash)?;
    let exp_html_json: serde_json::Value = serde_json::from_slice(&exp_html_bytes)?;
    let exported_html_str = exp_html_json
        .get("report_content")
        .and_then(serde_json::Value::as_str)
        .ok_or("report_content absent")?;
    assert!(exported_html_str.starts_with("<!doctype html>"));
    assert!(!exported_html_str.contains("<script>"));
    assert!(!exported_html_str.contains("secretTok9999"));
    assert!(!exported_html_str.contains("sk-live-abcd1234"));
    assert!(exported_html_str.contains("[REDACTED]"));
    let mf_html = exp_html.manifest_files.first().ok_or("manifest vide")?;
    assert_eq!(
        mf_html.sha256,
        Sha256Digest::from_bytes(exported_html_str.as_bytes())
    );
    assert_eq!(mf_html.byte_length, u64::try_from(exported_html_str.len())?);

    // 3. ExportBundle sur skill contenant PEM, URL credentials, Bearer, sk- et clés authorization/cookie (E3).
    let secret_skill_doc = RegistryBundleDocument {
        title: "Skill secrets".to_owned(),
        instructions_markdown: "Auth: Bearer tok_supersecret999\nKey: sk-proj-abcdef123456\nDB: https://admin:hunter2@db.internal/prod\n-----BEGIN RSA PRIVATE KEY-----\nMIIE_SECRET_BODY\n-----END RSA PRIVATE KEY-----\n".to_owned(),
        contract: json!({}),
        permissions: vec!["fs:read".to_owned()],
        dependencies: Vec::new(),
        metadata: json!({
            "authorization": "Basic dXNlcjpwYXNz",
            "cookie": "session=xyz123",
            "safe": "ok"
        }),
    };
    let sd = env.store.create_skill_draft(CreateRegistryDraftRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(7104),
        request_id: RequestId::from_uuid(Uuid::from_u128(7204)),
        authority_generation: env.auth,
        draft_id: None,
        project_id: Some(project_id),
        scope_kind: RegistryScopeKind::Project,
        scope_owner_key: project_id.to_string(),
        entry_id: "skill.secret.leak".to_owned(),
        document: secret_skill_doc,
    })?;
    let sval = env.store.validate_skill(ValidateRegistryDraftRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(7105),
        request_id: RequestId::from_uuid(Uuid::from_u128(7205)),
        authority_generation: env.auth,
        project_id: Some(project_id),
        draft_id: sd.draft.draft_id,
        expected_revision: Revision::new(1),
    })?;
    let sver = env
        .store
        .publish_skill_version(PublishRegistryVersionRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(7106),
            request_id: RequestId::from_uuid(Uuid::from_u128(7206)),
            authority_generation: env.auth,
            project_id: Some(project_id),
            draft_id: sd.draft.draft_id,
            expected_draft_revision: Revision::new(1),
            expected_content_hash: sd.draft.content_hash,
            expected_previous_version: 0,
            author_principal_id: env.user_principal.clone(),
            discovery_receipt_id: disc,
            evaluation_report_id: sval.report.evaluation_report_id,
            allow_permission_expansion: false,
        })?;
    let exp_b = env.store.export_bundle(ExportBundleRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(7107),
        request_id: RequestId::from_uuid(Uuid::from_u128(7207)),
        authority_generation: env.auth,
        project_id: Some(project_id),
        target: ExportBundleTarget::RegistryVersion(sver.version.registry_version_id),
        destination_kind: "client_stream".to_owned(),
    })?;
    let exp_b_bytes = env.store.read_verified_object_bytes(exp_b.artifact_hash)?;
    let exp_b_text = String::from_utf8(exp_b_bytes.clone())?;
    for forbidden in [
        "tok_supersecret999",
        "sk-proj-abcdef123456",
        "hunter2",
        "MIIE_SECRET_BODY",
        "dXNlcjpwYXNz",
        "session=xyz123",
    ] {
        assert!(
            !exp_b_text.contains(forbidden),
            "E3: secret '{forbidden}' a fuité dans ExportBundle"
        );
    }
    let exp_b_json: serde_json::Value = serde_json::from_slice(&exp_b_bytes)?;
    let bundle_content = exp_b_json
        .get("bundle_content")
        .ok_or("bundle_content absent")?;
    let redacted_bundle_bytes = unleash_protocol::canonicalize_to_vec(bundle_content)?;
    let mf_bundle = exp_b.manifest_files.first().ok_or("manifest bundle vide")?;
    assert_eq!(
        mf_bundle.sha256,
        Sha256Digest::from_bytes(&redacted_bundle_bytes),
        "E3: manifest_files[0].sha256 doit correspondre au contenu APRÈS rédaction"
    );
    assert_eq!(
        mf_bundle.byte_length,
        u64::try_from(redacted_bundle_bytes.len())?
    );

    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Tests adversaires M1/M2 sur guided_setup et registry_studio"
)]
fn t_v1_store_2d_adversarial_guided_setup_and_studio_edge_cases() -> TestResult {
    let env = open_test_env()?;
    let (project_id, _, _, _, _, _) = seed_project_goal_mission_agents(&env)?;

    // === M1 : Guided Setup ===
    // 1. owner_agent rejeté à la validation (`OWNER_AGENT_REQUIRED`) + provider_profile manquant dans preview ET validation.
    let doc_bad = GuidedSetupDocument {
        goal_title: "Supervisé".to_owned(),
        goal_criteria: vec!["Rapport validé".to_owned()],
        sources: Vec::new(),
        parameters: json!({}),
        model_policy: GuidedModelPolicy::AllowedBounded,
        completion_policy: CompletionPolicy::OwnerAgent,
        provider_profile_ref: Some("prof.missing@1".to_owned()),
        budget_limit_micros: Some(1_000_000),
        policy_refs: Vec::new(),
        universal_llm_judge_requested: false,
        source_draft_id: None,
    };
    let gd = env
        .store
        .create_guided_setup_draft(CreateGuidedSetupDraftRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(8101),
            request_id: RequestId::from_uuid(Uuid::from_u128(8201)),
            authority_generation: env.auth,
            draft_id: None,
            name: "M1 test".to_owned(),
            project_id: Some(project_id),
            template_version_id: "template.supervised-report@1".to_owned(),
            document: doc_bad,
        })?;
    let prev = env.store.get_setup_preview(gd.draft.draft_id)?;
    assert!(
        prev.value
            .missing_prerequisites
            .iter()
            .any(|p| p == "provider_profile:prof.missing@1"),
        "M1: provider_profile manquant doit apparaître dans GetSetupPreview"
    );
    let val_bad = env
        .store
        .validate_guided_setup(ValidateGuidedSetupRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(8102),
            request_id: RequestId::from_uuid(Uuid::from_u128(8202)),
            authority_generation: env.auth,
            draft_id: gd.draft.draft_id,
            expected_revision: Revision::new(1),
        })?;
    assert_eq!(val_bad.validation.status, GuidedValidationStatus::Invalid);
    assert!(
        val_bad
            .validation
            .diagnostics
            .iter()
            .any(|d| d.code == "OWNER_AGENT_REQUIRED")
    );
    assert_eq!(val_bad.validation.preview_digest, prev.value.preview_digest);

    // 2. ApplyGuidedSetup refuse un principal inactif même sur réutilisation d'une application existante (M1).
    let ok_doc = GuidedSetupDocument {
        goal_title: "OK".to_owned(),
        goal_criteria: vec!["Done".to_owned()],
        sources: Vec::new(),
        parameters: json!({}),
        model_policy: GuidedModelPolicy::Forbidden,
        completion_policy: CompletionPolicy::Mechanical,
        provider_profile_ref: None,
        budget_limit_micros: None,
        policy_refs: Vec::new(),
        universal_llm_judge_requested: false,
        source_draft_id: None,
    };
    let gd2 = env
        .store
        .create_guided_setup_draft(CreateGuidedSetupDraftRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(8103),
            request_id: RequestId::from_uuid(Uuid::from_u128(8203)),
            authority_generation: env.auth,
            draft_id: None,
            name: "M1 apply".to_owned(),
            project_id: Some(project_id),
            template_version_id: "template.reconcile-csv@1".to_owned(),
            document: ok_doc.clone(),
        })?;
    let val2 = env
        .store
        .validate_guided_setup(ValidateGuidedSetupRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(8104),
            request_id: RequestId::from_uuid(Uuid::from_u128(8204)),
            authority_generation: env.auth,
            draft_id: gd2.draft.draft_id,
            expected_revision: Revision::new(1),
        })?;
    // Sauvegarde qui invalide la validation v1 -> Apply avec val2 (v1) doit échouer (ValidationMissing).
    let _ = env
        .store
        .save_guided_setup_draft(SaveGuidedSetupDraftRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(8105),
            request_id: RequestId::from_uuid(Uuid::from_u128(8205)),
            authority_generation: env.auth,
            draft_id: gd2.draft.draft_id,
            expected_revision: Revision::new(1),
            name: Some("M1 apply v2".to_owned()),
            project_id: None,
            document: ok_doc,
        })?;
    let stale_val_apply = env.store.apply_guided_setup(ApplyGuidedSetupRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(8106),
        request_id: RequestId::from_uuid(Uuid::from_u128(8206)),
        authority_generation: env.auth,
        draft_id: gd2.draft.draft_id,
        expected_revision: Revision::new(2),
        validation_id: val2.validation.validation_id,
        preview_digest: val2.validation.preview_digest,
        applied_by_principal_id: env.user_principal.clone(),
    });
    match stale_val_apply {
        Err(err) => assert_eq!(err.reason_code(), Some(ReasonCode::ValidationMissing)),
        Ok(_) => return Err("attendu ValidationMissing après modification du brouillon".into()),
    }

    let val2_v2 = env
        .store
        .validate_guided_setup(ValidateGuidedSetupRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(8107),
            request_id: RequestId::from_uuid(Uuid::from_u128(8207)),
            authority_generation: env.auth,
            draft_id: gd2.draft.draft_id,
            expected_revision: Revision::new(2),
        })?;
    let _ = env.store.apply_guided_setup(ApplyGuidedSetupRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(8108),
        request_id: RequestId::from_uuid(Uuid::from_u128(8208)),
        authority_generation: env.auth,
        draft_id: gd2.draft.draft_id,
        expected_revision: Revision::new(2),
        validation_id: val2_v2.validation.validation_id,
        preview_digest: val2_v2.validation.preview_digest,
        applied_by_principal_id: env.user_principal.clone(),
    })?;
    // Principal inconnu/inactif refusé même sur réutilisation !
    let bad_principal_reuse = env.store.apply_guided_setup(ApplyGuidedSetupRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(8109),
        request_id: RequestId::from_uuid(Uuid::from_u128(8209)),
        authority_generation: env.auth,
        draft_id: gd2.draft.draft_id,
        expected_revision: Revision::new(2),
        validation_id: val2_v2.validation.validation_id,
        preview_digest: val2_v2.validation.preview_digest,
        applied_by_principal_id: "principal-revoked-ghost".to_owned(),
    });
    assert!(bad_principal_reuse.is_err());

    // === M2 : Studio ===
    // 1. Discovery receipt avec authority_generation obsolète -> StaleAuthorityGeneration.
    let stale_disc = DiscoveryReceiptId::from_uuid(Uuid::from_u128(0x8301));
    let stale_gen = AuthorityGeneration::from_uuid(Uuid::from_u128(0x8302));
    env.store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            tx.execute(
                "INSERT INTO discovery_receipts(discovery_receipt_id, authority_generation, decision, content_hash, created_at_ms)
                 VALUES(?1, ?2, 'create', ?3, ?4)",
                params![
                    stale_disc.to_string(),
                    stale_gen.to_string(),
                    Sha256Digest::from_bytes(b"stale-disc").as_prefixed_str(),
                    now.as_i64(),
                ],
            )?;
            Ok(())
        })?;
    let valid_disc = seed_discovery_receipt(&env, 0x8303)?;

    let rd = env.store.create_role_draft(CreateRegistryDraftRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(8110),
        request_id: RequestId::from_uuid(Uuid::from_u128(8210)),
        authority_generation: env.auth,
        draft_id: None,
        project_id: Some(project_id),
        scope_kind: RegistryScopeKind::Project,
        scope_owner_key: project_id.to_string(),
        entry_id: "role.m2.edge".to_owned(),
        document: RegistryBundleDocument {
            title: "M2 Role".to_owned(),
            instructions_markdown: "# M2".to_owned(),
            contract: json!({}),
            permissions: vec!["fs:read".to_owned()],
            dependencies: Vec::new(),
            metadata: json!({}),
        },
    })?;
    let rval = env.store.validate_role(ValidateRegistryDraftRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(8111),
        request_id: RequestId::from_uuid(Uuid::from_u128(8211)),
        authority_generation: env.auth,
        project_id: Some(project_id),
        draft_id: rd.draft.draft_id,
        expected_revision: Revision::new(1),
    })?;
    let stale_disc_pub = env
        .store
        .publish_role_version(PublishRegistryVersionRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(8112),
            request_id: RequestId::from_uuid(Uuid::from_u128(8212)),
            authority_generation: env.auth,
            project_id: Some(project_id),
            draft_id: rd.draft.draft_id,
            expected_draft_revision: Revision::new(1),
            expected_content_hash: rd.draft.content_hash,
            expected_previous_version: 0,
            author_principal_id: env.user_principal.clone(),
            discovery_receipt_id: stale_disc,
            evaluation_report_id: rval.report.evaluation_report_id,
            allow_permission_expansion: false,
        });
    assert!(matches!(
        stale_disc_pub,
        Err(StoreError::StaleAuthorityGeneration { .. })
    ));

    // 2. Révocation directe `published -> revoked` produit aggregate_revision = 2 (pas de saut 1 -> 3).
    let rv1 = env
        .store
        .publish_role_version(PublishRegistryVersionRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(8113),
            request_id: RequestId::from_uuid(Uuid::from_u128(8213)),
            authority_generation: env.auth,
            project_id: Some(project_id),
            draft_id: rd.draft.draft_id,
            expected_draft_revision: Revision::new(1),
            expected_content_hash: rd.draft.content_hash,
            expected_previous_version: 0,
            author_principal_id: env.user_principal.clone(),
            discovery_receipt_id: valid_disc,
            evaluation_report_id: rval.report.evaluation_report_id,
            allow_permission_expansion: false,
        })?;
    let _ = env.store.revoke_role_version(ChangeVersionStateRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(8114),
        request_id: RequestId::from_uuid(Uuid::from_u128(8214)),
        authority_generation: env.auth,
        project_id: Some(project_id),
        registry_version_id: rv1.version.registry_version_id,
        reason: "Révocation directe".to_owned(),
    })?;
    let rev_revisions: Vec<i64> = env.store.read_snapshot(|conn, _| {
        let mut stmt = conn.prepare(
            "SELECT aggregate_revision FROM events
              WHERE aggregate_type = 'registry_version'
              ORDER BY sequence ASC",
        )?;
        stmt.query_map([], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    })?;
    assert_eq!(rev_revisions, vec![1, 2]);

    // 3. GetEvaluationReport propage une erreur si l'objet CAS est absent (M2).
    let missing_eval_id = Uuid::from_u128(0x8399);
    env.store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            tx.execute(
                "INSERT INTO evaluation_reports(evaluation_report_id, subject_kind, subject_id, required_checks, judge_policy, result, content_hash, created_at_ms)
                 VALUES(?1, 'skill_evaluation', 'sub-1', '[]', 'test', 'passed', ?2, ?3)",
                params![
                    missing_eval_id.to_string(),
                    Sha256Digest::from_bytes(b"nonexistent-cas-object").as_prefixed_str(),
                    now.as_i64(),
                ],
            )?;
            Ok(())
        })?;
    assert!(env.store.get_evaluation_report(missing_eval_id).is_err());

    Ok(())
}

fn seed_unknown_cost_report_action(
    env: &TestEnv,
    project_id: ProjectId,
    mission_id: MissionId,
    action_id: ActionId,
) -> TestResult {
    let global_account = "acc-global-usd".to_owned();
    let project_account = "acc-project-usd".to_owned();
    let provider_account = "acc-provider-usd".to_owned();
    let principal = env.user_principal.clone();
    let auth = env.auth;

    env.store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let t = now.as_i64();
            for (acc_id, scope_type, scope_id) in [
                (&global_account, "global", "global".to_owned()),
                (&project_account, "project", project_id.to_string()),
                (&provider_account, "provider", "openai".to_owned()),
            ] {
                tx.execute(
                    "INSERT INTO budget_accounts(account_id, scope_type, scope_id, currency, limit_micros, spent_micros, reserved_micros, revision)
                     VALUES(?1, ?2, ?3, 'USD', 10000, 0, 396, 1)",
                    params![acc_id, scope_type, scope_id],
                )?;
            }
            tx.execute(
                "INSERT INTO actions(
                    action_id, origin_kind, control_principal_id, action_type, payload_hash,
                    authorization_ref, policy_revision, authority_generation, daemon_epoch, fence,
                    state, reconcile_strategy, revision, created_at_ms, project_id,
                    subject_kind, subject_id, updated_at_ms
                ) VALUES(
                    ?1, 'control_plane', ?2, 'provider_probe', 'sha256:p',
                    'auth-ref-1', 1, ?3, 1, 1,
                    'outcome_unknown', 'observe_then_decide', 4, ?4, ?5,
                    'mission', ?6, ?4
                )",
                params![
                    action_id.to_string(),
                    principal,
                    auth.to_string(),
                    t,
                    project_id.to_string(),
                    mission_id.to_string(),
                ],
            )?;
            for (idx, acc_id) in [&global_account, &project_account, &provider_account]
                .iter()
                .enumerate()
            {
                tx.execute(
                    "INSERT INTO budget_reservations(reservation_id, account_id, action_id, reserved_micros, settled_micros, state, pricing_version, max_request_hash)
                     VALUES(?1, ?2, ?3, 396, NULL, 'held', 'v1', 'sha256:max')",
                    params![format!("res-{idx}"), acc_id, action_id.to_string()],
                )?;
            }
            Ok(())
        })?;
    Ok(())
}

// B8-A5-01 : une action en `outcome_unknown` (ex. HTTP 429) avec réservations `held` dédupliquées
// sur plusieurs comptes doit rendre une section `costs` avec status=partial, coverage=partial,
// unknown_count=1, reported_micros=null et reserved_micros dédupliqué.
#[test]
fn t_b8_a5_01_cost_report_marks_outcome_unknown_held_reservations_as_partial_and_deduped()
-> TestResult {
    let env = open_test_env()?;
    let (project_id, _, mission_id, _, _, _) = seed_project_goal_mission_agents(&env)?;
    let action_id = ActionId::from_u128(0xB8A5_0101);
    seed_unknown_cost_report_action(&env, project_id, mission_id, action_id)?;

    let snap = env
        .store
        .create_report_snapshot(CreateReportSnapshotRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(0xB8A5_0110),
            request_id: RequestId::from_uuid(Uuid::from_u128(0xB8A5_0111)),
            authority_generation: env.auth,
            project_id: Some(project_id),
            subject_kind: "project".to_owned(),
            subject_id: project_id.to_string(),
            boundary: REPORT_BOUNDARY_CURRENT_SNAPSHOT.to_owned(),
            sections: vec!["costs".to_owned()],
            format: ReportFormat::Json,
            created_by_principal_id: env.user_principal.clone(),
        })?;
    let detail = env.store.get_report_snapshot(snap.report.report_id)?;
    let report_json: serde_json::Value =
        serde_json::from_str(detail.value.content_utf8.as_deref().ok_or("json absent")?)?;
    let costs = report_json
        .pointer("/sections/costs")
        .ok_or("section costs absente")?;
    assert_eq!(costs.get("status"), Some(&json!("partial")));
    assert_eq!(costs.get("coverage"), Some(&json!("partial")));
    assert_eq!(costs.get("unknown_count"), Some(&json!(1)));
    assert_eq!(costs.get("reported_micros"), Some(&serde_json::Value::Null));
    assert_eq!(costs.get("reserved_micros"), Some(&json!(396)));

    let snap_mission = env
        .store
        .create_report_snapshot(CreateReportSnapshotRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(0xB8A5_0112),
            request_id: RequestId::from_uuid(Uuid::from_u128(0xB8A5_0113)),
            authority_generation: env.auth,
            project_id: Some(project_id),
            subject_kind: "mission".to_owned(),
            subject_id: mission_id.to_string(),
            boundary: REPORT_BOUNDARY_CURRENT_SNAPSHOT.to_owned(),
            sections: vec!["costs".to_owned()],
            format: ReportFormat::Json,
            created_by_principal_id: env.user_principal.clone(),
        })?;
    let mission_detail = env
        .store
        .get_report_snapshot(snap_mission.report.report_id)?;
    let mission_json: serde_json::Value = serde_json::from_str(
        mission_detail
            .value
            .content_utf8
            .as_deref()
            .ok_or("json absent")?,
    )?;
    let mission_costs = mission_json
        .pointer("/sections/costs")
        .ok_or("section costs absente")?;
    assert_eq!(mission_costs.get("status"), Some(&json!("partial")));
    assert_eq!(mission_costs.get("unknown_count"), Some(&json!(1)));
    assert_eq!(mission_costs.get("reserved_micros"), Some(&json!(396)));
    Ok(())
}

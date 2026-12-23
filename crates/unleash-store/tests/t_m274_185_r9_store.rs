// SPDX-License-Identifier: Apache-2.0
//! Jalon J8 / M274 (`185-R9`) — Témoins store des 8 constats Rust :
//! `FIAB-1557`, `FIAB-1558`, `FIAB-1559` (P1 plan transactionnel), `FIAB-1560`,
//! `FIAB-1561`, `FIAB-1562`, `FIAB-1563` (P1), `FIAB-1564`.

#![allow(
    clippy::indexing_slicing,
    clippy::panic,
    clippy::too_many_lines,
    clippy::unwrap_used,
    reason = "Tests d'intégration déterministes M274 sur base SQLite isolée"
)]

#[allow(dead_code, reason = "Helper partagé de préparation workflow_run")]
#[path = "support/workflow_run.rs"]
mod workflow_run;

use std::{sync::Arc, time::Duration};

use rusqlite::params;
use serde_json::{Map, Value, json};
use unleash_domain::{
    ActorId, AgentId, AgentLevel, AuthorityGeneration, CommandId, GoalId, InvocationId, MissionId,
    MissionState, ProjectId, RequestId, Revision, RunId,
};
use unleash_protocol::{
    CommandEnvelope, EventCausationKind, ProtocolVersion, ReceiptState, Sensitivity,
};
use unleash_store::{
    AggregateKind, CommandMutation, CommitCommandRequest, EventAppendSpec,
    MAX_OUTBOX_NON_TRANSIENT_ATTEMPTS, ReadEventsOutcome, StoreConfig, UnleashStore,
    WriteCriticality,
    conversations::{
        ConversationSubjectKind, InterruptionTarget, MessageAudience, RequestInterruptionRequest,
        SendHumanMessageRequest, SendHumanMessageResult,
    },
    decisions::{ClosureVerdict, RecordMissionDecisionRequest},
    workflow_simulations::PauseRunRequest,
};
use unleash_testkit::{ManualClock, local_test_dir};
use uuid::Uuid;

struct R9Env {
    dir: tempfile::TempDir,
    clock: Arc<ManualClock>,
    store: UnleashStore,
    auth: AuthorityGeneration,
    actor: ActorId,
    user_principal: String,
    project_id: ProjectId,
    goal_id: GoalId,
    n2_agent: AgentId,
    n1_agent: AgentId,
}

impl R9Env {
    fn open(label: &str) -> Self {
        let dir = local_test_dir(label).unwrap();
        let clock = Arc::new(ManualClock::new(1_767_225_600_000));
        let mut cfg = StoreConfig::new(dir.path());
        cfg.clock = clock.clone();
        let store = UnleashStore::open(cfg).unwrap();
        let auth = store.daemon_state().unwrap().authority_generation;
        let actor = ActorId::new("actor-r9-human").unwrap();
        let user_principal = "principal-r9-human".to_owned();
        let project_id = ProjectId::from_uuid(Uuid::from_u128(0x9001));
        let goal_id = GoalId::from_uuid(Uuid::from_u128(0x9002));
        let n2_agent = AgentId::from_uuid(Uuid::from_u128(0x9003));
        let n1_agent = AgentId::from_uuid(Uuid::from_u128(0x9004));
        let u_p = user_principal.clone();
        store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                tx.execute(
                    "INSERT INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
                     VALUES(?1, 'user', 'actor-r9-human', 'active', ?2)",
                    params![u_p, now.as_i64()],
                )?;
                tx.execute(
                    "INSERT INTO projects(project_id, name, weight, state, revision, created_at_ms, updated_at_ms)
                     VALUES(?1, 'Projet R9', 1, 'active', 1, ?2, ?2)",
                    params![project_id.to_string(), now.as_i64()],
                )?;
                tx.execute(
                    "INSERT INTO goals(goal_id, project_id, owner_kind, owner_user_id, owner_agent_id,
                                       owner_epoch, completion_policy, state, definition_ref, revision, created_at_ms)
                     VALUES(?1, ?2, 'user', ?3, NULL, 0, 'human', 'active', 'goal:r9', 1, ?4)",
                    params![goal_id.to_string(), project_id.to_string(), u_p, now.as_i64()],
                )?;
                tx.execute(
                    "INSERT INTO agents(agent_id, level, organization_parent_id, created_by_agent_id, project_id, state, revision)
                     VALUES(?1, 'N+2', NULL, NULL, ?2, 'active', 1)",
                    params![n2_agent.to_string(), project_id.to_string()],
                )?;
                tx.execute(
                    "INSERT INTO agents(agent_id, level, organization_parent_id, created_by_agent_id, project_id, state, revision)
                     VALUES(?1, 'N+1', ?2, ?2, ?3, 'active', 1)",
                    params![n1_agent.to_string(), n2_agent.to_string(), project_id.to_string()],
                )?;
                Ok(())
            })
            .unwrap();
        Self {
            dir,
            clock,
            store,
            auth,
            actor,
            user_principal,
            project_id,
            goal_id,
            n2_agent,
            n1_agent,
        }
    }

    fn reopen(self) -> Self {
        let dir = self.dir;
        let clock = self.clock;
        self.store.shutdown().unwrap();
        let mut cfg = StoreConfig::new(dir.path());
        cfg.clock = clock.clone();
        let store = UnleashStore::open(cfg).unwrap();
        let auth = store.daemon_state().unwrap().authority_generation;
        Self {
            dir,
            clock,
            store,
            auth,
            actor: self.actor,
            user_principal: self.user_principal,
            project_id: self.project_id,
            goal_id: self.goal_id,
            n2_agent: self.n2_agent,
            n1_agent: self.n1_agent,
        }
    }

    fn insert_mission(&self, mission_id: MissionId, leader: AgentId, state: &str) {
        let goal_id = self.goal_id;
        let project_id = self.project_id;
        let owner_p = self.user_principal.clone();
        let st = state.to_owned();
        self.store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
                tx.execute(
                    "INSERT INTO missions(mission_id, goal_id, project_id, owner_kind, owner_user_id,
                                          owner_agent_id, completion_policy, leader_agent_id,
                                          worktree_id, state, revision)
                     VALUES(?1, ?2, ?3, 'user', ?4, NULL, 'human', ?5, NULL, ?6, 1)",
                    params![
                        mission_id.to_string(),
                        goal_id.to_string(),
                        project_id.to_string(),
                        owner_p,
                        leader.to_string(),
                        st,
                    ],
                )?;
                Ok(())
            })
            .unwrap();
    }

    fn send_msg(
        &self,
        cmd_num: u128,
        mission_id: MissionId,
        recipient: Option<AgentId>,
        body: &str,
    ) -> SendHumanMessageResult {
        self.store
            .send_human_message(SendHumanMessageRequest {
                actor_id: self.actor.clone(),
                command_id: CommandId::from_u128(cmd_num),
                request_id: RequestId::from_u128(cmd_num + 10_000),
                authority_generation: self.auth,
                conversation_id: None,
                project_id: Some(self.project_id),
                mission_id: Some(mission_id),
                subject_kind: ConversationSubjectKind::Mission,
                subject_id: mission_id.to_string(),
                title: Some(format!("Conv {cmd_num}")),
                sender_principal_id: self.user_principal.clone(),
                recipient_agent_id: recipient,
                audience: MessageAudience::N2Visible,
                body_text: body.to_owned(),
                attachments: Vec::new(),
                visible_to_n2: true,
                needs_processing: true,
                scheduled_invocation_id: None,
            })
            .unwrap()
    }

    fn insert_mailbox_for_message(&self, recipient: AgentId, event_id: Uuid, id_num: u128) {
        let mb_id = Uuid::from_u128(id_num).to_string();
        self.store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
                tx.execute(
                    "INSERT INTO mailbox_items(mailbox_item_id, recipient_agent_id, event_id, visibility, wake_rule, state, revision)
                     VALUES(?1, ?2, ?3, 'direct', 'wake_eligible', 'pending', 0)",
                    params![mb_id, recipient.to_string(), event_id.to_string()],
                )?;
                Ok(())
            })
            .unwrap();
    }

    fn complete_invocation(&self, inv_id: InvocationId) {
        self.store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                tx.execute(
                    "UPDATE invocations SET state = 'completed', terminal_at_ms = ?1, revision = revision + 1
                      WHERE invocation_id = ?2",
                    params![now.as_i64(), inv_id.to_string()],
                )?;
                Ok(())
            })
            .unwrap();
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Helper de test de transition mission"
)]
fn commit_mission_transition(
    store: &UnleashStore,
    actor: &ActorId,
    project_id: ProjectId,
    mission_id: MissionId,
    cmd_num: u128,
    expected_revision: Revision,
    target_state: MissionState,
    receipt_state: ReceiptState,
) -> unleash_protocol::CommandReceipt {
    let (cmd_type, ev_type) = match target_state {
        MissionState::Paused => ("PauseMission", "MissionPaused"),
        MissionState::Active => ("ResumeMission", "MissionResumed"),
        MissionState::Cancelled => ("CancelMission", "MissionCancelled"),
        other => panic!("transition non couverte {other}"),
    };
    let mut payload = Map::new();
    let _ = payload.insert("reason".to_owned(), json!("transition mission M274"));
    let mut ev_payload = Map::new();
    let _ = ev_payload.insert("target_state".to_owned(), json!(target_state.to_string()));
    let _ = ev_payload.insert("reason".to_owned(), json!("transition mission M274"));
    let auth = store.active_authority_generation().unwrap();
    store
        .commit_command(CommitCommandRequest {
            actor_id: actor.clone(),
            envelope: CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(cmd_num + 50_000),
                command_id: CommandId::from_u128(cmd_num),
                authority_generation: auth,
                actor_ref: Some(actor.as_str().to_owned()),
                project_id: Some(project_id),
                aggregate_id: mission_id.as_uuid(),
                expected_revision,
                command_type: cmd_type.to_owned(),
                payload,
            },
            target_aggregate: AggregateKind::Mission,
            operation_id: None,
            receipt_state,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::TransitionMission {
                mission_id,
                target_state,
            },
            events: vec![EventAppendSpec {
                event_type: ev_type.to_owned(),
                aggregate_type: AggregateKind::Mission,
                aggregate_id: mission_id.as_uuid(),
                aggregate_revision: expected_revision.next(),
                project_id: Some(project_id),
                correlation_id: Uuid::from_u128(cmd_num + 50_000),
                causation_kind: EventCausationKind::Command,
                causation_id: None,
                payload: ev_payload,
                sensitivity: Sensitivity::Project,
                outbox_destinations: Vec::new(),
            }],
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        })
        .unwrap()
        .receipt()
        .clone()
}

// FIAB-1557 : un réveil ne doit marquer `processed` que la mailbox appartenant au même groupe causal.
#[test]
fn fiab_1557_wakeup_only_acknowledges_mailbox_items_of_matching_event_group() {
    let env = R9Env::open("m274-fiab1557");
    let m1 = MissionId::from_uuid(Uuid::from_u128(0x1557_0001));
    let m2 = MissionId::from_uuid(Uuid::from_u128(0x1557_0002));
    env.insert_mission(m1, env.n1_agent, "active");
    env.insert_mission(m2, env.n1_agent, "active");

    let r1 = env.send_msg(1, m1, Some(env.n1_agent), "message mission 1");
    env.insert_mailbox_for_message(
        env.n1_agent,
        r1.message.causation_event_id.unwrap(),
        0x1557_A001,
    );
    env.clock.advance(Duration::from_millis(100));
    let r2 = env.send_msg(2, m2, Some(env.n1_agent), "message mission 2");
    env.insert_mailbox_for_message(
        env.n1_agent,
        r2.message.causation_event_id.unwrap(),
        0x1557_A002,
    );

    let batch1 = env.store.consume_pending_manager_wakeups().unwrap();
    assert_eq!(batch1.queued_invocations.len(), 1);

    let (m1_mb, m2_mb, m2_needs): (String, String, i64) = env
        .store
        .read_snapshot(|conn, _| {
            let s1: String = conn.query_row(
                "SELECT state FROM mailbox_items WHERE recipient_agent_id = ?1 AND event_id = ?2",
                params![
                    env.n1_agent.to_string(),
                    r1.message.causation_event_id.unwrap().to_string()
                ],
                |r| r.get(0),
            )?;
            let s2: String = conn.query_row(
                "SELECT state FROM mailbox_items WHERE recipient_agent_id = ?1 AND event_id = ?2",
                params![
                    env.n1_agent.to_string(),
                    r2.message.causation_event_id.unwrap().to_string()
                ],
                |r| r.get(0),
            )?;
            let needs: i64 = conn.query_row(
                "SELECT needs_processing FROM conversation_messages WHERE message_id = ?1",
                [r2.message.message_id.to_string()],
                |r| r.get(0),
            )?;
            Ok((s1, s2, needs))
        })
        .unwrap();
    assert_eq!(m1_mb, "processed");
    assert_eq!(
        m2_mb, "pending",
        "FIAB-1557: la notification mailbox de la deuxième mission différée doit rester pending"
    );
    assert_eq!(m2_needs, 1);

    env.complete_invocation(batch1.queued_invocations[0]);
    let batch2 = env.store.consume_pending_manager_wakeups().unwrap();
    assert_eq!(batch2.queued_invocations.len(), 1);
    let m2_mb_after: String = env
        .store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT state FROM mailbox_items WHERE recipient_agent_id = ?1 AND event_id = ?2",
                params![
                    env.n1_agent.to_string(),
                    r2.message.causation_event_id.unwrap().to_string()
                ],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(m2_mb_after, "processed");
}

// FIAB-1558 : le rejeu idempotent de RequestInterruption restitue observed_state et new_revision
// de la transaction initiale pour une mission comme pour une invocation.
#[test]
fn fiab_1558_request_interruption_replay_preserves_original_observed_state_and_revision() {
    let env = R9Env::open("m274-fiab1558");
    let mission_id = MissionId::from_uuid(Uuid::from_u128(0x1558_0001));
    env.insert_mission(mission_id, env.n1_agent, "active");

    let req_mission = RequestInterruptionRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(15_581),
        request_id: RequestId::from_u128(155_810),
        authority_generation: env.auth,
        target: InterruptionTarget::Mission(mission_id),
        expected_revision: Revision::new(1),
        reason: "arrêt demandé sur mission active".to_owned(),
    };
    let first = env.store.request_interruption(req_mission.clone()).unwrap();
    assert!(!first.replayed);
    assert_eq!(first.observed_state, "active");
    assert_eq!(first.new_revision, Revision::new(2));

    let _ = commit_mission_transition(
        &env.store,
        &env.actor,
        env.project_id,
        mission_id,
        15_582,
        Revision::new(2),
        MissionState::Paused,
        ReceiptState::Accepted,
    );
    let _ = commit_mission_transition(
        &env.store,
        &env.actor,
        env.project_id,
        mission_id,
        15_583,
        Revision::new(3),
        MissionState::Cancelled,
        ReceiptState::Accepted,
    );

    let replayed = env.store.request_interruption(req_mission).unwrap();
    assert!(replayed.replayed);
    assert_eq!(replayed.receipt.receipt_id, first.receipt.receipt_id);
    assert_eq!(replayed.observed_state, "active");
    assert_eq!(replayed.new_revision, Revision::new(2));

    // Même contrôle sur une invocation réelle mise en file (queued rev 1 -> 2) puis terminée (rev 3).
    let m_inv = MissionId::from_uuid(Uuid::from_u128(0x1558_0002));
    env.insert_mission(m_inv, env.n1_agent, "active");
    let _ = env.send_msg(
        15_585,
        m_inv,
        Some(env.n1_agent),
        "réveil invocation FIAB-1558",
    );
    let wake = env.store.consume_pending_manager_wakeups().unwrap();
    assert_eq!(wake.queued_invocations.len(), 1);
    let inv_id = wake.queued_invocations[0];
    let req_inv = RequestInterruptionRequest {
        actor_id: env.actor.clone(),
        command_id: CommandId::from_u128(15_584),
        request_id: RequestId::from_u128(155_840),
        authority_generation: env.auth,
        target: InterruptionTarget::Invocation(inv_id),
        expected_revision: Revision::new(1),
        reason: "arrêt demandé sur invocation en file".to_owned(),
    };
    let first_inv = env.store.request_interruption(req_inv.clone()).unwrap();
    assert_eq!(first_inv.observed_state, "queued");
    assert_eq!(first_inv.new_revision, Revision::new(2));
    env.complete_invocation(inv_id);

    let replayed_inv = env.store.request_interruption(req_inv).unwrap();
    assert!(replayed_inv.replayed);
    assert_eq!(replayed_inv.observed_state, "queued");
    assert_eq!(replayed_inv.new_revision, Revision::new(2));
}

// FIAB-1559 (P1 plan transactionnel) : PauseMission, ResumeMission et CancelMission propagent
// transactionnellement aux runs non terminaux, distinguent arrêt demandé vs atteint, préservent
// les runs terminaux et les tâches prêtes annulées (FIAB-161), survivent à la réouverture et
// restent idempotents sur rejeu du reçu.
#[test]
fn fiab_1559_mission_transition_propagates_atomically_to_non_terminal_runs() {
    let dir = local_test_dir("m274-fiab1559").unwrap();
    let cfg = StoreConfig::new(dir.path());
    let (f, create1, caller) = workflow_run::prepare(
        cfg.clone(),
        ActorId::new("user:r9-owner").unwrap(),
        AgentLevel::N,
        |_, s, p| {
            *s.pointer_mut("/scopes/implementation").unwrap() =
                json!({"scope_id": p, "scope_revision": 1});
        },
    );
    let run1 = workflow_run::RUN;
    f.store
        .create_prepared_workflow_run(create1, caller.clone())
        .unwrap();
    f.store
        .start_prepared_workflow_run(
            f.envelope(23, run1.as_uuid(), Revision::new(1), "StartRun"),
            caller.clone(),
        )
        .unwrap();

    // Ajoute un deuxième run `running` + un run `prepared` + un run déjà terminal `succeeded`
    // sur la MÊME mission pour vérifier tous les états en un seul scénario.
    let run2 = RunId::from_u128(0x1559_0002);
    let run_prep = RunId::from_u128(0x1559_0003);
    let run_done = RunId::from_u128(0x1559_0004);
    let step2 = Uuid::from_u128(0x1559_1002);
    let task2 = Uuid::from_u128(0x1559_2002);
    let mission = f.mission;
    let project: ProjectId = f
        .store
        .read_snapshot(|conn, _| {
            let s: String = conn.query_row(
                "SELECT project_id FROM missions WHERE mission_id = ?1",
                [mission.to_string()],
                |r| r.get(0),
            )?;
            Ok(s.parse()?)
        })
        .unwrap();
    f.store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let (wf_ver, bundle_hash): (String, String) = tx.query_row(
                "SELECT workflow_version_id, effective_bundle_hash FROM workflow_runs WHERE run_id = ?1",
                [run1.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            for (rid, st, ended) in [
                (run2, "running", None),
                (run_prep, "prepared", None),
                (run_done, "succeeded", Some(now.as_i64())),
            ] {
                tx.execute(
                    "INSERT INTO workflow_runs(run_id, mission_id, workflow_version_id, purpose,
                                               selection_reason, effective_bundle_hash, state,
                                               revision, started_at_ms, ended_at_ms)
                     VALUES(?1, ?2, ?3, 'operational', 'r9', ?4, ?5, 2, ?6, ?7)",
                    params![
                        rid.to_string(),
                        mission.to_string(),
                        wf_ver,
                        bundle_hash,
                        st,
                        now.as_i64(),
                        ended,
                    ],
                )?;
            }
            let (contract_ver, scope_id, scope_rev): (String, String, i64) = tx.query_row(
                "SELECT contract_version_id, scope_id, scope_revision FROM tasks WHERE run_id = ?1 LIMIT 1",
                [run1.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            tx.execute(
                "INSERT INTO step_instances(step_id, run_id, iteration_id, definition_node_id,
                                            iteration_vector, step_attempt, state, revision)
                 VALUES(?1, ?2, NULL, 'act_2', '[]', 1, 'ready', 1)",
                params![step2.to_string(), run2.to_string()],
            )?;
            tx.execute(
                "INSERT INTO tasks(task_id, mission_id, run_id, step_id, contract_version_id,
                                   scope_id, scope_revision, state, revision)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, 'ready', 1)",
                params![
                    task2.to_string(),
                    mission.to_string(),
                    run2.to_string(),
                    step2.to_string(),
                    contract_ver,
                    scope_id,
                    scope_rev,
                ],
            )?;
            Ok(())
        })
        .unwrap();

    let mission_rev0: i64 = f
        .store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT revision FROM missions WHERE mission_id = ?1",
                [mission.to_string()],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    let rev0 = Revision::new(u64::try_from(mission_rev0).unwrap());

    // 1. PauseMission -> les 2 runs `running` passent `paused`, `prepared` et `succeeded` restent intacts.
    let rcpt_pause = commit_mission_transition(
        &f.store,
        &caller.actor_id,
        project,
        mission,
        15_591,
        rev0,
        MissionState::Paused,
        ReceiptState::Accepted,
    );
    assert_eq!(
        rcpt_pause.result_ref.as_deref(),
        Some(format!("mission:{mission}:paused").as_str())
    );
    // Rejeu idempotent du même PauseMission -> même reçu, zéro double transition.
    let rcpt_pause_replay = commit_mission_transition(
        &f.store,
        &caller.actor_id,
        project,
        mission,
        15_591,
        rev0,
        MissionState::Paused,
        ReceiptState::Accepted,
    );
    assert_eq!(rcpt_pause_replay.receipt_id, rcpt_pause.receipt_id);

    // Réouverture SQLite : les états persistés doivent correspondre exactement.
    f.store.shutdown().unwrap();
    let store = UnleashStore::open(cfg.clone()).unwrap();
    let read_states = |s: &UnleashStore| -> Vec<(String, String)> {
        s.read_snapshot(|conn, _| {
            let mut stmt = conn.prepare(
                "SELECT run_id, state FROM workflow_runs WHERE mission_id = ?1 ORDER BY run_id ASC",
            )?;
            let rows = stmt
                .query_map([mission.to_string()], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .unwrap()
    };
    let state_of = |rows: &[(String, String)], rid: RunId| -> String {
        rows.iter()
            .find(|(id, _)| id == &rid.to_string())
            .map(|(_, st)| st.clone())
            .unwrap()
    };
    let after_pause = read_states(&store);
    assert_eq!(state_of(&after_pause, run1), "paused");
    assert_eq!(state_of(&after_pause, run2), "paused");
    assert_eq!(state_of(&after_pause, run_prep), "prepared");
    assert_eq!(state_of(&after_pause, run_done), "succeeded");

    // 2. ResumeMission -> reprend les runs en pause (y compris pause directe préalable), jamais `succeeded` ni `prepared`.
    let rcpt_resume = commit_mission_transition(
        &store,
        &caller.actor_id,
        project,
        mission,
        15_592,
        rcpt_pause.new_revision,
        MissionState::Active,
        ReceiptState::Accepted,
    );
    let after_resume = read_states(&store);
    assert_eq!(state_of(&after_resume, run1), "running");
    assert_eq!(state_of(&after_resume, run2), "running");
    assert_eq!(state_of(&after_resume, run_prep), "prepared");
    assert_eq!(state_of(&after_resume, run_done), "succeeded");

    // Pause directe d'un seul run + nouvelle pause mission + reprise mission -> les deux reprennent.
    let run2_rev: i64 = store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT revision FROM workflow_runs WHERE run_id = ?1",
                [run2.to_string()],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    let _ = store
        .pause_run(PauseRunRequest {
            run_id: run2,
            actor_id: caller.actor_id.clone(),
            authority_generation: store.active_authority_generation().unwrap(),
            command_id: CommandId::from_u128(155_921),
            request_id: RequestId::from_u128(155_922),
            expected_revision: Revision::new(u64::try_from(run2_rev).unwrap()),
            activities_reconciled: true,
            reason: "pause directe run2".to_owned(),
        })
        .unwrap();
    let rcpt_pause2 = commit_mission_transition(
        &store,
        &caller.actor_id,
        project,
        mission,
        155_923,
        rcpt_resume.new_revision,
        MissionState::Paused,
        ReceiptState::Accepted,
    );
    let rcpt_resume2 = commit_mission_transition(
        &store,
        &caller.actor_id,
        project,
        mission,
        155_924,
        rcpt_pause2.new_revision,
        MissionState::Active,
        ReceiptState::Accepted,
    );
    let after_resume2 = read_states(&store);
    assert_eq!(state_of(&after_resume2, run1), "running");
    assert_eq!(state_of(&after_resume2, run2), "running");

    // 3. CancelMission -> les runs non terminaux (running + prepared) passent `cancelled`,
    // leurs tâches/étapes `ready` sont annulées (FIAB-161), le run terminal reste `succeeded`.
    let rcpt_cancel = commit_mission_transition(
        &store,
        &caller.actor_id,
        project,
        mission,
        15_593,
        rcpt_resume2.new_revision,
        MissionState::Cancelled,
        ReceiptState::Accepted,
    );
    assert_eq!(
        rcpt_cancel.result_ref.as_deref(),
        Some(format!("mission:{mission}:cancelled").as_str())
    );
    store.shutdown().unwrap();
    let store = UnleashStore::open(cfg).unwrap();
    let after_cancel = read_states(&store);
    assert_eq!(state_of(&after_cancel, run1), "cancelled");
    assert_eq!(state_of(&after_cancel, run2), "cancelled");
    assert_eq!(state_of(&after_cancel, run_prep), "cancelled");
    assert_eq!(state_of(&after_cancel, run_done), "succeeded");

    let (task2_state, step2_state, open_tasks): (String, String, i64) = store
        .read_snapshot(|conn, _| {
            let t: String = conn.query_row(
                "SELECT state FROM tasks WHERE task_id = ?1",
                [task2.to_string()],
                |r| r.get(0),
            )?;
            let s: String = conn.query_row(
                "SELECT state FROM step_instances WHERE step_id = ?1",
                [step2.to_string()],
                |r| r.get(0),
            )?;
            let open: i64 = conn.query_row(
                "SELECT COUNT(*) FROM tasks WHERE mission_id = ?1 AND state IN ('ready', 'queued')",
                [mission.to_string()],
                |r| r.get(0),
            )?;
            Ok((t, s, open))
        })
        .unwrap();
    assert_eq!(task2_state, "cancelled");
    assert_eq!(step2_state, "cancelled");
    assert_eq!(open_tasks, 0);

    // 4. Distinction arrêt demandé (`cancelling`/`blocked`) vs atteint quand une activité est en cours.
    let mission_busy = MissionId::from_uuid(Uuid::from_u128(0x1559_9001));
    let run_busy = RunId::from_u128(0x1559_9002);
    let step_busy = Uuid::from_u128(0x1559_9003);
    let worker_busy = Uuid::from_u128(0x1559_9004);
    let busy_auth = store.active_authority_generation().unwrap();
    let busy_epoch = store.daemon_state().unwrap().daemon_epoch;
    store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let (wf_ver, bundle_hash, goal_id, owner_user): (
                String,
                String,
                Option<String>,
                Option<String>,
            ) = tx.query_row(
                "SELECT r.workflow_version_id, r.effective_bundle_hash, m.goal_id, m.owner_user_id
                   FROM workflow_runs r JOIN missions m ON m.mission_id = r.mission_id
                  WHERE r.run_id = ?1",
                [run1.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
            tx.execute(
                "INSERT INTO missions(mission_id, goal_id, project_id, owner_kind, owner_user_id,
                                      owner_agent_id, completion_policy, state, revision)
                 VALUES(?1, ?2, ?3, 'user', ?4, NULL, 'human', 'active', 1)",
                params![
                    mission_busy.to_string(),
                    goal_id,
                    project.to_string(),
                    owner_user
                ],
            )?;
            tx.execute(
                "INSERT INTO workflow_runs(run_id, mission_id, workflow_version_id, purpose,
                                           selection_reason, effective_bundle_hash, state,
                                           revision, started_at_ms, ended_at_ms)
                 VALUES(?1, ?2, ?3, 'operational', 'busy', ?4, 'running', 1, ?5, NULL)",
                params![
                    run_busy.to_string(),
                    mission_busy.to_string(),
                    wf_ver,
                    bundle_hash,
                    now.as_i64(),
                ],
            )?;
            tx.execute(
                "INSERT INTO step_instances(step_id, run_id, iteration_id, definition_node_id,
                                            iteration_vector, step_attempt, state, revision)
                 VALUES(?1, ?2, NULL, 'act_busy', '[]', 1, 'running', 1)",
                params![step_busy.to_string(), run_busy.to_string()],
            )?;
            tx.execute(
                "INSERT INTO replay_workers
                  (replay_worker_id, run_id, step_id, attempt_ordinal, authority_generation,
                   daemon_epoch, fence, state, admission_class, revision, queued_at_ms)
                 VALUES(?1, ?2, ?3, 1, ?4, ?5, 1, 'running', 'work', 1, ?6)",
                params![
                    worker_busy.to_string(),
                    run_busy.to_string(),
                    step_busy.to_string(),
                    busy_auth.to_string(),
                    i64::try_from(busy_epoch.as_u64()).unwrap(),
                    now.as_i64(),
                ],
            )?;
            Ok(())
        })
        .unwrap();

    let busy_pause = commit_mission_transition(
        &store,
        &caller.actor_id,
        project,
        mission_busy,
        155_991,
        Revision::new(1),
        MissionState::Paused,
        ReceiptState::Completed,
    );
    assert_eq!(busy_pause.state, ReceiptState::Accepted);
    assert_eq!(
        busy_pause.result_ref.as_deref(),
        Some(format!("mission:{mission_busy}:pending_stop").as_str())
    );
    let busy_state_after_pause: String = store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT state FROM workflow_runs WHERE run_id = ?1",
                [run_busy.to_string()],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(busy_state_after_pause, "blocked");

    let busy_cancel = commit_mission_transition(
        &store,
        &caller.actor_id,
        project,
        mission_busy,
        155_992,
        busy_pause.new_revision,
        MissionState::Cancelled,
        ReceiptState::Completed,
    );
    assert_eq!(busy_cancel.state, ReceiptState::Accepted);
    assert_eq!(
        busy_cancel.result_ref.as_deref(),
        Some(format!("mission:{mission_busy}:pending_stop").as_str())
    );
    let (busy_state_after_cancel, busy_ended, worker_state): (String, Option<i64>, String) = store
        .read_snapshot(|conn, _| {
            let (rs, re): (String, Option<i64>) = conn.query_row(
                "SELECT state, ended_at_ms FROM workflow_runs WHERE run_id = ?1",
                [run_busy.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let ws: String = conn.query_row(
                "SELECT state FROM replay_workers WHERE replay_worker_id = ?1",
                [worker_busy.to_string()],
                |r| r.get(0),
            )?;
            Ok((rs, re, ws))
        })
        .unwrap();
    assert_eq!(busy_state_after_cancel, "cancelling");
    assert!(busy_ended.is_none());
    assert_eq!(worker_state, "running");
}

// FIAB-1560 : une décision finale annule le réveil ManagerWakeupQueued encore queued sur la chaîne
// fermée, débloquant aussitôt la mission suivante sans toucher aux invocations déjà en cours.
#[test]
fn fiab_1560_closed_mission_decision_cancels_queued_manager_wakeup_unblocking_next_mission() {
    let env = R9Env::open("m274-fiab1560");
    let m1 = MissionId::from_uuid(Uuid::from_u128(0x1560_0001));
    let m2 = MissionId::from_uuid(Uuid::from_u128(0x1560_0002));
    env.insert_mission(m1, env.n1_agent, "active");
    env.insert_mission(m2, env.n1_agent, "active");

    let _ = env.send_msg(15_601, m1, Some(env.n1_agent), "demande mission 1");
    let wake1 = env.store.consume_pending_manager_wakeups().unwrap();
    assert_eq!(wake1.queued_invocations.len(), 1);
    let inv1 = wake1.queued_invocations[0];

    env.clock.advance(Duration::from_millis(50));
    let _ = env.send_msg(15_602, m2, Some(env.n1_agent), "demande mission 2");

    // Décision finale sur m1 : doit annuler `inv1` (`queued` / `ManagerWakeupQueued`).
    let _ = env
        .store
        .record_mission_decision(RecordMissionDecisionRequest {
            actor_id: env.actor.clone(),
            command_id: CommandId::from_u128(15_603),
            request_id: RequestId::from_u128(156_030),
            authority_generation: env.auth,
            mission_id: m1,
            expected_revision: Revision::new(1),
            criteria_revision: Revision::new(1),
            reviewed_revision: Revision::new(1),
            owner_epoch: 0,
            verdict: ClosureVerdict::Accept,
            criteria_satisfied: true,
            evidence_bundle_id: None,
            decided_by_principal_id: env.user_principal.clone(),
            human_override: false,
            reason: "clôture mission 1".to_owned(),
        })
        .unwrap();

    let env = env.reopen();
    let inv1_state: String = env
        .store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT state FROM invocations WHERE invocation_id = ?1",
                [inv1.to_string()],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(inv1_state, "cancelled");

    let wake2 = env.store.consume_pending_manager_wakeups().unwrap();
    assert_eq!(
        wake2.queued_invocations.len(),
        1,
        "FIAB-1560: le retrait du réveil queued de m1 doit libérer immédiatement le tour de m2"
    );
}

// FIAB-1561 : à priorité égale pour un même destinataire, le groupe du message le plus ancien
// passe avant celui d'un identifiant de mission plus petit.
#[test]
fn fiab_1561_same_recipient_wakeups_follow_oldest_message_arrival_not_mission_id() {
    let env = R9Env::open("m274-fiab1561");
    let m_low_id = MissionId::from_uuid(Uuid::from_u128(0x0000_1561_0001));
    let m_high_id = MissionId::from_uuid(Uuid::from_u128(0xFFFF_1561_00FF));
    env.insert_mission(m_low_id, env.n1_agent, "active");
    env.insert_mission(m_high_id, env.n1_agent, "active");

    let _ = env.send_msg(
        15_611,
        m_high_id,
        Some(env.n1_agent),
        "message ancien (id haut)",
    );
    env.clock.advance(Duration::from_millis(500));
    let _ = env.send_msg(
        15_612,
        m_low_id,
        Some(env.n1_agent),
        "message récent (id bas)",
    );

    let batch = env.store.consume_pending_manager_wakeups().unwrap();
    assert_eq!(batch.queued_invocations.len(), 1);
    let subject_id: String = env
        .store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT json_extract(e.payload_json, '$.subject_id')
                   FROM invocations i JOIN events e ON e.event_id = i.trigger_event_id
                  WHERE i.invocation_id = ?1",
                [batch.queued_invocations[0].to_string()],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(
        subject_id,
        m_high_id.to_string(),
        "FIAB-1561: la mission la plus ancienne doit obtenir le premier réveil"
    );
}

// FIAB-1562 : des messages espacés de plus de 2 000 ms doivent être servis dans des réveils distincts
// avec préservation de leur notification mailbox associée.
#[test]
fn fiab_1562_messages_spaced_over_two_seconds_split_into_distinct_wakeups() {
    let env = R9Env::open("m274-fiab1562");
    let m = MissionId::from_uuid(Uuid::from_u128(0x1562_0001));
    env.insert_mission(m, env.n1_agent, "active");

    let r1 = env.send_msg(15_621, m, Some(env.n1_agent), "message t=0");
    env.insert_mailbox_for_message(
        env.n1_agent,
        r1.message.causation_event_id.unwrap(),
        0x1562_A001,
    );
    env.clock.advance(Duration::from_millis(1_500));
    let r2 = env.send_msg(15_622, m, Some(env.n1_agent), "message t=1500ms");
    env.insert_mailbox_for_message(
        env.n1_agent,
        r2.message.causation_event_id.unwrap(),
        0x1562_A002,
    );
    env.clock.advance(Duration::from_millis(501));
    let r3 = env.send_msg(15_623, m, Some(env.n1_agent), "message t=2001ms (>2s)");
    env.insert_mailbox_for_message(
        env.n1_agent,
        r3.message.causation_event_id.unwrap(),
        0x1562_A003,
    );

    let batch1 = env.store.consume_pending_manager_wakeups().unwrap();
    assert_eq!(batch1.queued_invocations.len(), 1);

    let (n1, n2, n3, mb3): (i64, i64, i64, String) = env
        .store
        .read_snapshot(|conn, _| {
            let needs = |id: Uuid| -> rusqlite::Result<i64> {
                conn.query_row(
                    "SELECT needs_processing FROM conversation_messages WHERE message_id = ?1",
                    [id.to_string()],
                    |r| r.get(0),
                )
            };
            let mb3: String = conn.query_row(
                "SELECT state FROM mailbox_items WHERE recipient_agent_id = ?1 AND event_id = ?2",
                params![
                    env.n1_agent.to_string(),
                    r3.message.causation_event_id.unwrap().to_string()
                ],
                |r| r.get(0),
            )?;
            Ok((
                needs(r1.message.message_id)?,
                needs(r2.message.message_id)?,
                needs(r3.message.message_id)?,
                mb3,
            ))
        })
        .unwrap();
    assert_eq!(
        (n1, n2),
        (0, 0),
        "FIAB-1562: les deux premiers messages (<=2s) partagent le 1er réveil"
    );
    assert_eq!(
        n3, 1,
        "FIAB-1562: le 3e message (>2s) doit attendre le réveil suivant"
    );
    assert_eq!(
        mb3, "pending",
        "FIAB-1562: la mailbox du 3e message doit rester pending"
    );

    env.complete_invocation(batch1.queued_invocations[0]);
    let batch2 = env.store.consume_pending_manager_wakeups().unwrap();
    assert_eq!(batch2.queued_invocations.len(), 1);
    let n3_after: i64 = env
        .store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT needs_processing FROM conversation_messages WHERE message_id = ?1",
                [r3.message.message_id.to_string()],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(n3_after, 0);
}

// FIAB-1563 (P1) : un message à destinataire implicite (None) adressé à m1 ne doit jamais
// réveiller une autre mission m2 du supérieur N+2, même après annulation de m1.
#[test]
fn fiab_1563_implicit_recipient_message_never_wakes_sibling_mission_after_cancellation() {
    let env = R9Env::open("m274-fiab1563");
    let m1 = MissionId::from_uuid(Uuid::from_u128(0x1563_0001));
    let m2 = MissionId::from_uuid(Uuid::from_u128(0x1563_0002));
    env.insert_mission(m1, env.n1_agent, "active");
    env.insert_mission(m2, env.n2_agent, "active");

    // Destinataire implicite `None` sur m1 -> résolu sur `n1_agent`, notification N+2 en visibilité.
    let _ = env.send_msg(15_631, m1, None, "message implicite m1 avant annulation");
    let _ = commit_mission_transition(
        &env.store,
        &env.actor,
        env.project_id,
        m1,
        15_632,
        Revision::new(1),
        MissionState::Cancelled,
        ReceiptState::Accepted,
    );

    let batch = env.store.consume_pending_manager_wakeups().unwrap();
    assert!(
        batch.queued_invocations.is_empty(),
        "FIAB-1563: l'annulation de m1 ne doit provoquer aucun réveil sur m2 (reçu {:?})",
        batch.queued_invocations
    );

    // Cas actif : m3 active avec destinataire implicite -> seule m3 réveille n1_agent, jamais m2.
    let m3 = MissionId::from_uuid(Uuid::from_u128(0x1563_0003));
    env.insert_mission(m3, env.n1_agent, "active");
    let _ = env.send_msg(15_633, m3, None, "message implicite m3 active");
    let batch2 = env.store.consume_pending_manager_wakeups().unwrap();
    assert_eq!(batch2.queued_invocations.len(), 1);
    let subject_id: String = env
        .store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT json_extract(e.payload_json, '$.subject_id')
                   FROM invocations i JOIN events e ON e.event_id = i.trigger_event_id
                  WHERE i.invocation_id = ?1",
                [batch2.queued_invocations[0].to_string()],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(subject_id, m3.to_string());
}

// FIAB-1564 : le passage en dead-letter d'une livraison bloquant une mission publie `MissionBlocked`
// dans le journal incrémental avec `DELIVERY_DEAD_LETTER`, et n'émet rien pour une mission terminale.
#[test]
fn fiab_1564_dead_letter_outbox_emits_mission_blocked_event_for_incremental_readers() {
    let env = R9Env::open("m274-fiab1564");
    let active_mission = MissionId::from_uuid(Uuid::from_u128(0x1564_0001));
    let cancelled_mission = MissionId::from_uuid(Uuid::from_u128(0x1564_0002));
    env.insert_mission(active_mission, env.n1_agent, "active");
    env.insert_mission(cancelled_mission, env.n1_agent, "cancelled");

    let emit_outbox_cmd = |cmd_num: u128, dest: &str| {
        let probe_project = ProjectId::from_uuid(Uuid::from_u128(0x1564_1000 + cmd_num));
        let mut payload = Map::new();
        let _ = payload.insert("probe".to_owned(), json!(dest));
        env.store
            .commit_command(CommitCommandRequest {
                actor_id: env.actor.clone(),
                envelope: CommandEnvelope {
                    protocol_version: ProtocolVersion,
                    request_id: RequestId::from_u128(cmd_num + 70_000),
                    command_id: CommandId::from_u128(cmd_num),
                    authority_generation: env.auth,
                    actor_ref: Some(env.actor.as_str().to_owned()),
                    project_id: Some(probe_project),
                    aggregate_id: probe_project.as_uuid(),
                    expected_revision: Revision::INITIAL,
                    command_type: "CreateProject".to_owned(),
                    payload: payload.clone(),
                },
                target_aggregate: AggregateKind::Project,
                operation_id: None,
                receipt_state: ReceiptState::Completed,
                result_ref: None,
                retention_days_override: None,
                fence_assertion: None,
                mutation: CommandMutation::CreateProject {
                    project_id: probe_project,
                    name: format!("probe-{dest}"),
                    weight: 1,
                },
                events: vec![EventAppendSpec {
                    event_type: "ProjectCreated".to_owned(),
                    aggregate_type: AggregateKind::Project,
                    aggregate_id: probe_project.as_uuid(),
                    aggregate_revision: Revision::new(1),
                    project_id: Some(probe_project),
                    correlation_id: Uuid::from_u128(cmd_num + 70_000),
                    causation_kind: EventCausationKind::Command,
                    causation_id: None,
                    payload,
                    sensitivity: Sensitivity::Project,
                    outbox_destinations: vec![dest.to_owned()],
                }],
                capacity_reservations: Vec::new(),
                budget_reservations: Vec::new(),
            })
            .unwrap()
    };

    let rcpt1 = emit_outbox_cmd(15_641, "webhook-active");
    let before_cursor = rcpt1.receipt().event_cursor;
    for _ in 0..MAX_OUTBOX_NON_TRANSIENT_ATTEMPTS {
        let item = env
            .store
            .lease_outbox_batch("webhook-active", 1)
            .unwrap()
            .pop()
            .unwrap();
        let _ = env
            .store
            .record_outbox_non_transient_failure(
                item.event_id,
                "webhook-active",
                "permanent 410",
                Some(("mission", active_mission.as_uuid())),
            )
            .unwrap();
    }

    let (m_state, m_rev): (String, i64) = env
        .store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT state, revision FROM missions WHERE mission_id = ?1",
                [active_mission.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .unwrap();
    assert_eq!(m_state, "blocked");
    assert_eq!(m_rev, 2);

    let ReadEventsOutcome::Events { events, .. } = env
        .store
        .read_events(before_cursor.stream_id, before_cursor.sequence, 50, None)
        .unwrap()
    else {
        panic!("FIAB-1564: ReadEventsOutcome::Events attendu");
    };
    let blocked_ev = events
        .iter()
        .find(|ev| ev.event_type == "MissionBlocked" && ev.aggregate_id == active_mission.as_uuid())
        .expect("FIAB-1564: MissionBlocked doit apparaître dans le flux incrémental read_events");
    assert_eq!(blocked_ev.aggregate_revision, Revision::new(2));
    assert_eq!(
        blocked_ev.payload.get("reason").and_then(Value::as_str),
        Some("DELIVERY_DEAD_LETTER")
    );
    assert_eq!(
        blocked_ev
            .payload
            .get("destination")
            .and_then(Value::as_str),
        Some("webhook-active")
    );

    // Une cible déjà annulée ne change ni d'état ni de révision et n'émet aucun MissionBlocked.
    let rcpt2 = emit_outbox_cmd(15_642, "webhook-cancelled");
    let before_cursor2 = rcpt2.receipt().event_cursor;
    for _ in 0..MAX_OUTBOX_NON_TRANSIENT_ATTEMPTS {
        let item = env
            .store
            .lease_outbox_batch("webhook-cancelled", 1)
            .unwrap()
            .pop()
            .unwrap();
        let _ = env
            .store
            .record_outbox_non_transient_failure(
                item.event_id,
                "webhook-cancelled",
                "permanent 410",
                Some(("mission", cancelled_mission.as_uuid())),
            )
            .unwrap();
    }
    let ReadEventsOutcome::Events {
        events: after_cancelled,
        ..
    } = env
        .store
        .read_events(before_cursor2.stream_id, before_cursor2.sequence, 50, None)
        .unwrap()
    else {
        panic!(
            "FIAB-1564: ReadEventsOutcome::Events attendu après dead-letter sur mission terminale"
        );
    };
    assert!(
        !after_cancelled
            .iter()
            .any(|ev| ev.event_type == "MissionBlocked"
                && ev.aggregate_id == cancelled_mission.as_uuid()),
        "FIAB-1564: aucune transition fictive ne doit être émise pour une mission déjà terminale"
    );
}

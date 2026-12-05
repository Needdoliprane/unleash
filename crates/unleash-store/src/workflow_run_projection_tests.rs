// SPDX-License-Identifier: Apache-2.0
//! Bounded projection of the retained activation ledger.

use super::*;

fn steps_fixture() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE step_instances(
            step_id TEXT PRIMARY KEY,run_id TEXT,definition_node_id TEXT,iteration_id TEXT,
            iteration_vector TEXT,step_attempt INTEGER,state TEXT,revision INTEGER
        );",
    )
    .unwrap();
    conn
}

fn insert_step(conn: &Connection, run: RunId, ordinal: u128, node: &str, state: &str) {
    conn.execute(
        "INSERT INTO step_instances VALUES(?1,?2,?3,NULL,'[]',1,?4,1)",
        params![
            Uuid::from_u128(ordinal).to_string(),
            run.to_string(),
            node,
            state
        ],
    )
    .unwrap();
}

#[test]
fn t_f005_008_step_projection_bound_is_explicit_and_excludes_other_runs() {
    let conn = steps_fixture();
    let run = RunId::from_u128(0x5ca0);
    for ordinal in (1..=u128::from(MAX_RUN_STEP_PROJECTIONS) + 1).rev() {
        insert_step(
            &conn,
            run,
            ordinal,
            &format!("node-{ordinal:04}"),
            "running",
        );
    }
    insert_step(
        &conn,
        RunId::from_u128(0x5ca1),
        0x5ca2,
        "foreign-node",
        "failed",
    );
    let (steps, coverage) = load_step_projection(&conn, run).unwrap();
    assert_eq!(steps.len(), usize::from(MAX_RUN_STEP_PROJECTIONS));
    assert_eq!(coverage.status, WorkflowStepsCoverageStatus::Truncated);
    assert_eq!(coverage.limit, MAX_RUN_STEP_PROJECTIONS);
    assert_eq!(steps.first().unwrap().definition_node_id, "node-0001");
    assert_eq!(steps.last().unwrap().definition_node_id, "node-1000");
    assert!(
        steps
            .iter()
            .all(|step| step.state == unleash_domain::StepState::Running)
    );
    conn.execute(
        "DELETE FROM step_instances WHERE step_id=?1",
        [Uuid::from_u128(u128::from(MAX_RUN_STEP_PROJECTIONS) + 1).to_string()],
    )
    .unwrap();
    let (steps, coverage) = load_step_projection(&conn, run).unwrap();
    assert_eq!(steps.len(), usize::from(MAX_RUN_STEP_PROJECTIONS));
    assert_eq!(coverage.status, WorkflowStepsCoverageStatus::Complete);
}

#[test]
fn t_f005_008_step_projection_preserves_iterations_attempts_and_all_durable_states() {
    let conn = steps_fixture();
    let run = RunId::from_u128(0x5ca0);
    let states = [
        "ready",
        "queued",
        "running",
        "waiting_evidence",
        "awaiting_decision",
        "blocked",
        "succeeded",
        "failed",
        "cancelled",
    ];
    for (index, state) in states.iter().enumerate() {
        let ordinal = u128::try_from(index).unwrap() + 1;
        insert_step(&conn, run, ordinal, "same-node", state);
        conn.execute(
            "UPDATE step_instances SET iteration_vector=?1,step_attempt=?2,revision=?3 WHERE step_id=?4",
            params![format!("[0,{index}]"),i64::try_from(index + 1).unwrap(),i64::try_from(index + 2).unwrap(),Uuid::from_u128(ordinal).to_string()],
        ).unwrap();
    }
    let (steps, coverage) = load_step_projection(&conn, run).unwrap();
    assert_eq!(coverage.status, WorkflowStepsCoverageStatus::Complete);
    assert_eq!(steps.len(), states.len());
    for (index, (step, state)) in steps.iter().zip(states).enumerate() {
        assert_eq!(step.state.to_string(), state);
        assert_eq!(
            step.iteration_vector,
            vec![0, u32::try_from(index).unwrap()]
        );
        assert_eq!(step.step_attempt, u32::try_from(index + 1).unwrap());
        assert_eq!(step.revision.as_u64(), u64::try_from(index + 2).unwrap());
    }
}

#[test]
fn t_f005_008_step_projection_rejects_corrupted_coordinates() {
    let conn = steps_fixture();
    let run = RunId::from_u128(0x5ca0);
    insert_step(&conn, run, 1, "node", "ready");
    for vector in ["broken-json", "[-1]", "{}", "[4294967296]"] {
        conn.execute("UPDATE step_instances SET iteration_vector=?1", [vector])
            .unwrap();
        assert!(matches!(
            load_step_projection(&conn, run),
            Err(StoreError::InvariantViolation(_))
        ));
    }
    conn.execute(
        "UPDATE step_instances SET iteration_vector='[]',revision=9007199254740992",
        [],
    )
    .unwrap();
    assert!(matches!(
        load_step_projection(&conn, run),
        Err(StoreError::InvariantViolation(_))
    ));
}

#[test]
fn t_f005_008_terminal_projection_omits_tombstoned_payload() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE events (
            sequence INTEGER, event_id TEXT, aggregate_type TEXT, aggregate_id TEXT,
            aggregate_revision INTEGER, event_type TEXT, occurred_at_ms INTEGER,
            payload_json TEXT, payload_state TEXT, project_id TEXT
        );",
    )
    .unwrap();
    let run = RunId::from_u128(0x5ca0);
    let project = ProjectId::from_u128(1);
    conn.execute(
        "INSERT INTO events VALUES(1,?1,'workflow_run',?2,2,'RunTerminated',40,?3,'full',?4)",
        params![
            Uuid::from_u128(1).to_string(),
            run.to_string(),
            r#"{"state":"failed","definition_node_id":"stop","code":"STOP","message":"Arrêt"}"#,
            project.to_string(),
        ],
    )
    .unwrap();
    let read = load_terminal_observation(&conn, run, project)
        .unwrap()
        .unwrap();
    assert_eq!(read.definition_node_id, "stop");
    assert_eq!(read.state, unleash_domain::RunState::Failed);
    assert_eq!(read.observed_at_ms, 40);
    assert!(
        load_terminal_observation(&conn, RunId::from_u128(2), project)
            .unwrap()
            .is_none()
    );
    assert!(
        load_terminal_observation(&conn, run, ProjectId::from_u128(2))
            .unwrap()
            .is_none()
    );
    conn.execute(
        "UPDATE events SET payload_state='tombstone',payload_json='{}'",
        [],
    )
    .unwrap();
    assert!(
        load_terminal_observation(&conn, run, project)
            .unwrap()
            .is_none()
    );
}

const FACTS_RUN: RunId = RunId::from_u128(0x500);
const FACTS_PROJECT: ProjectId = ProjectId::from_u128(0x600);

fn facts_fixture() -> Connection {
    let conn = steps_fixture();
    conn.execute_batch(
        "CREATE TABLE tasks(task_id TEXT PRIMARY KEY, run_id TEXT, step_id TEXT, revision INTEGER, state TEXT);
         CREATE TABLE replay_workers(replay_worker_id TEXT PRIMARY KEY, run_id TEXT, step_id TEXT, revision INTEGER, state TEXT, fence INTEGER);
         CREATE TABLE actions(action_id TEXT PRIMARY KEY, run_id TEXT, step_id TEXT, project_id TEXT, state TEXT);
         CREATE TABLE events(sequence INTEGER PRIMARY KEY, event_id TEXT UNIQUE, project_id TEXT,
             aggregate_type TEXT, aggregate_id TEXT, aggregate_revision INTEGER, event_type TEXT,
             stream_id TEXT, occurred_at_ms INTEGER, payload_json TEXT, payload_state TEXT,
             causation_kind TEXT, causation_id TEXT);",
    )
    .unwrap();
    conn
}

fn observed_steps(conn: &Connection) -> Vec<WorkflowStepProjection> {
    let (mut steps, _) = load_step_projection(conn, FACTS_RUN).unwrap();
    step_facts::project_facts(conn, FACTS_RUN, FACTS_PROJECT, &mut steps).unwrap();
    steps
}

#[test]
fn t_f005_008_completion_and_approval_stay_scoped_to_retained_step_facts() {
    let conn = facts_fixture();
    insert_step(&conn, FACTS_RUN, 1, "a-task", "failed");
    insert_step(&conn, FACTS_RUN, 2, "b-leader", "awaiting_decision");
    insert_step(&conn, FACTS_RUN, 3, "c-approval", "blocked");
    let step = Uuid::from_u128(1).to_string();
    let decision = Uuid::from_u128(2).to_string();
    let approval = Uuid::from_u128(3).to_string();
    conn.execute(
        "INSERT INTO tasks VALUES('task',?1,?2,6,'failed')",
        params![FACTS_RUN.to_string(), step],
    )
    .unwrap();
    conn.execute_batch(
        "INSERT INTO events VALUES
          (1,'old-start',NULL,'task','task',2,'TaskStarted','stream',5,'{}','full','external','x'),
          (2,'start',NULL,'task','task',4,'TaskStarted','stream',100,'{}','full','external','x'),
          (3,'other-stream',NULL,'task','task',4,'TaskStarted','restored',130,'{}','full','external','x'),
          (4,'other-project','foreign','task','task',4,'TaskStarted','stream',135,'{}','full','external','x'),
          (5,'end',NULL,'task','task',6,'TaskContractRejected','stream',140,'{}','full','external','x'),
          (6,'failed',NULL,'workflow_run','',2,'RunTerminated','stream',140,
             '{\"state\":\"failed\",\"reason\":\"CONTRACT_VIOLATION\"}','full','event','end');",
    )
    .unwrap();
    conn.execute(
        "UPDATE events SET project_id=?1 WHERE project_id IS NULL",
        [FACTS_PROJECT.to_string()],
    )
    .unwrap();
    conn.execute(
        "UPDATE events SET payload_json=json_object('run_id',?1,'step_id',?2,'attempt_id',
           CASE event_id WHEN 'old-start' THEN 'old-attempt' ELSE 'attempt' END,
           'state',CASE event_type WHEN 'TaskStarted' THEN 'running' ELSE 'failed' END)
         WHERE aggregate_type='task'",
        params![FACTS_RUN.to_string(), step],
    )
    .unwrap();
    conn.execute(
        "UPDATE events SET aggregate_id=?1 WHERE event_id='failed'",
        [FACTS_RUN.to_string()],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO actions VALUES
         ('owned',?1,?2,?4,'approval_required'),
         ('elsewhere',?1,?3,'foreign','approval_required'),
         ('other-run','foreign',?3,?4,'approval_required')",
        params![
            FACTS_RUN.to_string(),
            approval,
            decision,
            FACTS_PROJECT.to_string()
        ],
    )
    .unwrap();

    let [task, decision, approval]: [_; 3] = observed_steps(&conn).try_into().unwrap();
    assert_eq!(task.duration_ms, Some(40));
    assert_eq!(task.failure_code.as_deref(), Some("CONTRACT_VIOLATION"));
    assert_eq!(task.approval_required, None);
    assert_eq!(decision.state, unleash_domain::StepState::AwaitingDecision);
    assert_eq!(decision.approval_required, None);
    assert_eq!(decision.duration_ms, None);
    assert_eq!(decision.failure_code, None);
    assert_eq!(approval.approval_required, Some(true));

    conn.execute(
        "UPDATE actions SET state='authorized' WHERE action_id='owned'",
        [],
    )
    .unwrap();
    conn.execute(
        "UPDATE events SET payload_state='tombstone',payload_json='{}' WHERE event_id='start'",
        [],
    )
    .unwrap();
    let [task, _, approval]: [_; 3] = observed_steps(&conn).try_into().unwrap();
    assert_eq!(approval.approval_required, None);
    assert_eq!(task.duration_ms, None);
    assert_eq!(task.failure_code.as_deref(), Some("CONTRACT_VIOLATION"));

    conn.execute(
        "UPDATE events SET payload_state='tombstone',payload_json='{}' WHERE event_id='failed'",
        [],
    )
    .unwrap();
    let [task, _, _]: [_; 3] = observed_steps(&conn).try_into().unwrap();
    assert_eq!(task.failure_code, None);
}

#[test]
fn t_f005_008_mechanical_step_completion_requires_the_last_fence() {
    let conn = facts_fixture();
    insert_step(&conn, FACTS_RUN, 1, "a-replay", "failed");
    let step = Uuid::from_u128(1).to_string();
    conn.execute(
        "INSERT INTO replay_workers VALUES('worker',?1,?2,6,'failed',3)",
        params![FACTS_RUN.to_string(), step],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO events VALUES
          (1,'old-start',?3,'replay_worker','worker',2,'ReplayWorkerStarted','stream',50,
              json_object('run_id',?1,'step_id',?2,'fence',2),'full','external','x'),
          (2,'failed',?3,'workflow_run',?1,4,'RunTerminated','stream',130,
              json_object('run_id',?1,'step_id',?2,'replay_worker_id','worker',
                          'fence',3,'state','failed','code','DRIVER_FAILED'),'full','external','x')",
        params![FACTS_RUN.to_string(), step, FACTS_PROJECT.to_string()],
    )
    .unwrap();
    let [step]: [_; 1] = observed_steps(&conn).try_into().unwrap();
    assert_eq!(step.duration_ms, None);
    assert_eq!(step.failure_code.as_deref(), Some("DRIVER_FAILED"));
    conn.execute(
        "UPDATE events SET payload_json=json_set(payload_json,'$.fence',3),occurred_at_ms=110
          WHERE event_id='old-start'",
        [],
    )
    .unwrap();
    let [step]: [_; 1] = observed_steps(&conn).try_into().unwrap();
    assert_eq!(step.duration_ms, Some(20));
    conn.execute(
        "UPDATE events SET occurred_at_ms=150 WHERE event_id='old-start'",
        [],
    )
    .unwrap();
    let [step]: [_; 1] = observed_steps(&conn).try_into().unwrap();
    assert_eq!(step.duration_ms, None);

    conn.execute(
        "UPDATE events SET payload_json=json_set(payload_json,'$.fence',2) WHERE event_id='failed'",
        [],
    )
    .unwrap();
    let [step]: [_; 1] = observed_steps(&conn).try_into().unwrap();
    assert_eq!(step.failure_code, None);
    conn.execute(
        "UPDATE events SET payload_json=json_set(payload_json,'$.fence',NULL) WHERE event_id='failed'",
        [],
    )
    .unwrap();
    let [step]: [_; 1] = observed_steps(&conn).try_into().unwrap();
    assert_eq!(step.duration_ms, None);
    assert_eq!(step.failure_code.as_deref(), Some("DRIVER_FAILED"));
}

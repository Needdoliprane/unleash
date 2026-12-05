// SPDX-License-Identifier: Apache-2.0
//! Bounded projection of the retained activation ledger.

#![expect(
    clippy::unwrap_used,
    reason = "Assertions on an in-memory projection fixture"
)]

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
            payload_json TEXT, payload_state TEXT
        );",
    )
    .unwrap();
    let run = RunId::from_u128(0x5ca0);
    conn.execute(
        "INSERT INTO events VALUES(1,?1,'workflow_run',?2,2,'RunTerminated',40,?3,'full')",
        params![
            Uuid::from_u128(1).to_string(),
            run.to_string(),
            r#"{"state":"failed","definition_node_id":"stop","code":"STOP","message":"Arrêt"}"#
        ],
    )
    .unwrap();
    let read = load_terminal_observation(&conn, run).unwrap().unwrap();
    assert_eq!(read.definition_node_id, "stop");
    assert_eq!(read.state, unleash_domain::RunState::Failed);
    assert_eq!(read.observed_at_ms, 40);
    assert!(
        load_terminal_observation(&conn, RunId::from_u128(2))
            .unwrap()
            .is_none()
    );
    conn.execute(
        "UPDATE events SET payload_state='tombstone',payload_json='{}'",
        [],
    )
    .unwrap();
    assert!(load_terminal_observation(&conn, run).unwrap().is_none());
}

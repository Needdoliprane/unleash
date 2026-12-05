// SPDX-License-Identifier: Apache-2.0
//! T-F005-008 / REQ-WF-008 — exact durable activations in `GetRun`.
//! T-F005-009 / REQ-WF-009 — retained step identities after reopening.

#![expect(
    clippy::unwrap_used,
    reason = "Assertions on an isolated Store fixture"
)]

#[path = "support/workflow_run.rs"]
mod workflow_run;

use serde_json::{Value, json};
use std::collections::HashSet;
use unleash_domain::{ActorId, AgentLevel, ProjectId, Revision};
use unleash_store::{StoreConfig, StoreError};
use unleash_testkit::local_test_dir;
use workflow_run::RUN;

#[test]
fn t_f005_008_step_projection_matches_persisted_activation_and_reopens() {
    let directory = local_test_dir("f005-step-projection").unwrap();
    let (fixture, create, caller) = workflow_run::prepare(
        StoreConfig::new(directory.path()),
        ActorId::new("user:step-projection").unwrap(),
        AgentLevel::N,
        |_, scope, project| {
            *scope.pointer_mut("/scopes/implementation").unwrap() =
                json!({"scope_id":project,"scope_revision":1});
        },
    );
    let project = create.project_id.unwrap();
    fixture
        .store
        .create_prepared_workflow_run(create, caller.clone())
        .unwrap();
    let prepared = fixture.store.get_run_snapshot(RUN, project, None).unwrap();
    let prepared = serde_json::to_value(prepared.value).unwrap();
    assert_eq!(prepared.get("steps"), Some(&json!([])));
    assert_eq!(
        prepared.get("steps_coverage"),
        Some(&json!({"status":"complete","limit":1000}))
    );

    fixture
        .store
        .start_prepared_workflow_run(
            fixture.envelope(23, RUN.as_uuid(), Revision::new(1), "StartRun"),
            caller,
        )
        .unwrap();
    let running = fixture.store.get_run_snapshot(RUN, project, None).unwrap();
    let running = serde_json::to_value(running.value).unwrap();
    let steps = running.get("steps").and_then(Value::as_array).unwrap();
    let [step] = steps.as_slice() else {
        panic!("expected exactly one activated step, got {steps:?}");
    };
    let durable: (String, String, String, i64, String, i64) = fixture.store.read_snapshot(|conn, _| {
        Ok(conn.query_row(
            "SELECT step_id,definition_node_id,iteration_vector,step_attempt,state,revision FROM step_instances WHERE run_id=?1",
            [RUN.to_string()],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?))
        )?)
    }).unwrap();
    assert_eq!(
        step,
        &json!({
            "step_id":durable.0,"definition_node_id":durable.1,
            "iteration_vector":serde_json::from_str::<Value>(&durable.2).unwrap(),
            "step_attempt":durable.3,"state":durable.4,"revision":durable.5,
        })
    );
    assert!(step.get("started_at_ms").is_none());
    assert!(step.get("duration_ms").is_none());
    let reopened = fixture.store.restart_same_lineage().unwrap();
    assert_eq!(
        serde_json::to_value(reopened.get_run_snapshot(RUN, project, None).unwrap().value)
            .unwrap()
            .get("steps"),
        Some(&json!(steps))
    );
    reopened.shutdown().unwrap();
}

#[test]
fn t_f005_008_step_projection_does_not_cross_project_scope() {
    let directory = local_test_dir("f005-step-projection-scope").unwrap();
    let (fixture, create, caller) = workflow_run::prepare(
        StoreConfig::new(directory.path()),
        ActorId::new("user:step-projection").unwrap(),
        AgentLevel::N,
        |_, scope, project| {
            *scope.pointer_mut("/scopes/implementation").unwrap() =
                json!({"scope_id":project,"scope_revision":1});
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
    let other = ProjectId::from_u128(0x5ca1);
    assert!(matches!(
        fixture.store.get_run_snapshot(RUN, other, None),
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        fixture
            .store
            .get_run_snapshot(RUN, project, Some(&HashSet::from([other]))),
        Err(StoreError::ScopeDenied { .. })
    ));
    fixture.store.shutdown().unwrap();
}

#[test]
fn t_f005_008_local_terminal_observation_preserves_failure_without_fabricated_step() {
    let directory = local_test_dir("f005-terminal-projection").unwrap();
    let (fixture, create, caller) = workflow_run::prepare(
        StoreConfig::new(directory.path()),
        ActorId::new("user:step-projection").unwrap(),
        AgentLevel::N,
        |workflow, scope, project| {
            *scope.pointer_mut("/scopes/implementation").unwrap() =
                json!({"scope_id":project,"scope_revision":1});
            *workflow.get_mut("body").unwrap() = json!({
                "id":"stop-here","kind":"fail","code":"STOP_BY_RULE","message":"Arrêt local vérifié"
            });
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
    let read = serde_json::to_value(
        fixture
            .store
            .get_run_snapshot(RUN, project, None)
            .unwrap()
            .value,
    )
    .unwrap();
    assert_eq!(read.get("steps"), Some(&json!([])));
    let observation = read.get("terminal_observation").unwrap();
    assert_eq!(
        observation.get("definition_node_id"),
        Some(&json!("stop-here"))
    );
    assert_eq!(observation.get("event_type"), Some(&json!("RunTerminated")));
    assert_eq!(observation.get("state"), Some(&json!("failed")));
    assert_eq!(observation.get("code"), Some(&json!("STOP_BY_RULE")));
    assert_eq!(
        observation.get("message"),
        Some(&json!("Arrêt local vérifié"))
    );
    assert!(
        observation
            .get("event_id")
            .and_then(Value::as_str)
            .is_some()
    );
    assert!(
        observation
            .get("observed_at_ms")
            .and_then(Value::as_i64)
            .is_some()
    );
    assert!(observation.get("step_id").is_none());
    fixture.store.shutdown().unwrap();
}

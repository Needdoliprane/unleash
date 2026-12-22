// SPDX-License-Identifier: Apache-2.0
//! Jalon M213 (185-R3) — Chaînes de décision F004 (`FIAB-829`, `FIAB-830`).

#![allow(
    clippy::unwrap_used,
    reason = "Tests d'intégration déterministes sur répertoire SQLite temporaire"
)]

#[allow(dead_code, reason = "Helper partagé de préparation workflow_run")]
#[path = "support/workflow_run.rs"]
mod workflow_run;

use serde_json::json;
use std::sync::Arc;
use unleash_domain::{
    ActorId, AgentLevel, CommandId, InvocationId, RequestId, Revision, TimestampMs,
};
use unleash_store::{
    StoreConfig, UnleashStore,
    decisions::{DecisionChainProgressKind, DecisionChainTurnOutcomeRequest},
    workflow_simulations::{PauseRunRequest, ResumeRunRequest},
};
use unleash_testkit::ManualClock;
use uuid::Uuid;

fn fixture(config: StoreConfig) -> (UnleashStore, String, ActorId) {
    let (f, create, caller) = workflow_run::prepare(
        config,
        ActorId::new("user:fixture-owner").unwrap(),
        AgentLevel::N,
        |_, s, p| {
            *s.pointer_mut("/scopes/implementation").unwrap() =
                json!({"scope_id": p, "scope_revision": 1});
        },
    );
    let run = workflow_run::RUN;
    f.store
        .create_prepared_workflow_run(create, caller.clone())
        .unwrap();
    f.store
        .start_prepared_workflow_run(
            f.envelope(23, run.as_uuid(), Revision::new(1), "StartRun"),
            caller.clone(),
        )
        .unwrap();
    (f.store, f.mission.to_string(), caller.actor_id)
}

fn turn(
    mission: &str,
    id: u128,
    cost: u64,
    progress: Option<Uuid>,
) -> DecisionChainTurnOutcomeRequest {
    DecisionChainTurnOutcomeRequest {
        subject_kind: "mission".into(),
        subject_id: mission.into(),
        category: "manager_decision".into(),
        project_id: None,
        invocation_id: InvocationId::from_u128(id),
        cost_micros: cost,
        progress_event_id: progress,
        progress_kind: progress.map(|_| DecisionChainProgressKind::StepTransitionWithEvidence),
        finalize_invocation_as_completed: false,
    }
}

fn progress(store: &UnleashStore, actor: &ActorId, id: u128, revision: u64) -> Uuid {
    let run = workflow_run::RUN;
    let generation = store.active_authority_generation().unwrap();
    let paused = store
        .pause_run(PauseRunRequest {
            run_id: run,
            actor_id: actor.clone(),
            authority_generation: generation,
            command_id: CommandId::from_u128(id),
            request_id: RequestId::from_u128(id),
            expected_revision: Revision::new(revision),
            activities_reconciled: true,
            reason: "pause".into(),
        })
        .unwrap();
    let resumed = store
        .resume_run(ResumeRunRequest {
            run_id: run,
            actor_id: actor.clone(),
            authority_generation: generation,
            command_id: CommandId::from_u128(id + 1),
            request_id: RequestId::from_u128(id + 1),
            expected_revision: paused.revision,
            reason: "resume".into(),
        })
        .unwrap();
    let cursor = resumed.receipt.event_cursor;
    let id: String = store
        .read_snapshot(|db, _| {
            Ok(db.query_row(
                "SELECT event_id FROM events WHERE stream_id=?1 AND sequence=?2 AND event_type='RunResumed'",
                rusqlite::params![
                    cursor.stream_id.to_string(),
                    i64::try_from(cursor.sequence.as_u64()).unwrap()
                ],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    id.parse().unwrap()
}

// FIAB-829 (T-F004-006): Redelivery of an old progress observation must not reset no-progress counter.
#[test]
fn fiab_829_older_progress_does_not_restart_budget_after_newer_observation() {
    let dir = tempfile::tempdir().unwrap();
    let config = StoreConfig::new(dir.path());
    let (store, mission, actor) = fixture(config.clone());
    let a = progress(&store, &actor, 300, 2);
    let b = progress(&store, &actor, 310, 4);
    assert_ne!(a, b);
    for (n, e) in [(1, a), (2, b)] {
        let record = store
            .record_decision_chain_turn_outcome(turn(&mission, n, 100, Some(e)))
            .unwrap();
        assert_eq!(record.last_progress_event_id, Some(e));
        assert_eq!(record.consecutive_turns, 0);
    }
    store.shutdown().unwrap();
    let store = UnleashStore::open(config).unwrap();
    for i in 3..=9 {
        let rec = store
            .record_decision_chain_turn_outcome(turn(&mission, i, 100, None))
            .unwrap();
        assert_eq!(u128::from(rec.consecutive_turns), i - 2);
    }
    let late = store
        .record_decision_chain_turn_outcome(turn(&mission, 10, 100, Some(a)))
        .unwrap();
    let repeat = store
        .record_decision_chain_turn_outcome(turn(&mission, 10, 100, Some(a)))
        .unwrap();
    assert_eq!(repeat, late);
    let stopped = store
        .prepare_human_message_decision_chain(Some(mission.parse().unwrap()), None, None)
        .unwrap();
    assert_eq!(
        (
            late.consecutive_turns,
            late.cumulative_turns,
            late.cumulative_cost_micros
        ),
        (8, 10, 1000)
    );
    assert_eq!(late.last_progress_event_id, Some(b));
    assert!(stopped.stalled);
    store.shutdown().unwrap();
}

// FIAB-830 (T-F004-006): A decision chain's cumulative cost and turn deduplication survive history compaction.
#[test]
fn fiab_830_acknowledged_turn_costs_and_replay_survive_history_compaction() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::default());
    let mut config = StoreConfig::new(dir.path());
    config.clock = clock.clone();
    let (store, mission, _) = fixture(config.clone());
    let req = turn(&mission, 71, 1200, None);
    let first = store
        .record_decision_chain_turn_outcome(req.clone())
        .unwrap();
    let second = store
        .record_decision_chain_turn_outcome(turn(&mission, 72, 3400, None))
        .unwrap();
    assert_eq!(first.cumulative_cost_micros, 1200);
    assert_eq!(
        (second.cumulative_turns, second.cumulative_cost_micros),
        (2, 4600)
    );
    assert_eq!(
        store
            .record_decision_chain_turn_outcome(req.clone())
            .unwrap(),
        second
    );
    for destination in ["clients", "harness"] {
        let mut count = 0;
        loop {
            let deliveries = store.lease_outbox_batch(destination, 32).unwrap();
            if deliveries.is_empty() {
                break;
            }
            for item in deliveries {
                if item.envelope.event_type == "DecisionChainTurnFinished" {
                    count += 1;
                }
                store
                    .ack_outbox_delivery(item.event_id, destination)
                    .unwrap();
            }
        }
        assert_eq!(count, 2);
    }
    let age = TimestampMs::new(clock.utc_ms());
    clock.advance(std::time::Duration::from_secs(8 * 86400));
    let cleaned = store.purge_history(age).unwrap();
    store.shutdown().unwrap();
    let store = UnleashStore::open(config).unwrap();
    let after = store
        .get_decision_chain_for_subject("mission", &mission, "manager_decision")
        .unwrap()
        .unwrap();
    let duplicate = store.record_decision_chain_turn_outcome(req).unwrap();
    let next = store
        .record_decision_chain_turn_outcome(turn(&mission, 73, 280, None))
        .unwrap();
    assert!(cleaned.affected_rows > 0);
    assert_eq!(
        (after.cumulative_turns, after.cumulative_cost_micros),
        (2, 4600)
    );
    assert_eq!(duplicate, after);
    assert_eq!(
        (next.cumulative_turns, next.cumulative_cost_micros),
        (3, 4880)
    );
    store.shutdown().unwrap();
}

// SPDX-License-Identifier: Apache-2.0
//! REQ-PERSIST-003 · Rétention de la première confirmation et fin des relivraisons.

use std::{sync::Arc, time::Duration};

use serde_json::Map;
use unleash_domain::{ActorId, CommandId, ProjectId, RequestId, Revision, Sha256Digest};
use unleash_protocol::{
    CommandEnvelope, EventCausationKind, ProtocolVersion, ReceiptState, Sensitivity,
};
use unleash_store::{
    AggregateKind, CommandMutation, CommitCommandRequest, EventAppendSpec,
    MAX_OUTBOX_NON_TRANSIENT_ATTEMPTS, StoreConfig, UnleashStore,
};
use unleash_testkit::ManualClock;
use uuid::Uuid;

fn fixture(
    dir: &tempfile::TempDir,
    clock: &Arc<ManualClock>,
) -> Result<UnleashStore, Box<dyn std::error::Error>> {
    let mut cfg = StoreConfig::new(dir.path());
    cfg.clock = clock.clone();
    let store = UnleashStore::open(cfg)?;
    let project = ProjectId::from_u128(10);
    store.register_principal("p1", "user", "user:fixture")?;
    store.commit_command(CommitCommandRequest {
        actor_id: ActorId::new("user:fixture")?,
        envelope: CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(11),
            command_id: CommandId::from_u128(12),
            authority_generation: store.active_authority_generation()?,
            actor_ref: Some("user:fixture".into()),
            project_id: Some(project),
            aggregate_id: project.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "CreateProject".into(),
            payload: Map::new(),
        },
        target_aggregate: AggregateKind::Project,
        operation_id: None,
        receipt_state: ReceiptState::Completed,
        result_ref: None,
        retention_days_override: None,
        fence_assertion: None,
        mutation: CommandMutation::CreateProject {
            project_id: project,
            name: "test".into(),
            weight: 1,
        },
        events: vec![EventAppendSpec {
            event_type: "ProjectCreated".into(),
            aggregate_type: AggregateKind::Project,
            aggregate_id: project.as_uuid(),
            aggregate_revision: Revision::new(1),
            project_id: Some(project),
            correlation_id: Uuid::from_u128(13),
            causation_kind: EventCausationKind::Command,
            causation_id: None,
            payload: Map::new(),
            sensitivity: Sensitivity::Project,
            outbox_destinations: vec!["a".into(), "b".into(), "c".into()],
        }],
        capacity_reservations: vec![],
        budget_reservations: vec![],
    })?;
    Ok(store)
}

#[test]
fn repeated_ack_keeps_the_first_retention_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::default());
    let store = fixture(&dir, &clock).unwrap();
    let item = store.lease_outbox_batch("a", 1).unwrap().pop().unwrap();
    store
        .apply_inbox_event("a", &item.envelope, Sha256Digest::from_bytes(b"ok"), |_| {
            Ok(())
        })
        .unwrap();
    store.ack_outbox_delivery(item.event_id, "a").unwrap();
    clock.advance(Duration::from_secs(6 * 86400));
    store.ack_outbox_delivery(item.event_id, "a").unwrap();
    clock.advance(Duration::from_millis(86_399_999));
    assert_eq!(store.purge_expired_inbox().unwrap().affected_rows, 0);
    clock.advance(Duration::from_millis(1));
    assert_eq!(store.purge_expired_inbox().unwrap().affected_rows, 1);
}

#[test]
fn late_failures_do_not_reopen_acknowledged_deliveries() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::default());
    let store = fixture(&dir, &clock).unwrap();
    let item = store.lease_outbox_batch("a", 1).unwrap().pop().unwrap();
    let id = item.event_id;
    store.ack_outbox_delivery(id, "a").unwrap();
    store.lease_outbox_batch("b", 1).unwrap();
    store.ack_outbox_delivery(id, "b").unwrap();
    let transient = store.record_outbox_transient_failure(id, "a", "late", 0);
    let permanent = store.record_outbox_non_transient_failure(id, "b", "late", None);
    clock.advance(Duration::from_secs(1));
    let store = store.restart_same_lineage().unwrap();
    let counts = ["a", "b", "c"].map(|dest| store.lease_outbox_batch(dest, 1).unwrap().len());
    assert_eq!(counts, [0, 0, 1]);
    assert!(transient.is_err() && permanent.is_err());
}

#[test]
fn delayed_outcomes_cannot_rearm_or_replace_a_dead_letter() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::default());
    let store = fixture(&dir, &clock).unwrap();
    for dest in ["a", "b", "c"] {
        for _ in 0..MAX_OUTBOX_NON_TRANSIENT_ATTEMPTS {
            let item = store.lease_outbox_batch(dest, 1).unwrap().pop().unwrap();
            store
                .record_outbox_non_transient_failure(item.event_id, dest, "fatal", None)
                .unwrap();
        }
    }
    let before = store.list_dead_letters().unwrap();
    assert_eq!(before.len(), 3);
    let id = before.first().unwrap().event_id;
    let transient = store.record_outbox_transient_failure(id, "a", "late", 0);
    let permanent = store.record_outbox_non_transient_failure(id, "b", "late", None);
    let ack = store.ack_outbox_delivery(id, "c");
    assert_eq!(store.list_dead_letters().unwrap(), before);
    assert!(transient.is_err() && permanent.is_err() && ack.is_err());
}

fn exhaust_delivery(
    store: &UnleashStore,
    consumer: &str,
    target: (&str, Uuid),
) -> Result<(), Box<dyn std::error::Error>> {
    for index in 1..=MAX_OUTBOX_NON_TRANSIENT_ATTEMPTS {
        let item = store
            .lease_outbox_batch(consumer, 1)?
            .pop()
            .ok_or("missing outbox delivery")?;
        let dead = store.record_outbox_non_transient_failure(
            item.event_id,
            consumer,
            "cannot process",
            Some(target),
        )?;
        assert_eq!(dead, index == MAX_OUTBOX_NON_TRANSIENT_ATTEMPTS);
    }
    Ok(())
}

#[test]
fn dead_letter_preserves_an_already_cancelled_workflow() {
    use unleash_domain::{RunId, RunState};
    use unleash_store::{WriteCriticality, workflow_simulations::CancelRunRequest};
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::default());
    let store = fixture(&dir, &clock).unwrap();
    let mission = Uuid::from_u128(22);
    let run = RunId::from_u128(23);
    store
        .register_workflow_version(
            "fixture:v1",
            "published",
            Sha256Digest::from_bytes(b"fixture"),
        )
        .unwrap();
    store.execute_in_writer_tx(WriteCriticality::Normal,move |tx,now| {
        tx.execute(
            "INSERT INTO missions (mission_id,project_id,owner_kind,owner_user_id,completion_policy,state,revision)
             VALUES (?1,?2,'user','p1','mechanical','active',1)",
            rusqlite::params![mission.to_string(),ProjectId::from_u128(10).to_string()],
        )?;
        tx.execute(
            "INSERT INTO workflow_runs (run_id,mission_id,workflow_version_id,selection_reason,effective_bundle_hash,state,revision,started_at_ms)
             VALUES (?1,?2,'fixture:v1','test',?3,'running',1,?4)",
            rusqlite::params![run.to_string(), mission.to_string(),Sha256Digest::from_bytes(b"bundle").to_string(),now.as_i64()],
        )?;
        Ok(())
    }).unwrap();
    let cancelled = store
        .cancel_run(CancelRunRequest {
            command_id: CommandId::from_u128(24),
            request_id: RequestId::from_u128(25),
            actor_id: ActorId::new("user:fixture").unwrap(),
            authority_generation: store.active_authority_generation().unwrap(),
            run_id: run,
            expected_revision: Revision::new(1),
            reconcile_immediately: true,
            reason: "cancel while waiting for delivery".into(),
        })
        .unwrap();
    assert_eq!(cancelled.state, RunState::Cancelled);
    exhaust_delivery(&store, "a", ("workflow_run", run.as_uuid())).unwrap();
    exhaust_delivery(&store, "b", ("mission", mission)).unwrap();
    let store = store.restart_same_lineage().unwrap();
    assert_eq!(store.list_dead_letters().unwrap().len(), 2);
    store
        .read_snapshot(|conn, _| {
            let state: String = conn.query_row(
                "SELECT state FROM missions WHERE mission_id=?1",
                [mission.to_string()],
                |r| r.get(0),
            )?;
            assert_eq!(state, "blocked");
            let row: (String, i64, Option<i64>) = conn.query_row(
                "SELECT state,revision,ended_at_ms FROM workflow_runs WHERE run_id=?1",
                [run.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            assert_eq!(
                row,
                (
                    "cancelled".to_owned(),
                    2,
                    cancelled.ended_at_ms.map(|ts| ts.as_i64())
                )
            );
            Ok(())
        })
        .unwrap();
}

#[test]
fn dead_letter_keeps_final_revisions_on_all_owner_types() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::default());
    let store = fixture(&dir, &clock).unwrap();
    let goal = Uuid::from_u128(31);
    let mission = Uuid::from_u128(32);
    let agent = Uuid::from_u128(33);
    store.execute_in_writer_tx(unleash_store::WriteCriticality::Normal, move |tx, now| {
        let project=ProjectId::from_u128(10).to_string();
        tx.execute(
            "INSERT INTO goals (goal_id,project_id,owner_kind,owner_user_id,completion_policy,state,definition_ref,revision,created_at_ms)
             VALUES (?1,?2,'user','p1','mechanical','achieved','fixture',11,?3)",
            rusqlite::params![goal.to_string(),project,now.as_i64()],
        )?;
        tx.execute(
            "INSERT INTO missions (mission_id,project_id,owner_kind,owner_user_id,completion_policy,state,revision)
             VALUES (?1,?2,'user','p1','mechanical','failed',12)",
            rusqlite::params![mission.to_string(),project],
        )?;
        tx.execute(
            "INSERT INTO agents (agent_id,level,project_id,state,revision)
             VALUES (?1,'N',?2,'retired',13)",
            rusqlite::params![agent.to_string(),project],
        )?;
        Ok(())
    }).unwrap();
    exhaust_delivery(&store, "a", ("goal", goal)).unwrap();
    exhaust_delivery(&store, "b", ("mission", mission)).unwrap();
    exhaust_delivery(&store, "c", ("agent", agent)).unwrap();
    assert_eq!(store.list_dead_letters().unwrap().len(), 3);
    store
        .read_snapshot(|conn, _| {
            let statuses: String = conn.query_row(
                "SELECT g.state || g.revision || m.state || m.revision || a.state || a.revision
             FROM goals g CROSS JOIN missions m CROSS JOIN agents a",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(statuses, "achieved11failed12retired13");
            Ok(())
        })
        .unwrap();
}

#[test]
fn resyncs_when_a_saved_cursor_is_ahead_of_the_recovered_journal() {
    use unleash_store::ReadEventsOutcome;
    let active = tempfile::tempdir().unwrap();
    let recovered = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::default());
    let mut cfg = StoreConfig::new(active.path());
    cfg.clock = clock.clone();
    let initial = UnleashStore::open(cfg.clone()).unwrap();
    let baseline = initial.latest_event_cursor().unwrap();
    initial.shutdown().unwrap();
    let mut older = StoreConfig::new(recovered.path());
    older.clock = clock.clone();
    std::fs::copy(&cfg.db_path, &older.db_path).unwrap();

    let live = fixture(&active, &clock).unwrap();
    let saved = live.latest_event_cursor().unwrap();
    let original = live.lease_outbox_batch("a", 1).unwrap().pop().unwrap();
    assert_eq!(saved.stream_id, baseline.stream_id);
    assert!(saved.sequence > baseline.sequence);
    assert_eq!(original.sequence, saved.sequence);
    live.shutdown().unwrap();

    let restored = UnleashStore::open(older).unwrap();
    assert_eq!(restored.latest_event_cursor().unwrap(), baseline);
    let at_head = restored
        .read_events(baseline.stream_id, baseline.sequence, 8, None)
        .unwrap();
    assert!(
        matches!(at_head,ReadEventsOutcome::Events {events,cursor} if events.is_empty() && cursor==baseline)
    );
    let catchup = restored
        .read_events(saved.stream_id, saved.sequence, 8, None)
        .unwrap();
    restored.shutdown().unwrap();

    // A replacement event may now occupy the saved position. Treating the
    // old cursor as current would silently skip this different event.
    let resumed = fixture(&recovered, &clock).unwrap();
    let replacement = resumed.lease_outbox_batch("a", 1).unwrap().pop().unwrap();
    assert_eq!(replacement.sequence, saved.sequence);
    assert_ne!(replacement.event_id, original.event_id);
    assert!(
        matches!(&catchup,ReadEventsOutcome::ResyncRequired {current_watermark,..}
                     if *current_watermark==baseline),
        "saved {saved:?}, recovered {baseline:?}, got {catchup:?}"
    );
    let page = resumed
        .read_events(baseline.stream_id, baseline.sequence, 8, None)
        .unwrap();
    assert!(matches!(page, ReadEventsOutcome::Events {events,..}
                    if events.len()==1 && events.first().unwrap().event_id==replacement.event_id));
}

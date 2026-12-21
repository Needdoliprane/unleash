// SPDX-License-Identifier: Apache-2.0
//! REQ-PERSIST-003 · Rétention de la première confirmation et fin des relivraisons.

#![allow(clippy::indexing_slicing, clippy::print_stdout, clippy::too_many_lines)]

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

#[test]
fn fiab_113_transient_errors_do_not_pay_for_permanent_failures() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::default());
    let mut store = fixture(&dir, &clock).unwrap();
    let mut total = [0_i64; 3];
    let mut permanent = [0_i64; 3];
    let mut early = Vec::new();
    let mut count = 0_usize;
    for round in 0..15 {
        for (i, dest) in ["a", "b", "c"].into_iter().enumerate() {
            if permanent[i] >= MAX_OUTBOX_NON_TRANSIENT_ATTEMPTS {
                continue;
            }
            let item = store.lease_outbox_batch(dest, 1).unwrap().pop().unwrap();
            assert_eq!(item.delivery_attempt, total[i]);
            total[i] += 1;
            count += 1;
            let is_transient = match i {
                0 => false,
                1 => round < 7,
                _ => round % 2 == 1,
            };
            if is_transient {
                let due = store
                    .record_outbox_transient_failure(item.event_id, dest, "outage", 0)
                    .unwrap();
                let delay = u64::try_from(due.as_i64() - clock.utc_ms()).unwrap();
                assert!((200..=60_000).contains(&delay));
                clock.advance(Duration::from_millis(delay - 1));
                assert!(store.lease_outbox_batch(dest, 1).unwrap().is_empty());
                clock.advance(Duration::from_millis(1));
            } else {
                permanent[i] += 1;
                let dead = store
                    .record_outbox_non_transient_failure(item.event_id, dest, "format error", None)
                    .unwrap();
                if dead != (permanent[i] == MAX_OUTBOX_NON_TRANSIENT_ATTEMPTS) {
                    early.push((dest, total[i], permanent[i]));
                    permanent[i] = MAX_OUTBOX_NON_TRANSIENT_ATTEMPTS;
                }
            }
        }
        if [3, 6, 9, 13].contains(&round) {
            store = store.restart_same_lineage().unwrap();
        }
    }
    println!("attempts={count} total={total:?} first_premature_closures={early:?}");
    assert!(early.is_empty(), "premature closure {early:?}");
    assert_eq!(total, [8, 15, 15]);
    let dead = store.list_dead_letters().unwrap();
    assert_eq!(dead.len(), 3);
    assert_eq!(
        dead.iter().map(|d| d.delivery_attempt).collect::<Vec<_>>(),
        [8, 15, 15]
    );
    let mut cfg = store.config().clone();
    store.shutdown().unwrap();
    cfg.consumer_version = "2.0".to_owned();
    let store = UnleashStore::open(cfg.clone()).unwrap();
    assert!(store.list_dead_letters().unwrap().is_empty());
    for i in 1..=MAX_OUTBOX_NON_TRANSIENT_ATTEMPTS {
        let item = store.lease_outbox_batch("b", 1).unwrap().pop().unwrap();
        assert_eq!(item.delivery_attempt, i - 1);
        assert_eq!(
            store
                .record_outbox_non_transient_failure(item.event_id, "b", "again", None)
                .unwrap(),
            i == MAX_OUTBOX_NON_TRANSIENT_ATTEMPTS
        );
    }
    store.shutdown().unwrap();
    cfg.consumer_version = "3.0".to_owned();
    let store = UnleashStore::open(cfg).unwrap();
    assert!(store.lease_outbox_batch("b", 1).unwrap().is_empty());
    assert_eq!(store.list_dead_letters().unwrap().len(), 1);
    println!("restart v2 reset 8 permanent failures, v3 did not rearm again");
}

#[test]
fn fiab_113_seven_transient_plus_one_permanent_vs_eight_permanent_two_consumers_restart() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::default());
    let mut store = fixture(&dir, &clock).unwrap();

    // Consumer "a": 7 transient failures + restart + 1 permanent failure => MUST NOT dead-letter.
    for t in 0..7 {
        let item = store.lease_outbox_batch("a", 1).unwrap().pop().unwrap();
        assert_eq!(item.delivery_attempt, t);
        let due = store
            .record_outbox_transient_failure(item.event_id, "a", "network blip", 0)
            .unwrap();
        let wait_ms = u64::try_from(due.as_i64() - clock.utc_ms()).unwrap();
        clock.advance(Duration::from_millis(wait_ms));
    }
    store = store.restart_same_lineage().unwrap();
    let item_a = store.lease_outbox_batch("a", 1).unwrap().pop().unwrap();
    assert_eq!(item_a.delivery_attempt, 7);
    let dead_a = store
        .record_outbox_non_transient_failure(item_a.event_id, "a", "schema invalid", None)
        .unwrap();
    println!(
        "consumer=a after 7 transient + 1 permanent: delivery_attempt=8, dead_letter={dead_a}"
    );
    assert!(
        !dead_a,
        "FIAB-113: 7 transient + 1 permanent MUST NOT dead-letter consumer a"
    );

    // Consumer "b": 8 permanent failures across a restart => MUST dead-letter on 8th.
    for p in 1..=MAX_OUTBOX_NON_TRANSIENT_ATTEMPTS {
        if p == 5 {
            store = store.restart_same_lineage().unwrap();
        }
        let item_b = store.lease_outbox_batch("b", 1).unwrap().pop().unwrap();
        assert_eq!(item_b.delivery_attempt, p - 1);
        let dead_b = store
            .record_outbox_non_transient_failure(item_b.event_id, "b", "fatal payload", None)
            .unwrap();
        assert_eq!(
            dead_b,
            p == MAX_OUTBOX_NON_TRANSIENT_ATTEMPTS,
            "consumer b dead_letter mismatch at permanent attempt {p}"
        );
    }

    // Restart again and verify consumer "a" is still deliverable while consumer "b" is dead-lettered.
    store = store.restart_same_lineage().unwrap();
    let dead = store.list_dead_letters().unwrap();
    assert_eq!(dead.len(), 1);
    assert_eq!(dead[0].consumer_id, "b");
    assert_eq!(dead[0].delivery_attempt, 8);
    let resumed_a = store.lease_outbox_batch("a", 1).unwrap().pop().unwrap();
    assert_eq!(resumed_a.delivery_attempt, 8);
    store.ack_outbox_delivery(resumed_a.event_id, "a").unwrap();
    assert!(store.lease_outbox_batch("a", 1).unwrap().is_empty());
    println!(
        "consumer=b dead_lettered at 8 permanent; consumer=a stayed open after 7t+1p across restart and acked cleanly"
    );
}

#[test]
fn fiab_113_retryable_outage_before_last_ack_does_not_close_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::default());
    let store = fixture(&dir, &clock).unwrap();
    for _ in 0..7 {
        let item = store.lease_outbox_batch("a", 1).unwrap().pop().unwrap();
        assert!(
            !store
                .record_outbox_non_transient_failure(item.event_id, "a", "format", None)
                .unwrap()
        );
    }
    let item = store.lease_outbox_batch("a", 1).unwrap().pop().unwrap();
    let due = store
        .record_outbox_transient_failure(item.event_id, "a", "offline", 0)
        .unwrap();
    clock.advance(Duration::from_millis(
        u64::try_from(due.as_i64() - clock.utc_ms()).unwrap(),
    ));
    let store = store.restart_same_lineage().unwrap();
    let final_item = store.lease_outbox_batch("a", 1).unwrap().pop().unwrap();
    assert_eq!(final_item.delivery_attempt, 8);
    store.ack_outbox_delivery(final_item.event_id, "a").unwrap();
    assert!(store.list_dead_letters().unwrap().is_empty());
    assert!(store.lease_outbox_batch("a", 1).unwrap().is_empty());
}

#[test]
fn fiab_113_mixed_transient_counts_check_constraint_and_v36_compat() {
    use unleash_store::{CURRENT_SCHEMA_VERSION, StoreError, StoreOpenStage, WriteCriticality};

    // 1. Verify mixed transient counts (0, 1, 3, 5, 7, 8, 12) never prematurely close delivery.
    for transient_count in [0_i64, 1, 3, 5, 7, 8, 12] {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(ManualClock::default());
        let mut store = fixture(&dir, &clock).unwrap();
        for _ in 0..transient_count {
            let item = store.lease_outbox_batch("a", 1).unwrap().pop().unwrap();
            let due = store
                .record_outbox_transient_failure(item.event_id, "a", "temp-outage", 0)
                .unwrap();
            clock.advance(Duration::from_millis(
                u64::try_from(due.as_i64() - clock.utc_ms()).unwrap(),
            ));
        }
        store = store.restart_same_lineage().unwrap();
        for p in 1..=MAX_OUTBOX_NON_TRANSIENT_ATTEMPTS {
            let item = store.lease_outbox_batch("a", 1).unwrap().pop().unwrap();
            assert_eq!(item.delivery_attempt, transient_count + p - 1);
            let dead = store
                .record_outbox_non_transient_failure(item.event_id, "a", "perm", None)
                .unwrap();
            assert_eq!(dead, p == MAX_OUTBOX_NON_TRANSIENT_ATTEMPTS);
        }
        let dead = store.list_dead_letters().unwrap();
        assert_eq!(dead.len(), 1);
        assert_eq!(dead[0].delivery_attempt, transient_count + 8);
    }

    // 2. Verify SQLite STRICT CHECK (permanent_failures BETWEEN 0 AND delivery_attempt).
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::default());
    let store = fixture(&dir, &clock).unwrap();
    let res_gt = store.execute_in_writer_tx(WriteCriticality::Normal, |tx, _| {
        tx.execute(
            "UPDATE outbox SET permanent_failures = 2, delivery_attempt = 1 WHERE destination = 'a'",
            [],
        )?;
        Ok(())
    });
    assert!(
        res_gt.is_err(),
        "CHECK(permanent_failures BETWEEN 0 AND delivery_attempt) must reject 2 > 1"
    );
    let res_neg = store.execute_in_writer_tx(WriteCriticality::Normal, |tx, _| {
        tx.execute(
            "UPDATE outbox SET permanent_failures = -1 WHERE destination = 'a'",
            [],
        )?;
        Ok(())
    });
    assert!(
        res_neg.is_err(),
        "CHECK(permanent_failures BETWEEN 0 AND delivery_attempt) must reject -1"
    );
    let db_path = store.config().db_path.clone();
    let cfg = store.config().clone();
    store.shutdown().unwrap();

    // 3. Existing v36 DB compatibility boundary (ADR-23 / FIAB-113 §5): fail-closed without mutation.
    assert_eq!(CURRENT_SCHEMA_VERSION, 37);
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "user_version", 36_i64).unwrap();
    }
    let bytes_before = std::fs::read(&db_path).unwrap();
    let err = UnleashStore::open_classified(cfg).expect_err("v36 DB must be refused fail-closed");
    assert_eq!(err.stage, StoreOpenStage::ReadOnlyPreflight);
    assert!(matches!(
        err.error,
        StoreError::UnsupportedSchemaVersion {
            found: 36,
            supported_max: 37
        }
    ));
    assert_eq!(
        std::fs::read(&db_path).unwrap(),
        bytes_before,
        "v36 database bytes must stay untouched on refusal"
    );
    println!(
        "v36 compatibility boundary verified: ReadOnlyPreflight UnsupportedSchemaVersion(36 -> 37), 0 bytes mutated"
    );
}

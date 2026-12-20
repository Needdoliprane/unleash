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

fn fixture(dir: &tempfile::TempDir, clock: &Arc<ManualClock>) -> UnleashStore {
    let mut cfg = StoreConfig::new(dir.path());
    cfg.clock = clock.clone();
    let store = UnleashStore::open(cfg).unwrap();
    let project = ProjectId::from_u128(10);
    store
        .register_principal("p1", "user", "user:fixture")
        .unwrap();
    store
        .commit_command(CommitCommandRequest {
            actor_id: ActorId::new("user:fixture").unwrap(),
            envelope: CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(11),
                command_id: CommandId::from_u128(12),
                authority_generation: store.active_authority_generation().unwrap(),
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
        })
        .unwrap();
    store
}

#[test]
fn repeated_ack_keeps_the_first_retention_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::default());
    let store = fixture(&dir, &clock);
    let item = store.lease_outbox_batch("a", 1).unwrap().pop().unwrap();
    store
        .apply_inbox_event("a", &item.envelope, Sha256Digest::from_bytes(b"ok"), |_| {
            Ok(())
        })
        .unwrap();
    store.ack_outbox_delivery(item.event_id, "a").unwrap();
    clock.advance(Duration::from_secs(6 * 86400));
    store.ack_outbox_delivery(item.event_id, "a").unwrap();
    clock.advance(Duration::from_secs(86400) - Duration::from_millis(1));
    assert_eq!(store.purge_expired_inbox().unwrap().affected_rows, 0);
    clock.advance(Duration::from_millis(1));
    assert_eq!(store.purge_expired_inbox().unwrap().affected_rows, 1);
}

#[test]
fn late_failures_do_not_reopen_acknowledged_deliveries() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::default());
    let store = fixture(&dir, &clock);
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
    let store = fixture(&dir, &clock);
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

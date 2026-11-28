// SPDX-License-Identifier: Apache-2.0
//! REQ-PERSIST-001 — fin de reprise et événement causal dans le Store.

use std::error::Error;

use serde_json::{Map, json};
use unleash_domain::{DaemonInstanceId, DaemonMode};
use unleash_protocol::{EventCausationKind, EventCursor, EventEnvelope};
use unleash_store::{
    DaemonShutdownPhase, DaemonStateRow, ReadEventsOutcome, StoreConfig, UnleashStore,
};
use unleash_testkit::local_test_dir;

#[test]
fn t_f002_001_finishes_daemon_recovery_with_the_started_event() -> Result<(), Box<dyn Error>> {
    let directory = local_test_dir("f002-recovery")?;
    let store = UnleashStore::open(StoreConfig::new(directory.path()))?;
    let previous = store.daemon_state()?;
    let instance = DaemonInstanceId::from_u128(0xf002);
    let (recovering, previous_mode, started) =
        store.enter_daemon_recovery("fixture-boot", instance)?;
    assert_eq!(previous_mode, previous.mode);
    assert_eq!(recovering.mode, DaemonMode::Recovering);
    assert_eq!(started.event_type, "DaemonRecoveryStarted");
    assert_eq!(started.stream_id, recovering.stream_id);
    assert_eq!(started.aggregate_revision, recovering.revision);

    let (finished, events): (DaemonStateRow, Vec<EventEnvelope>) =
        store.finish_daemon_recovery(previous_mode, started.event_id, Vec::new())?;
    assert_eq!(finished.mode, DaemonMode::Ready);
    assert_eq!(finished.revision, recovering.revision.next());
    assert_eq!(finished.daemon_instance_id, instance);
    assert_eq!(finished.daemon_epoch, recovering.daemon_epoch);
    assert_eq!(finished.stream_id, started.stream_id);
    assert_eq!(store.daemon_state()?, finished);

    let [ready] = events.as_slice() else {
        return Err(format!("Un événement DaemonReady attendu, reçu {events:?}").into());
    };
    assert_eq!(ready.event_type, "DaemonReady");
    assert_eq!(ready.stream_id, started.stream_id);
    assert!(ready.sequence > started.sequence);
    assert_eq!(ready.aggregate_id, started.aggregate_id);
    assert_eq!(ready.aggregate_revision, finished.revision);
    assert_eq!(ready.causation.kind, EventCausationKind::Event);
    assert_eq!(ready.causation.id, started.event_id.to_string());
    assert_eq!(ready.correlation_id, started.event_id);

    let cursor = EventCursor::new(ready.stream_id, ready.sequence);
    assert_eq!(
        store.read_events(started.stream_id, started.sequence, 2, None)?,
        ReadEventsOutcome::Events { events, cursor }
    );
    store.shutdown()?;
    Ok(())
}

#[test]
fn t_f002_001_persists_daemon_shutdown_events_once() -> Result<(), Box<dyn Error>> {
    let directory = local_test_dir("f002-shutdown")?;
    let config = StoreConfig::new(directory.path());
    let store = UnleashStore::open(config.clone())?;
    let instance = DaemonInstanceId::from_u128(0xf002);
    let (_, previous_mode, started) = store.enter_daemon_recovery("fixture-boot", instance)?;
    let (ready, recovery_events) =
        store.finish_daemon_recovery(previous_mode, started.event_id, Vec::new())?;
    let recovery_completed = recovery_events.last().ok_or("DaemonReady attendu")?;

    let requested_payload = Map::from_iter([("reason".to_owned(), json!("fixture shutdown"))]);
    let requested = store
        .persist_daemon_shutdown_phase(DaemonShutdownPhase::Draining, requested_payload.clone())?
        .ok_or("DaemonStopRequested attendu")?;
    let draining = store.daemon_state()?;
    assert_eq!(draining.mode, DaemonMode::Draining);
    assert_eq!(draining.revision, ready.revision.next());
    assert_eq!(requested.event_type, "DaemonStopRequested");
    assert_eq!(requested.payload, requested_payload);
    assert!(requested.sequence > recovery_completed.sequence);
    assert!(
        store
            .persist_daemon_shutdown_phase(
                DaemonShutdownPhase::Draining,
                requested_payload.clone(),
            )?
            .is_none()
    );
    assert_eq!(store.daemon_state()?, draining);

    let stopped_payload = Map::from_iter([
        ("stop_outcome".to_owned(), json!("partial")),
        ("retained_services".to_owned(), json!(["fixture-service"])),
        ("unknown_services".to_owned(), json!([])),
        ("reason".to_owned(), json!("fixture shutdown")),
    ]);
    let stopped = store
        .persist_daemon_shutdown_phase(DaemonShutdownPhase::Stopped, stopped_payload.clone())?
        .ok_or("DaemonStopped attendu")?;
    let finished = store.daemon_state()?;
    assert_eq!(finished.mode, DaemonMode::Stopped);
    assert_eq!(finished.revision, draining.revision.next());
    assert_eq!(stopped.event_type, "DaemonStopped");
    assert_eq!(stopped.payload, stopped_payload);
    assert!(stopped.sequence > requested.sequence);

    for (event, state) in [(&requested, &draining), (&stopped, &finished)] {
        assert_eq!(state.stream_id, ready.stream_id);
        assert_eq!(state.authority_generation, ready.authority_generation);
        assert_eq!(event.stream_id, state.stream_id);
        assert_eq!(event.aggregate_id, state.authority_generation.as_uuid());
        assert_eq!(event.aggregate_revision, state.revision);
        assert_eq!(event.causation.kind, EventCausationKind::External);
        assert_eq!(event.causation.id, "daemon_shutdown");
    }
    for (phase, payload) in [
        (DaemonShutdownPhase::Stopped, stopped_payload),
        (DaemonShutdownPhase::Draining, requested_payload),
    ] {
        assert!(
            store
                .persist_daemon_shutdown_phase(phase, payload)?
                .is_none()
        );
    }
    assert_eq!(store.daemon_state()?, finished);
    store.shutdown()?;

    let reopened = UnleashStore::open(config)?;
    assert_eq!(reopened.daemon_state()?, finished);
    let cursor = EventCursor::new(ready.stream_id, stopped.sequence);
    assert_eq!(
        reopened.read_events(ready.stream_id, recovery_completed.sequence, 8, None)?,
        ReadEventsOutcome::Events {
            events: vec![requested, stopped],
            cursor,
        }
    );
    reopened.shutdown()?;
    Ok(())
}

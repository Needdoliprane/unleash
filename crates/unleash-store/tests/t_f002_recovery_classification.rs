// SPDX-License-Identifier: Apache-2.0
//! REQ-PERSIST-001 — fin de reprise et événement causal dans le Store.

use std::error::Error;

use unleash_domain::{DaemonInstanceId, DaemonMode};
use unleash_protocol::{EventCausationKind, EventCursor, EventEnvelope};
use unleash_store::{DaemonStateRow, ReadEventsOutcome, StoreConfig, UnleashStore};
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

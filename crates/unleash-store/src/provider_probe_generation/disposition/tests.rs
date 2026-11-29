//! Exercise the preparation disposition transaction with a held `SQLite` admission.

use super::{UnleashStore, WriteCriticality, dispose};
use crate as fixture_store;
use crate::{
    AdmissionCommit, AdmissionDecision, AdmissionUnit, BrokerActionSnapshot, BrokerPhase,
    CommitOutcome, ReadEventsOutcome,
};
use serde_json::{Value, json};
use std::sync::Arc;
use unleash_domain::{ActionId, ActionState, ProviderProbeId, RequestId, Sha256Digest};
use unleash_protocol::{CommandEnvelope, EventEnvelope, ProviderDialectKind, canonical_sha256};

#[path = "../../../tests/support/provider_probe_generation_fixture.rs"]
mod generation_fixture;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

#[test]
fn t_f012_015_preparation_disposition_releases_the_reservation_once() -> TestResult {
    let (store, _directory, clock, caller, pool, mandate) =
        generation_fixture::setup(ProviderDialectKind::OllamaChat);
    let (command, admission) =
        generation_fixture::admit_generation_fixture(&store, &caller, mandate)?;
    let probe = ProviderProbeId::from_uuid(command.aggregate_id);
    let accepted = store
        .lookup_provider_validation_command(&command, &caller)?
        .ok_or("generation preparation receipt missing")?;
    let action = admission.inputs.probe.context.action_id;
    let original = store
        .inspect_broker_action(action)?
        .ok_or("staged generation action missing")?;
    assert_eq!(original.state, ActionState::Authorizing);
    assert_eq!(admission.commit.unit, AdmissionUnit::Probe(probe));

    let authorization =
        generation_fixture::authorize_generation_dispatch(&store, &admission.inputs.probe)?;
    let BrokerPhase::Dispatch { decision, .. } = authorization.phase else {
        return Err("fixture generation did not commit an authorization".into());
    };
    assert_eq!(decision.action_id, action);
    assert_eq!(decision.evaluation_id, original.evaluation_id);
    assert_eq!(
        decision.payload_digest,
        Sha256Digest::from_bytes(&admission.inputs.body)
    );
    let request_digest = admission
        .inputs
        .managed_transport
        .ok_or("admitted managed request digest missing")?
        .request_digest;

    // This tests the writer after proof validation. The fixture supplies only its
    // private digest input, using the real original admission and durable decision.
    let config = store.config().clone();
    let original_admission = Arc::clone(&admission.original);
    let proof_digest = Sha256Digest::from_bytes(b"fixture preparation refusal proof");
    let cursor = store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        dispose(
            tx,
            &config,
            now,
            &original_admission,
            &decision,
            proof_digest,
        )
    })?;

    let after = store
        .inspect_broker_action(action)?
        .ok_or("generation action missing after constructor failure")?;
    assert_eq!(after.evaluation_id, original.evaluation_id);
    assert_eq!(after.intent_digest, original.intent_digest);
    assert!(after.dispatch_id.is_none());
    assert_generation_has_no_dispatch(&store, action)?;
    assert_probe_reservation_released(&store, probe)?;
    assert_eq!(after.state, ActionState::Denied);
    assert_eq!(after.revision, original.revision.next().next());
    let closed =
        read_generation_refusal(&store, &original, &after, &admission.commit, request_digest)?;
    assert_eq!(cursor.stream_id, closed.0.stream_id);
    assert_eq!(cursor.sequence, closed.0.sequence);
    assert!(store.execution_admission_snapshot(pool)?.active.is_empty());

    clock.advance_ms(1);
    let replay = CommandEnvelope {
        request_id: RequestId::from_u128(0xf012_0531),
        ..command
    };
    assert_eq!(
        store.commit_provider_generation_preparation(&replay, &caller)?,
        CommitOutcome::IdempotentReplay(accepted)
    );
    assert!(
        store
            .read_waiting_managed_generation(&replay, &caller)?
            .is_none()
    );
    let replayed = store
        .inspect_broker_action(action)?
        .ok_or("generation action missing after replay")?;
    assert_eq!(replayed, after);
    assert_eq!(
        read_generation_refusal(
            &store,
            &original,
            &replayed,
            &admission.commit,
            request_digest
        )?,
        closed
    );
    assert!(store.execution_admission_snapshot(pool)?.active.is_empty());
    assert_generation_has_no_dispatch(&store, action)?;
    assert_probe_reservation_released(&store, probe)
}

#[test]
fn t_f012_015_waiting_generation_reads_its_attested_launch_dispatch() -> TestResult {
    let (store, _directory, clock, caller, pool, mandate) =
        generation_fixture::setup(ProviderDialectKind::OllamaChat);
    let observer = generation_fixture::OBSERVER;
    store.register_principal(observer, "system", observer)?;
    let (command, probe) = generation_fixture::prepare_probe(&store, &caller, mandate, 0xf012_0690);
    let action = probe.context.action_id;
    let probe_id = probe.context.probe_id;
    let accepted = store
        .lookup_provider_validation_command(&command, &caller)?
        .ok_or("generation preparation receipt missing")?;
    let listener = generation_fixture::recorded_service(&store, &caller, &command)?;
    let launch_dispatch = listener.dispatch_id;
    let evidence =
        store.stage_managed_provider_generation_placement(&command, &caller, listener)?;
    let (admission, candidate) =
        store.admit_staged_managed_generation(&command, &caller, evidence, |_, unit| {
            Ok((AdmissionDecision::Wait, unit))
        })?;
    assert_eq!(candidate, AdmissionUnit::Probe(probe_id));
    assert!(admission.is_none());
    assert!(store.execution_admission_snapshot(pool)?.active.is_empty());
    let waiting = store
        .inspect_broker_action(action)?
        .ok_or("waiting generation action missing")?;
    assert_eq!(waiting.state, ActionState::Authorizing);

    clock.advance_ms(1);
    let replay = CommandEnvelope {
        request_id: RequestId::from_u128(0xf012_0691),
        ..command
    };
    assert_eq!(
        store.commit_provider_generation_preparation(&replay, &caller)?,
        CommitOutcome::IdempotentReplay(accepted)
    );
    let (placement, evaluation) = store
        .read_managed_generation_placement(&replay, &caller)?
        .ok_or("waiting generation placement missing")?;
    assert_eq!(
        placement.ok_or("staged generation placement missing")?,
        (evidence, launch_dispatch)
    );
    assert_eq!(evaluation.evaluation_id, waiting.evaluation_id);
    assert_generation_has_no_dispatch(&store, action)?;
    let placement_count: i64 = store.read_snapshot(|conn, _| {
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM evidence WHERE action_id=?1 AND producer_id=?2",
            rusqlite::params![action.to_string(), observer],
            |row| row.get(0),
        )?)
    })?;
    assert_eq!(placement_count, 1);
    Ok(())
}

fn assert_generation_has_no_dispatch(store: &UnleashStore, action: ActionId) -> TestResult {
    let absent: bool = store.read_snapshot(|conn, _| {
        Ok(conn.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM action_dispatches WHERE action_id=?1)
               AND NOT EXISTS(SELECT 1 FROM broker_dispatches WHERE action_id=?1)
               AND NOT EXISTS(SELECT 1 FROM broker_phase_records WHERE action_id=?1
                   AND (phase_key='dispatch' OR phase_key LIKE 'observation:%'))",
            [action.to_string()],
            |row| row.get(0),
        )?)
    })?;
    assert!(
        absent,
        "constructor refusal must precede any durable dispatch"
    );
    Ok(())
}

fn generation_action_events(
    store: &UnleashStore,
    original: &BrokerActionSnapshot,
) -> TestResult<Vec<EventEnvelope>> {
    let start = original.last_event_cursor;
    let ReadEventsOutcome::Events { events, .. } =
        store.read_events(start.stream_id, start.sequence, 64, None)?
    else {
        return Err("generation preparation event stream unavailable".into());
    };
    Ok(events
        .into_iter()
        .filter(|event| event.aggregate_id == original.action_id.as_uuid())
        .collect())
}

fn read_generation_refusal(
    store: &UnleashStore,
    original: &BrokerActionSnapshot,
    after: &BrokerActionSnapshot,
    admission: &AdmissionCommit,
    request_digest: Sha256Digest,
) -> TestResult<(EventEnvelope, i64)> {
    let AdmissionUnit::Probe(probe) = admission.unit else {
        return Err("constructor refusal did not belong to a generation probe".into());
    };
    let mut events = generation_action_events(store, original)?.into_iter();
    let authorized = events.next().ok_or("generation authorization missing")?;
    let refusal = events.next().ok_or("durable constructor refusal missing")?;
    assert!(events.next().is_none());
    assert_eq!(authorized.event_type, "ActionAuthorized");
    assert_eq!(
        refusal.event_type,
        "ProviderProbeGenerationPreparationRefused"
    );
    assert_eq!(refusal.stream_id, authorized.stream_id);
    assert!(refusal.sequence > authorized.sequence);
    assert_eq!(refusal.aggregate_revision, after.revision);
    assert!(!refusal.payload.contains_key("dispatch_id"));
    assert_eq!(refusal.payload_hash, canonical_sha256(&refusal.payload)?);
    let _: Sha256Digest = refusal
        .payload
        .get("disposition_digest")
        .and_then(Value::as_str)
        .ok_or("durable disposition digest missing")?
        .parse()?;
    for (key, expected) in [
        ("schema_version", json!(1)),
        ("probe_id", json!(probe)),
        ("action_id", json!(original.action_id)),
        ("evaluation_id", json!(original.evaluation_id)),
        ("intent_digest", json!(original.intent_digest)),
        ("request_digest", json!(request_digest)),
        ("reservation_id", json!(admission.reservation_id)),
        ("lease_id", json!(admission.lease.lease_id)),
        ("fence", json!(admission.lease.fence)),
    ] {
        assert_eq!(refusal.payload.get(key), Some(&expected), "{key}");
    }

    let (probe_state, lease, released_at): (String, String, Option<i64>) =
        store.read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT p.state, l.state, r.released_at_ms FROM provider_probes p
                 JOIN resource_leases l ON l.owner_type='provider_probe' AND l.owner_id=p.probe_id
                 JOIN capacity_reservations r
                   ON r.owner_type='provider_probe' AND r.owner_id=p.probe_id
                 WHERE p.probe_id=?1 AND l.lease_id=?2 AND r.reservation_id=?3",
                rusqlite::params![
                    probe.to_string(),
                    admission.lease.lease_id.to_string(),
                    admission.reservation_id.to_string()
                ],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?)
        })?;
    assert_eq!(probe_state, "ended");
    assert_eq!(lease, "released");
    Ok((
        refusal,
        released_at.ok_or("reservation release time missing")?,
    ))
}

fn assert_probe_reservation_released(store: &UnleashStore, probe: ProviderProbeId) -> TestResult {
    let (count, state): (i64, String) = store.read_snapshot(|conn, _| {
        Ok(conn.query_row(
            "SELECT count(*), min(state) FROM capacity_reservations
             WHERE owner_type='provider_probe' AND owner_id=?1",
            [probe.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?)
    })?;
    assert_eq!(count, 1);
    assert_eq!(state, "released");
    Ok(())
}

//! T-F012-015 / AC-F012-015 / REQ-MODEL-015 : issues d'une génération managée et d'un lancement
//! refusé avant tout processus, engagées par leurs ports dédiés du writer dans `SQLite` réel.
//! Aucun réseau, aucun processus fils, aucun confinement simulé : seuls les contrats du writer.

use super::*;
use unleash_protocol::ProviderTestPhase;
use unleash_store::{BrokerPhaseCommit, ManagedGenerationObservation};

// T-F012-015 / AC-F012-015 / REQ-MODEL-015 — tout type public porte `Debug`.
#[test]
fn t_f012_015_managed_launch_and_generation_types_implement_debug() {
    fn assert_debug<T: std::fmt::Debug>() {}
    assert_debug::<unleash_store::AttestedProviderServiceLaunch>();
    assert_debug::<unleash_store::ManagedGenerationDispatchPermit>();
    assert_debug::<unleash_store::ManagedOllamaTransport>();
    assert_debug::<unleash_store::ProviderServiceLaunchPermit>();
}

// T-F012-015 / AC-F012-015 / REQ-MODEL-015 — un échec certain survenu avant tout processus
// fils est un refus net : échec observé sans effet, jamais une issue inconnue.
#[test]
fn t_f012_015_launch_refused_before_any_process_is_a_certain_failure()
-> Result<(), Box<dyn std::error::Error>> {
    use unleash_store::{ProviderServiceLaunchOutcome, ProviderServiceLaunchRefusal};
    let (store, _root, _clock, caller, _pool, mandate) = setup(ProviderDialectKind::OllamaChat);
    let (command, _probe) = prepare_probe(&store, &caller, mandate, 0xf012_06a1);
    let (context, dispatch) = dispatched_launch(&store, &caller, &command)?;
    let commit = store.commit_provider_service_launch_observation(
        context.launch_id,
        dispatch,
        ProviderServiceLaunchOutcome::NotStarted {
            cause: ProviderServiceLaunchRefusal::RuntimeInUse,
        },
    )?;
    assert!(!commit.replayed);
    let after = store
        .inspect_broker_action(context.action_id)?
        .ok_or("missing launch action")?;
    assert_eq!(after.state, unleash_domain::ActionState::ObservedFailure);
    assert_eq!(after.dispatch_id, Some(dispatch));
    assert_eq!(after.last_event_cursor, commit.event_cursor);
    assert!(
        store
            .read_attested_provider_service_launch(dispatch)
            .is_err()
    );

    let payload = read_observed_event(&store, &commit)?;
    assert_eq!(payload.get("state"), Some(&json!("observed_failure")));
    assert!(payload.get("provider_service_launch").is_none());
    let record = payload
        .get("provider_service_launch_refusal")
        .ok_or("missing launch refusal")?;
    assert_eq!(record.get("cause"), Some(&json!("runtime_in_use")));
    assert_eq!(
        record.get("context_digest"),
        Some(&json!(canonical_sha256(&context)?))
    );
    assert_eq!(
        payload.get("output_digest"),
        Some(&json!(canonical_sha256(record)?))
    );
    Ok(())
}

// T-F012-015 / AC-F012-015 / REQ-MODEL-015 — le refus engagé se rejoue exactement ; une autre
// cause, une attestation ou une issue inconnue ne le remplacent pas.
#[test]
fn t_f012_015_launch_refusal_replays_exactly_and_cannot_be_replaced()
-> Result<(), Box<dyn std::error::Error>> {
    use unleash_store::{ProviderServiceLaunchOutcome, ProviderServiceLaunchRefusal};
    let (store, _root, _clock, caller, _pool, mandate) = setup(ProviderDialectKind::OllamaChat);
    let (command, _probe) = prepare_probe(&store, &caller, mandate, 0xf012_06a2);
    let (context, dispatch) = dispatched_launch(&store, &caller, &command)?;
    let action = context.action_id;
    let refused = ProviderServiceLaunchOutcome::NotStarted {
        cause: ProviderServiceLaunchRefusal::RuntimeInUse,
    };
    let commit = store.commit_provider_service_launch_observation(
        context.launch_id,
        dispatch,
        refused.clone(),
    )?;
    let replay =
        store.commit_provider_service_launch_observation(context.launch_id, dispatch, refused)?;
    assert!(replay.replayed);
    assert_eq!(replay.event_cursor, commit.event_cursor);
    let engaged = store.inspect_broker_action(action)?;
    for divergent in [
        ProviderServiceLaunchOutcome::NotStarted {
            cause: ProviderServiceLaunchRefusal::StalePermit,
        },
        ProviderServiceLaunchOutcome::Unconfirmed,
    ] {
        assert!(
            store
                .commit_provider_service_launch_observation(context.launch_id, dispatch, divergent)
                .is_err()
        );
    }
    let proof = fixture_service_attestation(&store, &context)?;
    assert!(
        store
            .commit_provider_service_launch_observation(
                context.launch_id,
                dispatch,
                ProviderServiceLaunchOutcome::Attested(Box::new(proof)),
            )
            .is_err()
    );
    assert_eq!(store.inspect_broker_action(action)?, engaged);
    assert_eq!(count_observations(&store, action)?, 1);
    Ok(())
}

// T-F012-015 / AC-F012-015 / REQ-MODEL-015 — le port d'observation dédié n'admet que l'issue
// qualifiée de ce dispatch : le port générique et tout fait divergent restent refusés.
#[test]
fn t_f012_015_managed_generation_observation_refuses_generic_or_divergent_facts()
-> Result<(), Box<dyn std::error::Error>> {
    use unleash_domain::ActionState::{ObservedSuccess, OutcomeUnknown};

    let (store, _root, _clock, caller, _pool, mandate) = setup(ProviderDialectKind::OllamaChat);
    let (permit, request, native, intent_digest) = dispatched_generation(&store, &caller, mandate)?;
    let action = native.action_id;
    let observation = |state, digest| {
        generation_observation(&store, &request, &native, intent_digest, state, digest)
    };
    let success = || observation(ObservedSuccess, Some(native.outcome_digest));

    assert!(store.commit_broker_phase(success()).is_err());
    assert!(
        store
            .commit_managed_generation_observation(&permit, success(), None)
            .is_err()
    );
    for divergent in [
        ManagedGenerationObservation {
            dispatch_id: unleash_domain::DispatchId::from_u128(0xf012_0699),
            ..native.clone()
        },
        ManagedGenerationObservation {
            action_id: unleash_domain::ActionId::from_u128(0xf012_0698),
            ..native.clone()
        },
        ManagedGenerationObservation {
            request_digest: Sha256Digest::from_bytes(b"another native request"),
            ..native.clone()
        },
        ManagedGenerationObservation {
            schema_version: 2,
            ..native.clone()
        },
    ] {
        assert!(
            store
                .commit_managed_generation_observation(&permit, success(), Some(divergent))
                .is_err()
        );
    }
    let unknown = observation(OutcomeUnknown, None);
    // Une issue inconnue n'adopte jamais un fait natif ; un succès porte toujours son empreinte.
    assert!(
        store
            .commit_managed_generation_observation(&permit, unknown.clone(), Some(native.clone()))
            .is_err()
    );
    assert!(
        store
            .commit_managed_generation_observation(
                &permit,
                observation(OutcomeUnknown, Some(native.outcome_digest)),
                None,
            )
            .is_err()
    );
    assert!(
        store
            .commit_managed_generation_observation(
                &permit,
                observation(ObservedSuccess, None),
                Some(native.clone()),
            )
            .is_err()
    );
    let before = store
        .inspect_broker_action(action)?
        .ok_or("missing probe action")?;
    assert_eq!(before.state, unleash_domain::ActionState::Dispatching);
    assert_eq!(count_observations(&store, action)?, 0);

    // Les refus n'ont rien engagé : l'issue inconnue qualifiée est la seule observation admise.
    assert!(
        store
            .commit_managed_generation_observation(&permit, unknown, None)
            .is_ok()
    );
    let after = store
        .inspect_broker_action(action)?
        .ok_or("missing probe action")?;
    assert_eq!(after.state, unleash_domain::ActionState::OutcomeUnknown);
    assert_eq!(count_observations(&store, action)?, 1);
    Ok(())
}

// T-F012-015 / AC-F012-015 / REQ-MODEL-015 — une issue inconnue est consignée sans fait natif
// ni empreinte ; le port générique reste fermé.
#[test]
fn t_f012_015_managed_generation_unknown_outcome_is_recorded_without_a_native_fact()
-> Result<(), Box<dyn std::error::Error>> {
    let (store, _root, _clock, caller, _pool, mandate) = setup(ProviderDialectKind::OllamaChat);
    let (permit, request, native, intent_digest) = dispatched_generation(&store, &caller, mandate)?;
    let action = native.action_id;
    let unknown = generation_observation(
        &store,
        &request,
        &native,
        intent_digest,
        unleash_domain::ActionState::OutcomeUnknown,
        None,
    );
    assert!(store.commit_broker_phase(unknown.clone()).is_err());
    assert!(
        store
            .commit_managed_generation_observation(&permit, unknown.clone(), Some(native))
            .is_err()
    );
    let commit = store.commit_managed_generation_observation(&permit, unknown.clone(), None)?;
    assert!(!commit.replayed);
    let after = store
        .inspect_broker_action(action)?
        .ok_or("missing probe action")?;
    assert_eq!(after.state, unleash_domain::ActionState::OutcomeUnknown);
    assert_eq!(after.dispatch_id, Some(permit.dispatch_id()));
    let payload = read_observed_event(&store, &commit)?;
    assert_eq!(payload.get("state"), Some(&json!("outcome_unknown")));
    assert_eq!(payload.get("output_digest"), Some(&Value::Null));
    assert!(payload.get("managed_generation_observation").is_none());
    let profile = store
        .get_provider_profile_snapshot(PROFILE, 1, None)?
        .value
        .ok_or("missing configured profile")?;
    assert!(
        profile
            .observations
            .iter()
            .all(|observation| observation.phase != ProviderTestPhase::GenerationProbe)
    );
    let replay = store.commit_managed_generation_observation(&permit, unknown, None)?;
    assert!(replay.replayed);
    assert_eq!(replay.event_cursor, commit.event_cursor);
    assert_eq!(count_observations(&store, action)?, 1);
    Ok(())
}

// T-F012-015 / AC-F012-015 / REQ-MODEL-015 — le motif local est conservé dans le reçu exact,
// tandis que le probe reste admis et conserve sa lease et sa réservation.
#[test]
fn t_f012_015_managed_generation_unknown_with_reason_keeps_the_lease()
-> Result<(), Box<dyn std::error::Error>> {
    use unleash_domain::ActionState::OutcomeUnknown;

    let (store, _root, _clock, caller, pool, mandate) = setup(ProviderDialectKind::OllamaChat);
    let (handoff, request) = authorized_generation_fixture(&store, &caller, mandate)?;
    let (permit, request, native, intent_digest) =
        dispatch_generation_fixture(&store, &handoff, request)?;
    let action = native.action_id;
    let probe = handoff.inputs.probe.context.probe_id;
    let read_execution = || read_generation_execution(&store, probe, handoff.commit.as_ref());
    let execution = read_execution()?;
    assert_eq!(execution.state, "admitted");
    assert_eq!(execution.lease_state, "held");
    assert_eq!(execution.reservation_state, "held");
    assert_eq!(execution.released_at_ms, None);
    let before_pool = store.execution_admission_snapshot(pool)?;
    assert_eq!(before_pool.pool.current_occupation, 1);
    assert_eq!(count_observations(&store, action)?, 0);

    let mut unknown = generation_observation(
        &store,
        &request,
        &native,
        intent_digest,
        OutcomeUnknown,
        None,
    );
    let BrokerPhase::Observation { reason, .. } = &mut unknown.phase else {
        return Err("expected generation observation".into());
    };
    *reason = Some("local generation deadline".to_owned());

    let commit = store.commit_managed_generation_observation(&permit, unknown.clone(), None)?;
    assert!(!commit.replayed);
    let after = store
        .inspect_broker_action(action)?
        .ok_or("missing probe action")?;
    assert_eq!(after.state, OutcomeUnknown);
    assert_eq!(after.dispatch_id, Some(permit.dispatch_id()));
    assert_eq!(after.last_event_cursor, commit.event_cursor);

    let sequence = i64::try_from(commit.event_cursor.sequence.as_u64())?;
    let encoded: String = store.read_snapshot(|conn, _| {
        Ok(conn.query_row(
            "SELECT phase_json FROM broker_phase_records WHERE action_id=?1 AND event_sequence=?2",
            rusqlite::params![action.to_string(), sequence],
            |row| row.get(0),
        )?)
    })?;
    let stored: Value = serde_json::from_str(&encoded)?;
    assert_eq!(
        stored.get("phase"),
        Some(&serde_json::to_value(&unknown.phase)?)
    );

    let payload = read_observed_event(&store, &commit)?;
    assert_eq!(payload.get("state"), Some(&json!("outcome_unknown")));
    assert_eq!(payload.get("output_digest"), Some(&Value::Null));
    assert!(payload.get("managed_generation_observation").is_none());
    let read_profile = || store.get_provider_profile_snapshot(PROFILE, 1, None);
    let snapshot = read_profile()?;
    let profile = snapshot.value.ok_or("missing configured profile")?;
    assert!(
        profile
            .observations
            .iter()
            .all(|observation| observation.phase != ProviderTestPhase::GenerationProbe)
    );
    assert_eq!(read_execution()?, execution);
    let after_pool = store.execution_admission_snapshot(pool)?;
    assert_eq!(after_pool.pool, before_pool.pool);
    assert_eq!(after_pool.active, before_pool.active);

    let replay = store.commit_managed_generation_observation(&permit, unknown, None)?;
    assert_eq!(
        replay,
        BrokerPhaseCommit {
            replayed: true,
            ..commit
        }
    );
    assert_eq!(count_observations(&store, action)?, 1);
    assert_eq!(read_profile()?.cursor, snapshot.cursor);
    assert_eq!(read_execution()?, execution);
    let replayed_pool = store.execution_admission_snapshot(pool)?;
    assert_eq!(replayed_pool.pool, after_pool.pool);
    assert_eq!(replayed_pool.active, after_pool.active);
    Ok(())
}

// T-F012-015 / AC-F012-015 / REQ-MODEL-015 — le succès observé est engagé par le port dédié,
// lié au marqueur durable du dispatch, puis se rejoue sans seconde observation.
#[test]
fn t_f012_015_managed_generation_observed_success_commits_once_through_its_port()
-> Result<(), Box<dyn std::error::Error>> {
    let (store, _root, clock, caller, _pool, mandate) = setup(ProviderDialectKind::OllamaChat);
    verify_managed_generation_profile(&store, &clock, &caller, mandate)
}

// T-F012-015 / REQ-MODEL-015 — le succès natif dispose de l'admission exacte une seule fois.
#[test]
fn t_f012_015_managed_generation_success_releases_its_execution_once()
-> Result<(), Box<dyn std::error::Error>> {
    use unleash_domain::ActionState::{Dispatching, ObservedSuccess};

    let (store, _root, clock, caller, pool, mandate) = setup(ProviderDialectKind::OllamaChat);
    let (handoff, request) = authorized_generation_fixture(&store, &caller, mandate)?;
    let (permit, request, native, intent_digest) =
        dispatch_generation_fixture(&store, &handoff, request)?;
    let admission = handoff.commit.as_ref();
    let probe = handoff.inputs.probe.context.probe_id;
    let action = native.action_id;
    let read_execution = || read_generation_execution(&store, probe, admission);

    let before = store.execution_admission_snapshot(pool)?;
    let [active] = before.active.as_slice() else {
        return Err("expected one admitted fixture probe".into());
    };
    assert_eq!(active.unit, AdmissionUnit::Probe(probe));
    assert_eq!(active.reservation_id, admission.reservation_id);
    assert_eq!(before.pool.current_occupation, 1);
    let revision = i64::try_from(admission.revision.as_u64())?;
    assert_eq!(
        read_execution()?,
        ProbeExecution {
            state: "admitted".to_owned(),
            revision,
            lease_state: "held".to_owned(),
            reservation_state: "held".to_owned(),
            released_at_ms: None,
        }
    );
    let before_action = store
        .inspect_broker_action(action)?
        .ok_or("missing probe action")?;
    assert_eq!(before_action.state, Dispatching);
    assert_eq!(before_action.dispatch_id, Some(permit.dispatch_id()));
    assert_eq!(count_observations(&store, action)?, 0);

    clock.advance_ms(1);
    let released_at_ms = store.config().clock.now_ms().as_i64();
    let success = generation_observation(
        &store,
        &request,
        &native,
        intent_digest,
        ObservedSuccess,
        Some(native.outcome_digest),
    );
    let commit = store.commit_managed_generation_observation(
        &permit,
        success.clone(),
        Some(native.clone()),
    )?;
    assert!(!commit.replayed);
    let observed = store
        .inspect_broker_action(action)?
        .ok_or("missing observed probe action")?;
    assert_eq!(observed.state, ObservedSuccess);
    assert_eq!(observed.last_event_cursor, commit.event_cursor);
    let completed = read_execution()?;
    assert_eq!(
        completed,
        ProbeExecution {
            state: "ended".to_owned(),
            revision: revision + 1,
            lease_state: "released".to_owned(),
            reservation_state: "released".to_owned(),
            released_at_ms: Some(released_at_ms),
        },
        "the committed observation must close its probe and release its lease and slot"
    );
    let after = store.execution_admission_snapshot(pool)?;
    assert!(after.active.is_empty());
    assert_eq!(after.pool.current_occupation, 0);

    clock.advance_ms(1);
    let replay = store.commit_managed_generation_observation(&permit, success, Some(native))?;
    assert!(replay.replayed);
    assert_eq!(replay.event_cursor, commit.event_cursor);
    assert_eq!(replay.revision, commit.revision);
    assert_eq!(count_observations(&store, action)?, 1);
    assert_eq!(read_execution()?, completed);
    let replayed = store.execution_admission_snapshot(pool)?;
    assert_eq!(replayed.source_revision, after.source_revision);
    assert_eq!(replayed.active, after.active);
    assert_eq!(replayed.pool, after.pool);
    Ok(())
}

// T-F012-015 / REQ-MODEL-015 — un reçu ne peut pas attester un fait encore à venir.
#[test]
fn t_f012_015_managed_generation_completion_requires_fact_before_receipt()
-> Result<(), Box<dyn std::error::Error>> {
    use unleash_domain::ActionState::{Dispatching, ObservedSuccess};

    let (store, _root, clock, caller, pool, mandate) = setup(ProviderDialectKind::OllamaChat);
    let (handoff, request) = authorized_generation_fixture(&store, &caller, mandate)?;
    let (permit, request, mut native, intent_digest) =
        dispatch_generation_fixture(&store, &handoff, request)?;
    let probe = handoff.inputs.probe.context.probe_id;
    let admission = handoff.commit.as_ref();
    let action = native.action_id;
    let before_action = store
        .inspect_broker_action(action)?
        .ok_or("missing probe action")?;
    assert_eq!(before_action.state, Dispatching);
    let before_execution = read_generation_execution(&store, probe, admission)?;
    assert_eq!(before_execution.state, "admitted");
    assert_eq!(before_execution.lease_state, "held");
    assert_eq!(before_execution.reservation_state, "held");
    let before_pool = store.execution_admission_snapshot(pool)?;
    assert_eq!(before_pool.pool.current_occupation, 1);

    // Le reçu précède le fait, lui-même antérieur à l'instant du writer.
    clock.advance_ms(1);
    let success = generation_observation(
        &store,
        &request,
        &native,
        intent_digest,
        ObservedSuccess,
        Some(native.outcome_digest),
    );
    clock.advance_ms(1);
    native.observed_at_ms = store.config().clock.now_ms();
    clock.advance_ms(1);

    let result = store.commit_managed_generation_observation(&permit, success, Some(native));
    assert!(
        matches!(&result, Err(StoreError::EvidenceUnavailable(_))),
        "a receipt preceding its native observation must be refused: {result:?}"
    );
    assert_eq!(count_observations(&store, action)?, 0);
    assert_eq!(store.inspect_broker_action(action)?, Some(before_action));
    assert_eq!(
        read_generation_execution(&store, probe, admission)?,
        before_execution
    );
    let after_pool = store.execution_admission_snapshot(pool)?;
    assert_eq!(after_pool.source_revision, before_pool.source_revision);
    assert_eq!(after_pool.active, before_pool.active);
    assert_eq!(after_pool.pool, before_pool.pool);
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
struct ProbeExecution {
    state: String,
    revision: i64,
    lease_state: String,
    reservation_state: String,
    released_at_ms: Option<i64>,
}

fn read_generation_execution(
    store: &UnleashStore,
    probe: ProviderProbeId,
    admission: &unleash_store::AdmissionCommit,
) -> Result<ProbeExecution, StoreError> {
    store.read_snapshot(|conn, _| {
        Ok(conn.query_row(
            "SELECT p.state, p.revision, l.state, r.state, r.released_at_ms
             FROM provider_probes p
             JOIN resource_leases l ON l.owner_type='provider_probe' AND l.owner_id=p.probe_id
             JOIN capacity_reservations r ON r.owner_type='provider_probe' AND r.owner_id=p.probe_id
             WHERE p.probe_id=?1 AND l.lease_id=?2 AND r.reservation_id=?3",
            rusqlite::params![
                probe.to_string(),
                admission.lease.lease_id.to_string(),
                admission.reservation_id.to_string(),
            ],
            |row| {
                Ok(ProbeExecution {
                    state: row.get(0)?,
                    revision: row.get(1)?,
                    lease_state: row.get(2)?,
                    reservation_state: row.get(3)?,
                    released_at_ms: row.get(4)?,
                })
            },
        )?)
    })
}

// T-F012-015 / AC-F012-015 / REQ-MODEL-015 — la projection repose sur les liaisons
// existantes et relit le même fait dans une base V020.
#[test]
fn t_f012_015_managed_generation_observation_projects_on_v020()
-> Result<(), Box<dyn std::error::Error>> {
    let (store, _root, clock, caller, _pool, mandate) =
        setup_with(ProviderDialectKind::OllamaChat, |config| {
            config.max_supported_schema_version = 20;
        });
    assert_eq!(store.daemon_state()?.schema_version, 20);
    verify_managed_generation_profile(&store, &clock, &caller, mandate)
}

fn verify_managed_generation_profile(
    store: &UnleashStore,
    clock: &ManualClock,
    caller: &CallerAuthority,
    mandate: unleash_domain::ReceiptId,
) -> Result<(), Box<dyn std::error::Error>> {
    use unleash_store::ReceiptInspectionOutcome;

    let (permit, request, native, intent_digest) = dispatched_generation(store, caller, mandate)?;
    let action = native.action_id;
    let ReceiptInspectionOutcome::Full(inspection) =
        store.inspect_command_receipt(&caller.actor_id, CommandId::from_u128(0xf012_0670))?
    else {
        return Err("missing fixture generation receipt".into());
    };
    let read_profile = || store.get_provider_profile_snapshot(PROFILE, 1, None);
    let before = read_profile()?.value.ok_or("missing configured profile")?;
    assert!(
        before
            .observations
            .iter()
            .all(|observation| observation.phase != ProviderTestPhase::GenerationProbe)
    );

    // La date native doit rester distincte de l'instant d'engagement du reçu broker.
    clock.advance_ms(1);
    let success = generation_observation(
        store,
        &request,
        &native,
        intent_digest,
        unleash_domain::ActionState::ObservedSuccess,
        Some(native.outcome_digest),
    );
    let commit = store.commit_managed_generation_observation(
        &permit,
        success.clone(),
        Some(native.clone()),
    )?;
    assert!(!commit.replayed);
    let after = store
        .inspect_broker_action(action)?
        .ok_or("missing probe action")?;
    assert_eq!(after.state, unleash_domain::ActionState::ObservedSuccess);
    assert_eq!(after.dispatch_id, Some(native.dispatch_id));
    assert_eq!(after.last_event_cursor, commit.event_cursor);
    let payload = read_observed_event(store, &commit)?;
    assert_eq!(payload.get("state"), Some(&json!("observed_success")));
    assert_eq!(
        payload.get("output_digest"),
        Some(&json!(native.outcome_digest))
    );
    assert_eq!(
        payload.pointer("/managed_generation_observation/request_digest"),
        Some(&json!(native.request_digest))
    );
    assert_eq!(
        payload.pointer("/managed_generation_observation/response_digest"),
        Some(&json!(native.response_digest))
    );

    let snapshot = read_profile()?;
    assert_eq!(snapshot.cursor.stream_id, commit.event_cursor.stream_id);
    assert!(snapshot.cursor.sequence >= commit.event_cursor.sequence);
    let profile = snapshot.value.ok_or("missing configured profile")?;
    let mut generation = profile
        .observations
        .iter()
        .filter(|observation| observation.phase == ProviderTestPhase::GenerationProbe);
    let observed = generation
        .next()
        .ok_or("managed generation missing from profile projection")?;
    assert!(generation.next().is_none());
    assert_eq!(observed.probe_id.as_uuid(), inspection.receipt.aggregate_id);
    assert_eq!(
        Some(observed.result_ref.as_str()),
        inspection.receipt.result_ref.as_deref()
    );
    assert_eq!(observed.observed_at_ms, native.observed_at_ms);
    assert_eq!(
        serde_json::to_value(observed.status)?,
        json!("generation_observed")
    );

    let replay = store.commit_managed_generation_observation(&permit, success, Some(native))?;
    assert!(replay.replayed);
    assert_eq!(replay.event_cursor, commit.event_cursor);
    assert_eq!(count_observations(store, action)?, 1);
    assert_eq!(
        serde_json::to_value(read_profile()?.value)?,
        serde_json::to_value(Some(profile))?
    );
    Ok(())
}

/// Permis de transport, requête autorisée, fait natif synthétique et intention de la génération.
type DispatchedGeneration = (
    unleash_store::ManagedGenerationDispatchPermit,
    BrokerPhaseRequest,
    ManagedGenerationObservation,
    Sha256Digest,
);

fn dispatched_generation(
    store: &UnleashStore,
    caller: &CallerAuthority,
    mandate: unleash_domain::ReceiptId,
) -> Result<DispatchedGeneration, Box<dyn std::error::Error>> {
    let (handoff, request) = authorized_generation_fixture(store, caller, mandate)?;
    dispatch_generation_fixture(store, &handoff, request)
}

fn dispatch_generation_fixture(
    store: &UnleashStore,
    handoff: &unleash_store::ManagedGenerationAdmission,
    request: BrokerPhaseRequest,
) -> Result<DispatchedGeneration, Box<dyn std::error::Error>> {
    let action = handoff.inputs.probe.context.action_id;
    let intent_digest = store
        .inspect_broker_action(action)?
        .ok_or("missing probe action")?
        .intent_digest;
    let transport = handoff
        .inputs
        .managed_transport
        .ok_or("missing native binding")?;
    let permit = store.commit_managed_generation_dispatch(
        &handoff.commit,
        request.clone(),
        transport.request_digest,
    )?;
    let dispatch_id = permit.dispatch_id();
    Ok((
        permit,
        request,
        ManagedGenerationObservation {
            schema_version: 1,
            action_id: action,
            dispatch_id,
            request_digest: transport.request_digest,
            response_digest: Sha256Digest::from_bytes(b"fixture ndjson body"),
            outcome_digest: Sha256Digest::from_bytes(b"fixture native outcome"),
            observed_at_ms: store.config().clock.now_ms(),
        },
        intent_digest,
    ))
}

fn generation_observation(
    store: &UnleashStore,
    authorized: &BrokerPhaseRequest,
    native: &ManagedGenerationObservation,
    intent_digest: Sha256Digest,
    state: unleash_domain::ActionState,
    output_digest: Option<Sha256Digest>,
) -> BrokerPhaseRequest {
    use unleash_store::{BrokerActionReceipt, BrokerObservationCause};
    BrokerPhaseRequest {
        expected_revision: Revision::new(3),
        phase: BrokerPhase::Observation {
            action_id: native.action_id,
            intent_digest,
            observation_revision: Revision::new(1),
            cause: BrokerObservationCause::Execution,
            reason: None,
            receipt: BrokerActionReceipt {
                action_id: native.action_id,
                evaluation_id: authorized.evaluation.evaluation_id,
                dispatch_id: native.dispatch_id,
                decision_ref: "generation-transport-fixture".into(),
                state,
                output_digest,
                enforcement_refs: vec![],
                remote_audit_ref: None,
                remote_audit_unavailable: true,
                observed_at_ms: store.config().clock.now_ms(),
            },
        },
        ..authorized.clone()
    }
}

/// Lancement préparé et autorisé par les seuls ports du writer, encore non observé.
fn dispatched_launch(
    store: &UnleashStore,
    caller: &CallerAuthority,
    template: &CommandEnvelope,
) -> Result<
    (
        unleash_store::ProviderServiceLaunchContext,
        unleash_domain::DispatchId,
    ),
    Box<dyn std::error::Error>,
> {
    use unleash_store::{
        BrokerAuthorizationCause, BrokerAuthorizationDecision, BrokerAuthorizationOutcome,
        BrokerExecutor, ProviderServiceLaunchFingerprint,
    };
    let id = 0xf012_06a0;
    let command = launch_plan_envelope(template, id, store.config().clock.now_ms().as_i64())?;
    store.prepare_provider_service_launch(caller.clone(), command.clone())?;
    let context = store.read_provider_service_launch_for_authorization(&command, caller)?;
    store.commit_provider_service_launch_authorizing(&command, caller)?;
    let current = store
        .inspect_broker_action(context.action_id)?
        .ok_or("missing launch action")?;
    let intent = context.broker_intent()?;
    let decision = BrokerAuthorizationDecision {
        action_id: context.action_id,
        evaluation_id: current.evaluation_id,
        source_evaluation_id: None,
        decision_ref: "launch-refusal-fixture-allow".into(),
        policy_revision: context.policy_revision,
        scope_revision: context.scope_revision,
        payload_digest: intent.payload_digest,
        expiry: Some(context.plan.deadline),
        applied_obligations: vec![],
        fallback_policy_ref: None,
        from_cache: false,
        executor: BrokerExecutor::Unleash,
    };
    let authorization = BrokerPhaseRequest {
        authority_generation: command.authority_generation,
        expected_revision: current.revision,
        evaluation: BrokerEvaluation {
            evaluation_id: current.evaluation_id,
            previous_evaluation_id: None,
        },
        phase: BrokerPhase::Authorization {
            action_id: context.action_id,
            intent_digest: intent.intent_digest,
            outcome: BrokerAuthorizationOutcome::Authorized {
                decision: decision.clone(),
            },
            cause: BrokerAuthorizationCause::Evaluation,
        },
    };
    store.commit_provider_service_launch_broker_phase(&command, caller, authorization.clone())?;
    let dispatch_id = unleash_domain::DispatchId::from_u128(id);
    store.commit_provider_service_launch_dispatch(
        &command,
        caller,
        BrokerPhaseRequest {
            expected_revision: Revision::new(2),
            phase: BrokerPhase::Dispatch {
                action_id: context.action_id,
                intent_digest: intent.intent_digest,
                decision,
                dispatch_id,
                fence: context.lineage_fence,
            },
            ..authorization
        },
        ProviderServiceLaunchFingerprint {
            context_digest: intent.payload_digest,
            executable_digest: context.plan.executable_digest,
            command_digest: context.plan.command_digest,
            environment_digest: context.plan.environment_digest,
            confinement_digest: context.plan.confinement_digest,
        },
    )?;
    Ok((context, dispatch_id))
}

/// Commande interne de préparation au plan synthétique, sur l'identité `id`.
fn launch_plan_envelope(
    template: &CommandEnvelope,
    id: u128,
    now: i64,
) -> Result<CommandEnvelope, Box<dyn std::error::Error>> {
    let mut command = template.clone();
    command.request_id = RequestId::from_u128(id);
    command.command_id = CommandId::from_u128(id);
    command.aggregate_id = Uuid::from_u128(id);
    command.command_type = "PrepareProviderServiceLaunch".into();
    command.payload = serde_json::from_value(json!({
        "profile_id":PROFILE, "profile_version":1, "backend":"macos_seatbelt_strict_service_v1",
        "executable":"/fixture/inert", "executable_digest":Sha256Digest::from_bytes(b"build"),
        "command_digest":Sha256Digest::from_bytes(b"command"),
        "environment_digest":Sha256Digest::from_bytes(b"environment"),
        "confinement_digest":Sha256Digest::from_bytes(b"confinement"),
        "deadline":now+60_000,
    }))?;
    Ok(command)
}

/// Payload publié aux clients de l'événement `ActionObserved` d'une phase.
fn read_observed_event(
    store: &UnleashStore,
    commit: &BrokerPhaseCommit,
) -> Result<Value, Box<dyn std::error::Error>> {
    let sequence = i64::try_from(commit.event_cursor.sequence.as_u64())?;
    let raw: String = store.read_snapshot(move |conn, _| {
        Ok(conn.query_row(
            "SELECT e.payload_json FROM events e JOIN outbox o ON o.event_id=e.event_id
             WHERE e.sequence=?1 AND e.event_type='ActionObserved' AND o.destination='clients'",
            [sequence],
            |row| row.get(0),
        )?)
    })?;
    Ok(serde_json::from_str(&raw)?)
}

fn count_observations(
    store: &UnleashStore,
    action: unleash_domain::ActionId,
) -> Result<i64, StoreError> {
    store.read_snapshot(move |conn, _| {
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM broker_phase_records WHERE action_id=?1 AND phase_key LIKE 'observation:%'",
            [action.to_string()],
            |row| row.get(0),
        )?)
    })
}

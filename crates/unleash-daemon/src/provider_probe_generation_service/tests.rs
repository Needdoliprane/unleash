// SPDX-License-Identifier: Apache-2.0
//! Local ledger witness for the managed generation start job.

use super::decision::GenerationDecisionError;
use super::{
    GenerationActivity, GenerationExchange, GenerationListenerTarget, GenerationRoute,
    GenerationTransport, run_start_job,
};
use crate::auth::{AuthenticatedSession, Capability};
use crate::broker_activity::BrokerActivity;
use crate::ipc::{DaemonRuntimeState, SocketAccess};
use crate::subscriptions::SubscriptionHub;
use crate::{admission_fixture, workflow_run::workflow_task};
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex, OnceLock, RwLock,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use tokio::sync::{Mutex as AsyncMutex, Semaphore, mpsc, watch};
use unleash_action_broker::{ActionBrokerError, ActionExecutionFailure};
use unleash_browser::LocalInventorySearchPaths;
use unleash_domain::{
    ActionId, ActionState, ActorId, CommandId, DataLocality, DispatchId, InvocationId,
    MicrosAmount, ProviderProbeId, ReceiptId, RequestId, ReservationId, Revision, Sha256Digest,
    TimestampMs,
};
use unleash_model_router::connect_transport::OwnedLoopbackPeer;
use unleash_platform::{BootIdentity, IdentityBackend, OsProcessIdentity, StartIdentity};
use unleash_protocol::{
    ClientKind, CommandEnvelope, EventCursor, EventEnvelope, ProtocolVersion, ProviderTestLimits,
    ProviderTestPhase, ReceiptState, canonical_sha256,
};
use unleash_scheduler::{Decision, ExecutionUnit};
use unleash_store::{
    AdmissionEligibilityObservation, AdmissionUnit, AdmissionUrgency, AggregateKind,
    BrokerActionSnapshot, BrokerAuthorizationCause, BrokerAuthorizationDecision,
    BrokerAuthorizationOutcome, BrokerEvaluation, BrokerExecutor, BrokerObservationCause,
    BrokerPhase, BrokerPhaseRequest, CallerAuthority, CallerRole, CommandMutation,
    CommitCommandRequest, CutpointObserver, ExecutionPoolParams, ExecutionPoolSettings,
    LocalValidationStatus, ManagedGenerationObservation, ManagedProviderListener,
    NoopCutpointObserver, PLACEMENT_OBSERVER_PRINCIPAL, PolicyIsolationMode, PolicyScopeKind,
    PrepareObjectRequest, ProviderProbeMandateChange, ProviderProbeMandateIssue,
    ProviderServiceLaunchAttestation, ProviderServiceLaunchFingerprint,
    ProviderServiceLaunchOutcome, ProviderServiceProcessIdentity, PublishObjectReferenceRequest,
    ReadEventsOutcome, SettingsPatch, SettingsScopeKind, StagedManagedGenerationPlacement,
    StoreConfig, StoreCutpoint, StoreError, UnleashStore, WriteCriticality,
};
use unleash_testkit::{ManualClock, local_test_dir};
use uuid::Uuid;

const PROFILE_ID: Uuid = Uuid::from_u128(0xf012_0519);

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

// T-F012-015 / REQ-MODEL-015
#[test]
fn t_f012_015_start_hands_off_the_same_prepared_probe_once() -> TestResult {
    let fixture = GenerationEnvironment::new()?;
    let store = &fixture.store;
    let caller = &fixture.caller;
    let command = generation_command(store, caller)?;
    let listener = recorded_service(store, caller)?;
    let accepted = store
        .commit_provider_generation_preparation(&command, caller)?
        .receipt()
        .clone();
    let cursor = accepted.event_cursor;
    let state = fixture.runtime_state(cursor)?;
    let probe = ProviderProbeId::from_uuid(command.aggregate_id);
    let action = store
        .inspect_provider_probe(probe)?
        .ok_or("generation preparation missing")?
        .context
        .action_id;
    let calls = Arc::new(AtomicUsize::new(0));
    fixture.clock.advance_ms(1);

    let first = Some(FixtureListener::First(listener));
    let (staged, _) = run_start_job_with_fixture(&fixture, &state, &command, first, &calls)?
        .ok_or("the start job did not stage the verified placement")?;
    let completed = store
        .inspect_broker_action(action)?
        .ok_or("generation action missing after placement")?;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "start must hand off staged placement {staged} once, action is {:?}",
        completed.state
    );
    assert_eq!(completed.state, ActionState::ObservedSuccess);
    let events = generation_start_events(store, cursor)?;
    assert_generation_start_completed(&events, probe, &completed)?;
    assert_probe_reservation_released(store, probe)?;

    let profile = store
        .get_provider_profile_snapshot(PROFILE_ID, 1, command.project_id)?
        .value
        .ok_or("configured profile missing")?;
    assert_eq!(profile.profile_id, PROFILE_ID);
    assert_eq!(profile.profile_version, 1);
    let mut generations = profile
        .observations
        .iter()
        .filter(|summary| summary.phase == ProviderTestPhase::GenerationProbe);
    let generation = generations
        .next()
        .ok_or("durable generation result missing")?;
    assert!(generations.next().is_none());
    assert_eq!(generation.status, LocalValidationStatus::GenerationObserved);
    assert_eq!(generation.probe_id, probe);
    assert_eq!(
        Some(generation.result_ref.as_str()),
        accepted.result_ref.as_deref()
    );
    assert_eq!(generation.observed_at_ms, store.config().clock.now_ms());
    let retained_profile = serde_json::to_value(profile)?;

    let replay = CommandEnvelope {
        request_id: RequestId::from_u128(0xf012_0532),
        ..command
    };
    fixture.clock.advance_ms(1);
    assert_eq!(
        store.commit_provider_generation_preparation(&replay, caller)?,
        unleash_store::CommitOutcome::IdempotentReplay(accepted)
    );
    assert!(run_start_job_with_fixture(&fixture, &state, &replay, None, &calls)?.is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(store.inspect_broker_action(action)?, Some(completed));
    assert_eq!(generation_start_events(store, cursor)?, events);
    let replayed_profile = store
        .get_provider_profile_snapshot(PROFILE_ID, 1, replay.project_id)?
        .value
        .ok_or("profile missing after replay")?;
    assert_eq!(serde_json::to_value(replayed_profile)?, retained_profile);
    assert_probe_reservation_released(store, probe)
}

// T-F012-015 / REQ-MODEL-015
#[test]
fn t_f012_015_reuses_staged_generation_after_wait() -> TestResult {
    let fixture = GenerationEnvironment::new()?;
    let store = &fixture.store;
    let caller = &fixture.caller;
    let command = generation_command(store, caller)?;
    let listener = recorded_service(store, caller)?;
    let launch_dispatch = listener.dispatch_id;
    let blocker = hold_fixture_slot(store, caller)?;
    let pool = store.global_execution_pool_id()?;
    let full = store.execution_pool_state(pool)?;
    assert_eq!((full.effective_limit, full.current_occupation), (1, 1));
    assert!(!full.admissions_frozen);

    let accepted = store
        .commit_provider_generation_preparation(&command, caller)?
        .receipt()
        .clone();
    let cursor = accepted.event_cursor;
    let state = fixture.runtime_state(cursor)?;
    let probe = ProviderProbeId::from_uuid(command.aggregate_id);
    let action = store
        .inspect_provider_probe(probe)?
        .ok_or("generation preparation missing")?
        .context
        .action_id;
    let calls = Arc::new(AtomicUsize::new(0));
    fixture.clock.advance_ms(1);
    let first = Some(FixtureListener::First(listener.clone()));
    let (staged, staged_launch_dispatch) =
        run_start_job_with_fixture(&fixture, &state, &command, first, &calls)?
            .ok_or("the full pool must retain the verified placement")?;
    assert_eq!(staged_launch_dispatch, launch_dispatch);
    assert_eq!(retained_placement(store, probe, action)?, staged);
    let waiting = store
        .inspect_broker_action(action)?
        .ok_or("waiting generation action missing")?;
    assert_eq!(waiting.state, ActionState::Authorizing);
    assert!(waiting.dispatch_id.is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_waiting_probe_is_undispatched(store, probe, action)?;
    let waiting_events = generation_start_events(store, cursor)?;
    let [waiting_event] = waiting_events.as_slice() else {
        return Err("expected only the generation authorization event".into());
    };
    assert_eq!(waiting_event.event_type, "ActionAuthorizationRequested");
    assert_eq!(store.execution_pool_state(pool)?.current_occupation, 1);

    store.release_capacity_reservation(blocker)?;
    assert_eq!(store.execution_pool_state(pool)?.current_occupation, 0);
    fixture.clock.advance_ms(1);
    let replay = CommandEnvelope {
        request_id: RequestId::from_u128(0xf012_05b1),
        ..command
    };
    assert_eq!(
        store.commit_provider_generation_preparation(&replay, caller)?,
        unleash_store::CommitOutcome::IdempotentReplay(accepted.clone())
    );
    let resumed = Some(FixtureListener::AfterWait(listener));
    assert_eq!(
        run_start_job_with_fixture(&fixture, &state, &replay, resumed, &calls)?,
        Some((staged, launch_dispatch))
    );
    let completed = store
        .inspect_broker_action(action)?
        .ok_or("generation action missing on replay")?;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "the replay must resume placement {staged}, action is {:?}",
        completed.state
    );
    assert_eq!(retained_placement(store, probe, action)?, staged);
    assert_eq!(completed.state, ActionState::ObservedSuccess);
    assert_eq!(completed.evaluation_id, waiting.evaluation_id);
    assert_ne!(completed.dispatch_id, Some(launch_dispatch));
    let events = generation_start_events(store, cursor)?;
    assert_generation_start_completed(&events, probe, &completed)?;
    assert_probe_reservation_released(store, probe)?;
    assert_eq!(store.execution_pool_state(pool)?.current_occupation, 0);
    let profile = store
        .get_provider_profile_snapshot(PROFILE_ID, 1, replay.project_id)?
        .value
        .ok_or("configured profile missing")?;
    assert_eq!(
        (profile.profile_id, profile.profile_version),
        (PROFILE_ID, 1)
    );
    let mut observations = profile
        .observations
        .iter()
        .filter(|summary| summary.phase == ProviderTestPhase::GenerationProbe);
    let result = observations
        .next()
        .ok_or("durable result missing on replay")?;
    assert!(observations.next().is_none());
    assert_eq!(result.status, LocalValidationStatus::GenerationObserved);
    assert_eq!(result.probe_id, probe);
    assert_eq!(
        Some(result.result_ref.as_str()),
        accepted.result_ref.as_deref()
    );
    Ok(())
}

// T-F012-015 — A staged probe yields to a valid control invocation without admitting it.
#[test]
fn t_f012_managed_generation_keeps_higher_priority_candidate_in_mixed_queue() -> TestResult {
    const CONTROL_NUMBER: u128 = 7;
    let fixture = GenerationEnvironment::new()?;
    let store = &fixture.store;
    let (command, placement) = stage_queue_probe(&fixture)?;
    let control = InvocationId::from_u128(CONTROL_NUMBER);
    let evidence = admission_fixture::next_evidence();
    let hash = retain_queue_observation(store, evidence, control)?;
    let daemon = store.daemon_state()?;
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        let project = admission_fixture::PROJECT;
        tx.execute(
            "INSERT INTO projects(project_id,name,weight,state,revision,created_at_ms)
             VALUES (?1,'fixture control',1,'active',0,?2)",
            rusqlite::params![project.to_string(), now.as_i64()],
        )?;
        admission_fixture::seed_invocation(tx, CONTROL_NUMBER, project, true, hash, &daemon, now)
    })?;
    record_queue_observation(store, control, evidence, hash)?;
    let pool = store.global_execution_pool_id()?;
    let before = store.execution_admission_snapshot(pool)?;
    let [candidate] = before.queued.as_slice() else {
        return Err("expected one queued control invocation".into());
    };
    assert_eq!(candidate.unit, AdmissionUnit::Invocation(control));
    assert_eq!(candidate.eligibility_evidence, Some(evidence));

    let (admitted, decision) = crate::execution_scheduler::schedule_managed_generation(
        store,
        &command,
        &fixture.caller,
        placement,
    )?;
    assert!(matches!(decision, Decision::Admit(plan)
        if plan.unit == ExecutionUnit::Control(control) && plan.consecutive_controls_with_work == 1));
    assert!(admitted.is_none());
    let after = store.execution_admission_snapshot(pool)?;
    assert_eq!(after.token, before.token);
    assert_eq!(after.queued, before.queued);
    assert_eq!(after.pool.current_occupation, 0);
    assert_eq!(after.consecutive_controls, before.consecutive_controls);
    Ok(())
}

// T-F012-015 — An older assignment without an inventory cannot stall an eligible staged probe.
#[test]
fn t_f012_managed_generation_skips_workflow_without_inventory() -> TestResult {
    let mut fixture = GenerationEnvironment::new()?;
    let store = Arc::try_unwrap(fixture.store).map_err(|_| "fixture store is still shared")?;
    let actor = ActorId::new("user:unattested-workflow-fixture")?;
    let workflow = workflow_task::Fixture::on_store(store, actor.as_str(), actor.clone(), true);
    let (assign, caller, preparation) = workflow.prepared_assignment();
    let invocation = preparation.invocation_id;
    let receipt = workflow.store.assign_task(assign, caller, preparation)?;
    assert!(matches!(
        receipt,
        unleash_store::CommitOutcome::Committed(_)
    ));
    fixture.store = Arc::new(workflow.store);
    fixture.clock.advance_ms(1);

    let (command, placement) = stage_queue_probe(&fixture)?;
    let store = &fixture.store;
    let evidence = admission_fixture::next_evidence();
    let hash = retain_queue_observation(store, evidence, invocation)?;
    record_queue_observation(store, invocation, evidence, hash)?;
    let pool = store.global_execution_pool_id()?;
    let before = store.execution_admission_snapshot(pool)?;
    let [candidate] = before.queued.as_slice() else {
        return Err("expected one queued workflow invocation".into());
    };
    assert_eq!(candidate.unit, AdmissionUnit::Invocation(invocation));
    assert_eq!(candidate.eligibility_evidence, Some(evidence));
    assert_eq!(before.fairness.get(&candidate.project_id), Some(&(1, 0)));
    assert_eq!(before.fairness.get(&None), Some(&(1, 0)));
    assert!(candidate.queued_at < Some(store.config().clock.now_ms()));

    let (admitted, decision) = crate::execution_scheduler::schedule_managed_generation(
        store,
        &command,
        &fixture.caller,
        placement,
    )?;
    let probe = ProviderProbeId::from_uuid(command.aggregate_id);
    assert!(matches!(decision, Decision::Admit(plan)
        if plan.unit == ExecutionUnit::ProviderProbe(probe)));
    let admission = admitted.ok_or("no admission for the staged probe")?;
    assert_eq!(admission.commit.unit, AdmissionUnit::Probe(probe));
    assert_eq!(admission.commit.attempt_id, None);
    let after = store.execution_admission_snapshot(pool)?;
    assert_eq!(after.pool.current_occupation, 1);
    let [active] = after.active.as_slice() else {
        return Err("expected one active probe".into());
    };
    assert_eq!(active.unit, AdmissionUnit::Probe(probe));
    let [queued] = after.queued.as_slice() else {
        return Err("expected the workflow invocation to remain queued".into());
    };
    assert_eq!(queued.unit, candidate.unit);
    assert_eq!(queued.revision, candidate.revision);
    let effects: (i64, i64, i64, i64) = store.read_snapshot(|conn, _| {
        Ok(conn.query_row(
            "SELECT (SELECT count(*) FROM resource_leases
                     WHERE owner_type='agent_invocation' AND owner_id=?1),
                    (SELECT count(*) FROM capacity_reservations
                     WHERE owner_type='agent_invocation' AND owner_id=?1),
                    (SELECT count(*) FROM invocation_attempts WHERE invocation_id=?1),
                    (SELECT count(*) FROM events WHERE aggregate_type='invocation'
                     AND aggregate_id=?1 AND event_type='InvocationAdmitted')",
            [invocation.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?)
    })?;
    assert_eq!(effects, (0, 0, 0, 0));
    Ok(())
}

fn stage_queue_probe(fixture: &GenerationEnvironment) -> TestResult<(CommandEnvelope, Uuid)> {
    let store = &fixture.store;
    let caller = &fixture.caller;
    let command = generation_command(store, caller)?;
    store.commit_provider_generation_preparation(&command, caller)?;
    store
        .commit_provider_generation_authorizing(&command, caller, |record, isolation| {
            super::authorizing(store, record, isolation)
        })?
        .ok_or("no generation authorization request")?;
    let listener = recorded_service(store, caller)?;
    let evidence = store.stage_managed_provider_generation_placement(&command, caller, listener)?;
    Ok((command, evidence))
}

fn retain_queue_observation(
    store: &UnleashStore,
    evidence: Uuid,
    invocation: InvocationId,
) -> TestResult<Sha256Digest> {
    let bytes = unleash_protocol::canonicalize_to_vec(&json!({
        "schema_version": 1, "invocation_id": invocation, "executor": "fixture"
    }))?;
    let object_hash = Sha256Digest::from_bytes(&bytes);
    let owner_id = evidence.to_string();
    let handle = store.prepare_object(PrepareObjectRequest {
        object_hash,
        byte_length: u64::try_from(bytes.len())?,
        media_type: "application/json".to_owned(),
        owner_kind: "evidence".to_owned(),
        owner_id: owner_id.clone(),
    })?;
    store.write_prepared_object_bytes(&handle, &bytes)?;
    store.publish_object_reference(PublishObjectReferenceRequest {
        pin_id: handle.pin_id,
        object_hash,
        object_generation: handle.object_generation,
        owner_kind: "evidence".to_owned(),
        owner_id,
        source_field: "object_hash".to_owned(),
    })?;
    Ok(object_hash)
}

fn record_queue_observation(
    store: &UnleashStore,
    invocation: InvocationId,
    evidence: Uuid,
    object_hash: Sha256Digest,
) -> TestResult {
    const OBSERVER: &str = "admission-bench";
    store.register_principal(OBSERVER, "system", "test:admission-bench")?;
    let snapshot = store.execution_admission_snapshot(store.global_execution_pool_id()?)?;
    let unit = AdmissionUnit::Invocation(invocation);
    let candidate = snapshot
        .queued
        .iter()
        .find(|candidate| candidate.unit == unit)
        .ok_or("fixture invocation is absent from the public queue")?;
    store.record_admission_eligibility(AdmissionEligibilityObservation {
        evidence_id: evidence,
        observer_principal_id: OBSERVER.to_owned(),
        object_hash,
        unit,
        unit_revision: candidate.revision,
        urgency: AdmissionUrgency::Ordinary,
        source_revision: snapshot.source_revision,
        authority_generation: snapshot.authority_generation,
        daemon_epoch: snapshot.daemon_epoch,
        valid_until: TimestampMs::new(store.config().clock.now_ms().as_i64() + 60_000),
    })?;
    Ok(())
}

// T-F012-007 / AC-F012-007 / REQ-MODEL-007
#[test]
fn t_f012_007_distinguishes_permit_refusal_from_unknown_generation() -> TestResult {
    assert_generation_without_response(FixtureGenerationResponse::Unconfirmed)?;
    assert_generation_without_response(FixtureGenerationResponse::ExpiredPermit)
}

fn assert_generation_without_response(response: FixtureGenerationResponse) -> TestResult {
    let clock = ManualClock::new(10_000);
    let cutpoint = Arc::new(ExpireGenerationPermit {
        clock: clock.clone(),
        armed: AtomicBool::new(false),
    });
    let fixture = GenerationEnvironment::with_cutpoints(clock, cutpoint.clone())?;
    let store = &fixture.store;
    let caller = &fixture.caller;
    let command = generation_command(store, caller)?;
    let listener = recorded_service(store, caller)?;
    let launch_dispatch = listener.dispatch_id;
    let cursor = store
        .commit_provider_generation_preparation(&command, caller)?
        .receipt()
        .event_cursor;
    let state = fixture.runtime_state(cursor)?;
    let probe = ProviderProbeId::from_uuid(command.aggregate_id);
    let action_id = store
        .inspect_provider_probe(probe)?
        .ok_or("generation preparation missing")?
        .context
        .action_id;
    let initial_clock = fixture.clock.utc_ms();
    fixture.clock.advance_ms(1);
    let (expected_state, expected_calls, expected_clock, reason, resource_state) = match response {
        FixtureGenerationResponse::Unconfirmed => (
            ActionState::OutcomeUnknown,
            1,
            initial_clock + 1,
            "ollama_chat_outcome_unknown",
            "held",
        ),
        FixtureGenerationResponse::ExpiredPermit => {
            cutpoint.armed.store(true, Ordering::SeqCst);
            (
                ActionState::ObservedFailure,
                0,
                initial_clock + 1 + i64::from(PLACEMENT_EXPIRY_ADVANCE_MS),
                "ollama_chat_managed_permit_unavailable",
                "released",
            )
        }
        FixtureGenerationResponse::Success => {
            return Err("expected an unsuccessful exchange".into());
        }
    };
    let calls = Arc::new(AtomicUsize::new(0));
    let job = run_fixture_generation_job(
        &fixture,
        &state,
        &command,
        Some(FixtureListener::First(listener)),
        &calls,
        response,
    )?;
    let (staged, service_dispatch) = job.staged.ok_or("verified placement missing")?;
    assert_eq!(service_dispatch, launch_dispatch);
    assert_eq!(retained_placement(store, probe, action_id)?, staged);
    assert_eq!(fixture.clock.utc_ms(), expected_clock);
    assert_eq!(calls.load(Ordering::SeqCst), expected_calls);
    let action = store
        .inspect_broker_action(action_id)?
        .ok_or("generation action missing")?;
    assert_eq!(action.state, expected_state, "outcome: {:?}", job.outcome);
    assert_ne!(action.dispatch_id, Some(launch_dispatch));
    let events = generation_start_events(store, cursor)?;
    let (admitted, observed) = generation_admission_and_observation(&events, probe, &action)?;
    assert_generation_without_output(store, &action, observed, reason)?;
    assert_generation_resources(store, probe, admitted, resource_state)?;
    let profile = store
        .get_provider_profile_snapshot(PROFILE_ID, 1, command.project_id)?
        .value
        .ok_or("configured profile missing")?;
    assert!(
        profile
            .observations
            .iter()
            .all(|summary| summary.phase != ProviderTestPhase::GenerationProbe)
    );
    match (response, job.outcome) {
        (
            FixtureGenerationResponse::Unconfirmed,
            Err(GenerationDecisionError::Broker(ActionBrokerError::OutcomeUnknown {
                action_id: reported,
                reason: reported_reason,
            })),
        ) => assert_eq!((reported, reported_reason.as_str()), (action_id, reason)),
        (
            FixtureGenerationResponse::ExpiredPermit,
            Err(GenerationDecisionError::Broker(ActionBrokerError::ContractViolation {
                reason: reported_reason,
                terminal_immutable: false,
            })),
        ) => assert_eq!(reported_reason, reason),
        (_, outcome) => return Err(format!("unexpected generation verdict: {outcome:?}").into()),
    }
    Ok(())
}

fn assert_generation_without_output(
    store: &UnleashStore,
    action: &BrokerActionSnapshot,
    event: &EventEnvelope,
    expected_reason: &str,
) -> TestResult {
    assert_eq!(event.payload.get("state"), Some(&json!(action.state)));
    assert_eq!(event.payload.get("output_digest"), Some(&Value::Null));
    assert!(
        event
            .payload
            .get("managed_generation_observation")
            .is_none()
    );
    let sequence = i64::try_from(event.sequence.as_u64())?;
    let encoded: String = store.read_snapshot(|conn, _| {
        Ok(conn.query_row(
            "SELECT phase_json FROM broker_phase_records WHERE action_id=?1 AND event_sequence=?2",
            rusqlite::params![action.action_id.to_string(), sequence],
            |row| row.get(0),
        )?)
    })?;
    let stored: Value = serde_json::from_str(&encoded)?;
    let phase: BrokerPhase =
        serde_json::from_value(stored.get("phase").cloned().ok_or("exact phase missing")?)?;
    let BrokerPhase::Observation {
        action_id,
        receipt,
        cause: BrokerObservationCause::Execution,
        reason,
        ..
    } = phase
    else {
        return Err("expected an observation attributed to execution".into());
    };
    assert_eq!(action_id, action.action_id);
    assert_eq!(receipt.action_id, action.action_id);
    assert_eq!(receipt.evaluation_id, action.evaluation_id);
    assert_eq!(Some(receipt.dispatch_id), action.dispatch_id);
    assert_eq!(receipt.state, action.state);
    assert!(receipt.output_digest.is_none());
    assert_eq!(reason.as_deref(), Some(expected_reason));
    Ok(())
}

fn assert_generation_resources(
    store: &UnleashStore,
    probe: ProviderProbeId,
    admitted: &EventEnvelope,
    expected_state: &str,
) -> TestResult {
    let lease = admitted
        .payload
        .get("lease_id")
        .and_then(Value::as_str)
        .ok_or("admitted lease missing")?;
    let reservation = admitted
        .payload
        .get("reservation_id")
        .and_then(Value::as_str)
        .ok_or("admitted reservation missing")?;
    let (lease_state, reservation_state): (String, String) = store.read_snapshot(|conn, _| {
        Ok(conn.query_row(
            "SELECT l.state, r.state
             FROM resource_leases l JOIN capacity_reservations r ON r.owner_id=l.owner_id
             WHERE l.owner_type='provider_probe' AND r.owner_type='provider_probe'
               AND l.owner_id=?1 AND l.lease_id=?2 AND r.reservation_id=?3",
            rusqlite::params![probe.to_string(), lease, reservation],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?)
    })?;
    assert_eq!(lease_state, expected_state);
    assert_eq!(reservation_state, expected_state);
    Ok(())
}

// The fixture listener is fresh for 1,000 ms. Advance after the marker, within the probe budget.
const PLACEMENT_EXPIRY_ADVANCE_MS: u32 = 1_001;

struct ExpireGenerationPermit {
    clock: ManualClock,
    armed: AtomicBool,
}

impl CutpointObserver for ExpireGenerationPermit {
    fn hit(&self, cutpoint: StoreCutpoint) -> Result<(), StoreError> {
        if cutpoint == StoreCutpoint::C4AfterBrokerDispatchCommit
            && self.armed.swap(false, Ordering::SeqCst)
        {
            self.clock
                .advance_ms(u64::from(PLACEMENT_EXPIRY_ADVANCE_MS));
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum FixtureGenerationResponse {
    Success,
    Unconfirmed,
    ExpiredPermit,
}

#[derive(Clone)]
enum FixtureListener {
    First(ManagedProviderListener),
    AfterWait(ManagedProviderListener),
}

fn observe_fixture_listener(
    store: &UnleashStore,
    target: GenerationListenerTarget<'_>,
    fixture: Option<FixtureListener>,
) -> Result<Option<(ManagedProviderListener, ManagedProviderListener)>, StoreError> {
    let listener = match (target, fixture) {
        (GenerationListenerTarget::Waiting(probe), Some(FixtureListener::First(listener))) => {
            let launch = store.read_attested_provider_service_launch(listener.dispatch_id)?;
            assert_eq!(launch.context.plan.profile_id, PROFILE_ID);
            assert_eq!(launch.context.plan.profile_version, 1);
            let context = &probe.context;
            assert_eq!(
                context.preparation.profile_version_ref,
                launch.context.profile_version_ref
            );
            assert_eq!(context.project_id, launch.context.project_id);
            assert_eq!(context.scope_revision, launch.context.scope_revision);
            assert_eq!(context.security_policy_digest, launch.context.policy_digest);
            assert_eq!(
                context.authority_generation,
                launch.context.lineage_fence.authority_generation
            );
            assert_eq!(context.daemon_epoch, launch.context.lineage_fence.epoch);
            listener
        }
        (
            GenerationListenerTarget::AttestedLaunch(dispatch),
            Some(FixtureListener::AfterWait(listener)),
        ) => {
            assert_eq!(dispatch, listener.dispatch_id);
            listener
        }
        _ => {
            return Err(StoreError::EvidenceUnavailable(
                "unexpected fixture listener selection".into(),
            ));
        }
    };
    let listener = ManagedProviderListener {
        observed_at: store.config().clock.now_ms(),
        ..listener
    };
    Ok(Some((listener.clone(), listener)))
}

fn run_start_job_with_fixture(
    fixture: &GenerationEnvironment,
    state: &Arc<DaemonRuntimeState>,
    command: &CommandEnvelope,
    listener: Option<FixtureListener>,
    calls: &Arc<AtomicUsize>,
) -> TestResult<Option<StagedManagedGenerationPlacement>> {
    let result = run_fixture_generation_job(
        fixture,
        state,
        command,
        listener,
        calls,
        FixtureGenerationResponse::Success,
    )?;
    result.outcome?;
    Ok(result.staged)
}

struct FixtureGenerationJob {
    outcome: Result<(), GenerationDecisionError>,
    staged: Option<StagedManagedGenerationPlacement>,
}

fn run_fixture_generation_job(
    fixture: &GenerationEnvironment,
    state: &Arc<DaemonRuntimeState>,
    command: &CommandEnvelope,
    listener: Option<FixtureListener>,
    calls: &Arc<AtomicUsize>,
    response: FixtureGenerationResponse,
) -> TestResult<FixtureGenerationJob> {
    let activity = GenerationActivity {
        broker_activity: Arc::new(
            state
                .broker_activity
                .admit()
                .ok_or("fixture broker closed")?,
        ),
    };
    let probe = ProviderProbeId::from_uuid(command.aggregate_id);
    let transport_store = Arc::clone(&fixture.store);
    let calls = Arc::clone(calls);
    let staged = Arc::new(OnceLock::new());
    let placement = Arc::clone(&staged);
    let checked_command = command.clone();
    let checked_caller = fixture.caller.clone();
    let mutation_slots = Arc::clone(&state.in_flight_mutations);
    let outcome = fixture.runtime.block_on(run_start_job(
        state,
        command,
        &fixture.caller,
        activity,
        move |store, target| observe_fixture_listener(store, target, listener.clone()),
        move |store, staged, observation| {
            assert_eq!(mutation_slots.available_permits(), 1);
            assert!(
                store
                    .read_waiting_managed_generation(&checked_command, &checked_caller)?
                    .is_none(),
                "the probe must have its proof before the placement adapter returns"
            );
            let launch = store.read_attested_provider_service_launch(staged.1)?;
            assert_eq!(observation.dispatch_id, staged.1);
            assert_eq!(observation.child, launch.attestation.child);
            assert_eq!(observation.observed_at, store.config().clock.now_ms());
            assert!(placement.set(staged).is_ok());
            Ok(GenerationTransport {
                peer: Some(fixture_owned_peer(observation)?),
                route: GenerationRoute::Fixture(fixture_generation_transport(
                    transport_store,
                    probe,
                    calls,
                    mutation_slots,
                    response,
                )),
            })
        },
    ));
    assert_eq!(state.in_flight_mutations.available_permits(), 1);
    Ok(FixtureGenerationJob {
        outcome,
        staged: staged.get().copied(),
    })
}

fn fixture_owned_peer(listener: ManagedProviderListener) -> Result<OwnedLoopbackPeer, StoreError> {
    let unavailable = || StoreError::EvidenceUnavailable("fixture identity unavailable".into());
    let child = listener.child;
    let process = OsProcessIdentity {
        pid: child.pid,
        pgid: child.pgid,
        owner_uid: child.owner_uid,
        boot_identity: BootIdentity::new(child.boot_identity).map_err(|_| unavailable())?,
        start_identity: StartIdentity::new(child.start_identity).map_err(|_| unavailable())?,
        backend: IdentityBackend::MacosProcPidinfo,
    };
    OwnedLoopbackPeer::new(listener.endpoint, process).map_err(|_| unavailable())
}

fn retained_placement(
    store: &UnleashStore,
    probe: ProviderProbeId,
    action: ActionId,
) -> TestResult<Uuid> {
    let (count, evidence): (i64, Option<String>) = store.read_snapshot(move |conn, _| {
        Ok(conn.query_row(
            "SELECT COUNT(*), MIN(e.evidence_id) FROM evidence e
             JOIN object_references r ON r.object_hash=e.object_hash
             WHERE e.action_id=?1 AND e.producer_id=?2 AND e.availability='available'
               AND r.owner_kind='provider_probe' AND r.owner_id=?3
               AND r.source_field='placement' AND r.state='live'",
            rusqlite::params![
                action.to_string(),
                PLACEMENT_OBSERVER_PRINCIPAL,
                probe.to_string()
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?)
    })?;
    assert_eq!(count, 1, "one verified placement must survive the wait");
    Ok(evidence.ok_or("durable placement missing")?.parse()?)
}

fn assert_waiting_probe_is_undispatched(
    store: &UnleashStore,
    probe: ProviderProbeId,
    action: ActionId,
) -> TestResult {
    let waiting: bool = store.read_snapshot(move |conn, _| {
        Ok(conn.query_row(
            "SELECT state='queued' AND fence=0
               AND NOT EXISTS(SELECT 1 FROM capacity_reservations WHERE owner_id=?1
                              AND owner_type='provider_probe')
               AND NOT EXISTS(SELECT 1 FROM action_dispatches WHERE action_id=?2)
               AND NOT EXISTS(SELECT 1 FROM broker_dispatches WHERE action_id=?2)
               AND NOT EXISTS(SELECT 1 FROM broker_phase_records WHERE action_id=?2
                              AND phase_key='dispatch')
             FROM provider_probes WHERE probe_id=?1",
            rusqlite::params![probe.to_string(), action.to_string()],
            |row| row.get(0),
        )?)
    })?;
    assert!(waiting);
    Ok(())
}

fn hold_fixture_slot(store: &UnleashStore, caller: &CallerAuthority) -> TestResult<ReservationId> {
    let pool_id = store.global_execution_pool_id()?;
    store.configure_execution_pool(ExecutionPoolParams {
        pool_id,
        requested_limit: 1,
        ..ExecutionPoolParams::default()
    })?;

    // Model the historical queued reservation with no attempt, as in the capacity tests.
    let reservation = ReservationId::from_u128(0xf012_05a0);
    let fixture_id = reservation.to_string();
    let bytes = b"{}";
    let object_hash = Sha256Digest::from_bytes(bytes);
    let artifact = store.prepare_object(PrepareObjectRequest {
        object_hash,
        byte_length: u64::try_from(bytes.len())?,
        media_type: "application/json".into(),
        owner_kind: "f012_fixture".into(),
        owner_id: fixture_id.clone(),
    })?;
    store.write_prepared_object_bytes(&artifact, bytes)?;
    store.publish_object_reference(PublishObjectReferenceRequest {
        pin_id: artifact.pin_id,
        object_hash,
        object_generation: artifact.object_generation,
        owner_kind: "f012_fixture".into(),
        owner_id: fixture_id.clone(),
        source_field: "content".into(),
    })?;
    let actor = caller.actor_id.to_string();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        let id = &fixture_id;
        let digest = object_hash.to_string();
        let at = now.as_i64();
        tx.execute(
            "INSERT INTO projects(project_id,name,weight,state,revision,created_at_ms)
             VALUES(?1,'capacity fixture',1,'active',0,?2)",
            rusqlite::params![id, at],
        )?;
        tx.execute(
            "INSERT INTO agents(agent_id,level,project_id,state,revision)
             VALUES(?1,'N',?1,'eligible',0)",
            [id],
        )?;
        tx.execute(
            "INSERT INTO sessions(session_id,agent_id,revision,state,created_at_ms)
             VALUES(?1,?1,0,'open',?2)",
            rusqlite::params![id, at],
        )?;
        tx.execute(
            "INSERT INTO context_manifests(manifest_id,session_id,base_session_revision,
                content_hash,schema_version,created_at_ms) VALUES(?1,?1,0,?2,1,?3)",
            rusqlite::params![id, digest, at],
        )?;
        tx.execute(
            "INSERT INTO effective_bundles(bundle_hash,schema_version,role_version_id,
                requested_model_profile_version_id,allowed_model_policy_hash,
                initial_context_manifest_id,scope_id,scope_revision,content_object_hash)
             VALUES(?2,1,'fixture-role','fixture-profile',?2,?1,'capacity-fixture',0,?2)",
            rusqlite::params![id, digest],
        )?;
        tx.execute(
            "INSERT INTO events(event_id,stream_id,aggregate_type,aggregate_id,aggregate_revision,
                event_ordinal,event_type,schema_version,project_id,actor_ref,actor_id,
                occurred_at_ms,recorded_at_ms,payload_json,payload_state,payload_hash,sensitivity,
                causation_kind,causation_id,correlation_id)
             SELECT ?1,stream_id,'invocation',?1,1,0,'InvocationQueued',1,?1,?2,?2,?3,?3,
                '{}','full',?4,'restricted','external',?1,?1 FROM daemon_state WHERE singleton=1",
            rusqlite::params![id, actor, at, digest],
        )?;
        tx.execute(
            "INSERT INTO invocations(invocation_id,agent_id,session_id,trigger_event_id,
                effective_bundle_hash,context_manifest_id,state,admission_class,revision,created_at_ms)
             VALUES(?1,?1,?1,?1,?2,?1,'queued','work',0,?3)",
            rusqlite::params![id, digest, at],
        )?;
        tx.execute(
            "INSERT INTO capacity_reservations(reservation_id,pool_id,owner_type,owner_id,
                admission_class,amount,state,authority_generation,daemon_epoch,created_at_ms)
             SELECT ?1,?2,'agent_invocation',?1,'work',1,'held',authority_generation,daemon_epoch,?3
             FROM daemon_state WHERE singleton=1",
            rusqlite::params![id, pool_id.to_string(), at],
        )?;
        tx.execute(
            "INSERT INTO execution_reservation_owners(reservation_id,invocation_id) VALUES(?1,?1)",
            [id],
        )?;
        Ok(())
    })?;
    Ok(reservation)
}

fn generation_start_events(
    store: &UnleashStore,
    cursor: EventCursor,
) -> TestResult<Vec<EventEnvelope>> {
    let ReadEventsOutcome::Events { events, .. } =
        store.read_events(cursor.stream_id, cursor.sequence, 64, None)?
    else {
        return Err("generation journal stream unavailable".into());
    };
    Ok(events)
}

fn assert_generation_start_completed(
    events: &[EventEnvelope],
    probe: ProviderProbeId,
    action: &BrokerActionSnapshot,
) -> TestResult {
    let (_, observed) = generation_admission_and_observation(events, probe, action)?;
    let dispatch = action.dispatch_id.ok_or("generation dispatch missing")?;
    let native: ManagedGenerationObservation = serde_json::from_value(
        observed
            .payload
            .get("managed_generation_observation")
            .cloned()
            .ok_or("durable generation observation missing")?,
    )?;
    assert_eq!(native.action_id, action.action_id);
    assert_eq!(native.dispatch_id, dispatch);
    assert_eq!(
        native.response_digest,
        Sha256Digest::from_bytes(b"synthetic generation response")
    );
    assert_eq!(
        native.outcome_digest,
        Sha256Digest::from_bytes(b"synthetic generation outcome")
    );
    assert_eq!(
        observed.payload.get("output_digest"),
        Some(&json!(native.outcome_digest))
    );
    Ok(())
}

fn generation_admission_and_observation<'a>(
    events: &'a [EventEnvelope],
    probe: ProviderProbeId,
    action: &BrokerActionSnapshot,
) -> TestResult<(&'a EventEnvelope, &'a EventEnvelope)> {
    let [requested, admitted, authorized, dispatched, observed] = events else {
        return Err("expected five ordered generation events".into());
    };
    assert_eq!(requested.event_type, "ActionAuthorizationRequested");
    assert_eq!(admitted.event_type, "ProviderProbeAdmitted");
    assert_eq!(admitted.aggregate_id, probe.as_uuid());
    assert_eq!(authorized.event_type, "ActionAuthorized");
    assert_eq!(dispatched.event_type, "ActionDispatchCommitted");
    assert_eq!(observed.event_type, "ActionObserved");
    for event in [requested, authorized, dispatched, observed] {
        assert_eq!(event.aggregate_id, action.action_id.as_uuid());
        assert_eq!(
            event.payload.get("evaluation_id"),
            Some(&json!(action.evaluation_id))
        );
    }
    let dispatch = action.dispatch_id.ok_or("generation dispatch missing")?;
    for event in [dispatched, observed] {
        assert_eq!(event.payload.get("dispatch_id"), Some(&json!(dispatch)));
    }
    assert_eq!(observed.sequence, action.last_event_cursor.sequence);
    Ok((admitted, observed))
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

fn fixture_generation_transport(
    store: Arc<UnleashStore>,
    probe: ProviderProbeId,
    calls: Arc<AtomicUsize>,
    mutation_slots: Arc<Semaphore>,
    response: FixtureGenerationResponse,
) -> GenerationExchange {
    Box::new(move |permit| {
        let action_id = permit.commit().action_id;
        let dispatch_id = permit.dispatch_id();
        let request_digest = permit.transport_digest();
        let cursor = permit.commit().event_cursor;
        Box::pin(async move {
            assert_eq!(mutation_slots.available_permits(), 1);
            calls.fetch_add(1, Ordering::SeqCst);
            let writer_store = Arc::clone(&store);
            let retained = tokio::task::spawn_blocking(move || {
                let action = writer_store
                    .inspect_broker_action(action_id)?
                    .ok_or_else(|| {
                        StoreError::EvidenceUnavailable("fixture dispatch missing".into())
                    })?;
                assert_eq!(action.state, ActionState::Dispatching);
                assert_eq!(action.dispatch_id, Some(dispatch_id));
                assert_eq!(action.last_event_cursor, cursor);
                let pool = writer_store
                    .execution_admission_snapshot(writer_store.global_execution_pool_id()?)?;
                assert!(
                    pool.active
                        .iter()
                        .any(|row| row.unit == AdmissionUnit::Probe(probe))
                );
                Ok::<(), StoreError>(())
            })
            .await;
            assert!(
                matches!(retained, Ok(Ok(()))),
                "fixture marker not retained: {retained:?}"
            );
            if matches!(response, FixtureGenerationResponse::Unconfirmed) {
                return Err(ActionExecutionFailure::OutcomeUnknown {
                    dispatch_id,
                    reason: "ollama_chat_outcome_unknown".into(),
                });
            }
            Ok(ManagedGenerationObservation {
                schema_version: 1,
                action_id,
                dispatch_id,
                request_digest,
                response_digest: Sha256Digest::from_bytes(b"synthetic generation response"),
                outcome_digest: Sha256Digest::from_bytes(b"synthetic generation outcome"),
                usage: None,
                durations: None,
                terminal_kind: None,
                reported_model: None,
                observed_at_ms: store.config().clock.now_ms(),
            })
        })
    })
}

struct GenerationEnvironment {
    runtime: tokio::runtime::Runtime,
    store: Arc<UnleashStore>,
    clock: ManualClock,
    caller: CallerAuthority,
    directory: tempfile::TempDir,
}

impl GenerationEnvironment {
    fn new() -> TestResult<Self> {
        Self::with_cutpoints(ManualClock::new(10_000), Arc::new(NoopCutpointObserver))
    }

    fn with_cutpoints(
        clock: ManualClock,
        cutpoints: Arc<dyn CutpointObserver>,
    ) -> TestResult<Self> {
        Self::with_store_config(clock, cutpoints, |_| {})
    }

    fn with_store_config(
        clock: ManualClock,
        cutpoints: Arc<dyn CutpointObserver>,
        customize: impl FnOnce(&mut StoreConfig),
    ) -> TestResult<Self> {
        Self::with_endpoint_and_store_config(clock, cutpoints, "http://127.0.0.1:11434", customize)
    }

    fn with_endpoint_and_store_config(
        clock: ManualClock,
        cutpoints: Arc<dyn CutpointObserver>,
        endpoint: &str,
        customize: impl FnOnce(&mut StoreConfig),
    ) -> TestResult<Self> {
        // The writer's synchronous calls, including Drop, must run outside Tokio.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let directory = local_test_dir("f012-generation-decision")?;
        let mut config = StoreConfig::new(directory.path());
        config.clock = Arc::new(clock.clone());
        config.cutpoints = cutpoints;
        customize(&mut config);
        let store = Arc::new(UnleashStore::open(config)?);
        let caller = CallerAuthority {
            actor_id: ActorId::new("user:generation-decision-fixture")?,
            role: CallerRole::HumanOperator,
        };
        configure_profile_with_endpoint(&runtime, &store, &caller, endpoint)?;
        Ok(Self {
            runtime,
            store,
            clock,
            caller,
            directory,
        })
    }

    fn runtime_state(&self, cursor: EventCursor) -> TestResult<Arc<DaemonRuntimeState>> {
        let daemon = self.store.daemon_state()?;
        let config = crate::DaemonConfig::default();
        let rendezvous_dir = self.directory.path().to_path_buf();
        let (drain_started_tx, _) = watch::channel(false);
        let (stop_tx, _) = mpsc::channel(1);
        assert_eq!(daemon.stream_id, cursor.stream_id);
        Ok(Arc::new(DaemonRuntimeState {
            provider_service_hosts:
                crate::provider_service_evaluation::ManagedProviderServiceHosts::new(
                    rendezvous_dir.clone(),
                ),
            rendezvous_dir,
            terminal_children: Mutex::new(Vec::new()),
            terminal_host_launcher: config.terminal_host_launcher,
            broker_activity: BrokerActivity::new(),
            invocation_workers: crate::managed_workers::ManagedWorkers::default(),
            provider_transport: super::RemoteProbeEnvironment::default(),
            store: Arc::clone(&self.store),
            worktree_inventories: crate::worktree_inventory::RetainedWorktreeInventories::default(),
            authority_generation: daemon.authority_generation,
            daemon_epoch: daemon.daemon_epoch,
            daemon_instance_id: daemon.daemon_instance_id,
            stream_id: daemon.stream_id,
            mode: Arc::new(RwLock::new(daemon.mode)),
            browser_search_paths: LocalInventorySearchPaths::default(),
            // L'accès au socket porte le vérificateur, le permuteur de connexions (une place,
            // comme l'ancien `conn_permits`) et l'état d'acceptation (REQ-PERSIST-001).
            access: SocketAccess::new(config.auth_verifier, 1),
            post_commit_hook: None,
            subscriptions: SubscriptionHub::new(config.subscriber_queue_capacity),
            last_published_seq: Arc::new(AsyncMutex::new(Some((
                cursor.stream_id,
                cursor.sequence.as_u64(),
            )))),
            subscriber_write_timeout: config.subscriber_write_timeout,
            in_flight_mutations: Arc::new(Semaphore::new(1)),
            drain_started_tx,
            stop_tx,
            supported_execution_versions: crate::config::ExecutionVersionsAvailability::default(),
            restore_activation_supported: true,
        }))
    }
}

fn configure_profile_with_endpoint(
    runtime: &tokio::runtime::Runtime,
    store: &Arc<UnleashStore>,
    caller: &CallerAuthority,
    endpoint: &str,
) -> TestResult {
    let session = AuthenticatedSession {
        peer_creds: unleash_platform::PeerCredentials {
            uid: store.config().owner_uid,
            gid: 0,
            pid: None,
        },
        client_kind: ClientKind::Cli,
        actor_ref: caller.actor_id.to_string(),
        actor_id: caller.actor_id.clone(),
        capabilities: [Capability::Administer].into(),
        allowed_projects: None,
    };
    let command = envelope(
        store,
        caller,
        1,
        PROFILE_ID,
        "SetProviderProfile",
        json!({
            "provider_kind":"ollama", "dialect":{"kind":"ollama_chat","version":1},
            "endpoint":endpoint, "model":"inert-fixture", "locality":"local_only",
            "server_management":"unleash_managed", "auth":{"kind":"none"},
            "declared_capabilities":["text"],
            "limits":{"max_inflight":1,"connect_timeout_ms":1000,"queue_timeout_ms":1000,
                "load_timeout_ms":5000,"first_token_timeout_ms":2000,"generation_timeout_ms":2000},
            "pricing":{"kind":"none_local"},
        }),
    )?;
    runtime
        .block_on(crate::provider_profile_service::commit(
            Arc::clone(store),
            session,
            command,
        ))
        .map_err(|error| {
            format!(
                "fixture profile refused: {:?}/{:?} {}",
                error.code, error.reason_code, error.message
            )
        })?;
    Ok(())
}

fn generation_command(
    store: &UnleashStore,
    caller: &CallerAuthority,
) -> TestResult<CommandEnvelope> {
    let authority = store.active_authority_generation()?;
    let pool = ExecutionPoolSettings::default();
    let settings = envelope(
        store,
        caller,
        21,
        authority.as_uuid(),
        "SetSettings",
        json!({"scope_kind":"user","scope_id":"default","patch":{"execution_pool":pool}}),
    )?;
    fixture_commit(
        store,
        caller,
        settings,
        AggregateKind::Settings,
        CommandMutation::SetSettings {
            scope_kind: SettingsScopeKind::User,
            scope_id: "default".into(),
            caller: caller.clone(),
            patch: SettingsPatch {
                execution_pool: Some(pool),
                retention_policy: None,
                confirm_retention_shortening: false,
                analyzer_paths: None,
                extra_typed: Some(serde_json::Map::new()),
            },
        },
    )?;
    store.register_principal(
        PLACEMENT_OBSERVER_PRINCIPAL,
        "system",
        PLACEMENT_OBSERVER_PRINCIPAL,
    )?;
    let limits = ProviderTestLimits::new(5_000, 1, 1, MicrosAmount::ZERO);
    let grant = ProviderProbeMandateChange::Issue(ProviderProbeMandateIssue {
        principal_id: caller.actor_id.clone(),
        profile_id: PROFILE_ID,
        profile_version: 1,
        phase: ProviderTestPhase::GenerationProbe,
        locality: DataLocality::LocalOnly,
        capability_set: vec!["text".into()],
        limits: limits.clone(),
        expires_at_ms: TimestampMs::new(store.config().clock.now_ms().as_i64() + 60_000),
    });
    let policy = envelope(
        store,
        caller,
        22,
        authority.as_uuid(),
        "SetPolicy",
        json!({
            "scope_kind":"global", "scope_id":"global", "isolation_mode":"standard",
            "policy_version":"generation-decision-fixture", "reason":"synthetic generation",
            "provider_probe_mandate":grant,
        }),
    )?;
    let mandate = fixture_commit(
        store,
        caller,
        policy,
        AggregateKind::SecurityPolicy,
        CommandMutation::SetPolicyWithProviderProbeMandate {
            scope_kind: PolicyScopeKind::Global,
            scope_id: "global".into(),
            isolation_mode: PolicyIsolationMode::Standard,
            policy_version: "generation-decision-fixture".into(),
            reason: "synthetic generation".into(),
            caller: caller.clone(),
            mandate: grant,
        },
    )?;
    envelope(
        store,
        caller,
        23,
        Uuid::from_u128(23),
        "TestProviderProfile",
        json!({
            "profile_id":PROFILE_ID,"profile_version":1,"phase":"generation_probe",
            "locality":"local_only","capability_set":["text"],"limits":limits,"mandate_ref":mandate,
        }),
    )
}

fn recorded_service(
    store: &UnleashStore,
    caller: &CallerAuthority,
) -> TestResult<ManagedProviderListener> {
    recorded_service_with_identity(store, caller, None)
}

fn fixture_launch_dispatch_permit(
    store: &UnleashStore,
    caller: &CallerAuthority,
    id: u128,
) -> TestResult<(
    unleash_store::ProviderServiceLaunchContext,
    unleash_store::ProviderServiceLaunchPermit,
)> {
    let command = envelope(
        store,
        caller,
        id,
        Uuid::from_u128(id),
        "PrepareProviderServiceLaunch",
        json!({
            "profile_id":PROFILE_ID, "profile_version":1, "backend":"macos_seatbelt_strict_service_v1",
            "executable":"/fixture/inert", "executable_digest":Sha256Digest::from_bytes(b"build"),
            "command_digest":Sha256Digest::from_bytes(b"command"),
            "environment_digest":Sha256Digest::from_bytes(b"environment"),
            "confinement_digest":Sha256Digest::from_bytes(b"confinement"),
            "deadline":store.config().clock.now_ms().as_i64()+60_000,
        }),
    )?;
    store.prepare_provider_service_launch(caller.clone(), command.clone())?;
    let context = store.read_provider_service_launch_for_authorization(&command, caller)?;
    store.commit_provider_service_launch_authorizing(&command, caller)?;
    let current = store
        .inspect_broker_action(context.action_id)?
        .ok_or("fixture service launch intention missing")?;
    let intent = context.broker_intent()?;
    let evaluation = BrokerEvaluation {
        evaluation_id: current.evaluation_id,
        previous_evaluation_id: None,
    };
    let decision = BrokerAuthorizationDecision {
        action_id: context.action_id,
        evaluation_id: evaluation.evaluation_id,
        source_evaluation_id: None,
        decision_ref: "generation-decision-fixture-launch".into(),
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
        evaluation,
        phase: BrokerPhase::Authorization {
            action_id: context.action_id,
            intent_digest: intent.intent_digest,
            outcome: BrokerAuthorizationOutcome::Authorized {
                decision: decision.clone(),
            },
            cause: BrokerAuthorizationCause::Evaluation,
        },
    };
    let commit = store.commit_provider_service_launch_broker_phase(
        &command,
        caller,
        authorization.clone(),
    )?;
    let permit = store.commit_provider_service_launch_dispatch(
        &command,
        caller,
        BrokerPhaseRequest {
            expected_revision: commit.revision,
            phase: BrokerPhase::Dispatch {
                action_id: context.action_id,
                intent_digest: intent.intent_digest,
                decision,
                dispatch_id: DispatchId::from_u128(id),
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
    Ok((context, permit))
}

fn recorded_service_with_identity(
    store: &UnleashStore,
    caller: &CallerAuthority,
    custom_child: Option<ProviderServiceProcessIdentity>,
) -> TestResult<ManagedProviderListener> {
    // As in the Store placement fixture, journal a separate service launch with synthetic evidence.
    let (context, permit) = fixture_launch_dispatch_permit(store, caller, 0xf012_0520)?;
    let mut proof = fixture_service_attestation(store, &context)?;
    if let Some(override_child) = custom_child {
        if proof.host.pid == override_child.pid {
            proof.host.pid = override_child.pid.wrapping_add(1).max(1);
            proof.host.pgid = proof.host.pid;
        }
        proof.child = override_child;
    }
    let child = proof.child.clone();
    let dispatch_id = permit.dispatch_id();
    store.commit_provider_service_launch_observation(
        context.launch_id,
        dispatch_id,
        ProviderServiceLaunchOutcome::Attested(Box::new(proof)),
    )?;
    Ok(ManagedProviderListener {
        dispatch_id,
        child,
        endpoint: "127.0.0.1:11434".parse()?,
        observed_at: store.config().clock.now_ms(),
    })
}

fn fixture_service_attestation(
    store: &UnleashStore,
    context: &unleash_store::ProviderServiceLaunchContext,
) -> Result<ProviderServiceLaunchAttestation, StoreError> {
    let boot_identity = store.daemon_state()?.boot_identity;
    let host = ProviderServiceProcessIdentity {
        pid: 10,
        pgid: 10,
        owner_uid: store.config().owner_uid,
        boot_identity,
        start_identity: "fixture-host".into(),
    };
    let child = ProviderServiceProcessIdentity {
        pid: 20,
        start_identity: "fixture-child".into(),
        ..host.clone()
    };
    Ok(ProviderServiceLaunchAttestation {
        context_digest: canonical_sha256(context)?,
        environment_digest: context.plan.environment_digest,
        confinement_digest: context.plan.confinement_digest,
        host,
        child,
    })
}

fn envelope(
    store: &UnleashStore,
    caller: &CallerAuthority,
    id: u128,
    aggregate_id: Uuid,
    command_type: &str,
    payload: Value,
) -> TestResult<CommandEnvelope> {
    let Value::Object(payload) = payload else {
        return Err("fixture payload is not an object".into());
    };
    Ok(CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        command_id: CommandId::from_u128(id),
        authority_generation: store.active_authority_generation()?,
        actor_ref: Some(caller.actor_id.to_string()),
        project_id: None,
        aggregate_id,
        expected_revision: Revision::INITIAL,
        command_type: command_type.into(),
        payload,
    })
}

fn fixture_commit(
    store: &UnleashStore,
    caller: &CallerAuthority,
    envelope: CommandEnvelope,
    aggregate: AggregateKind,
    mutation: CommandMutation,
) -> Result<ReceiptId, StoreError> {
    Ok(store
        .commit_command(CommitCommandRequest {
            actor_id: caller.actor_id.clone(),
            envelope,
            target_aggregate: aggregate,
            operation_id: None,
            receipt_state: ReceiptState::Completed,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            events: vec![],
            capacity_reservations: vec![],
            budget_reservations: vec![],
            mutation,
        })?
        .receipt()
        .receipt_id)
}

fn spawn_mock_ollama_metrics_server(
    body: String,
) -> TestResult<(std::net::SocketAddr, std::thread::JoinHandle<()>)> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let std_listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let addr = std_listener.local_addr()?;
    let srv = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime");
        rt.block_on(async move {
            std_listener.set_nonblocking(true).expect("nonblocking");
            let listener = TcpListener::from_std(std_listener).expect("tokio listener");
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0_u8; 4096];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
        });
    });
    Ok((addr, srv))
}

fn run_ollama_metrics_trial(body: String) -> TestResult<(Value, Value)> {
    let (addr, srv) = spawn_mock_ollama_metrics_server(body)?;
    let endpoint = format!("http://{addr}");
    let fixture = GenerationEnvironment::with_endpoint_and_store_config(
        ManualClock::new(10_000),
        Arc::new(NoopCutpointObserver),
        &endpoint,
        |_| {},
    )?;
    let store = &fixture.store;
    let caller = &fixture.caller;
    let command = generation_command(store, caller)?;
    let listener = ManagedProviderListener {
        endpoint: addr,
        ..recorded_service(store, caller)?
    };
    let accepted = store
        .commit_provider_generation_preparation(&command, caller)?
        .receipt()
        .clone();
    let cursor = accepted.event_cursor;
    let state = fixture.runtime_state(cursor)?;
    let probe = ProviderProbeId::from_uuid(command.aggregate_id);
    let action = store
        .inspect_provider_probe(probe)?
        .ok_or("generation preparation missing")?
        .context
        .action_id;

    fixture.clock.advance_ms(1);
    let activity = GenerationActivity {
        broker_activity: Arc::new(state.broker_activity.admit().ok_or("broker closed")?),
    };
    let listener_clone = listener.clone();
    fixture.runtime.block_on(run_start_job(
        &state,
        &command,
        caller,
        activity,
        move |store, target| match target {
            GenerationListenerTarget::Waiting(_) => {
                let mut current = listener_clone.clone();
                current.observed_at = store.config().clock.now_ms();
                Ok(Some((current.clone(), current)))
            }
            GenerationListenerTarget::AttestedLaunch(_) => unreachable!(),
        },
        move |_, _, obs| {
            let endpoint = obs.endpoint;
            let peer = fixture_owned_peer(obs)?;
            Ok(GenerationTransport {
                peer: Some(peer),
                route: GenerationRoute::NativeStream(endpoint),
            })
        },
    ))?;
    srv.join().map_err(|_| "mock ollama server panicked")?;

    let completed = store
        .inspect_broker_action(action)?
        .ok_or("action missing")?;
    assert_eq!(completed.state, ActionState::ObservedSuccess);
    let events = generation_start_events(store, cursor)?;
    let (_, observed_ev) = generation_admission_and_observation(&events, probe, &completed)?;
    let obs_json = observed_ev
        .payload
        .get("managed_generation_observation")
        .cloned()
        .ok_or("managed_generation_observation absent")?;

    drop(state);
    let store_cfg = fixture.store.config().clone();
    drop(fixture.runtime);
    Arc::try_unwrap(fixture.store)
        .map_err(|_| "store still referenced")?
        .shutdown()?;
    let reopened = UnleashStore::open(store_cfg)?;
    let profile_after_restart = reopened
        .get_provider_profile_snapshot(PROFILE_ID, 1, command.project_id)?
        .value
        .ok_or("profile absent après redémarrage")?;
    let profile_json = serde_json::to_value(&profile_after_restart)?;
    let gen_view = profile_json
        .get("observations")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .find(|o| o.get("phase") == Some(&json!("generation_probe")))
        })
        .and_then(|o| o.get("generation"))
        .cloned()
        .ok_or("observation generation absente")?;
    reopened.shutdown()?;
    drop(fixture.directory);
    Ok((obs_json, gen_view))
}

// B8-A5-02 : une génération Ollama managée conserve les 4 durées (y compris 0 explicite) et l'usage
// dans ActionObserved + GetProviderProfile / snapshot après redémarrage du Store, et garde
// l'absence explicite quand les compteurs sont omis.
#[test]
fn t_b8_a5_02_ollama_managed_generation_persists_durations_and_usage_across_restart() -> TestResult
{
    // Essai 1 : 4 durées présentes (dont load_duration=0) et usage (dont eval_count=0).
    let body_with_metrics = concat!(
        r#"{"model":"inert-fixture","created_at":"2026-11-20T00:00:01Z","message":{"role":"assistant","content":"ok"},"done":true,"done_reason":"stop","prompt_eval_count":10,"eval_count":0,"total_duration":45000000,"load_duration":0,"prompt_eval_duration":12000000,"eval_duration":33000000}"#,
        "\n"
    )
    .to_owned();
    let (obs1, gen1) = run_ollama_metrics_trial(body_with_metrics)?;
    assert_eq!(obs1.pointer("/usage/input"), Some(&json!(10)));
    assert_eq!(obs1.pointer("/usage/output"), Some(&json!(0)));
    assert_eq!(obs1.pointer("/durations/unit"), Some(&json!("nanoseconds")));
    assert_eq!(
        obs1.pointer("/durations/total_duration"),
        Some(&json!(45_000_000_u64))
    );
    assert_eq!(
        obs1.pointer("/durations/load_duration"),
        Some(&json!(0_u64))
    );
    assert_eq!(
        obs1.pointer("/durations/prompt_eval_duration"),
        Some(&json!(12_000_000_u64))
    );
    assert_eq!(
        obs1.pointer("/durations/eval_duration"),
        Some(&json!(33_000_000_u64))
    );
    assert_eq!(gen1.pointer("/usage/input"), Some(&json!(10)));
    assert_eq!(gen1.pointer("/usage/output"), Some(&json!(0)));
    assert_eq!(
        gen1.pointer("/durations/load_duration"),
        Some(&json!(0_u64))
    );
    assert_eq!(
        gen1.pointer("/durations/eval_duration"),
        Some(&json!(33_000_000_u64))
    );

    // Essai 2 : compteurs et durées omis -> absence explicite après redémarrage.
    let body_without_metrics = concat!(
        r#"{"model":"inert-fixture","created_at":"2026-11-20T00:00:02Z","message":{"role":"assistant","content":"ok"},"done":true,"done_reason":"stop"}"#,
        "\n"
    )
    .to_owned();
    let (obs2, gen2) = run_ollama_metrics_trial(body_without_metrics)?;
    assert_eq!(obs2.get("usage"), None);
    assert_eq!(obs2.get("durations"), None);
    assert_eq!(gen2.get("usage"), None);
    assert_eq!(gen2.get("durations"), None);
    Ok(())
}

#[test]
fn t_g0011_remote_probe_zero_remaining_ms_fails_without_leaving_queued() -> TestResult {
    let fixture = GenerationEnvironment::new()?;
    let store = &fixture.store;
    let caller = &fixture.caller;
    let command = generation_command(store, caller)?;
    let accepted = store
        .commit_provider_generation_preparation(&command, caller)?
        .receipt()
        .clone();
    store
        .commit_provider_generation_authorizing(&command, caller, |record, isolation| {
            super::authorizing(store, record, isolation)
        })?
        .ok_or("no generation authorization request")?;
    let probe = ProviderProbeId::from_uuid(command.aggregate_id);
    let action = store
        .inspect_provider_probe(probe)?
        .ok_or("probe context missing")?
        .context
        .action_id;
    let state = fixture.runtime_state(accepted.event_cursor)?;

    // Advance past the 5_000 ms deadline so compute_probe_remaining_ms returns 0 on entry.
    fixture.clock.advance_ms(6_000);
    let activity = GenerationActivity {
        broker_activity: Arc::new(state.broker_activity.admit().ok_or("broker closed")?),
    };
    let admitted = fixture.runtime.block_on(
        super::decision::try_acquire_remote_admission_waiting_if_needed(
            &state, &command, caller, &activity,
        ),
    )?;
    assert!(!admitted);

    let probe_state: String = store.read_snapshot(|conn, _| {
        conn.query_row(
            "SELECT state FROM provider_probes WHERE probe_id=?1",
            [probe.to_string()],
            |r| r.get(0),
        )
        .map_err(StoreError::from)
    })?;
    assert_eq!(probe_state, "ended");
    let action_after = store
        .inspect_broker_action(action)?
        .ok_or("action missing after deadline fail")?;
    assert_eq!(action_after.state, ActionState::Denied);
    Ok(())
}

struct InjectedLoopbackObserver {
    basename: String,
    identity: Option<OsProcessIdentity>,
}

impl super::LoopbackPeerObserver for InjectedLoopbackObserver {
    fn observe_loopback_peer(
        &self,
        candidates: &[std::net::SocketAddr],
    ) -> Result<super::ObservedLoopbackPeer, &'static str> {
        if let Some(ref id) = self.identity {
            let endpoint = candidates
                .first()
                .copied()
                .ok_or("missing candidate loopback address")?;
            return Ok(super::ObservedLoopbackPeer {
                endpoint,
                identity: id.clone(),
                executable_basename: self.basename.clone(),
                executable_digest: None,
            });
        }
        for &endpoint in candidates {
            if let Ok(identity) = unleash_platform::observe_loopback_listener_owner(endpoint) {
                return Ok(super::ObservedLoopbackPeer {
                    endpoint,
                    identity,
                    executable_basename: self.basename.clone(),
                    executable_digest: None,
                });
            }
        }
        Err("loopback listener owner unavailable")
    }
}

fn setup_q09_user_managed_profile(
    runtime: &tokio::runtime::Runtime,
    store: &Arc<UnleashStore>,
    caller: &CallerAuthority,
    endpoint: &str,
) -> TestResult {
    let session = AuthenticatedSession {
        peer_creds: unleash_platform::PeerCredentials {
            uid: store.config().owner_uid,
            gid: 0,
            pid: None,
        },
        client_kind: ClientKind::Cli,
        actor_ref: caller.actor_id.to_string(),
        actor_id: caller.actor_id.clone(),
        capabilities: [Capability::Administer].into(),
        allowed_projects: None,
    };
    let command = envelope(
        store,
        caller,
        1,
        PROFILE_ID,
        "SetProviderProfile",
        json!({
            "provider_kind":"ollama", "dialect":{"kind":"ollama_chat","version":1},
            "endpoint":endpoint, "model":"inert-fixture", "locality":"local_only",
            "server_management":"user_managed", "auth":{"kind":"none"},
            "declared_capabilities":["text"],
            "limits":{"max_inflight":1,"connect_timeout_ms":1000,"queue_timeout_ms":1000,
                "load_timeout_ms":5000,"first_token_timeout_ms":2000,"generation_timeout_ms":2000},
            "pricing":{"kind":"none_local"},
        }),
    )?;
    runtime
        .block_on(crate::provider_profile_service::commit(
            Arc::clone(store),
            session,
            command,
        ))
        .map_err(|e| format!("profile refused: {}", e.message))?;
    Ok(())
}

fn spawn_q09_http_server(
    runtime: &tokio::runtime::Runtime,
    show_wire: Vec<u8>,
    chat_wire: Vec<u8>,
) -> TestResult<(
    std::net::SocketAddr,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
    tokio::task::JoinHandle<()>,
)> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = runtime.block_on(tokio::net::TcpListener::bind(("127.0.0.1", 0)))?;
    let addr = listener.local_addr()?;
    let show_calls = Arc::new(AtomicUsize::new(0));
    let chat_calls = Arc::new(AtomicUsize::new(0));
    let show_ref = Arc::clone(&show_calls);
    let chat_ref = Arc::clone(&chat_calls);
    let task = runtime.spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = [0_u8; 4096];
            let read = sock.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(buf.get(..read).unwrap_or(&[]));
            let reply = if req.contains("POST /api/chat") {
                chat_ref.fetch_add(1, Ordering::SeqCst);
                chat_wire.clone()
            } else {
                show_ref.fetch_add(1, Ordering::SeqCst);
                show_wire.clone()
            };
            let _ = sock.write_all(&reply).await;
            let _ = sock.shutdown().await;
        }
    });
    Ok((addr, show_calls, chat_calls, task))
}

fn build_runtime_state_for_q09(
    store: &Arc<UnleashStore>,
    directory: &tempfile::TempDir,
    cursor: EventCursor,
) -> TestResult<Arc<DaemonRuntimeState>> {
    let daemon = store.daemon_state()?;
    let config = crate::DaemonConfig::default();
    let rendezvous_dir = directory.path().to_path_buf();
    let (drain_started_tx, _) = watch::channel(false);
    let (stop_tx, _) = mpsc::channel(1);
    Ok(Arc::new(DaemonRuntimeState {
        provider_service_hosts:
            crate::provider_service_evaluation::ManagedProviderServiceHosts::new(
                rendezvous_dir.clone(),
            ),
        rendezvous_dir,
        terminal_children: Mutex::new(Vec::new()),
        terminal_host_launcher: config.terminal_host_launcher,
        broker_activity: BrokerActivity::new(),
        invocation_workers: crate::managed_workers::ManagedWorkers::default(),
        provider_transport: super::RemoteProbeEnvironment::default(),
        store: Arc::clone(store),
        worktree_inventories: crate::worktree_inventory::RetainedWorktreeInventories::default(),
        authority_generation: daemon.authority_generation,
        daemon_epoch: daemon.daemon_epoch,
        daemon_instance_id: daemon.daemon_instance_id,
        stream_id: daemon.stream_id,
        mode: Arc::new(RwLock::new(daemon.mode)),
        browser_search_paths: LocalInventorySearchPaths::default(),
        access: SocketAccess::new(config.auth_verifier, 1),
        post_commit_hook: None,
        subscriptions: SubscriptionHub::new(config.subscriber_queue_capacity),
        last_published_seq: Arc::new(AsyncMutex::new(Some((
            cursor.stream_id,
            cursor.sequence.as_u64(),
        )))),
        subscriber_write_timeout: config.subscriber_write_timeout,
        in_flight_mutations: Arc::new(Semaphore::new(1)),
        drain_started_tx,
        stop_tx,
        supported_execution_versions: crate::config::ExecutionVersionsAvailability::default(),
        restore_activation_supported: true,
    }))
}

fn open_q09_attested_store(dir: &std::path::Path) -> TestResult<Arc<UnleashStore>> {
    let mut cfg = StoreConfig::new(dir);
    cfg.clock = Arc::new(ManualClock::new(10_000));
    cfg.boot_identity = unleash_platform::current_boot_identity()?.as_str().into();
    cfg.owner_uid = unleash_platform::effective_uid();
    let store = Arc::new(UnleashStore::open(cfg)?);
    let instance =
        unleash_domain::DaemonInstanceId::from_uuid(store.config().id_generator.new_uuid());
    let (_, previous, event) = crate::recovery::enter_recovering_and_emit_event(
        &store,
        &store.config().boot_identity,
        instance,
    )?;
    crate::recovery::classify_and_finish_recovery(&store, previous, event.event_id)?;
    Ok(store)
}

fn assert_q09_refusal_case(
    show_wire: Vec<u8>,
    observer: InjectedLoopbackObserver,
    expected_show_calls: usize,
) -> TestResult {
    let http_chat = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".to_vec();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let (addr, show_calls, chat_calls, srv) =
        spawn_q09_http_server(&runtime, show_wire, http_chat)?;
    let directory = local_test_dir("q09-refusal")?;
    let store = open_q09_attested_store(directory.path())?;
    let caller = CallerAuthority {
        actor_id: ActorId::new("user:q09-refusal-fixture")?,
        role: CallerRole::HumanOperator,
    };
    let endpoint = format!("http://{addr}/");
    setup_q09_user_managed_profile(&runtime, &store, &caller, &endpoint)?;
    let command = generation_command(&store, &caller)?;
    let accepted = store
        .commit_provider_generation_preparation(&command, &caller)?
        .receipt()
        .clone();
    let probe = ProviderProbeId::from_uuid(command.aggregate_id);
    let state = build_runtime_state_for_q09(&store, &directory, accepted.event_cursor)?;
    let activity = GenerationActivity {
        broker_activity: Arc::new(state.broker_activity.admit().ok_or("broker closed")?),
    };
    let observer: Arc<dyn super::LoopbackPeerObserver> = Arc::new(observer);
    runtime.block_on(super::run_start_job_with_local_ollama_observer(
        &state, &command, &caller, activity, observer,
    ))?;
    srv.abort();
    assert_eq!(show_calls.load(Ordering::SeqCst), expected_show_calls);
    assert_eq!(chat_calls.load(Ordering::SeqCst), 0);
    let view = store
        .get_provider_profile_snapshot(PROFILE_ID, 1, None)?
        .value
        .ok_or("profile snapshot missing")?;
    assert!(view.observations.is_empty());
    let outcome = view
        .latest_probe_outcome
        .ok_or("latest_probe_outcome missing on Q09 refusal")?;
    assert_eq!(outcome.probe_id, probe);
    assert_eq!(outcome.outcome, "refused");
    assert_eq!(
        outcome.reason.as_deref(),
        Some("inference_locality_unknown")
    );
    let pool = store.global_execution_pool_id()?;
    assert_eq!(store.execution_pool_state(pool)?.current_occupation, 0);
    Ok(())
}

#[test]
fn t_q09_user_managed_local_ollama_rejects_python_remote_offload_and_redirect() -> TestResult {
    let identity = unleash_platform::current_process_identity()?;
    assert_q09_refusal_case(
        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}"
            .to_vec(),
        InjectedLoopbackObserver {
            basename: "python3".to_owned(),
            identity: Some(identity.clone()),
        },
        0,
    )?;
    let cloud_show = r#"{"remote_host":"https://ollama.com","remote_model":"gpt-oss:120b-cloud"}"#;
    let cloud_wire = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        cloud_show.len(),
        cloud_show
    )
    .into_bytes();
    assert_q09_refusal_case(
        cloud_wire,
        InjectedLoopbackObserver {
            basename: "ollama".to_owned(),
            identity: Some(identity.clone()),
        },
        1,
    )?;
    let redirect_wire =
        b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/evil\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            .to_vec();
    assert_q09_refusal_case(
        redirect_wire,
        InjectedLoopbackObserver {
            basename: "ollama".to_owned(),
            identity: Some(identity),
        },
        1,
    )
}

fn q09_show_and_chat_wires() -> (Vec<u8>, Vec<u8>) {
    let show_body =
        r#"{"modelfile":"FROM qwen3","details":{"family":"qwen3","quantization_level":"Q4_K_M"}}"#;
    let show_wire = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        show_body.len(),
        show_body
    )
    .into_bytes();
    let chat_ndjson = concat!(
        r#"{"model":"inert-fixture","created_at":"2026-12-04T00:00:00Z","message":{"role":"assistant","content":"O"},"done":false}"#,
        "\n",
        r#"{"model":"inert-fixture","created_at":"2026-12-04T00:00:01Z","message":{"role":"assistant","content":"K"},"done":true,"done_reason":"stop","prompt_eval_count":14,"eval_count":5,"total_duration":50000000,"load_duration":0,"prompt_eval_duration":10000000,"eval_duration":40000000}"#,
        "\n",
    );
    let chat_wire = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        chat_ndjson.len(),
        chat_ndjson
    )
    .into_bytes();
    (show_wire, chat_wire)
}

fn assert_q09_attested_success_metrics(store: &UnleashStore, probe: ProviderProbeId) -> TestResult {
    let evidence = store
        .read_user_managed_local_placement_evidence(probe)?
        .ok_or("UserManagedLocalPlacementEvidence missing")?;
    assert_eq!(
        evidence.method,
        unleash_store::PlacementMethod::UserManagedLocalOsPeerAndShowV1
    );
    let view = store
        .get_provider_profile_snapshot(PROFILE_ID, 1, None)?
        .value
        .ok_or("profile snapshot missing")?;
    let view_json = serde_json::to_value(&view)?;
    let gen_view = view_json
        .get("observations")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .find(|o| o.get("phase") == Some(&json!("generation_probe")))
        })
        .and_then(|o| o.get("generation"))
        .ok_or("GenerationObserved missing from profile view")?;
    assert_eq!(gen_view.pointer("/usage/input"), Some(&json!(14)));
    assert_eq!(gen_view.pointer("/usage/output"), Some(&json!(5)));
    assert_eq!(
        gen_view.pointer("/durations/unit"),
        Some(&json!("nanoseconds"))
    );
    assert_eq!(
        gen_view.pointer("/durations/total_duration"),
        Some(&json!(50_000_000_u64))
    );
    assert_eq!(
        gen_view.pointer("/durations/load_duration"),
        Some(&json!(0_u64))
    );
    assert_eq!(
        gen_view.pointer("/durations/prompt_eval_duration"),
        Some(&json!(10_000_000_u64))
    );
    assert_eq!(
        gen_view.pointer("/durations/eval_duration"),
        Some(&json!(40_000_000_u64))
    );
    let outcome = view
        .latest_probe_outcome
        .ok_or("latest_probe_outcome missing after attested success")?;
    assert_eq!(outcome.probe_id, probe);
    assert_eq!(outcome.outcome, "succeeded");
    assert_eq!(outcome.reason, None);
    let pool = store.global_execution_pool_id()?;
    assert_eq!(store.execution_pool_state(pool)?.current_occupation, 0);
    Ok(())
}

fn assert_q09_attested_success_for(use_localhost: bool) -> TestResult {
    let (show_wire, chat_wire) = q09_show_and_chat_wires();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let (addr, show_calls, chat_calls, srv) =
        spawn_q09_http_server(&runtime, show_wire, chat_wire)?;
    let directory = local_test_dir("q09-attested-ok")?;
    let store = open_q09_attested_store(directory.path())?;
    let caller = CallerAuthority {
        actor_id: ActorId::new("user:q09-attested-fixture")?,
        role: CallerRole::HumanOperator,
    };
    let endpoint = if use_localhost {
        format!("http://localhost:{}/", addr.port())
    } else {
        format!("http://{addr}/")
    };
    setup_q09_user_managed_profile(&runtime, &store, &caller, &endpoint)?;
    let command = generation_command(&store, &caller)?;
    let accepted = store
        .commit_provider_generation_preparation(&command, &caller)?
        .receipt()
        .clone();
    let probe = ProviderProbeId::from_uuid(command.aggregate_id);
    let state = build_runtime_state_for_q09(&store, &directory, accepted.event_cursor)?;
    let observer: Arc<dyn super::LoopbackPeerObserver> = Arc::new(InjectedLoopbackObserver {
        basename: "ollama".to_owned(),
        identity: None,
    });
    for _ in 0..2 {
        let activity = GenerationActivity {
            broker_activity: Arc::new(state.broker_activity.admit().ok_or("broker closed")?),
        };
        runtime.block_on(super::run_start_job_with_local_ollama_observer(
            &state,
            &command,
            &caller,
            activity,
            Arc::clone(&observer),
        ))?;
    }
    srv.abort();
    assert_eq!(show_calls.load(Ordering::SeqCst), 1);
    assert_eq!(chat_calls.load(Ordering::SeqCst), 1);
    assert_q09_attested_success_metrics(&store, probe)
}

#[test]
fn t_q09_user_managed_local_ollama_executes_attested_loopback_and_localhost_e2e() -> TestResult {
    assert_q09_attested_success_for(false)?;
    assert_q09_attested_success_for(true)
}

#[test]
fn bug_p1_6_managed_generation_retries_placement_on_change_wakeup() -> TestResult {
    let fixture = GenerationEnvironment::new()?;
    let store = &fixture.store;
    let caller = &fixture.caller;
    let command = generation_command(store, caller)?;
    let listener = recorded_service(store, caller)?;
    let accepted = store
        .commit_provider_generation_preparation(&command, caller)?
        .receipt()
        .clone();
    let cursor = accepted.event_cursor;
    let state = fixture.runtime_state(cursor)?;
    let probe = ProviderProbeId::from_uuid(command.aggregate_id);
    let action = store
        .inspect_provider_probe(probe)?
        .ok_or("generation preparation missing")?
        .context
        .action_id;

    let ReadEventsOutcome::Events {
        events: wakeup_events,
        ..
    } = store.read_events(cursor.stream_id, unleash_domain::Sequence::new(0), 4, None)?
    else {
        return Err("missing journal events for wakeup fixture".into());
    };
    assert!(!wakeup_events.is_empty());

    let observe_calls = Arc::new(AtomicUsize::new(0));
    let exec_calls = Arc::new(AtomicUsize::new(0));
    let listener_ready = Arc::new(AtomicBool::new(false));
    let activity = GenerationActivity {
        broker_activity: Arc::new(state.broker_activity.admit().ok_or("broker closed")?),
    };

    let job_state = Arc::clone(&state);
    let job_cmd = command.clone();
    let job_caller = caller.clone();
    let job_obs_calls = Arc::clone(&observe_calls);
    let job_ready = Arc::clone(&listener_ready);
    let job_exec_calls = Arc::clone(&exec_calls);
    let job_store = Arc::clone(store);
    let job_mut_slots = Arc::clone(&state.in_flight_mutations);

    fixture.runtime.block_on(async {
        let job = tokio::spawn(async move {
            run_start_job(
                &job_state,
                &job_cmd,
                &job_caller,
                activity,
                move |st, target| {
                    job_obs_calls.fetch_add(1, Ordering::SeqCst);
                    if !job_ready.load(Ordering::SeqCst) {
                        return Ok(None);
                    }
                    observe_fixture_listener(
                        st,
                        target,
                        Some(FixtureListener::First(listener.clone())),
                    )
                },
                move |_st, _staged, obs| {
                    Ok(GenerationTransport {
                        peer: Some(fixture_owned_peer(obs)?),
                        route: GenerationRoute::Fixture(fixture_generation_transport(
                            job_store,
                            probe,
                            job_exec_calls,
                            job_mut_slots,
                            FixtureGenerationResponse::Success,
                        )),
                    })
                },
            )
            .await
        });

        let wait_first = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while observe_calls.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            // Allow the loop to reach await_unplaced_probe_deadline before notifying.
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        })
        .await;
        assert!(wait_first.is_ok(), "initial observe attempt did not run");

        listener_ready.store(true, Ordering::SeqCst);
        state.subscriptions.publish_events(&wakeup_events);

        // Probe queue deadline is 60s; 15s detects a real wakeup stall while absorbing
        // parallel SQLite fsync jitter on loaded ZFS/NAS CI runners.
        let completed = tokio::time::timeout(std::time::Duration::from_secs(15), job)
            .await
            .map_err(|_| "BUG-P1-6: generation start job stalled after change wakeup")?;
        completed.map_err(|e| format!("join error: {e}"))??;
        Ok::<(), Box<dyn std::error::Error>>(())
    })?;

    assert!(observe_calls.load(Ordering::SeqCst) >= 2);
    assert_eq!(exec_calls.load(Ordering::SeqCst), 1);
    let completed = store
        .inspect_broker_action(action)?
        .ok_or("generation action missing after wakeup retry")?;
    assert_eq!(completed.state, ActionState::ObservedSuccess);
    Ok(())
}

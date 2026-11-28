//! Managed generation decision on a local `SQLite` ledger (REQ-MODEL-013/015).

use super::{
    authorizing,
    decision::{
        GenerationAuthorization, GenerationPreparationError, GenerationTransportHandoff,
        authorize_admitted_generation, continue_staged_generation_with_preparation,
    },
    prepare_native_generation,
};
use crate::auth::{AuthenticatedSession, Capability};
use crate::broker_activity::BrokerActivity;
use crate::ipc::DaemonRuntimeState;
use crate::provider_service_evaluation::{ManagedProviderServiceHosts, ProviderServiceLaunchError};
use crate::subscriptions::{InternalEventSubscription, SubscriptionHub};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{
    Arc, Mutex, OnceLock, RwLock,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::Duration;
use tokio::sync::{Mutex as AsyncMutex, Notify, Semaphore, mpsc, watch};
use unleash_action_broker::{
    ActionBrokerError, ActionExecutionFailure, ActionExecutionResult, ActionExecutorPort,
    ActionIntent, AuthorizationDecision, AuthorizationOutcome, BoxFuture,
    PlatformKeyringSecretStore, ResolvedSecret,
};
use unleash_browser::LocalInventorySearchPaths;
use unleash_domain::{
    ActionId, ActionState, ActorId, AdmissionClass, CommandId, DataLocality, DispatchId,
    InvocationId, MicrosAmount, PoolId, ProviderProbeId, ReceiptId, RequestId, ReservationId,
    Revision, Sha256Digest, TimestampMs,
};
use unleash_model_router::{
    ollama::{OllamaOutcome, OllamaStream},
    ollama_transport::{
        FrozenOllamaChatRequest, OllamaChatError, OllamaChatExecution, OllamaChatObservation,
        OllamaChatObservationPort, OllamaChatResult,
    },
    transport::BrokerDispatch,
};
use unleash_platform::{BootIdentity, IdentityBackend, OsProcessIdentity, StartIdentity};
use unleash_protocol::{
    ClientKind, CommandEnvelope, EventCursor, EventEnvelope, ProtocolVersion, ProviderTestLimits,
    ProviderTestPhase, ReceiptState, canonical_sha256, canonicalize_to_vec,
    provider_probe::{
        OllamaChatPlacement, OllamaChatPreparationAuthorization, OllamaChatPreparationError,
        OllamaChatPreparationInputs, OllamaChatPreparationRefusal, OllamaChatRequestBinding,
        admitted_ollama_chat_digest, check_admitted_ollama_chat_preparation, ollama_chat_body,
        owned_loopback_request_digest,
    },
};
use unleash_scheduler::{Decision, ExecutionUnit};
use unleash_store::{
    AdmissionCommit, AdmissionEligibilityObservation, AdmissionUnit, AdmissionUrgency,
    AggregateKind, BrokerActionReceipt, BrokerActionSnapshot, BrokerAuthorizationCause,
    BrokerAuthorizationDecision, BrokerAuthorizationOutcome, BrokerEvaluation, BrokerExecutor,
    BrokerPhase, BrokerPhaseRequest, CallerAuthority, CallerRole, CommandMutation,
    CommitCommandRequest, CommitOutcome, ExecutionPoolSettings, LocalValidationStatus,
    ManagedGenerationAdmission, ManagedGenerationObservation, ManagedProviderListener,
    PLACEMENT_OBSERVER_PRINCIPAL, PolicyIsolationMode, PolicyScopeKind, PrepareObjectRequest,
    ProviderProbeMandateChange, ProviderProbeMandateIssue, ProviderServiceLaunchAttestation,
    ProviderServiceLaunchFingerprint, ProviderServiceLaunchOutcome, ProviderServiceProcessIdentity,
    PublishObjectReferenceRequest, ReadEventsOutcome, SettingsPatch, SettingsScopeKind, StoreConfig,
    StoreError, UnleashStore, WriteCriticality,
};
use unleash_testkit::{ManualClock, local_test_dir};
use uuid::Uuid;

#[expect(
    dead_code,
    clippy::unwrap_used,
    reason = "The shared test fixture also covers executor kinds absent from this mixed queue"
)]
#[path = "../../../unleash-store/tests/common/admission_fixture.rs"]
mod admission_fixture;
#[path = "../../../unleash-store/tests/support/workflow_task.rs"]
mod workflow_task;

const PROFILE_ID: Uuid = Uuid::from_u128(0xf012_0519);
const OLLAMA_CHAT_OUTCOME_UNKNOWN: &str = "ollama_chat_outcome_unknown";
const QUEUE_FIXTURE_OBSERVER: &str = "admission-bench";

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

#[test]
fn t_f012_015_admitted_generation_authorizes_the_original_sqlite_evaluation() -> TestResult {
    let fixture = GenerationFixture::admitted()?;
    let store = &fixture.store;
    let action = fixture.admission.inputs.probe.context.action_id;
    let before = store
        .inspect_broker_action(action)?
        .ok_or("durable generation intention missing")?;
    assert_eq!(before.state, ActionState::Authorizing);
    assert!(before.dispatch_id.is_none());

    fixture
        .runtime
        .block_on(authorize_admitted_generation(store, &fixture.admission))?;

    let after = store
        .inspect_broker_action(action)?
        .ok_or("durable generation decision missing")?;
    assert_eq!(after.state, ActionState::Authorized);
    assert_eq!(after.action_id, before.action_id);
    assert_eq!(after.evaluation_id, before.evaluation_id);
    assert_eq!(after.intent_digest, before.intent_digest);
    assert_eq!(after.revision, before.revision.next());
    assert!(after.dispatch_id.is_none());
    let start = before.last_event_cursor;
    let ReadEventsOutcome::Events { events, .. } =
        store.read_events(start.stream_id, start.sequence, 64, None)?
    else {
        return Err("generation decision event stream unavailable".into());
    };
    let mut action_events = events
        .iter()
        .filter(|event| event.aggregate_id == action.as_uuid());
    let event = action_events.next().ok_or("authorization event missing")?;
    assert!(action_events.next().is_none());
    assert_eq!(event.event_type, "ActionAuthorized");
    assert_eq!(
        event.payload.get("evaluation_id"),
        Some(&json!(before.evaluation_id))
    );
    assert_eq!(
        event.payload.get("intent_digest"),
        Some(&json!(before.intent_digest))
    );
    assert_eq!(event.stream_id, after.last_event_cursor.stream_id);
    assert_eq!(event.sequence, after.last_event_cursor.sequence);
    Ok(())
}

#[test]
fn t_f012_015_authorized_generation_commits_a_single_dispatch_before_executor() -> TestResult {
    let fixture = GenerationFixture::admitted()?;
    let store = &fixture.store;
    let action = fixture.admission.inputs.probe.context.action_id;
    let GenerationAuthorization {
        broker,
        authority,
        outcome,
        ..
    } = fixture
        .runtime
        .block_on(authorize_admitted_generation(store, &fixture.admission))?;
    let AuthorizationOutcome::Authorized(decision) = outcome else {
        return Err("fixture generation should be authorized".into());
    };
    let authorized = store
        .inspect_broker_action(action)?
        .ok_or("durable generation decision missing")?;
    assert_eq!(authorized.state, ActionState::Authorized);
    assert!(authorized.dispatch_id.is_none());
    let fence = authorized.fence;
    let transport = fixture
        .admission
        .inputs
        .managed_transport
        .ok_or("fixture managed transport binding missing")?;
    let executor = GenerationDispatchExecutor {
        store: Arc::clone(store),
        authorized,
        expected_transport_digest: transport.request_digest,
        calls: AtomicUsize::new(0),
        checked: tokio::sync::Notify::new(),
    };
    let secrets = PlatformKeyringSecretStore::new(Arc::new(
        unleash_platform::UnavailableOsKeyring::new("generation fixture carries no secrets"),
    ));
    let execution = fixture.runtime.block_on(async {
        tokio::select! {
            outcome = broker.execute_authorized(
                action, &decision.decision_ref, fence, &authority, &executor, &secrets,
            ) => Some(outcome),
            () = executor.checked.notified() => None,
        }
    });
    assert_eq!(
        executor.calls.load(Ordering::SeqCst),
        1,
        "the authorized generation should reach the executor once, execution returned {execution:?}",
    );
    assert!(
        execution.is_none(),
        "the executor should be suspended at the verified dispatch marker"
    );
    Ok(())
}

#[test]
fn t_f012_015_managed_generation_persists_the_exact_native_observation() -> TestResult {
    let fixture = GenerationFixture::admitted()?;
    let store = &fixture.store;
    let action = fixture.admission.inputs.probe.context.action_id;
    let GenerationAuthorization {
        broker,
        authority,
        outcome,
        transport: handoff,
    } = fixture
        .runtime
        .block_on(authorize_admitted_generation(store, &fixture.admission))?;
    let AuthorizationOutcome::Authorized(decision) = outcome else {
        return Err("fixture generation should be authorized".into());
    };
    let authorized = store
        .inspect_broker_action(action)?
        .ok_or("durable generation decision missing")?;
    let transport = fixture
        .admission
        .inputs
        .managed_transport
        .ok_or("fixture managed transport binding missing")?;
    let executor = GenerationObservationExecutor {
        store: Arc::clone(store),
        authorized,
        reservation_id: fixture.admission.commit.reservation_id,
        transport_digest: transport.request_digest,
        handoff,
        outcome: FixtureGenerationOutcome::Observed,
        observation: Mutex::new(None),
    };
    let secrets = PlatformKeyringSecretStore::new(Arc::new(
        unleash_platform::UnavailableOsKeyring::new("generation fixture carries no secrets"),
    ));
    let execution = fixture.runtime.block_on(broker.execute_authorized(
        action,
        &decision.decision_ref,
        executor.authorized.fence,
        &authority,
        &executor,
        &secrets,
    ));

    let native = executor
        .observation
        .lock()
        .map_err(|_| "fixture observation lock")?
        .take()
        .ok_or_else(|| format!("memory executor did not observe a result: {execution:?}"))?
        .observation;
    let after = store
        .inspect_broker_action(action)?
        .ok_or("durable generation action missing after execution")?;
    assert_eq!(
        after.state,
        ActionState::ObservedSuccess,
        "managed observation should be committed before acknowledging execution: {execution:?}"
    );
    let receipt = execution?;
    assert_eq!(receipt.state, ActionState::ObservedSuccess);
    assert_eq!(receipt.action_id, action);
    assert_eq!(receipt.evaluation_id, executor.authorized.evaluation_id);
    assert_eq!(receipt.evaluation_id, after.evaluation_id);
    assert_eq!(receipt.dispatch_id, native.dispatch_id);
    assert_eq!(after.dispatch_id, Some(native.dispatch_id));
    assert_eq!(receipt.output_digest, Some(native.outcome_digest));

    assert_generation_observation_event(
        store,
        &executor.authorized.last_event_cursor,
        &after.last_event_cursor,
        &ManagedGenerationObservation {
            schema_version: 1,
            action_id: action,
            dispatch_id: receipt.dispatch_id,
            request_digest: transport.request_digest,
            response_digest: native.response_digest,
            outcome_digest: native.outcome_digest,
            observed_at_ms: native.observed_at_ms,
        },
    )
}

#[test]
fn t_f012_015_staged_generation_is_admitted_and_read_back() -> TestResult {
    let fixture = StagedGenerationFixture::new()?;
    let store = &fixture.store;
    let probe = ProviderProbeId::from_uuid(fixture.command.aggregate_id);
    let prepared = store
        .inspect_provider_probe(probe)?
        .ok_or("staged probe context missing")?;
    let action = prepared.context.action_id;
    let accepted = store
        .lookup_provider_validation_command(&fixture.command, &fixture.caller)?
        .ok_or("generation preparation receipt missing")?;
    assert_eq!(accepted.receipt_id, prepared.context.command_receipt_id);
    let original = store
        .inspect_broker_action(action)?
        .ok_or("staged probe intention missing")?;
    assert_eq!(original.state, ActionState::Authorizing);
    let pool = store.global_execution_pool_id()?;
    assert!(store.execution_admission_snapshot(pool)?.active.is_empty());

    fixture.clock.advance_ms(1);
    let observed_at = store.config().clock.now_ms();
    assert!(observed_at.as_i64() > accepted.accepted_at.timestamp_millis());
    // The production continuation owns scheduling and authorization. The adapter replaces
    // only the Ollama exchange and receives its exact admission, broker and transport handoff.
    let execution: Option<OllamaChatExecution> =
        fixture.runtime.block_on(super::continue_staged_generation(
            store,
            &fixture.command,
            &fixture.caller,
            fixture.evidence,
            fixture_generation_transport(Arc::clone(store), FixtureGenerationOutcome::Observed),
        ))?;
    let execution = execution.ok_or("staged generation did not reach its executor")?;
    let receipt = execution.receipt?;
    let native = execution
        .result
        .ok_or("staged generation did not produce a native observation")?
        .observation;
    let observed = store
        .inspect_broker_action(action)?
        .ok_or("staged generation action missing after execution")?;
    assert_eq!(observed.state, ActionState::ObservedSuccess);
    assert_eq!(receipt.state, ActionState::ObservedSuccess);
    assert_eq!(receipt.action_id, action);
    assert_eq!(receipt.evaluation_id, original.evaluation_id);
    assert_eq!(observed.evaluation_id, original.evaluation_id);
    assert_eq!(observed.dispatch_id, Some(receipt.dispatch_id));
    assert_eq!(receipt.dispatch_id, native.dispatch_id);
    assert_eq!(receipt.output_digest, Some(native.outcome_digest));
    assert_eq!(native.observed_at_ms, observed_at);
    assert_generation_observation_event(
        store,
        &original.last_event_cursor,
        &observed.last_event_cursor,
        &ManagedGenerationObservation {
            schema_version: 1,
            action_id: action,
            dispatch_id: native.dispatch_id,
            request_digest: native.request_digest,
            response_digest: native.response_digest,
            outcome_digest: native.outcome_digest,
            observed_at_ms: observed_at,
        },
    )?;
    let snapshot =
        store.get_provider_profile_snapshot(PROFILE_ID, 1, fixture.command.project_id)?;
    assert_eq!(
        snapshot.cursor.stream_id,
        observed.last_event_cursor.stream_id
    );
    assert!(snapshot.cursor.sequence >= observed.last_event_cursor.sequence);
    let profile = snapshot.value.ok_or("configured profile missing")?;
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
    assert_eq!(generation.observed_at_ms, observed_at);
    assert_probe_reservation_released(store, probe)?;
    assert!(store.execution_admission_snapshot(pool)?.active.is_empty());
    Ok(())
}

// T-F012-015 / AC-F012-015 / REQ-MODEL-015
#[test]
fn t_f012_managed_generation_keeps_higher_priority_candidate_in_mixed_queue() -> TestResult {
    let fixture = StagedGenerationFixture::new()?;
    let store = &fixture.store;
    let probe = ProviderProbeId::from_uuid(fixture.command.aggregate_id);
    let pool = store.global_execution_pool_id()?;
    let (control, evidence) = observe_mixed_queue_control(store, pool)?;
    let before = store.execution_admission_snapshot(pool)?;
    let [candidate] = before.queued.as_slice() else {
        return Err("only the control invocation should be visible before the handoff".into());
    };
    assert_eq!(candidate.unit, AdmissionUnit::Invocation(control));
    assert_eq!(candidate.class, AdmissionClass::Control);
    assert_eq!(candidate.eligibility_evidence, Some(evidence));
    assert_eq!(before.consecutive_controls, 0);
    assert!(!before.pool.admissions_frozen);
    assert_eq!(before.pool.current_occupation, 0);
    let waiting = mixed_queue_probe_state(store, probe)?;
    assert_eq!(waiting.0, "queued");
    assert_eq!(
        waiting.1.as_deref(),
        Some("provider_probe_transport_unqualified")
    );
    assert_eq!(waiting.2, 0);

    let (admission, decision) = crate::execution_scheduler::schedule_managed_generation(
        store,
        &fixture.command,
        &fixture.caller,
        fixture.evidence,
    )?;
    assert!(
        admission.is_none(),
        "staged generation should yield to the observed control: {decision:?}"
    );
    let Decision::Admit(plan) = decision else {
        return Err(format!("expected a control admission decision, got {decision:?}").into());
    };
    assert_eq!(plan.unit, ExecutionUnit::Control(control));
    // One control turn with work pending proves the staged probe participated.
    assert_eq!(plan.consecutive_controls_with_work, 1);

    let after = store.execution_admission_snapshot(pool)?;
    assert_eq!(after.token, before.token);
    assert_eq!(after.queued, before.queued);
    assert_eq!(after.consecutive_controls, 0);
    assert_eq!(after.pool.current_occupation, 0);
    assert!(after.active.is_empty());
    assert_eq!(mixed_queue_probe_state(store, probe)?, waiting);
    let effects: (i64, i64, i64, i64) = store.read_snapshot(|conn, _| {
        Ok(conn.query_row(
            "SELECT (SELECT count(*) FROM resource_leases WHERE resource_kind='execution'),
                    (SELECT count(*) FROM capacity_reservations WHERE pool_id=?1),
                    (SELECT count(*) FROM invocation_attempts),
                    (SELECT count(*) FROM events
                     WHERE event_type IN ('ProviderProbeAdmitted','InvocationAdmitted'))",
            [pool.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?)
    })?;
    assert_eq!(effects, (0, 0, 0, 0));
    Ok(())
}

// T-F012-015 / T-F003-005 / REQ-MODEL-015 / REQ-AGENT-005
#[test]
fn t_f012_managed_generation_skips_workflow_without_inventory() -> TestResult {
    let (fixture, invocation, evidence) = stage_with_unattested_assignment()?;
    let store = &fixture.store;
    let probe = ProviderProbeId::from_uuid(fixture.command.aggregate_id);
    let pool = store.global_execution_pool_id()?;
    let before = store.execution_admission_snapshot(pool)?;
    let [candidate] = before.queued.as_slice() else {
        return Err("only the workflow assignment should be visible before the handoff".into());
    };
    assert_eq!(candidate.unit, AdmissionUnit::Invocation(invocation));
    assert_eq!(candidate.class, AdmissionClass::Work);
    assert_eq!(candidate.eligibility_evidence, Some(evidence));
    assert!(before.active.is_empty());
    // Equal project scores leave age to break the tie between the two work candidates.
    assert_eq!(before.fairness.get(&candidate.project_id), Some(&(1, 0)));
    assert_eq!(before.fairness.get(&None), Some(&(1, 0)));
    let (probe_queued_at_ms, observed_hash): (i64, String) = store.read_snapshot(|conn, _| {
        Ok(conn.query_row(
            "SELECT p.queued_at_ms, e.object_hash FROM provider_probes p, evidence e
             WHERE p.probe_id=?1 AND e.evidence_id=?2",
            rusqlite::params![probe.to_string(), evidence.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?)
    })?;
    assert!(
        candidate
            .queued_at
            .is_some_and(|queued_at| queued_at.as_i64() < probe_queued_at_ms)
    );
    let observation: Value =
        serde_json::from_slice(&store.read_verified_object_bytes(observed_hash.parse()?)?)?;
    assert_eq!(observation.get("invocation_id"), Some(&json!(invocation)));
    assert!(observation.get("effect_documents").is_none());
    assert!(observation.get("billable_effects").is_none());

    let (admission, decision) = crate::execution_scheduler::schedule_managed_generation(
        store,
        &fixture.command,
        &fixture.caller,
        fixture.evidence,
    )?;
    let Decision::Admit(plan) = decision else {
        return Err(format!("expected a probe admission decision, got {decision:?}").into());
    };
    assert_eq!(plan.unit, ExecutionUnit::ProviderProbe(probe));
    let admission = admission.ok_or("managed probe admission was not committed")?;
    assert_eq!(admission.commit.unit, AdmissionUnit::Probe(probe));
    assert_eq!(admission.commit.attempt_id, None);
    assert_probe_admission_held(store, probe)?;

    let after = store.execution_admission_snapshot(pool)?;
    let [queued] = after.queued.as_slice() else {
        return Err("the workflow assignment must remain queued after probe admission".into());
    };
    assert_eq!(queued.unit, candidate.unit);
    assert_eq!(queued.revision, candidate.revision);
    assert_eq!(queued.queued_at, candidate.queued_at);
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

fn stage_with_unattested_assignment() -> TestResult<(StagedGenerationFixture, InvocationId, Uuid)> {
    let mut environment = GenerationEnvironment::new()?;
    let store = Arc::try_unwrap(environment.store).map_err(|_| "fixture store is still shared")?;
    let actor = ActorId::new("user:unattested-workflow-fixture")?;
    let workflow = workflow_task::Fixture::on_store(store, actor.as_str(), actor.clone(), true);
    let (command, caller, preparation) = workflow.prepared_assignment();
    let invocation = preparation.invocation_id;
    assert!(matches!(
        workflow.store.assign_task(command, caller, preparation)?,
        CommitOutcome::Committed(_)
    ));
    let evidence = admission_fixture::next_evidence();
    let bytes = canonicalize_to_vec(&json!({
        "schema_version": 1,
        "invocation_id": invocation,
        "executor": "fixture"
    }))?;
    let object_hash = Sha256Digest::from_bytes(&bytes);
    workflow.retain_object(&bytes, "evidence", &evidence.to_string(), "object_hash");
    environment.store = Arc::new(workflow.store);
    environment.clock.advance_ms(1);
    let fixture = StagedGenerationFixture::stage(environment)?;
    let store = &fixture.store;
    store.register_principal(QUEUE_FIXTURE_OBSERVER, "system", "test:admission-bench")?;
    record_queue_fixture_observation(
        store,
        store.global_execution_pool_id()?,
        invocation,
        evidence,
        object_hash,
    )?;
    Ok((fixture, invocation, evidence))
}

fn observe_mixed_queue_control(
    store: &UnleashStore,
    pool: PoolId,
) -> TestResult<(InvocationId, Uuid)> {
    const CONTROL_INVOCATION: u128 = 7;

    let control = InvocationId::from_u128(CONTROL_INVOCATION);
    let evidence = admission_fixture::next_evidence();
    let bytes = canonicalize_to_vec(&json!({
        "schema_version": 1,
        "invocation_id": control,
        "executor": "fixture"
    }))?;
    let object_hash = Sha256Digest::from_bytes(&bytes);
    let handle = store.prepare_object(PrepareObjectRequest {
        object_hash,
        byte_length: u64::try_from(bytes.len())?,
        media_type: "application/json".to_owned(),
        owner_kind: "evidence".to_owned(),
        owner_id: evidence.to_string(),
    })?;
    store.write_prepared_object_bytes(&handle, &bytes)?;
    store.publish_object_reference(PublishObjectReferenceRequest {
        pin_id: handle.pin_id,
        object_hash,
        object_generation: handle.object_generation,
        owner_kind: "evidence".to_owned(),
        owner_id: evidence.to_string(),
        source_field: "object_hash".to_owned(),
    })?;
    store.register_principal(QUEUE_FIXTURE_OBSERVER, "system", "test:admission-bench")?;
    let daemon = store.daemon_state()?;
    store.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
        tx.execute(
            "INSERT INTO projects(project_id,name,weight,state,revision,created_at_ms)
             VALUES (?1,'fixture',1,'active',0,?2)",
            rusqlite::params![admission_fixture::PROJECT.to_string(), now.as_i64()],
        )?;
        admission_fixture::seed_invocation(
            tx,
            CONTROL_INVOCATION,
            admission_fixture::PROJECT,
            true,
            object_hash,
            &daemon,
            now,
        )
    })?;
    record_queue_fixture_observation(store, pool, control, evidence, object_hash)?;
    Ok((control, evidence))
}

fn record_queue_fixture_observation(
    store: &UnleashStore,
    pool: PoolId,
    invocation: InvocationId,
    evidence: Uuid,
    object_hash: Sha256Digest,
) -> TestResult {
    let snapshot = store.execution_admission_snapshot(pool)?;
    let unit = AdmissionUnit::Invocation(invocation);
    let candidate = snapshot
        .queued
        .iter()
        .find(|candidate| candidate.unit == unit)
        .ok_or("fixture invocation is missing from the queue")?;
    store.record_admission_eligibility(AdmissionEligibilityObservation {
        evidence_id: evidence,
        observer_principal_id: QUEUE_FIXTURE_OBSERVER.to_owned(),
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

fn mixed_queue_probe_state(
    store: &UnleashStore,
    probe: ProviderProbeId,
) -> TestResult<(String, Option<String>, i64, i64)> {
    store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT state, wait_reason, fence, revision FROM provider_probes WHERE probe_id=?1",
                [probe.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )?)
        })
        .map_err(Into::into)
}

#[test]
fn t_f012_015_start_continues_only_a_ready_undrained_placement() -> TestResult {
    let fixture = StagedGenerationFixture::new()?;
    assert_placement_skips_generation(&fixture, None, false)?;
    let draining = StagedGenerationFixture::new()?;
    assert_placement_skips_generation(&draining, Some(draining.evidence), true)?;

    let store = &fixture.store;
    let probe = ProviderProbeId::from_uuid(fixture.command.aggregate_id);
    let action = store
        .inspect_provider_probe(probe)?
        .ok_or("staged probe context missing")?
        .context
        .action_id;
    let original = store
        .inspect_broker_action(action)?
        .ok_or("staged probe intention missing")?;
    let activity = BrokerActivity::new();
    let activity = Arc::new(activity.admit().ok_or("fixture broker is closed")?);
    let active = Arc::downgrade(&activity);
    let (_drain_started, drain) = watch::channel(false);

    fixture.clock.advance_ms(1);
    let observed_at = store.config().clock.now_ms();
    let transport =
        fixture_generation_transport(Arc::clone(store), FixtureGenerationOutcome::Observed);
    let execution = fixture
        .runtime
        .block_on(super::continue_after_placement(
            store,
            &fixture.command,
            &fixture.caller,
            Some(fixture.evidence),
            &drain,
            activity,
            move |admission, dispatch, handoff| {
                let execution = transport(admission, dispatch, handoff);
                Box::pin(async move {
                    assert!(active.upgrade().is_some());
                    let outcome = execution.await;
                    assert!(active.upgrade().is_some());
                    outcome
                })
            },
        ))?
        .ok_or("ready placement did not reach generation")?;
    let receipt = execution.receipt?;
    let native = execution
        .result
        .ok_or("ready placement did not produce a generation result")?
        .observation;
    assert_eq!(receipt.state, ActionState::ObservedSuccess);
    assert_eq!(receipt.action_id, action);
    assert_eq!(receipt.evaluation_id, original.evaluation_id);
    assert_eq!(receipt.dispatch_id, native.dispatch_id);
    assert_eq!(receipt.output_digest, Some(native.outcome_digest));
    let observed = store
        .inspect_broker_action(action)?
        .ok_or("generation action missing after completion")?;
    assert_eq!(observed.state, ActionState::ObservedSuccess);
    assert_eq!(observed.evaluation_id, original.evaluation_id);
    assert_eq!(observed.dispatch_id, Some(receipt.dispatch_id));
    assert_generation_observation_event(
        store,
        &original.last_event_cursor,
        &observed.last_event_cursor,
        &ManagedGenerationObservation {
            schema_version: 1,
            action_id: action,
            dispatch_id: native.dispatch_id,
            request_digest: native.request_digest,
            response_digest: native.response_digest,
            outcome_digest: native.outcome_digest,
            observed_at_ms: observed_at,
        },
    )?;

    let profile = store
        .get_provider_profile_snapshot(PROFILE_ID, 1, fixture.command.project_id)?
        .value
        .ok_or("configured profile missing")?;
    let mut generations = profile
        .observations
        .iter()
        .filter(|summary| summary.phase == ProviderTestPhase::GenerationProbe);
    let generation = generations
        .next()
        .ok_or("durable generation result missing")?;
    assert!(generations.next().is_none());
    assert_eq!(generation.probe_id, probe);
    assert_eq!(generation.status, LocalValidationStatus::GenerationObserved);
    assert_eq!(generation.observed_at_ms, observed_at);
    assert_probe_reservation_released(store, probe)
}

fn assert_placement_skips_generation(
    fixture: &StagedGenerationFixture,
    placement: Option<Uuid>,
    draining: bool,
) -> TestResult {
    let store = &fixture.store;
    let probe = ProviderProbeId::from_uuid(fixture.command.aggregate_id);
    let action = store
        .inspect_provider_probe(probe)?
        .ok_or("staged probe context missing")?
        .context
        .action_id;
    let original = store
        .inspect_broker_action(action)?
        .ok_or("staged probe intention missing")?;
    assert_eq!(original.state, ActionState::Authorizing);
    let pool = store.global_execution_pool_id()?;
    let before = store.execution_admission_snapshot(pool)?;

    let activity = BrokerActivity::new();
    let activity = Arc::new(activity.admit().ok_or("fixture broker is closed")?);
    let (drain_started, drain) = watch::channel(false);
    drain_started.send_replace(draining);
    let transport_calls = AtomicUsize::new(0);
    let execution = fixture.runtime.block_on(super::continue_after_placement(
        store,
        &fixture.command,
        &fixture.caller,
        placement,
        &drain,
        activity,
        |_, _, _| {
            transport_calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Err::<OllamaChatExecution, _>(OllamaChatError::Unavailable) })
        },
    ));
    assert_eq!(transport_calls.load(Ordering::SeqCst), 0);
    assert!(execution?.is_none());
    assert_eq!(store.inspect_broker_action(action)?, Some(original));
    let after = store.execution_admission_snapshot(pool)?;
    assert_eq!(after.token, before.token);
    assert!(after.active.is_empty());
    Ok(())
}

#[test]
fn t_f012_015_start_publishes_managed_generation_in_commit_order() -> TestResult {
    let fixture = GenerationEnvironment::new()?;
    let store = &fixture.store;
    let caller = &fixture.caller;
    let command = generation_command(store, caller)?;
    let listener = recorded_service(store, caller)?;
    let preparation = store.commit_provider_generation_preparation(&command, caller)?;
    let cursor = preparation.receipt().event_cursor;
    let probe = ProviderProbeId::from_uuid(command.aggregate_id);
    let action = store
        .inspect_provider_probe(probe)?
        .ok_or("generation preparation missing")?
        .context
        .action_id;
    assert!(store.inspect_broker_action(action)?.is_none());

    let state = fixture.runtime_state(cursor)?;
    let trace = Arc::new(AsyncMutex::new(GenerationStartEvents {
        subscription: state.subscriptions.observe_internal(),
        from: cursor,
        probe,
        delivered: Vec::new(),
    }));
    let activity = Arc::new(
        state
            .broker_activity
            .admit()
            .ok_or("fixture broker closed")?,
    );
    let transport = fixture_generation_transport(
        Arc::clone(store),
        FixtureGenerationOutcome::ObservedAfterPublication(Arc::clone(&trace)),
    );
    let mutation_permit = Arc::new(Arc::clone(&state.in_flight_mutations).try_acquire_owned()?);
    fixture.clock.advance_ms(1);
    let execution: Option<OllamaChatExecution> =
        fixture.runtime.block_on(super::run_prepared_generation(
            &state,
            &command,
            caller,
            activity,
            move |store: &UnleashStore, command: &CommandEnvelope, caller: &CallerAuthority| {
                let listener = ManagedProviderListener {
                    observed_at: store.config().clock.now_ms(),
                    ..listener
                };
                let evidence =
                    store.stage_managed_provider_generation_placement(command, caller, listener)?;
                Ok::<_, ProviderServiceLaunchError>(Some((evidence, transport)))
            },
            mutation_permit,
        ))?;
    let receipt = execution
        .ok_or("prepared generation never reached the transport")?
        .receipt?;
    assert_eq!(receipt.action_id, action);
    assert_eq!(receipt.state, ActionState::ObservedSuccess);

    let delivered = fixture.runtime.block_on(async {
        let mut trace = trace.lock().await;
        trace.receive(5).await?;
        tokio::select! {
            biased;
            _ = trace.subscription.next_batch() => {
                return Err("generation subscriber closed or received an extra batch");
            }
            () = std::future::ready(()) => {}
        }
        Ok::<_, &'static str>(std::mem::take(&mut trace.delivered))
    })?;
    let [.., observed] = delivered.as_slice() else {
        return Err("generation observation was not published".into());
    };
    assert_eq!(delivered.len(), 5);
    assert_eq!(observed.event_type, "ActionObserved");
    assert_eq!(observed.aggregate_id, action.as_uuid());
    assert_eq!(
        observed.payload.get("dispatch_id"),
        Some(&json!(receipt.dispatch_id))
    );
    assert_eq!(
        observed.payload.get("evaluation_id"),
        Some(&json!(receipt.evaluation_id))
    );
    assert_eq!(
        observed.payload.get("output_digest"),
        Some(&json!(receipt.output_digest))
    );
    let ReadEventsOutcome::Events { events, .. } =
        store.read_events(cursor.stream_id, cursor.sequence, 64, None)?
    else {
        return Err("generation journal stream unavailable".into());
    };
    assert_eq!(delivered, events);
    assert_probe_reservation_released(store, probe)
}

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

    let staged = run_start_job_with_fixture(&fixture, &state, &command, listener.clone(), &calls)?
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

    let replay = CommandEnvelope {
        request_id: RequestId::from_u128(0xf012_0532),
        ..command
    };
    fixture.clock.advance_ms(1);
    assert_eq!(
        store.commit_provider_generation_preparation(&replay, caller)?,
        unleash_store::CommitOutcome::IdempotentReplay(accepted)
    );
    assert!(run_start_job_with_fixture(&fixture, &state, &replay, listener, &calls)?.is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(store.inspect_broker_action(action)?, Some(completed));
    assert_eq!(generation_start_events(store, cursor)?, events);
    assert_probe_reservation_released(store, probe)
}

fn run_start_job_with_fixture(
    fixture: &GenerationEnvironment,
    state: &Arc<DaemonRuntimeState>,
    command: &CommandEnvelope,
    listener: ManagedProviderListener,
    calls: &Arc<AtomicUsize>,
) -> TestResult<Option<Uuid>> {
    let activity = Arc::new(
        state
            .broker_activity
            .admit()
            .ok_or("fixture broker closed")?,
    );
    let transport = fixture_generation_transport(
        Arc::clone(&fixture.store),
        FixtureGenerationOutcome::ObservedWithCount(Arc::clone(calls)),
    );
    let staged = Arc::new(OnceLock::new());
    let placement = Arc::clone(&staged);
    let mutation_slots = &state.in_flight_mutations;
    let mutation_permit = Arc::new(Arc::clone(mutation_slots).try_acquire_owned()?);
    let placement_slots = Arc::clone(mutation_slots);
    let transport_slots = Arc::clone(mutation_slots);
    let result = fixture.runtime.block_on(super::run_start_job(
        state,
        command,
        &fixture.caller,
        &activity,
        move |store, command, caller| {
            assert_eq!(
                placement_slots.available_permits(),
                0,
                "the original permit must cover placement"
            );
            if store
                .read_waiting_managed_generation(command, caller)?
                .is_none()
            {
                return Ok(None);
            }
            let listener = ManagedProviderListener {
                observed_at: store.config().clock.now_ms(),
                ..listener
            };
            let evidence =
                store.stage_managed_provider_generation_placement(command, caller, listener)?;
            assert!(
                store
                    .read_waiting_managed_generation(command, caller)?
                    .is_none(),
                "the probe must have its proof before the placement adapter returns"
            );
            assert!(placement.set(evidence).is_ok());
            Ok(Some(super::PlacedGeneration {
                evidence,
                prepare: |_: &ManagedGenerationAdmission, _: &AuthorizationDecision| Ok(()),
            }))
        },
        move |(), admission, dispatch, handoff| {
            let execution = transport(admission, dispatch, handoff);
            Box::pin(async move {
                assert_eq!(transport_slots.available_permits(), 0);
                let outcome = execution.await;
                assert_eq!(
                    transport_slots.available_permits(),
                    0,
                    "the original permit must cover the transport through observation"
                );
                outcome
            })
        },
        mutation_permit,
    ));
    assert_eq!(
        mutation_slots.available_permits(),
        1,
        "the finished job must return the original permit"
    );
    let _ = result?;
    Ok(staged.get().copied())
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
    Ok(())
}

struct GenerationStartEvents {
    subscription: InternalEventSubscription,
    from: EventCursor,
    probe: ProviderProbeId,
    delivered: Vec<EventEnvelope>,
}

impl GenerationStartEvents {
    async fn receive(&mut self, count: usize) -> Result<(), &'static str> {
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.delivered.len() < count {
                let batch = self
                    .subscription
                    .next_batch()
                    .await
                    .map_err(|()| "generation subscription closed early")?;
                self.delivered.extend(batch);
            }
            Ok(())
        })
        .await
        .map_err(|_| "generation journal events were not published")?
    }

    async fn before_exchange(
        &mut self,
        action: &BrokerActionSnapshot,
        dispatch_id: DispatchId,
    ) -> Result<(), &'static str> {
        self.receive(4).await?;
        let [requested, admitted, authorized, dispatched] = self.delivered.as_slice() else {
            return Err("expected four live events before generation");
        };
        assert_eq!(requested.event_type, "ActionAuthorizationRequested");
        assert_eq!(admitted.event_type, "ProviderProbeAdmitted");
        assert_eq!(authorized.event_type, "ActionAuthorized");
        assert_eq!(dispatched.event_type, "ActionDispatchCommitted");
        assert_eq!(admitted.aggregate_id, self.probe.as_uuid());
        for event in [requested, authorized, dispatched] {
            assert_eq!(event.aggregate_id, action.action_id.as_uuid());
            assert_eq!(
                event.payload.get("evaluation_id"),
                Some(&json!(action.evaluation_id))
            );
        }
        assert_eq!(
            dispatched.payload.get("dispatch_id"),
            Some(&json!(dispatch_id))
        );
        let mut previous = self.from.sequence;
        for event in &self.delivered {
            assert_eq!(event.stream_id, self.from.stream_id);
            assert!(event.sequence > previous);
            previous = event.sequence;
        }
        Ok(())
    }
}

#[test]
fn t_f012_015_preparation_releases_only_with_definitive_proof() -> TestResult {
    assert_generic_preparation_error_holds_admission()
}

#[test]
fn t_f012_015_preparation_requires_the_exact_observed_peer() -> TestResult {
    let fixture = StagedGenerationFixture::new()?;
    let listener = &fixture.listener;
    // The synthetic observation carries the identity from the recorded service launch.
    let observed = OsProcessIdentity {
        pid: listener.child.pid,
        pgid: listener.child.pgid,
        owner_uid: listener.child.owner_uid,
        boot_identity: BootIdentity::new(listener.child.boot_identity.as_str())?,
        start_identity: StartIdentity::new(listener.child.start_identity.as_str())?,
        backend: IdentityBackend::MacosProcPidinfo,
    };
    let different_group = OsProcessIdentity {
        pgid: observed.pgid + 1,
        ..observed.clone()
    };
    let endpoint = listener.endpoint;
    let failure = run_failed_generation_preparation(&fixture, move |admission, decision| {
        let expected = admission
            .inputs
            .managed_transport
            .expect("the fixture must own the managed transport binding");
        let prepared: Result<FrozenOllamaChatRequest, GenerationPreparationError> =
            prepare_native_generation(admission, decision, endpoint, observed);
        let Ok(prepared) = prepared else {
            panic!("the observed peer must prepare the admitted request");
        };
        assert_eq!(prepared.payload_digest(), expected.request_digest);

        let rejected: Result<FrozenOllamaChatRequest, GenerationPreparationError> =
            prepare_native_generation(admission, decision, endpoint, different_group);
        let Err(error) = rejected else {
            panic!("a different process group must refuse preparation");
        };
        assert!(matches!(
            &error,
            GenerationPreparationError::Indeterminate(OllamaChatError::InvalidRequest)
        ));
        error
    })?;
    assert_eq!(failure.after.state, ActionState::Authorized);
    assert_eq!(failure.after.revision, failure.original.revision.next());
    let probe = ProviderProbeId::from_uuid(fixture.command.aggregate_id);
    let store = &fixture.store;
    assert_probe_admission_held(store, probe)?;
    let snapshot = store.execution_admission_snapshot(store.global_execution_pool_id()?)?;
    assert_eq!(
        snapshot.active.first().map(|active| active.reservation_id),
        Some(failure.admission.reservation_id)
    );
    Ok(())
}

#[test]
fn t_f012_015_preparation_refusal_rejects_foreign_request_proof() -> TestResult {
    let fixture = GenerationFixture::admitted()?;
    let store = &fixture.store;
    let admission = &fixture.admission;
    let GenerationAuthorization { outcome, .. } = fixture
        .runtime
        .block_on(authorize_admitted_generation(store, admission))?;
    let AuthorizationOutcome::Authorized(authorized) = outcome else {
        return Err("fixture generation should be authorized".into());
    };
    let decision = crate::broker_journal::decision(&authorized)?;
    let binding = admission
        .inputs
        .managed_transport
        .ok_or("admitted managed request digest missing")?;
    let AdmissionUnit::Probe(probe) = admission.commit.unit else {
        return Err("fixture admission must belong to the generation probe".into());
    };
    let before = store
        .inspect_broker_action(decision.action_id)?
        .ok_or("durable generation decision missing")?;
    assert_eq!(before.state, ActionState::Authorized);
    assert_eq!(before.evaluation_id, decision.evaluation_id);
    assert_eq!(
        decision.payload_digest,
        admission.inputs.probe.payload_digest()
    );

    let proof = foreign_generation_request_proof(&decision)?;
    assert_eq!(proof.action_id(), decision.action_id);
    assert_eq!(proof.evaluation_id(), decision.evaluation_id);
    assert_eq!(proof.decision_digest(), canonical_sha256(&decision)?);
    assert_ne!(proof.request_digest(), binding.request_digest);

    let association = admission.bind_definitive_preparation_refusal(decision, proof);
    assert!(
        matches!(association, Err(StoreError::EvidenceUnavailable(_))),
        "the proof must belong to the admitted request: {association:?}",
    );
    let after = store
        .inspect_broker_action(before.action_id)?
        .ok_or("durable generation decision missing after proof rejection")?;
    assert_eq!(after, before);
    assert!(generation_action_events(store, &before)?.is_empty());
    assert_generation_has_no_dispatch(store, before.action_id)?;
    assert_probe_admission_held(store, probe)
}

fn foreign_generation_request_proof(
    decision: &BrokerAuthorizationDecision,
) -> TestResult<OllamaChatPreparationRefusal> {
    let mut document = ollama_chat_body("inert-fixture", "OK", 1, &BTreeMap::new());
    *document
        .pointer_mut("/messages/0/content")
        .ok_or("missing fixture prompt")? = json!(7);
    let body = canonicalize_to_vec(&document)?;
    let placement = OllamaChatPlacement {
        endpoint: "http://127.0.0.1:11434/api/chat".into(),
        boot_identity: "fixture-boot".into(),
        process_id: 20,
        process_start_identity: "fixture-child".into(),
        evidence_digest: Sha256Digest::from_bytes(b"fixture placement"),
        admission_digest: Sha256Digest::from_bytes(b"fixture admission"),
        valid_until_ms: TimestampMs::new(20_000),
    };
    let peer_endpoint = "127.0.0.1:11434".parse()?;
    let peer_identity = json!({
        "pid": placement.process_id,
        "pgid": 10,
        "owner_uid": 501,
        "boot_identity": placement.boot_identity,
        "start_identity": placement.process_start_identity,
        "backend": "macos_proc_pidinfo",
    });
    let request = OllamaChatRequestBinding {
        endpoint: &placement.endpoint,
        profile_id: "00000000-0000-4000-8000-000000000019",
        profile_version: 1,
        profile_digest: Sha256Digest::from_bytes(b"fixture profile"),
        connect_ms: 1_000,
        total_ms: 2_000,
        body_digest: Sha256Digest::from_bytes(&body),
    };
    let owned = owned_loopback_request_digest(request.digest()?, peer_endpoint, &peer_identity)?;
    let request_digest = admitted_ollama_chat_digest(owned, &placement)?;
    let authorization = OllamaChatPreparationAuthorization {
        action_id: decision.action_id,
        evaluation_id: decision.evaluation_id,
        decision_digest: canonical_sha256(decision)?,
    };
    let inputs = OllamaChatPreparationInputs {
        request: &request,
        placement: &placement,
        peer_endpoint,
        peer_identity: &peer_identity,
        body: &body,
    };
    let Err(OllamaChatPreparationError::Definitive(proof)) = check_admitted_ollama_chat_preparation(
        &authorization,
        &authorization,
        request_digest,
        &inputs,
    ) else {
        return Err("the synthetic numeric prompt must yield a definitive refusal".into());
    };
    Ok(proof)
}

fn assert_generic_preparation_error_holds_admission() -> TestResult {
    let fixture = StagedGenerationFixture::new()?;
    let store = &fixture.store;
    let probe = ProviderProbeId::from_uuid(fixture.command.aggregate_id);
    let failure = run_failed_generation_preparation(&fixture, |_, _| {
        OllamaChatPreparationError::BodyUnavailable.into()
    })?;
    assert_eq!(failure.after.state, ActionState::Authorized);
    assert_eq!(failure.after.revision, failure.original.revision.next());
    let events = generation_action_events(store, &failure.original)?;
    let [authorized] = events.as_slice() else {
        return Err("generic preparation error must leave only the authorization".into());
    };
    assert_eq!(authorized.event_type, "ActionAuthorized");
    assert_probe_admission_held(store, probe)?;
    let snapshot = store.execution_admission_snapshot(store.global_execution_pool_id()?)?;
    assert_eq!(
        snapshot.active.first().map(|active| active.reservation_id),
        Some(failure.admission.reservation_id)
    );
    Ok(())
}

struct FailedGenerationPreparation {
    original: BrokerActionSnapshot,
    after: BrokerActionSnapshot,
    admission: Box<AdmissionCommit>,
}

fn run_failed_generation_preparation(
    fixture: &StagedGenerationFixture,
    constructor_error: impl FnOnce(
        &ManagedGenerationAdmission,
        &AuthorizationDecision,
    ) -> GenerationPreparationError
    + Send,
) -> TestResult<FailedGenerationPreparation> {
    let store = &fixture.store;
    let probe = ProviderProbeId::from_uuid(fixture.command.aggregate_id);
    let action = store
        .inspect_provider_probe(probe)?
        .ok_or("staged probe context missing")?
        .context
        .action_id;
    let original = store
        .inspect_broker_action(action)?
        .ok_or("staged generation action missing")?;
    assert_eq!(original.state, ActionState::Authorizing);

    let mut admitted = None;
    let mut exchange_calls = 0;
    fixture.clock.advance_ms(1);
    let continuation = continue_staged_generation_with_preparation(
        store,
        &fixture.command,
        &fixture.caller,
        fixture.evidence,
        |admission: &ManagedGenerationAdmission, decision: &AuthorizationDecision| {
            assert_eq!(decision.action_id, action);
            assert_eq!(decision.evaluation_id, original.evaluation_id);
            assert_eq!(
                decision.payload_digest,
                Sha256Digest::from_bytes(&admission.inputs.body)
            );
            admitted = Some((admission.commit.clone(), admission.inputs.managed_transport));
            Err::<FrozenOllamaChatRequest, _>(constructor_error(admission, decision))
        },
        |_: FrozenOllamaChatRequest, _, _: BrokerDispatch<'_>, _| {
            exchange_calls += 1;
            Box::pin(async { Err::<OllamaChatExecution, _>(OllamaChatError::Unavailable) })
        },
    );
    let execution = fixture.runtime.block_on(continuation);
    let (admission, binding) = admitted.ok_or("failed constructor did not reach the admission")?;
    binding.ok_or("admitted managed request digest missing")?;
    assert_eq!(admission.unit, AdmissionUnit::Probe(probe));
    assert!(
        execution.is_err(),
        "constructor failure must return an error"
    );
    assert_eq!(exchange_calls, 0);
    let after = store
        .inspect_broker_action(action)?
        .ok_or("generation action missing after constructor failure")?;
    assert_eq!(after.evaluation_id, original.evaluation_id);
    assert_eq!(after.intent_digest, original.intent_digest);
    assert!(after.dispatch_id.is_none());
    assert_generation_has_no_dispatch(store, action)?;
    Ok(FailedGenerationPreparation {
        original,
        after,
        admission,
    })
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

#[test]
fn t_f012_015_staged_generation_retains_unknown_receipt_and_reservation() -> TestResult {
    assert_generation_unknown_is_durable(FixtureGenerationOutcome::OutcomeUnknown)
}

#[test]
fn t_f012_015_staged_fact_retains_unknown_receipt() -> TestResult {
    assert_generation_unknown_is_durable(FixtureGenerationOutcome::OutcomeUnknownAfterStaging)
}

fn assert_generation_unknown_is_durable(outcome: FixtureGenerationOutcome) -> TestResult {
    let fixture = StagedGenerationFixture::new()?;
    let store = &fixture.store;
    let probe = ProviderProbeId::from_uuid(fixture.command.aggregate_id);
    let action = store
        .inspect_provider_probe(probe)?
        .ok_or("staged probe context missing")?
        .context
        .action_id;
    let original = store
        .inspect_broker_action(action)?
        .ok_or("staged probe intention missing")?;
    assert_eq!(original.state, ActionState::Authorizing);
    let pool = store.global_execution_pool_id()?;
    assert!(store.execution_admission_snapshot(pool)?.active.is_empty());

    fixture.clock.advance_ms(1);
    let observed_at = store.config().clock.now_ms();
    let execution = fixture
        .runtime
        .block_on(super::continue_staged_generation(
            store,
            &fixture.command,
            &fixture.caller,
            fixture.evidence,
            fixture_generation_transport(Arc::clone(store), outcome),
        ))?
        .ok_or("staged generation did not reach its executor")?;
    let observed = store
        .inspect_broker_action(action)?
        .ok_or("staged generation action missing after execution")?;
    assert_eq!(
        observed.state,
        ActionState::OutcomeUnknown,
        "the provider's unknown outcome must be durable before acknowledgment: {:?}",
        execution.receipt
    );
    assert!(execution.result.is_none());
    assert_eq!(
        execution.receipt,
        Err(ActionBrokerError::OutcomeUnknown {
            action_id: action,
            reason: OLLAMA_CHAT_OUTCOME_UNKNOWN.into(),
        })
    );

    let receipt = read_generation_unknown_receipt(store, &original, &observed)?;
    assert_eq!(receipt.state, ActionState::OutcomeUnknown);
    assert_eq!(receipt.action_id, action);
    assert_eq!(receipt.evaluation_id, original.evaluation_id);
    assert_eq!(observed.evaluation_id, original.evaluation_id);
    assert_eq!(observed.dispatch_id, Some(receipt.dispatch_id));
    assert_eq!(receipt.observed_at_ms, observed_at);
    assert!(receipt.output_digest.is_none());

    let snapshot =
        store.get_provider_profile_snapshot(PROFILE_ID, 1, fixture.command.project_id)?;
    assert_eq!(
        snapshot.cursor.stream_id,
        observed.last_event_cursor.stream_id
    );
    assert!(snapshot.cursor.sequence >= observed.last_event_cursor.sequence);
    let profile = snapshot.value.ok_or("configured profile missing")?;
    assert!(
        profile
            .observations
            .iter()
            .all(|summary| summary.phase != ProviderTestPhase::GenerationProbe)
    );
    assert_probe_admission_held(store, probe)
}

fn read_generation_unknown_receipt(
    store: &UnleashStore,
    original: &BrokerActionSnapshot,
    observed: &BrokerActionSnapshot,
) -> TestResult<BrokerActionReceipt> {
    let start = original.last_event_cursor;
    let end = observed.last_event_cursor;
    let dispatch_id = observed.dispatch_id.ok_or("generation dispatch missing")?;
    let ReadEventsOutcome::Events { events, .. } =
        store.read_events(start.stream_id, start.sequence, 64, None)?
    else {
        return Err("generation observation event stream unavailable".into());
    };
    let action_events: Vec<_> = events
        .iter()
        .filter(|event| {
            event.aggregate_id == original.action_id.as_uuid()
                && matches!(
                    event.event_type.as_str(),
                    "ActionDispatchCommitted" | "ActionObserved"
                )
        })
        .collect();
    let [dispatch, observation] = action_events.as_slice() else {
        return Err("expected one generation dispatch followed by one observation".into());
    };
    assert_eq!(dispatch.event_type, "ActionDispatchCommitted");
    assert_eq!(observation.event_type, "ActionObserved");
    assert_eq!(observation.stream_id, end.stream_id);
    assert_eq!(observation.sequence, end.sequence);
    for event in [dispatch, observation] {
        assert_eq!(event.payload.get("dispatch_id"), Some(&json!(dispatch_id)));
        assert_eq!(
            event.payload.get("evaluation_id"),
            Some(&json!(original.evaluation_id))
        );
    }
    assert_eq!(
        observation.payload.get("state"),
        Some(&json!(ActionState::OutcomeUnknown))
    );
    assert_eq!(observation.payload.get("output_digest"), Some(&Value::Null));
    assert!(
        observation
            .payload
            .get("managed_generation_observation")
            .is_none()
    );

    let sequence = i64::try_from(end.sequence.as_u64())?;
    let encoded: String = store.read_snapshot(|conn, _| {
        Ok(conn.query_row(
            "SELECT phase_json FROM broker_phase_records WHERE action_id=?1 AND event_sequence=?2",
            rusqlite::params![original.action_id.to_string(), sequence],
            |row| row.get(0),
        )?)
    })?;
    let stored: Value = serde_json::from_str(&encoded)?;
    let phase = stored
        .get("phase")
        .ok_or("durable generation phase missing")?;
    assert_eq!(
        phase.get("reason"),
        Some(&json!(OLLAMA_CHAT_OUTCOME_UNKNOWN))
    );
    let receipt: BrokerActionReceipt = serde_json::from_value(
        phase
            .get("receipt")
            .cloned()
            .ok_or("durable generation receipt missing")?,
    )?;
    assert_eq!(
        dispatch.payload.get("decision_ref"),
        Some(&json!(receipt.decision_ref))
    );
    Ok(receipt)
}

fn assert_probe_admission_held(store: &UnleashStore, probe: ProviderProbeId) -> TestResult {
    let snapshot = store.execution_admission_snapshot(store.global_execution_pool_id()?)?;
    assert_eq!(snapshot.pool.current_occupation, 1);
    let [active] = snapshot.active.as_slice() else {
        return Err("expected one active generation reservation".into());
    };
    assert_eq!(active.unit, AdmissionUnit::Probe(probe));
    let (state, lease, reservation, released_at): (String, String, String, Option<i64>) = store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT p.state, l.state, r.state, r.released_at_ms
                 FROM provider_probes p
                 JOIN resource_leases l ON l.owner_type='provider_probe' AND l.owner_id=p.probe_id
                 JOIN capacity_reservations r
                   ON r.owner_type='provider_probe' AND r.owner_id=p.probe_id
                 WHERE p.probe_id=?1 AND r.reservation_id=?2",
                rusqlite::params![probe.to_string(), active.reservation_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )?)
        })?;
    assert_eq!(state, "admitted");
    assert_eq!(lease, "held");
    assert_eq!(reservation, "held");
    assert_eq!(released_at, None);
    Ok(())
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

fn assert_generation_observation_event(
    store: &UnleashStore,
    start: &EventCursor,
    observed: &EventCursor,
    expected: &ManagedGenerationObservation,
) -> TestResult {
    let ReadEventsOutcome::Events { events, .. } =
        store.read_events(start.stream_id, start.sequence, 64, None)?
    else {
        return Err("generation observation event stream unavailable".into());
    };
    let mut observations = events.iter().filter(|event| {
        event.aggregate_id == expected.action_id.as_uuid() && event.event_type == "ActionObserved"
    });
    let event = observations
        .next()
        .ok_or("generation observation missing")?;
    assert!(observations.next().is_none());
    assert_eq!(event.stream_id, observed.stream_id);
    assert_eq!(event.sequence, observed.sequence);
    assert_eq!(
        event.payload.get("dispatch_id"),
        Some(&json!(expected.dispatch_id))
    );
    assert_eq!(
        event.payload.get("output_digest"),
        Some(&json!(expected.outcome_digest))
    );
    let persisted: ManagedGenerationObservation = serde_json::from_value(
        event
            .payload
            .get("managed_generation_observation")
            .cloned()
            .ok_or("native generation fact missing")?,
    )?;
    assert_eq!(&persisted, expected);
    Ok(())
}

struct GenerationDispatchExecutor {
    store: Arc<UnleashStore>,
    authorized: BrokerActionSnapshot,
    expected_transport_digest: Sha256Digest,
    calls: AtomicUsize,
    checked: tokio::sync::Notify,
}

impl ActionExecutorPort for GenerationDispatchExecutor {
    fn execute_action<'a>(
        &'a self,
        dispatch_id: DispatchId,
        intent: &'a ActionIntent,
        decision: &'a AuthorizationDecision,
        resolved_secrets: &'a [ResolvedSecret],
    ) -> BoxFuture<'a, Result<ActionExecutionResult, ActionExecutionFailure>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            assert_eq!(intent.action_id, self.authorized.action_id);
            assert_eq!(decision.evaluation_id, self.authorized.evaluation_id);
            assert!(resolved_secrets.is_empty());
            let store = Arc::clone(&self.store);
            let before = self.authorized.clone();
            let digest = self.expected_transport_digest;
            let checked = tokio::task::spawn_blocking(move || {
                assert_dispatch_marker(&store, &before, dispatch_id, digest)
            })
            .await;
            assert!(
                matches!(checked, Ok(Ok(()))),
                "the executor must see its durable dispatch marker: {checked:?}"
            );
            self.checked.notify_one();
            // End the test at executor entry, before any execution result can be observed.
            std::future::pending().await
        })
    }
}

enum FixtureGenerationOutcome {
    Observed,
    ObservedAfterPublication(Arc<AsyncMutex<GenerationStartEvents>>),
    ObservedWithCount(Arc<AtomicUsize>),
    OutcomeUnknown,
    OutcomeUnknownAfterStaging,
}

impl FixtureGenerationOutcome {
    async fn observe_live_dispatch(&self, action: &BrokerActionSnapshot, dispatch_id: DispatchId) {
        if let Self::ObservedAfterPublication(trace) = self {
            let published = trace
                .lock()
                .await
                .before_exchange(action, dispatch_id)
                .await;
            assert!(
                published.is_ok(),
                "the live subscriber must see the dispatch before the exchange: {published:?}"
            );
        }
    }
}

struct GenerationObservationExecutor {
    store: Arc<UnleashStore>,
    authorized: BrokerActionSnapshot,
    reservation_id: ReservationId,
    transport_digest: Sha256Digest,
    handoff: Arc<GenerationTransportHandoff>,
    outcome: FixtureGenerationOutcome,
    observation: Mutex<Option<OllamaChatResult>>,
}

impl ActionExecutorPort for GenerationObservationExecutor {
    fn execute_action<'a>(
        &'a self,
        dispatch_id: DispatchId,
        intent: &'a ActionIntent,
        decision: &'a AuthorizationDecision,
        resolved_secrets: &'a [ResolvedSecret],
    ) -> BoxFuture<'a, Result<ActionExecutionResult, ActionExecutionFailure>> {
        Box::pin(async move {
            if let FixtureGenerationOutcome::ObservedWithCount(calls) = &self.outcome {
                calls.fetch_add(1, Ordering::SeqCst);
            }
            assert_eq!(intent.action_id, self.authorized.action_id);
            assert_eq!(decision.evaluation_id, self.authorized.evaluation_id);
            assert!(resolved_secrets.is_empty());
            let store = Arc::clone(&self.store);
            let before = self.authorized.clone();
            let digest = self.transport_digest;
            let reservation_id = self.reservation_id;
            let checked = tokio::task::spawn_blocking(move || {
                assert_dispatch_marker(&store, &before, dispatch_id, digest)?;
                let snapshot =
                    store.execution_admission_snapshot(store.global_execution_pool_id()?)?;
                assert!(
                    snapshot
                        .active
                        .iter()
                        .any(|row| row.reservation_id == reservation_id)
                );
                Ok::<(), StoreError>(())
            })
            .await;
            assert!(
                matches!(checked, Ok(Ok(()))),
                "the memory executor must see its durable marker: {checked:?}"
            );
            let failed = |reason| ActionExecutionFailure::ConfirmedFailureNoEffect {
                dispatch_id,
                reason,
            };
            self.handoff
                .claim_dispatch(intent.action_id, dispatch_id, digest)
                .map_err(|error| failed(error.to_string()))?;
            assert!(
                self.handoff
                    .claim_dispatch(intent.action_id, dispatch_id, digest)
                    .is_err()
            );
            let unknown = || ActionExecutionFailure::OutcomeUnknown {
                dispatch_id,
                reason: OLLAMA_CHAT_OUTCOME_UNKNOWN.into(),
            };
            if matches!(self.outcome, FixtureGenerationOutcome::OutcomeUnknown) {
                return Err(unknown());
            }
            self.outcome
                .observe_live_dispatch(&self.authorized, dispatch_id)
                .await;
            let (native, outcome) = fixture_generation_observation(
                intent.action_id,
                dispatch_id,
                digest,
                self.store.config().clock.now_ms(),
            )
            .map_err(|error| failed(error.to_string()))?;
            let staged = self.handoff.persist(&native, &outcome).await;
            if matches!(
                self.outcome,
                FixtureGenerationOutcome::OutcomeUnknownAfterStaging
            ) {
                assert!(
                    staged.is_ok(),
                    "the fixture must stage its fact: {staged:?}"
                );
                return Err(unknown());
            }
            staged.map_err(|error| failed(error.to_string()))?;
            assert!(self.handoff.persist(&native, &outcome).await.is_err());
            let result = ActionExecutionResult {
                dispatch_id,
                provider_request_id: None,
                output_digest: native.outcome_digest,
                observed_at_ms: native.observed_at_ms,
            };
            let mut slot = self
                .observation
                .lock()
                .map_err(|_| failed("fixture observation lock".into()))?;
            assert!(
                slot.replace(OllamaChatResult {
                    observation: native,
                    outcome,
                })
                .is_none()
            );
            Ok(result)
        })
    }
}

fn fixture_generation_transport(
    store: Arc<UnleashStore>,
    outcome: FixtureGenerationOutcome,
) -> impl for<'a> FnOnce(
    &'a ManagedGenerationAdmission,
    BrokerDispatch<'a>,
    Arc<GenerationTransportHandoff>,
) -> BoxFuture<'a, Result<OllamaChatExecution, OllamaChatError>>
+ Send {
    move |admission, dispatch, handoff| {
        Box::pin(async move {
            let transport = admission
                .inputs
                .managed_transport
                .ok_or(OllamaChatError::InvalidRequest)?;
            let body_digest = Sha256Digest::from_bytes(&admission.inputs.body);
            assert_eq!(body_digest, admission.inputs.probe.payload_digest());
            let reader = Arc::clone(&store);
            let action = dispatch.action;
            let authorized =
                tokio::task::spawn_blocking(move || reader.inspect_broker_action(action))
                    .await
                    .map_err(|_| OllamaChatError::Unavailable)?
                    .map_err(|_| OllamaChatError::Unavailable)?
                    .ok_or(OllamaChatError::Unavailable)?;
            let executor = GenerationObservationExecutor {
                store,
                authorized,
                reservation_id: admission.commit.reservation_id,
                transport_digest: transport.request_digest,
                handoff,
                outcome,
                observation: Mutex::new(None),
            };
            let receipt = dispatch
                .broker
                .execute_authorized(
                    action,
                    dispatch.decision,
                    dispatch.fence,
                    dispatch.authority,
                    &executor,
                    dispatch.secrets,
                )
                .await;
            let result = executor
                .observation
                .into_inner()
                .map_err(|_| OllamaChatError::Unavailable)?
                .filter(|native| {
                    receipt.as_ref().is_ok_and(|receipt| {
                        receipt.state == ActionState::ObservedSuccess
                            && receipt.action_id == native.observation.action_id
                            && receipt.dispatch_id == native.observation.dispatch_id
                            && receipt.output_digest == Some(native.observation.outcome_digest)
                    })
                });
            Ok(OllamaChatExecution { receipt, result })
        })
    }
}

fn fixture_generation_observation(
    action_id: ActionId,
    dispatch_id: DispatchId,
    request_digest: Sha256Digest,
    observed_at_ms: TimestampMs,
) -> TestResult<(OllamaChatObservation, OllamaOutcome)> {
    let response = concat!(
        r#"{"model":"inert-fixture","created_at":"2026-11-20T00:00:00Z","message":{"role":"assistant","content":"ok"},"done":true,"done_reason":"stop","eval_count":1}"#,
        "\n",
    );
    let response_digest = Sha256Digest::from_bytes(response.as_bytes());
    let mut decoder = OllamaStream::new("inert-fixture", BTreeMap::new())?;
    decoder.push(response.as_bytes())?;
    let outcome = decoder.finish()?;
    let outcome_digest = canonical_sha256(&json!({
        "schema":"unleash.ollama_chat_observation.v1", "action_id":action_id,
        "dispatch_id":dispatch_id, "request_digest":request_digest,
        "response_digest":response_digest, "outcome":outcome,
    }))?;
    Ok((
        OllamaChatObservation {
            action_id,
            dispatch_id,
            request_digest,
            response_digest,
            outcome_digest,
            observed_at_ms,
        },
        outcome,
    ))
}

fn assert_dispatch_marker(
    store: &UnleashStore,
    before: &BrokerActionSnapshot,
    dispatch_id: DispatchId,
    transport_digest: Sha256Digest,
) -> Result<(), StoreError> {
    let missing =
        || StoreError::EvidenceUnavailable("managed dispatch fixture marker missing".into());
    let action = before.action_id;
    let after = store.inspect_broker_action(action)?.ok_or_else(missing)?;
    assert_eq!(after.state, ActionState::Dispatching);
    assert_eq!(after.dispatch_id, Some(dispatch_id));
    assert_eq!(after.evaluation_id, before.evaluation_id);
    assert_eq!(after.intent_digest, before.intent_digest);
    assert_eq!(after.revision, before.revision.next());
    let (markers, marker_id): (i64, Option<String>) = store.read_snapshot(|conn, _| {
        Ok(conn.query_row(
            "SELECT count(*), min(dispatch_id) FROM action_dispatches WHERE action_id=?1",
            [action.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?)
    })?;
    assert_eq!(markers, 1);
    assert_eq!(marker_id, Some(dispatch_id.to_string()));

    let start = before.last_event_cursor;
    let ReadEventsOutcome::Events { events, .. } =
        store.read_events(start.stream_id, start.sequence, 64, None)?
    else {
        return Err(missing());
    };
    let mut action_events = events
        .iter()
        .filter(|event| event.aggregate_id == action.as_uuid());
    let event = action_events.next().ok_or_else(missing)?;
    assert!(action_events.next().is_none());
    assert_eq!(event.event_type, "ActionDispatchCommitted");
    assert_eq!(event.payload.get("dispatch_id"), Some(&json!(dispatch_id)));
    let managed_binding = event
        .payload
        .get("managed_generation")
        .and_then(Value::as_object)
        .ok_or_else(missing)?;
    assert_eq!(
        managed_binding.get("transport_digest"),
        Some(&json!(transport_digest))
    );
    assert_eq!(event.stream_id, after.last_event_cursor.stream_id);
    assert_eq!(event.sequence, after.last_event_cursor.sequence);
    Ok(())
}

struct GenerationFixture {
    runtime: tokio::runtime::Runtime,
    store: Arc<UnleashStore>,
    admission: Arc<ManagedGenerationAdmission>,
    _directory: tempfile::TempDir,
}

impl GenerationFixture {
    fn admitted() -> TestResult<Self> {
        let StagedGenerationFixture {
            runtime,
            store,
            command,
            caller,
            evidence,
            _directory: directory,
            ..
        } = StagedGenerationFixture::new()?;
        let (admission, decision) = crate::execution_scheduler::schedule_managed_generation(
            &store, &command, &caller, evidence,
        )?;
        assert!(matches!(decision, unleash_scheduler::Decision::Admit(_)));
        let admission = admission.ok_or("managed generation admission missing")?;
        assert_eq!(
            admission.commit.unit,
            AdmissionUnit::Probe(ProviderProbeId::from_uuid(command.aggregate_id))
        );
        Ok(Self {
            runtime,
            store,
            admission: Arc::new(admission),
            _directory: directory,
        })
    }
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
        // The writer's synchronous calls, including Drop, must run outside Tokio.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let directory = local_test_dir("f012-generation-decision")?;
        let clock = ManualClock::new(10_000);
        let mut config = StoreConfig::new(directory.path());
        config.clock = Arc::new(clock.clone());
        let store = Arc::new(UnleashStore::open(config)?);
        let caller = CallerAuthority {
            actor_id: ActorId::new("user:generation-decision-fixture")?,
            role: CallerRole::HumanOperator,
        };
        configure_profile(&runtime, &store, &caller)?;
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
            rendezvous_dir: rendezvous_dir.clone(),
            terminal_children: Mutex::new(Vec::new()),
            terminal_host_launcher: config.terminal_host_launcher,
            broker_activity: BrokerActivity::new(),
            invocation_workers: crate::managed_workers::ManagedWorkers::default(),
            provider_service_hosts: ManagedProviderServiceHosts::new(rendezvous_dir),
            store: Arc::clone(&self.store),
            authority_generation: daemon.authority_generation,
            daemon_epoch: daemon.daemon_epoch,
            daemon_instance_id: daemon.daemon_instance_id,
            stream_id: daemon.stream_id,
            mode: Arc::new(RwLock::new(daemon.mode)),
            browser_search_paths: LocalInventorySearchPaths::default(),
            auth_verifier: config.auth_verifier,
            post_commit_hook: None,
            subscriptions: SubscriptionHub::new(config.subscriber_queue_capacity),
            last_published_seq: AsyncMutex::new(Some((cursor.stream_id, cursor.sequence.as_u64()))),
            subscriber_write_timeout: config.subscriber_write_timeout,
            in_flight_mutations: Arc::new(Semaphore::new(1)),
            conn_permits: Arc::new(Semaphore::new(1)),
            accepting: AtomicBool::new(true),
            shutdown_notify: Arc::new(Notify::new()),
            drain_started_tx,
            stop_tx,
        }))
    }
}

struct StagedGenerationFixture {
    runtime: tokio::runtime::Runtime,
    store: Arc<UnleashStore>,
    clock: ManualClock,
    command: CommandEnvelope,
    caller: CallerAuthority,
    evidence: Uuid,
    listener: ManagedProviderListener,
    _directory: tempfile::TempDir,
}

impl StagedGenerationFixture {
    fn new() -> TestResult<Self> {
        Self::stage(GenerationEnvironment::new()?)
    }

    fn stage(environment: GenerationEnvironment) -> TestResult<Self> {
        let GenerationEnvironment {
            runtime,
            store,
            clock,
            caller,
            directory,
        } = environment;
        let command = generation_command(&store, &caller)?;
        store.commit_provider_generation_preparation(&command, &caller)?;
        store
            .commit_provider_generation_authorizing(&command, &caller, |record, isolation| {
                authorizing(&store, record, isolation)
            })?
            .ok_or("fixture generation intention not committed")?;
        let listener = recorded_service(&store, &caller)?;
        let evidence = store.stage_managed_provider_generation_placement(
            &command,
            &caller,
            listener.clone(),
        )?;
        Ok(Self {
            runtime,
            store,
            clock,
            command,
            caller,
            evidence,
            listener,
            _directory: directory,
        })
    }
}

fn configure_profile(
    runtime: &tokio::runtime::Runtime,
    store: &Arc<UnleashStore>,
    caller: &CallerAuthority,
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
            "endpoint":"http://127.0.0.1:11434", "model":"inert-fixture", "locality":"local_only",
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
    // As in the Store placement fixture, journal a separate service launch with synthetic evidence.
    let id = 0xf012_0520;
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
    let proof = fixture_service_attestation(store, &context)?;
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
    let boot_identity = store.read_snapshot(|conn, _| {
        Ok(
            conn.query_row("SELECT boot_identity FROM daemon_state", [], |row| {
                row.get(0)
            })?,
        )
    })?;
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

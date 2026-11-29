//! Local ledger witness for the managed generation start job.

use super::{GenerationExchange, run_start_job};
use crate::auth::{AuthenticatedSession, Capability};
use crate::broker_activity::BrokerActivity;
use crate::ipc::DaemonRuntimeState;
use crate::subscriptions::SubscriptionHub;
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex, OnceLock, RwLock,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use tokio::sync::{Mutex as AsyncMutex, Notify, Semaphore, mpsc, watch};
use unleash_browser::LocalInventorySearchPaths;
use unleash_domain::{
    ActionState, ActorId, CommandId, DataLocality, DispatchId, MicrosAmount, ProviderProbeId,
    ReceiptId, RequestId, Revision, Sha256Digest, TimestampMs,
};
use unleash_protocol::{
    ClientKind, CommandEnvelope, EventCursor, EventEnvelope, ProtocolVersion, ProviderTestLimits,
    ProviderTestPhase, ReceiptState, canonical_sha256,
};
use unleash_store::{
    AdmissionUnit, AggregateKind, BrokerActionSnapshot, BrokerAuthorizationCause,
    BrokerAuthorizationDecision, BrokerAuthorizationOutcome, BrokerEvaluation, BrokerExecutor,
    BrokerPhase, BrokerPhaseRequest, CallerAuthority, CallerRole, CommandMutation,
    CommitCommandRequest, ExecutionPoolSettings, LocalValidationStatus, ManagedGenerationObservation,
    ManagedProviderListener, PLACEMENT_OBSERVER_PRINCIPAL, PolicyIsolationMode, PolicyScopeKind,
    ProviderProbeMandateChange, ProviderProbeMandateIssue, ProviderServiceLaunchAttestation,
    ProviderServiceLaunchFingerprint, ProviderServiceLaunchOutcome, ProviderServiceProcessIdentity,
    ReadEventsOutcome, SettingsPatch, SettingsScopeKind, StoreConfig, StoreError, UnleashStore,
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
    assert!(run_start_job_with_fixture(&fixture, &state, &replay, listener, &calls)?.is_none());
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
    let probe = ProviderProbeId::from_uuid(command.aggregate_id);
    let transport =
        fixture_generation_transport(Arc::clone(&fixture.store), probe, Arc::clone(calls));
    let staged = Arc::new(OnceLock::new());
    let placement = Arc::clone(&staged);
    fixture.runtime.block_on(run_start_job(
        state,
        command,
        &fixture.caller,
        &activity,
        Some(Box::new(move |store, command, caller| {
            if store.read_waiting_managed_generation(command, caller)?.is_none() {
                return Ok(None);
            }
            let listener = ManagedProviderListener {
                observed_at: store.config().clock.now_ms(),
                ..listener
            };
            let evidence =
                store.stage_managed_provider_generation_placement(command, caller, listener)?;
            assert!(
                store.read_waiting_managed_generation(command, caller)?.is_none(),
                "the probe must have its proof before the placement adapter returns"
            );
            assert!(placement.set(evidence).is_ok());
            Ok(Some((evidence, transport)))
        })),
    ))?;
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
    assert_eq!(observed.payload.get("output_digest"), Some(&json!(native.outcome_digest)));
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

fn fixture_generation_transport(
    store: Arc<UnleashStore>,
    probe: ProviderProbeId,
    calls: Arc<AtomicUsize>,
) -> GenerationExchange {
    Box::new(move |permit| {
        let action_id = permit.commit().action_id;
        let dispatch_id = permit.dispatch_id();
        let request_digest = permit.transport_digest();
        let cursor = permit.commit().event_cursor;
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            let writer_store = Arc::clone(&store);
            let retained = tokio::task::spawn_blocking(move || {
                let action = writer_store
                    .inspect_broker_action(action_id)?
                    .ok_or_else(|| StoreError::EvidenceUnavailable("fixture dispatch missing".into()))?;
                assert_eq!(action.state, ActionState::Dispatching);
                assert_eq!(action.dispatch_id, Some(dispatch_id));
                assert_eq!(action.last_event_cursor, cursor);
                let pool =
                    writer_store.execution_admission_snapshot(writer_store.global_execution_pool_id()?)?;
                assert!(
                    pool.active
                        .iter()
                        .any(|row| row.unit == AdmissionUnit::Probe(probe))
                );
                Ok::<(), StoreError>(())
            })
            .await;
            assert!(matches!(retained, Ok(Ok(()))), "fixture marker not retained: {retained:?}");
            Ok(ManagedGenerationObservation {
                schema_version: 1,
                action_id,
                dispatch_id,
                request_digest,
                response_digest: Sha256Digest::from_bytes(b"synthetic generation response"),
                outcome_digest: Sha256Digest::from_bytes(b"synthetic generation outcome"),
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
            rendezvous_dir,
            terminal_children: Mutex::new(Vec::new()),
            terminal_host_launcher: config.terminal_host_launcher,
            broker_activity: BrokerActivity::new(),
            invocation_workers: crate::managed_workers::ManagedWorkers::default(),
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

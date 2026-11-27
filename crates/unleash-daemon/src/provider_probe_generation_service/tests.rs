//! Managed generation decision on a local `SQLite` ledger (REQ-MODEL-013/015).

use super::{authorizing, decision::authorize_admitted_generation};
use crate::auth::{AuthenticatedSession, Capability};
use serde_json::{Value, json};
use std::sync::Arc;
use unleash_domain::{
    ActionState, ActorId, CommandId, DataLocality, DispatchId, MicrosAmount, ProviderProbeId,
    ReceiptId, RequestId, Revision, Sha256Digest, TimestampMs,
};
use unleash_protocol::{
    ClientKind, CommandEnvelope, ProtocolVersion, ProviderTestLimits, ProviderTestPhase,
    ReceiptState, canonical_sha256,
};
use unleash_store::{
    AdmissionUnit, AggregateKind, BrokerAuthorizationCause, BrokerAuthorizationDecision,
    BrokerAuthorizationOutcome, BrokerEvaluation, BrokerExecutor, BrokerPhase, BrokerPhaseRequest,
    CallerAuthority, CallerRole, CommandMutation, CommitCommandRequest, ExecutionPoolSettings,
    ManagedProviderListener, PLACEMENT_OBSERVER_PRINCIPAL, PolicyIsolationMode, PolicyScopeKind,
    ProviderProbeMandateChange, ProviderProbeMandateIssue, ProviderServiceLaunchAttestation,
    ProviderServiceLaunchFingerprint, ProviderServiceLaunchOutcome, ProviderServiceProcessIdentity,
    ReadEventsOutcome, SettingsPatch, SettingsScopeKind, StoreConfig, StoreError, UnleashStore,
};
use unleash_testkit::{ManualClock, local_test_dir};
use uuid::Uuid;

const PROFILE_ID: Uuid = Uuid::from_u128(0xf012_0519);

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

#[test]
fn t_f012_015_admitted_generation_authorizes_the_original_sqlite_evaluation() -> TestResult {
    // The writer's synchronous calls, including Drop, must run outside Tokio.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let directory = local_test_dir("f012-generation-decision")?;
    let mut config = StoreConfig::new(directory.path());
    config.clock = Arc::new(ManualClock::new(10_000));
    let store = Arc::new(UnleashStore::open(config)?);
    let caller = CallerAuthority {
        actor_id: ActorId::new("user:generation-decision-fixture")?,
        role: CallerRole::HumanOperator,
    };
    configure_profile(&runtime, &store, &caller)?;
    let command = prepare_generation(&store, &caller)?;
    let listener = recorded_service(&store, &caller)?;
    let evidence = store.stage_managed_provider_generation_placement(&command, &caller, listener)?;
    let (admission, decision) =
        crate::execution_scheduler::schedule_managed_generation(&store, &command, &caller, evidence)?;
    assert!(matches!(decision, unleash_scheduler::Decision::Admit(_)));
    let admission = admission.ok_or("managed generation admission missing")?;
    assert_eq!(
        admission.commit.unit,
        AdmissionUnit::Probe(ProviderProbeId::from_uuid(command.aggregate_id))
    );
    let action = admission.inputs.probe.context.action_id;
    let before = store
        .inspect_broker_action(action)?
        .ok_or("durable generation intention missing")?;
    assert_eq!(before.state, ActionState::Authorizing);
    assert!(before.dispatch_id.is_none());

    runtime.block_on(authorize_admitted_generation(&store, &Arc::new(admission)))?;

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

fn prepare_generation(store: &UnleashStore, caller: &CallerAuthority) -> TestResult<CommandEnvelope> {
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
    let command = envelope(
        store,
        caller,
        23,
        Uuid::from_u128(23),
        "TestProviderProfile",
        json!({
            "profile_id":PROFILE_ID,"profile_version":1,"phase":"generation_probe",
            "locality":"local_only","capability_set":["text"],"limits":limits,"mandate_ref":mandate,
        }),
    )?;
    store.commit_provider_generation_preparation(&command, caller)?;
    store
        .commit_provider_generation_authorizing(&command, caller, |record, isolation| {
            authorizing(store, record, isolation)
        })?
        .ok_or("fixture generation intention not committed")?;
    Ok(command)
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
    let commit =
        store.commit_provider_service_launch_broker_phase(&command, caller, authorization.clone())?;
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
    let proof = ProviderServiceLaunchAttestation {
        context_digest: canonical_sha256(&context)?,
        environment_digest: context.plan.environment_digest,
        confinement_digest: context.plan.confinement_digest,
        host,
        child: child.clone(),
    };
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

// SPDX-License-Identifier: Apache-2.0
//! Shared synthetic `SQLite` fixtures for managed generation.
//! Includée par `#[path]` à plusieurs profondeurs de module et dans deux crates :
//! ses éléments sont `pub(crate)` dans chaque cible de test qui les compile.

use super::fixture_store;
use fixture_store::{
    AdmissionDecision, AdmissionUnit, AggregateKind, BrokerCause, BrokerEvaluation, BrokerIntent,
    BrokerPhase, BrokerPhaseRequest, CallerAuthority, CallerRole, CommandMutation,
    CommitCommandRequest, ExecutionPoolSettings, ManagedGenerationAdmission, PolicyIsolationMode,
    PrepareObjectRequest, PreparedProviderProbe, ProviderProfileConfiguration,
    ProviderProfilePreparation, PublishObjectReferenceRequest, SettingsPatch, SettingsScopeKind,
    StoreConfig, StoreError, UnleashStore, objects::PublishedObjectReference,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use unleash_domain::{
    ActionOrigin, ActorId, AuthorizationEvaluationId, CommandId, DataLocality, Fence, LineageFence,
    MicrosAmount, PoolId, ProjectId, ProviderProbeId, ReconcileStrategy, RequestId, Revision,
    Sha256Digest,
};
use unleash_protocol::{
    CommandEnvelope, ProtocolVersion, ProviderDialectKind, ProviderTestLimits, ProviderTestPhase,
    ReceiptState, SetProviderProfilePayload, TestProviderProfilePayload, canonical_sha256,
    canonicalize_to_vec,
};
use unleash_testkit::{ManualClock, local_test_dir};
use uuid::Uuid;

pub(crate) const PROFILE: Uuid = Uuid::from_u128(0xf012);
pub(crate) const OBSERVER: &str = "system:provider-generation-placement";

pub(crate) fn publish(store: &UnleashStore, value: &impl serde::Serialize) -> Sha256Digest {
    let bytes = canonicalize_to_vec(value).unwrap();
    let hash = Sha256Digest::from_bytes(&bytes);
    let handle = store
        .prepare_object(PrepareObjectRequest {
            object_hash: hash,
            byte_length: bytes.len() as u64,
            media_type: "application/json".to_owned(),
            owner_kind: "f012_fixture".to_owned(),
            owner_id: hash.to_string(),
        })
        .unwrap();
    store.write_prepared_object_bytes(&handle, &bytes).unwrap();
    store
        .publish_object_reference(PublishObjectReferenceRequest {
            pin_id: handle.pin_id,
            object_hash: hash,
            object_generation: handle.object_generation,
            owner_kind: "f012_fixture".to_owned(),
            owner_id: hash.to_string(),
            source_field: "content".to_owned(),
        })
        .unwrap();
    hash
}

pub(crate) fn actor() -> ActorId {
    ActorId::new("user:profile").unwrap()
}

fn payload(model: &str) -> SetProviderProfilePayload {
    serde_json::from_value(json!({"provider_kind":"lmstudio","dialect":{"kind":"openai_chat_completions","version":1},"endpoint":"http://127.0.0.1:1234/v1","model":model,"locality":"local_only","server_management":"user_managed","auth":{"kind":"none"},"limits":{"max_inflight":1,"connect_timeout_ms":2000,"queue_timeout_ms":1000,"load_timeout_ms":180_000,"first_token_timeout_ms":60_000,"generation_timeout_ms":300_000},"declared_capabilities":["text"],"pricing":{"kind":"none_local"}})).unwrap()
}

pub(crate) fn prepare(
    store: &UnleashStore,
    version: u64,
    project: Option<ProjectId>,
    model: &str,
) -> ProviderProfilePreparation {
    let configuration = ProviderProfileConfiguration {
        schema_version: 1,
        profile_id: PROFILE,
        profile_version: version,
        project_id: project,
        payload: payload(model),
        secret_binding: None,
        catalog_binding: None,
    };
    let content_object_hash = publish(store, &configuration);
    ProviderProfilePreparation {
        configuration,
        content_object_hash,
    }
}

pub(crate) fn request(
    store: &UnleashStore,
    preparation: ProviderProfilePreparation,
    id: u128,
) -> CommitCommandRequest {
    profile_request(
        store,
        preparation,
        CallerAuthority {
            actor_id: actor(),
            role: CallerRole::HumanOperator,
        },
        id,
    )
}

pub(crate) fn profile_request(
    store: &UnleashStore,
    preparation: ProviderProfilePreparation,
    caller: CallerAuthority,
    id: u128,
) -> CommitCommandRequest {
    let doc = &preparation.configuration;
    CommitCommandRequest {
        actor_id: caller.actor_id.clone(),
        envelope: CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(id),
            command_id: CommandId::from_u128(id),
            authority_generation: store.active_authority_generation().unwrap(),
            actor_ref: Some(caller.actor_id.to_string()),
            project_id: doc.project_id,
            aggregate_id: doc.profile_id,
            expected_revision: Revision::new(doc.profile_version - 1),
            command_type: "SetProviderProfile".to_owned(),
            payload: serde_json::to_value(&doc.payload)
                .unwrap()
                .as_object()
                .unwrap()
                .clone(),
        },
        target_aggregate: AggregateKind::ProviderProfile,
        operation_id: None,
        receipt_state: ReceiptState::Completed,
        result_ref: None,
        retention_days_override: None,
        fence_assertion: None,
        mutation: CommandMutation::SetProviderProfile {
            caller,
            preparation: Box::new(preparation),
        },
        events: vec![],
        capacity_reservations: vec![],
        budget_reservations: vec![],
    }
}

pub(crate) fn generation_envelope(
    store: &UnleashStore,
    caller: &CallerAuthority,
    probe: ProviderProbeId,
    project: Option<ProjectId>,
    payload: &TestProviderProfilePayload,
) -> CommandEnvelope {
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_uuid(probe.as_uuid()),
        command_id: CommandId::from_uuid(probe.as_uuid()),
        authority_generation: store.active_authority_generation().unwrap(),
        actor_ref: Some(caller.actor_id.to_string()),
        project_id: project,
        aggregate_id: probe.as_uuid(),
        expected_revision: Revision::INITIAL,
        command_type: "TestProviderProfile".to_owned(),
        payload: serde_json::to_value(payload)
            .unwrap()
            .as_object()
            .unwrap()
            .clone(),
    }
}

pub(crate) fn probe_command(
    store: &UnleashStore,
    reference: &str,
    requested_id: &str,
    model: &str,
    id: u128,
) -> CommitCommandRequest {
    let hash = publish(
        store,
        &json!({"schema_version":1,"fixture":"synthetic-sqlite-profile-test","tested":[],"unknown":["text"]}),
    );
    let preparation = fixture_store::ProviderProbePreparation {
        requested_profile_id: requested_id.to_owned(),
        requested_profile_version: 1,
        profile_version_ref: reference.to_owned(),
        resolved_model_id: model.to_owned(),
        capability_set: vec!["text".to_owned()],
        capability_snapshot_hash: hash,
        fixture_id: "profile-version-fixture".to_owned(),
        fixture_digest: hash,
        payload_manifest_hash: hash,
        model_policy_hash: hash,
        data_policy_hash: hash,
        model_policy: unleash_domain::ModelPolicy::AllowedBounded,
        locality: unleash_domain::DataLocality::LocalOnly,
        mandate_ref: "synthetic-profile-bench".to_owned(),
        source_run_id: None,
        secret_refs: vec![],
        limits: fixture_store::ProbeGenerationLimits {
            timeout_ms: 1000,
            max_calls: 1,
            max_output_tokens: 1,
            max_cost_usd_micros: unleash_domain::MicrosAmount::ZERO,
        },
    };
    let mut command = request(store, prepare(store, 1, None, "unused"), id);
    "TestProviderProfile".clone_into(&mut command.envelope.command_type);
    command.envelope.aggregate_id = Uuid::from_u128(id);
    command.target_aggregate = AggregateKind::ProviderProbe;
    command.envelope.payload.clone_from(json!({"profile_id":requested_id,"profile_version":1,"phase":"generation_probe","capability_set":preparation.capability_set,"limits":preparation.limits,"locality":preparation.locality,"mandate_ref":preparation.mandate_ref}).as_object().unwrap());
    command.mutation = CommandMutation::PrepareProviderProbe {
        probe_id: unleash_domain::ProviderProbeId::from_u128(id),
        caller: CallerAuthority {
            actor_id: actor(),
            role: CallerRole::HumanOperator,
        },
        preparation,
    };
    command
}

pub(crate) fn generation_permission(
    store: &UnleashStore,
    caller: &CallerAuthority,
) -> unleash_domain::ReceiptId {
    use fixture_store::{ProviderProbeMandateChange, ProviderProbeMandateIssue};
    use unleash_domain::{DataLocality, MicrosAmount, TimestampMs};
    use unleash_protocol::{ProviderTestLimits, ProviderTestPhase};
    let grant = ProviderProbeMandateChange::Issue(ProviderProbeMandateIssue {
        principal_id: ActorId::new("profile-user").unwrap(),
        profile_id: PROFILE,
        profile_version: 1,
        phase: ProviderTestPhase::GenerationProbe,
        locality: DataLocality::LocalOnly,
        capability_set: vec!["text".to_owned()],
        limits: ProviderTestLimits::new(1000, 1, 1, MicrosAmount::ZERO),
        expires_at_ms: TimestampMs::new(store.config().clock.now_ms().as_i64() + 30_000),
    });
    generation_policy(store, caller, grant, 604, Revision::INITIAL)
}

pub(crate) fn generation_policy(
    store: &UnleashStore,
    caller: &CallerAuthority,
    grant: fixture_store::ProviderProbeMandateChange,
    id: u128,
    expected: Revision,
) -> unleash_domain::ReceiptId {
    scoped_generation_policy(store, caller, None, grant, id, expected)
}

pub(crate) fn scoped_generation_policy(
    store: &UnleashStore,
    caller: &CallerAuthority,
    project: Option<ProjectId>,
    grant: fixture_store::ProviderProbeMandateChange,
    id: u128,
    expected: Revision,
) -> unleash_domain::ReceiptId {
    use fixture_store::{PolicyIsolationMode, PolicyScopeKind};
    let authority = store.active_authority_generation().unwrap();
    let (scope_kind, scope_id, aggregate) = match project {
        Some(project) => (
            PolicyScopeKind::Project,
            project.to_string(),
            project.as_uuid(),
        ),
        None => (
            PolicyScopeKind::Global,
            "global".to_owned(),
            authority.as_uuid(),
        ),
    };
    store
        .commit_command(CommitCommandRequest {
            actor_id: caller.actor_id.clone(),
            envelope: CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(id),
                command_id: CommandId::from_u128(id),
                authority_generation: authority,
                actor_ref: Some(caller.actor_id.to_string()),
                project_id: project,
                aggregate_id: aggregate,
                expected_revision: expected,
                command_type: "SetPolicy".to_owned(),
                payload:
                    json!({"scope_kind":scope_kind.as_str(),"scope_id":scope_id,"isolation_mode":"standard",
                "policy_version":"generation-profile-test","reason":"synthetic profile permission",
                "provider_probe_mandate":grant})
                    .as_object()
                    .unwrap()
                    .clone(),
            },
            target_aggregate: AggregateKind::SecurityPolicy,
            operation_id: None,
            receipt_state: ReceiptState::Completed,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::SetPolicyWithProviderProbeMandate {
                scope_kind,
                scope_id,
                isolation_mode: PolicyIsolationMode::Standard,
                policy_version: "generation-profile-test".to_owned(),
                reason: "synthetic profile permission".to_owned(),
                caller: caller.clone(),
                mandate: grant,
            },
            events: vec![],
            capacity_reservations: vec![],
            budget_reservations: vec![],
        })
        .unwrap()
        .receipt()
        .receipt_id
}

pub(crate) fn initialize_pool(store: &UnleashStore, caller: &CallerAuthority) -> PoolId {
    let execution_pool = ExecutionPoolSettings::default();
    let authority = store.active_authority_generation().unwrap();
    store.commit_command(CommitCommandRequest {
        actor_id: caller.actor_id.clone(),
        envelope: CommandEnvelope {
            protocol_version: ProtocolVersion, request_id: RequestId::from_u128(660),
            command_id: CommandId::from_u128(660), authority_generation: authority,
            actor_ref: Some(caller.actor_id.to_string()), project_id: None,
            aggregate_id: authority.as_uuid(), expected_revision: Revision::INITIAL,
            command_type: "SetSettings".to_owned(),
            payload: json!({"scope_kind":"user","scope_id":"default","patch":{"execution_pool":execution_pool}})
                .as_object().unwrap().clone(),
        },
        target_aggregate: AggregateKind::Settings,
        operation_id: None,
        receipt_state: ReceiptState::Completed,
        result_ref: None,
        retention_days_override: None,
        fence_assertion: None,
        mutation: CommandMutation::SetSettings {
            scope_kind: SettingsScopeKind::User, scope_id: "default".to_owned(), caller: caller.clone(),
            patch: SettingsPatch {
                execution_pool: Some(execution_pool), retention_policy: None, confirm_retention_shortening: false,
                analyzer_paths: None, extra_typed: Some(serde_json::Map::new()),
            },
        },
        events: vec![], capacity_reservations: vec![], budget_reservations: vec![],
    }).unwrap();
    store.global_execution_pool_id().unwrap()
}

pub(crate) fn first_phase(
    record: &PreparedProviderProbe,
    isolation: PolicyIsolationMode,
) -> Result<BrokerPhaseRequest, StoreError> {
    let c = &record.context;
    let fence = LineageFence::new(c.authority_generation, c.daemon_epoch, Fence::ZERO);
    let manifest = json!({
        "action_id":c.action_id,"subject":{"kind":"control_plane","principal_id":c.principal_id,
            "cause_ref":format!("receipt:{}",c.command_receipt_id),"invocation_id":null,"attempt_id":null,
            "replay_worker_id":null,"agent_id":null,"mission_id":null,"role_version":null},
        "project_id":c.project_id,"verb":"model.provider_probe","resource_refs":record.resource_refs(),
        "payload_digest":record.payload_digest(),"reconcile_strategy":"observe_then_decide","effects_class":"model_dispatch",
        "scope_revision":c.scope_revision,"policy_revision":c.policy_revision,"lineage_fence":fence,
        "action_deadline":c.deadline,"isolation_requirements":{"mode":isolation.as_str(),"require_process_confinement":false,"required_capabilities":[]},
        // REQ-MODEL-015 REQ-SEC-003 : une sonde distante porte la seule référence opaque de son profil.
        "secret_refs":c.preparation.secret_refs,"provenance":{"origin":"engine_internal"},
    }).as_object().unwrap().clone();
    Ok(BrokerPhaseRequest {
        authority_generation: c.authority_generation,
        expected_revision: Revision::INITIAL,
        evaluation: BrokerEvaluation {
            evaluation_id: AuthorizationEvaluationId::from_uuid(c.action_id.as_uuid()),
            previous_evaluation_id: None,
        },
        phase: BrokerPhase::Authorizing {
            intent: BrokerIntent {
                action_id: c.action_id,
                origin: ActionOrigin::ControlPlane {
                    control_principal_id: c.principal_id.clone(),
                },
                principal_id: c.principal_id.clone(),
                cause: BrokerCause::CommandReceipt {
                    receipt_id: c.command_receipt_id,
                },
                project_id: c.project_id,
                payload_digest: record.payload_digest(),
                scope_revision: c.scope_revision,
                policy_revision: c.policy_revision,
                lineage_fence: fence,
                action_deadline: c.deadline,
                reconcile_strategy: ReconcileStrategy::ObserveThenDecide,
                intent_digest: canonical_sha256(&manifest)?,
                manifest,
            },
        },
    })
}

pub(crate) fn setup(
    dialect: ProviderDialectKind,
) -> (
    UnleashStore,
    impl std::fmt::Debug,
    Arc<ManualClock>,
    CallerAuthority,
    PoolId,
    unleash_domain::ReceiptId,
) {
    setup_with(dialect, |_| {})
}

pub(crate) fn setup_with(
    dialect: ProviderDialectKind,
    adapt: impl FnOnce(&mut StoreConfig),
) -> (
    UnleashStore,
    impl std::fmt::Debug,
    Arc<ManualClock>,
    CallerAuthority,
    PoolId,
    unleash_domain::ReceiptId,
) {
    let directory = local_test_dir("f012-generation-placement").unwrap();
    let clock = Arc::new(ManualClock::new(10_000));
    let mut config = StoreConfig::new(directory.path());
    config.clock = clock.clone();
    adapt(&mut config);
    let store = UnleashStore::open(config).unwrap();
    store
        .register_principal("profile-user", "user", "user:profile")
        .unwrap();
    let caller = CallerAuthority {
        actor_id: actor(),
        role: CallerRole::HumanOperator,
    };
    let pool = initialize_pool(&store, &caller);
    let profile = managed_profile(&store, PROFILE, None, dialect);
    store.commit_command(request(&store, profile, 662)).unwrap();
    let mandate = generation_permission(&store, &caller);
    (store, directory, clock, caller, pool, mandate)
}

pub(crate) fn managed_profile(
    store: &UnleashStore,
    profile_id: Uuid,
    project: Option<ProjectId>,
    dialect: ProviderDialectKind,
) -> ProviderProfilePreparation {
    let mut payload = serde_json::to_value(payload("exact-model")).unwrap();
    if dialect == ProviderDialectKind::OllamaChat {
        *payload.get_mut("provider_kind").unwrap() = json!("ollama");
        *payload.get_mut("dialect").unwrap() = json!({"kind":"ollama_chat","version":1});
        *payload.get_mut("endpoint").unwrap() = json!("http://127.0.0.1:11434/api/chat");
    }
    *payload.get_mut("server_management").unwrap() = json!("unleash_managed");
    *payload
        .get_mut("limits")
        .unwrap()
        .get_mut("max_inflight")
        .unwrap() = json!(3);
    let configuration = ProviderProfileConfiguration {
        schema_version: 1,
        profile_id,
        profile_version: 1,
        project_id: project,
        payload: serde_json::from_value(payload).unwrap(),
        secret_binding: None,
        catalog_binding: None,
    };
    let content_object_hash = publish(store, &configuration);
    ProviderProfilePreparation {
        configuration,
        content_object_hash,
    }
}

pub(crate) fn prepare_probe(
    store: &UnleashStore,
    caller: &CallerAuthority,
    mandate: unleash_domain::ReceiptId,
    id: u128,
) -> (CommandEnvelope, PreparedProviderProbe) {
    let probe = ProviderProbeId::from_u128(id);
    let envelope = local_generation_envelope(store, caller, probe, mandate);
    store
        .commit_provider_generation_preparation(&envelope, caller)
        .unwrap();
    store
        .commit_provider_generation_authorizing(&envelope, caller, first_phase)
        .unwrap()
        .unwrap();
    let record = store.inspect_provider_probe(probe).unwrap().unwrap();
    (envelope, record)
}

pub(crate) fn local_generation_envelope(
    store: &UnleashStore,
    caller: &CallerAuthority,
    probe: ProviderProbeId,
    mandate: unleash_domain::ReceiptId,
) -> CommandEnvelope {
    let payload = TestProviderProfilePayload::try_new(
        PROFILE.to_string(),
        1,
        ProviderTestPhase::GenerationProbe,
        vec!["text".to_owned()],
        ProviderTestLimits::new(1000, 1, 1, MicrosAmount::ZERO),
        DataLocality::LocalOnly,
        mandate.to_string(),
    )
    .unwrap();
    generation_envelope(store, caller, probe, None, &payload)
}

pub(crate) fn generation_placement_observation(
    store: &UnleashStore,
    record: &PreparedProviderProbe,
) -> Value {
    let c = &record.context;
    let profile = store
        .resolve_provider_profile_snapshot(
            c.preparation.requested_profile_id.parse().unwrap(),
            c.preparation.requested_profile_version,
        )
        .unwrap()
        .value
        .unwrap();
    let boot: String = store
        .read_snapshot(|conn, _| {
            Ok(
                conn.query_row("SELECT boot_identity FROM daemon_state", [], |row| {
                    row.get(0)
                })?,
            )
        })
        .unwrap();
    json!({
        "schema_version":1,"method":"managed_process_no_egress",
        "probe_id":c.probe_id,"action_id":c.action_id,"context_digest":record.context_digest,
        "request_manifest_hash":canonical_sha256(&record.request_manifest().unwrap()).unwrap(),
        "profile_configuration_digest":profile.configuration_digest,"model_id":c.preparation.resolved_model_id,
        "destination":profile.configuration.payload.endpoint(),
        "server":{"boot_identity":boot,"process_id":771,"process_start_identity":"synthetic-identity",
            "build_digest":Sha256Digest::from_bytes(b"synthetic build"),
            "confinement_digest":Sha256Digest::from_bytes(b"synthetic confinement")},
        "observed_at_ms":store.config().clock.now_ms(),"valid_until_ms":c.deadline,
    })
}

pub(crate) fn publish_generation_placement(
    store: &UnleashStore,
    fact: &Value,
) -> PublishedObjectReference {
    let bytes = canonicalize_to_vec(fact).unwrap();
    let hash = Sha256Digest::from_bytes(&bytes);
    let owner = store.config().id_generator.new_uuid().to_string();
    let prepared = store
        .prepare_object(PrepareObjectRequest {
            object_hash: hash,
            byte_length: u64::try_from(bytes.len()).unwrap(),
            media_type: "application/json".to_owned(),
            owner_kind: "provider_generation_placement_preparation".to_owned(),
            owner_id: owner.clone(),
        })
        .unwrap();
    store
        .write_prepared_object_bytes(&prepared, &bytes)
        .unwrap();
    store
        .publish_owned_object_reference(PublishObjectReferenceRequest {
            pin_id: prepared.pin_id,
            object_hash: hash,
            object_generation: prepared.object_generation,
            owner_kind: "provider_generation_placement_preparation".to_owned(),
            owner_id: owner,
            source_field: "placement".to_owned(),
        })
        .unwrap()
}

pub(crate) fn admit(unit: AdmissionUnit) -> AdmissionDecision {
    AdmissionDecision::Admit {
        unit,
        deficit_deltas: BTreeMap::from([(None, 0)]),
        consecutive_controls: 0,
        budgets: vec![],
    }
}

pub(crate) fn recorded_service(
    store: &UnleashStore,
    caller: &CallerAuthority,
    template: &CommandEnvelope,
) -> Result<fixture_store::ManagedProviderListener, Box<dyn std::error::Error>> {
    use fixture_store::{
        BrokerAuthorizationCause, BrokerAuthorizationDecision, BrokerAuthorizationOutcome,
        BrokerExecutor, ProviderServiceLaunchFingerprint, ProviderServiceLaunchOutcome,
    };
    let id = 0xf012_0620;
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
        "deadline":store.config().clock.now_ms().as_i64()+60_000,
    }))?;
    store.prepare_provider_service_launch(caller.clone(), command.clone())?;
    let context = store.read_provider_service_launch_for_authorization(&command, caller)?;
    store.commit_provider_service_launch_authorizing(&command, caller)?;
    let current = store
        .inspect_broker_action(context.action_id)?
        .ok_or("missing launch action")?;
    let intent = context.broker_intent()?;
    let evaluation = BrokerEvaluation {
        evaluation_id: current.evaluation_id,
        previous_evaluation_id: None,
    };
    let decision = BrokerAuthorizationDecision {
        action_id: context.action_id,
        evaluation_id: evaluation.evaluation_id,
        source_evaluation_id: None,
        decision_ref: "placement-fixture-allow".into(),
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
    let proof = fixture_service_attestation(store, &context)?;
    let child = proof.child.clone();
    store.commit_provider_service_launch_observation(
        context.launch_id,
        dispatch_id,
        ProviderServiceLaunchOutcome::Attested(Box::new(proof)),
    )?;
    Ok(fixture_store::ManagedProviderListener {
        dispatch_id,
        child,
        endpoint: "127.0.0.1:11434".parse()?,
        observed_at: store.config().clock.now_ms(),
    })
}

pub(crate) fn fixture_service_attestation(
    store: &UnleashStore,
    context: &fixture_store::ProviderServiceLaunchContext,
) -> Result<fixture_store::ProviderServiceLaunchAttestation, StoreError> {
    use fixture_store::{ProviderServiceLaunchAttestation, ProviderServiceProcessIdentity};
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
        start_identity: "inert-fixture-host".into(),
    };
    let child = ProviderServiceProcessIdentity {
        pid: 20,
        start_identity: "inert-fixture-child".into(),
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

pub(crate) fn authorize_generation_dispatch(
    store: &UnleashStore,
    probe: &PreparedProviderProbe,
) -> Result<BrokerPhaseRequest, Box<dyn std::error::Error>> {
    use fixture_store::{
        BrokerAuthorizationCause, BrokerAuthorizationDecision, BrokerAuthorizationOutcome,
        BrokerExecutor,
    };
    let context = &probe.context;
    let current = store
        .inspect_broker_action(context.action_id)?
        .ok_or("missing probe action")?;
    let evaluation = BrokerEvaluation {
        evaluation_id: current.evaluation_id,
        previous_evaluation_id: None,
    };
    let decision = BrokerAuthorizationDecision {
        action_id: context.action_id,
        evaluation_id: current.evaluation_id,
        source_evaluation_id: None,
        decision_ref: "generation-transport-fixture".into(),
        policy_revision: context.policy_revision,
        scope_revision: context.scope_revision,
        payload_digest: probe.payload_digest(),
        expiry: Some(context.deadline),
        applied_obligations: vec![],
        fallback_policy_ref: None,
        from_cache: false,
        executor: BrokerExecutor::Unleash,
    };
    let authorization = BrokerPhaseRequest {
        authority_generation: context.authority_generation,
        expected_revision: current.revision,
        evaluation,
        phase: BrokerPhase::Authorization {
            action_id: context.action_id,
            intent_digest: current.intent_digest,
            outcome: BrokerAuthorizationOutcome::Authorized {
                decision: decision.clone(),
            },
            cause: BrokerAuthorizationCause::Evaluation,
        },
    };
    store.commit_broker_phase(authorization.clone())?;
    Ok(BrokerPhaseRequest {
        expected_revision: Revision::new(2),
        phase: BrokerPhase::Dispatch {
            action_id: context.action_id,
            intent_digest: current.intent_digest,
            decision,
            dispatch_id: unleash_domain::DispatchId::from_u128(0xf012_0680),
            fence: current.fence,
        },
        ..authorization
    })
}

pub(crate) fn admit_generation_fixture(
    store: &UnleashStore,
    caller: &CallerAuthority,
    mandate: unleash_domain::ReceiptId,
) -> Result<(CommandEnvelope, ManagedGenerationAdmission), Box<dyn std::error::Error>> {
    store.register_principal(OBSERVER, "system", OBSERVER)?;
    let (command, _) = prepare_probe(store, caller, mandate, 0xf012_0670);
    let listener = recorded_service(store, caller, &command)?;
    let evidence = store.stage_managed_provider_generation_placement(&command, caller, listener)?;
    let (handoff, ()) =
        store.admit_staged_managed_generation(&command, caller, evidence, |_, unit| {
            Ok((admit(unit), ()))
        })?;
    let handoff = handoff.ok_or("fixture admission missing")?;
    Ok((command, handoff))
}

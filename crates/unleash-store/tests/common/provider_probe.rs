//! Internal synthetic `SQLite` bench; no network and no claimed runtime qualification.

use serde_json::{Value, json};
use unleash_domain::{
    ActionOrigin, ActorId, AuthorizationEvaluationId, DataLocality, Fence, LineageFence,
    MicrosAmount, ProjectId, ProviderProbeId, Revision, Sha256Digest, TimestampMs,
};
use unleash_protocol::{
    ProviderDialectKind, ProviderTestLimits, ProviderTestPhase, TestProviderProfilePayload,
    canonical_sha256, canonicalize_to_vec,
};
use unleash_store as fixture_store;
use unleash_store::{
    BrokerCause, BrokerEvaluation, BrokerIntent, BrokerPhase, BrokerPhaseRequest,
    CallerAuthority, CallerRole, PROVIDER_PROBE_VERB, PrepareObjectRequest, PreparedProviderProbe,
    ProviderProbeMandateChange, ProviderProbeMandateIssue, PublishObjectReferenceRequest,
    UnleashStore,
};
use uuid::Uuid;

#[allow(dead_code, reason = "Shared with the focused generation tests")]
#[path = "../support/provider_probe_generation_fixture.rs"]
mod generation;

pub(super) const PROBE_NUMBERS: [u128; 2] = [5, 6];
const PROFILE: Uuid = Uuid::from_u128(0xf012_ad01);
const PRINCIPAL: &str = "admission-bench";
const TIMEOUT_MS: u64 = 60_000;

pub(super) fn publish(store: &UnleashStore, document: &Value) -> Sha256Digest {
    let bytes = canonicalize_to_vec(document).unwrap();
    let hash = Sha256Digest::from_bytes(&bytes);
    let handle = store
        .prepare_object(PrepareObjectRequest {
            object_hash: hash,
            byte_length: bytes.len() as u64,
            media_type: "application/json".to_owned(),
            owner_kind: "probe_fixture".to_owned(),
            owner_id: "installed-probe-fixture@1".to_owned(),
        })
        .unwrap();
    store.write_prepared_object_bytes(&handle, &bytes).unwrap();
    store
        .publish_object_reference(PublishObjectReferenceRequest {
            pin_id: handle.pin_id,
            object_hash: hash,
            object_generation: handle.object_generation,
            owner_kind: "probe_fixture".to_owned(),
            owner_id: "installed-probe-fixture@1".to_owned(),
            source_field: "content".to_owned(),
        })
        .unwrap();
    hash
}

pub(super) fn phase(record: &PreparedProviderProbe) -> BrokerPhaseRequest {
    let context = &record.context;
    let fence = LineageFence::new(
        context.authority_generation,
        context.daemon_epoch,
        Fence::new(0),
    );
    let manifest=json!({"action_id":context.action_id,"subject":{"kind":"control_plane","principal_id":context.principal_id,"cause_ref":format!("receipt:{}",context.command_receipt_id),"invocation_id":null,"attempt_id":null,"replay_worker_id":null,"agent_id":null,"mission_id":null,"role_version":null},"project_id":context.project_id,"verb":PROVIDER_PROBE_VERB,"resource_refs":record.resource_refs(),"payload_digest":record.payload_digest(),"reconcile_strategy":"observe_then_decide","effects_class":"model_dispatch","scope_revision":context.scope_revision,"policy_revision":context.policy_revision,"lineage_fence":fence,"action_deadline":context.deadline,"isolation_requirements":{"mode":"standard","require_process_confinement":false,"required_capabilities":[]},"secret_refs":context.preparation.secret_refs,"provenance":{"origin":"engine_internal"}}).as_object().unwrap().clone();
    let intent = BrokerIntent {
        action_id: context.action_id,
        origin: ActionOrigin::ControlPlane {
            control_principal_id: context.principal_id.clone(),
        },
        principal_id: context.principal_id.clone(),
        cause: BrokerCause::CommandReceipt {
            receipt_id: context.command_receipt_id,
        },
        project_id: context.project_id,
        payload_digest: record.payload_digest(),
        scope_revision: context.scope_revision,
        policy_revision: context.policy_revision,
        lineage_fence: fence,
        action_deadline: context.deadline,
        reconcile_strategy: unleash_domain::ReconcileStrategy::ObserveThenDecide,
        intent_digest: canonical_sha256(&manifest).unwrap(),
        manifest,
    };
    BrokerPhaseRequest {
        authority_generation: context.authority_generation,
        expected_revision: Revision::INITIAL,
        evaluation: BrokerEvaluation {
            evaluation_id: AuthorizationEvaluationId::from_uuid(context.action_id.as_uuid()),
            previous_evaluation_id: None,
        },
        phase: BrokerPhase::Authorizing { intent },
    }
}

fn admission_caller() -> CallerAuthority {
    CallerAuthority {
        actor_id: ActorId::new("test:admission-bench").unwrap(),
        role: CallerRole::PolicyAdmin,
    }
}

/// Prepares ordinary generation probes in the existing global pool.
pub(super) fn seed_admission_probes(store: &UnleashStore, project: ProjectId) {
    let caller = admission_caller();
    let profile = generation::managed_profile(
        store,
        PROFILE,
        Some(project),
        ProviderDialectKind::OpenaiChatCompletions,
    );
    store
        .commit_command(generation::profile_request(
            store,
            profile,
            caller.clone(),
            0xf012_ad02,
        ))
        .unwrap();
    let limits = ProviderTestLimits::new(TIMEOUT_MS, 1, 1, MicrosAmount::ZERO);
    let capabilities = vec!["text".to_owned()];
    let mandate = generation::scoped_generation_policy(
        store,
        &caller,
        Some(project),
        ProviderProbeMandateChange::Issue(ProviderProbeMandateIssue {
            principal_id: ActorId::new(PRINCIPAL).unwrap(),
            profile_id: PROFILE,
            profile_version: 1,
            phase: ProviderTestPhase::GenerationProbe,
            locality: DataLocality::LocalOnly,
            capability_set: capabilities.clone(),
            limits: limits.clone(),
            expires_at_ms: TimestampMs::new(store.config().clock.now_ms().as_i64() + 120_000),
        }),
        0xf012_ad03,
        Revision::INITIAL,
    );
    store
        .register_principal(generation::OBSERVER, "system", generation::OBSERVER)
        .unwrap();
    let payload = TestProviderProfilePayload::try_new(
        PROFILE.to_string(),
        1,
        ProviderTestPhase::GenerationProbe,
        capabilities,
        limits,
        DataLocality::LocalOnly,
        mandate.to_string(),
    )
    .unwrap();
    for number in PROBE_NUMBERS {
        let id = ProviderProbeId::from_u128(number);
        let command = generation::generation_envelope(store, &caller, id, Some(project), &payload);
        store
            .commit_provider_generation_preparation(&command, &caller)
            .unwrap();
        store
            .commit_provider_generation_authorizing(&command, &caller, generation::first_phase)
            .unwrap()
            .unwrap();
        let record = store.inspect_provider_probe(id).unwrap().unwrap();
        let fact = generation::generation_placement_observation(store, &record);
        store
            .adopt_provider_generation_placement(
                &command,
                &caller,
                generation::publish_generation_placement(store, &fact),
            )
            .unwrap();
    }
}

/// Re-attributes the same placement to the current scheduling inputs.
pub(super) fn refresh_admission_probe(store: &UnleashStore, probe: ProviderProbeId) {
    let record = store.inspect_provider_probe(probe).unwrap().unwrap();
    let context = &record.context;
    let prep = &context.preparation;
    let limits = &prep.limits;
    let payload = TestProviderProfilePayload::try_new(
        prep.requested_profile_id.clone(),
        prep.requested_profile_version,
        ProviderTestPhase::GenerationProbe,
        prep.capability_set.clone(),
        ProviderTestLimits::new(
            limits.timeout_ms,
            limits.max_calls,
            limits.max_output_tokens,
            limits.max_cost_usd_micros,
        ),
        prep.locality,
        prep.mandate_ref.clone(),
    )
    .unwrap();
    let hash = store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT object_hash FROM object_references WHERE owner_kind='provider_probe'
                 AND owner_id=?1 AND source_field='placement' AND state='live'",
                [probe.to_string()],
                |row| row.get::<_, String>(0),
            )?)
        })
        .unwrap()
        .parse()
        .unwrap();
    let fact = serde_json::from_slice(&store.read_verified_object_bytes(hash).unwrap()).unwrap();
    let caller = admission_caller();
    let command = generation::generation_envelope(store, &caller, probe, context.project_id, &payload);
    store
        .adopt_provider_generation_placement(
            &command,
            &caller,
            generation::publish_generation_placement(store, &fact),
        )
        .unwrap();
}

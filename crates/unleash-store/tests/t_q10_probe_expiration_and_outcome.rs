// SPDX-License-Identifier: Apache-2.0
//! Q10 / REQ-MODEL-011 / REQ-MODEL-016 : expiration durable des sondes expirées (queued ET
//! admitted sans dispatch), conservation stricte des sondes déjà dispatchées, et projection
//! `GetProviderProfile.latest_probe_outcome` (observations reste réservé aux faits positifs).

use std::cell::Cell;
use std::collections::BTreeMap;
use std::error::Error;
use std::sync::Arc;

use serde_json::json;
use unleash_domain::{
    AccountId, ActorId, ClockPort, DataLocality, DispatchId, MicrosAmount, PoolId, ProviderProbeId,
    ReceiptId, Revision, SecretRef, TimestampMs,
};
use unleash_protocol::{
    CommandEnvelope, ProviderDialectKind, ProviderTestLimits, ProviderTestPhase,
    TestProviderProfilePayload,
};
use unleash_store as fixture_store;
use unleash_store::{
    AdmissionCommit, AdmissionDecision, AdmissionOutcome, AdmissionUnit, AggregateKind,
    BrokerAuthorizationCause, BrokerAuthorizationDecision, BrokerAuthorizationOutcome,
    BrokerEvaluation, BrokerExecutor, BrokerPhase, BrokerPhaseRequest, BudgetScopeType,
    CallerAuthority, CallerRole, CommandMutation, PreparedProviderProbe,
    ProviderProbeMandateChange, ProviderProbeMandateIssue, ProviderProfileConfiguration,
    ProviderProfilePreparation, ProviderSecretBinding, SecretReferenceInput, StoreConfig,
    UnleashStore, WriteCriticality,
};
use unleash_testkit::{DeterministicIdGenerator, ManualClock, local_test_dir};
use uuid::Uuid;

#[allow(
    dead_code,
    reason = "Seuls certains helpers de génération distante sont utilisés ici"
)]
#[expect(
    clippy::unwrap_used,
    clippy::as_conversions,
    reason = "Fixture partagée support/provider_probe_generation_fixture.rs"
)]
#[path = "support/provider_probe_generation_fixture.rs"]
mod generation_fixture;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const PROFILE: Uuid = Uuid::from_u128(0x9100_0001);
const ENDPOINT: &str = "https://fixture.invalid/v1";
const GLOBAL_ACC: AccountId = AccountId::from_u128(0x9100_2501);

struct Bench {
    store: UnleashStore,
    caller: CallerAuthority,
    pool: PoolId,
    clock: Arc<ManualClock>,
    policy_revision: Cell<u64>,
    _dir: tempfile::TempDir,
}

fn limits() -> ProviderTestLimits {
    ProviderTestLimits::new(1_000, 1, 32, MicrosAmount::new(100_000))
}

fn open_bench() -> TestResult<Bench> {
    let dir = local_test_dir("q10-probe-expiry")?;
    let clock = Arc::new(ManualClock::new(10_000));
    let mut config = StoreConfig::new(dir.path());
    config.clock = clock.clone();
    config.id_generator = Arc::new(DeterministicIdGenerator::new(0x0A10_0001));
    let store = UnleashStore::open(config)?;
    for (principal, kind, subject) in [
        ("profile-user", "user", "user:profile"),
        (
            generation_fixture::OBSERVER,
            "system",
            generation_fixture::OBSERVER,
        ),
    ] {
        store.register_principal(principal, kind, subject)?;
    }
    let caller = CallerAuthority {
        actor_id: generation_fixture::actor(),
        role: CallerRole::HumanOperator,
    };
    let pool = generation_fixture::initialize_pool(&store, &caller);
    Ok(Bench {
        store,
        caller,
        pool,
        clock,
        policy_revision: Cell::new(0),
        _dir: dir,
    })
}

fn create_q10_secret_binding(bench: &Bench) -> TestResult<ProviderSecretBinding> {
    let reference = SecretReferenceInput {
        secret_ref_id: "q10-remote-credential".to_owned(),
        secret_ref: SecretRef::new("secret://fixture/q10")?,
        namespace: "provider".to_owned(),
        purpose: "api_key".to_owned(),
        secret_kind: "bearer_token".to_owned(),
        target_kind: "provider_profile".to_owned(),
        target_id: PROFILE.to_string(),
        scope_kind: "user".to_owned(),
        scope_id: "default".to_owned(),
        backend_kind: "os_keychain".to_owned(),
    };
    let mut cmd = generation_fixture::request(
        &bench.store,
        generation_fixture::prepare(&bench.store, 1, None, "unused"),
        0x9100_2200,
    );
    "SetSecretReference".clone_into(&mut cmd.envelope.command_type);
    cmd.envelope.aggregate_id = Uuid::from_u128(0x9100_2200);
    cmd.envelope.payload.clear();
    cmd.target_aggregate = AggregateKind::SecretReference;
    cmd.mutation = CommandMutation::SetSecretReference {
        input: reference.clone(),
        caller: bench.caller.clone(),
    };
    let secret_outcome = bench.store.commit_command(cmd)?;
    Ok(ProviderSecretBinding {
        reference,
        revision: secret_outcome.receipt().new_revision,
    })
}

fn setup_remote_profile(bench: &Bench) -> TestResult<(Uuid, ReceiptId)> {
    let binding = create_q10_secret_binding(bench)?;
    let base = generation_fixture::prepare(&bench.store, 1, None, "exact-model");
    let mut payload = serde_json::to_value(base.configuration.payload)?;
    for (field, value) in [
        ("provider_kind", json!("openai")),
        (
            "dialect",
            json!({"kind": ProviderDialectKind::OpenaiResponses, "version": 1}),
        ),
        ("endpoint", json!(ENDPOINT)),
        ("locality", json!("approved_remote")),
        ("server_management", json!("user_managed")),
        (
            "auth",
            json!({"kind": "secret_ref", "secret_ref": binding.reference.secret_ref}),
        ),
        (
            "pricing",
            json!({
                "kind": "user_declared",
                "entry": {
                    "currency": "USD",
                    "input_micros_per_million": 1000,
                    "cached_input_micros_per_million": null,
                    "cache_write_micros_per_million": null,
                    "output_micros_per_million": 2000,
                    "observed_at_ms": 0,
                    "valid_until_ms": 500_000,
                    "source_url": null
                },
                "stale_policy": "block"
            }),
        ),
    ] {
        *payload
            .as_object_mut()
            .ok_or("profile payload must be object")?
            .get_mut(field)
            .ok_or("profile field missing")? = value;
    }
    *payload
        .pointer_mut("/limits/max_inflight")
        .ok_or("max_inflight missing")? = json!(5);
    let configuration = ProviderProfileConfiguration {
        schema_version: 1,
        profile_id: PROFILE,
        profile_version: 1,
        project_id: None,
        payload: serde_json::from_value(payload)?,
        secret_binding: Some(binding),
        catalog_binding: None,
    };
    let content_object_hash = generation_fixture::publish(&bench.store, &configuration);
    bench.store.commit_command(generation_fixture::request(
        &bench.store,
        ProviderProfilePreparation {
            configuration,
            content_object_hash,
        },
        0x9100_2300,
    ))?;
    bench.store.upsert_budget_account(
        GLOBAL_ACC,
        BudgetScopeType::Global,
        "global",
        "USD",
        MicrosAmount::new(100_000),
    )?;
    let rev = bench.policy_revision.get();
    bench.policy_revision.set(rev + 1);
    let mandate_ref = generation_fixture::generation_policy(
        &bench.store,
        &bench.caller,
        ProviderProbeMandateChange::Issue(ProviderProbeMandateIssue {
            principal_id: ActorId::new("profile-user")?,
            profile_id: PROFILE,
            profile_version: 1,
            phase: ProviderTestPhase::GenerationProbe,
            locality: DataLocality::ApprovedRemote,
            capability_set: vec!["text".to_owned()],
            limits: limits(),
            expires_at_ms: TimestampMs::new(100_000),
        }),
        0x9100_2400 + u128::from(rev),
        Revision::new(rev),
    );
    Ok((PROFILE, mandate_ref))
}

fn prepare_probe(
    bench: &Bench,
    mandate_ref: ReceiptId,
    probe: ProviderProbeId,
) -> TestResult<CommandEnvelope> {
    let payload = TestProviderProfilePayload::try_new(
        PROFILE.to_string(),
        1,
        ProviderTestPhase::GenerationProbe,
        vec!["text".to_owned()],
        limits(),
        DataLocality::ApprovedRemote,
        mandate_ref.to_string(),
    )?;
    let cmd =
        generation_fixture::generation_envelope(&bench.store, &bench.caller, probe, None, &payload);
    bench
        .store
        .commit_provider_generation_preparation(&cmd, &bench.caller)?;
    bench.store.commit_provider_generation_authorizing(
        &cmd,
        &bench.caller,
        generation_fixture::first_phase,
    )?;
    Ok(cmd)
}

fn admit_probe(bench: &Bench, probe: ProviderProbeId) -> TestResult<Box<AdmissionCommit>> {
    let proposal = bench
        .store
        .provider_probe_budget_proposal(probe)?
        .ok_or("remote probe budget proposal missing")?;
    let snap = bench.store.execution_admission_snapshot(bench.pool)?;
    let unit = AdmissionUnit::Probe(probe);
    let outcome = bench
        .store
        .commit_execution_admission(bench.pool, snap.token, move |_| {
            Ok(AdmissionDecision::Admit {
                unit,
                deficit_deltas: BTreeMap::from([(None, 0)]),
                consecutive_controls: 0,
                budgets: vec![proposal],
            })
        })?;
    let AdmissionOutcome::Admitted(commit) = outcome else {
        return Err("probe was not admitted".into());
    };
    Ok(commit)
}

fn dispatch_probe(
    bench: &Bench,
    commit: &AdmissionCommit,
    probe_rec: &PreparedProviderProbe,
) -> TestResult {
    let remote = bench.store.read_admitted_remote_probe(commit)?;
    let auth = bench.store.read_remote_generation_authorizing(
        &fixture_store::RemoteGenerationAdmission {
            commit: Box::new(commit.clone()),
            inputs: remote,
        },
    )?;
    let remote_inputs = bench.store.read_admitted_remote_probe(commit)?;
    let context = &probe_rec.context;
    let current = bench
        .store
        .inspect_broker_action(context.action_id)?
        .ok_or("broker action missing")?;
    let evaluation = BrokerEvaluation {
        evaluation_id: current.evaluation_id,
        previous_evaluation_id: None,
    };
    let decision = BrokerAuthorizationDecision {
        action_id: context.action_id,
        evaluation_id: current.evaluation_id,
        source_evaluation_id: None,
        decision_ref: "q10-fixture-decision".to_owned(),
        policy_revision: context.policy_revision,
        scope_revision: context.scope_revision,
        payload_digest: probe_rec.payload_digest(),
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
    let authorized = bench
        .store
        .commit_managed_generation_authorization(&auth, authorization)?;
    let dispatch_req = BrokerPhaseRequest {
        authority_generation: context.authority_generation,
        expected_revision: authorized.revision,
        evaluation,
        phase: BrokerPhase::Dispatch {
            action_id: context.action_id,
            intent_digest: current.intent_digest,
            decision,
            dispatch_id: DispatchId::from_uuid(context.probe_id.as_uuid()),
            fence: current.fence,
        },
    };
    let _permit = bench.store.commit_managed_generation_dispatch(
        commit,
        dispatch_req,
        remote_inputs.transport.request_digest,
    )?;
    Ok(())
}

fn probe_status(
    store: &UnleashStore,
    probe: ProviderProbeId,
) -> TestResult<(String, Option<String>)> {
    store
        .read_snapshot(move |conn, _| {
            Ok(conn.query_row(
                "SELECT state, wait_reason FROM provider_probes WHERE probe_id=?1",
                [probe.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .map_err(Into::into)
}

#[test]
fn t_q10_expire_overdue_probes_settles_queued_and_admitted_and_preserves_dispatched() -> TestResult
{
    let bench = open_bench()?;
    let (profile_id, mandate_ref) = setup_remote_profile(&bench)?;

    // Probe A stays queued past deadline.
    let probe_a = ProviderProbeId::from_u128(0x9100_3001);
    let _cmd_a = prepare_probe(&bench, mandate_ref, probe_a)?;

    // Probe B gets remote placement + admission, never dispatched.
    let probe_b = ProviderProbeId::from_u128(0x9100_3002);
    let cmd_b = prepare_probe(&bench, mandate_ref, probe_b)?;
    bench
        .store
        .decide_remote_provider_generation_placement(&cmd_b, &bench.caller)?;
    let _commit_b = admit_probe(&bench, probe_b)?;

    // Probe C gets remote placement + admission + broker authorization + physical dispatch!
    let probe_c = ProviderProbeId::from_u128(0x9100_3003);
    let cmd_c = prepare_probe(&bench, mandate_ref, probe_c)?;
    bench
        .store
        .decide_remote_provider_generation_placement(&cmd_c, &bench.caller)?;
    let commit_c = admit_probe(&bench, probe_c)?;
    let rec_c = bench
        .store
        .inspect_provider_probe(probe_c)?
        .ok_or("probe C missing")?;
    dispatch_probe(&bench, &commit_c, &rec_c)?;

    assert_eq!(
        bench
            .store
            .execution_pool_state(bench.pool)?
            .current_occupation,
        2
    );

    // Advance past 1000ms probe deadline while mandate remains valid, then sweep!
    bench.clock.advance_ms(1_500);
    let cursors = bench.store.expire_overdue_provider_probes()?;
    assert_eq!(
        cursors.len(),
        2,
        "must expire both undispatched probes A and B: {cursors:?}"
    );

    assert_eq!(
        probe_status(&bench.store, probe_a)?,
        ("ended".to_owned(), None)
    );
    assert_eq!(
        probe_status(&bench.store, probe_b)?,
        ("ended".to_owned(), None)
    );
    assert_eq!(
        probe_status(&bench.store, probe_c)?,
        ("admitted".to_owned(), None)
    );

    // Slot held by undispatched admitted probe B MUST be released; dispatched probe C stays held!
    assert_eq!(
        bench
            .store
            .execution_pool_state(bench.pool)?
            .current_occupation,
        1
    );

    let view = bench
        .store
        .get_provider_profile_snapshot(profile_id, 1, None)?
        .value
        .ok_or("profile view missing")?;
    assert!(
        view.observations.is_empty(),
        "observations must stay strictly positive-only"
    );
    let latest = view
        .latest_probe_outcome
        .ok_or("latest_probe_outcome must be projected for dispatched/refused profile")?;
    assert_eq!(latest.probe_id, probe_c);
    assert_eq!(latest.phase, ProviderTestPhase::GenerationProbe);
    assert_eq!(latest.outcome, "pending");

    assert_refusal_and_tombstone_projection(&bench, profile_id, mandate_ref)?;
    let _ = bench.clock.now_ms();
    Ok(())
}

fn assert_refusal_and_tombstone_projection(
    bench: &Bench,
    profile_id: Uuid,
    mandate_ref: ReceiptId,
) -> TestResult {
    // Now test latest_probe_outcome on a refused probe after PurgeHistory tombstones.
    let probe_d = ProviderProbeId::from_u128(0x9100_3004);
    let _cmd_d = prepare_probe(bench, mandate_ref, probe_d)?;
    bench
        .store
        .fail_queued_probe_without_admission(probe_d, "inference_locality_unknown")?;
    let view_refused = bench
        .store
        .get_provider_profile_snapshot(profile_id, 1, None)?
        .value
        .ok_or("profile view missing after refusal")?;
    assert!(view_refused.observations.is_empty());
    let refused_outcome = view_refused
        .latest_probe_outcome
        .ok_or("latest_probe_outcome must show refusal")?;
    assert_eq!(refused_outcome.probe_id, probe_d);
    assert_eq!(refused_outcome.outcome, "refused");
    assert_eq!(
        refused_outcome.reason.as_deref(),
        Some("inference_locality_unknown")
    );
    assert_ne!(refused_outcome.outcome, "succeeded");
    assert_eq!(
        view_refused.qualification,
        unleash_store::ProviderProfileQualification::Required
    );

    // Tombstone the probe event payload to verify GetProviderProfile remains resilient.
    let seq: i64 = bench.store.read_snapshot(|conn, _| {
        Ok(conn.query_row(
            "SELECT MAX(sequence) FROM events WHERE aggregate_id=?1",
            [probe_d.to_string()],
            |r| r.get(0),
        )?)
    })?;
    bench
        .store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            tx.execute(
                "UPDATE events SET payload_state='tombstone', payload_json='{\"tombstoned\":true}' WHERE sequence=?1",
                [seq],
            )?;
            Ok(())
        })?;
    let view_tombstoned = bench
        .store
        .get_provider_profile_snapshot(profile_id, 1, None)?
        .value
        .ok_or("profile view must survive tombstoned event")?;
    assert!(view_tombstoned.observations.is_empty());
    let tomb_outcome = view_tombstoned
        .latest_probe_outcome
        .ok_or("latest_probe_outcome must remain defined after tombstone")?;
    assert_eq!(tomb_outcome.probe_id, probe_d);
    assert_eq!(tomb_outcome.outcome, "refused");
    Ok(())
}

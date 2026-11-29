//! Pricing and account coverage of an authenticated generation preparation.
#![expect(
    clippy::unwrap_used,
    reason = "Only the fixture transactions can fail here"
)]

use super::{generation_fixture, validate_admission_budgets};
use crate::{
    BudgetAccountCharge, BudgetReservationRequest, BudgetScopeType, CallerAuthority, CallerRole,
    PreparedProviderProbe, PricingCheckStatus, ProviderProbeMandateChange,
    ProviderProbeMandateIssue, StoreConfig, StoreError, UnleashStore, WriteCriticality,
    budgets::tx_reserve_budgets,
};
use serde_json::json;
use std::sync::Arc;
use unleash_domain::{
    AccountId, ActorId, DataLocality, MicrosAmount, ProjectId, ProviderProbeId, Revision,
    TimestampMs,
};
use unleash_protocol::{ProviderTestLimits, ProviderTestPhase, TestProviderProfilePayload};
use unleash_testkit::{ManualClock, local_test_dir};

fn configure_priced_profile(store: &UnleashStore, caller: &CallerAuthority, project: ProjectId) {
    let mut preparation = generation_fixture::prepare(store, 1, Some(project), "exact-model");
    let mut payload = serde_json::to_value(&preparation.configuration.payload).unwrap();
    for (field, value) in [
        ("provider_kind", json!("openai_compatible")),
        ("endpoint", json!("https://fixture.invalid/v1")),
        ("locality", json!("approved_remote")),
        (
            "pricing",
            json!({
                "kind":"user_declared",
                "entry":{
                    "currency":"USD","input_micros_per_million":1000,
                    "cached_input_micros_per_million":null,"cache_write_micros_per_million":null,
                    "output_micros_per_million":2000,"observed_at_ms":0,"valid_until_ms":120_000,
                    "source_url":null
                },
                "stale_policy":"block"
            }),
        ),
    ] {
        *payload.get_mut(field).unwrap() = value;
    }
    preparation.configuration.payload = serde_json::from_value(payload).unwrap();
    preparation.content_object_hash =
        generation_fixture::publish(store, &preparation.configuration);
    store
        .commit_command(generation_fixture::profile_request(
            store,
            preparation,
            caller.clone(),
            0xf012_b1,
        ))
        .unwrap();
}

fn prepare_priced_probe(
    store: &UnleashStore,
    caller: &CallerAuthority,
    project: ProjectId,
    allowance: MicrosAmount,
) -> PreparedProviderProbe {
    let limits = ProviderTestLimits::new(1_000, 1, 32, allowance);
    let capabilities = vec!["text".to_owned()];
    let mandate = generation_fixture::scoped_generation_policy(
        store,
        caller,
        Some(project),
        ProviderProbeMandateChange::Issue(ProviderProbeMandateIssue {
            principal_id: ActorId::new("profile-user").unwrap(),
            profile_id: generation_fixture::PROFILE,
            profile_version: 1,
            phase: ProviderTestPhase::GenerationProbe,
            locality: DataLocality::ApprovedRemote,
            capability_set: capabilities.clone(),
            limits: limits.clone(),
            expires_at_ms: TimestampMs::new(30_000),
        }),
        0xf012_b2,
        Revision::INITIAL,
    );
    let request = TestProviderProfilePayload::try_new(
        generation_fixture::PROFILE.to_string(),
        1,
        ProviderTestPhase::GenerationProbe,
        capabilities,
        limits,
        DataLocality::ApprovedRemote,
        mandate.to_string(),
    )
    .unwrap();
    let probe = ProviderProbeId::from_u128(0xf012_b3);
    let command =
        generation_fixture::generation_envelope(store, caller, probe, Some(project), &request);
    store
        .commit_provider_generation_preparation(&command, caller)
        .unwrap();
    store
        .commit_provider_generation_authorizing(&command, caller, generation_fixture::first_phase)
        .unwrap()
        .unwrap();
    store.inspect_provider_probe(probe).unwrap().unwrap()
}

#[test]
fn t_f012_006_generation_budget_matches_the_pinned_price_and_all_accounts() {
    let directory = local_test_dir("f012-configured-probe-budget").unwrap();
    let mut config = StoreConfig::new(directory.path());
    config.clock = Arc::new(ManualClock::new(10_000));
    let store = UnleashStore::open(config).unwrap();
    let caller = CallerAuthority {
        actor_id: generation_fixture::actor(),
        role: CallerRole::HumanOperator,
    };
    store
        .register_principal("profile-user", "user", caller.actor_id.as_str())
        .unwrap();
    let pool = generation_fixture::initialize_pool(&store, &caller);
    let project = ProjectId::from_u128(0xf012_b0);
    store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            tx.execute(
                "INSERT INTO projects(project_id,name,state,revision,created_at_ms)
                 VALUES(?1,'generation budget fixture','active',0,?2)",
                rusqlite::params![project.to_string(), now.as_i64()],
            )?;
            Ok(())
        })
        .unwrap();
    configure_priced_profile(&store, &caller, project);
    let allowance = MicrosAmount::new(100_000);
    let record = prepare_priced_probe(&store, &caller, project, allowance);
    let probe = record.context.probe_id;
    let waiting = store.execution_admission_snapshot(pool).unwrap();
    assert!(waiting.queued.is_empty());
    assert!(waiting.active.is_empty());
    let global = AccountId::from_u128(0xf012_b4);
    let scoped = AccountId::from_u128(0xf012_b5);
    store
        .upsert_budget_account(global, BudgetScopeType::Global, "global", "USD", allowance)
        .unwrap();
    store
        .upsert_budget_account(
            scoped,
            BudgetScopeType::Project,
            &project.to_string(),
            "USD",
            MicrosAmount::ZERO,
        )
        .unwrap();
    let budget = BudgetReservationRequest {
        action_id: record.context.action_id,
        model_id: record.context.preparation.resolved_model_id.clone(),
        pricing_version: record.context.profile.pricing_version.clone(),
        pricing_status: PricingCheckStatus::Valid,
        max_request_hash: record.payload_digest(),
        charges: [global, scoped]
            .into_iter()
            .map(|account_id| BudgetAccountCharge {
                account_id,
                max_micros: allowance,
            })
            .collect(),
    };
    let mut partial = budget.clone();
    partial.charges.retain(|charge| charge.account_id == global);
    let mut divergent = budget.clone();
    divergent.pricing_version = "different-price".to_owned();
    for proposal in [Vec::new(), vec![partial], vec![divergent]] {
        let outcome = store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            validate_admission_budgets(tx, probe, &proposal)
        });
        assert!(matches!(outcome, Err(StoreError::InvalidArgument { .. })));
    }
    let reserve = |request: BudgetReservationRequest| {
        let ids = Arc::clone(&store.config().id_generator);
        store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            validate_admission_budgets(tx, probe, std::slice::from_ref(&request))?;
            tx_reserve_budgets(tx, ids.as_ref(), &request)
        })
    };
    assert!(matches!(
        reserve(budget.clone()),
        Err(StoreError::BudgetExhausted { account_id }) if account_id == scoped.to_string()
    ));
    assert_eq!(
        store.budget_account(global).unwrap().reserved_micros,
        MicrosAmount::ZERO
    );
    store
        .upsert_budget_account(
            scoped,
            BudgetScopeType::Project,
            &project.to_string(),
            "USD",
            allowance,
        )
        .unwrap();
    reserve(budget).unwrap();
    for account in [global, scoped] {
        assert_eq!(
            store.budget_account(account).unwrap().reserved_micros,
            allowance
        );
    }
    store
        .read_snapshot(|conn, _| {
            assert!(
                !conn
                    .prepare("SELECT 1 FROM capacity_reservations")?
                    .exists([])?
            );
            assert!(
                !conn
                    .prepare("SELECT 1 FROM action_dispatches")?
                    .exists([])?
            );
            Ok(())
        })
        .unwrap();
}

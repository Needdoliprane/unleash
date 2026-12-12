// SPDX-License-Identifier: Apache-2.0
//! Pricing and account coverage of an authenticated generation preparation.
//! T-F012-006 / AC-F012-006 / REQ-MODEL-006, sur le writer du `Store`.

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
    AccountId, ActionId, ActorId, DataLocality, MicrosAmount, PoolId, ProjectId, ProviderProbeId,
    Revision, Sha256Digest, TimestampMs,
};
use unleash_protocol::{
    ProviderDialectKind, ProviderTestLimits, ProviderTestPhase, TestProviderProfilePayload,
};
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
            0xf012_00b1,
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
        0xf012_00b2,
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
    let probe = ProviderProbeId::from_u128(0xf012_00b3);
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
#[expect(
    clippy::too_many_lines,
    reason = "Oracle enchaîné : tarif figé, comptes applicables, refus puis réservation une seule fois"
)]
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
    let project = ProjectId::from_u128(0xf012_00b0);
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
    let global = AccountId::from_u128(0xf012_00b4);
    let scoped = AccountId::from_u128(0xf012_00b5);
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
    let expected_proposal = store
        .provider_probe_budget_proposal(probe)
        .unwrap()
        .unwrap();
    let worst_case = expected_proposal.charges.first().unwrap().max_micros;
    assert_eq!(worst_case, MicrosAmount::new(1));
    assert!(worst_case < allowance);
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
                max_micros: worst_case,
            })
            .collect(),
    };
    let mut partial = budget.clone();
    partial.charges.retain(|charge| charge.account_id == global);
    let mut divergent = budget.clone();
    divergent.pricing_version = "different-price".to_owned();
    for proposal in [Vec::new(), vec![partial], vec![divergent]] {
        let cfg = store.config().clone();
        let outcome = store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            validate_admission_budgets(tx, &cfg, probe, &proposal)
        });
        assert!(matches!(outcome, Err(StoreError::InvalidArgument { .. })));
    }
    let reserve = |request: BudgetReservationRequest| {
        let ids = Arc::clone(&store.config().id_generator);
        let cfg = store.config().clone();
        store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            validate_admission_budgets(tx, &cfg, probe, std::slice::from_ref(&request))?;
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
            worst_case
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

fn open_bench(prefix: &str) -> (UnleashStore, CallerAuthority, PoolId, impl std::fmt::Debug) {
    let directory = local_test_dir(prefix).unwrap();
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
    (store, caller, pool, directory)
}

fn insert_project(store: &UnleashStore, project: ProjectId) {
    store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            tx.execute(
                "INSERT INTO projects(project_id,name,state,revision,created_at_ms)
                 VALUES(?1,'probe budget fixture','active',0,?2)",
                rusqlite::params![project.to_string(), now.as_i64()],
            )?;
            Ok(())
        })
        .unwrap();
}

/// A prepared probe holds neither queue position nor capacity before its placement.
fn assert_waiting(store: &UnleashStore, pool: PoolId) {
    let waiting = store.execution_admission_snapshot(pool).unwrap();
    assert!(waiting.queued.is_empty());
    assert!(waiting.active.is_empty());
}

/// Priced remote preparation of one probe, waiting for a placement.
fn priced_bench(
    allowance: MicrosAmount,
) -> (UnleashStore, PreparedProviderProbe, impl std::fmt::Debug) {
    let (store, caller, pool, directory) = open_bench("f012-configured-probe-budget");
    let project = ProjectId::from_u128(0xf012_00b0);
    insert_project(&store, project);
    configure_priced_profile(&store, &caller, project);
    let record = prepare_priced_probe(&store, &caller, project, allowance);
    assert_waiting(&store, pool);
    (store, record, directory)
}

/// Configured local profile (`pricing=none_local`), exact local mandate, one prepared probe.
fn local_bench() -> (UnleashStore, PreparedProviderProbe, impl std::fmt::Debug) {
    let (store, caller, pool, directory) = open_bench("f012-local-probe-budget");
    let project = ProjectId::from_u128(0xf012_00a0);
    insert_project(&store, project);
    let profile = generation_fixture::managed_profile(
        &store,
        generation_fixture::PROFILE,
        Some(project),
        ProviderDialectKind::OpenaiChatCompletions,
    );
    store
        .commit_command(generation_fixture::profile_request(
            &store,
            profile,
            caller.clone(),
            0xf012_00a1,
        ))
        .unwrap();
    let limits = ProviderTestLimits::new(1_000, 1, 1, MicrosAmount::ZERO);
    let mandate = generation_fixture::scoped_generation_policy(
        &store,
        &caller,
        Some(project),
        ProviderProbeMandateChange::Issue(ProviderProbeMandateIssue {
            principal_id: ActorId::new("profile-user").unwrap(),
            profile_id: generation_fixture::PROFILE,
            profile_version: 1,
            phase: ProviderTestPhase::GenerationProbe,
            locality: DataLocality::LocalOnly,
            capability_set: vec!["text".to_owned()],
            limits: limits.clone(),
            expires_at_ms: TimestampMs::new(30_000),
        }),
        0xf012_00a2,
        Revision::INITIAL,
    );
    let request = TestProviderProfilePayload::try_new(
        generation_fixture::PROFILE.to_string(),
        1,
        ProviderTestPhase::GenerationProbe,
        vec!["text".to_owned()],
        limits,
        DataLocality::LocalOnly,
        mandate.to_string(),
    )
    .unwrap();
    let probe = ProviderProbeId::from_u128(0xf012_00a3);
    let command =
        generation_fixture::generation_envelope(&store, &caller, probe, Some(project), &request);
    store
        .commit_provider_generation_preparation(&command, &caller)
        .unwrap();
    store
        .commit_provider_generation_authorizing(&command, &caller, generation_fixture::first_phase)
        .unwrap()
        .unwrap();
    let record = store.inspect_provider_probe(probe).unwrap().unwrap();
    assert_waiting(&store, pool);
    (store, record, directory)
}

/// Configures one `USD` account of the given scope and limit.
fn account(
    store: &UnleashStore,
    number: u128,
    scope: BudgetScopeType,
    scope_id: &str,
    limit: MicrosAmount,
) -> AccountId {
    let id = AccountId::from_u128(number);
    store
        .upsert_budget_account(id, scope, scope_id, "USD", limit)
        .unwrap();
    id
}

/// The proposal that matches the frozen preparation, on the given accounts.
fn frozen(
    record: &PreparedProviderProbe,
    charges: impl IntoIterator<Item = (AccountId, MicrosAmount)>,
) -> BudgetReservationRequest {
    BudgetReservationRequest {
        action_id: record.context.action_id,
        model_id: record.context.preparation.resolved_model_id.clone(),
        pricing_version: record.context.profile.pricing_version.clone(),
        pricing_status: PricingCheckStatus::Valid,
        max_request_hash: record.payload_digest(),
        charges: charges
            .into_iter()
            .map(|(account_id, max_micros)| BudgetAccountCharge {
                account_id,
                max_micros,
            })
            .collect(),
    }
}

/// Validates a proposal on the writer against the frozen preparation, reserving nothing.
fn check(
    store: &UnleashStore,
    probe: ProviderProbeId,
    budgets: &[BudgetReservationRequest],
) -> Result<(), StoreError> {
    let budgets = budgets.to_vec();
    let cfg = store.config().clone();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
        validate_admission_budgets(tx, &cfg, probe, &budgets)
    })
}

/// Validates then reserves inside one writer transaction, as the admission port does.
fn reserve_on_writer(
    store: &UnleashStore,
    probe: ProviderProbeId,
    request: &BudgetReservationRequest,
) -> Result<(), StoreError> {
    let request = request.clone();
    let ids = Arc::clone(&store.config().id_generator);
    let cfg = store.config().clone();
    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
        validate_admission_budgets(tx, &cfg, probe, std::slice::from_ref(&request))?;
        tx_reserve_budgets(tx, ids.as_ref(), &request)
    })
}

/// Budget reservations, capacity reservations and dispatches engaged so far.
fn financial_effects(store: &UnleashStore) -> (i64, i64, i64) {
    store
        .read_snapshot(|conn, _| {
            Ok((
                conn.query_row("SELECT COUNT(*) FROM budget_reservations", [], |row| {
                    row.get(0)
                })?,
                conn.query_row("SELECT COUNT(*) FROM capacity_reservations", [], |row| {
                    row.get(0)
                })?,
                conn.query_row("SELECT COUNT(*) FROM action_dispatches", [], |row| {
                    row.get(0)
                })?,
            ))
        })
        .unwrap()
}

fn set_spent(store: &UnleashStore, account: AccountId, spent: MicrosAmount) {
    store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            tx.execute(
                "UPDATE budget_accounts SET spent_micros=?2 WHERE account_id=?1",
                rusqlite::params![account.to_string(), i64::try_from(spent.as_u64()).unwrap()],
            )?;
            Ok(())
        })
        .unwrap();
}

/// Toutes les propositions dont les comptes chargés diffèrent de l'ensemble applicable.
fn divergent_account_sets(
    record: &PreparedProviderProbe,
    accounts: [AccountId; 4],
    allowance: MicrosAmount,
) -> Vec<BudgetReservationRequest> {
    let [global, scoped, per_provider, foreign] = accounts;
    let mut refused = Vec::new();
    // Un compte applicable omis.
    for partial in [
        vec![(global, allowance), (scoped, allowance)],
        vec![(global, allowance), (per_provider, allowance)],
        vec![(scoped, allowance), (per_provider, allowance)],
        vec![(global, allowance)],
    ] {
        refused.push(frozen(record, partial));
    }
    // Un compte hors portée, un compte répété, un seul compte étranger.
    refused.push(frozen(
        record,
        [
            (global, allowance),
            (scoped, allowance),
            (per_provider, allowance),
            (foreign, allowance),
        ],
    ));
    refused.push(frozen(
        record,
        [global, global, scoped, per_provider].map(|id| (id, allowance)),
    ));
    refused.push(frozen(record, [(foreign, allowance)]));
    refused
}

fn set_reserved(store: &UnleashStore, account: AccountId, reserved: MicrosAmount) {
    store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            tx.execute(
                "UPDATE budget_accounts SET reserved_micros=?2 WHERE account_id=?1",
                rusqlite::params![
                    account.to_string(),
                    i64::try_from(reserved.as_u64()).unwrap()
                ],
            )?;
            Ok(())
        })
        .unwrap();
}

// T-F012-006 / AC-F012-006 / REQ-MODEL-006 : action, modèle, tarif, requête et montant sont figés.
#[test]
fn t_f012_006_generation_budget_refuses_every_divergence_from_the_frozen_price() {
    let allowance = MicrosAmount::new(100_000);
    let (store, record, _directory) = priced_bench(allowance);
    let probe = record.context.probe_id;
    let project = record.context.project_id.unwrap();
    let global = account(
        &store,
        0xf012_00c1,
        BudgetScopeType::Global,
        "global",
        allowance,
    );
    let scoped = account(
        &store,
        0xf012_00c2,
        BudgetScopeType::Project,
        &project.to_string(),
        allowance,
    );
    let worst_case = store
        .provider_probe_budget_proposal(probe)
        .unwrap()
        .unwrap()
        .charges
        .first()
        .unwrap()
        .max_micros;
    let exact = frozen(&record, [(global, worst_case), (scoped, worst_case)]);
    check(&store, probe, std::slice::from_ref(&exact)).unwrap();
    let mut proposals = Vec::new();
    let mut other = exact.clone();
    other.action_id = ActionId::from_u128(0xf012_00c3);
    proposals.push(other);
    let mut other = exact.clone();
    other.model_id = "another-model".to_owned();
    proposals.push(other);
    let mut other = exact.clone();
    other.pricing_version = "another-price".to_owned();
    proposals.push(other);
    for status in [
        PricingCheckStatus::Missing,
        PricingCheckStatus::Stale {
            stale_policy_warn: false,
        },
        PricingCheckStatus::Stale {
            stale_policy_warn: true,
        },
    ] {
        let mut other = exact.clone();
        other.pricing_status = status;
        proposals.push(other);
    }
    let mut other = exact.clone();
    other.max_request_hash = Sha256Digest::from_bytes(b"another request");
    proposals.push(other);
    proposals.push(frozen(
        &record,
        [(global, MicrosAmount::ZERO), (scoped, worst_case)],
    ));
    proposals.push(frozen(
        &record,
        [
            (global, worst_case),
            (scoped, MicrosAmount::new(worst_case.as_u64() + 1)),
        ],
    ));
    // L'ancienne copie brute de l'enveloppe demandée (100 000) diverge de la borne calculée.
    proposals.push(frozen(&record, [(global, allowance), (scoped, allowance)]));
    for proposal in &proposals {
        let outcome = check(&store, probe, std::slice::from_ref(proposal));
        assert!(
            matches!(outcome, Err(StoreError::InvalidArgument { .. })),
            "{proposal:?}"
        );
    }
    // Une sonde tarifée n'est admissible qu'avec exactement un budget figé.
    assert!(matches!(
        check(&store, probe, &[]),
        Err(StoreError::InvalidArgument { .. })
    ));
    assert!(matches!(
        check(&store, probe, &[exact.clone(), exact]),
        Err(StoreError::InvalidArgument { .. })
    ));
    assert_eq!(financial_effects(&store), (0, 0, 0));
    for id in [global, scoped] {
        assert_eq!(
            store.budget_account(id).unwrap().reserved_micros,
            MicrosAmount::ZERO
        );
    }
}

// T-F012-006 / AC-F012-006 / REQ-MODEL-006 : les comptes chargés égalent les comptes applicables.
#[test]
fn t_f012_006_generation_budget_equals_the_applicable_accounts_exactly() {
    let allowance = MicrosAmount::new(100_000);
    let (store, record, _directory) = priced_bench(allowance);
    let probe = record.context.probe_id;
    let project = record.context.project_id.unwrap();
    let provider = record.context.profile.provider_id.clone();
    let global = account(
        &store,
        0xf012_00d1,
        BudgetScopeType::Global,
        "global",
        allowance,
    );
    let scoped = account(
        &store,
        0xf012_00d2,
        BudgetScopeType::Project,
        &project.to_string(),
        allowance,
    );
    let per_provider = account(
        &store,
        0xf012_00d3,
        BudgetScopeType::Provider,
        &provider,
        allowance,
    );
    let foreign = account(
        &store,
        0xf012_00d4,
        BudgetScopeType::Project,
        "00000000-0000-0000-0000-00000000ff01",
        allowance,
    );
    let worst_case = store
        .provider_probe_budget_proposal(probe)
        .unwrap()
        .unwrap()
        .charges
        .first()
        .unwrap()
        .max_micros;
    let applicable = [
        (global, worst_case),
        (scoped, worst_case),
        (per_provider, worst_case),
    ];
    // L'ensemble exact, dans n'importe quel ordre.
    check(&store, probe, &[frozen(&record, applicable)]).unwrap();
    check(
        &store,
        probe,
        &[frozen(
            &record,
            [
                (per_provider, worst_case),
                (scoped, worst_case),
                (global, worst_case),
            ],
        )],
    )
    .unwrap();
    let refused =
        divergent_account_sets(&record, [global, scoped, per_provider, foreign], worst_case);
    for proposal in &refused {
        let outcome = check(&store, probe, std::slice::from_ref(proposal));
        assert!(
            matches!(&outcome, Err(StoreError::InvalidArgument { message, .. }) if message.contains("incomplet")),
            "{outcome:?}"
        );
    }
    assert_eq!(financial_effects(&store), (0, 0, 0));
    // Sans les comptes obligatoires configurés, aucune proposition n'est admissible.
    let (bare, bare_record, _bare_directory) = priced_bench(allowance);
    assert!(
        bare.provider_probe_budget_proposal(bare_record.context.probe_id)
            .unwrap()
            .is_none()
    );
    let bare_worst_case = worst_case;
    let bare_global = account(
        &bare,
        0xf012_00d5,
        BudgetScopeType::Global,
        "global",
        allowance,
    );
    let outcome = check(
        &bare,
        bare_record.context.probe_id,
        &[frozen(&bare_record, [(bare_global, bare_worst_case)])],
    );
    assert!(
        matches!(&outcome, Err(StoreError::InvalidArgument { message, .. }) if message.contains("non configurés")),
        "{outcome:?}"
    );
}

// T-F012-006 / AC-F012-006 / REQ-MODEL-006 : échec budgétaire, aucun effet financier partiel.
#[test]
fn t_f012_006_generation_budget_failure_reserves_nothing_on_any_account() {
    let allowance = MicrosAmount::new(100_000);
    let (store, record, _directory) = priced_bench(allowance);
    let probe = record.context.probe_id;
    let project = record.context.project_id.unwrap();
    let global = account(
        &store,
        0xf012_00e1,
        BudgetScopeType::Global,
        "global",
        allowance,
    );
    let tmp_scoped = account(
        &store,
        0xf012_00e2,
        BudgetScopeType::Project,
        &project.to_string(),
        allowance,
    );
    let worst_case = store
        .provider_probe_budget_proposal(probe)
        .unwrap()
        .unwrap()
        .charges
        .first()
        .unwrap()
        .max_micros;
    let short = account(
        &store,
        0xf012_00e2,
        BudgetScopeType::Project,
        &project.to_string(),
        MicrosAmount::new(worst_case.as_u64() - 1),
    );
    assert_eq!(short, tmp_scoped);
    let before = (
        store.budget_account(global).unwrap(),
        store.budget_account(short).unwrap(),
    );
    let budget = frozen(&record, [(global, worst_case), (short, worst_case)]);
    check(&store, probe, std::slice::from_ref(&budget)).unwrap();
    assert!(matches!(
        reserve_on_writer(&store, probe, &budget),
        Err(StoreError::BudgetExhausted { account_id }) if account_id == short.to_string()
    ));
    // Le compte financé, validé le premier, ne conserve aucune réservation.
    assert_eq!(
        (
            store.budget_account(global).unwrap(),
            store.budget_account(short).unwrap(),
        ),
        before
    );
    assert_eq!(financial_effects(&store), (0, 0, 0));
    let reversed = frozen(&record, [(short, worst_case), (global, worst_case)]);
    assert!(matches!(
        reserve_on_writer(&store, probe, &reversed),
        Err(StoreError::BudgetExhausted { .. })
    ));
    assert_eq!(financial_effects(&store), (0, 0, 0));
    // Compte financé : chaque compte applicable est réservé une seule fois, de la borne calculée.
    store
        .upsert_budget_account(
            short,
            BudgetScopeType::Project,
            &project.to_string(),
            "USD",
            allowance,
        )
        .unwrap();
    reserve_on_writer(&store, probe, &budget).unwrap();
    for id in [global, short] {
        let snapshot = store.budget_account(id).unwrap();
        assert_eq!(snapshot.reserved_micros, worst_case);
        assert_eq!(snapshot.spent_micros, MicrosAmount::ZERO);
    }
    assert_eq!(financial_effects(&store), (2, 0, 0));
}

// T-F012-006 / AC-F012-011 / REQ-MODEL-006 REQ-MODEL-011 : admission à coût nul, sans prix inventé.
#[test]
fn t_f012_006_local_configured_probe_is_admitted_at_zero_cost() {
    let (store, record, _directory) = local_bench();
    let probe = record.context.probe_id;
    let project = record.context.project_id.unwrap();
    assert_eq!(
        record.context.profile.declared_locality,
        DataLocality::LocalOnly
    );
    assert_eq!(
        record.context.preparation.limits.max_cost_usd_micros,
        MicrosAmount::ZERO
    );
    // Sans aucun compte, la sonde locale reste admissible et rien n'est réservé.
    check(&store, probe, &[]).unwrap();
    assert_eq!(financial_effects(&store), (0, 0, 0));
    let at_limit = MicrosAmount::new(100);
    let global = account(
        &store,
        0xf012_00f1,
        BudgetScopeType::Global,
        "global",
        at_limit,
    );
    let scoped = account(
        &store,
        0xf012_00f2,
        BudgetScopeType::Project,
        &project.to_string(),
        at_limit,
    );
    let per_provider = account(
        &store,
        0xf012_00f3,
        BudgetScopeType::Provider,
        &record.context.profile.provider_id,
        at_limit,
    );
    for id in [global, scoped, per_provider] {
        set_spent(&store, id, at_limit);
    }
    // Chaque compte applicable exactement à sa limite : aucune réservation, aucun débit.
    check(&store, probe, &[]).unwrap();
    assert_eq!(financial_effects(&store), (0, 0, 0));
    for id in [global, scoped, per_provider] {
        let snapshot = store.budget_account(id).unwrap();
        assert_eq!(
            (snapshot.reserved_micros, snapshot.spent_micros),
            (MicrosAmount::ZERO, at_limit)
        );
    }
}

// T-F012-006 / AC-F012-011 / REQ-MODEL-006 : refus dès qu'un compte applicable dépasse sa limite.
#[test]
fn t_f012_006_local_configured_probe_refuses_an_account_already_beyond_its_limit() {
    let (store, record, _directory) = local_bench();
    let probe = record.context.probe_id;
    let project = record.context.project_id.unwrap();
    let limit = MicrosAmount::new(1);
    let global = account(
        &store,
        0xf012_00f6,
        BudgetScopeType::Global,
        "global",
        limit,
    );
    let scoped = account(
        &store,
        0xf012_00f7,
        BudgetScopeType::Project,
        &project.to_string(),
        limit,
    );
    let per_provider = account(
        &store,
        0xf012_00f8,
        BudgetScopeType::Provider,
        &record.context.profile.provider_id,
        limit,
    );
    for overrun in [global, scoped, per_provider] {
        for id in [global, scoped, per_provider] {
            set_spent(&store, id, limit);
        }
        // Seul ce compte est au-delà de sa limite.
        set_spent(&store, overrun, MicrosAmount::new(2));
        let outcome = check(&store, probe, &[]);
        assert!(
            matches!(&outcome, Err(StoreError::BudgetExhausted { account_id }) if account_id == &overrun.to_string()),
            "{outcome:?}"
        );
        assert_eq!(financial_effects(&store), (0, 0, 0));
    }
    // Les fonds réservés pour une autre action comptent aussi après baisse de la limite.
    for id in [global, scoped, per_provider] {
        set_spent(&store, id, limit);
    }
    set_reserved(&store, scoped, MicrosAmount::new(2));
    assert!(matches!(
        check(&store, probe, &[]),
        Err(StoreError::BudgetExhausted { account_id }) if account_id == scoped.to_string()
    ));
    // De retour sous toutes les limites, la sonde redevient admissible à coût nul.
    set_reserved(&store, scoped, MicrosAmount::ZERO);
    check(&store, probe, &[]).unwrap();
    assert_eq!(financial_effects(&store), (0, 0, 0));
}

// F012-R01 : une enveloppe insuffisante (ex. 50 µUSD pour ceil(32 * 2_000_000 / 1e6) = 64 µUSD)
// est refusée avant toute admission ou réservation ; la borne exacte (64 µUSD) est admise une
// seule fois et réserve la borne calculée, y compris avec coût d'entrée et appels multiples.
fn configure_priced_profile_with_rates(
    store: &UnleashStore,
    caller: &CallerAuthority,
    project: ProjectId,
    input_rate: u64,
    cached_input_rate: Option<u64>,
    cache_write_rate: Option<u64>,
    output_rate: u64,
) {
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
                    "currency":"USD",
                    "input_micros_per_million":input_rate,
                    "cached_input_micros_per_million":cached_input_rate,
                    "cache_write_micros_per_million":cache_write_rate,
                    "output_micros_per_million":output_rate,
                    "observed_at_ms":0,
                    "valid_until_ms":120_000,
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
            0xf012_8801,
        ))
        .unwrap();
}

fn configure_priced_profile_with_input_rate(
    store: &UnleashStore,
    caller: &CallerAuthority,
    project: ProjectId,
    input_rate: u64,
) {
    configure_priced_profile_with_rates(store, caller, project, input_rate, None, None, 2_000_000);
}

fn issue_scoped_mandate_for_r01(
    store: &UnleashStore,
    caller: &CallerAuthority,
    project: ProjectId,
    limits: ProviderTestLimits,
    seq: u128,
) -> unleash_domain::ReceiptId {
    generation_fixture::scoped_generation_policy(
        store,
        caller,
        Some(project),
        ProviderProbeMandateChange::Issue(ProviderProbeMandateIssue {
            principal_id: ActorId::new("profile-user").unwrap(),
            profile_id: generation_fixture::PROFILE,
            profile_version: 1,
            phase: ProviderTestPhase::GenerationProbe,
            locality: DataLocality::ApprovedRemote,
            capability_set: vec!["text".to_owned()],
            limits,
            expires_at_ms: TimestampMs::new(30_000),
        }),
        seq,
        Revision::INITIAL,
    )
}

fn prepare_probe_with_limits(
    store: &UnleashStore,
    caller: &CallerAuthority,
    project: ProjectId,
    mandate: unleash_domain::ReceiptId,
    id: u128,
    limits: ProviderTestLimits,
) -> ProviderProbeId {
    let req = TestProviderProfilePayload::try_new(
        generation_fixture::PROFILE.to_string(),
        1,
        ProviderTestPhase::GenerationProbe,
        vec!["text".to_owned()],
        limits,
        DataLocality::ApprovedRemote,
        mandate.to_string(),
    )
    .unwrap();
    let probe = ProviderProbeId::from_u128(id);
    let cmd = generation_fixture::generation_envelope(store, caller, probe, Some(project), &req);
    store
        .commit_provider_generation_preparation(&cmd, caller)
        .unwrap();
    store
        .commit_provider_generation_authorizing(&cmd, caller, generation_fixture::first_phase)
        .unwrap()
        .unwrap();
    probe
}

fn assert_worst_case_exceeding_envelope_is_refused() {
    let (store, caller, _pool, _dir) = open_bench("f012-r01-too-small");
    let project = ProjectId::from_u128(0xf012_8810);
    insert_project(&store, project);
    configure_priced_profile_with_input_rate(&store, &caller, project, 0);
    let global = account(
        &store,
        0xf012_8811,
        BudgetScopeType::Global,
        "global",
        MicrosAmount::new(50),
    );
    account(
        &store,
        0xf012_8812,
        BudgetScopeType::Project,
        &project.to_string(),
        MicrosAmount::new(50),
    );
    let too_low = ProviderTestLimits::new(1_000, 1, 32, MicrosAmount::new(50));
    let mandate =
        issue_scoped_mandate_for_r01(&store, &caller, project, too_low.clone(), 0xf012_8813);
    let request = TestProviderProfilePayload::try_new(
        generation_fixture::PROFILE.to_string(),
        1,
        ProviderTestPhase::GenerationProbe,
        vec!["text".to_owned()],
        too_low,
        DataLocality::ApprovedRemote,
        mandate.to_string(),
    )
    .unwrap();
    let probe = ProviderProbeId::from_u128(0xf012_8814);
    let cmd =
        generation_fixture::generation_envelope(&store, &caller, probe, Some(project), &request);
    let refused = store.commit_provider_generation_preparation(&cmd, &caller);
    assert!(matches!(
        refused,
        Err(StoreError::InvalidArgument {
            reason: Some(unleash_protocol::ReasonCode::BudgetExhausted),
            ..
        })
    ));
    assert_eq!(financial_effects(&store), (0, 0, 0));
    assert_eq!(
        store.budget_account(global).unwrap().reserved_micros,
        MicrosAmount::ZERO
    );
}

fn assert_multi_call_bound(
    store: &UnleashStore,
    caller: &CallerAuthority,
    project: ProjectId,
    mandate: unleash_domain::ReceiptId,
) {
    // `max_calls = 2` double le plafond par appel -> 128 µUSD > enveloppe 100 refusée.
    let two_calls_low = ProviderTestLimits::new(1_000, 2, 32, MicrosAmount::new(100));
    let req_2 = TestProviderProfilePayload::try_new(
        generation_fixture::PROFILE.to_string(),
        1,
        ProviderTestPhase::GenerationProbe,
        vec!["text".to_owned()],
        two_calls_low,
        DataLocality::ApprovedRemote,
        mandate.to_string(),
    )
    .unwrap();
    let cmd_3 = generation_fixture::generation_envelope(
        store,
        caller,
        ProviderProbeId::from_u128(0xf012_8826),
        Some(project),
        &req_2,
    );
    assert!(matches!(
        store.commit_provider_generation_preparation(&cmd_3, caller),
        Err(StoreError::InvalidArgument {
            reason: Some(unleash_protocol::ReasonCode::BudgetExhausted),
            ..
        })
    ));

    let two_calls_ok = ProviderTestLimits::new(1_000, 2, 32, MicrosAmount::new(128));
    let probe4 =
        prepare_probe_with_limits(store, caller, project, mandate, 0xf012_8827, two_calls_ok);
    let prop4 = store
        .provider_probe_budget_proposal(probe4)
        .unwrap()
        .unwrap();
    assert_eq!(
        prop4.charges.first().unwrap().max_micros,
        MicrosAmount::new(128)
    );
}

#[test]
fn t_f012_r01_worst_case_cost_bound_enforced_before_dispatch_and_under_concurrency() {
    // 1. Cas critique : 32 * 2_000_000 = 64 µUSD > enveloppe 50 µUSD -> refus total avant effets.
    assert_worst_case_exceeding_envelope_is_refused();

    // 2. Frontière exacte (64 == 64), coût d'entrée non nul, multi-appel et concurrence.
    let (store, caller, _pool, _dir) = open_bench("f012-r01-exact-boundary");
    let project = ProjectId::from_u128(0xf012_8820);
    insert_project(&store, project);
    configure_priced_profile_with_input_rate(&store, &caller, project, 0);
    let exact_64 = ProviderTestLimits::new(1_000, 1, 32, MicrosAmount::new(64));
    let wide_limits = ProviderTestLimits::new(1_000, 3, 32, MicrosAmount::new(200));
    let mandate = issue_scoped_mandate_for_r01(&store, &caller, project, wide_limits, 0xf012_8821);
    let global = account(
        &store,
        0xf012_8822,
        BudgetScopeType::Global,
        "global",
        MicrosAmount::new(100),
    );
    let scoped = account(
        &store,
        0xf012_8823,
        BudgetScopeType::Project,
        &project.to_string(),
        MicrosAmount::new(100),
    );
    let probe1 = prepare_probe_with_limits(
        &store,
        &caller,
        project,
        mandate,
        0xf012_8824,
        exact_64.clone(),
    );
    let probe2 =
        prepare_probe_with_limits(&store, &caller, project, mandate, 0xf012_8825, exact_64);
    let prop1 = store
        .provider_probe_budget_proposal(probe1)
        .unwrap()
        .unwrap();
    let prop2 = store
        .provider_probe_budget_proposal(probe2)
        .unwrap()
        .unwrap();
    assert_eq!(
        prop1.charges.first().unwrap().max_micros,
        MicrosAmount::new(64)
    );
    assert_eq!(
        prop2.charges.first().unwrap().max_micros,
        MicrosAmount::new(64)
    );

    let store_ref = &store;
    let outcomes = std::thread::scope(|scope| {
        let h1 = scope.spawn(move || reserve_on_writer(store_ref, probe1, &prop1));
        let h2 = scope.spawn(move || reserve_on_writer(store_ref, probe2, &prop2));
        vec![h1.join().unwrap(), h2.join().unwrap()]
    });
    let successes = outcomes.iter().filter(|res| res.is_ok()).count();
    let exhausted = outcomes
        .iter()
        .filter(|res| matches!(res, Err(StoreError::BudgetExhausted { .. })))
        .count();
    assert_eq!((successes, exhausted), (1, 1));
    assert_eq!(
        store.budget_account(global).unwrap().reserved_micros,
        MicrosAmount::new(64)
    );
    assert_eq!(
        store.budget_account(scoped).unwrap().reserved_micros,
        MicrosAmount::new(64)
    );

    assert_multi_call_bound(&store, &caller, project, mandate);
}

fn assert_worst_case_overflow_rejected(
    store_with_live_probe: &UnleashStore,
    probe: ProviderProbeId,
) {
    let (ov_store, ov_caller, _ov_pool, _ov_dir) = open_bench("f012-r01-overflow");
    let ov_proj = ProjectId::from_u128(0xf012_8840);
    insert_project(&ov_store, ov_proj);
    let max_wire_price = 9_007_199_254_740_991_u64;
    configure_priced_profile_with_rates(
        &ov_store,
        &ov_caller,
        ov_proj,
        max_wire_price,
        None,
        None,
        max_wire_price,
    );
    let ov_limits = ProviderTestLimits::new(1_000, 3, 512, MicrosAmount::new(100_000));
    let ov_mandate = issue_scoped_mandate_for_r01(
        &ov_store,
        &ov_caller,
        ov_proj,
        ov_limits.clone(),
        0xf012_8841,
    );
    let ov_req = TestProviderProfilePayload::try_new(
        generation_fixture::PROFILE.to_string(),
        1,
        ProviderTestPhase::GenerationProbe,
        vec!["text".to_owned()],
        ov_limits,
        DataLocality::ApprovedRemote,
        ov_mandate.to_string(),
    )
    .unwrap();
    let ov_probe = ProviderProbeId::from_u128(0xf012_8842);
    let ov_cmd = generation_fixture::generation_envelope(
        &ov_store,
        &ov_caller,
        ov_probe,
        Some(ov_proj),
        &ov_req,
    );
    let ov_err = ov_store.commit_provider_generation_preparation(&ov_cmd, &ov_caller);
    assert!(matches!(
        ov_err,
        Err(StoreError::InvalidArgument {
            reason: Some(unleash_protocol::ReasonCode::BudgetExhausted),
            ..
        })
    ));

    // Vérifier aussi la protection arithmétique contre dépassement i64::MAX / u64::MAX
    // dans `remote_probe_worst_case_micros` directement.
    let mut prep = store_with_live_probe
        .inspect_provider_probe(probe)
        .unwrap()
        .unwrap()
        .context
        .preparation;
    prep.limits.max_calls = u64::MAX;
    let cfg = store_with_live_probe.config().clone();
    let arith_err = store_with_live_probe
        .read_snapshot(|conn, _| super::remote_probe_worst_case_micros(conn, &cfg, &prep))
        .unwrap_err();
    assert!(matches!(
        arith_err,
        StoreError::InvalidArgument {
            reason: Some(unleash_protocol::ReasonCode::BudgetExhausted),
            ..
        }
    ));
}

#[test]
fn t_f012_r01_nonzero_input_rate_cache_rates_and_checked_overflow() {
    let (store, caller, _pool, _dir) = open_bench("f012-r01-nonzero-input-cache");
    let project = ProjectId::from_u128(0xf012_8830);
    insert_project(&store, project);
    configure_priced_profile_with_rates(
        &store,
        &caller,
        project,
        500_000,
        Some(800_000),
        Some(1_000_000),
        2_000_000,
    );
    account(
        &store,
        0xf012_8831,
        BudgetScopeType::Global,
        "global",
        MicrosAmount::new(10_000),
    );
    account(
        &store,
        0xf012_8832,
        BudgetScopeType::Project,
        &project.to_string(),
        MicrosAmount::new(10_000),
    );
    let wide = ProviderTestLimits::new(1_000, 3, 10, MicrosAmount::new(10_000));
    let mandate = issue_scoped_mandate_for_r01(&store, &caller, project, wide, 0xf012_8833);
    let limits = ProviderTestLimits::new(1_000, 2, 10, MicrosAmount::new(1_000));
    let probe = prepare_probe_with_limits(&store, &caller, project, mandate, 0xf012_8834, limits);
    let inspected = store.inspect_provider_probe(probe).unwrap().unwrap();
    let body_bytes: u64 = store
        .read_snapshot(|conn, _| {
            let len: i64 = conn.query_row(
                "SELECT byte_length FROM object_records WHERE object_hash=?1 AND state='live'",
                [inspected
                    .context
                    .preparation
                    .payload_manifest_hash
                    .to_string()],
                |r| r.get(0),
            )?;
            Ok(u64::try_from(len).unwrap())
        })
        .unwrap();
    assert!(body_bytes > 0);
    // worst_input_rate = max(500_000, 800_000, 1_000_000) = 1_000_000
    // per_call = ceil((body_bytes * 1_000_000 + 10 * 2_000_000) / 1_000_000)
    let expected_per_call =
        (u128::from(body_bytes) * 1_000_000 + 10_u128 * 2_000_000).div_ceil(1_000_000);
    let expected_total = u64::try_from(expected_per_call * 2).unwrap();
    let prop = store
        .provider_probe_budget_proposal(probe)
        .unwrap()
        .unwrap();
    assert_eq!(
        prop.charges.first().unwrap().max_micros,
        MicrosAmount::new(expected_total)
    );
    assert!(
        expected_total > 40,
        "non-zero cache-write rate must contribute to bound"
    );

    assert_worst_case_overflow_rejected(&store, probe);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Test bout-en-bout de résolution tarifaire ProviderPricing::Catalog"
)]
fn t_cdx_unl_022_catalog_pricing_resolves_for_remote_probe_and_chat() {
    use crate::provider_profiles::{
        ProviderCatalogBinding, ProviderCatalogSource, ProviderProfileConfiguration,
        resolve_effective_price,
    };
    use unleash_protocol::{
        InlineProviderPrice, ProviderPricingStalePolicy, SetProviderProfilePayload,
        canonical_sha256, canonicalize_to_vec,
    };

    let dir = local_test_dir("cdx022-catalog-price").unwrap();
    let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
    let valid_until_ms = 1_804_377_600_000_u64;
    let entry_price = InlineProviderPrice {
        currency: "USD".to_owned(),
        input_micros_per_million: Some(2_500_000),
        output_micros_per_million: Some(10_000_000),
        cached_input_micros_per_million: Some(1_250_000),
        cache_write_micros_per_million: None,
        observed_at_ms: 1_796_601_600_000,
        valid_until_ms,
        source_url: Some("https://openai.com/api/pricing".to_owned()),
    };
    let catalog_doc = serde_json::json!({
        "catalog_id": "ovpt.unleash.catalog",
        "catalog_version": "2026.12.adr28.v1",
        "entries": [
            {
                "provider_kind": "openai",
                "model_id": "gpt-6-luna",
                "price": entry_price
            },
            {
                "provider_kind": "ollama",
                "model_id": "llama3",
                "price": null
            }
        ]
    });
    let cat_bytes = canonicalize_to_vec(&catalog_doc).unwrap();
    let cat_digest = canonical_sha256(&catalog_doc).unwrap();
    let priced_entry_digest = canonical_sha256(catalog_doc.pointer("/entries/0").unwrap()).unwrap();
    let unpriced_entry_digest =
        canonical_sha256(catalog_doc.pointer("/entries/1").unwrap()).unwrap();

    let pin = store
        .prepare_object(crate::PrepareObjectRequest {
            object_hash: cat_digest,
            byte_length: u64::try_from(cat_bytes.len()).unwrap(),
            media_type: "application/json".to_owned(),
            owner_kind: "provider_profile".to_owned(),
            owner_id: "cdx022-cat".to_owned(),
        })
        .unwrap();
    store.write_prepared_object_bytes(&pin, &cat_bytes).unwrap();
    store
        .publish_owned_object_reference(crate::PublishObjectReferenceRequest {
            pin_id: pin.pin_id,
            object_hash: cat_digest,
            object_generation: pin.object_generation,
            owner_kind: "provider_profile".to_owned(),
            owner_id: "cdx022-cat".to_owned(),
            source_field: "catalog".to_owned(),
        })
        .unwrap();

    let mk_cfg = |entry_digest: unleash_domain::Sha256Digest, pointer: &str| {
        let payload: SetProviderProfilePayload = serde_json::from_value(serde_json::json!({
            "provider_kind": "openai",
            "dialect": { "kind": "openai_responses", "version": 1 },
            "endpoint": "https://api.openai.com/v1",
            "model": "gpt-6-luna",
            "locality": "approved_remote",
            "server_management": "user_managed",
            "declared_capabilities": ["text"],
            "auth": { "kind": "secret_ref", "secret_ref": "secret-cdx-022" },
            "pricing": {
                "kind": "catalog",
                "catalog_id": "ovpt.unleash.catalog",
                "catalog_version": "2026.12.adr28.v1",
                "catalog_digest": cat_digest.as_prefixed_str(),
                "entry_digest": entry_digest.as_prefixed_str(),
                "stale_policy": "warn"
            },
            "limits": {
                "max_inflight": 2,
                "connect_timeout_ms": 5_000,
                "queue_timeout_ms": 10_000,
                "load_timeout_ms": 10_000,
                "first_token_timeout_ms": 15_000,
                "generation_timeout_ms": 30_000
            }
        }))
        .unwrap();
        ProviderProfileConfiguration {
            schema_version: 1,
            profile_id: uuid::Uuid::from_u128(0xCD22_0001),
            profile_version: 1,
            project_id: None,
            payload,
            secret_binding: None,
            catalog_binding: Some(ProviderCatalogBinding {
                catalog_id: "ovpt.unleash.catalog".to_owned(),
                catalog_version: "2026.12.adr28.v1".to_owned(),
                catalog_digest: cat_digest,
                content_object_hash: cat_digest,
                entry_json_pointer: pointer.to_owned(),
                source: ProviderCatalogSource::OvptRelease,
                published_at_ms: unleash_domain::TimestampMs::new(1_796_601_600_000),
                valid_until_ms: unleash_domain::TimestampMs::new(
                    i64::try_from(valid_until_ms).unwrap(),
                ),
                imported_at_ms: unleash_domain::TimestampMs::new(1_796_601_600_000),
            }),
        }
    };

    let cfg_ref = store.config().clone();
    let priced_cfg = mk_cfg(priced_entry_digest, "/entries/0");
    let resolved = store
        .read_snapshot(|conn, _| resolve_effective_price(conn, &cfg_ref, &priced_cfg))
        .unwrap()
        .expect(
            "CDX-UNL-022: ProviderPricing::Catalog must resolve its pinned InlineProviderPrice",
        );
    assert_eq!(resolved.0, entry_price);
    assert_eq!(resolved.1, ProviderPricingStalePolicy::Warn);

    let unpriced_cfg = mk_cfg(unpriced_entry_digest, "/entries/1");
    let unpriced = store
        .read_snapshot(|conn, _| resolve_effective_price(conn, &cfg_ref, &unpriced_cfg))
        .unwrap();
    assert!(
        unpriced.is_none(),
        "catalog entry with price: null stays unknown"
    );

    let tampered_cfg = mk_cfg(
        unleash_domain::Sha256Digest::from_bytes(b"tampered"),
        "/entries/0",
    );
    let err = store
        .read_snapshot(|conn, _| resolve_effective_price(conn, &cfg_ref, &tampered_cfg))
        .unwrap_err();
    assert!(matches!(err, StoreError::InvariantViolation(_)));
}

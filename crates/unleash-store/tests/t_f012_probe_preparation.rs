// SPDX-License-Identifier: Apache-2.0
//! T-F012-006/009/014/018 : reçu, contexte, origine et admission réels dans `SQLite`.
//! Contrat courant : profil configuré (UUID), mandat exact, manifeste puis placement.
#![expect(
    clippy::unwrap_used,
    reason = "Fixtures synthétiques, sans réseau ni secret, et assertions de contrat"
)]

use serde_json::json;
use std::collections::BTreeMap;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use unleash_domain::{
    AccountId, ActionOrigin, ActorId, AuthorityGeneration, CommandId, DataLocality, Fence,
    MicrosAmount, ModelPolicy, PoolId, ProjectId, ProviderProbeId, ReceiptId, RequestId, Revision,
    Sha256Digest, TimestampMs,
};
use unleash_protocol::{
    CommandEnvelope, ProviderDialectKind, ProviderTestLimits, ProviderTestPhase, ReasonCode,
    ReceiptState, TestProviderProfilePayload, canonical_sha256, canonicalize_to_vec,
};
use unleash_store as fixture_store;
use unleash_store::{
    AdmissionDecision, AdmissionEligibilityObservation, AdmissionOutcome, AdmissionSnapshotToken,
    AdmissionUnit, AdmissionUrgency, BrokerPhase, BrokerPhaseCommit, BrokerPhaseRequest,
    BudgetAccountCharge, BudgetReservationRequest, BudgetScopeType, CallerAuthority, CallerRole,
    CommandMutation, CommitOutcome, CutpointObserver, NoopCutpointObserver, PolicyIsolationMode,
    PreparedProviderProbe, PricingCheckStatus, ProviderProbeMandateChange,
    ProviderProbeMandateIssue, ProviderProfileConfiguration, StoreConfig, StoreCutpoint,
    StoreError, UnleashStore, WriteCriticality,
};
use unleash_testkit::{DeterministicIdGenerator, ManualClock, local_test_dir};
use uuid::Uuid;

#[allow(
    dead_code,
    reason = "Some generation helpers are exercised in the placement suite"
)]
#[path = "support/provider_probe_generation_fixture.rs"]
mod generation_fixture;
use generation_fixture::{OBSERVER, PROFILE, actor, local_generation_envelope, publish};

const PROBE: ProviderProbeId = ProviderProbeId::from_u128(1001);

fn phase(record: &PreparedProviderProbe) -> BrokerPhaseRequest {
    generation_fixture::first_phase(record, PolicyIsolationMode::Standard).unwrap()
}

fn caller() -> CallerAuthority {
    CallerAuthority {
        actor_id: actor(),
        role: CallerRole::HumanOperator,
    }
}

fn mandate(store: &UnleashStore, caller: &CallerAuthority) -> ReceiptId {
    generation_fixture::generation_permission(store, caller)
}

/// Profil configuré, pool et principaux du contrat courant de préparation.
fn fixture(
    cutpoints: Arc<dyn CutpointObserver>,
    project: Option<ProjectId>,
) -> (UnleashStore, StoreConfig, PoolId, impl std::fmt::Debug) {
    let directory = local_test_dir("f012-probe-preparation").unwrap();
    let mut config = StoreConfig::new(directory.path());
    config.clock = Arc::new(ManualClock::new(0));
    config.id_generator = Arc::new(DeterministicIdGenerator::new(0x0F01_2014));
    config.cutpoints = cutpoints;
    let store = UnleashStore::open(config.clone()).unwrap();
    for (principal, kind, subject) in [
        ("profile-user", "user", "user:profile"),
        ("other-principal", "user", "user:other"),
        ("probe-observer", "system", "system:probe-observer"),
        (OBSERVER, "system", OBSERVER),
    ] {
        store.register_principal(principal, kind, subject).unwrap();
    }
    let pool = generation_fixture::initialize_pool(&store, &caller());
    if let Some(project) = project {
        store
            .execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
                tx.execute(
                    "INSERT INTO projects(project_id,name,state,revision,created_at_ms)
                     VALUES(?1,'probe-project','active',0,?2)",
                    rusqlite::params![project.to_string(), now.as_i64()],
                )?;
                Ok(())
            })
            .unwrap();
    }
    let profile = generation_fixture::managed_profile(
        &store,
        PROFILE,
        project,
        ProviderDialectKind::OpenaiChatCompletions,
    );
    store
        .commit_command(generation_fixture::request(&store, profile, 10))
        .unwrap();
    (store, config, pool, directory)
}

fn authorizing(
    store: &UnleashStore,
    caller: &CallerAuthority,
    command: &CommandEnvelope,
) -> Result<Option<BrokerPhaseCommit>, StoreError> {
    store.commit_provider_generation_authorizing(command, caller, generation_fixture::first_phase)
}

/// Prépare puis journalise `Authorizing` sous le profil configuré et son mandat exact.
fn prepare(
    store: &UnleashStore,
    caller: &CallerAuthority,
    project: Option<ProjectId>,
    mandate: ReceiptId,
    probe: ProviderProbeId,
) -> (CommandEnvelope, PreparedProviderProbe) {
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
    let command = generation_fixture::generation_envelope(store, caller, probe, project, &payload);
    store
        .commit_provider_generation_preparation(&command, caller)
        .unwrap();
    authorizing(store, caller, &command).unwrap().unwrap();
    let record = store.inspect_provider_probe(probe).unwrap().unwrap();
    (command, record)
}

/// Place la sonde sur le serveur managé synthétique de boucle locale.
fn place(
    store: &UnleashStore,
    caller: &CallerAuthority,
    command: &CommandEnvelope,
    record: &PreparedProviderProbe,
) -> Uuid {
    let fact = generation_fixture::generation_placement_observation(store, record);
    store
        .adopt_provider_generation_placement(
            command,
            caller,
            generation_fixture::publish_generation_placement(store, &fact),
        )
        .unwrap()
}

fn set_spent(store: &UnleashStore, account: AccountId, spent: u64) {
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
            tx.execute(
                "UPDATE budget_accounts SET spent_micros=?2 WHERE account_id=?1",
                rusqlite::params![account.to_string(), i64::try_from(spent).unwrap()],
            )?;
            Ok(())
        })
        .unwrap();
}

/// Configure un compte `USD` de la portée et de la limite données.
fn configure_account(
    store: &UnleashStore,
    id: AccountId,
    scope: BudgetScopeType,
    scope_id: &str,
    limit: MicrosAmount,
) {
    store
        .upsert_budget_account(id, scope, scope_id, "USD", limit)
        .unwrap();
}

/// Budget exact pour le reste de la préparation, sur les comptes chargés donnés.
fn frozen_budget(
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

/// Décision d'admission d'une sonde, sans déficit, avec les budgets proposés.
fn admission(
    unit: AdmissionUnit,
    project: Option<ProjectId>,
    budgets: Vec<BudgetReservationRequest>,
) -> AdmissionDecision {
    AdmissionDecision::Admit {
        unit,
        deficit_deltas: BTreeMap::from([(project, 0)]),
        consecutive_controls: 0,
        budgets,
    }
}

fn next_evidence() -> Uuid {
    static NEXT: AtomicU64 = AtomicU64::new(0x_f012_e000);
    Uuid::from_u128(u128::from(NEXT.fetch_add(1, Ordering::Relaxed)))
}

/// Pose l'éligibilité de la sonde par un observateur, sans passer par l'observateur de
/// placement : sert à exercer le dernier rempart de l'écrivain d'admission.
fn pose_eligibility(
    store: &UnleashStore,
    pool: PoolId,
    record: &PreparedProviderProbe,
    observer: &str,
    object_hash: Sha256Digest,
) -> AdmissionSnapshotToken {
    let unit = AdmissionUnit::Probe(record.context.probe_id);
    let snapshot = store.execution_admission_snapshot(pool).unwrap();
    let candidate = snapshot.queued.iter().find(|row| row.unit == unit).unwrap();
    store
        .record_admission_eligibility(AdmissionEligibilityObservation {
            evidence_id: next_evidence(),
            observer_principal_id: observer.to_owned(),
            object_hash,
            unit,
            unit_revision: candidate.revision,
            source_revision: snapshot.source_revision,
            authority_generation: snapshot.authority_generation,
            daemon_epoch: snapshot.daemon_epoch,
            valid_until: record.context.deadline,
            urgency: AdmissionUrgency::Ordinary,
        })
        .unwrap();
    store.execution_admission_snapshot(pool).unwrap().token
}

/// Éligibilité d'un observateur tiers, sans lien avec le placement : l'écrivain d'admission
/// refuse avant même de valider la preuve de placement.
fn pose_outside_eligibility(
    store: &UnleashStore,
    pool: PoolId,
    record: &PreparedProviderProbe,
) -> AdmissionSnapshotToken {
    pose_eligibility(
        store,
        pool,
        record,
        "probe-observer",
        record.context.preparation.capability_snapshot_hash,
    )
}

/// Éligibilité exacte du placement, posée directement : l'observateur de placement ne
/// l'aurait pas accordée, puisqu'il consulte le budget avant de l'inscrire ; l'écrivain
/// d'admission est alors seul à refuser.
fn pose_placement_eligibility(
    store: &UnleashStore,
    pool: PoolId,
    record: &PreparedProviderProbe,
) -> AdmissionSnapshotToken {
    let fact = generation_fixture::generation_placement_observation(store, record);
    let object_hash = Sha256Digest::from_bytes(&canonicalize_to_vec(&fact).unwrap());
    pose_eligibility(store, pool, record, OBSERVER, object_hash)
}

/// Profil distant tarifié (version 2) : `approved_remote`, prix déclaré valable sur la fenêtre.
fn configure_remote_profile(store: &UnleashStore) {
    configure_remote_profile_with_dialect(store, 1);
}

fn configure_remote_profile_with_dialect(store: &UnleashStore, dialect_version: u64) {
    let mut preparation = generation_fixture::prepare(store, 2, None, "exact-model");
    let mut payload = serde_json::to_value(&preparation.configuration.payload).unwrap();
    for (field, value) in [
        ("provider_kind", json!("openai_compatible")),
        (
            "dialect",
            json!({"kind": "openai_chat_completions", "version": dialect_version}),
        ),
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
    preparation.content_object_hash = publish(store, &preparation.configuration);
    store
        .commit_command(generation_fixture::request(store, preparation, 20))
        .unwrap();
}

fn counts(store: &UnleashStore) -> (i64, i64, i64, i64, i64, i64) {
    store
        .read_snapshot(|conn, _| {
            Ok((
                conn.query_row("SELECT COUNT(*) FROM provider_probes", [], |r| r.get(0))?,
                conn.query_row("SELECT COUNT(*) FROM actions", [], |r| r.get(0))?,
                conn.query_row("SELECT COUNT(*) FROM model_calls", [], |r| r.get(0))?,
                conn.query_row("SELECT COUNT(*) FROM model_call_manifests", [], |r| {
                    r.get(0)
                })?,
                conn.query_row("SELECT COUNT(*) FROM capacity_reservations", [], |r| {
                    r.get(0)
                })?,
                conn.query_row("SELECT COUNT(*) FROM budget_reservations", [], |r| r.get(0))?,
            ))
        })
        .unwrap()
}

fn assert_prepared_identity(
    store: &UnleashStore,
    record: &PreparedProviderProbe,
    outcome: &CommitOutcome,
    mandate: &ReceiptId,
) {
    let context = &record.context;
    assert_eq!(context.command_receipt_id, outcome.receipt().receipt_id);
    assert_eq!(context.actor_id.as_str(), "user:profile");
    assert_eq!(context.principal_id.as_str(), "profile-user");
    assert_eq!(
        context.preparation.requested_profile_id,
        PROFILE.to_string()
    );
    assert_eq!(context.preparation.requested_profile_version, 1);
    assert_eq!(context.preparation.mandate_ref, mandate.to_string());
    let configured = store
        .resolve_provider_profile_snapshot(PROFILE, 1)
        .unwrap()
        .value
        .unwrap();
    assert_eq!(
        context.profile.profile_version_ref,
        configured.profile_version_ref
    );
}

fn assert_autonomous_origin(store: &UnleashStore, record: &PreparedProviderProbe) {
    let (agents, sessions, contexts): (i64, i64, i64) = store
        .read_snapshot(|conn, _| {
            Ok((
                conn.query_row("SELECT COUNT(*) FROM agents", [], |r| r.get(0))?,
                conn.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))?,
                conn.query_row("SELECT COUNT(*) FROM context_manifests", [], |r| r.get(0))?,
            ))
        })
        .unwrap();
    assert_eq!((agents, sessions, contexts), (0, 0, 0));
    let document = serde_json::to_value(&record.context).unwrap();
    assert!(document.get("agent_id").is_none());
    assert!(document.get("session_id").is_none());
    assert_eq!(
        record.model_origin(),
        unleash_store::ModelOrigin::ProviderProbe {
            provider_probe_id: PROBE,
            probe_context_digest: record.context_digest
        }
    );
}

#[test]
fn t_f012_009_authenticated_receipt_context_and_authorizing_replay_are_unique() {
    let (store, _config, pool, _directory) = fixture(Arc::new(NoopCutpointObserver), None);
    let caller = caller();
    let mandate = mandate(&store, &caller);
    let command = local_generation_envelope(&store, &caller, PROBE, mandate);
    let first = store
        .commit_provider_generation_preparation(&command, &caller)
        .unwrap();
    assert_eq!(first.receipt().state, ReceiptState::Accepted);
    assert_eq!(
        first.receipt().result_ref,
        Some(format!("provider-probe:{PROBE}"))
    );
    let record = store.inspect_provider_probe(PROBE).unwrap().unwrap();
    assert_prepared_identity(&store, &record, &first, &mandate);
    assert_eq!(counts(&store), (1, 0, 0, 0, 0, 0));
    assert!(
        store
            .execution_admission_snapshot(pool)
            .unwrap()
            .queued
            .is_empty()
    );
    let replay = store
        .commit_provider_generation_preparation(&command, &caller)
        .unwrap();
    assert!(matches!(replay, CommitOutcome::IdempotentReplay(_)));
    assert_eq!(replay.receipt(), first.receipt());
    assert_eq!(
        store.inspect_provider_probe(PROBE).unwrap().unwrap(),
        record
    );
    let mut divergent = command.clone();
    divergent
        .payload
        .get_mut("limits")
        .unwrap()
        .as_object_mut()
        .unwrap()
        .insert("max_output_tokens".to_owned(), json!(2));
    assert!(matches!(
        store.commit_provider_generation_preparation(&divergent, &caller),
        Err(StoreError::IdempotencyConflict { .. })
    ));
    let mut second = command.clone();
    second.request_id = RequestId::from_u128(12);
    second.command_id = CommandId::from_u128(12);
    assert!(
        store
            .commit_provider_generation_preparation(&second, &caller)
            .is_err()
    );
    // The full request manifest must be published before Authorizing, not invented.
    let intent = phase(&record);
    assert!(store.commit_broker_phase(intent.clone()).is_err());
    assert_eq!(counts(&store), (1, 0, 0, 0, 0, 0));
    let committed = authorizing(&store, &caller, &command).unwrap().unwrap();
    let manifest = record.request_manifest().unwrap();
    assert_eq!(
        store
            .read_verified_object_bytes(canonical_sha256(&manifest).unwrap())
            .unwrap(),
        canonicalize_to_vec(&manifest).unwrap()
    );
    let replay = store.commit_broker_phase(intent).unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.event_cursor, committed.event_cursor);
    assert_eq!(counts(&store), (1, 1, 1, 1, 0, 0));
    assert_autonomous_origin(&store, &record);
}

struct LoseIntentAck(AtomicBool);
impl CutpointObserver for LoseIntentAck {
    fn hit(&self, point: StoreCutpoint) -> Result<(), StoreError> {
        if point == StoreCutpoint::C3AfterBrokerIntentCommit && self.0.swap(false, Ordering::AcqRel)
        {
            return Err(StoreError::CutpointInjected {
                cutpoint: "C3".to_owned(),
                message: "probe durable intent acknowledgement lost".to_owned(),
            });
        }
        Ok(())
    }
}

#[test]
fn t_f012_009_lost_authorizing_ack_replays_the_same_relation_but_not_after_restart() {
    let failure = Arc::new(LoseIntentAck(AtomicBool::new(false)));
    let (store, _config, _pool, _directory) = fixture(failure.clone(), None);
    let caller = caller();
    let mandate = mandate(&store, &caller);
    let command = local_generation_envelope(&store, &caller, PROBE, mandate);
    store
        .commit_provider_generation_preparation(&command, &caller)
        .unwrap();
    let record = store.inspect_provider_probe(PROBE).unwrap().unwrap();
    let intent = phase(&record);
    failure.0.store(true, Ordering::Release);
    assert!(matches!(
        authorizing(&store, &caller, &command),
        Err(StoreError::CutpointInjected { .. })
    ));
    assert_eq!(counts(&store), (1, 1, 1, 1, 0, 0));
    // La relation durable est rejouée sans seconde évaluation.
    assert!(authorizing(&store, &caller, &command).unwrap().is_none());
    let replay = store.commit_broker_phase(intent.clone()).unwrap();
    assert!(replay.replayed);
    assert_eq!(counts(&store), (1, 1, 1, 1, 0, 0));
    let store = store.restart_same_lineage().unwrap();
    assert!(matches!(
        store.commit_broker_phase(intent),
        Err(StoreError::StaleFence { .. })
    ));
    assert_eq!(counts(&store), (1, 1, 1, 1, 0, 0));
}

#[test]
fn t_f012_018_restored_preparation_is_history_without_new_authority() {
    let (store, config, _pool, _directory) = fixture(Arc::new(NoopCutpointObserver), None);
    let caller = caller();
    let mandate = mandate(&store, &caller);
    let command = local_generation_envelope(&store, &caller, PROBE, mandate);
    store
        .commit_provider_generation_preparation(&command, &caller)
        .unwrap();
    let record = store.inspect_provider_probe(PROBE).unwrap().unwrap();
    let portable = config.data_root.join("portable-probe-fixture");
    store
        .prepare_backup(unleash_store::PrepareBackupRequest {
            destination_dir: portable.clone(),
            retention_tier: unleash_store::BackupRetentionTier::Manual,
            coverage: "db_and_objects".to_owned(),
        })
        .unwrap();
    store.shutdown().unwrap();
    let target = local_test_dir("f012-probe-restored").unwrap();
    let target_config = StoreConfig::new(target.path());
    UnleashStore::restore_backup(
        unleash_store::RestoreBackupRequest {
            backup_dir: portable,
            target_data_root: target.path().to_owned(),
            actor_id: "user:profile".to_owned(),
            command_id: unleash_domain::CommandId::from_u128(112),
            command_digest: Sha256Digest::from_bytes(b"synthetic restore of prepared probe"),
            source_authority_generation: record.context.authority_generation,
            source_db_unreadable: false,
            source_db_path: Some(config.db_path),
            source_artifacts_dir: Some(config.artifacts_dir),
            neutralizer: Arc::new(unleash_store::EmptyExecutorNeutralizer),
        },
        target_config.clone(),
    )
    .unwrap();
    let restored = UnleashStore::open(target_config).unwrap();
    assert_ne!(
        restored.active_authority_generation().unwrap(),
        record.context.authority_generation
    );
    assert_eq!(
        restored.inspect_provider_probe(PROBE).unwrap().unwrap(),
        record
    );
    let mut intent = phase(&record);
    intent.authority_generation = restored.active_authority_generation().unwrap();
    assert!(matches!(
        restored.commit_broker_phase(intent),
        Err(StoreError::StaleAuthorityGeneration { .. })
    ));
    assert_eq!(counts(&restored), (1, 0, 0, 0, 0, 0));
}

#[test]
fn t_f012_014_preparation_and_authorization_do_not_open_transport_dispatch() {
    use unleash_store::{
        BrokerAuthorizationCause, BrokerAuthorizationDecision, BrokerAuthorizationOutcome,
        BrokerExecutor,
    };
    let (store, _config, _pool, _directory) = fixture(Arc::new(NoopCutpointObserver), None);
    let caller = caller();
    let mandate = mandate(&store, &caller);
    let (_command, record) = prepare(&store, &caller, None, mandate, PROBE);
    let start = phase(&record);
    let BrokerPhase::Authorizing { intent } = &start.phase else {
        panic!("fixture intent");
    };
    let decision = BrokerAuthorizationDecision {
        action_id: intent.action_id,
        evaluation_id: start.evaluation.evaluation_id,
        source_evaluation_id: None,
        decision_ref: "synthetic-allow-probe".to_owned(),
        policy_revision: intent.policy_revision,
        scope_revision: intent.scope_revision,
        payload_digest: intent.payload_digest,
        expiry: Some(intent.action_deadline),
        applied_obligations: vec![],
        fallback_policy_ref: None,
        from_cache: false,
        executor: BrokerExecutor::Unleash,
    };
    let mut authorization = start.clone();
    authorization.expected_revision = store
        .inspect_broker_action(intent.action_id)
        .unwrap()
        .unwrap()
        .revision;
    authorization.phase = BrokerPhase::Authorization {
        action_id: intent.action_id,
        intent_digest: intent.intent_digest,
        outcome: BrokerAuthorizationOutcome::Authorized {
            decision: decision.clone(),
        },
        cause: BrokerAuthorizationCause::Evaluation,
    };
    let committed = store.commit_broker_phase(authorization).unwrap();
    let mut dispatch = start.clone();
    dispatch.expected_revision = committed.revision;
    dispatch.phase = BrokerPhase::Dispatch {
        action_id: intent.action_id,
        intent_digest: intent.intent_digest,
        decision,
        dispatch_id: unleash_domain::DispatchId::from_u128(12_100),
        fence: intent.lineage_fence,
    };
    let result = store.commit_broker_phase(dispatch);
    assert!(
        matches!(result,Err(StoreError::InvalidArgument{message,..}) if message.contains("dispatch probe fermé"))
    );
    let dispatches: i64 = store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row("SELECT COUNT(*) FROM action_dispatches", [], |r| r.get(0))?)
        })
        .unwrap();
    assert_eq!(dispatches, 0);
    assert_eq!(counts(&store), (1, 1, 1, 1, 0, 0));
}

#[test]
// T-F012-006 / AC-F012-006 / REQ-MODEL-006, oracle local. La réservation du budget figé au port
// public d'admission n'est plus atteignable sans placement distant ; elle est tenue sur le
// writer par `provider_probes::budget_tests`. Ici : une sonde locale n'obtient de capacité que
// par le port d'admission, après son placement, et aucune réservation monétaire n'est inventée.
fn t_f012_006_local_probe_capacity_exists_only_after_the_admission_port_without_budget_reservation()
{
    let (store, _config, pool, _directory) = fixture(Arc::new(NoopCutpointObserver), None);
    let caller = caller();
    let mandate = mandate(&store, &caller);
    let command = local_generation_envelope(&store, &caller, PROBE, mandate);
    store
        .commit_provider_generation_preparation(&command, &caller)
        .unwrap();
    let record = store.inspect_provider_probe(PROBE).unwrap().unwrap();
    let before = store.execution_admission_snapshot(pool).unwrap();
    assert!(
        store
            .record_admission_eligibility(AdmissionEligibilityObservation {
                evidence_id: Uuid::from_u128(99),
                observer_principal_id: "probe-observer".to_owned(),
                object_hash: record.context.preparation.capability_snapshot_hash,
                unit: AdmissionUnit::Probe(PROBE),
                unit_revision: Revision::new(1),
                source_revision: before.source_revision,
                authority_generation: before.authority_generation,
                daemon_epoch: before.daemon_epoch,
                valid_until: record.context.deadline,
                urgency: AdmissionUrgency::Ordinary
            })
            .is_err()
    );
    authorizing(&store, &caller, &command).unwrap().unwrap();
    assert_eq!(counts(&store), (1, 1, 1, 1, 0, 0));
    // Authorizing seul laisse la sonde hors de la file d'admission.
    let waiting = store.execution_admission_snapshot(pool).unwrap();
    assert!(waiting.queued.is_empty());
    let account = AccountId::from_u128(4001);
    store
        .upsert_budget_account(
            account,
            BudgetScopeType::Global,
            "global",
            "USD",
            MicrosAmount::new(1_000_000),
        )
        .unwrap();
    place(&store, &caller, &command, &record);
    let ready = store.execution_admission_snapshot(pool).unwrap();
    let unit = AdmissionUnit::Probe(PROBE);
    let available = ready.queued.iter().find(|row| row.unit == unit).unwrap();
    assert!(available.eligibility_evidence.is_some());
    // Le coût figé d'une sonde locale est nul : une proposition tarifée diverge et ne réserve rien.
    let priced = frozen_budget(&record, [(account, MicrosAmount::new(100_000))]);
    let refused = store.commit_execution_admission(pool, ready.token, move |_| {
        Ok(admission(unit, None, vec![priced]))
    });
    assert!(
        matches!(&refused, Err(StoreError::InvalidArgument { reason: None, message }) if message.as_str() == "budget du probe divergent de sa préparation"),
        "{refused:?}"
    );
    assert_eq!(counts(&store), (1, 1, 1, 1, 0, 0));
    // Sans réservation monétaire, la sonde admise détient exactement une place.
    let outcome = store
        .commit_execution_admission(pool, ready.token, move |_| {
            Ok(generation_fixture::admit(unit))
        })
        .unwrap();
    let AdmissionOutcome::Admitted(admitted) = outcome else {
        panic!("probe must be admitted");
    };
    assert_eq!(admitted.unit, unit);
    assert!(admitted.attempt_id.is_none());
    assert_eq!(admitted.lease.fence, Fence::new(1));
    assert_eq!(counts(&store), (1, 1, 1, 1, 1, 0));
    assert_eq!(
        store.budget_account(account).unwrap().reserved_micros,
        MicrosAmount::ZERO
    );
}

#[test]
// T-F012-009 / AC-F012-009 / REQ-MODEL-009 : le profil configuré est immuable ; une nouvelle
// version ne remplace jamais la référence figée d'une sonde préparée.
fn t_f012_009_changed_profile_cannot_become_a_new_admission() {
    let (store, _config, pool, _directory) = fixture(Arc::new(NoopCutpointObserver), None);
    let caller = caller();
    let mandate = mandate(&store, &caller);
    let (command, record) = prepare(&store, &caller, None, mandate, PROBE);
    let frozen = record.context.profile.clone();
    let reference = frozen.profile_version_ref.clone();
    place(&store, &caller, &command, &record);
    // La modification sur place du profil figé est refusée par le schéma courant.
    let changed = store.execute_in_writer_tx(
        WriteCriticality::Critical,
        move |tx, _| {
            tx.execute(
                "UPDATE provider_profiles SET pricing_version='changed-price@2' WHERE profile_version_ref=?1",
                [reference],
            )?;
            Ok(())
        },
    );
    assert!(
        matches!(&changed, Err(StoreError::InvariantViolation(_))),
        "{changed:?}"
    );
    assert_eq!(
        store.inspect_provider_probe(PROBE).unwrap().unwrap(),
        record
    );
    // Une nouvelle version du profil ne devient pas une nouvelle admission de cette sonde.
    let next = generation_fixture::prepare(&store, 2, None, "another-model");
    store
        .commit_command(generation_fixture::request(&store, next, 21))
        .unwrap();
    assert!(
        store
            .resolve_provider_profile_snapshot(PROFILE, 2)
            .unwrap()
            .value
            .is_some()
    );
    let superseded = store.execution_admission_snapshot(pool).unwrap();
    let candidate = superseded
        .queued
        .iter()
        .find(|row| row.unit == AdmissionUnit::Probe(PROBE))
        .unwrap();
    assert!(candidate.eligibility_evidence.is_none());
    let superseded_admission =
        store.commit_execution_admission(pool, superseded.token, move |_| {
            Ok(generation_fixture::admit(AdmissionUnit::Probe(PROBE)))
        });
    assert!(
        matches!(&superseded_admission, Err(StoreError::InvalidArgument { reason: None, message }) if message.as_str() == "éligibilité non observée"),
        "{superseded_admission:?}"
    );
    assert_eq!(counts(&store), (1, 1, 1, 1, 0, 0));
    // Le placement exact se rejoue sur le profil figé : la sonde n'est admise qu'en version 1.
    place(&store, &caller, &command, &record);
    let ready = store.execution_admission_snapshot(pool).unwrap();
    let admitted = store.commit_execution_admission(pool, ready.token, move |_| {
        Ok(generation_fixture::admit(AdmissionUnit::Probe(PROBE)))
    });
    assert!(matches!(admitted, Ok(AdmissionOutcome::Admitted(_))));
    assert_eq!(counts(&store), (1, 1, 1, 1, 1, 0));
    assert_eq!(
        store.inspect_provider_probe(PROBE).unwrap().unwrap(),
        record
    );
    let manifest = record.request_manifest().unwrap();
    let published: serde_json::Value = serde_json::from_slice(
        &store
            .read_verified_object_bytes(canonical_sha256(&manifest).unwrap())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        published.pointer("/provider_profile_version"),
        Some(&json!(frozen.profile_version_ref))
    );
}

#[test]
// T-F012-009 / AC-F012-009 / REQ-MODEL-009 : seconde ligne de défense. Le schéma interdit la
// modification d'un profil configuré et le catalogue est vérifié à l'ouverture. On retire ce
// déclencheur dans la seule base du test et l'on remplace la ligne durable par un contenu
// cohérent, tiré d'une version tarifiée du même modèle, mais différent de l'instantané figé.
// Le writer la refuse au rejeu du placement (digest figé par le mandat) comme à l'admission
// (profil figé relu), avec leur message exact.
fn t_f012_009_divergent_durable_profile_is_refused_before_any_new_admission() {
    let (store, _config, pool, _directory) = fixture(Arc::new(NoopCutpointObserver), None);
    let caller = caller();
    let mandate = mandate(&store, &caller);
    let (command, record) = prepare(&store, &caller, None, mandate, PROBE);
    place(&store, &caller, &command, &record);
    configure_remote_profile(&store);
    // Version tarifiée du même modèle : contenu et colonnes tarifaires cohérents entre eux.
    let json: String = store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT config_json FROM provider_profiles
                 WHERE profile_id=?1 AND profile_version=2",
                [PROFILE.to_string()],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    let mut replacement: ProviderProfileConfiguration = serde_json::from_str(&json).unwrap();
    replacement.profile_version = 1;
    let digest = publish(&store, &replacement).to_string();
    let document = serde_json::to_string(&replacement).unwrap();
    let columns: (String, String, String, Option<i64>, String, String) = store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT provider_id,locality,pricing_version,price_valid_until_ms,
                        source_kind,pricing_stale_policy
                 FROM provider_profiles WHERE profile_id=?1 AND profile_version=2",
                [PROFILE.to_string()],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )?)
        })
        .unwrap();
    let (provider, locality, pricing, until, source, stale) = columns;
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
            tx.execute_batch("DROP TRIGGER configured_provider_profile_immutable")?;
            tx.execute(
                "UPDATE provider_profiles
                 SET provider_id=?2,locality=?3,pricing_version=?4,price_valid_until_ms=?5,
                     source_kind=?6,pricing_stale_policy=?7,config_json=?8,config_digest=?9,
                     config_object_hash=?9
                 WHERE profile_id=?1 AND profile_version=1",
                rusqlite::params![
                    PROFILE.to_string(),
                    provider,
                    locality,
                    pricing,
                    until,
                    source,
                    stale,
                    document,
                    digest
                ],
            )?;
            Ok(())
        })
        .unwrap();
    // Rejeu du placement : le mandat a figé le digest de la configuration d'origine.
    let fact = generation_fixture::generation_placement_observation(&store, &record);
    let refused = store.adopt_provider_generation_placement(
        &command,
        &caller,
        generation_fixture::publish_generation_placement(&store, &fact),
    );
    assert!(
        matches!(&refused, Err(StoreError::NotFound(_))),
        "{refused:?}"
    );
    // Admission : l'écrivain relit le profil figé avant même la preuve de placement.
    let ready = pose_outside_eligibility(&store, pool, &record);
    let denied = store.commit_execution_admission(pool, ready, move |_| {
        Ok(generation_fixture::admit(AdmissionUnit::Probe(PROBE)))
    });
    assert!(
        matches!(&denied, Err(StoreError::InvalidArgument { reason: None, message }) if message.as_str() == "profil du probe changé depuis préparation"),
        "{denied:?}"
    );
    assert_eq!(counts(&store), (1, 1, 1, 1, 0, 0));
    assert_eq!(
        store.inspect_provider_probe(PROBE).unwrap().unwrap(),
        record
    );
}

#[test]
// T-F012-006 / AC-F012-006 / REQ-MODEL-006, dernier rempart de l'écrivain d'admission. Le
// démon propose aujourd'hui un plan vide pour toute sonde ; ces propositions exercent la
// branche tarifiée de l'écrivain, qui refuse tant qu'un compte applicable est au-delà de sa
// limite. L'éligibilité exacte du placement est posée directement : l'observateur ne l'accorde
// pas dans cet état.
fn t_f012_006_omitted_exhausted_project_account_never_bypasses_the_budget() {
    let (store, caller, command, record, pool, project, _directory) = project_probe();
    set_spent(&store, project_account(), 1);
    place(&store, &caller, &command, &record);
    let ready = pose_placement_eligibility(&store, pool, &record);
    // Une proposition qui omet le compte de projet épuisé est refusée avant toute réservation.
    let omitted = frozen_budget(&record, [(global_account(), MicrosAmount::ZERO)]);
    let refused = store.commit_execution_admission(pool, ready, move |_| {
        Ok(admission(
            AdmissionUnit::Probe(PROBE),
            Some(project),
            vec![omitted],
        ))
    });
    assert!(
        matches!(&refused, Err(StoreError::InvalidArgument { reason: None, message }) if message.as_str() == "ensemble des comptes probe incomplet, dupliqué ou hors portée"),
        "{refused:?}"
    );
    assert_eq!(counts(&store), (1, 1, 1, 1, 0, 0));
    // Une proposition qui le porte est refusée `BudgetExhausted`, sans réservation sur le compte financé.
    let carried = frozen_budget(
        &record,
        [
            (global_account(), MicrosAmount::ZERO),
            (project_account(), MicrosAmount::ZERO),
        ],
    );
    let refused = store.commit_execution_admission(pool, ready, move |_| {
        Ok(admission(
            AdmissionUnit::Probe(PROBE),
            Some(project),
            vec![carried],
        ))
    });
    assert!(
        matches!(&refused, Err(StoreError::BudgetExhausted { account_id }) if *account_id == project_account().to_string()),
        "{refused:?}"
    );
    assert_eq!(counts(&store), (1, 1, 1, 1, 0, 0));
    for account in [global_account(), project_account()] {
        assert_eq!(
            store.budget_account(account).unwrap().reserved_micros,
            MicrosAmount::ZERO
        );
    }
}

fn global_account() -> AccountId {
    AccountId::from_u128(9100)
}

fn project_account() -> AccountId {
    AccountId::from_u128(9101)
}

/// Sonde locale préparée dans un projet, avec un compte global financé et un compte de projet
/// à limite nulle : les deux comptes applicables de son admission.
fn project_probe() -> (
    UnleashStore,
    CallerAuthority,
    CommandEnvelope,
    PreparedProviderProbe,
    PoolId,
    ProjectId,
    impl std::fmt::Debug,
) {
    let project = ProjectId::from_u128(91);
    let (store, _config, pool, directory) = fixture(Arc::new(NoopCutpointObserver), Some(project));
    let caller = caller();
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
    let mandate = generation_fixture::scoped_generation_policy(
        &store,
        &caller,
        Some(project),
        grant,
        9104,
        Revision::INITIAL,
    );
    let (command, record) = prepare(&store, &caller, Some(project), mandate, PROBE);
    configure_account(
        &store,
        global_account(),
        BudgetScopeType::Global,
        "global",
        MicrosAmount::new(1_000_000),
    );
    configure_account(
        &store,
        project_account(),
        BudgetScopeType::Project,
        &project.to_string(),
        MicrosAmount::ZERO,
    );
    (store, caller, command, record, pool, project, directory)
}

#[test]
// T-F012-006 / AC-F012-011 / REQ-MODEL-006, chemin réel d'une sonde locale. L'observateur de
// placement consulte les budgets avant d'accorder l'éligibilité : un compte de projet au-delà de
// sa limite la retient, et l'admission est refusée avant toute décision, sans réservation.
fn t_f012_006_project_account_beyond_its_limit_withholds_the_local_probe_admission() {
    let (store, caller, command, record, pool, project, _directory) = project_probe();
    set_spent(&store, project_account(), 1);
    let unit = AdmissionUnit::Probe(PROBE);
    place(&store, &caller, &command, &record);
    let waiting = store.execution_admission_snapshot(pool).unwrap();
    let candidate = waiting.queued.iter().find(|row| row.unit == unit).unwrap();
    assert!(
        candidate.eligibility_evidence.is_none(),
        "all applicable accounts apply, including an exhausted project"
    );
    let blocked = store.commit_execution_admission(pool, waiting.token, move |_| {
        Ok(admission(unit, Some(project), vec![]))
    });
    assert!(
        matches!(&blocked, Err(StoreError::InvalidArgument { reason: None, message }) if message.as_str() == "éligibilité non observée"),
        "{blocked:?}"
    );
    assert_eq!(counts(&store), (1, 1, 1, 1, 0, 0));
    for account in [global_account(), project_account()] {
        assert_eq!(
            store.budget_account(account).unwrap().reserved_micros,
            MicrosAmount::ZERO
        );
    }
    // De retour à sa limite, la sonde à coût nul est admise sans réservation monétaire.
    set_spent(&store, project_account(), 0);
    place(&store, &caller, &command, &record);
    let ready = store.execution_admission_snapshot(pool).unwrap();
    let available = ready.queued.iter().find(|row| row.unit == unit).unwrap();
    assert!(available.eligibility_evidence.is_some());
    let admitted = store.commit_execution_admission(pool, ready.token, move |_| {
        Ok(admission(unit, Some(project), vec![]))
    });
    assert!(matches!(admitted, Ok(AdmissionOutcome::Admitted(_))));
    assert_eq!(counts(&store), (1, 1, 1, 1, 1, 0));
    for account in [global_account(), project_account()] {
        assert_eq!(
            store.budget_account(account).unwrap().reserved_micros,
            MicrosAmount::ZERO
        );
    }
}

#[test]
// T-F012-018 / AC-F012-018 / REQ-MODEL-018 : « Il contrôle séparément l'acteur et le principal
// actuels » (interfaces.md, « ProviderProbeContext sans agent — R6 »). L'observateur de
// placement refuse de rejouer le placement d'un principal suspendu ; l'écrivain d'admission,
// dernier rempart, rend lui-même `CapabilityDenied` quand une éligibilité est pourtant présente.
fn t_f012_018_suspended_principal_is_rechecked_before_admission() {
    let (store, _config, pool, _directory) = fixture(Arc::new(NoopCutpointObserver), None);
    let caller = caller();
    let mandate = mandate(&store, &caller);
    let (command, record) = prepare(&store, &caller, None, mandate, PROBE);
    place(&store, &caller, &command, &record);
    store
        .execute_in_writer_tx(WriteCriticality::Critical, |tx, now| {
            tx.execute(
                "INSERT INTO subject_suspensions(suspension_id,subject_kind,subject_id,scope_kind,scope_id,status,reason,acted_by_actor,revision,created_at_ms,updated_at_ms) VALUES('probe-suspension','actor','profile-user','global','default','suspended','synthetic fixture','user:profile',1,?1,?1)",
                [now.as_i64()],
            )?;
            Ok(())
        })
        .unwrap();
    // La suspension du principal ferme toute nouvelle éligibilité : le placement ne se rejoue plus.
    let fact = generation_fixture::generation_placement_observation(&store, &record);
    let refused = store.adopt_provider_generation_placement(
        &command,
        &caller,
        generation_fixture::publish_generation_placement(&store, &fact),
    );
    assert!(
        matches!(&refused, Err(StoreError::CapabilityDenied { reason, .. }) if *reason == ReasonCode::SubjectSuspended),
        "principal suspension is distinct from actor suspension : {refused:?}"
    );
    // Sans éligibilité, l'admission n'est pas décidable.
    let waiting = store.execution_admission_snapshot(pool).unwrap();
    let candidate = waiting
        .queued
        .iter()
        .find(|row| row.unit == AdmissionUnit::Probe(PROBE))
        .unwrap();
    assert!(candidate.eligibility_evidence.is_none());
    let undecided = store.commit_execution_admission(pool, waiting.token, move |_| {
        Ok(generation_fixture::admit(AdmissionUnit::Probe(PROBE)))
    });
    assert!(
        matches!(&undecided, Err(StoreError::InvalidArgument { reason: None, message }) if message.as_str() == "éligibilité non observée"),
        "{undecided:?}"
    );
    // Une éligibilité posée malgré la suspension n'obtient que `CapabilityDenied` de l'écrivain.
    let ready = pose_outside_eligibility(&store, pool, &record);
    let posed = store.execution_admission_snapshot(pool).unwrap();
    let candidate = posed
        .queued
        .iter()
        .find(|row| row.unit == AdmissionUnit::Probe(PROBE))
        .unwrap();
    assert!(candidate.eligibility_evidence.is_some());
    let denied = store.commit_execution_admission(pool, ready, move |_| {
        Ok(generation_fixture::admit(AdmissionUnit::Probe(PROBE)))
    });
    assert!(
        matches!(&denied, Err(StoreError::CapabilityDenied { reason, message }) if *reason == ReasonCode::SubjectSuspended && message.as_str() == "sujet du probe suspendu ou révoqué"),
        "{denied:?}"
    );
    assert_eq!(counts(&store), (1, 1, 1, 1, 0, 0));
}

#[test]
// T-F012-006 / AC-F012-011 / REQ-MODEL-006 : un dépassement existant n'est jamais franchi.
// Première ligne : l'observateur de placement retient l'éligibilité et l'admission est refusée
// avant toute décision. Dernier rempart : une éligibilité posée malgré tout n'obtient de
// l'écrivain d'admission que `BudgetExhausted`, sans capacité ni réservation.
fn t_f012_006_local_unpriced_probe_cannot_skip_an_existing_budget_overrun() {
    let (store, _config, pool, _directory) = fixture(Arc::new(NoopCutpointObserver), None);
    let caller = caller();
    let mandate = mandate(&store, &caller);
    let (command, record) = prepare(&store, &caller, None, mandate, PROBE);
    assert_eq!(
        record.context.profile.declared_locality,
        DataLocality::LocalOnly
    );
    assert_eq!(record.context.profile.price_valid_until_ms, None);
    assert_eq!(
        record.context.preparation.limits.max_cost_usd_micros,
        MicrosAmount::ZERO
    );
    let account = AccountId::from_u128(13_100);
    configure_account(
        &store,
        account,
        BudgetScopeType::Global,
        "global",
        MicrosAmount::new(1),
    );
    set_spent(&store, account, 2);
    let unit = AdmissionUnit::Probe(PROBE);
    place(&store, &caller, &command, &record);
    let waiting = store.execution_admission_snapshot(pool).unwrap();
    let candidate = waiting.queued.iter().find(|row| row.unit == unit).unwrap();
    assert!(
        candidate.eligibility_evidence.is_none(),
        "an overrun account withholds eligibility"
    );
    let withheld = store.commit_execution_admission(pool, waiting.token, move |_| {
        Ok(generation_fixture::admit(unit))
    });
    assert!(
        matches!(&withheld, Err(StoreError::InvalidArgument { reason: None, message }) if message.as_str() == "éligibilité non observée"),
        "{withheld:?}"
    );
    assert_eq!(counts(&store), (1, 1, 1, 1, 0, 0));
    // Dernier rempart : l'écrivain d'admission rend `BudgetExhausted` pour le compte en dépassement.
    let ready = pose_placement_eligibility(&store, pool, &record);
    let denied =
        store.commit_execution_admission(pool, ready, move |_| Ok(generation_fixture::admit(unit)));
    assert!(
        matches!(&denied, Err(StoreError::BudgetExhausted { account_id }) if *account_id == account.to_string()),
        "{denied:?}"
    );
    assert_eq!(counts(&store), (1, 1, 1, 1, 0, 0));
    assert_eq!(
        store.budget_account(account).unwrap().reserved_micros,
        MicrosAmount::ZERO
    );
    // À la limite, le travail local à prix nul avance sans prix inventé ni réservation monétaire.
    set_spent(&store, account, 1);
    place(&store, &caller, &command, &record);
    let ready = store.execution_admission_snapshot(pool).unwrap();
    let available = ready.queued.iter().find(|row| row.unit == unit).unwrap();
    assert!(available.eligibility_evidence.is_some());
    assert!(matches!(
        store
            .commit_execution_admission(pool, ready.token, move |_| {
                Ok(generation_fixture::admit(unit))
            })
            .unwrap(),
        AdmissionOutcome::Admitted(_)
    ));
    assert_eq!(counts(&store), (1, 1, 1, 1, 1, 0));
}

#[test]
fn t_f012_018_wrong_authority_owner_and_forbidden_source_never_materialize() {
    let (store, _config, _pool, _directory) = fixture(Arc::new(NoopCutpointObserver), None);
    let caller = caller();
    let mandate = mandate(&store, &caller);
    let configured = store
        .resolve_provider_profile_snapshot(PROFILE, 1)
        .unwrap()
        .value
        .unwrap();
    let mut forbidden = generation_fixture::probe_command(
        &store,
        &configured.profile_version_ref,
        &PROFILE.to_string(),
        "exact-model",
        31,
    );
    if let CommandMutation::PrepareProviderProbe { preparation, .. } = &mut forbidden.mutation {
        preparation.model_policy = ModelPolicy::Forbidden;
        preparation.mandate_ref = mandate.to_string();
    }
    forbidden
        .envelope
        .payload
        .insert("mandate_ref".to_owned(), json!(mandate));
    assert!(store.commit_command(forbidden).is_err());
    assert_eq!(counts(&store), (0, 0, 0, 0, 0, 0));
    let agent = CallerAuthority {
        actor_id: caller.actor_id.clone(),
        role: CallerRole::Agent,
    };
    let command = local_generation_envelope(&store, &caller, PROBE, mandate);
    assert!(
        store
            .commit_provider_generation_preparation(&command, &agent)
            .is_err()
    );
    assert_eq!(counts(&store), (0, 0, 0, 0, 0, 0));
    store
        .commit_provider_generation_preparation(&command, &caller)
        .unwrap();
    let record = store.inspect_provider_probe(PROBE).unwrap().unwrap();
    let other = ActorId::new("other-principal").unwrap();
    // Le port authentifié refuse l'intention d'un autre propriétaire sans rien matérialiser.
    let wrong = store.commit_provider_generation_authorizing(
        &command,
        &caller,
        move |record, isolation| {
            let mut request = generation_fixture::first_phase(record, isolation)?;
            let BrokerPhase::Authorizing { intent } = &mut request.phase else {
                return Err(StoreError::InvalidArgument {
                    reason: None,
                    message: "fixture intent".to_owned(),
                });
            };
            intent.principal_id = other.clone();
            intent.origin = ActionOrigin::ControlPlane {
                control_principal_id: other.clone(),
            };
            intent
                .manifest
                .get_mut("subject")
                .unwrap()
                .as_object_mut()
                .unwrap()
                .insert("principal_id".to_owned(), json!(other.as_str()));
            intent.intent_digest = canonical_sha256(&intent.manifest)?;
            Ok(request)
        },
    );
    assert!(
        matches!(&wrong, Err(StoreError::InvalidArgument { message, .. }) if message.contains("intention probe divergente")),
        "{wrong:?}"
    );
    let mut stale = command.clone();
    stale.authority_generation = AuthorityGeneration::from_u128(777);
    assert!(matches!(
        authorizing(&store, &caller, &stale),
        Err(StoreError::StaleAuthorityGeneration { .. })
    ));
    let store = store.restart_same_lineage().unwrap();
    assert!(matches!(
        store.commit_broker_phase(phase(&record)),
        Err(StoreError::StaleFence { .. })
    ));
    assert_eq!(counts(&store), (1, 0, 0, 0, 0, 0));
}

struct FailBeforeCommit(AtomicBool);
impl CutpointObserver for FailBeforeCommit {
    fn hit(&self, point: StoreCutpoint) -> Result<(), StoreError> {
        if point == StoreCutpoint::C1BeforeCommandCommit && self.0.swap(false, Ordering::AcqRel) {
            return Err(StoreError::CutpointInjected {
                cutpoint: "C1".to_owned(),
                message: "probe rollback fixture".to_owned(),
            });
        }
        Ok(())
    }
}

#[test]
fn t_f012_009_authorizing_rollback_has_no_action_call_manifest_or_admission_remainder() {
    let failure = Arc::new(FailBeforeCommit(AtomicBool::new(false)));
    let (store, _config, pool, _directory) = fixture(failure.clone(), None);
    let caller = caller();
    let mandate = mandate(&store, &caller);
    let command = local_generation_envelope(&store, &caller, PROBE, mandate);
    store
        .commit_provider_generation_preparation(&command, &caller)
        .unwrap();
    failure.0.store(true, Ordering::Release);
    assert!(matches!(
        authorizing(&store, &caller, &command),
        Err(StoreError::CutpointInjected { .. })
    ));
    assert_eq!(counts(&store), (1, 0, 0, 0, 0, 0));
    assert!(
        store
            .execution_admission_snapshot(pool)
            .unwrap()
            .queued
            .is_empty()
    );
    authorizing(&store, &caller, &command).unwrap().unwrap();
    assert_eq!(counts(&store), (1, 1, 1, 1, 0, 0));
}

#[test]
fn t_f012_009_wire_profile_and_resolved_preparation_must_agree() {
    let (store, _config, _pool, _directory) = fixture(Arc::new(NoopCutpointObserver), None);
    let caller = caller();
    let mandate = mandate(&store, &caller);
    let mut wrong = local_generation_envelope(&store, &caller, PROBE, mandate);
    wrong
        .payload
        .insert("profile_id".to_owned(), json!(Uuid::from_u128(0xf012_9999)));
    assert!(
        store
            .commit_provider_generation_preparation(&wrong, &caller)
            .is_err(),
        "wire pair diverging from trusted resolution must be refused"
    );
    assert_eq!(counts(&store), (0, 0, 0, 0, 0, 0));
    let mut wrong = local_generation_envelope(&store, &caller, PROBE, mandate);
    wrong.payload.insert("profile_version".to_owned(), json!(2));
    assert!(
        store
            .commit_provider_generation_preparation(&wrong, &caller)
            .is_err()
    );
    assert_eq!(counts(&store), (0, 0, 0, 0, 0, 0));
    let correct = local_generation_envelope(&store, &caller, PROBE, mandate);
    store
        .commit_provider_generation_preparation(&correct, &caller)
        .unwrap();
    let record = store.inspect_provider_probe(PROBE).unwrap().unwrap();
    assert_eq!(
        record.context.preparation.requested_profile_id,
        PROFILE.to_string()
    );
    assert_eq!(record.context.preparation.requested_profile_version, 1);
    assert_eq!(
        record.context.preparation.profile_version_ref,
        record.context.profile.profile_version_ref
    );
}

#[test]
fn t_f012_009_legacy_probe_keeps_its_state_but_cannot_acquire_new_capacity() {
    let (store, _config, pool, _directory) = fixture(Arc::new(NoopCutpointObserver), None);
    let caller = caller();
    let mandate = mandate(&store, &caller);
    let command = local_generation_envelope(&store, &caller, PROBE, mandate);
    let receipt = store
        .commit_provider_generation_preparation(&command, &caller)
        .unwrap()
        .receipt()
        .receipt_id;
    let record = store.inspect_provider_probe(PROBE).unwrap().unwrap();
    let daemon = store.daemon_state().unwrap();
    let old = ProviderProbeId::from_u128(888);
    let reference = record.context.profile.profile_version_ref.clone();
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            tx.execute(
                "INSERT INTO provider_probes(probe_id,command_receipt_id,principal_id,profile_version_ref,context_hash,phase,state,admission_class,authority_generation,daemon_epoch,fence,revision,queued_at_ms) VALUES(?1,?2,'profile-user',?3,'legacy-unqualified','generation_probe','queued','work',?4,?5,0,0,?6)",
                rusqlite::params![
                    old.to_string(),
                    receipt.to_string(),
                    reference,
                    daemon.authority_generation.to_string(),
                    i64::try_from(daemon.daemon_epoch.as_u64()).unwrap(),
                    now.as_i64()
                ],
            )?;
            Ok(())
        })
        .unwrap();
    let snapshot = store.execution_admission_snapshot(pool).unwrap();
    store
        .record_admission_eligibility(AdmissionEligibilityObservation {
            evidence_id: Uuid::from_u128(888),
            observer_principal_id: "probe-observer".to_owned(),
            object_hash: record.context.preparation.capability_snapshot_hash,
            unit: AdmissionUnit::Probe(old),
            unit_revision: Revision::INITIAL,
            source_revision: snapshot.source_revision,
            authority_generation: snapshot.authority_generation,
            daemon_epoch: snapshot.daemon_epoch,
            valid_until: record.context.deadline,
            urgency: AdmissionUrgency::Ordinary,
        })
        .unwrap();
    let ready = store.execution_admission_snapshot(pool).unwrap();
    assert!(
        store
            .commit_execution_admission(pool, ready.token, move |_| {
                Ok(generation_fixture::admit(AdmissionUnit::Probe(old)))
            })
            .is_err(),
        "legacy probe has no authenticated V009 context/action/manifest"
    );
    let (state, capacity): (String, i64) = store
        .read_snapshot(|conn, _| {
            Ok((
                conn.query_row(
                    "SELECT state FROM provider_probes WHERE probe_id=?1",
                    [old.to_string()],
                    |r| r.get(0),
                )?,
                conn.query_row("SELECT COUNT(*) FROM capacity_reservations", [], |r| {
                    r.get(0)
                })?,
            ))
        })
        .unwrap();
    assert_eq!(state, "queued");
    assert_eq!(capacity, 0);
}

// T-F012-015 / AC-F012-015 / REQ-MODEL-006 REQ-MODEL-015 : une sonde distante tarifiée est
// préparée, mais ce profil (`openai_compatible`, dialecte Chat Completions v2 non qualifié,
// `v1` + `auth=none` sur `self_hosted_private` étant désormais qualifié par `BUG-M88-03`) n'a
// pas de transport distant qualifié : la décision du writer ne rend rien, et le fait managé
// d'un processus local ne peut pas non plus l'attester. Elle attend, sans contexte.
#[test]
fn t_f012_015_remote_priced_probe_waits_for_a_placement_the_current_port_cannot_attest() {
    let (store, _config, pool, _directory) = fixture(Arc::new(NoopCutpointObserver), None);
    let caller = caller();
    configure_remote_profile_with_dialect(&store, 2);
    let limits = ProviderTestLimits::new(1000, 1, 32, MicrosAmount::new(100_000));
    let grant = ProviderProbeMandateChange::Issue(ProviderProbeMandateIssue {
        principal_id: ActorId::new("profile-user").unwrap(),
        profile_id: PROFILE,
        profile_version: 2,
        phase: ProviderTestPhase::GenerationProbe,
        locality: DataLocality::ApprovedRemote,
        capability_set: vec!["text".to_owned()],
        limits: limits.clone(),
        expires_at_ms: TimestampMs::new(30_000),
    });
    let mandate = generation_fixture::generation_policy(
        &store,
        &caller,
        grant,
        0xf012_1500,
        Revision::INITIAL,
    );
    let request = TestProviderProfilePayload::try_new(
        PROFILE.to_string(),
        2,
        ProviderTestPhase::GenerationProbe,
        vec!["text".to_owned()],
        limits,
        DataLocality::ApprovedRemote,
        mandate.to_string(),
    )
    .unwrap();
    let command = generation_fixture::generation_envelope(&store, &caller, PROBE, None, &request);
    store
        .commit_provider_generation_preparation(&command, &caller)
        .unwrap();
    authorizing(&store, &caller, &command).unwrap().unwrap();
    let record = store.inspect_provider_probe(PROBE).unwrap().unwrap();
    assert_eq!(
        record.context.profile.declared_locality,
        DataLocality::ApprovedRemote
    );
    assert_eq!(
        record.context.preparation.locality,
        DataLocality::ApprovedRemote
    );
    assert_eq!(
        record.context.preparation.limits.max_cost_usd_micros,
        MicrosAmount::new(100_000)
    );
    assert_eq!(counts(&store), (1, 1, 1, 1, 0, 0));
    // Préparée et tarifée, elle attend encore : ni place, ni capacité, ni réservation.
    let waiting = store.execution_admission_snapshot(pool).unwrap();
    assert!(waiting.queued.is_empty() && waiting.active.is_empty());
    let fact = generation_fixture::generation_placement_observation(&store, &record);
    let refused = store.adopt_provider_generation_placement(
        &command,
        &caller,
        generation_fixture::publish_generation_placement(&store, &fact),
    );
    assert!(
        matches!(refused, Err(StoreError::EvidenceUnavailable(_))),
        "{refused:?}"
    );
    // La décision de placement appartient au writer : sans transport distant qualifié pour
    // ce dialecte, elle ne rend rien et la sonde reste en attente, sans réservation.
    assert_eq!(
        store
            .decide_remote_provider_generation_placement(&command, &caller)
            .unwrap(),
        None
    );
    assert_eq!(counts(&store), (1, 1, 1, 1, 0, 0));
    let after = store.execution_admission_snapshot(pool).unwrap();
    assert!(after.queued.is_empty() && after.active.is_empty());
}

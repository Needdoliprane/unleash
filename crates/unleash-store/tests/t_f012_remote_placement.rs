// SPDX-License-Identifier: Apache-2.0
//! T-F012-006/015 / AC-F012-006 / AC-F012-015 / REQ-MODEL-006 REQ-MODEL-015 :
//! placement distant approuvé d'une sonde de génération, réservation de budget avant réseau,
//! dispatch, observation et libération, au point d'entrée qui tranche : le writer du `Store`.
//! Aucun réseau, aucun secret, aucun processus fils : seuls les contrats du writer.
#![expect(
    clippy::unwrap_used,
    reason = "Fixtures synthétiques, sans réseau ni secret, et assertions de contrat"
)]
#![expect(
    clippy::panic,
    reason = "Les helpers de ce banc arrêtent un état de fixture impossible"
)]

use serde_json::{Value, json};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::Arc;
use unleash_domain::{
    AccountId, ActionState, ActorId, DaemonInstanceId, DataLocality, DispatchId, MicrosAmount,
    ModelCallId, PoolId, ProviderProbeId, ReceiptId, Revision, SecretRef, Sha256Digest,
    TimestampMs,
};
use unleash_protocol::{
    CommandEnvelope, ErrorCode, ProviderDialectKind, ProviderTestLimits, ProviderTestPhase,
    ReasonCode, TestProviderProfilePayload, canonical_sha256, canonicalize_to_vec,
    provider_probe::{
        ProbeUsage, REMOTE_PROBE_OUTCOME_UNKNOWN, REMOTE_PROBE_PERMIT_UNAVAILABLE,
        RemoteProbeDialect, remote_probe_body,
    },
};
use unleash_store as fixture_store;
use unleash_store::{
    AdmissionCommit, AdmissionDecision, AdmissionOutcome, AdmissionUnit, AggregateKind,
    BrokerActionReceipt, BrokerAuthorizationCause, BrokerAuthorizationDecision,
    BrokerAuthorizationOutcome, BrokerEvaluation, BrokerExecutor, BrokerObservationCause,
    BrokerPhase, BrokerPhaseRequest, BudgetAccountCharge, BudgetReservationRequest,
    BudgetScopeType, CallerAuthority, CallerRole, CommandMutation, InferencePlacementEvidence,
    ManagedGenerationDispatchPermit, ManagedGenerationObservation, PlacementLimit, PlacementMethod,
    PlacementState, PlacementVerification, PreparedProviderProbe, PricingCheckStatus,
    ProviderProbeMandateChange, ProviderProbeMandateIssue, ProviderProfileConfiguration,
    ProviderProfilePreparation, ProviderSecretBinding, RemoteGenerationAdmission,
    RemoteGenerationPreDispatchRefusalReason, RemotePlacementDecision, RemoteProbeTransport,
    RemoteProxyPolicy, RemoteRedirectPolicy, RemoteTlsPolicy, SecretReferenceInput, StoreConfig,
    StoreError, UnleashStore, WriteCriticality,
};
use unleash_testkit::{DeterministicIdGenerator, ManualClock, local_test_dir};
use uuid::Uuid;

#[allow(
    dead_code,
    reason = "Seuls les helpers du placement de génération sont exercés par ce banc"
)]
#[path = "support/provider_probe_generation_fixture.rs"]
mod generation_fixture;
use generation_fixture::{OBSERVER, actor, publish};

const PROFILE: Uuid = Uuid::from_u128(0xf012_2000);
/// Prompt synthétique figé de la fixture `f012.synthetic_text.v1`.
const FIXTURE_PROMPT: &str = "Reply with the word OK.";
const ENDPOINT: &str = "https://fixture.invalid/v1";
const PREFIX: &str = "provider-generation-placement:v1:";
const GLOBAL: AccountId = AccountId::from_u128(0xf012_2501);
const PROVIDER: AccountId = AccountId::from_u128(0xf012_2502);
const DECISION_REF: &str = "remote-probe-fixture";
const WAITING: &str = "provider_probe_transport_unqualified";
/// (1200 × 1000 + 30 × 2000) / 1 000 000 = 1,26 → 2 micro-USD, arrondi vers le haut.
const EXPECTED_COST_MICROS: u64 = 2;
/// Borne calculée pré-dispatch pour le tarif par défaut (1000 / 2000), `max_calls=1`, `max_output_tokens=32`.
fn computed_worst_case() -> MicrosAmount {
    MicrosAmount::new(1)
}

struct Bench {
    store: UnleashStore,
    caller: CallerAuthority,
    pool: PoolId,
    clock: Arc<ManualClock>,
    policy_revision: Cell<u64>,
    _directory: tempfile::TempDir,
}

struct RemoteProfile {
    id: Uuid,
    secret_ref: SecretRef,
}

struct Placed {
    command: CommandEnvelope,
    record: PreparedProviderProbe,
    decision: RemotePlacementDecision,
}

struct Dispatched {
    commit: Box<AdmissionCommit>,
    dispatch: BrokerPhaseRequest,
    permit: ManagedGenerationDispatchPermit,
    intent_digest: Sha256Digest,
}

fn allowance() -> MicrosAmount {
    MicrosAmount::new(100_000)
}

fn limits() -> ProviderTestLimits {
    ProviderTestLimits::new(1_000, 1, 32, allowance())
}

fn open() -> Bench {
    let directory = local_test_dir("f012-remote-placement").unwrap();
    let clock = Arc::new(ManualClock::new(0));
    let mut config = StoreConfig::new(directory.path());
    config.clock = clock.clone();
    config.id_generator = Arc::new(DeterministicIdGenerator::new(0x0F01_2015));
    let store = UnleashStore::open(config).unwrap();
    for (principal, kind, subject) in [
        ("profile-user", "user", "user:profile"),
        (OBSERVER, "system", OBSERVER),
    ] {
        store.register_principal(principal, kind, subject).unwrap();
    }
    let caller = CallerAuthority {
        actor_id: actor(),
        role: CallerRole::HumanOperator,
    };
    let pool = generation_fixture::initialize_pool(&store, &caller);
    Bench {
        store,
        caller,
        pool,
        clock,
        policy_revision: Cell::new(0),
        _directory: directory,
    }
}

/// Référence secrète de fixture liée au profil ; aucune valeur n'existe dans un coffre.
fn secret_reference(store: &UnleashStore, profile: Uuid, id: u128) -> ProviderSecretBinding {
    let reference = SecretReferenceInput {
        secret_ref_id: format!("remote-credential-{id}"),
        secret_ref: SecretRef::new(format!("secret://fixture/remote-provider/{id}")).unwrap(),
        namespace: "provider".to_owned(),
        purpose: "api_key".to_owned(),
        secret_kind: "bearer_token".to_owned(),
        target_kind: "provider_profile".to_owned(),
        target_id: profile.to_string(),
        scope_kind: "user".to_owned(),
        scope_id: "default".to_owned(),
        backend_kind: "os_keychain".to_owned(),
    };
    let mut command = generation_fixture::request(
        store,
        generation_fixture::prepare(store, 1, None, "unused"),
        id,
    );
    "SetSecretReference".clone_into(&mut command.envelope.command_type);
    command.envelope.aggregate_id = Uuid::from_u128(id);
    command.envelope.payload.clear();
    command.target_aggregate = AggregateKind::SecretReference;
    command.mutation = CommandMutation::SetSecretReference {
        input: reference.clone(),
        caller: CallerAuthority {
            actor_id: actor(),
            role: CallerRole::HumanOperator,
        },
    };
    let outcome = store.commit_command(command).unwrap();
    ProviderSecretBinding {
        reference,
        revision: outcome.receipt().new_revision,
    }
}

/// Profil distant tarifié : TLS, `approved_remote`, géré par l'utilisateur, `SecretRef`.
fn remote_profile(
    store: &UnleashStore,
    kind: &str,
    dialect: ProviderDialectKind,
    max_inflight: u64,
) -> RemoteProfile {
    remote_profile_with_pricing(
        store,
        kind,
        dialect,
        max_inflight,
        json!({
            "kind": "user_declared",
            "entry": {
                "currency": "USD", "input_micros_per_million": 1000,
                "cached_input_micros_per_million": null, "cache_write_micros_per_million": null,
                "output_micros_per_million": 2000, "observed_at_ms": 0, "valid_until_ms": 120_000,
                "source_url": null
            },
            "stale_policy": "block"
        }),
    )
}

fn remote_profile_with_pricing(
    store: &UnleashStore,
    kind: &str,
    dialect: ProviderDialectKind,
    max_inflight: u64,
    pricing: Value,
) -> RemoteProfile {
    let binding = secret_reference(store, PROFILE, 0xf012_2200);
    let secret_ref = binding.reference.secret_ref.clone();
    let base = generation_fixture::prepare(store, 1, None, "exact-model");
    let mut payload = serde_json::to_value(base.configuration.payload).unwrap();
    for (field, value) in [
        ("provider_kind", json!(kind)),
        ("dialect", json!({"kind": dialect, "version": 1})),
        ("endpoint", json!(ENDPOINT)),
        ("locality", json!("approved_remote")),
        ("server_management", json!("user_managed")),
        (
            "auth",
            json!({"kind": "secret_ref", "secret_ref": binding.reference.secret_ref}),
        ),
    ] {
        *payload.get_mut(field).unwrap() = value;
    }
    *payload
        .get_mut("limits")
        .unwrap()
        .get_mut("max_inflight")
        .unwrap() = json!(max_inflight);
    *payload.get_mut("pricing").unwrap() = pricing;
    let configuration = ProviderProfileConfiguration {
        schema_version: 1,
        profile_id: PROFILE,
        profile_version: 1,
        project_id: None,
        payload: serde_json::from_value(payload).unwrap(),
        secret_binding: Some(binding),
        catalog_binding: None,
    };
    let content_object_hash = publish(store, &configuration);
    store
        .commit_command(generation_fixture::request(
            store,
            ProviderProfilePreparation {
                configuration,
                content_object_hash,
            },
            0xf012_2300,
        ))
        .unwrap();
    RemoteProfile {
        id: PROFILE,
        secret_ref,
    }
}

fn account(
    store: &UnleashStore,
    id: AccountId,
    scope: BudgetScopeType,
    scope_id: &str,
    limit: u64,
) {
    store
        .upsert_budget_account(id, scope, scope_id, "USD", MicrosAmount::new(limit))
        .unwrap();
}

/// Mandat `generation_probe` exact du profil ; à émettre avant toute préparation de sonde.
fn mandate(bench: &Bench, profile: &RemoteProfile) -> ReceiptId {
    let revision = bench.policy_revision.get();
    bench.policy_revision.set(revision + 1);
    let principal_id = ActorId::new("profile-user").unwrap();
    generation_fixture::generation_policy(
        &bench.store,
        &bench.caller,
        ProviderProbeMandateChange::Issue(ProviderProbeMandateIssue {
            principal_id,
            profile_id: profile.id,
            profile_version: 1,
            phase: ProviderTestPhase::GenerationProbe,
            locality: DataLocality::ApprovedRemote,
            capability_set: vec!["text".to_owned()],
            limits: limits(),
            expires_at_ms: TimestampMs::new(30_000),
        }),
        0xf012_2400 + u128::from(revision),
        Revision::new(revision),
    )
}

fn revoke_mandate(bench: &Bench, mandate_ref: ReceiptId) {
    let revision = bench.policy_revision.get();
    bench.policy_revision.set(revision + 1);
    generation_fixture::generation_policy(
        &bench.store,
        &bench.caller,
        ProviderProbeMandateChange::Revoke { mandate_ref },
        0xf012_2400 + u128::from(revision),
        Revision::new(revision),
    );
}

fn prepare(
    bench: &Bench,
    profile: &RemoteProfile,
    probe: ProviderProbeId,
    locality: DataLocality,
    mandate: ReceiptId,
) -> Result<(CommandEnvelope, PreparedProviderProbe), StoreError> {
    let payload = TestProviderProfilePayload::try_new(
        profile.id.to_string(),
        1,
        ProviderTestPhase::GenerationProbe,
        vec!["text".to_owned()],
        limits(),
        locality,
        mandate.to_string(),
    )
    .unwrap();
    let command =
        generation_fixture::generation_envelope(&bench.store, &bench.caller, probe, None, &payload);
    bench
        .store
        .commit_provider_generation_preparation(&command, &bench.caller)?;
    bench
        .store
        .commit_provider_generation_authorizing(
            &command,
            &bench.caller,
            generation_fixture::first_phase,
        )?
        .unwrap();
    let record = bench.store.inspect_provider_probe(probe)?.unwrap();
    Ok((command, record))
}

fn decide(
    bench: &Bench,
    command: &CommandEnvelope,
    probe: ProviderProbeId,
) -> RemotePlacementDecision {
    bench
        .store
        .decide_remote_provider_generation_placement(command, &bench.caller)
        .unwrap()
        .unwrap_or_else(|| panic!("placement distant approuvé attendu pour la sonde {probe}"))
}

fn admit(bench: &Bench, probe: ProviderProbeId) -> Result<Box<AdmissionCommit>, StoreError> {
    let proposal = bench
        .store
        .provider_probe_budget_proposal(probe)
        .unwrap()
        .unwrap_or_else(|| panic!("une sonde distante tarifiée a une proposition de budget figé"));
    let ready = bench
        .store
        .execution_admission_snapshot(bench.pool)
        .unwrap();
    let unit = AdmissionUnit::Probe(probe);
    let outcome = bench
        .store
        .commit_execution_admission(bench.pool, ready.token, move |_| {
            Ok(AdmissionDecision::Admit {
                unit,
                deficit_deltas: BTreeMap::from([(None, 0)]),
                consecutive_controls: 0,
                budgets: vec![proposal],
            })
        })?;
    match outcome {
        AdmissionOutcome::Admitted(commit) => Ok(commit),
        AdmissionOutcome::Unchanged => panic!("la sonde distante {probe} doit être admise"),
    }
}

fn broker_decision(
    store: &UnleashStore,
    probe: &PreparedProviderProbe,
) -> (BrokerPhaseRequest, BrokerPhaseRequest) {
    let context = &probe.context;
    let current = store
        .inspect_broker_action(context.action_id)
        .unwrap()
        .unwrap();
    let evaluation = BrokerEvaluation {
        evaluation_id: current.evaluation_id,
        previous_evaluation_id: None,
    };
    let decision = BrokerAuthorizationDecision {
        action_id: context.action_id,
        evaluation_id: current.evaluation_id,
        source_evaluation_id: None,
        decision_ref: DECISION_REF.to_owned(),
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
    let dispatch = BrokerPhaseRequest {
        expected_revision: current.revision.next(),
        phase: BrokerPhase::Dispatch {
            action_id: context.action_id,
            intent_digest: current.intent_digest,
            decision,
            dispatch_id: DispatchId::from_uuid(probe.context.probe_id.as_uuid()),
            fence: current.fence,
        },
        ..authorization.clone()
    };
    (authorization, dispatch)
}

/// Autorise et engage l'unique marqueur de dispatch d'une sonde distante admise ; aucun réseau.
fn dispatch(bench: &Bench, commit: Box<AdmissionCommit>) -> Dispatched {
    let inputs = bench.store.read_admitted_remote_probe(&commit).unwrap();
    let admission = RemoteGenerationAdmission { commit, inputs };
    let pending = bench
        .store
        .read_remote_generation_authorizing(&admission)
        .unwrap();
    let (authorization, mut dispatch) = broker_decision(&bench.store, pending.probe());
    let authorized = bench
        .store
        .commit_managed_generation_authorization(&pending, authorization)
        .unwrap();
    dispatch.expected_revision = authorized.revision;
    let transport = pending
        .remote_transport()
        .unwrap_or_else(|| panic!("placement distant approuvé attendu"));
    let digest = transport.request_digest;
    let intent_digest = pending.intent().intent_digest;
    let permit = bench
        .store
        .commit_managed_generation_dispatch(&admission.commit, dispatch.clone(), digest)
        .unwrap();
    Dispatched {
        commit: admission.commit,
        dispatch,
        permit,
        intent_digest,
    }
}

fn native(
    bench: &Bench,
    dispatched: &Dispatched,
    usage: Option<ProbeUsage>,
) -> ManagedGenerationObservation {
    ManagedGenerationObservation {
        schema_version: 1,
        action_id: dispatched.permit.commit().action_id,
        dispatch_id: dispatched.permit.dispatch_id(),
        request_digest: dispatched.permit.transport_digest(),
        response_digest: Sha256Digest::from_bytes(b"fixture sse body"),
        outcome_digest: Sha256Digest::from_bytes(b"fixture native outcome"),
        observed_at_ms: bench.store.config().clock.now_ms(),
        usage,
        durations: None,
        terminal_kind: None,
        reported_model: None,
    }
}

fn observation(
    bench: &Bench,
    dispatched: &Dispatched,
    fact: &ManagedGenerationObservation,
    state: ActionState,
    reason: Option<&str>,
) -> BrokerPhaseRequest {
    let success = state == ActionState::ObservedSuccess;
    BrokerPhaseRequest {
        authority_generation: dispatched.dispatch.authority_generation,
        expected_revision: dispatched.permit.commit().revision,
        evaluation: dispatched.dispatch.evaluation,
        phase: BrokerPhase::Observation {
            action_id: fact.action_id,
            intent_digest: dispatched.intent_digest,
            observation_revision: Revision::new(1),
            cause: BrokerObservationCause::Execution,
            reason: reason.map(str::to_owned),
            receipt: BrokerActionReceipt {
                action_id: fact.action_id,
                evaluation_id: dispatched.dispatch.evaluation.evaluation_id,
                dispatch_id: fact.dispatch_id,
                decision_ref: DECISION_REF.to_owned(),
                state,
                output_digest: success.then_some(fact.outcome_digest),
                enforcement_refs: vec![],
                remote_audit_ref: None,
                remote_audit_unavailable: state != ActionState::ObservedFailure,
                observed_at_ms: bench.store.config().clock.now_ms(),
            },
        },
    }
}

/// Usage complet (cache rapporté vide) au tarif 1000 / 2000 :
/// (1200 × 1000 + 30 × 2000) / 1 000 000 = 1,26 → 2 micro-USD, arrondi vers le haut.
/// Les 10 jetons de raisonnement sont un détail de la sortie : jamais comptés deux fois.
fn reported_usage() -> ProbeUsage {
    ProbeUsage {
        input: Some(1_200),
        cached_input: Some(0),
        cache_write: Some(0),
        output: Some(30),
        reasoning: Some(10),
    }
}

/// Banc minimal : un profil distant, son mandat, un compte global, une sonde placée.
fn placed(
    dialect: ProviderDialectKind,
    kind: &str,
    number: u128,
) -> (Bench, RemoteProfile, Placed) {
    let bench = open();
    let profile = remote_profile(&bench.store, kind, dialect, 1);
    let grant = mandate(&bench, &profile);
    account(
        &bench.store,
        GLOBAL,
        BudgetScopeType::Global,
        "global",
        1_000_000,
    );
    let (command, record) = prepare(
        &bench,
        &profile,
        ProviderProbeId::from_u128(number),
        DataLocality::ApprovedRemote,
        grant,
    )
    .unwrap();
    let decision = decide(&bench, &command, record.context.probe_id);
    (
        bench,
        profile,
        Placed {
            command,
            record,
            decision,
        },
    )
}

fn evidence_count(store: &UnleashStore, action: unleash_domain::ActionId) -> i64 {
    store
        .read_snapshot(move |conn, _| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM evidence WHERE action_id=?1 AND producer_id=?2
                 AND snapshot_ref GLOB (?3 || '*')",
                [action.to_string(), OBSERVER.to_owned(), PREFIX.to_owned()],
                |row| row.get(0),
            )?)
        })
        .unwrap()
}

fn probe_state(store: &UnleashStore, probe: ProviderProbeId) -> (String, Option<String>) {
    store
        .read_snapshot(move |conn, _| {
            Ok(conn.query_row(
                "SELECT state,wait_reason FROM provider_probes WHERE probe_id=?1",
                [probe.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .unwrap()
}

fn probe_exists(store: &UnleashStore, probe: ProviderProbeId) -> bool {
    store
        .read_snapshot(move |conn, _| {
            Ok(conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM provider_probes WHERE probe_id=?1)",
                [probe.to_string()],
                |row| row.get(0),
            )?)
        })
        .unwrap()
}

/// Place d'exécution, bail, réservations de budget et marqueurs de dispatch d'une sonde.
fn resources(store: &UnleashStore, probe: ProviderProbeId) -> Resources {
    store
        .read_snapshot(move |conn, _| {
            let list = |sql: &str| -> Result<Vec<String>, StoreError> {
                let mut statement = conn.prepare(sql)?;
                let rows = statement.query_map([probe.to_string()], |row| row.get(0))?;
                Ok(rows.collect::<Result<Vec<_>, _>>()?)
            };
            let capacity = list(
                "SELECT r.state FROM capacity_reservations r
                 JOIN execution_reservation_owners o ON o.reservation_id=r.reservation_id
                 WHERE o.provider_probe_id=?1",
            )?;
            let leases = list(
                "SELECT state FROM resource_leases WHERE owner_type='provider_probe' AND owner_id=?1",
            )?;
            let action: Option<String> = conn
                .query_row(
                    "SELECT action_id FROM provider_probe_contexts WHERE probe_id=?1",
                    [probe.to_string()],
                    |row| row.get(0),
                )
                .ok();
            let mut budgets = Vec::new();
            if let Some(action) = action {
                let mut statement = conn.prepare(
                    "SELECT state,settled_micros FROM budget_reservations WHERE action_id=?1",
                )?;
                let rows = statement.query_map([action], |row| Ok((row.get(0)?, row.get(1)?)))?;
                budgets = rows.collect::<Result<Vec<_>, _>>()?;
            }
            let dispatches: i64 = conn.query_row(
                "SELECT COUNT(*) FROM action_dispatches d
                 JOIN provider_probe_contexts c ON c.action_id=d.action_id WHERE c.probe_id=?1",
                [probe.to_string()],
                |row| row.get(0),
            )?;
            Ok(Resources { capacity, leases, budgets, dispatches })
        })
        .unwrap()
}

#[derive(Debug, PartialEq, Eq)]
struct Resources {
    capacity: Vec<String>,
    leases: Vec<String>,
    budgets: Vec<(String, Option<i64>)>,
    dispatches: i64,
}

impl Resources {
    fn free() -> Self {
        Self {
            capacity: vec![],
            leases: vec![],
            budgets: vec![],
            dispatches: 0,
        }
    }

    fn held(budgets: usize) -> Self {
        Self {
            capacity: vec!["held".to_owned()],
            leases: vec!["held".to_owned()],
            budgets: vec![("held".to_owned(), None); budgets],
            dispatches: 0,
        }
    }

    fn dispatched(budgets: usize) -> Self {
        Self {
            dispatches: 1,
            ..Self::held(budgets)
        }
    }

    /// Issue terminée : la place est rendue, le budget suit l'issue donnée.
    fn ended(budget: &str, settled: Option<i64>) -> Self {
        Self {
            capacity: vec!["released".to_owned()],
            leases: vec!["released".to_owned()],
            budgets: vec![(budget.to_owned(), settled)],
            dispatches: 1,
        }
    }

    /// Refus pré-dispatch : place, bail et budget sont rendus sans aucun marqueur de dispatch.
    fn released_without_dispatch() -> Self {
        Self {
            capacity: vec!["released".to_owned()],
            leases: vec!["released".to_owned()],
            budgets: vec![("released".to_owned(), None)],
            dispatches: 0,
        }
    }
}

fn manifest(store: &UnleashStore, model_call_id: ModelCallId) -> String {
    store
        .read_snapshot(move |conn, _| {
            Ok(conn.query_row(
                "SELECT manifest_id||'|'||content_object_hash||'|'||request_payload_hash
                  ||'|'||capabilities_hash||'|'||allowed_model_policy_hash||'|'||provider_id
                  ||'|'||resolved_model_id||'|'||created_at_ms
                 FROM model_call_manifests WHERE model_call_id=?1",
                [model_call_id.to_string()],
                |row| row.get(0),
            )?)
        })
        .unwrap()
}

fn intent_manifest(store: &UnleashStore, action: unleash_domain::ActionId) -> Value {
    let encoded: String = store
        .read_snapshot(move |conn, _| {
            Ok(conn.query_row(
                "SELECT intent_json FROM broker_intents WHERE action_id=?1",
                [action.to_string()],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    let intent: Value = serde_json::from_str(&encoded).unwrap();
    intent.get("manifest").unwrap().clone()
}

fn rewrite_for(document: &mut Value, record: &PreparedProviderProbe) {
    let object = document.as_object_mut().unwrap();
    object.insert("probe_id".into(), json!(record.context.probe_id));
    object.insert("action_id".into(), json!(record.context.action_id));
    object.insert("context_digest".into(), json!(record.context_digest));
    object.insert(
        "request_manifest_hash".into(),
        json!(canonical_sha256(&record.request_manifest().unwrap()).unwrap()),
    );
}

fn adopt(bench: &Bench, command: &CommandEnvelope, document: &Value) -> Result<Uuid, StoreError> {
    bench.store.adopt_provider_generation_placement(
        command,
        &bench.caller,
        generation_fixture::publish_generation_placement(&bench.store, document),
    )
}

// T-F012-015 / AC-F012-015 / REQ-MODEL-015 : la décision de placement appartient au writer.
// Une sonde `approved_remote` reçoit `approved_remote` avec sa preuve : destination exacte
// autorisée (endpoint normalisé du profil), méthode de vérification, état vérifié et limites.
#[test]
fn t_f012_015_remote_probe_receives_an_approved_remote_placement_for_the_profile_destination() {
    let (bench, _profile, placed) =
        placed(ProviderDialectKind::OpenaiResponses, "openai", 0xf012_2001);
    let record = &placed.record;
    let probe = record.context.probe_id;
    assert_eq!(
        record.context.preparation.locality,
        DataLocality::ApprovedRemote
    );
    assert_eq!(placed.decision.destination, ENDPOINT);
    // Le corps figé est le corps natif exact du dialecte, publié avant tout placement.
    assert_eq!(
        bench
            .store
            .read_verified_object_bytes(record.payload_digest())
            .unwrap(),
        canonicalize_to_vec(&remote_probe_body(
            RemoteProbeDialect::OpenaiResponses,
            "exact-model",
            FIXTURE_PROMPT,
            32
        ))
        .unwrap()
    );
    // L'intention du courtier porte la destination exacte que l'autorité devra admettre.
    assert_eq!(
        intent_manifest(&bench.store, record.context.action_id).pointer("/resource_refs"),
        Some(&json!([
            {"kind": "model_target", "value": {"provider": "openai", "model_id": "exact-model",
                "locality": "approved_remote"}},
            {"kind": "network_endpoint", "value": {"host": "fixture.invalid", "port": 443,
                "is_private_or_loopback": false}}
        ]))
    );
    let evidence = bench
        .store
        .read_remote_placement_evidence(probe)
        .unwrap()
        .unwrap_or_else(|| panic!("preuve de placement approuvé attendue"));
    assert_eq!(
        evidence,
        InferencePlacementEvidence {
            method: PlacementMethod::ApprovedRemoteEndpoint,
            destination: ENDPOINT.to_owned(),
            host: "fixture.invalid".to_owned(),
            port: 443,
            route: "https://fixture.invalid/v1/responses".to_owned(),
            dialect: RemoteProbeDialect::OpenaiResponses,
            verification: PlacementVerification {
                tls: RemoteTlsPolicy::HttpsRequired,
                proxy: RemoteProxyPolicy::None,
                redirects: RemoteRedirectPolicy::Refused,
            },
            state: PlacementState::Verified,
            limits: vec![
                PlacementLimit::PhysicalLocalityUnverified,
                PlacementLimit::UpstreamRelaysUnverified,
                PlacementLimit::RevocationUnobserved,
            ],
            observed_at_ms: TimestampMs::new(0),
            valid_until_ms: record.context.deadline,
        }
    );
    assert_eq!(evidence_count(&bench.store, record.context.action_id), 1);
    // Le rejeu de la décision restitue la même preuve, sans seconde éligibilité ni réservation.
    let again = decide(&bench, &placed.command, probe);
    assert_eq!(again.evidence_id, placed.decision.evidence_id);
    assert_eq!(again.evidence_digest, placed.decision.evidence_digest);
    assert_eq!(evidence_count(&bench.store, record.context.action_id), 1);
    assert_eq!(
        probe_state(&bench.store, probe),
        ("queued".to_owned(), None)
    );
    let ready = bench
        .store
        .execution_admission_snapshot(bench.pool)
        .unwrap();
    let candidate = ready
        .queued
        .iter()
        .find(|row| row.unit == AdmissionUnit::Probe(probe))
        .unwrap();
    assert!(candidate.eligibility_evidence.is_some());
    // Aucun contexte ne quitte le daemon avant l'admission : ni réservation ni dispatch.
    assert_eq!(resources(&bench.store, probe), Resources::free());
}

// T-F012-015 / AC-F012-015 / REQ-MODEL-015 : le dialecte Anthropic Messages suit le même
// contrat, avec son corps natif et sa route qualifiée.
#[test]
fn t_f012_015_messages_probe_freezes_its_native_body_and_route() {
    let (bench, _profile, placed) = placed(
        ProviderDialectKind::AnthropicMessages,
        "anthropic",
        0xf012_2002,
    );
    let record = &placed.record;
    assert_eq!(
        bench
            .store
            .read_verified_object_bytes(record.payload_digest())
            .unwrap(),
        canonicalize_to_vec(&remote_probe_body(
            RemoteProbeDialect::AnthropicMessages,
            "exact-model",
            FIXTURE_PROMPT,
            32
        ))
        .unwrap()
    );
    let evidence = bench
        .store
        .read_remote_placement_evidence(record.context.probe_id)
        .unwrap()
        .unwrap();
    assert_eq!(evidence.dialect, RemoteProbeDialect::AnthropicMessages);
    assert_eq!(evidence.route, "https://fixture.invalid/v1/messages");
    assert_eq!(evidence.method, PlacementMethod::ApprovedRemoteEndpoint);
    assert_eq!(
        intent_manifest(&bench.store, record.context.action_id)
            .pointer("/resource_refs/0/value/provider"),
        Some(&json!("anthropic"))
    );
}

// T-F012-015 / AC-F012-015 / REQ-MODEL-015 : une localité `local_only` ne reçoit jamais le
// placement distant ; une destination qui diffère de l'autorisée, un proxy, une redirection
// suivie ou un état inconnu sont refusés avant tout contexte.
#[test]
fn t_f012_015_unverified_destination_or_transport_never_receives_context() {
    let bench = open();
    let profile = remote_profile(
        &bench.store,
        "openai",
        ProviderDialectKind::OpenaiResponses,
        1,
    );
    let grant = mandate(&bench, &profile);
    // `local_only` sur un profil distant : refusé à la préparation, avant tout effet.
    let local_only = prepare(
        &bench,
        &profile,
        ProviderProbeId::from_u128(0xf012_2101),
        DataLocality::LocalOnly,
        grant,
    );
    assert!(local_only.is_err(), "{local_only:?}");
    assert!(!probe_exists(
        &bench.store,
        ProviderProbeId::from_u128(0xf012_2101)
    ));
    let (command, record) = prepare(
        &bench,
        &profile,
        ProviderProbeId::from_u128(0xf012_2102),
        DataLocality::ApprovedRemote,
        grant,
    )
    .unwrap();
    let decided = decide(&bench, &command, record.context.probe_id);
    let template: Value = serde_json::from_slice(
        &bench
            .store
            .read_verified_object_bytes(decided.evidence_digest)
            .unwrap(),
    )
    .unwrap();
    let waiting = ProviderProbeId::from_u128(0xf012_2103);
    let (waiting_command, waiting_record) = prepare(
        &bench,
        &profile,
        waiting,
        DataLocality::ApprovedRemote,
        grant,
    )
    .unwrap();
    for (field, value) in [
        ("destination", json!("https://fixture.invalid/v2")),
        ("host", json!("other.invalid")),
        ("route", json!("https://fixture.invalid/v1/messages")),
        ("state", json!("unknown")),
    ] {
        let mut forged = template.clone();
        rewrite_for(&mut forged, &waiting_record);
        *forged.get_mut(field).unwrap() = value;
        let refused = adopt(&bench, &waiting_command, &forged);
        assert!(
            matches!(refused, Err(StoreError::EvidenceUnavailable(_))),
            "{field}: {refused:?}"
        );
    }
    for transport in [
        json!({"tls": "https_required", "proxy": "system", "redirects": "none"}),
        json!({"tls": "https_required", "proxy": "none", "redirects": "followed"}),
        json!({"tls": "plain_allowed", "proxy": "none", "redirects": "none"}),
    ] {
        let mut forged = template.clone();
        rewrite_for(&mut forged, &waiting_record);
        *forged.get_mut("transport").unwrap() = transport.clone();
        let refused = adopt(&bench, &waiting_command, &forged);
        assert!(refused.is_err(), "{transport}: {refused:?}");
    }
    assert_refused_placement_leaves_nothing(&bench, waiting, &waiting_record);
    // La même preuve, exacte pour cette sonde, est admise : seuls les champs modifiés refusent.
    let mut exact = template.clone();
    rewrite_for(&mut exact, &waiting_record);
    adopt(&bench, &waiting_command, &exact).unwrap();
    assert_eq!(
        evidence_count(&bench.store, waiting_record.context.action_id),
        1
    );
}

fn assert_refused_placement_leaves_nothing(
    bench: &Bench,
    waiting: ProviderProbeId,
    record: &PreparedProviderProbe,
) {
    assert_eq!(evidence_count(&bench.store, record.context.action_id), 0);
    assert_eq!(
        probe_state(&bench.store, waiting),
        ("queued".to_owned(), Some(WAITING.to_owned()))
    );
    assert_eq!(resources(&bench.store, waiting), Resources::free());
    assert!(
        bench
            .store
            .execution_admission_snapshot(bench.pool)
            .unwrap()
            .queued
            .iter()
            .all(|row| row.unit != AdmissionUnit::Probe(waiting))
    );
}

// T-F012-015 / AC-F012-015 / REQ-MODEL-015 : `ApprovedRemote` sur un profil local reste admis
// par le placement local managé ; le port distant ne rend aucune décision pour un profil local.
#[test]
fn t_f012_015_approved_remote_probe_on_a_local_profile_keeps_the_local_placement()
-> Result<(), Box<dyn std::error::Error>> {
    let (store, _directory, _clock, caller, _pool, _local) =
        generation_fixture::setup(ProviderDialectKind::OllamaChat);
    store.register_principal(OBSERVER, "system", OBSERVER)?;
    let now = store.config().clock.now_ms().as_i64();
    let limits = ProviderTestLimits::new(1_000, 1, 1, MicrosAmount::ZERO);
    let grant = ProviderProbeMandateChange::Issue(ProviderProbeMandateIssue {
        principal_id: ActorId::new("profile-user")?,
        profile_id: generation_fixture::PROFILE,
        profile_version: 1,
        phase: ProviderTestPhase::GenerationProbe,
        locality: DataLocality::ApprovedRemote,
        capability_set: vec!["text".to_owned()],
        limits: limits.clone(),
        expires_at_ms: TimestampMs::new(now + 30_000),
    });
    let mandate = generation_fixture::generation_policy(
        &store,
        &caller,
        grant,
        0xf012_2700,
        Revision::new(1),
    );
    let payload = TestProviderProfilePayload::try_new(
        generation_fixture::PROFILE.to_string(),
        1,
        ProviderTestPhase::GenerationProbe,
        vec!["text".to_owned()],
        limits,
        DataLocality::ApprovedRemote,
        mandate.to_string(),
    )?;
    let probe = ProviderProbeId::from_u128(0xf012_2701);
    let command = generation_fixture::generation_envelope(&store, &caller, probe, None, &payload);
    store.commit_provider_generation_preparation(&command, &caller)?;
    store
        .commit_provider_generation_authorizing(&command, &caller, generation_fixture::first_phase)?
        .unwrap();
    assert_eq!(store.read_remote_placement_evidence(probe)?, None);
    assert_eq!(
        store.decide_remote_provider_generation_placement(&command, &caller)?,
        None
    );
    let listener = generation_fixture::recorded_service(&store, &caller, &command)?;
    let evidence =
        store.stage_managed_provider_generation_placement(&command, &caller, listener)?;
    let (handoff, ()) =
        store.admit_staged_managed_generation(&command, &caller, evidence, |_, unit| {
            Ok((generation_fixture::admit(unit), ()))
        })?;
    let admitted = handoff.ok_or("placement local managé attendu")?;
    assert_eq!(admitted.commit.unit, AdmissionUnit::Probe(probe));
    assert_eq!(store.read_remote_placement_evidence(probe)?, None);
    Ok(())
}

// T-F012-006 / AC-F012-006 / REQ-MODEL-006 REQ-MODEL-002 : la réservation couvre tous les comptes
// applicables, du montant figé, avant tout réseau.
#[test]
fn t_f012_006_remote_probe_reserves_every_applicable_account_before_network() {
    let (bench, profile, placed) =
        placed(ProviderDialectKind::OpenaiResponses, "openai", 0xf012_2801);
    let record = &placed.record;
    let probe = record.context.probe_id;
    let context = &record.context;
    let expected = BudgetReservationRequest {
        action_id: context.action_id,
        model_id: "exact-model".to_owned(),
        pricing_version: context.profile.pricing_version.clone(),
        pricing_status: PricingCheckStatus::Valid,
        max_request_hash: record.payload_digest(),
        charges: vec![BudgetAccountCharge {
            account_id: GLOBAL,
            max_micros: computed_worst_case(),
        }],
    };
    assert_eq!(
        bench.store.provider_probe_budget_proposal(probe).unwrap(),
        Some(expected)
    );
    assert_refuses_missing_or_exhausted_budget(&bench, &placed.command, probe);
    // Budget suffisant : les comptes global et fournisseur sont réservés ensemble, avant dispatch.
    account(
        &bench.store,
        GLOBAL,
        BudgetScopeType::Global,
        "global",
        1_000_000,
    );
    account(
        &bench.store,
        PROVIDER,
        BudgetScopeType::Provider,
        "openai",
        1_000_000,
    );
    assert_eq!(
        bench
            .store
            .provider_probe_budget_proposal(probe)
            .unwrap()
            .map(|proposal| proposal.charges.len()),
        Some(2)
    );
    // La mise à jour des comptes budgétaires fait avancer l'horloge des préconditions d'admission :
    // le rejeu de la décision réobserve l'éligibilité sans créer de seconde preuve.
    decide(&bench, &placed.command, probe);
    let admitted = admit(&bench, probe).unwrap();
    for id in [GLOBAL, PROVIDER] {
        assert_eq!(
            bench.store.budget_account(id).unwrap().reserved_micros,
            computed_worst_case()
        );
    }
    assert_eq!(resources(&bench.store, probe), Resources::held(2));
    assert_eq!(
        probe_state(&bench.store, probe),
        ("admitted".to_owned(), None)
    );
    // Les entrées admises relient le corps figé, la route et la référence opaque du profil.
    let inputs = bench.store.read_admitted_remote_probe(&admitted).unwrap();
    assert_eq!(
        inputs.body,
        bench
            .store
            .read_verified_object_bytes(record.payload_digest())
            .unwrap()
    );
    let transport: RemoteProbeTransport = inputs.transport;
    assert_eq!(transport.route, "https://fixture.invalid/v1/responses");
    assert_eq!(transport.dialect, RemoteProbeDialect::OpenaiResponses);
    assert_eq!(transport.secret_ref.as_ref(), Some(&profile.secret_ref));
    assert_eq!((transport.connect_ms, transport.total_ms), (1_000, 1_000));
    assert!(admitted.lease.fence.as_u64() > 0);
}

fn assert_refuses_missing_or_exhausted_budget(
    bench: &Bench,
    command: &CommandEnvelope,
    probe: ProviderProbeId,
) {
    // Sans budget, une sonde tarifiée n'est jamais admise.
    let ready = bench
        .store
        .execution_admission_snapshot(bench.pool)
        .unwrap();
    let unit = AdmissionUnit::Probe(probe);
    assert!(
        bench
            .store
            .commit_execution_admission(bench.pool, ready.token, move |_| {
                Ok(AdmissionDecision::Admit {
                    unit,
                    deficit_deltas: BTreeMap::from([(None, 0)]),
                    consecutive_controls: 0,
                    budgets: vec![],
                })
            })
            .is_err()
    );
    assert_eq!(resources(&bench.store, probe), Resources::free());
    // Budget dépassé : refus au writer, rien n'est réservé sur aucun compte.
    account(
        &bench.store,
        GLOBAL,
        BudgetScopeType::Global,
        "global",
        computed_worst_case().as_u64() - 1,
    );
    decide(bench, command, probe);
    assert!(matches!(
        admit(bench, probe),
        Err(StoreError::BudgetExhausted { account_id }) if account_id == GLOBAL.to_string()
    ));
    assert_eq!(
        bench.store.budget_account(GLOBAL).unwrap().reserved_micros,
        MicrosAmount::ZERO
    );
    assert_eq!(resources(&bench.store, probe), Resources::free());
    assert_eq!(
        probe_state(&bench.store, probe),
        ("queued".to_owned(), None)
    );
}

// T-F012-006 / AC-F012-016 / REQ-MODEL-006 REQ-MODEL-016 : la sonde distante partage le plafond
// global ; aucune sixième place cachée, et la place terminée se réutilise.
#[test]
fn t_f012_006_global_admission_ceiling_applies_to_remote_probes() {
    let bench = open();
    let profile = remote_profile(
        &bench.store,
        "openai",
        ProviderDialectKind::OpenaiResponses,
        6,
    );
    let grant = mandate(&bench, &profile);
    account(
        &bench.store,
        GLOBAL,
        BudgetScopeType::Global,
        "global",
        1_000_000,
    );
    let prepared: Vec<(ProviderProbeId, CommandEnvelope)> = (0_u128..6)
        .map(|index| {
            let probe = ProviderProbeId::from_u128(0xf012_2901 + index);
            let (command, _) =
                prepare(&bench, &profile, probe, DataLocality::ApprovedRemote, grant).unwrap();
            (probe, command)
        })
        .collect();
    let admitted: Vec<Box<AdmissionCommit>> = prepared
        .iter()
        .take(5)
        .map(|(probe, command)| {
            decide(&bench, command, *probe);
            admit(&bench, *probe).unwrap()
        })
        .collect();
    let full = bench
        .store
        .execution_admission_snapshot(bench.pool)
        .unwrap();
    assert_eq!(
        (full.pool.effective_limit, full.pool.current_occupation),
        (5, 5)
    );
    let (sixth, sixth_command) = prepared.get(5).unwrap();
    decide(&bench, sixth_command, *sixth);
    assert!(matches!(
        admit(&bench, *sixth),
        Err(StoreError::CapacityBlocked(_))
    ));
    assert_eq!(
        probe_state(&bench.store, *sixth),
        ("queued".to_owned(), None)
    );
    assert_eq!(resources(&bench.store, *sixth), Resources::free());
    assert_eq!(
        bench.store.budget_account(GLOBAL).unwrap().reserved_micros,
        MicrosAmount::new(computed_worst_case().as_u64() * 5)
    );
    // Une place terminée libère la sienne : la sixième sonde est alors admise.
    let done = dispatch(&bench, admitted.first().unwrap().clone());
    let fact = native(&bench, &done, Some(reported_usage()));
    let success = observation(&bench, &done, &fact, ActionState::ObservedSuccess, None);
    bench
        .store
        .commit_managed_generation_observation(&done.permit, success, Some(fact))
        .unwrap();
    assert!(admit(&bench, *sixth).is_ok());
    let after = bench
        .store
        .execution_admission_snapshot(bench.pool)
        .unwrap();
    assert_eq!(after.pool.current_occupation, 5);
}

// T-F012-006/009 / AC-F012-006 / AC-F012-009 / REQ-MODEL-006 REQ-MODEL-009 : le manifeste est
// engagé avant dispatch et reste immuable ; le succès règle le coût d'usage, libère la place et
// se rejoue sans double effet.
#[test]
fn t_f012_006_remote_probe_observation_settles_the_budget_and_releases_the_place() {
    let (bench, _profile, placed) =
        placed(ProviderDialectKind::OpenaiResponses, "openai", 0xf012_2a01);
    let record = &placed.record;
    let probe = record.context.probe_id;
    let frozen = manifest(&bench.store, record.context.model_call_id);
    let mut done = dispatch(&bench, admit(&bench, probe).unwrap());
    assert_eq!(manifest(&bench.store, record.context.model_call_id), frozen);
    assert_eq!(resources(&bench.store, probe), Resources::dispatched(1));
    let identity = (
        done.permit.commit().action_id,
        done.permit.dispatch_id(),
        done.permit.transport_digest(),
    );
    bench
        .store
        .claim_managed_generation_dispatch(&mut done.permit, identity.0, identity.1, identity.2)
        .unwrap();
    let fact = native(&bench, &done, Some(reported_usage()));
    let success = observation(&bench, &done, &fact, ActionState::ObservedSuccess, None);
    // Le port générique reste fermé pour l'observation d'un dispatch de génération.
    assert!(bench.store.commit_broker_phase(success.clone()).is_err());
    // La réservation demeure tenue pendant l'échange, jusqu'à l'observation engagée.
    assert_eq!(
        bench.store.budget_account(GLOBAL).unwrap().reserved_micros,
        computed_worst_case()
    );
    let settled = i64::try_from(EXPECTED_COST_MICROS).unwrap();
    let commit = bench
        .store
        .commit_managed_generation_observation(&done.permit, success.clone(), Some(fact.clone()))
        .unwrap();
    assert!(!commit.replayed);
    let after = bench
        .store
        .inspect_broker_action(identity.0)
        .unwrap()
        .unwrap();
    assert_eq!(after.state, ActionState::ObservedSuccess);
    assert_eq!(probe_state(&bench.store, probe), ("ended".to_owned(), None));
    assert_eq!(
        resources(&bench.store, probe),
        Resources::ended("settled", Some(settled))
    );
    let account = bench.store.budget_account(GLOBAL).unwrap();
    assert_eq!(
        (account.reserved_micros, account.spent_micros),
        (MicrosAmount::ZERO, MicrosAmount::new(EXPECTED_COST_MICROS))
    );
    assert_eq!(manifest(&bench.store, record.context.model_call_id), frozen);
    // Rejeu exact : même curseur, aucun double règlement.
    let replay = bench
        .store
        .commit_managed_generation_observation(&done.permit, success, Some(fact))
        .unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.event_cursor, commit.event_cursor);
    assert_eq!(
        bench.store.budget_account(GLOBAL).unwrap().spent_micros,
        MicrosAmount::new(EXPECTED_COST_MICROS)
    );
}

// T-F012-006 / AC-F012-006 / REQ-MODEL-006 REQ-MODEL-011 : un coût inconnu n'est pas zéro ; sans
// usage, ou sans un compteur de cache, la réservation est conservée et la place est libérée.
#[test]
fn t_f012_006_remote_probe_unknown_usage_keeps_the_budget_reservation() {
    let (bench, _profile, first_placed) =
        placed(ProviderDialectKind::OpenaiResponses, "openai", 0xf012_2b01);
    let first = first_placed.record.context.probe_id;
    let done = dispatch(&bench, admit(&bench, first).unwrap());
    let fact = native(&bench, &done, None);
    let success = observation(&bench, &done, &fact, ActionState::ObservedSuccess, None);
    bench
        .store
        .commit_managed_generation_observation(&done.permit, success, Some(fact))
        .unwrap();
    assert_eq!(probe_state(&bench.store, first), ("ended".to_owned(), None));
    assert_eq!(
        resources(&bench.store, first),
        Resources::ended("unknown", None)
    );
    // Un compteur de cache absent ne vaut pas zéro : le coût reste inconnu.
    let (second, _profile, second_placed) = placed(
        ProviderDialectKind::AnthropicMessages,
        "anthropic",
        0xf012_2b02,
    );
    let probe = second_placed.record.context.probe_id;
    let done = dispatch(&second, admit(&second, probe).unwrap());
    let unreported_cache = ProbeUsage {
        input: Some(1_200),
        cached_input: None,
        cache_write: None,
        output: Some(30),
        reasoning: None,
    };
    let fact = native(&second, &done, Some(unreported_cache));
    let success = observation(&second, &done, &fact, ActionState::ObservedSuccess, None);
    second
        .store
        .commit_managed_generation_observation(&done.permit, success, Some(fact))
        .unwrap();
    assert_eq!(
        probe_state(&second.store, probe),
        ("ended".to_owned(), None)
    );
    assert_eq!(
        resources(&second.store, probe),
        Resources::ended("unknown", None)
    );
    for store in [&bench.store, &second.store] {
        let kept = store.budget_account(GLOBAL).unwrap();
        assert_eq!(
            (kept.reserved_micros, kept.spent_micros),
            (computed_worst_case(), MicrosAmount::ZERO)
        );
    }
}

// T-F012-007 / AC-F012-007 / REQ-MODEL-007 : une issue inconnue garde la place et la réservation,
// sans fait natif ni succès ; elle n'est jamais rejouée automatiquement.
#[test]
fn t_f012_007_remote_probe_unknown_outcome_keeps_the_place_and_the_budget() {
    let (bench, _profile, placed) =
        placed(ProviderDialectKind::OpenaiResponses, "openai", 0xf012_2c01);
    let probe = placed.record.context.probe_id;
    let done = dispatch(&bench, admit(&bench, probe).unwrap());
    let before = resources(&bench.store, probe);
    let fact = native(&bench, &done, None);
    let unknown = observation(
        &bench,
        &done,
        &fact,
        ActionState::OutcomeUnknown,
        Some(REMOTE_PROBE_OUTCOME_UNKNOWN),
    );
    // Une issue inconnue n'adopte jamais un fait natif.
    assert!(
        bench
            .store
            .commit_managed_generation_observation(&done.permit, unknown.clone(), Some(fact))
            .is_err()
    );
    let commit = bench
        .store
        .commit_managed_generation_observation(&done.permit, unknown, None)
        .unwrap();
    assert!(!commit.replayed);
    let after = bench
        .store
        .inspect_broker_action(done.permit.commit().action_id)
        .unwrap()
        .unwrap();
    assert_eq!(after.state, ActionState::OutcomeUnknown);
    assert_eq!(
        probe_state(&bench.store, probe),
        ("admitted".to_owned(), None)
    );
    assert_eq!(resources(&bench.store, probe), before);
    assert_eq!(before, Resources::dispatched(1));
}

// T-F012-007 / AC-F012-007 / REQ-MODEL-007 : un refus établi avant tout échange libère la place
// et la réservation ; rien n'a été dépensé, et la sonde terminée ne rouvre aucun placement.
#[test]
fn t_f012_007_remote_probe_refused_before_exchange_releases_everything() {
    let (bench, _profile, placed) =
        placed(ProviderDialectKind::OpenaiResponses, "openai", 0xf012_2d01);
    let probe = placed.record.context.probe_id;
    let mut done = dispatch(&bench, admit(&bench, probe).unwrap());
    let identity = (
        done.permit.commit().action_id,
        done.permit.dispatch_id(),
        done.permit.transport_digest(),
    );
    bench.clock.advance_ms(1_000);
    assert!(
        bench
            .store
            .claim_managed_generation_dispatch(&mut done.permit, identity.0, identity.1, identity.2)
            .is_err()
    );
    let fact = native(&bench, &done, None);
    let refused = observation(
        &bench,
        &done,
        &fact,
        ActionState::ObservedFailure,
        Some(REMOTE_PROBE_PERMIT_UNAVAILABLE),
    );
    bench
        .store
        .commit_managed_generation_observation(&done.permit, refused, None)
        .unwrap();
    assert_eq!(probe_state(&bench.store, probe), ("ended".to_owned(), None));
    assert_eq!(
        resources(&bench.store, probe),
        Resources::ended("released", None)
    );
    let account = bench.store.budget_account(GLOBAL).unwrap();
    assert_eq!(
        (account.reserved_micros, account.spent_micros),
        (MicrosAmount::ZERO, MicrosAmount::ZERO)
    );
    assert_eq!(
        bench
            .store
            .decide_remote_provider_generation_placement(&placed.command, &bench.caller)
            .unwrap(),
        None
    );
}

fn replace_profile_inline_pricing(store: &UnleashStore, entry: &Value) {
    let stored: String = store
        .read_snapshot(|conn, _| {
            Ok(conn.query_row(
                "SELECT config_json FROM provider_profiles
                 WHERE profile_id=?1 AND profile_version=1",
                [PROFILE.to_string()],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    let mut doc: Value = serde_json::from_str(&stored).unwrap();
    *doc.pointer_mut("/payload/pricing/entry").unwrap() = entry.clone();
    let configuration: ProviderProfileConfiguration = serde_json::from_value(doc).unwrap();
    let digest = publish(store, &configuration).to_string();
    let pricing_version = canonical_sha256(entry).unwrap().to_string();
    let config_json = serde_json::to_string(&configuration).unwrap();
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
            tx.execute_batch("DROP TRIGGER IF EXISTS configured_provider_profile_immutable")?;
            tx.execute(
                "UPDATE provider_profiles
                 SET pricing_version=?2,config_json=?3,config_digest=?4,config_object_hash=?4
                 WHERE profile_id=?1 AND profile_version=1",
                rusqlite::params![PROFILE.to_string(), pricing_version, config_json, digest],
            )?;
            Ok(())
        })
        .unwrap();
}

fn finish_observed_success(bench: &Bench, commit: Box<AdmissionCommit>) {
    let mut done = dispatch(bench, commit);
    let identity = (
        done.permit.commit().action_id,
        done.permit.dispatch_id(),
        done.permit.transport_digest(),
    );
    bench
        .store
        .claim_managed_generation_dispatch(&mut done.permit, identity.0, identity.1, identity.2)
        .unwrap();
    let fact = native(bench, &done, Some(reported_usage()));
    let success = observation(bench, &done, &fact, ActionState::ObservedSuccess, None);
    bench
        .store
        .commit_managed_generation_observation(&done.permit, success, Some(fact))
        .unwrap();
}

fn eligibility_of(bench: &Bench, probe: ProviderProbeId) -> Option<Uuid> {
    let snapshot = bench
        .store
        .execution_admission_snapshot(bench.pool)
        .unwrap();
    snapshot
        .queued
        .iter()
        .find(|row| row.unit == AdmissionUnit::Probe(probe))
        .unwrap()
        .eligibility_evidence
}

// T-F012-006/011 / AC-F012-006 / REQ-MODEL-006 REQ-MODEL-011 : un taux inconnu (`None`) ou une
// devise non-USD bloque explicitement avant tout réseau (`BudgetExceeded/PRICING_UNKNOWN`), sans
// réservation ni dispatch ; `provider_probe_budget_proposal` ne force jamais `Valid`.
#[test]
fn t_f012_006_remote_probe_blocks_unknown_or_non_usd_pricing_before_network() {
    let missing_input = json!({
        "currency": "USD", "input_micros_per_million": null,
        "cached_input_micros_per_million": null, "cache_write_micros_per_million": null,
        "output_micros_per_million": 2000, "observed_at_ms": 0, "valid_until_ms": 120_000,
        "source_url": null
    });
    let missing_output = json!({
        "currency": "USD", "input_micros_per_million": 1000,
        "cached_input_micros_per_million": null, "cache_write_micros_per_million": null,
        "output_micros_per_million": null, "observed_at_ms": 0, "valid_until_ms": 120_000,
        "source_url": null
    });
    let non_usd = json!({
        "currency": "EUR", "input_micros_per_million": 1000,
        "cached_input_micros_per_million": null, "cache_write_micros_per_million": null,
        "output_micros_per_million": 2000, "observed_at_ms": 0, "valid_until_ms": 120_000,
        "source_url": null
    });
    for (offset, entry) in [
        (0_u128, &missing_input),
        (1_u128, &missing_output),
        (2_u128, &non_usd),
    ] {
        let bench = open();
        let pricing = json!({
            "kind": "user_declared",
            "entry": entry,
            "stale_policy": "block"
        });
        let profile = remote_profile_with_pricing(
            &bench.store,
            "openai",
            ProviderDialectKind::OpenaiResponses,
            1,
            pricing,
        );
        let grant = mandate(&bench, &profile);
        account(
            &bench.store,
            GLOBAL,
            BudgetScopeType::Global,
            "global",
            1_000_000,
        );
        let probe = ProviderProbeId::from_u128(0xf012_2d80 + offset);
        let err =
            prepare(&bench, &profile, probe, DataLocality::ApprovedRemote, grant).unwrap_err();
        assert!(
            matches!(&err, StoreError::PricingUnknown { model_id } if model_id == "exact-model"),
            "{err:?}"
        );
        assert_eq!(err.error_code(), ErrorCode::BudgetExceeded);
        assert_eq!(err.reason_code(), Some(ReasonCode::PricingUnknown));
        assert!(!probe_exists(&bench.store, probe));
        assert_eq!(resources(&bench.store, probe), Resources::free());
        assert_eq!(
            bench.store.budget_account(GLOBAL).unwrap().reserved_micros,
            MicrosAmount::ZERO
        );
        assert_eq!(
            bench
                .store
                .execution_admission_snapshot(bench.pool)
                .unwrap()
                .pool
                .current_occupation,
            0
        );
    }
    // Défense en profondeur : `provider_probe_budget_proposal` refuse aussi taux None et non-USD.
    for (offset, entry) in [(0_u128, &missing_input), (1_u128, &non_usd)] {
        let (bench, _profile, placed) = placed(
            ProviderDialectKind::OpenaiResponses,
            "openai",
            0xf012_2d90 + offset,
        );
        let probe = placed.record.context.probe_id;
        replace_profile_inline_pricing(&bench.store, entry);
        let err = bench
            .store
            .provider_probe_budget_proposal(probe)
            .unwrap_err();
        assert!(matches!(err, StoreError::PricingUnknown { .. }), "{err:?}");
        assert_eq!(err.error_code(), ErrorCode::BudgetExceeded);
        assert_eq!(err.reason_code(), Some(ReasonCode::PricingUnknown));
        assert_eq!(resources(&bench.store, probe), Resources::free());
    }
}

fn assert_post_dispatch_refusal_blocked_and_outcome_unknown_preserved(
    bench: &Bench,
    profile: &RemoteProfile,
) {
    let grant = mandate(bench, profile);
    let probe = ProviderProbeId::from_u128(0xf012_2e03);
    let (cmd, _) = prepare(bench, profile, probe, DataLocality::ApprovedRemote, grant).unwrap();
    decide(bench, &cmd, probe);
    let commit = admit(bench, probe).unwrap();
    let inputs = bench.store.read_admitted_remote_probe(&commit).unwrap();
    let admission = RemoteGenerationAdmission {
        commit: commit.clone(),
        inputs,
    };
    let done = dispatch(bench, commit);
    let refusal = admission
        .bind_pre_dispatch_refusal(RemoteGenerationPreDispatchRefusalReason::DispatchRefused)
        .unwrap();
    assert!(matches!(
        bench
            .store
            .commit_remote_generation_pre_dispatch_refusal(&admission, &refusal),
        Err(StoreError::EvidenceUnavailable(_))
    ));
    assert!(matches!(
        bench
            .store
            .dispose_remote_generation_admission_without_dispatch(
                &done.commit,
                RemoteGenerationPreDispatchRefusalReason::DispatchRefused,
            ),
        Err(StoreError::EvidenceUnavailable(_))
    ));
    let fact = native(bench, &done, None);
    let unknown = observation(
        bench,
        &done,
        &fact,
        ActionState::OutcomeUnknown,
        Some(REMOTE_PROBE_OUTCOME_UNKNOWN),
    );
    bench
        .store
        .commit_managed_generation_observation(&done.permit, unknown, None)
        .unwrap();
    assert_eq!(resources(&bench.store, probe), Resources::dispatched(1));
    assert_eq!(
        bench.store.budget_account(GLOBAL).unwrap().reserved_micros,
        computed_worst_case()
    );
}

fn assert_bound_pre_dispatch_refusal_releases_all(bench: &Bench, profile: &RemoteProfile) {
    let grant = mandate(bench, profile);
    let probe = ProviderProbeId::from_u128(0xf012_2e01);
    let (cmd, record) =
        prepare(bench, profile, probe, DataLocality::ApprovedRemote, grant).unwrap();
    decide(bench, &cmd, probe);
    let commit = admit(bench, probe).unwrap();
    let inputs = bench.store.read_admitted_remote_probe(&commit).unwrap();
    let admission = RemoteGenerationAdmission { commit, inputs };
    assert_eq!(
        bench
            .store
            .execution_admission_snapshot(bench.pool)
            .unwrap()
            .pool
            .current_occupation,
        1
    );
    assert_eq!(resources(&bench.store, probe), Resources::held(1));
    assert_eq!(
        bench.store.budget_account(GLOBAL).unwrap().reserved_micros,
        computed_worst_case()
    );
    revoke_mandate(bench, grant);
    assert!(
        bench
            .store
            .read_remote_generation_authorizing(&admission)
            .is_err()
    );
    let refusal = admission
        .bind_pre_dispatch_refusal(RemoteGenerationPreDispatchRefusalReason::AdmissionInvalidated)
        .unwrap();
    let cursor = bench
        .store
        .commit_remote_generation_pre_dispatch_refusal(&admission, &refusal)
        .unwrap();
    assert_eq!(
        bench
            .store
            .commit_remote_generation_pre_dispatch_refusal(&admission, &refusal)
            .unwrap(),
        cursor
    );
    let divergent = admission
        .bind_pre_dispatch_refusal(RemoteGenerationPreDispatchRefusalReason::DispatchRefused)
        .unwrap();
    assert!(
        bench
            .store
            .commit_remote_generation_pre_dispatch_refusal(&admission, &divergent)
            .is_err()
    );
    assert_eq!(probe_state(&bench.store, probe), ("ended".to_owned(), None));
    assert_eq!(
        bench
            .store
            .inspect_broker_action(record.context.action_id)
            .unwrap()
            .unwrap()
            .state,
        ActionState::Denied
    );
    assert_eq!(
        resources(&bench.store, probe),
        Resources::released_without_dispatch()
    );
    assert_eq!(
        bench
            .store
            .execution_admission_snapshot(bench.pool)
            .unwrap()
            .pool
            .current_occupation,
        0
    );
    let acct = bench.store.budget_account(GLOBAL).unwrap();
    assert_eq!(
        (acct.reserved_micros, acct.spent_micros),
        (MicrosAmount::ZERO, MicrosAmount::ZERO)
    );
}

fn assert_direct_admission_disposal_releases_all(bench: &Bench, profile: &RemoteProfile) {
    let grant = mandate(bench, profile);
    let probe = ProviderProbeId::from_u128(0xf012_2e02);
    let (cmd, _) = prepare(bench, profile, probe, DataLocality::ApprovedRemote, grant).unwrap();
    decide(bench, &cmd, probe);
    let commit = admit(bench, probe).unwrap();
    revoke_mandate(bench, grant);
    assert!(bench.store.read_admitted_remote_probe(&commit).is_err());
    bench
        .store
        .dispose_remote_generation_admission_without_dispatch(
            &commit,
            RemoteGenerationPreDispatchRefusalReason::AdmissionInvalidated,
        )
        .unwrap();
    assert_eq!(
        resources(&bench.store, probe),
        Resources::released_without_dispatch()
    );
    assert_eq!(
        bench
            .store
            .execution_admission_snapshot(bench.pool)
            .unwrap()
            .pool
            .current_occupation,
        0
    );
}

// T-F012-006/016 / AC-F012-006 / REQ-MODEL-006 REQ-MODEL-016 : un échec pré-dispatch (ex. mandat
// révoqué entre admission et permis) libère complètement slot 5/50, max_inflight, bail et budget ;
// dès qu'un marqueur de dispatch existe, la disposition est refusée et OutcomeUnknown prévaut.
#[test]
fn t_f012_006_remote_probe_pre_dispatch_refusal_releases_slot_inflight_lease_and_budget() {
    let bench = open();
    let profile = remote_profile(
        &bench.store,
        "openai",
        ProviderDialectKind::OpenaiResponses,
        1,
    );
    account(
        &bench.store,
        GLOBAL,
        BudgetScopeType::Global,
        "global",
        1_000_000,
    );
    // 1. Admission puis révocation du mandat avant autorisation/permis : libération via binding.
    assert_bound_pre_dispatch_refusal_releases_all(&bench, &profile);
    // 2. max_inflight=1 libéré : une 2e sonde s'admet, puis libération directe si lecture échoue.
    assert_direct_admission_disposal_releases_all(&bench, &profile);
    // 3. Après marqueur de dispatch engagé : disposition strictement refusée, OutcomeUnknown gardé.
    assert_post_dispatch_refusal_blocked_and_outcome_unknown_preserved(&bench, &profile);
}

fn assert_pre_dispatch_refusal_unblocks_waiting_remote_probe(
    bench: &Bench,
    profile: &RemoteProfile,
    grant: ReceiptId,
) {
    let probe3 = ProviderProbeId::from_u128(0xf012_2f03);
    let probe4 = ProviderProbeId::from_u128(0xf012_2f04);
    let (cmd3, _) = prepare(bench, profile, probe3, DataLocality::ApprovedRemote, grant).unwrap();
    let (cmd4, _) = prepare(bench, profile, probe4, DataLocality::ApprovedRemote, grant).unwrap();
    decide(bench, &cmd3, probe3);
    let commit3 = admit(bench, probe3).unwrap();
    let inputs3 = bench.store.read_admitted_remote_probe(&commit3).unwrap();
    let admission3 = RemoteGenerationAdmission {
        commit: commit3,
        inputs: inputs3,
    };
    let decision4 = decide(bench, &cmd4, probe4);
    assert!(eligibility_of(bench, probe4).is_none());
    assert!(admit(bench, probe4).is_err());
    let refusal3 = admission3
        .bind_pre_dispatch_refusal(RemoteGenerationPreDispatchRefusalReason::PreparationRefused)
        .unwrap();
    bench
        .store
        .commit_remote_generation_pre_dispatch_refusal(&admission3, &refusal3)
        .unwrap();
    assert!(eligibility_of(bench, probe4).is_some());
    assert_eq!(decide(bench, &cmd4, probe4), decision4);
    let commit4 = admit(bench, probe4).unwrap();
    finish_observed_success(bench, commit4);
    assert_eq!(
        probe_state(&bench.store, probe4),
        ("ended".to_owned(), None)
    );
    assert_eq!(
        bench
            .store
            .execution_admission_snapshot(bench.pool)
            .unwrap()
            .pool
            .current_occupation,
        0
    );
}

// T-F012-006/015 / AC-F012-015 / REQ-MODEL-006 REQ-MODEL-015 REQ-MODEL-016 : sous contention
// `max_inflight = 1`, une 2e sonde distante est bloquée sans réservation, puis n'est jamais
// orpheline dès libération de la 1re : elle s'admet et s'exécute proprement.
#[test]
fn t_f012_006_remote_probe_max_inflight_contention_never_orphans_waiting_probe() {
    let bench = open();
    let profile = remote_profile(
        &bench.store,
        "openai",
        ProviderDialectKind::OpenaiResponses,
        1,
    );
    let grant = mandate(&bench, &profile);
    account(
        &bench.store,
        GLOBAL,
        BudgetScopeType::Global,
        "global",
        1_000_000,
    );
    let probe1 = ProviderProbeId::from_u128(0xf012_2f01);
    let probe2 = ProviderProbeId::from_u128(0xf012_2f02);
    let (cmd1, _) = prepare(
        &bench,
        &profile,
        probe1,
        DataLocality::ApprovedRemote,
        grant,
    )
    .unwrap();
    let (cmd2, record2) = prepare(
        &bench,
        &profile,
        probe2,
        DataLocality::ApprovedRemote,
        grant,
    )
    .unwrap();
    decide(&bench, &cmd1, probe1);
    let commit1 = admit(&bench, probe1).unwrap();
    // (a) Contention max_inflight = 1 : la 2e sonde est bloquée sans éligibilité ni réservation.
    let decision2 = decide(&bench, &cmd2, probe2);
    assert_eq!(
        probe_state(&bench.store, probe2),
        ("queued".to_owned(), None)
    );
    assert_eq!(evidence_count(&bench.store, record2.context.action_id), 1);
    assert!(eligibility_of(&bench, probe2).is_none());
    assert!(admit(&bench, probe2).is_err());
    assert_eq!(resources(&bench.store, probe2), Resources::free());
    assert_eq!(
        bench.store.budget_account(GLOBAL).unwrap().reserved_micros,
        computed_worst_case()
    );
    // Rejeu pendant la contention : même décision engagée, toujours bloquée, aucune preuve double.
    assert_eq!(decide(&bench, &cmd2, probe2), decision2);
    assert_eq!(evidence_count(&bench.store, record2.context.action_id), 1);
    assert!(eligibility_of(&bench, probe2).is_none());
    // (b) Libération de la 1re sonde : la 2e n'est pas orpheline et s'exécute proprement.
    finish_observed_success(&bench, commit1);
    assert!(eligibility_of(&bench, probe2).is_some());
    assert_eq!(decide(&bench, &cmd2, probe2), decision2);
    assert_eq!(evidence_count(&bench.store, record2.context.action_id), 1);
    let commit2 = admit(&bench, probe2).unwrap();
    finish_observed_success(&bench, commit2);
    let settled = i64::try_from(EXPECTED_COST_MICROS).unwrap();
    assert_eq!(
        probe_state(&bench.store, probe2),
        ("ended".to_owned(), None)
    );
    assert_eq!(
        resources(&bench.store, probe2),
        Resources::ended("settled", Some(settled))
    );
    let acct = bench.store.budget_account(GLOBAL).unwrap();
    assert_eq!(
        (acct.reserved_micros, acct.spent_micros),
        (
            MicrosAmount::ZERO,
            MicrosAmount::new(EXPECTED_COST_MICROS * 2)
        )
    );
    // (c) Libération pré-dispatch débloque aussi une sonde distante bloquée par max_inflight = 1.
    assert_pre_dispatch_refusal_unblocks_waiting_remote_probe(&bench, &profile, grant);
}

// F012-R02 : un refus fournisseur avant génération (401) sur un dispatch réclamé d'une sonde
// distante libère atomiquement la place, le bail et la réservation de budget.
#[test]
fn t_f012_r02_remote_probe_provider_refusal_after_claim_releases_budget_and_place() {
    let (bench, _profile, placed) =
        placed(ProviderDialectKind::OpenaiResponses, "openai", 0xf012_2f01);
    let probe = placed.record.context.probe_id;
    let mut done = dispatch(&bench, admit(&bench, probe).unwrap());
    let identity = (
        done.permit.commit().action_id,
        done.permit.dispatch_id(),
        done.permit.transport_digest(),
    );
    bench
        .store
        .claim_managed_generation_dispatch(&mut done.permit, identity.0, identity.1, identity.2)
        .unwrap();
    let fact = native(&bench, &done, None);
    let refused = observation(
        &bench,
        &done,
        &fact,
        ActionState::ObservedFailure,
        Some("provider_authentication_refused"),
    );
    bench
        .store
        .commit_managed_generation_observation(&done.permit, refused, None)
        .unwrap();
    let action = bench
        .store
        .inspect_broker_action(identity.0)
        .unwrap()
        .unwrap();
    assert_eq!(action.state, ActionState::ObservedFailure);
    assert_eq!(probe_state(&bench.store, probe), ("ended".to_owned(), None));
    assert_eq!(
        resources(&bench.store, probe),
        Resources::ended("released", None)
    );
    let acct = bench.store.budget_account(GLOBAL).unwrap();
    assert_eq!(
        (acct.reserved_micros, acct.spent_micros),
        (MicrosAmount::ZERO, MicrosAmount::ZERO)
    );
}

// F012-R03 : les catégories disjointes normalisées (OpenAI 1000-600=400 vs Anthropic 400,
// cache_read 600, cache_write 0, sortie 10) règlent exactement 1000 µUSD au tarif déclaré
// (2_000_000 / 200_000 / 2_500_000 / 8_000_000) sans double comptage.
#[test]
fn t_f012_r03_disjoint_cache_categories_settle_exact_1000_micro_usd() {
    let bench = open();
    let pricing = json!({
        "kind": "user_declared",
        "entry": {
            "currency": "USD",
            "input_micros_per_million": 2_000_000,
            "cached_input_micros_per_million": 200_000,
            "cache_write_micros_per_million": 2_500_000,
            "output_micros_per_million": 8_000_000,
            "observed_at_ms": 0,
            "valid_until_ms": 120_000,
            "source_url": null
        },
        "stale_policy": "block"
    });
    let profile = remote_profile_with_pricing(
        &bench.store,
        "openai",
        ProviderDialectKind::OpenaiResponses,
        1,
        pricing,
    );
    account(
        &bench.store,
        GLOBAL,
        BudgetScopeType::Global,
        "global",
        10_000,
    );
    let grant = mandate(&bench, &profile);
    let probe = ProviderProbeId::from_u128(0xf012_2f10);
    let (cmd, _record) =
        prepare(&bench, &profile, probe, DataLocality::ApprovedRemote, grant).unwrap();
    decide(&bench, &cmd, probe);
    let commit = admit(&bench, probe).unwrap();
    let proposal = bench
        .store
        .provider_probe_budget_proposal(probe)
        .unwrap()
        .unwrap();
    let expected_reserved = proposal.charges.first().unwrap().max_micros;
    assert_eq!(
        bench.store.budget_account(GLOBAL).unwrap().reserved_micros,
        expected_reserved
    );
    let mut done = dispatch(&bench, commit);
    let identity = (
        done.permit.commit().action_id,
        done.permit.dispatch_id(),
        done.permit.transport_digest(),
    );
    bench
        .store
        .claim_managed_generation_dispatch(&mut done.permit, identity.0, identity.1, identity.2)
        .unwrap();
    let disjoint = ProbeUsage {
        input: Some(400),
        cached_input: Some(600),
        cache_write: Some(0),
        output: Some(10),
        reasoning: None,
    };
    let fact = native(&bench, &done, Some(disjoint));
    let success = observation(&bench, &done, &fact, ActionState::ObservedSuccess, None);
    bench
        .store
        .commit_managed_generation_observation(&done.permit, success, Some(fact))
        .unwrap();
    let acct = bench.store.budget_account(GLOBAL).unwrap();
    assert_eq!(
        (acct.reserved_micros, acct.spent_micros),
        (MicrosAmount::ZERO, MicrosAmount::new(1_000))
    );
}

#[test]
fn t_g0011_prior_epoch_undispatched_remote_probe_recovery_releases_budget_reservation() {
    let bench = open();
    // Émettre un premier DaemonRecoveryStarted pour que le redémarrage suivant incrémente daemon_epoch -> 2.
    let (_, prev_1, ev_1) = bench
        .store
        .enter_daemon_recovery("boot-epoch-1", DaemonInstanceId::from_u128(0x1))
        .unwrap();
    bench
        .store
        .finish_daemon_recovery(prev_1, ev_1.event_id, Vec::new())
        .unwrap();

    let profile = remote_profile(
        &bench.store,
        "openai",
        ProviderDialectKind::OpenaiResponses,
        1,
    );
    account(
        &bench.store,
        GLOBAL,
        BudgetScopeType::Global,
        "global",
        10_000,
    );
    let grant = mandate(&bench, &profile);
    let probe = ProviderProbeId::from_u128(0xf012_9901);
    let (cmd, _record) =
        prepare(&bench, &profile, probe, DataLocality::ApprovedRemote, grant).unwrap();
    decide(&bench, &cmd, probe);
    let _commit = admit(&bench, probe).unwrap();

    assert_eq!(
        bench.store.budget_account(GLOBAL).unwrap().reserved_micros,
        computed_worst_case(),
        "budget must be held before crash/recovery"
    );

    let (_, prev_2, ev_2) = bench
        .store
        .enter_daemon_recovery("boot-epoch-2", DaemonInstanceId::from_u128(0x2))
        .unwrap();
    bench
        .store
        .finish_daemon_recovery(prev_2, ev_2.event_id, Vec::new())
        .unwrap();

    assert_eq!(
        probe_state(&bench.store, probe).0,
        "failed",
        "undispatched prior-epoch probe must finalize as failed"
    );
    assert_eq!(
        resources(&bench.store, probe),
        Resources::released_without_dispatch(),
        "capacity, lease and budget_reservations must all be released on prior-epoch recovery"
    );
    let acct = bench.store.budget_account(GLOBAL).unwrap();
    assert_eq!(
        (acct.reserved_micros, acct.spent_micros),
        (MicrosAmount::ZERO, MicrosAmount::ZERO),
        "reserved_micros must return to 0 after prior-epoch undispatched probe recovery"
    );
}

#[test]
fn t_m88_03_self_hosted_private_auth_none_generation_probe_admits() {
    for provider_kind in ["llama_cpp", "openai_compatible"] {
        let bench = open();
        let base = generation_fixture::prepare(
            &bench.store,
            1,
            None,
            "nvidia/NVIDIA-Nemotron-3.5-Bolt-E2B-2GB",
        );
        let mut payload = serde_json::to_value(base.configuration.payload).unwrap();
        for (field, value) in [
            ("provider_kind", json!(provider_kind)),
            (
                "dialect",
                json!({"kind": ProviderDialectKind::OpenaiChatCompletions, "version": 1}),
            ),
            (
                "endpoint",
                json!("https://local-llm.ovtp-local-llm.svc.cluster.local:8443/v1"),
            ),
            ("locality", json!("approved_remote")),
            ("server_management", json!("user_managed")),
            ("auth", json!({"kind": "none"})),
            (
                "pricing",
                json!({
                    "kind": "user_declared",
                    "entry": {
                        "currency": "USD", "input_micros_per_million": 0,
                        "cached_input_micros_per_million": null, "cache_write_micros_per_million": null,
                        "output_micros_per_million": 0, "observed_at_ms": 0, "valid_until_ms": 120_000,
                        "source_url": null
                    },
                    "stale_policy": "warn"
                }),
            ),
        ] {
            *payload.get_mut(field).unwrap() = value;
        }
        payload
            .as_object_mut()
            .unwrap()
            .insert("placement_class".into(), json!("self_hosted_private"));
        payload
            .as_object_mut()
            .unwrap()
            .insert("enable_thinking".into(), json!(false));
        let configuration = ProviderProfileConfiguration {
            schema_version: 1,
            profile_id: PROFILE,
            profile_version: 1,
            project_id: None,
            payload: serde_json::from_value(payload).unwrap(),
            secret_binding: None,
            catalog_binding: None,
        };
        let content_object_hash = publish(&bench.store, &configuration);
        bench
            .store
            .commit_command(generation_fixture::request(
                &bench.store,
                ProviderProfilePreparation {
                    configuration,
                    content_object_hash,
                },
                0xf012_8800,
            ))
            .unwrap();
        let profile = RemoteProfile {
            id: PROFILE,
            secret_ref: SecretRef::new("unused-placeholder").unwrap(),
        };
        account(&bench.store, GLOBAL, BudgetScopeType::Global, "global", 0);
        let grant = mandate(&bench, &profile);
        let probe = ProviderProbeId::from_u128(0xf012_8801);
        let (cmd, record) =
            prepare(&bench, &profile, probe, DataLocality::ApprovedRemote, grant).unwrap();
        assert!(
            record.context.preparation.secret_refs.is_empty(),
            "{provider_kind}: auth=none must record zero secret_refs"
        );
        decide(&bench, &cmd, probe);
        let admitted = admit(&bench, probe).unwrap_or_else(|e| {
            panic!("{provider_kind}: self_hosted_private auth=none probe must admit: {e:?}")
        });
        let inputs = bench.store.read_admitted_remote_probe(&admitted).unwrap();
        assert_eq!(
            inputs.transport.route,
            "https://local-llm.ovtp-local-llm.svc.cluster.local:8443/v1/chat/completions"
        );
        assert!(
            inputs.transport.secret_ref.is_none(),
            "{provider_kind}: self_hosted_private auth=none transport must hold no secret_ref"
        );
        let body_json: Value = serde_json::from_slice(&inputs.body).unwrap();
        assert_eq!(
            body_json.get("chat_template_kwargs"),
            Some(&json!({ "enable_thinking": false })),
            "{provider_kind}: enable_thinking=false must propagate into the admitted remote probe body"
        );
    }
}

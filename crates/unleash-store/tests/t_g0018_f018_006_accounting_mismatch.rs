// SPDX-License-Identifier: Apache-2.0
//! T-F018-006 (`REQ-REC-006`) — réconciliation comptable capacité/budgets/leases,
//! détection `AccountingMismatch` avec gel strictement ciblé des pools/comptes concernés,
//! rétention durable des coûts inconnus au travers des redémarrages et libération de slot
//! uniquement après neutralisation locale vérifiée.

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "Fixtures de persistance SQLite déterministes dans le test d'intégration"
)]

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::Map;
use unleash_domain::{
    AccountId, ActionId, ActorId, AdmissionClass, AgentId, DaemonMode, IdGeneratorPort,
    InvocationId, MicrosAmount, PoolId, ProjectId, RequestId, ReservationId, Revision,
    Sha256Digest, WaitReason,
};
use unleash_protocol::{CommandEnvelope, ProtocolVersion, ReasonCode, ReceiptState};
use unleash_store::policies_secrets::{AlertSeverity, AlertState, CallerRole, ListAlertsFilter};
use unleash_store::{
    AccountingDivergenceKind, AdmissionCommit, AdmissionDecision, AdmissionEligibilityObservation,
    AdmissionOutcome, AdmissionUnit, AdmissionUrgency, AggregateKind, BudgetAccountCharge,
    BudgetReservationRequest, BudgetScopeType, CapacityPoolState, CapacityReservationRequest,
    CommandMutation, CommitCommandRequest, ExecutionPoolParams, PrepareObjectRequest,
    PricingCheckStatus, PublishObjectReferenceRequest, RepairAccountingRequest, StoreConfig,
    StoreError, UnleashStore, VerifiedWorkerNeutralization, WorkerNeutralizationOutcome,
    WriteCriticality,
};
use unleash_testkit::{DeterministicIdGenerator, local_test_dir};
use uuid::Uuid;

const EXEC_POOL: PoolId = PoolId::from_u128(1);
const UNRELATED_BROWSER_POOL: PoolId = PoolId::from_u128(2);

struct FixtureIds {
    project: ProjectId,
    acc_global: AccountId,
    acc_project: AccountId,
    acc_alpha: AccountId,
    acc_beta: AccountId,
    bundle_obj: Sha256Digest,
}

fn setup_store(dir: &std::path::Path, seed: u64) -> (UnleashStore, Arc<DeterministicIdGenerator>) {
    let ids = Arc::new(DeterministicIdGenerator::new(seed));
    let mut cfg = StoreConfig::new(dir);
    cfg.id_generator = ids.clone();
    let store = UnleashStore::open(cfg).expect("ouverture UnleashStore");
    let (_, prev, started) = store
        .enter_daemon_recovery(
            "boot-f018-006",
            unleash_domain::DaemonInstanceId::from_u128(u128::from(seed)),
        )
        .expect("enter recovery");
    let (ready, _) = store
        .finish_daemon_recovery(prev, started.event_id, Vec::new())
        .expect("finish recovery");
    assert_eq!(ready.mode, DaemonMode::Ready);
    (store, ids)
}

fn publish_cas_json(store: &UnleashStore, bytes: &[u8], owner_id: &str) -> Sha256Digest {
    let object_hash = Sha256Digest::from_bytes(bytes);
    let handle = store
        .prepare_object(PrepareObjectRequest {
            object_hash,
            byte_length: bytes.len() as u64,
            media_type: "application/json".to_owned(),
            owner_kind: "evidence".to_owned(),
            owner_id: owner_id.to_owned(),
        })
        .expect("prepare CAS");
    store
        .write_prepared_object_bytes(&handle, bytes)
        .expect("write CAS bytes");
    store
        .publish_object_reference(PublishObjectReferenceRequest {
            pin_id: handle.pin_id,
            object_hash,
            object_generation: handle.object_generation,
            owner_kind: "evidence".to_owned(),
            owner_id: owner_id.to_owned(),
            source_field: "fixture".to_owned(),
        })
        .expect("publish CAS ref");
    object_hash
}

fn seed_fixture_budgets(
    store: &UnleashStore,
    project: ProjectId,
) -> (AccountId, AccountId, AccountId, AccountId) {
    let acc_global = AccountId::from_u128(10);
    let acc_project = AccountId::from_u128(11);
    let acc_alpha = AccountId::from_u128(12);
    let acc_beta = AccountId::from_u128(13);

    for (acc, scope_type, scope_key, limit) in [
        (
            acc_global,
            BudgetScopeType::Global,
            "global".to_owned(),
            10_000,
        ),
        (
            acc_project,
            BudgetScopeType::Project,
            project.to_string(),
            10_000,
        ),
        (
            acc_alpha,
            BudgetScopeType::Provider,
            "provider-alpha".to_owned(),
            5_000,
        ),
        (
            acc_beta,
            BudgetScopeType::Provider,
            "provider-beta".to_owned(),
            5_000,
        ),
    ] {
        store
            .upsert_budget_account(acc, scope_type, &scope_key, "USD", MicrosAmount::new(limit))
            .expect("seed budget account");
    }
    (acc_global, acc_project, acc_alpha, acc_beta)
}

fn seed_pools_projects_and_budgets(
    store: &UnleashStore,
    ids: &DeterministicIdGenerator,
) -> FixtureIds {
    let authority = store.active_authority_generation().expect("authority");
    let project = ProjectId::from_uuid(ids.new_uuid());
    let bundle_obj = publish_cas_json(store, br#"{"fixture":"f018-006"}"#, "fixture:f018-006");
    for (pid, kind, actor) in [
        ("user:louis", "user", "user:louis"),
        ("p-sys", "system", "system:broker"),
        ("eligibility-obs", "system", "test:eligibility"),
    ] {
        store
            .register_principal(pid, kind, actor)
            .expect("register principal");
    }

    store
        .commit_command(CommitCommandRequest {
            actor_id: ActorId::new("user:louis").expect("actor"),
            envelope: CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_uuid(ids.new_uuid()),
                command_id: ids.new_command_id(),
                authority_generation: authority,
                actor_ref: Some("user:louis".to_owned()),
                project_id: Some(project),
                aggregate_id: project.as_uuid(),
                expected_revision: Revision::INITIAL,
                command_type: "CreateProject".to_owned(),
                payload: Map::new(),
            },
            target_aggregate: AggregateKind::Project,
            operation_id: None,
            receipt_state: ReceiptState::Completed,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::CreateProject {
                project_id: project,
                name: "proj-accounting".to_owned(),
                weight: 1,
            },
            events: vec![],
            capacity_reservations: vec![],
            budget_reservations: vec![],
        })
        .expect("create project");

    store
        .configure_execution_pool(ExecutionPoolParams {
            pool_id: EXEC_POOL,
            ..ExecutionPoolParams::default()
        })
        .expect("configure exec pool");

    store
        .execute_in_writer_tx(WriteCriticality::Critical, |tx, _| {
            tx.execute(
                "INSERT INTO capacity_pools
                 (pool_id, pool_kind, scope_key, unit, requested_limit, effective_limit, admissions_frozen, hard_limit, revision)
                 VALUES (?1, 'browser', 'global', 'browser_context', 4, 4, 0, 16, 1)",
                [UNRELATED_BROWSER_POOL.to_string()],
            )?;
            Ok(())
        })
        .expect("create unrelated browser pool");

    let (acc_global, acc_project, acc_alpha, acc_beta) = seed_fixture_budgets(store, project);
    FixtureIds {
        project,
        acc_global,
        acc_project,
        acc_alpha,
        acc_beta,
        bundle_obj,
    }
}

fn seed_queued_invocation(
    store: &UnleashStore,
    ids: &DeterministicIdGenerator,
    fx: &FixtureIds,
    inv_num: u128,
) -> InvocationId {
    let inv_id = InvocationId::from_u128(inv_num);
    let agent_id = AgentId::from_u128(10_000 + inv_num);
    let session_id = Uuid::from_u128(20_000 + inv_num);
    let manifest_id = Uuid::from_u128(30_000 + inv_num);
    let event_id = Uuid::from_u128(40_000 + inv_num);
    let bundle_hash = inv_id.to_string();
    let daemon = store.daemon_state().expect("daemon state");
    let obj_str = fx.bundle_obj.to_string();
    let proj_str = fx.project.to_string();

    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            tx.execute(
                "INSERT INTO agents(agent_id, level, project_id, state, revision)
                 VALUES(?1, 'N', ?2, 'eligible', 0)",
                rusqlite::params![agent_id.to_string(), proj_str],
            )?;
            tx.execute(
                "INSERT INTO sessions(session_id, agent_id, revision, state, created_at_ms)
                 VALUES(?1, ?2, 0, 'open', ?3)",
                rusqlite::params![session_id.to_string(), agent_id.to_string(), now.as_i64()],
            )?;
            tx.execute(
                "INSERT INTO context_manifests(
                    manifest_id, session_id, base_session_revision, content_hash, schema_version, created_at_ms
                 ) VALUES(?1, ?2, 0, ?3, 1, ?4)",
                rusqlite::params![manifest_id.to_string(), session_id.to_string(), obj_str, now.as_i64()],
            )?;
            tx.execute(
                "INSERT INTO effective_bundles(
                    bundle_hash, schema_version, role_version_id, requested_model_profile_version_id,
                    allowed_model_policy_hash, initial_context_manifest_id, scope_id, scope_revision,
                    content_object_hash
                 ) VALUES(?1, 1, 'role-v1', 'model-v1', ?2, ?3, ?4, 0, ?2)",
                rusqlite::params![bundle_hash, obj_str, manifest_id.to_string(), proj_str],
            )?;
            tx.execute(
                "INSERT INTO events(
                    event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision,
                    event_ordinal, event_type, schema_version, project_id, actor_ref, actor_id,
                    occurred_at_ms, recorded_at_ms, payload_json, payload_state, payload_hash,
                    sensitivity, causation_kind, causation_id, correlation_id
                 ) VALUES(
                    ?1, ?2, 'invocation', ?3, 1, 0, 'InvocationQueued', 1, ?4,
                    'test:f018-006', 'test:f018-006', ?5, ?5, '{}', 'full', ?6,
                    'restricted', 'external', ?1, ?1
                 )",
                rusqlite::params![
                    event_id.to_string(),
                    daemon.stream_id.to_string(),
                    inv_id.to_string(),
                    proj_str,
                    now.as_i64(),
                    obj_str,
                ],
            )?;
            tx.execute(
                "INSERT INTO invocations(
                    invocation_id, agent_id, session_id, trigger_event_id, effective_bundle_hash,
                    context_manifest_id, state, admission_class, revision, created_at_ms
                 ) VALUES(?1, ?2, ?3, ?4, ?1, ?5, 'queued', 'work', 0, ?6)",
                rusqlite::params![
                    inv_id.to_string(),
                    agent_id.to_string(),
                    session_id.to_string(),
                    event_id.to_string(),
                    manifest_id.to_string(),
                    now.as_i64(),
                ],
            )?;
            Ok(())
        })
        .expect("seed invocation");

    let snap = store
        .execution_admission_snapshot(EXEC_POOL)
        .expect("snapshot");
    let evidence_id = ids.new_uuid();
    store
        .record_admission_eligibility(AdmissionEligibilityObservation {
            evidence_id,
            observer_principal_id: "eligibility-obs".to_owned(),
            object_hash: fx.bundle_obj,
            unit: AdmissionUnit::Invocation(inv_id),
            unit_revision: Revision::INITIAL,
            urgency: AdmissionUrgency::Ordinary,
            source_revision: snap.source_revision,
            authority_generation: snap.authority_generation,
            daemon_epoch: snap.daemon_epoch,
            valid_until: unleash_domain::TimestampMs::new(i64::MAX),
        })
        .expect("record eligibility");

    inv_id
}

fn admit_invocation(
    store: &UnleashStore,
    fx: &FixtureIds,
    inv_id: InvocationId,
) -> AdmissionCommit {
    let snap = store
        .execution_admission_snapshot(EXEC_POOL)
        .expect("snapshot");
    let project = fx.project;
    let outcome = store
        .commit_execution_admission(EXEC_POOL, snap.token, move |_| {
            Ok(AdmissionDecision::Admit {
                unit: AdmissionUnit::Invocation(inv_id),
                deficit_deltas: BTreeMap::from([(Some(project), 0)]),
                consecutive_controls: 0,
                budgets: vec![],
            })
        })
        .expect("admit invocation");
    match outcome {
        AdmissionOutcome::Admitted(commit) => *commit,
        AdmissionOutcome::Unchanged => panic!("admission attendue pour {inv_id}"),
    }
}

fn create_action_with_budget(
    store: &UnleashStore,
    ids: &DeterministicIdGenerator,
    fx: &FixtureIds,
    inv_id: InvocationId,
    attempt_id: unleash_domain::AttemptId,
    action_id: ActionId,
    (provider_acc, max_micros): (AccountId, u64),
) {
    let authority = store.active_authority_generation().expect("authority");
    store
        .commit_command(CommitCommandRequest {
            actor_id: ActorId::new("user:louis").expect("actor"),
            envelope: CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_uuid(ids.new_uuid()),
                command_id: ids.new_command_id(),
                authority_generation: authority,
                actor_ref: Some("user:louis".to_owned()),
                project_id: Some(fx.project),
                aggregate_id: action_id.as_uuid(),
                expected_revision: Revision::INITIAL,
                command_type: "CreateAction".to_owned(),
                payload: Map::new(),
            },
            target_aggregate: AggregateKind::Action,
            operation_id: None,
            receipt_state: ReceiptState::Accepted,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::CreateAction {
                action_id,
                origin_kind: "invocation".to_owned(),
                control_principal_id: None,
                run_id: None,
                step_id: None,
                invocation_id: Some(inv_id),
                attempt_id: Some(attempt_id),
                replay_worker_id: None,
                action_type: "http.provider.call".to_owned(),
                payload_hash: Sha256Digest::from_bytes(action_id.to_string().as_bytes()),
                reconcile_strategy: "observe_then_decide".to_owned(),
                policy_revision: 1,
                resource_lease_id: None,
            },
            events: vec![],
            capacity_reservations: vec![],
            budget_reservations: vec![BudgetReservationRequest {
                action_id,
                model_id: "remote-provider-fixture".to_owned(),
                pricing_version: "v1".to_owned(),
                pricing_status: PricingCheckStatus::Valid,
                max_request_hash: Sha256Digest::from_bytes(b"bounded-req"),
                charges: vec![
                    BudgetAccountCharge {
                        account_id: fx.acc_global,
                        max_micros: MicrosAmount::new(max_micros),
                    },
                    BudgetAccountCharge {
                        account_id: fx.acc_project,
                        max_micros: MicrosAmount::new(max_micros),
                    },
                    BudgetAccountCharge {
                        account_id: provider_acc,
                        max_micros: MicrosAmount::new(max_micros),
                    },
                ],
            }],
        })
        .expect("create action + multi-account budget");
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Scénario complet REQ-REC-006 : divergence multi-comptes/capacité, gel ciblé, rétention unknown, réparation auditée"
)]
fn t_f018_006_accounting_mismatch_freezes_only_impacted_pool_and_retains_unknown_costs() {
    let dir = local_test_dir("f018-006-mismatch").expect("temp dir");
    let (store, ids) = setup_store(dir.path(), 0xF018_0006);
    let fx = seed_pools_projects_and_budgets(&store, &ids);

    // 1. Deux invocations réelles admises :
    //    - inv_alpha possède une action en outcome_unknown (coût provider-alpha = 400 retenu en `unknown`),
    //    - inv_beta possède une réservation active propre sur provider-beta = 300.
    let inv_alpha = seed_queued_invocation(&store, &ids, &fx, 1);
    let seat_alpha = admit_invocation(&store, &fx, inv_alpha);
    let act_alpha = ActionId::from_u128(5001);
    create_action_with_budget(
        &store,
        &ids,
        &fx,
        inv_alpha,
        seat_alpha.attempt_id.expect("attempt alpha"),
        act_alpha,
        (fx.acc_alpha, 400),
    );
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
            tx.execute(
                "UPDATE actions SET state = 'outcome_unknown', revision = revision + 1 WHERE action_id = ?1",
                [act_alpha.to_string()],
            )?;
            Ok(())
        })
        .expect("mark action outcome_unknown");
    store
        .mark_action_budget_unknown(act_alpha)
        .expect("mark budget unknown");

    let inv_beta = seed_queued_invocation(&store, &ids, &fx, 2);
    let seat_beta = admit_invocation(&store, &fx, inv_beta);
    let act_beta = ActionId::from_u128(5002);
    create_action_with_budget(
        &store,
        &ids,
        &fx,
        inv_beta,
        seat_beta.attempt_id.expect("attempt beta"),
        act_beta,
        (fx.acc_beta, 300),
    );

    // Baseline saine : zéro divergence et 3 réservations (global/project/provider-alpha = 3 * 400) retenues en `unknown`.
    let clean = store
        .reconcile_accounting()
        .expect("réconciliation initiale saine");
    assert!(clean.divergences.is_empty());
    assert_eq!(clean.unknown_reserved_micros, MicrosAmount::new(1200));
    assert_eq!(clean.unknown_reservation_count, 3);

    // 2. Injection de divergences réelles :
    //    a) Dérive comptable sur provider-alpha (reserved_micros tombé à 0 malgré réservation unknown=400).
    //    b) Réservation de capacité orpheline sur EXEC_POOL liée à une invocation déjà completed.
    let inv_completed = seed_queued_invocation(&store, &ids, &fx, 3);
    let orphan_seat = admit_invocation(&store, &fx, inv_completed);
    let authority = store.active_authority_generation().expect("authority");
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
            tx.execute(
                "UPDATE budget_accounts SET reserved_micros = 0 WHERE account_id = ?1",
                [fx.acc_alpha.to_string()],
            )?;
            tx.execute(
                "UPDATE invocations SET state = 'completed', revision = revision + 1 WHERE invocation_id = ?1",
                [inv_completed.to_string()],
            )?;
            tx.execute(
                "UPDATE invocation_attempts SET state = 'ended' WHERE invocation_id = ?1",
                [inv_completed.to_string()],
            )?;
            Ok(())
        })
        .expect("inject accounting drift + orphan seat");

    // 3. `reconcile_accounting` détecte la double divergence, gèle EXEC_POOL et retourne AccountingMismatch.
    let mismatch_err = store
        .reconcile_accounting()
        .expect_err("divergence comptable doit échouer sur AccountingMismatch");
    assert!(
        matches!(mismatch_err, StoreError::AccountingMismatch(_)),
        "attendu AccountingMismatch, reçu {mismatch_err:?}"
    );
    assert_eq!(
        mismatch_err.reason_code(),
        Some(ReasonCode::AccountingMismatch)
    );

    let report = store
        .inspect_accounting_reconciliation()
        .expect("inspect report");
    assert!(
        report.divergences.iter().any(|d| d.kind
            == AccountingDivergenceKind::BudgetReservedMismatch
            && d.subject_id == fx.acc_alpha.to_string()),
        "divergence budget_account alpha absente : {:?}",
        report.divergences
    );
    assert!(
        report.divergences.iter().any(|d| d.kind
            == AccountingDivergenceKind::OrphanCapacityReservation
            && d.subject_id == orphan_seat.reservation_id.to_string()),
        "divergence orphan capacity absente : {:?}",
        report.divergences
    );
    // Coût inconnu préservé même en présence d'AccountingMismatch.
    assert_eq!(report.unknown_reserved_micros, MicrosAmount::new(1200));
    assert_eq!(report.unknown_reservation_count, 3);

    // Alertes bloquantes persistées & événement AccountingMismatchDetected journalisé.
    let alerts = store
        .list_alerts(&ListAlertsFilter {
            project_id: None,
            state: Some(AlertState::Active),
            severity: Some(AlertSeverity::Blocking),
            include_blocking_regardless_of_filter: true,
        })
        .expect("list active alerts");
    assert!(
        alerts
            .iter()
            .any(|a| a.kind == "accounting_mismatch" && a.subject_id == EXEC_POOL.to_string()),
        "alerte bloquante manquante sur EXEC_POOL : {alerts:?}"
    );
    assert!(
        alerts
            .iter()
            .any(|a| a.kind == "accounting_mismatch" && a.subject_id == fx.acc_alpha.to_string()),
        "alerte bloquante manquante sur provider-alpha : {alerts:?}"
    );

    // 4. Isolation stricte :
    //    - EXEC_POOL est gelé (`admissions_frozen = true`) et refuse les nouvelles réservations capacité.
    //    - provider-alpha refuse toute nouvelle réservation budgétaire (tout-ou-rien sur global+alpha).
    //    - UNRELATED_BROWSER_POOL reste OUVERT et accepte une réservation.
    //    - provider-beta reste OUVERT et accepte une réservation budgétaire.
    let exec_state: CapacityPoolState = store
        .execution_pool_state(EXEC_POOL)
        .expect("exec pool state");
    assert!(exec_state.admissions_frozen);

    let browser_pool_state = store
        .execution_pool_state(UNRELATED_BROWSER_POOL)
        .expect("browser pool state");
    assert!(
        !browser_pool_state.admissions_frozen,
        "le pool navigateur sans divergence doit rester ouvert"
    );

    // Tentative de réservation capacité sur EXEC_POOL bloqué -> AccountingMismatch.
    let daemon_rev = store.daemon_state().expect("daemon").revision;
    let blocked_exec_cap = store.commit_command(CommitCommandRequest {
        actor_id: ActorId::new("user:louis").expect("actor"),
        envelope: CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_uuid(ids.new_uuid()),
            command_id: ids.new_command_id(),
            authority_generation: authority,
            actor_ref: Some("user:louis".to_owned()),
            project_id: Some(fx.project),
            aggregate_id: authority.as_uuid(),
            expected_revision: daemon_rev,
            command_type: "AdmitBlockedPool".to_owned(),
            payload: Map::new(),
        },
        target_aggregate: AggregateKind::Daemon,
        operation_id: None,
        receipt_state: ReceiptState::Accepted,
        result_ref: None,
        retention_days_override: None,
        fence_assertion: None,
        mutation: CommandMutation::NoopDaemonBump,
        events: vec![],
        capacity_reservations: vec![CapacityReservationRequest {
            reservation_id: ReservationId::from_u128(9101),
            pool_id: EXEC_POOL,
            execution_owner: None,
            owner_type: "agent_invocation".to_owned(),
            owner_id: inv_beta.to_string(),
            admission_class: Some(AdmissionClass::Work),
            amount: 1,
        }],
        budget_reservations: vec![],
    });
    assert!(
        matches!(blocked_exec_cap, Err(StoreError::AccountingMismatch(_))),
        "EXEC_POOL gelé doit refuser avec AccountingMismatch : {blocked_exec_cap:?}"
    );

    // Tentative de réservation capacité sur UNRELATED_BROWSER_POOL (non concerné) -> réussit !
    let browser_ctx_id = Uuid::from_u128(9201);
    store
        .commit_command(CommitCommandRequest {
            actor_id: ActorId::new("user:louis").expect("actor"),
            envelope: CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_uuid(ids.new_uuid()),
                command_id: ids.new_command_id(),
                authority_generation: authority,
                actor_ref: Some("user:louis".to_owned()),
                project_id: Some(fx.project),
                aggregate_id: authority.as_uuid(),
                expected_revision: store.daemon_state().expect("daemon").revision,
                command_type: "AdmitUnrelatedBrowserPool".to_owned(),
                payload: Map::new(),
            },
            target_aggregate: AggregateKind::Daemon,
            operation_id: None,
            receipt_state: ReceiptState::Accepted,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::NoopDaemonBump,
            events: vec![],
            capacity_reservations: vec![CapacityReservationRequest {
                reservation_id: ReservationId::from_u128(9202),
                pool_id: UNRELATED_BROWSER_POOL,
                execution_owner: None,
                owner_type: "browser_context".to_owned(),
                owner_id: browser_ctx_id.to_string(),
                admission_class: None,
                amount: 1,
            }],
            budget_reservations: vec![],
        })
        .expect("pool navigateur sain doit rester ouvert");

    // Tentative budgétaire incluant provider-alpha bloqué -> AccountingMismatch tout-ou-rien (global intact).
    let act_blocked = ActionId::from_u128(5003);
    let global_before = store
        .budget_account(fx.acc_global)
        .expect("global")
        .reserved_micros;
    let blocked_budget = store.commit_command(CommitCommandRequest {
        actor_id: ActorId::new("user:louis").expect("actor"),
        envelope: CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_uuid(ids.new_uuid()),
            command_id: ids.new_command_id(),
            authority_generation: authority,
            actor_ref: Some("user:louis".to_owned()),
            project_id: Some(fx.project),
            aggregate_id: act_blocked.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "CreateBlockedBudgetAction".to_owned(),
            payload: Map::new(),
        },
        target_aggregate: AggregateKind::Action,
        operation_id: None,
        receipt_state: ReceiptState::Accepted,
        result_ref: None,
        retention_days_override: None,
        fence_assertion: None,
        mutation: CommandMutation::CreateAction {
            action_id: act_blocked,
            origin_kind: "control_plane".to_owned(),
            control_principal_id: Some("p-sys".to_owned()),
            run_id: None,
            step_id: None,
            invocation_id: None,
            attempt_id: None,
            replay_worker_id: None,
            action_type: "http.provider.call".to_owned(),
            payload_hash: Sha256Digest::from_bytes(b"act-blocked"),
            reconcile_strategy: "observe_then_decide".to_owned(),
            policy_revision: 1,
            resource_lease_id: None,
        },
        events: vec![],
        capacity_reservations: vec![],
        budget_reservations: vec![BudgetReservationRequest {
            action_id: act_blocked,
            model_id: "provider-alpha-model".to_owned(),
            pricing_version: "v1".to_owned(),
            pricing_status: PricingCheckStatus::Valid,
            max_request_hash: Sha256Digest::from_bytes(b"req-blocked"),
            charges: vec![
                BudgetAccountCharge {
                    account_id: fx.acc_global,
                    max_micros: MicrosAmount::new(250),
                },
                BudgetAccountCharge {
                    account_id: fx.acc_alpha,
                    max_micros: MicrosAmount::new(250),
                },
            ],
        }],
    });
    assert!(
        matches!(blocked_budget, Err(StoreError::AccountingMismatch(_))),
        "provider-alpha bloqué doit refuser AccountingMismatch : {blocked_budget:?}"
    );
    assert_eq!(
        store
            .budget_account(fx.acc_global)
            .expect("global")
            .reserved_micros,
        global_before,
        "global ne doit pas subir de débit partiel"
    );

    // provider-beta non concerné reste fonctionnel.
    let act_beta_ok = ActionId::from_u128(5004);
    store
        .commit_command(CommitCommandRequest {
            actor_id: ActorId::new("user:louis").expect("actor"),
            envelope: CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_uuid(ids.new_uuid()),
                command_id: ids.new_command_id(),
                authority_generation: authority,
                actor_ref: Some("user:louis".to_owned()),
                project_id: Some(fx.project),
                aggregate_id: act_beta_ok.as_uuid(),
                expected_revision: Revision::INITIAL,
                command_type: "CreateCleanBetaAction".to_owned(),
                payload: Map::new(),
            },
            target_aggregate: AggregateKind::Action,
            operation_id: None,
            receipt_state: ReceiptState::Accepted,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::CreateAction {
                action_id: act_beta_ok,
                origin_kind: "control_plane".to_owned(),
                control_principal_id: Some("p-sys".to_owned()),
                run_id: None,
                step_id: None,
                invocation_id: None,
                attempt_id: None,
                replay_worker_id: None,
                action_type: "http.provider.call".to_owned(),
                payload_hash: Sha256Digest::from_bytes(b"act-beta-ok"),
                reconcile_strategy: "observe_then_decide".to_owned(),
                policy_revision: 1,
                resource_lease_id: None,
            },
            events: vec![],
            capacity_reservations: vec![],
            budget_reservations: vec![BudgetReservationRequest {
                action_id: act_beta_ok,
                model_id: "provider-beta-model".to_owned(),
                pricing_version: "v1".to_owned(),
                pricing_status: PricingCheckStatus::Valid,
                max_request_hash: Sha256Digest::from_bytes(b"req-beta-ok"),
                charges: vec![BudgetAccountCharge {
                    account_id: fx.acc_beta,
                    max_micros: MicrosAmount::new(150),
                }],
            }],
        })
        .expect("provider-beta sain doit rester utilisable");
    assert_eq!(
        store
            .budget_account(fx.acc_beta)
            .expect("beta")
            .reserved_micros,
        MicrosAmount::new(450)
    );

    // Aucune réservation légitime existante ni réservation `unknown` n'a été libérée.
    let states: (String, String, String, String) = store
        .read_snapshot(|conn, _| {
            let s_alpha: String = conn.query_row(
                "SELECT state FROM capacity_reservations WHERE reservation_id = ?1",
                [seat_alpha.reservation_id.to_string()],
                |r| r.get(0),
            )?;
            let s_beta: String = conn.query_row(
                "SELECT state FROM capacity_reservations WHERE reservation_id = ?1",
                [seat_beta.reservation_id.to_string()],
                |r| r.get(0),
            )?;
            let b_unk: String = conn.query_row(
                "SELECT state FROM budget_reservations WHERE action_id = ?1 AND account_id = ?2",
                rusqlite::params![act_alpha.to_string(), fx.acc_alpha.to_string()],
                |r| r.get(0),
            )?;
            let ev_cnt: i64 = conn.query_row(
                "SELECT COUNT(*) FROM events WHERE event_type = 'AccountingMismatchDetected'",
                [],
                |r| r.get(0),
            )?;
            assert!(ev_cnt >= 1);
            Ok((s_alpha, s_beta, b_unk, format!("events={ev_cnt}")))
        })
        .expect("snapshot états");
    assert_eq!(states.0, "held");
    assert_eq!(states.1, "held");
    assert_eq!(states.2, "unknown");

    // 5. Réparation refusée à un Agent, puis exécutée par opérateur humain avec idempotence :
    let repair_cmd = ids.new_command_id();
    let repair_req = RepairAccountingRequest {
        actor_id: ActorId::new("user:louis").expect("actor"),
        caller_role: CallerRole::Agent,
        command_id: repair_cmd,
        request_id: RequestId::from_uuid(ids.new_uuid()),
        authority_generation: authority,
        reason: "Tentative non autorisée par agent".to_owned(),
        release_orphan_capacity_reservations: true,
    };
    assert!(matches!(
        store.repair_accounting_mismatch(repair_req),
        Err(StoreError::Unauthorized(_))
    ));

    let human_req = RepairAccountingRequest {
        actor_id: ActorId::new("user:louis").expect("actor"),
        caller_role: CallerRole::HumanOperator,
        command_id: repair_cmd,
        request_id: RequestId::from_uuid(ids.new_uuid()),
        authority_generation: authority,
        reason: "Rapprochement audit humain après vérification OS/fournisseur".to_owned(),
        release_orphan_capacity_reservations: true,
    };
    let repaired = store
        .repair_accounting_mismatch(human_req.clone())
        .expect("réparation humaine auditée");
    assert!(!repaired.replayed);
    assert_eq!(repaired.accounts_recomputed, 1);
    assert_eq!(repaired.orphan_capacity_released, 1);
    assert!(repaired.alerts_resolved >= 2);
    assert!(repaired.pools_unfrozen.contains(&EXEC_POOL));

    // Rejeu idempotent exact.
    let replayed = store
        .repair_accounting_mismatch(human_req)
        .expect("rejeu idempotent");
    assert!(replayed.replayed);
    assert_eq!(replayed.receipt.receipt_id, repaired.receipt.receipt_id);

    // Coût inconnu (400) restauré dans budget_accounts et toujours retenu !
    assert_eq!(
        store
            .budget_account(fx.acc_alpha)
            .expect("alpha")
            .reserved_micros,
        MicrosAmount::new(400)
    );
    assert!(
        !store
            .execution_pool_state(EXEC_POOL)
            .expect("exec pool")
            .admissions_frozen
    );
    let post_repair = store
        .reconcile_accounting()
        .expect("réconciliation après réparation doit être saine");
    assert!(post_repair.divergences.is_empty());
    assert_eq!(post_repair.unknown_reserved_micros, MicrosAmount::new(1200));

    let _ = store.shutdown();
}

fn assert_neutralized_unknown_retention_and_settle(
    reopened: &UnleashStore,
    fx: &FixtureIds,
    act_remote: ActionId,
) {
    assert_eq!(
        reopened
            .execution_pool_state(EXEC_POOL)
            .expect("exec pool")
            .current_occupation,
        0
    );
    for acc in [fx.acc_global, fx.acc_project, fx.acc_alpha] {
        assert_eq!(
            reopened
                .budget_account(acc)
                .expect("account")
                .reserved_micros,
            MicrosAmount::new(550),
            "le coût inconnu doit rester réservé après neutralisation locale sur {acc}"
        );
    }

    let report = reopened
        .reconcile_accounting()
        .expect("réconciliation saine après neutralisation locale");
    assert!(report.divergences.is_empty());
    assert_eq!(report.unknown_reserved_micros, MicrosAmount::new(1650));
    assert_eq!(report.unknown_reservation_count, 3);

    // Règlement financier explicite après observation réelle du fournisseur.
    reopened
        .settle_action_budget(act_remote, MicrosAmount::new(320))
        .expect("settle actual provider usage");
    let settled_acc = reopened
        .budget_account(fx.acc_alpha)
        .expect("alpha settled");
    assert_eq!(settled_acc.reserved_micros, MicrosAmount::ZERO);
    assert_eq!(settled_acc.spent_micros, MicrosAmount::new(320));
    let final_report = reopened
        .reconcile_accounting()
        .expect("réconciliation finale");
    assert_eq!(final_report.unknown_reserved_micros, MicrosAmount::ZERO);
    assert_eq!(final_report.unknown_reservation_count, 0);
}

#[test]
fn t_f018_006_unknown_provider_cost_retained_across_restart_and_local_neutralization() {
    let dir = local_test_dir("f018-006-unknown-restart").expect("temp dir");
    let (store, ids) = setup_store(dir.path(), 0xF018_1006);
    let fx = seed_pools_projects_and_budgets(&store, &ids);

    let inv = seed_queued_invocation(&store, &ids, &fx, 10);
    let seat = admit_invocation(&store, &fx, inv);
    let attempt = seat.attempt_id.expect("attempt");

    let act_remote = ActionId::from_u128(6001);
    create_action_with_budget(
        &store,
        &ids,
        &fx,
        inv,
        attempt,
        act_remote,
        (fx.acc_alpha, 550),
    );
    store
        .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
            tx.execute(
                "UPDATE actions SET state = 'outcome_unknown', revision = revision + 1 WHERE action_id = ?1",
                [act_remote.to_string()],
            )?;
            tx.execute(
                "UPDATE invocations SET state = 'reconciling', revision = revision + 1 WHERE invocation_id = ?1",
                [inv.to_string()],
            )?;
            tx.execute(
                "UPDATE invocation_attempts SET state = 'reconciling' WHERE attempt_id = ?1",
                [attempt.to_string()],
            )?;
            tx.execute(
                "UPDATE capacity_reservations SET state = 'reconciling' WHERE reservation_id = ?1",
                [seat.reservation_id.to_string()],
            )?;
            Ok(())
        })
        .expect("transition to reconciling + unknown action");
    store
        .mark_action_budget_unknown(act_remote)
        .expect("mark unknown cost");

    // Redémarrage dans la même lignée :
    // - L'occupation durable (1) reste tenue sans libération arbitraire au boot.
    // - La libération nue du slot échoue (`unaffected`).
    // - Le coût fournisseur inconnu (550) reste réservé.
    let reopened = store.restart_same_lineage().expect("restart same lineage");
    assert_eq!(
        reopened
            .execution_pool_state(EXEC_POOL)
            .expect("exec pool")
            .current_occupation,
        1
    );
    assert!(
        reopened
            .release_capacity_reservation(seat.reservation_id)
            .is_err()
    );
    assert_eq!(
        reopened
            .budget_account(fx.acc_alpha)
            .expect("alpha")
            .reserved_micros,
        MicrosAmount::new(550)
    );

    // Neutralisation locale vérifiée (ex. sortie OS d'époque précédente constatée) :
    // - Libère le slot local d'exécution et le bail,
    // - MAIS retient toujours le coût inconnu `550` sur provider-alpha/project/global !
    let targets = reopened
        .read_reconciling_invocations_for_neutralization(true, None)
        .expect("read reconciling targets");
    let target = targets
        .into_iter()
        .find(|t| t.invocation_id == inv)
        .expect("reconciling target present");
    let outcome = reopened
        .record_verified_worker_neutralization(
            VerifiedWorkerNeutralization {
                expected_target: target,
                invocation_id: inv,
                reservation_id: Some(seat.reservation_id),
                process_exit_observed: true,
                exit_code: None,
                exit_signal: Some(9),
                verification: "os_process_exited_prior_epoch".to_owned(),
                reason: "Processus local neutralisé après timeout fournisseur HTTP".to_owned(),
            },
            WaitReason::WaitingOwner,
            true,
        )
        .expect("verified local neutralization");
    assert!(matches!(
        outcome,
        WorkerNeutralizationOutcome::CompletedPriorEpoch { .. }
    ));

    // Slot libéré seulement après neutralisation locale ; coût inconnu intact.
    assert_neutralized_unknown_retention_and_settle(&reopened, &fx, act_remote);

    let _ = reopened.shutdown();
}

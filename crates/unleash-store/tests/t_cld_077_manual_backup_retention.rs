// SPDX-License-Identifier: Apache-2.0
//! CLD-077 (P1) — Rétention bornée et plafond cumulé des sauvegardes `Manual`.
//!
//! Prouve qu'un atelier persistant ne peut pas saturer le stockage partagé par
//! accumulation illimitée de sauvegardes manuelles :
//! 1. Purge FIFO bornée par nombre maximal (`manual_backup_max_count`) ;
//! 2. Purge FIFO bornée par volume cumulé (`manual_backup_max_total_bytes`) ;
//! 3. Refus propre fail-closed (`BudgetExceeded/BUDGET_EXHAUSTED`) lorsqu'une
//!    sauvegarde dépasse seule le plafond ou lorsque le mode verrouillé
//!    (`manual_backup_auto_prune = false`) / des entrées en `cleanup_pending`
//!    atteignent le plafond ;
//! 4. Flux IPC réservé `RequestBackup` : purge FIFO bornée préservant le journal
//!    d'audit `backup_requests` (`GetBackupManifest` OK), protection des actions
//!    broker en vol (`dispatching`), et tolérance `cleanup_pending` dans
//!    `inspect_backup_request` ;
//! 5. Rejet fail-closed de `manual_backup_max_count == 0` ou `max_total_bytes == 0`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::print_stdout,
    clippy::too_many_lines
)]

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Map;
use unleash_domain::{
    ActorId, BackupId, CommandId, DispatchId, IdGeneratorPort, RequestId, Revision,
};
use unleash_protocol::{CommandEnvelope, ErrorCode, ProtocolVersion, ReasonCode, ReceiptState};
use unleash_store::{
    AggregateKind, BackupJobState, BackupRetentionTier, CommandMutation, CommitCommandRequest,
    CommitOutcome, ExecuteReservedBackupRequest, FaultTarget, InjectedStorageFault,
    PrepareBackupRequest, StorageFaultInjector, StoreConfig, StoreError, StoreOpenStage,
    UnleashStore,
};
use unleash_testkit::{DeterministicIdGenerator, ManualClock, local_test_dir};

fn dir_size_bytes(path: &Path) -> u64 {
    if !path.exists() {
        return 0;
    }
    let mut total = 0_u64;
    for entry in fs::read_dir(path).expect("read_dir") {
        let entry = entry.expect("entry");
        let meta = entry.metadata().expect("meta");
        if meta.is_dir() {
            total = total.saturating_add(dir_size_bytes(&entry.path()));
        } else if meta.is_file() {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

fn manual_request(
    store: &UnleashStore,
    ids: &DeterministicIdGenerator,
    backup: BackupId,
) -> CommitCommandRequest {
    CommitCommandRequest {
        actor_id: ActorId::new("p-sys").unwrap(),
        envelope: CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_uuid(ids.new_uuid()),
            command_id: CommandId::from_uuid(ids.new_uuid()),
            authority_generation: store.active_authority_generation().unwrap(),
            actor_ref: Some("p-sys".into()),
            project_id: None,
            aggregate_id: backup.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: "RequestBackup".into(),
            payload: Map::new(),
        },
        target_aggregate: AggregateKind::BackupJob,
        operation_id: None,
        receipt_state: ReceiptState::Accepted,
        result_ref: Some(format!("backup:{backup}")),
        retention_days_override: None,
        fence_assertion: None,
        mutation: CommandMutation::RequestBackup { backup_id: backup },
        events: vec![],
        capacity_reservations: vec![],
        budget_reservations: vec![],
    }
}

struct ToggleUnlinkFault(AtomicBool);
impl StorageFaultInjector for ToggleUnlinkFault {
    fn next_fault(&self, target: FaultTarget) -> Option<InjectedStorageFault> {
        if target == FaultTarget::BackupRotationUnlink && self.0.load(Ordering::SeqCst) {
            return Some(InjectedStorageFault::IoErr);
        }
        None
    }
}

#[test]
fn cld_077_manual_backups_are_bounded_by_default_count_cap() {
    let dir = local_test_dir("cld077-manual-count").expect("dir");
    let clock = Arc::new(ManualClock::new(1_760_000_000_000));
    let mut cfg = StoreConfig::new(dir.path().join("store"));
    cfg.clock = clock.clone();
    let store = UnleashStore::open(cfg.clone()).expect("open");

    let mut created_paths = Vec::new();
    for idx in 0..7_usize {
        clock.advance(Duration::from_secs(60));
        let dest = cfg.backups_dir.join(format!("manual-{idx:02}"));
        let manifest = store
            .prepare_backup(PrepareBackupRequest {
                destination_dir: dest.clone(),
                retention_tier: BackupRetentionTier::Manual,
                coverage: "db_and_objects".to_owned(),
            })
            .expect("prepare manual backup");
        assert_eq!(manifest.state, BackupJobState::Complete);
        created_paths.push(dest);
    }

    let on_disk_count = created_paths.iter().filter(|p| p.exists()).count();
    let complete_manual_jobs = store
        .list_backup_jobs()
        .expect("list_backup_jobs")
        .into_iter()
        .filter(|j| j.retention_tier == BackupRetentionTier::Manual && j.state == "complete")
        .count();
    let total_bytes = dir_size_bytes(&cfg.backups_dir);
    println!(
        "CLD-077 count cap: created=7, on_disk={on_disk_count}, complete_manual_jobs={complete_manual_jobs}, total_bytes={total_bytes}"
    );
    assert_eq!(
        on_disk_count, 5,
        "FIFO doit conserver exactement 5 sauvegardes"
    );
    assert_eq!(complete_manual_jobs, 5);
    assert!(
        !created_paths[0].exists(),
        "plus ancienne #0 doit être purgée"
    );
    assert!(
        !created_paths[1].exists(),
        "plus ancienne #1 doit être purgée"
    );
    for surviving in &created_paths[2..] {
        assert!(surviving.exists());
        let report = UnleashStore::validate_backup(surviving, &cfg).expect("validate surviving");
        assert!(report.integrity_check_ok);
    }
}

#[test]
fn cld_077_cumulative_byte_budget_auto_prunes_oldest_and_refuses_single_oversize() {
    let dir = local_test_dir("cld077-manual-bytes").expect("dir");
    let clock = Arc::new(ManualClock::new(1_760_000_000_000));
    let mut probe_cfg = StoreConfig::new(dir.path().join("measure"));
    probe_cfg.clock = clock.clone();
    let probe_store = UnleashStore::open(probe_cfg.clone()).expect("open measure");
    let sample_dest = probe_cfg.backups_dir.join("sample");
    probe_store
        .prepare_backup(PrepareBackupRequest {
            destination_dir: sample_dest.clone(),
            retention_tier: BackupRetentionTier::Manual,
            coverage: "db_and_objects".to_owned(),
        })
        .expect("sample");
    let single_size = dir_size_bytes(&sample_dest);
    probe_store.shutdown().expect("shutdown measure");
    assert!(single_size > 10_000);

    // Budget = 2.5x une sauvegarde -> autorise au plus 2 sauvegardes complètes malgré max_count = 10.
    let byte_cap = single_size
        .saturating_mul(2)
        .saturating_add(single_size / 2);
    let mut cfg = StoreConfig::new(dir.path().join("bounded"));
    cfg.clock = clock.clone();
    cfg.manual_backup_max_count = 10;
    cfg.manual_backup_max_total_bytes = byte_cap;
    cfg.manual_backup_auto_prune = true;
    let store = UnleashStore::open(cfg.clone()).expect("open bounded");

    let mut paths = Vec::new();
    for idx in 0..4_usize {
        clock.advance(Duration::from_secs(60));
        let dest = cfg.backups_dir.join(format!("m-{idx:02}"));
        store
            .prepare_backup(PrepareBackupRequest {
                destination_dir: dest.clone(),
                retention_tier: BackupRetentionTier::Manual,
                coverage: "db_and_objects".to_owned(),
            })
            .expect("prepare within byte cap");
        paths.push(dest);
    }
    let retained_bytes = dir_size_bytes(&cfg.backups_dir);
    let surviving_count = paths.iter().filter(|p| p.exists()).count();
    println!(
        "CLD-077 byte cap: single={single_size}, cap={byte_cap}, retained_bytes={retained_bytes}, surviving={surviving_count}"
    );
    assert!(retained_bytes <= byte_cap, "{retained_bytes} > {byte_cap}");
    assert!(surviving_count <= 2);
    assert!(paths[3].exists(), "la dernière sauvegarde doit survivre");
    store.shutdown().expect("shutdown bounded");

    // Plafond inférieur à 1 seule sauvegarde -> refus fail-closed BudgetExceeded/BUDGET_EXHAUSTED, 0 fichier créé.
    let mut tight_cfg = StoreConfig::new(dir.path().join("tight"));
    tight_cfg.clock = clock;
    tight_cfg.manual_backup_max_count = 5;
    tight_cfg.manual_backup_max_total_bytes = single_size / 4;
    let tight_store = UnleashStore::open(tight_cfg.clone()).expect("open tight");
    let refused_dest = tight_cfg.backups_dir.join("oversize");
    let err = tight_store
        .prepare_backup(PrepareBackupRequest {
            destination_dir: refused_dest.clone(),
            retention_tier: BackupRetentionTier::Manual,
            coverage: "db_and_objects".to_owned(),
        })
        .expect_err("single oversize backup must fail closed");
    assert!(matches!(
        err,
        StoreError::BackupStorageBudgetExceeded { .. }
    ));
    assert_eq!(err.error_code(), ErrorCode::BudgetExceeded);
    assert_eq!(err.reason_code(), Some(ReasonCode::BudgetExhausted));
    assert!(!refused_dest.exists(), "0 répertoire créé sur refus");
    assert!(tight_store.list_backup_jobs().unwrap().is_empty());
}

#[test]
fn cld_077_locked_cap_and_stuck_cleanup_pending_refuse_fail_closed() {
    let dir = local_test_dir("cld077-locked-and-fault").expect("dir");
    let clock = Arc::new(ManualClock::new(1_760_000_000_000));
    let ids = Arc::new(DeterministicIdGenerator::new(0xC1D0_7701));
    let mut cfg = StoreConfig::new(dir.path().join("locked"));
    cfg.clock = clock.clone();
    cfg.id_generator = ids.clone();
    cfg.manual_backup_max_count = 2;
    cfg.manual_backup_auto_prune = false;
    let store = UnleashStore::open(cfg.clone()).expect("open locked");
    store
        .register_principal("p-sys", "system", "p-sys")
        .unwrap();

    for idx in 0..2_usize {
        clock.advance(Duration::from_secs(30));
        store
            .prepare_backup(PrepareBackupRequest {
                destination_dir: cfg.backups_dir.join(format!("locked-{idx}")),
                retention_tier: BackupRetentionTier::Manual,
                coverage: "db_and_objects".to_owned(),
            })
            .expect("within locked cap");
    }

    // 3e sauvegarde directe refusée proprement.
    let err_direct = store
        .prepare_backup(PrepareBackupRequest {
            destination_dir: cfg.backups_dir.join("locked-2"),
            retention_tier: BackupRetentionTier::Manual,
            coverage: "db_and_objects".to_owned(),
        })
        .expect_err("3rd manual backup under locked cap=2 must fail closed");
    assert!(matches!(
        err_direct,
        StoreError::BackupStorageBudgetExceeded { .. }
    ));
    assert!(!cfg.backups_dir.join("locked-2").exists());

    // 3e sauvegarde via IPC RequestBackup également refusée avant toute insertion SQL.
    let bkp_id = BackupId::from_uuid(ids.new_uuid());
    let err_ipc = store
        .commit_command(manual_request(&store, &ids, bkp_id))
        .expect_err("IPC RequestBackup over locked cap must fail closed");
    assert!(matches!(
        err_ipc,
        StoreError::BackupStorageBudgetExceeded { .. }
    ));
    assert_eq!(err_ipc.error_code(), ErrorCode::BudgetExceeded);
    assert_eq!(err_ipc.reason_code(), Some(ReasonCode::BudgetExhausted));
    assert!(store.inspect_backup_request(bkp_id).unwrap().is_none());
    store.shutdown().expect("shutdown locked");

    // Mode auto-prune avec échec d'unlink -> entrée reste cleanup_pending (comptée comme verrouillée),
    // puis se débloque dès que la panne disparaît.
    let fault = Arc::new(ToggleUnlinkFault(AtomicBool::new(true)));
    let mut fcfg = StoreConfig::new(dir.path().join("faulty"));
    fcfg.clock = clock.clone();
    fcfg.manual_backup_max_count = 2;
    fcfg.manual_backup_auto_prune = true;
    fcfg.fault_injector = fault.clone();
    let fstore = UnleashStore::open(fcfg.clone()).expect("open faulty");
    for idx in 0..3_usize {
        clock.advance(Duration::from_secs(30));
        fstore
            .prepare_backup(PrepareBackupRequest {
                destination_dir: fcfg.backups_dir.join(format!("f-{idx}")),
                retention_tier: BackupRetentionTier::Manual,
                coverage: "db_and_objects".to_owned(),
            })
            .expect("first 3 backups succeed; 3rd leaves #0 cleanup_pending");
    }
    // #0 est en cleanup_pending (1 verrouillé), #1 et #2 sont complete (2) -> 4e peut encore purger #1
    // laissant 2 cleanup_pending (#0, #1) verrouillés -> 5e est refusée fail-closed!
    clock.advance(Duration::from_secs(30));
    fstore
        .prepare_backup(PrepareBackupRequest {
            destination_dir: fcfg.backups_dir.join("f-3"),
            retention_tier: BackupRetentionTier::Manual,
            coverage: "db_and_objects".to_owned(),
        })
        .expect("4th marks #1 cleanup_pending");
    clock.advance(Duration::from_secs(30));
    let err_stuck = fstore
        .prepare_backup(PrepareBackupRequest {
            destination_dir: fcfg.backups_dir.join("f-4"),
            retention_tier: BackupRetentionTier::Manual,
            coverage: "db_and_objects".to_owned(),
        })
        .expect_err("stuck cleanup_pending entries must block unbounded growth fail-closed");
    assert!(matches!(
        err_stuck,
        StoreError::BackupStorageBudgetExceeded { .. }
    ));

    // Levée de la panne -> la réconciliation libère les 3 cleanup_pending (#0, #1, #2) et la 5e passe !
    fault.0.store(false, Ordering::SeqCst);
    let cleaned = fstore
        .reconcile_pending_backup_cleanups()
        .expect("reconcile");
    assert_eq!(cleaned, 3);
    clock.advance(Duration::from_secs(30));
    fstore
        .prepare_backup(PrepareBackupRequest {
            destination_dir: fcfg.backups_dir.join("f-4"),
            retention_tier: BackupRetentionTier::Manual,
            coverage: "db_and_objects".to_owned(),
        })
        .expect("backup succeeds after cleanup_pending reconciliation");
}

#[test]
fn cld_077_reserved_ipc_backup_prunes_fifo_keeps_audit_and_reads_cleanup_pending() {
    let dir = local_test_dir("cld077-ipc-reserved").expect("dir");
    let clock = Arc::new(ManualClock::new(1_760_000_000_000));
    let ids = Arc::new(DeterministicIdGenerator::new(0xC1D0_7702));
    let fault = Arc::new(ToggleUnlinkFault(AtomicBool::new(false)));
    let mut cfg = StoreConfig::new(dir.path().join("ipc"));
    cfg.clock = clock.clone();
    cfg.id_generator = ids.clone();
    cfg.manual_backup_max_count = 2;
    cfg.manual_backup_auto_prune = true;
    cfg.fault_injector = fault.clone();
    let store = UnleashStore::open(cfg.clone()).expect("open ipc");
    store
        .register_principal("p-sys", "system", "p-sys")
        .unwrap();

    let mut backup_ids = Vec::new();
    for idx in 0..4_usize {
        clock.advance(Duration::from_secs(30));
        if idx == 3 {
            // Inject unlink failure on 4th backup so #1 enters cleanup_pending and we test inspect_backup_request!
            fault.0.store(true, Ordering::SeqCst);
        }
        let bkp = BackupId::from_uuid(ids.new_uuid());
        let cmd = manual_request(&store, &ids, bkp);
        let committed = store
            .commit_command(cmd.clone())
            .expect("commit RequestBackup");
        assert!(matches!(committed, CommitOutcome::Committed(_)));
        // Idempotent replay always works.
        let replay = store.commit_command(cmd).expect("replay RequestBackup");
        assert!(matches!(replay, CommitOutcome::IdempotentReplay(_)));

        let auth = store.active_authority_generation().unwrap();
        let claimed = store.claim_backup_request(bkp, auth).expect("claim");
        let deadline = unleash_domain::TimestampMs::new(claimed.created_at_ms.as_i64() + 60_000);
        let manifest = serde_json::json!({
            "action_id": claimed.action_id,
            "subject": {
                "kind": "control_plane",
                "principal_id": claimed.principal_id,
                "cause_ref": format!("receipt:{}", claimed.receipt_id),
                "invocation_id": null,
                "attempt_id": null,
                "replay_worker_id": null,
                "agent_id": null,
                "mission_id": null,
                "role_version": null
            },
            "project_id": null,
            "verb": unleash_store::REQUEST_BACKUP_VERB,
            "resource_refs": [{"kind": "path", "value": claimed.destination_dir}],
            "payload_digest": claimed.payload_digest,
            "reconcile_strategy": "observe_then_decide",
            "effects_class": "local_write",
            "scope_revision": claimed.scope_revision,
            "policy_revision": claimed.policy_revision,
            "lineage_fence": claimed.lineage_fence,
            "action_deadline": deadline,
            "isolation_requirements": {
                "mode": "standard",
                "require_process_confinement": false,
                "required_capabilities": []
            },
            "secret_refs": [],
            "provenance": {"origin": "engine_internal"}
        })
        .as_object()
        .unwrap()
        .clone();
        let intent = unleash_store::BrokerIntent {
            action_id: claimed.action_id,
            origin: unleash_domain::ActionOrigin::ControlPlane {
                control_principal_id: claimed.principal_id.clone(),
            },
            principal_id: claimed.principal_id.clone(),
            cause: unleash_store::BrokerCause::CommandReceipt {
                receipt_id: claimed.receipt_id,
            },
            project_id: None,
            payload_digest: claimed.payload_digest,
            scope_revision: claimed.scope_revision,
            policy_revision: claimed.policy_revision,
            lineage_fence: claimed.lineage_fence,
            action_deadline: deadline,
            reconcile_strategy: unleash_domain::ReconcileStrategy::ObserveThenDecide,
            intent_digest: unleash_protocol::canonical_sha256(&manifest).unwrap(),
            manifest,
        };
        let evaluation = unleash_store::BrokerEvaluation {
            evaluation_id: unleash_domain::AuthorizationEvaluationId::from_uuid(ids.new_uuid()),
            previous_evaluation_id: None,
        };
        let phase = |rev, phase| unleash_store::BrokerPhaseRequest {
            authority_generation: auth,
            expected_revision: Revision::new(rev),
            evaluation,
            phase,
        };
        store
            .commit_broker_phase(phase(
                0,
                unleash_store::BrokerPhase::Authorizing {
                    intent: intent.clone(),
                },
            ))
            .expect("authorizing");
        let decision = unleash_store::BrokerAuthorizationDecision {
            action_id: intent.action_id,
            evaluation_id: evaluation.evaluation_id,
            source_evaluation_id: None,
            decision_ref: format!("decision:cld077-{idx}"),
            policy_revision: intent.policy_revision,
            scope_revision: intent.scope_revision,
            payload_digest: intent.payload_digest,
            expiry: None,
            applied_obligations: vec![],
            fallback_policy_ref: None,
            from_cache: false,
            executor: unleash_store::BrokerExecutor::Unleash,
        };
        store
            .commit_broker_phase(phase(
                1,
                unleash_store::BrokerPhase::Authorization {
                    action_id: intent.action_id,
                    intent_digest: intent.intent_digest,
                    outcome: unleash_store::BrokerAuthorizationOutcome::Authorized {
                        decision: decision.clone(),
                    },
                    cause: unleash_store::BrokerAuthorizationCause::Evaluation,
                },
            ))
            .expect("authorization");
        let dispatch_id = DispatchId::from_uuid(ids.new_uuid());
        store
            .commit_broker_phase(phase(
                2,
                unleash_store::BrokerPhase::Dispatch {
                    action_id: intent.action_id,
                    intent_digest: intent.intent_digest,
                    decision: decision.clone(),
                    dispatch_id,
                    fence: claimed.lineage_fence,
                },
            ))
            .expect("dispatch");
        let executed = store
            .execute_reserved_backup(ExecuteReservedBackupRequest {
                backup_id: bkp,
                action_id: claimed.action_id,
                dispatch_id,
                authority_generation: auth,
            })
            .expect("execute reserved backup");
        assert_eq!(executed.manifest.state, BackupJobState::Complete);
        store
            .commit_broker_phase(phase(
                3,
                unleash_store::BrokerPhase::Observation {
                    action_id: intent.action_id,
                    intent_digest: intent.intent_digest,
                    receipt: unleash_store::BrokerActionReceipt {
                        action_id: intent.action_id,
                        evaluation_id: evaluation.evaluation_id,
                        dispatch_id,
                        decision_ref: decision.decision_ref,
                        state: unleash_domain::ActionState::ObservedSuccess,
                        output_digest: Some(executed.output_digest),
                        enforcement_refs: vec![],
                        remote_audit_ref: None,
                        remote_audit_unavailable: true,
                        observed_at_ms: unleash_domain::TimestampMs::new(clock.utc_ms()),
                    },
                    observation_revision: Revision::new(1),
                    cause: unleash_store::BrokerObservationCause::Execution,
                    reason: None,
                },
            ))
            .expect("observation");
        backup_ids.push(bkp);
    }

    // #0 a été physiquement purgé par le 3e backup, mais son audit `backup_requests` reste lisible!
    assert!(!cfg.backups_dir.join(backup_ids[0].to_string()).exists());
    let rec0 = store
        .inspect_backup_request(backup_ids[0])
        .expect("inspect purged #0")
        .expect("audit row #0 preserved");
    assert_eq!(rec0.job_state, None);
    assert!(rec0.manifest.is_some());

    // #1 est en `cleanup_pending` (panne unlink injectée sur le 4e) et DOIT être lisible sans erreur!
    let rec1 = store
        .inspect_backup_request(backup_ids[1])
        .expect("inspect cleanup_pending #1 must not fail")
        .expect("audit row #1 present");
    assert_eq!(rec1.job_state, Some(BackupJobState::CleanupPending));

    // #2 et #3 sont présents et valides.
    assert!(cfg.backups_dir.join(backup_ids[2].to_string()).exists());
    assert!(cfg.backups_dir.join(backup_ids[3].to_string()).exists());
}

#[test]
fn cld_077_rejects_zero_limits_fail_closed_at_open() {
    let dir = local_test_dir("cld077-zero-limits").expect("dir");
    let mut cfg = StoreConfig::new(dir.path().join("z1"));
    cfg.manual_backup_max_count = 0;
    let err = UnleashStore::open_classified(cfg).expect_err("max_count=0 must fail closed");
    assert_eq!(err.stage, StoreOpenStage::ReadOnlyPreflight);

    let mut cfg2 = StoreConfig::new(dir.path().join("z2"));
    cfg2.manual_backup_max_total_bytes = 0;
    let err2 = UnleashStore::open_classified(cfg2).expect_err("max_bytes=0 must fail closed");
    assert_eq!(err2.stage, StoreOpenStage::ReadOnlyPreflight);
}
